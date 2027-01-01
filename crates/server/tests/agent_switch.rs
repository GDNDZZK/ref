mod common;

use common::*;
use ref_proto::{Message, Part, ServerFrame, SessionInfo, SessionSnapshot, SessionStatus};
use ref_proto::{MessageSource, Request, Role, SessionEvent, ToolState};
use ref_server::api;
use ref_server::hub::{Conn, Hub};
use ref_server::session::Session;
use rusqlite::types::Value as Sql;
use serde_json::json;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

const MARKER: &str = "The user switched the agent from";

struct Rig {
    hub: Arc<Hub>,
    conn: Arc<Conn>,
    session: Arc<Session>,
    mock: Mock,
}

async fn rig(handler: Handler) -> Rig {
    let mock = mock(handler).await;
    let mut cfg = config(&mock.url);
    cfg.agents.insert(
        REVIEW.into(),
        ref_config::AgentConfig {
            name: REVIEW.into(),
            description: "Reviewer".into(),
            ..Default::default()
        },
    );
    let (hub, work) = hub(cfg, "agent-switch");
    let session = session(&hub, &work, MAIN_SESSION, BUILD).await;
    let conn = attached_conn(&hub, &session).await;
    Rig {
        hub,
        conn,
        session,
        mock,
    }
}

/// A rig whose session already has one answered prompt (a reminder is only written then).
async fn rig_with_history(handler: Handler) -> Rig {
    let rig = rig(handler).await;
    prompt(&rig.hub, &rig.session, "first");
    wait_idle(&rig.session).await;
    rig.events();
    rig
}

impl Rig {
    fn reminder_id(&self) -> String {
        messages(&self.session)
            .iter()
            .find(|m| m.source == MessageSource::Reminder)
            .map(|m| m.id.clone())
            .expect("a reminder")
    }

    async fn switch(&self, agent: &str) {
        let req = Request::SetAgent {
            session_id: self.session.id.clone(),
            agent: agent.into(),
        };
        api::handle(&self.hub, &self.conn, req).await.unwrap();
    }

    /// Texts of the reminders about agent switches, in conversation order.
    fn notes(&self) -> Vec<String> {
        messages(&self.session)
            .iter()
            .filter(|m| m.source == MessageSource::Reminder)
            .map(|m| m.raw_text())
            .collect()
    }

    fn events(&self) -> Vec<SessionEvent> {
        events(&self.conn)
    }

    /// Waits until the bash tool of the first round is running.
    async fn wait_running(&self) {
        wait_tool_state(&self.session, ToolState::Running).await;
    }
}

fn from_to(from: &str, to: &str) -> String {
    format!(
        "[Reminder] The user switched the agent from {from} to {to}. Your instructions and available tools now come from the {to} agent; where earlier messages conflict with them, follow the {to} agent."
    )
}

fn text_handler() -> Handler {
    Arc::new(|_, _| Reply::Text("ok".into()))
}

// Requires a disposable, private local target with no concurrent writers or mount
// changes. Reject aliases before building either the store or the prompt.
fn plain_dir(path: &Path) -> bool {
    if !path.is_absolute()
        || path.to_str().is_none()
        || path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return false;
    }
    #[cfg(windows)]
    if !matches!(path.components().next(), Some(std::path::Component::Prefix(p))
        if matches!(p.kind(), std::path::Prefix::Disk(_)))
    {
        return false;
    }
    for dir in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let Ok(meta) = dir.symlink_metadata() else {
            return false;
        };
        if !meta.is_dir() || meta.is_symlink() {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = meta.permissions().mode();
            if mode & 0o022 != 0 && mode & 0o1000 == 0 {
                return false; // An ancestor permits unprotected replacement.
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x400 != 0 {
                return false; // FILE_ATTRIBUTE_REPARSE_POINT
            }
        }
    }
    dunce::canonicalize(path).is_ok_and(|p| p.as_os_str() == path.as_os_str())
}

fn pinned_config(cfg: &ref_config::Config, work: &Path, url: &str) -> bool {
    use ref_config::ProxyConfig::Direct;
    let Some(p) = cfg.providers.get("mock") else {
        return false;
    };
    let Some(m) = p.models.get("m") else {
        return false;
    };
    cfg.project_root.as_deref().map(Path::as_os_str) == Some(work.as_os_str())
        && cfg.proxy == Direct
        && cfg.mcp.is_empty()
        && cfg.commands.is_empty()
        && cfg.config_dirs.is_empty()
        && cfg.global_config_dirs.is_empty()
        && cfg.instructions.is_empty()
        && cfg.skill_paths.is_empty()
        && cfg.small_model.is_none()
        && cfg.model == ref_proto::ModelRef::parse("mock/m")
        && cfg.default_agent == BUILD
        && cfg.agents.len() == 3
        && [BUILD, WORKER, REVIEW].iter().all(|&name| {
            cfg.agents.get(name).is_some_and(|a| {
                a.name == name
                    && a.prompt.is_empty()
                    && a.model.is_none()
                    && a.variant.is_none()
                    && a.options.is_empty()
            })
        })
        && cfg.providers.len() == 1
        && p.id == "mock"
        && p.api.as_deref() == Some("chat")
        && p.api_key.as_deref() == Some("test")
        && p.base_url.as_deref() == Some(url)
        && url.strip_prefix("http://127.0.0.1:").is_some_and(|port| {
            port.parse::<u16>()
                .is_ok_and(|n| n != 0 && n.to_string() == port)
        })
        && p.proxy == Direct
        && p.env.is_empty()
        && p.headers.is_empty()
        && p.options.is_empty()
        && p.models.len() == 1
        && m.key == "m"
        && m.id == "m"
        && m.headers.is_empty()
        && m.options.is_empty()
        && m.variants.is_empty()
}

async fn pinned_switch_rig() -> Rig {
    use std::fs::{DirBuilder, File};
    use std::io::Write as _;

    let root = Path::new(env!("CARGO_TARGET_TMPDIR"));
    assert!(plain_dir(root), "fixture.target");
    let leaf = root.join(format!("switch-{}", ref_server::util::random_hex(32)));
    let work = leaf.join("work");
    let data = leaf.join("data");
    let builder = DirBuilder::new();
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt;
        let mut private = builder;
        private.mode(0o700);
        private
    };
    for dir in [&leaf, &work, &data] {
        assert!(
            builder.create(dir).is_ok() && plain_dir(dir),
            "fixture.directory"
        );
    }
    for (dir, name) in [(&leaf, "outer"), (&work, "inner")] {
        let mut skill = dir.join(".agents");
        for next in ["skills", name, "SKILL.md"] {
            assert!(builder.create(&skill).is_ok(), "fixture.skill");
            skill.push(next);
        }
        for (file, body) in [
            (dir.join("AGENTS.md"), format!("switch-{name}-rule")),
            (
                skill,
                format!("---\nname: {name}\ndescription: switch-{name}-skill\n---\nfixture\n"),
            ),
        ] {
            assert!(
                File::create_new(file)
                    .and_then(|mut f| f.write_all(body.as_bytes()))
                    .is_ok(),
                "fixture.marker"
            );
        }
    }

    let mock = common::mock(text_handler()).await;
    let mut cfg = config(&mock.url);
    cfg.agents.insert(
        REVIEW.into(),
        ref_config::AgentConfig {
            name: REVIEW.into(),
            description: "Reviewer".into(),
            ..Default::default()
        },
    );
    cfg.proxy = ref_config::ProxyConfig::Direct;
    cfg.project_root = Some(work.clone());
    assert!(pinned_config(&cfg, &work, &mock.url), "fixture.route");
    let mut opts = hub_options(cfg, &leaf);
    opts.is_mock = true;
    opts.retry_limit = Some(1);
    opts.home = None;
    opts.config_dir = None;
    opts.state_dir = None;
    assert!(
        opts.data_dir.as_os_str() == data.as_os_str(),
        "fixture.store"
    );
    let load = opts.config_loader;
    let expected = work.clone();
    let url = mock.url.clone();
    opts.config_loader = Arc::new(move |cwd| {
        assert!(
            cwd.as_os_str() == expected.as_os_str() && plain_dir(cwd),
            "loader.cwd"
        );
        let cfg = load(cwd);
        assert!(pinned_config(&cfg, &expected, &url), "loader.route");
        cfg
    });
    let hub = Hub::new(opts);
    // The shared construction helpers panic on failure. Retain the Hub until
    // that task has returned so even a failed initial Attach can close the store.
    let owner = hub.clone();
    let setup = tokio::spawn(async move {
        let s = session(&owner, &work, MAIN_SESSION, BUILD).await;
        let conn = attached_conn(&owner, &s).await;
        (s, conn)
    })
    .await;
    let Ok((session, conn)) = setup else {
        let closed = stop_switch_hub(&hub).await;
        drop(hub);
        assert!(closed, "fixture.setup_close");
        panic!("fixture.setup");
    };
    Rig {
        hub,
        conn,
        session,
        mock,
    }
}

async fn stop_switch_hub(hub: &Hub) -> bool {
    hub.shutdown.cancel();
    let store = hub.store.clone();
    matches!(
        tokio::task::spawn_blocking(move || store.close()).await,
        Ok(Ok(()))
    )
}

type Rows = Vec<Vec<rusqlite::types::Value>>;

// A FIFO barrier is not a receipt. Use a fresh connection and one snapshot per
// sample, and return the raw rows even if they still describe the previous agent.
fn stored_note(hub: &Hub, sid: &str) -> Option<Rows> {
    use rusqlite::{Connection, OpenFlags, TransactionBehavior};
    hub.store.flush().ok()?;
    let mut db =
        Connection::open_with_flags(&hub.store.path, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    let sample = (|| {
        db.busy_timeout(Duration::from_millis(500)).ok()?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Deferred)
            .ok()?;
        let mut rows = Rows::new();
        for (columns, sql) in [
            (
                12usize,
                "SELECT id,info,cwd,title,name,created_at,updated_at,extra,parent,pinned_at,\
                 closed_at,stashed_resume FROM sessions WHERE id=?1",
            ),
            (
                5,
                "SELECT seq,id,time,data,layout_meta FROM messages WHERE session_id=?1 ORDER BY seq",
            ),
        ] {
            let mut stmt = tx.prepare(sql).ok()?;
            {
                let mut cursor = stmt.query([sid]).ok()?;
                while let Some(row) = cursor.next().ok()? {
                    let values = (0..columns)
                        .map(|i| row.get::<_, Sql>(i))
                        .collect::<rusqlite::Result<Vec<_>>>()
                        .ok()?;
                    rows.push(values);
                }
            }
            stmt.finalize().ok()?;
            if columns == 12 && rows.len() != 1 {
                return None;
            }
        }
        tx.commit().ok()?;
        Some(rows)
    })();
    db.close().ok()?;
    sample
}

async fn disk_after(rig: &Rig) -> Option<Rows> {
    let hub = rig.hub.clone();
    let sid = rig.session.id.clone();
    tokio::task::spawn_blocking(move || stored_note(&hub, &sid))
        .await
        .ok()?
}

fn stored_info(rows: &Rows) -> Option<SessionInfo> {
    let Sql::Text(raw) = rows.first()?.get(1)? else {
        return None;
    };
    serde_json::from_str(raw).ok()
}

fn matches_note(rows: &Rows, sid: &str, agent: &str, expected: &[ref_proto::Message]) -> bool {
    let Some(info) = stored_info(rows) else {
        return false;
    };
    let [
        Sql::Text(id),
        _,
        Sql::Text(cwd),
        Sql::Text(title),
        Sql::Text(name),
        Sql::Integer(created),
        Sql::Integer(updated),
        Sql::Text(extra),
        parent,
        pinned,
        closed,
        Sql::Null,
    ] = rows[0].as_slice()
    else {
        return false;
    };
    if id != sid
        || info.id != sid
        || info.agent != agent
        || info.live
        || info.attached != 0
        || info.status != SessionStatus::Idle
        || info.busy_since.is_some()
        || cwd != &info.cwd
        || title != &info.title
        || name != &info.name
        || *created != info.created_at
        || *updated != info.updated_at
        || *parent != Sql::from(info.parent)
        || *pinned != Sql::from(info.pinned_at)
        || *closed != Sql::from(info.closed_at)
        || !serde_json::from_str::<serde_json::Value>(extra).is_ok_and(|v| {
            v.as_object().is_some_and(|o| {
                o.len() == 4
                    && o.get("reported") == Some(&json!(false))
                    && o.get("context_notice") == Some(&json!(false))
                    && o.get("model_explicit") == Some(&json!(false))
                    && o.get("revision")
                        .and_then(serde_json::Value::as_u64)
                        .is_some_and(|r| r >= 1)
            })
        })
        || rows.len() != expected.len() + 1
    {
        return false;
    }
    let mut seen = std::collections::HashSet::new();
    expected.iter().enumerate().all(|(k, m)| {
        let [
            Sql::Integer(seq),
            Sql::Text(mid),
            Sql::Integer(time),
            Sql::Text(data),
            Sql::Text(layout),
        ] = rows[k + 1].as_slice()
        else {
            return false;
        };
        *seq == k as i64
            && !mid.is_empty()
            && seen.insert(mid)
            && mid == &m.id
            && *time == m.time
            && matches!((serde_json::from_str::<serde_json::Value>(data), serde_json::to_value(m)),
                (Ok(actual), Ok(want)) if actual == want)
            && serde_json::from_str::<ref_proto::MessageLayoutMeta>(layout)
                .is_ok_and(|meta| meta == ref_proto::compute_layout_meta(k as u64, m))
    })
}

fn matches_disk(rows: &Rows, info: &SessionInfo, expected: &[Message]) -> bool {
    let mut projected = info.clone();
    projected.live = false;
    projected.attached = 0;
    matches_note(rows, &info.id, &info.agent, expected)
        && stored_info(rows).is_some_and(|i| i == projected)
}

/// First round: a one second command. Second round: the answer.
fn slow_tool_handler() -> Handler {
    Arc::new(|n, _| match n {
        0 => Reply::Tools(vec![tool(
            "c1",
            "bash",
            json!({"purpose": "wait", "command": "sleep 1"}),
        )]),
        _ => Reply::Text("done".into()),
    })
}

#[tokio::test]
async fn an_idle_switch_after_history_adds_one_reminder_and_no_model_turn() {
    let rig = rig(text_handler()).await;
    prompt(&rig.hub, &rig.session, "first");
    wait_idle(&rig.session).await;
    rig.events();
    rig.switch(WORKER).await;
    assert_eq!(rig.notes(), [from_to(BUILD, WORKER)]);
    assert!(rig.session.lock().run.is_none());
    assert_eq!(rig.mock.count(), 1, "no LLM request for a reminder");
    let events = rig.events();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, SessionEvent::Message { message } if message.role == Role::User)),
        "{events:?}"
    );

    prompt(&rig.hub, &rig.session, "go");
    wait_idle(&rig.session).await;
    let request = rig.mock.bodies()[1].to_string();
    assert!(request.contains(&from_to(BUILD, WORKER)), "{request}");
}

#[tokio::test]
async fn switching_an_empty_session_only_changes_the_agent() {
    let rig = rig(text_handler()).await;
    rig.switch(WORKER).await;
    rig.switch(REVIEW).await;
    assert_eq!(rig.session.info().agent, REVIEW);
    assert!(messages(&rig.session).is_empty());
    assert!(rig.session.lock().agent_switch.is_none());
    assert!(
        rig.events()
            .iter()
            .all(|e| !matches!(e, SessionEvent::Message { .. }))
    );

    prompt(&rig.hub, &rig.session, "go");
    wait_idle(&rig.session).await;
    assert!(!rig.mock.bodies()[0].to_string().contains(MARKER));
    assert!(rig.notes().is_empty());
}

#[tokio::test]
async fn switching_to_the_current_agent_adds_nothing() {
    let rig = rig(text_handler()).await;
    rig.switch(BUILD).await;
    assert!(rig.notes().is_empty());
}

#[tokio::test]
async fn quick_switches_share_one_reminder() {
    let rig = rig_with_history(text_handler()).await;
    rig.switch(WORKER).await;
    let id = rig.reminder_id();
    rig.switch(REVIEW).await;
    assert_eq!(rig.notes(), [from_to(BUILD, REVIEW)]);
    assert_eq!(rig.reminder_id(), id, "updated in place");
    let replaced = rig.events().into_iter().any(|e| {
        matches!(e, SessionEvent::Message { message } if message.id == id && message.raw_text() == from_to(BUILD, REVIEW))
    });
    assert!(replaced, "clients get the new text under the same id");
}

fn frozen_live(
    rig: &Rig,
    s: &Arc<Session>,
    agent: &str,
    has_switch: bool,
) -> Option<(SessionInfo, Vec<Message>)> {
    let sid = &rig.session.id;
    let opts = &rig.hub.opts;
    let work = opts.data_dir.parent()?.join("work");
    if !Arc::ptr_eq(&rig.hub.session(sid)?, s)
        || rig.conn.kill.is_cancelled()
        || rig.hub.shutdown.is_cancelled()
        || !opts.is_mock
        || opts.retry_limit != Some(1)
        || opts.home.is_some()
        || opts.config_dir.is_some()
        || opts.state_dir.is_some()
    {
        return None;
    }
    {
        let c = rig.conn.lock();
        if !c.hello || c.readonly || c.watch_all || c.watch.contains(sid) || !c.fg.contains(sid) {
            return None;
        }
    }
    let st = s.lock();
    let i = &st.info;
    if &s.id != sid
        || &i.id != sid
        || !i.live
        || i.attached != 1
        || i.agent != agent
        || i.cwd != work.to_str()?
        || i.goal.is_some()
        || i.closed_at.is_some()
        || st.closed
        || !pinned_config(&st.cfg, &work, &rig.mock.url)
        || st.cfg.model.as_ref() != Some(&i.model)
        || i.status != SessionStatus::Idle
        || i.busy_since.is_some()
        || i.last_error.is_some()
        || st.run.is_some()
        || !st.queue.is_empty()
        || st.window_start_seq != 0
        || st.agent_switch.is_some() != has_switch
    {
        return None;
    }
    Some((i.clone(), st.messages.clone()))
}

fn one_reply(mock: &Mock) -> bool {
    let bodies = mock.bodies();
    let [body] = bodies.as_slice() else {
        return false;
    };
    let prompt = body["messages"].to_string();
    mock.count() == 1
        && mock.titles().is_empty()
        && body["model"] == "m"
        && prompt.contains("Git repository: no")
        && prompt.contains("switch-inner-rule")
        && prompt.contains("switch-inner-skill")
        && !prompt.contains("switch-outer-rule")
        && !prompt.contains("switch-outer-skill")
}

fn same_messages(a: &[Message], b: &[Message]) -> bool {
    matches!((serde_json::to_value(a), serde_json::to_value(b)), (Ok(x), Ok(y)) if x == y)
}

fn collect_events(rig: &Rig, events: &mut Vec<SessionEvent>) -> Result<(), &'static str> {
    for frame in rig.conn.out.drain() {
        match frame {
            ServerFrame::Event { session_id, event } if session_id == rig.session.id => {
                events.push(event);
            }
            ServerFrame::Event { .. } => return Err("event.sid"),
            // A full connection gets its Attach conflict warning as a Toast.
            ServerFrame::Toast { .. } => return Err("event.toast"),
            _ => {}
        }
    }
    Ok(())
}

const CONFLICT: &str = "保存冲突，本次更改仅在内存。请先复制未保存内容，勿关闭或更新。";

struct SwitchSample {
    info: SessionInfo,
    messages: Vec<Message>,
    disk: Rows,
    events: Vec<SessionEvent>,
}

async fn sample_switch(
    rig: &Rig,
    agent: &str,
    answered: &[Message],
    prior: Option<&Message>,
) -> Result<SwitchSample, &'static str> {
    let s = &rig.session;
    let first = prior.is_none();
    let req = Request::SetAgent {
        session_id: s.id.clone(),
        agent: agent.into(),
    };
    let reply = api::handle(&rig.hub, &rig.conn, req)
        .await
        .map_err(|_| if first { "B.entry" } else { "C.entry" })?;
    let (info, messages) =
        frozen_live(rig, s, agent, true).ok_or(if first { "B.live" } else { "C.live" })?;
    if reply["session"]["agent"] != agent || reply["session"]["id"].as_str() != Some(s.id.as_str())
    {
        return Err("switch.reply");
    }
    let [_, _, note] = messages.as_slice() else {
        return Err("switch.length");
    };
    if !same_messages(&messages[..2], answered)
        || note.role != Role::User
        || note.source != MessageSource::Reminder
        || note.id.is_empty()
        || answered.iter().any(|m| m.id == note.id)
        || note.time_end.is_some()
        || note.model.is_some()
        || note.agent.is_some()
        || note.usage.is_some()
        || note.error.is_some()
        || note.goal_context.is_some()
        || !matches!(note.parts.as_slice(), [Part::Text { text, time }]
            if *text == from_to(BUILD, agent) && (!first || *time == note.time))
        || prior.is_some_and(|b| note.id != b.id || note.time != b.time)
    {
        return Err(if first { "B.reminder" } else { "C.reminder" });
    }

    let mut events = Vec::new();
    collect_events(rig, &mut events)?;
    let disk = disk_after(rig)
        .await
        .ok_or(if first { "B.read" } else { "C.read" })?;
    collect_events(rig, &mut events)?;
    let [SessionEvent::Message { message }, rest @ ..] = events.as_slice() else {
        return Err("switch.message");
    };
    // Keep any early watcher notice in this same batch. The two Info frames
    // on creation and the single Info on replacement are not interchangeable.
    let n = if first { 2 } else { 1 };
    if !same_messages(std::slice::from_ref(message), &messages[2..])
        || rest.len() < n
        || !rest[..n]
            .iter()
            .all(|e| matches!(e, SessionEvent::Info { info: i } if i == &info))
        || !(rest.len() == n
            || (!first
                && matches!(&rest[n..],
            [SessionEvent::Error { text }] if text == CONFLICT)))
    {
        return Err(if first { "B.events" } else { "C.events" });
    }
    if !one_reply(&rig.mock) {
        return Err("switch.turn");
    }
    Ok(SwitchSample {
        info,
        messages,
        disk,
        events,
    })
}

async fn switch_trial(rig: &Rig) -> Result<(), &'static str> {
    let Rig {
        hub,
        conn,
        session: s,
        mock,
    } = rig;
    let sid = &s.id;
    let (_, initial) = frozen_live(rig, s, BUILD, false).ok_or("fixture.live")?;
    if !initial.is_empty() || mock.count() != 0 || !mock.titles().is_empty() {
        return Err("fixture.history");
    }
    // This trial excludes the asynchronous title writer, not the real Prompt route.
    s.lock().title_started = true;
    let req = Request::Prompt {
        session_id: sid.clone(),
        text: "first".into(),
        images: vec![],
    };
    let reply = api::handle(hub, conn, req).await.map_err(|_| "A.entry")?;
    tokio::time::timeout(TIMEOUT, wait_idle(s))
        .await
        .map_err(|_| "A.timeout")?;
    let (a_info, answered) = frozen_live(rig, s, BUILD, false).ok_or("A.live")?;
    let [human, assistant] = answered.as_slice() else {
        return Err("A.length");
    };
    if reply["queued"] != false
        || reply["message_id"].as_str() != Some(human.id.as_str())
        || human.role != Role::User
        || human.source != MessageSource::Human
        || !matches!(human.parts.as_slice(), [Part::Text { text, .. }] if text == "first")
        || assistant.role != Role::Assistant
        || assistant.agent.as_deref() != Some(BUILD)
        || assistant.model.as_ref() != Some(&a_info.model)
        || assistant.time_end.is_none()
        || assistant.error.is_some()
        || human.error.is_some()
        || assistant.id == human.id
        || !matches!(assistant.parts.as_slice(), [Part::Text { text, .. }] if text == "ok")
        || !one_reply(mock)
    {
        return Err("A.answer");
    }
    let mut turn = Vec::new();
    collect_events(rig, &mut turn)?;
    let a = disk_after(rig).await.ok_or("A.read")?;
    collect_events(rig, &mut turn)?;
    if !matches_disk(&a, &a_info, &answered) {
        return Err("A.disk");
    }
    if turn
        .iter()
        .any(|e| matches!(e, SessionEvent::Error { .. } | SessionEvent::Closed))
        || !answered.iter().all(|m| {
            turn.iter().any(|e| {
                matches!(e, SessionEvent::Message { message }
                if same_messages(std::slice::from_ref(message), std::slice::from_ref(m)))
            })
        })
    {
        return Err("A.events");
    }

    // Never send C until a separate reader has seen the committed B preimage.
    let b = sample_switch(rig, WORKER, &answered, None).await?;
    if !matches_disk(&b.disk, &b.info, &b.messages) || b.disk[1..3] != a[1..] {
        return Err("B.disk");
    }
    let mut c = sample_switch(rig, REVIEW, &answered, Some(&b.messages[2])).await?;
    let close = Request::Close {
        session_id: sid.clone(),
    };
    if c.disk == b.disk {
        // The DB can signal the watcher before the first drain or after the
        // barrier. No second notification is required (or accepted).
        let notified = tokio::time::timeout(TIMEOUT, async {
            while c.events.len() == 2 {
                tokio::time::sleep(Duration::from_millis(10)).await;
                collect_events(rig, &mut c.events)?;
            }
            Ok::<_, &'static str>(())
        })
        .await;
        let result = api::handle(hub, conn, close).await;
        let mut rejected = Vec::new();
        collect_events(rig, &mut rejected)?;
        let after = disk_after(rig).await.ok_or("rejected.read")?;
        collect_events(rig, &mut rejected)?;
        if result.is_ok() {
            return Err("C.stale_without_rejection");
        }
        notified.map_err(|_| "C.watcher_timeout")??;
        if !matches!(&c.events[2..], [SessionEvent::Error { text }] if text == CONFLICT) {
            return Err("C.watcher");
        }
        if !result.is_err_and(|e| e.message == CONFLICT) || !rejected.is_empty() {
            return Err("rejected.close");
        }
        let (kept, draft) = frozen_live(rig, s, REVIEW, true).ok_or("rejected.live")?;
        if kept != c.info
            || !same_messages(&draft, &c.messages)
            || after != b.disk
            || !one_reply(mock)
        {
            return Err("rejected.draft");
        }
        return Err("C.persisted_B_conflict");
    }

    // A checked final save must not be able to turn a partial C into a pass.
    if !matches_disk(&c.disk, &c.info, &c.messages)
        || c.disk[1..3] != b.disk[1..3]
        || c.disk[3][..3] != b.disk[3][..3]
    {
        return Err("C.partial_or_wrong_disk");
    }
    if c.events.len() != 2 {
        return Err("C.unexpected_conflict");
    }
    api::handle(hub, conn, close)
        .await
        .map_err(|_| "close.entry")?;
    let mut closed = Vec::new();
    collect_events(rig, &mut closed)?;
    let closed_info = s.info();
    let unsubscribed = {
        let state = conn.lock();
        !state.fg.contains(sid) && !state.watch.contains(sid) && !state.watch_all
    };
    if !s.lock().closed
        || closed_info.closed_at.is_none()
        || closed_info.agent != REVIEW
        || &closed_info.id != sid
        || hub.session(sid).is_some()
        || !unsubscribed
    {
        return Err("close.retire");
    }
    let saved = disk_after(rig).await.ok_or("close.read")?;
    collect_events(rig, &mut closed)?;
    if !matches!(closed.as_slice(), [SessionEvent::Closed])
        || !matches_disk(&saved, &closed_info, &c.messages)
        || saved[1..] != c.disk[1..]
    {
        return Err("close.confirm");
    }

    let reply = api::handle(hub, conn, attach_request(s, None))
        .await
        .map_err(|_| "attach.entry")?;
    let snap: SessionSnapshot =
        serde_json::from_value(reply["snapshot"].clone()).map_err(|_| "attach.decode")?;
    let new = hub.session(sid).ok_or("attach.missing")?;
    let (info, live) = frozen_live(rig, &new, REVIEW, false).ok_or("attach.live")?;
    if Arc::ptr_eq(s, &new)
        || snap.info != info
        || snap.more_before
        || snap.start_seq != 0
        || snap.total_messages != 3
        || !snap.queued.is_empty()
        || !same_messages(&snap.messages, &c.messages)
        || !same_messages(&live, &c.messages)
    {
        return Err("attach.snapshot");
    }
    let mut attached = Vec::new();
    collect_events(rig, &mut attached)?;
    let reopened = disk_after(rig).await.ok_or("attach.read")?;
    collect_events(rig, &mut attached)?;
    if !matches!(attached.as_slice(), [SessionEvent::Info { info: i }] if i == &info)
        || !matches_disk(&reopened, &info, &c.messages)
        || reopened[1..] != c.disk[1..]
        || !one_reply(mock)
    {
        return Err("attach.confirm");
    }
    Ok(())
}

#[tokio::test]
async fn persisted_switch_reopens_once() {
    let rig = pinned_switch_rig().await;
    let result = switch_trial(&rig).await;
    let closed = stop_switch_hub(&rig.hub).await;
    drop(rig);
    // The public Store call and mock do not expose worker joins. Run with a
    // process deadline and retire the disposable tree externally, never here.
    assert!(closed, "fixture.close");
    if let Err(stage) = result {
        panic!("{stage}");
    }
}

#[tokio::test]
async fn switching_back_removes_the_reminder() {
    let rig = rig_with_history(text_handler()).await;
    rig.switch(WORKER).await;
    let id = rig.reminder_id();
    rig.events();
    rig.switch(BUILD).await;
    assert!(rig.notes().is_empty());
    let removed = rig
        .events()
        .into_iter()
        .any(|e| matches!(e, SessionEvent::Removed { message_id } if message_id == id));
    assert!(removed);
}

#[tokio::test]
async fn an_answered_reminder_is_not_rewritten() {
    let rig = rig_with_history(text_handler()).await;
    rig.switch(WORKER).await;
    prompt(&rig.hub, &rig.session, "go");
    wait_idle(&rig.session).await;
    rig.switch(REVIEW).await;
    assert_eq!(
        rig.notes(),
        [from_to(BUILD, WORKER), from_to(WORKER, REVIEW)]
    );
}

#[tokio::test]
async fn a_switch_during_a_run_is_told_before_the_next_request() {
    let rig = rig(slow_tool_handler()).await;
    prompt(&rig.hub, &rig.session, "go");
    rig.wait_running().await;
    rig.switch(WORKER).await;
    assert!(
        rig.notes().is_empty(),
        "not written while the run is active"
    );
    wait_idle(&rig.session).await;

    assert_eq!(rig.notes(), [from_to(BUILD, WORKER)]);
    let bodies = rig.mock.bodies();
    assert!(!bodies[0].to_string().contains(MARKER));
    assert!(bodies[1].to_string().contains(&from_to(BUILD, WORKER)));
    // The reminder and the new agent's tools reach the model in the same request.
    let has_tool = |body: &serde_json::Value, name: &str| {
        body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["function"]["name"] == name)
    };
    assert!(has_tool(&bodies[0], "create_session"), "build can spawn");
    assert!(!has_tool(&bodies[1], "create_session"), "worker cannot");
    // The reminder comes after the tool result and before the answer.
    let roles: Vec<(Role, MessageSource)> = messages(&rig.session)
        .iter()
        .map(|m| (m.role, m.source.clone()))
        .collect();
    assert_eq!(
        roles.iter().filter(|(r, _)| *r == Role::Assistant).count(),
        2
    );
    assert_eq!(roles.last().unwrap().0, Role::Assistant);
    assert_eq!(roles[roles.len() - 2].1, MessageSource::Reminder);
}

#[tokio::test]
async fn quick_switches_during_a_run_leave_one_reminder_or_none() {
    let rig = rig(slow_tool_handler()).await;
    prompt(&rig.hub, &rig.session, "go");
    rig.wait_running().await;
    rig.switch(WORKER).await;
    rig.switch(REVIEW).await;
    wait_idle(&rig.session).await;
    assert_eq!(rig.notes(), [from_to(BUILD, REVIEW)]);

    let back = self::rig(slow_tool_handler()).await;
    prompt(&back.hub, &back.session, "go");
    back.wait_running().await;
    back.switch(WORKER).await;
    back.switch(BUILD).await;
    wait_idle(&back.session).await;
    assert!(back.notes().is_empty());
    assert!(!back.mock.bodies()[1].to_string().contains(MARKER));
}

#[tokio::test]
async fn a_switch_just_before_the_run_ends_is_recorded_without_a_new_turn() {
    let rig = rig(Arc::new(|_, _| Reply::Hang("thinking".into()))).await;
    prompt(&rig.hub, &rig.session, "go");
    let m = rig.mock.bodies.clone();
    wait_until("request sent", TIMEOUT, move || {
        !m.lock().unwrap().is_empty()
    })
    .await;
    rig.switch(WORKER).await;
    let abort = Request::Abort {
        session_id: rig.session.id.clone(),
    };
    api::handle(&rig.hub, &rig.conn, abort).await.unwrap();
    wait_idle(&rig.session).await;
    assert_eq!(rig.notes(), [from_to(BUILD, WORKER)]);
    assert_eq!(
        rig.mock.count(),
        1,
        "the reminder did not start another turn"
    );
}

impl Rig {
    async fn undo(&self, message_id: Option<String>) {
        let req = Request::Undo {
            session_id: self.session.id.clone(),
            message_id,
        };
        api::handle(&self.hub, &self.conn, req).await.unwrap();
    }
}

#[tokio::test]
async fn undoing_the_reminder_makes_the_next_switch_start_from_the_agent_the_model_saw() {
    let rig = rig_with_history(text_handler()).await;
    rig.switch(WORKER).await;
    prompt(&rig.hub, &rig.session, "second");
    wait_idle(&rig.session).await;
    let id = rig.reminder_id();
    rig.undo(Some(id)).await;
    assert!(rig.notes().is_empty());

    // The model last saw the build agent, whatever the agent is now.
    rig.switch(REVIEW).await;
    assert_eq!(rig.notes(), [from_to(BUILD, REVIEW)]);
}

#[tokio::test]
async fn undoing_back_to_the_agent_the_model_saw_leaves_no_pending_switch() {
    let rig = rig_with_history(text_handler()).await;
    rig.switch(WORKER).await;
    let id = rig.reminder_id();
    rig.undo(Some(id)).await;
    rig.switch(BUILD).await;
    assert!(rig.notes().is_empty());
    assert!(rig.session.lock().agent_switch.is_none());
}

#[tokio::test]
async fn undoing_the_whole_conversation_forgets_the_switch() {
    let rig = rig_with_history(text_handler()).await;
    rig.switch(WORKER).await;
    rig.undo(None).await;
    assert!(messages(&rig.session).is_empty());
    rig.switch(REVIEW).await;
    assert!(rig.notes().is_empty());
    assert_eq!(rig.session.info().agent, REVIEW);
}

#[tokio::test]
async fn a_switch_during_manual_compaction_is_told_after_the_summary() {
    let rig = rig_with_history(Arc::new(|n, _| match n {
        0 => Reply::Text("answer".into()),
        1 => Reply::Text("## Goal\n- summary".into()),
        _ => Reply::Text("later".into()),
    }))
    .await;
    let gate = Arc::new(tokio::sync::Notify::new());
    let g = gate.clone();
    ref_server::engine::start_custom_run(
        &rig.hub,
        &rig.session,
        move |hub, s, cancel| async move {
            g.notified().await;
            ref_server::compaction::manual(hub, s, cancel).await;
        },
    )
    .unwrap();
    rig.switch(WORKER).await;
    assert!(
        rig.notes().is_empty(),
        "not written while the run is active"
    );
    gate.notify_one();
    wait_idle(&rig.session).await;

    let msgs = messages(&rig.session);
    let last = msgs.last().unwrap();
    assert_eq!(last.source, MessageSource::Reminder);
    assert_eq!(last.raw_text(), from_to(BUILD, WORKER));
    assert_eq!(msgs[msgs.len() - 2].source, MessageSource::Compaction);
    assert_eq!(rig.notes().len(), 1);

    prompt(&rig.hub, &rig.session, "next");
    wait_idle(&rig.session).await;
    let request = rig.mock.bodies()[2].to_string();
    assert!(request.contains("summary") && request.contains(&from_to(BUILD, WORKER)));
}

#[tokio::test]
async fn a_second_switch_in_the_same_run_adds_a_second_reminder() {
    let rig = rig(Arc::new(|n, _| match n {
        0 | 1 => Reply::Tools(vec![tool(
            &format!("c{n}"),
            "bash",
            json!({"purpose": "wait", "command": "sleep 1"}),
        )]),
        _ => Reply::Text("done".into()),
    }))
    .await;
    prompt(&rig.hub, &rig.session, "go");
    rig.wait_running().await;
    rig.switch(WORKER).await;
    // The first reminder is written before the second request; its tool runs next.
    wait_session(&rig.session, "first reminder told", |s| {
        let msgs = s.lock().messages.clone();
        msgs.iter().any(|m| m.source == MessageSource::Reminder)
            && msgs.iter().any(|m| {
                m.parts.iter().any(|p| {
                    matches!(p, ref_proto::Part::Tool { call_id, state: ToolState::Running, .. } if call_id == "c1")
                })
            })
    })
    .await;
    rig.switch(REVIEW).await;
    wait_idle(&rig.session).await;
    assert_eq!(
        rig.notes(),
        [from_to(BUILD, WORKER), from_to(WORKER, REVIEW)]
    );
    assert!(
        rig.mock.bodies()[2]
            .to_string()
            .contains(&from_to(WORKER, REVIEW))
    );
}

#[tokio::test]
async fn a_pending_switch_is_not_persisted() {
    let rig = rig(slow_tool_handler()).await;
    prompt(&rig.hub, &rig.session, "go");
    rig.wait_running().await;
    rig.switch(WORKER).await;
    assert!(rig.session.lock().agent_switch.is_some());

    // What a reload would see: the new agent, but no reminder and no memory of the switch.
    let saved = rig.session.persisted();
    assert_eq!(saved.info.agent, WORKER);
    assert!(
        saved
            .messages
            .iter()
            .all(|m| m.source != MessageSource::Reminder)
    );
    let cfg = rig.session.lock().cfg.clone();
    let reloaded = ref_server::session::Session::new(saved.info, saved.messages, cfg, false, false);
    assert!(reloaded.lock().agent_switch.is_none());
    wait_idle(&rig.session).await;
}

// Each continuation owns a fresh pinned rig. Unlike switch_trial, a stale C is
// only a failed prerequisite here: never try to repair or probe it with Close.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Continuation {
    BackFromWorker,
    BackFromReview,
    UndoReminder,
    UndoHuman,
    NextTurn,
    ReopenUnanswered,
}

async fn observe(
    rig: &Rig,
    info: SessionInfo,
    messages: Vec<Message>,
    read_error: &'static str,
    disk_error: &'static str,
) -> Result<SwitchSample, &'static str> {
    let mut events = Vec::new();
    collect_events(rig, &mut events)?;
    let disk = disk_after(rig).await.ok_or(read_error)?;
    collect_events(rig, &mut events)?;
    if !matches_disk(&disk, &info, &messages) {
        return Err(disk_error);
    }
    Ok(SwitchSample {
        info,
        messages,
        disk,
        events,
    })
}

async fn answered_turn(
    rig: &Rig,
    agent: &str,
    prompt: &str,
    prefix: &[Message],
) -> Result<SwitchSample, &'static str> {
    let s = &rig.session;
    let req = Request::Prompt {
        session_id: s.id.clone(),
        text: prompt.into(),
        images: vec![],
    };
    let reply = api::handle(&rig.hub, &rig.conn, req)
        .await
        .map_err(|_| "turn.entry")?;
    tokio::time::timeout(TIMEOUT, wait_idle(s))
        .await
        .map_err(|_| "turn.timeout")?;
    let (info, messages) = frozen_live(rig, s, agent, !prefix.is_empty()).ok_or("turn.live")?;
    if messages.len() != prefix.len() + 2 || !same_messages(&messages[..prefix.len()], prefix) {
        return Err("turn.history");
    }
    let [human, answer] = &messages[prefix.len()..] else {
        return Err("turn.length");
    };
    if reply["queued"] != false
        || reply["message_id"].as_str() != Some(human.id.as_str())
        || human.role != Role::User
        || human.source != MessageSource::Human
        || human.error.is_some()
        || !matches!(human.parts.as_slice(), [Part::Text { text, .. }] if text == prompt)
        || answer.role != Role::Assistant
        || answer.agent.as_deref() != Some(agent)
        || answer.model.as_ref() != Some(&info.model)
        || answer.time_end.is_none()
        || answer.error.is_some()
        || !matches!(answer.parts.as_slice(),
            [Part::Text { text, .. }] if text == "ok")
    {
        return Err("turn.answer");
    }
    let turn = observe(rig, info, messages, "turn.read", "turn.disk").await?;
    if turn.events.iter().any(|e| {
        matches!(
            e,
            SessionEvent::Error { .. }
                | SessionEvent::Closed
                | SessionEvent::Removed { .. }
                | SessionEvent::Reset { .. }
        )
    }) || !turn.messages[prefix.len()..].iter().all(|m| {
        turn.events.iter().any(|e| {
            matches!(e, SessionEvent::Message { message }
                if same_messages(std::slice::from_ref(message), std::slice::from_ref(m)))
        })
    }) {
        return Err("turn.events");
    }
    Ok(turn)
}

async fn committed_switch(rig: &Rig, case: Continuation) -> Result<SwitchSample, &'static str> {
    let (_, initial) = frozen_live(rig, &rig.session, BUILD, false).ok_or("fixture.live")?;
    if !initial.is_empty() || rig.mock.count() != 0 || !rig.mock.titles().is_empty() {
        return Err("fixture.history");
    }
    rig.session.lock().title_started = true;
    let a = answered_turn(rig, BUILD, "first", &[]).await?;
    if !one_reply(&rig.mock) {
        return Err("A.request");
    }
    let b = sample_switch(rig, WORKER, &a.messages, None).await?;
    if !matches_disk(&b.disk, &b.info, &b.messages) || b.disk[1..3] != a.disk[1..] {
        return Err("B.disk");
    }
    if case == Continuation::BackFromWorker {
        return Ok(b); // Positive control: no rewrite required.
    }
    let c = sample_switch(rig, REVIEW, &a.messages, Some(&b.messages[2])).await?;
    if c.disk == b.disk {
        return Err("C.still_B");
    }
    if !matches_disk(&c.disk, &c.info, &c.messages)
        || c.disk[1..3] != b.disk[1..3]
        || c.disk[3][..3] != b.disk[3][..3]
    {
        return Err("C.partial_or_wrong_disk");
    }
    if c.events.len() != 2 {
        return Err("C.unexpected_conflict");
    }
    Ok(c)
}

async fn reopen_after(rig: &Rig, before: &SwitchSample) -> Result<Arc<Session>, &'static str> {
    let Rig {
        hub,
        conn,
        session: old,
        mock,
    } = rig;
    let sid = &old.id;
    let agent = &before.info.agent;
    api::handle(
        hub,
        conn,
        Request::Close {
            session_id: sid.clone(),
        },
    )
    .await
    .map_err(|_| "close.entry")?;
    let info = old.info();
    let unsubscribed = {
        let c = conn.lock();
        !c.fg.contains(sid) && !c.watch.contains(sid) && !c.watch_all
    };
    if !old.lock().closed
        || info.closed_at.is_none()
        || &info.id != sid
        || &info.agent != agent
        || hub.session(sid).is_some()
        || !unsubscribed
    {
        return Err("close.retire");
    }
    let closed = observe(
        rig,
        info,
        before.messages.clone(),
        "close.read",
        "close.disk",
    )
    .await?;
    if !matches!(closed.events.as_slice(), [SessionEvent::Closed])
        || closed.disk[1..] != before.disk[1..]
        || !one_reply(mock)
    {
        return Err("close.confirm");
    }
    let reply = api::handle(hub, conn, attach_request(old, None))
        .await
        .map_err(|_| "attach.entry")?;
    let snap: SessionSnapshot =
        serde_json::from_value(reply["snapshot"].clone()).map_err(|_| "attach.decode")?;
    let new = hub.session(sid).ok_or("attach.missing")?;
    let (info, messages) = frozen_live(rig, &new, agent, false).ok_or("attach.live")?;
    if Arc::ptr_eq(old, &new)
        || snap.info != info
        || snap.more_before
        || snap.start_seq != 0
        || snap.total_messages != before.messages.len() as u64
        || !snap.queued.is_empty()
        || !snap.layout_metas.is_empty()
        || snap.last_compaction_seq.is_some()
        || !same_messages(&snap.messages, &before.messages)
        || !same_messages(&messages, &before.messages)
    {
        return Err("attach.snapshot");
    }
    let open = observe(rig, info, messages, "attach.read", "attach.disk").await?;
    if !matches!(open.events.as_slice(), [SessionEvent::Info { info }] if info == &open.info)
        || open.disk[1..] != before.disk[1..]
        || !one_reply(mock)
    {
        return Err("attach.confirm");
    }
    Ok(new)
}

async fn undo_switch(
    rig: &Rig,
    c: &SwitchSample,
    explicit: bool,
) -> Result<SwitchSample, &'static str> {
    let id = explicit.then(|| c.messages[2].id.clone());
    let req = undo_request(&rig.session, id);
    let reply = api::handle(&rig.hub, &rig.conn, req)
        .await
        .map_err(|_| "undo.entry")?;
    let restored = if explicit { "" } else { "first" };
    if reply["text"] != restored || reply["images"] != json!([]) {
        return Err("undo.restore");
    }
    // Removing just r leaves a pending switch from Assistant(A), not a change of agent.
    let (info, live) = frozen_live(rig, &rig.session, REVIEW, explicit).ok_or("undo.live")?;
    let keep = if explicit { 2 } else { 0 };
    if !same_messages(&live, &c.messages[..keep]) {
        return Err("undo.tail");
    }
    let undo = observe(rig, info, live, "undo.read", "undo.disk").await?;
    if !matches!(undo.events.as_slice(), [SessionEvent::Reset { messages, more_before: false,
        total_messages, start_seq: 0, layout_metas, last_compaction_seq: None },
        SessionEvent::Info { info }] if *total_messages == keep as u64 && layout_metas.is_empty()
            && same_messages(messages, &undo.messages) && info == &undo.info)
        || undo.disk[1..] != c.disk[1..1 + keep]
        || !one_reply(&rig.mock)
    {
        return Err("undo.confirm");
    }
    Ok(undo)
}

async fn switch_after(
    rig: &Rig,
    s: &Arc<Session>,
    agent: &str,
    has_switch: bool,
) -> Result<SwitchSample, &'static str> {
    let req = Request::SetAgent {
        session_id: s.id.clone(),
        agent: agent.into(),
    };
    let reply = api::handle(&rig.hub, &rig.conn, req)
        .await
        .map_err(|_| "switch.entry")?;
    let (info, live) = frozen_live(rig, s, agent, has_switch).ok_or("switch.live")?;
    if !serde_json::from_value::<SessionInfo>(reply["session"].clone()).is_ok_and(|i| i == info) {
        return Err("switch.reply");
    }
    let sample = observe(rig, info, live, "switch.read", "switch.disk").await?;
    if !one_reply(&rig.mock) {
        return Err("switch.turn");
    }
    Ok(sample)
}

async fn delete_and_reopen(
    rig: &Rig,
    before: &SwitchSample,
    case: Continuation,
) -> Result<(), &'static str> {
    let after = if matches!(case, Continuation::UndoReminder | Continuation::UndoHuman) {
        let explicit = case == Continuation::UndoReminder;
        let undo = undo_switch(rig, before, explicit).await?;
        // After default Undo even switching to a third agent must be silent.
        let target = if explicit { BUILD } else { WORKER };
        let back = switch_after(rig, &rig.session, target, false).await?;
        if !matches!(back.events.as_slice(), [SessionEvent::Info { info }] if info == &back.info)
            || !same_messages(&back.messages, &undo.messages)
            || back.disk[1..] != undo.disk[1..]
        {
            return Err("undo.resurrected");
        }
        back
    } else {
        let back = switch_after(rig, &rig.session, BUILD, false).await?;
        if !matches!(back.events.as_slice(), [SessionEvent::Removed { message_id },
            SessionEvent::Info { info: inner }, SessionEvent::Info { info: outer }]
            if message_id == &before.messages[2].id && inner == &back.info && outer == &back.info)
            || !same_messages(&back.messages, &before.messages[..2])
            || back.disk[1..] != before.disk[1..3]
        {
            return Err("back.removed");
        }
        back
    };
    reopen_after(rig, &after).await?;
    Ok(())
}

async fn switch_after_reopen(rig: &Rig, c: &SwitchSample) -> Result<(), &'static str> {
    let new = reopen_after(rig, c).await?;
    let b = switch_after(rig, &new, WORKER, true).await?;
    let [_, _, original, note] = b.messages.as_slice() else {
        return Err("fresh.length");
    };
    if !same_messages(&b.messages[..3], &c.messages)
        || b.disk[1..4] != c.disk[1..]
        || note.id == original.id
        || note.role != Role::User
        || note.source != MessageSource::Reminder
        || note.time_end.is_some()
        || note.model.is_some()
        || note.agent.is_some()
        || note.usage.is_some()
        || note.error.is_some()
        || note.goal_context.is_some()
        || !matches!(note.parts.as_slice(), [Part::Text { text, time }]
            if *text == from_to(REVIEW, WORKER) && *time == note.time)
    {
        return Err("fresh.reminder");
    }
    if !matches!(b.events.as_slice(), [SessionEvent::Message { message },
        SessionEvent::Info { info: inner }, SessionEvent::Info { info: outer }]
        if same_messages(std::slice::from_ref(message), &b.messages[3..])
            && inner == &b.info && outer == &b.info)
    {
        return Err("fresh.events");
    }
    Ok(())
}

fn tool_names(body: &serde_json::Value) -> Option<std::collections::BTreeSet<&str>> {
    let mut names = std::collections::BTreeSet::new();
    for tool in body["tools"].as_array()? {
        let name = tool["function"]["name"].as_str()?;
        if tool["type"] != "function" || name.is_empty() || !names.insert(name) {
            return None;
        }
    }
    Some(names)
}

async fn next_turn(rig: &Rig, c: &SwitchSample) -> Result<(), &'static str> {
    let turn = answered_turn(rig, REVIEW, "second", &c.messages).await?;
    if turn.disk[1..4] != c.disk[1..] {
        return Err("next.history");
    }
    if rig.mock.count() != 2 || !rig.mock.titles().is_empty() {
        return Err("next.count");
    }
    let bodies = rig.mock.bodies();
    let [build, review] = bodies.as_slice() else {
        return Err("next.requests");
    };
    let Some([system, first, answer, last]) = review["messages"].as_array().map(Vec::as_slice)
    else {
        return Err("next.messages");
    };
    let instructions = system["content"].as_str().ok_or("next.system")?;
    if review["model"] != "m"
        || system["role"] != "system"
        || !instructions.contains("Git repository: no")
        || !instructions.contains("switch-inner-rule")
        || !instructions.contains("switch-inner-skill")
        || instructions.contains("switch-outer-rule")
        || instructions.contains("switch-outer-skill")
        || instructions.contains(MARKER)
        || instructions.contains("Agents available for create_session:")
    {
        return Err("next.system");
    }
    // Chat merges consecutive text-only user messages. Compare the entire user
    // content, not occurrences in the serialized request (which includes tools).
    let merged = format!("{}\n\nsecond", from_to(BUILD, REVIEW));
    if build["messages"].to_string().contains(MARKER)
        || first["role"] != "user"
        || first["content"] != "first"
        || answer["role"] != "assistant"
        || answer["content"] != "ok"
        || last["role"] != "user"
        || last["content"] != merged
    {
        return Err("next.content");
    }
    // Worker and review both lack spawn tools. The reminder and the completed
    // assistant's agent above distinguish them; tool absence alone cannot.
    let mut expected = tool_names(build).ok_or("next.build_tools")?;
    let actual = tool_names(review).ok_or("next.review_tools")?;
    if !expected.remove("create_session")
        || !expected.remove("close_session")
        || !expected.remove("resume_session")
        || !actual.contains("read")
        || actual != expected
    {
        return Err("next.tools");
    }
    Ok(())
}

async fn check_continuations(cases: &[Continuation]) {
    let mut failures = Vec::new();
    for &case in cases {
        let rig = pinned_switch_rig().await;
        let (phase, result) = match committed_switch(&rig, case).await {
            Err(stage) => ("precondition_failed.downstream_not_reached", Err(stage)),
            Ok(before) => {
                let result = match case {
                    Continuation::NextTurn => next_turn(&rig, &before).await,
                    Continuation::ReopenUnanswered => switch_after_reopen(&rig, &before).await,
                    _ => delete_and_reopen(&rig, &before, case).await,
                };
                ("downstream", result)
            }
        };
        let stage = result.err().unwrap_or("ok");
        eprintln!("{case:?} {phase}: {stage}");
        // As in T0, only the external runner can retire the disposable tree.
        // Record the public close result separately, even on a failed prerequisite.
        let closed = stop_switch_hub(&rig.hub).await;
        drop(rig);
        eprintln!("{case:?} store.close={closed}");
        if result.is_err() || !closed {
            failures.push((case, phase, stage, ("store.close", closed)));
        }
    }
    if !failures.is_empty() {
        panic!("{failures:?}"); // Only case names, fixed stage keys and booleans.
    }
}

#[tokio::test]
async fn merged_switch_back_and_undo_survive_reopen() {
    use Continuation::*;
    check_continuations(&[BackFromWorker, BackFromReview, UndoReminder, UndoHuman]).await;
}

#[tokio::test]
async fn only_merged_switch_reaches_next_turn() {
    check_continuations(&[Continuation::NextTurn, Continuation::ReopenUnanswered]).await;
}
