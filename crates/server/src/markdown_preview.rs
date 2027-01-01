//! On-demand previews are capabilities of live, subscribed frontends, not arbitrary paths.

mod decode;
mod https;
mod local;
#[cfg(test)]
mod tests;

use crate::api::ApiError;
use crate::hub::{Conn, Hub};
use crate::session::{MidLocation, Session, SessionState};
use pulldown_cmark::{CowStr, Event, Options, Parser, Tag, TagEnd};
use ref_config::{Action, Config};
use ref_proto::{ImageData, Message, Part, Role};
use reqwest::Url;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::Semaphore;

const MAX_BYTES: usize = 20 << 20;
const MAX_MARKDOWN: usize = 4 << 20;
// Blocking tasks can outlive a cancelled RPC. Bound them independently of socket slots.
static WORKERS: Semaphore = Semaphore::const_new(4);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreviewError {
    Unbound,
    Permission,
    Unavailable,
    Redirect,
    Timeout,
    Limit,
    InvalidImage,
    Busy,
}

use PreviewError::*;
type Result<T> = std::result::Result<T, PreviewError>;

impl From<PreviewError> for ApiError {
    fn from(error: PreviewError) -> Self {
        let (code, message) = match error {
            Unbound => ("preview_unbound", "Image is not bound to this message."),
            Permission => ("preview_permission", "Image preview is not allowed."),
            Unavailable => ("preview_unavailable", "Image is unavailable."),
            Redirect => ("preview_redirect", "Invalid image redirect."),
            Timeout => ("preview_timeout", "Image request timed out."),
            Limit => ("preview_limit", "Image exceeds preview limits."),
            InvalidImage => ("preview_invalid_image", "Invalid or unsupported image."),
            Busy => ("preview_busy", "Image preview is busy."),
        };
        Self::coded(code, message)
    }
}

/// Pure byte validation without re-encoding or base64 output, under the attachment worker budget.
pub(crate) fn checked_attachment(bytes: &[u8]) -> Result<()> {
    decode::validate_image(bytes)
}

pub(crate) fn observer_attachment(bytes: &[u8]) -> Result<ImageData> {
    decode::decode_observer(bytes)
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    let permit = WORKERS.try_acquire().map_err(|_| Busy)?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        f()
    })
    .await
    .map_err(|_| Unavailable)?
}

fn limited_read(reader: impl Read) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Unavailable)?;
    if bytes.len() > MAX_BYTES {
        return Err(Limit);
    }
    Ok(bytes)
}

struct Binding {
    hub: Arc<Hub>,
    conn: Arc<Conn>,
    session: Arc<Session>,
    mid: String,
    part: usize,
    cfg: Arc<Config>,
    cwd: String,
    agent: String,
}

impl Binding {
    fn text<'a>(&self, message: &'a Message) -> Result<&'a str> {
        if message.id != self.mid || message.role != Role::Assistant {
            return Err(Unbound);
        }
        if message.time_end.is_none() || message.error.is_some() {
            return Err(Unbound);
        }
        let Some(Part::Text { text, .. }) = message.parts.get(self.part) else {
            return Err(Unbound);
        };
        if text.len() > MAX_MARKDOWN {
            return Err(Limit);
        }
        Ok(text)
    }

    fn check_subscription(&self) -> Result<()> {
        if self.conn.kill.is_cancelled() || self.hub.shutdown.is_cancelled() {
            return Err(Unbound);
        }
        let sid = &self.session.id;
        let current = self.hub.session(sid).ok_or(Unbound)?;
        if !Arc::ptr_eq(&current, &self.session) {
            return Err(Unbound);
        }
        let c = self.conn.lock();
        let subscribed = c.fg.contains(sid) || c.watch.contains(sid) || c.watch_all;
        if !c.hello || !c.frontend || c.readonly || !subscribed {
            return Err(Unbound);
        }
        Ok(())
    }

    fn check_meta(&self, st: &SessionState) -> Result<()> {
        self.check_subscription()?;
        if st.closed
            || !Arc::ptr_eq(&self.cfg, &st.cfg)
            || self.cwd != st.info.cwd
            || self.agent != st.info.agent
        {
            return Err(Unbound);
        }
        Ok(())
    }

    fn position(&self, st: &SessionState) -> Result<(u64, MidLocation)> {
        self.check_meta(st)?;
        Ok((
            st.window_start_seq,
            st.unique_mid(&self.mid).ok_or(Unbound)?,
        ))
    }

    /// Resolve message text and cache its `(window, location, window_len)` so subsequent
    /// rechecks stay O(1) without rescanning the full window or repeating DB prefix lookups.
    fn resolve(&self) -> Result<(String, u64, MidLocation, usize)> {
        let (window, location, msg_len) = {
            let st = self.session.lock();
            let (window, location) = self.position(&st)?;
            let msg_len = st.messages.len();
            if window == 0
                && let MidLocation::Message(i) = location
            {
                let text = self.text(&st.messages[i])?.to_owned();
                return Ok((text, 0, location, msg_len));
            }
            (window, location, msg_len)
        };
        let sid = &self.session.id;
        let store = &self.hub.store;
        let disk = match location {
            MidLocation::Message(_) => {
                store
                    .check_prefix(sid, window, vec![self.mid.clone()])
                    .map_err(|_| Unbound)?;
                None
            }
            MidLocation::Absent if window > 0 => {
                let (_, msg) = store
                    .load_bound(sid, &self.mid, Some(window))
                    .map_err(|_| Unbound)?
                    .ok_or(Unbound)?;
                Some(msg)
            }
            _ => return Err(Unbound),
        };
        let st = self.session.lock();
        self.check_meta(&st)?;
        let queues_clear = st.queue.iter().all(|m| m.id != self.mid)
            && st
                .handoff_queue
                .as_ref()
                .is_none_or(|q| q.iter().all(|m| m.id != self.mid));
        let unchanged = st.window_start_seq == window
            && st.messages.len() == msg_len
            && queues_clear
            && match location {
                MidLocation::Message(i) => st.messages.get(i).is_some_and(|m| m.id == self.mid),
                MidLocation::Absent => true,
                MidLocation::Queued(_) => false,
            };
        if !unchanged && self.position(&st)? != (window, location) {
            return Err(Unbound);
        }
        let message = match location {
            MidLocation::Message(i) => &st.messages[i],
            MidLocation::Absent => disk.as_ref().ok_or(Unbound)?,
            MidLocation::Queued(_) => return Err(Unbound),
        };
        let text = self.text(message)?.to_owned();
        Ok((text, window, location, st.messages.len()))
    }

    fn current_text(&self) -> Result<String> {
        self.resolve().map(|(text, _, _, _)| text)
    }
}

struct Preview {
    binding: Binding,
    text: String,
    resolved: Option<(u64, MidLocation, usize)>,
}

impl Preview {
    fn recheck(&self) -> Result<()> {
        if let Some((window, location, msg_len)) = self.resolved {
            let st = self.binding.session.lock();
            self.binding.check_meta(&st)?;
            let queues_clear = st.queue.iter().all(|m| m.id != self.binding.mid)
                && st
                    .handoff_queue
                    .as_ref()
                    .is_none_or(|q| q.iter().all(|m| m.id != self.binding.mid));
            if st.window_start_seq == window && st.messages.len() == msg_len && queues_clear {
                return match location {
                    MidLocation::Message(i) => {
                        let msg = st.messages.get(i).ok_or(Unbound)?;
                        if self.binding.text(msg)? == self.text {
                            Ok(())
                        } else {
                            Err(Unbound)
                        }
                    }
                    MidLocation::Absent => Ok(()),
                    MidLocation::Queued(_) => Err(Unbound),
                };
            }
        }
        if self.binding.current_text()? != self.text {
            return Err(Unbound);
        }
        Ok(())
    }
}

pub(crate) async fn get(
    hub: &Arc<Hub>,
    conn: &Arc<Conn>,
    sid: &str,
    mid: &str,
    part: usize,
    digest: &str,
) -> Result<ImageData> {
    let session = hub.session(sid).ok_or(Unbound)?;
    let binding = {
        let st = session.lock();
        Binding {
            hub: hub.clone(),
            conn: conn.clone(),
            session: session.clone(),
            mid: mid.into(),
            part,
            cfg: st.cfg.clone(),
            cwd: st.info.cwd.clone(),
            agent: st.info.agent.clone(),
        }
    };
    let digest = digest.to_owned();
    let (preview, src) = blocking(move || {
        let (text, window, location, msg_len) = binding.resolve()?;
        let src = bound_source(&text, &digest)?;
        Ok((
            Arc::new(Preview {
                binding,
                text,
                resolved: Some((window, location, msg_len)),
            }),
            src,
        ))
    })
    .await?;
    let bytes = match classify(&src)? {
        Source::Https(_) if hub.opts.is_mock || hub.opts.sandbox_cwd.is_some() => {
            return Err(Permission);
        }
        Source::Https(url) => https::fetch_https(url, src, &preview).await?,
        Source::File(path) => {
            let p = preview.clone();
            blocking(move || {
                let b = &p.binding;
                let opts = &b.hub.opts;
                if opts.is_mock && opts.sandbox_cwd.is_none() {
                    return Err(Permission);
                }
                local::read_local(
                    Path::new(&b.cwd),
                    &path,
                    &b.cfg,
                    &b.agent,
                    opts.sandbox_cwd.as_deref(),
                )
            })
            .await?
        }
    };
    #[cfg(test)]
    if let Some((entered, release)) = hub.preview_gate.get() {
        entered.notify_one();
        tokio::time::timeout(std::time::Duration::from_secs(10), release.notified())
            .await
            .map_err(|_| Timeout)?;
    }
    blocking(move || {
        let gui = preview.binding.conn.lock().client == "ref-gui";
        let image = decode::decode_preview(&bytes, gui)?;
        preview.recheck()?;
        Ok(image)
    })
    .await
}

fn sources(text: &str) -> impl Iterator<Item = CowStr<'_>> {
    let options = Options::ENABLE_TABLES | Options::ENABLE_MATH | Options::ENABLE_STRIKETHROUGH;
    let mut depth = 0;
    Parser::new_ext(text, options).filter_map(move |event| match event {
        Event::Start(Tag::Image { dest_url, .. }) => {
            depth += 1;
            (depth == 1 && !dest_url.is_empty()).then_some(dest_url)
        }
        Event::End(TagEnd::Image) => {
            depth -= 1;
            None
        }
        _ => None,
    })
}

fn bound_source(text: &str, digest: &str) -> Result<String> {
    sources(text)
        .find(|src| format!("{:x}", Sha256::digest(src.as_bytes())) == digest)
        .map(|src| src.into_string())
        .ok_or(Unbound)
}

enum Source {
    Https(Url),
    File(PathBuf),
}

fn classify(src: &str) -> Result<Source> {
    if src.is_empty() || src.chars().any(char::is_control) || src.trim() != src {
        return Err(Permission);
    }
    if src
        .get(..8)
        .is_some_and(|s| s.eq_ignore_ascii_case("https://"))
    {
        return https::parse(src).map(Source::Https);
    }
    local::path(src).map(Source::File)
}

fn authorize(cfg: &Config, agent: &str, tool: &str, subject: &str) -> Result<()> {
    if cfg.permission_for(agent, tool, subject) != Action::Allow {
        return Err(Permission);
    }
    Ok(())
}

#[cfg(test)]
#[tokio::test]
async fn same_markdown_text_is_not_identity() {
    let (hub, session) = crate::ops::tests::fixture(false).await;
    let conn = hub.add_conn();
    {
        let mut c = conn.lock();
        c.hello = true;
        c.frontend = true;
        c.watch.insert(session.id.clone());
    }
    let text = "![](fixture.png)";
    let mut msg =
        crate::session::user_message(ref_proto::MessageSource::Human, text.into(), vec![]);
    msg.role = Role::Assistant;
    msg.time_end = Some(msg.time);
    let binding = {
        let mut st = session.lock();
        st.messages = vec![msg.clone()];
        Binding {
            hub: hub.clone(),
            conn,
            session: session.clone(),
            mid: msg.id.clone(),
            part: 0,
            cfg: st.cfg.clone(),
            cwd: st.info.cwd.clone(),
            agent: st.info.agent.clone(),
        }
    };
    let preview = Preview {
        binding,
        text: text.into(),
        resolved: None,
    };
    assert!(preview.recheck().is_ok());
    crate::ops::persist(&hub, &session);
    assert!(hub.store.flush().is_ok());
    session.lock().window_start_seq = 1;
    assert!(matches!(preview.recheck(), Err(Unbound)));
    session.lock().messages.clear();
    assert!(preview.recheck().is_ok());
    session.lock().queue.push_back(msg.clone());
    assert!(matches!(preview.recheck(), Err(Unbound)));
    {
        let mut st = session.lock();
        st.queue.clear();
        st.handoff_queue = Some(vec![msg.clone()].into());
    }
    assert!(matches!(preview.recheck(), Err(Unbound)));
    {
        let mut st = session.lock();
        st.handoff_queue = None;
        st.window_start_seq = 0;
        st.messages = vec![msg.clone(), msg];
    }
    assert!(matches!(preview.recheck(), Err(Unbound)));
    session.lock().messages.pop();
    assert!(preview.recheck().is_ok());
    drop(preview);
}
