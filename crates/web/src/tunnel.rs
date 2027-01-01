//! One browser WebSocket ⇄ one upstream connection. The browser proves it knows the key first
//! (`channel`); the image bridge exchanges authorized get_image results for global same-origin
//! cached links before the pump seals frames for the browser.

mod image_bridge;

pub(crate) use image_bridge::{CappedStr, PendingImage};
use image_bridge::{Direction, Dispatch, ImageBridge, InspectError, inspect};

use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::http::header::{HOST, ORIGIN};
use axum::response::Response;
use futures_util::{SinkExt as _, StreamExt as _};
use ref_client::Ws;
use serde::{Deserialize, Serialize};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::{Instant, MissedTickBehavior};
use tokio_tungstenite::tungstenite::Error as WsError;
use tokio_tungstenite::tungstenite::Message as UpMessage;
use tokio_tungstenite::tungstenite::error::CapacityError;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame as UpCloseFrame, WebSocketConfig};
use tokio_util::sync::CancellationToken;

use crate::channel::{self, BadFrame, Kind, NONCE_LEN, Opener, Sealer};
use crate::guard::{origin_matches_host, text_response};
use crate::routes::AppState;
use crate::token;
use crate::upstream::{MAX_UPSTREAM_MESSAGE, UpstreamRequest};
use crate::ws::{self, BrowserSocket};
/// Same limit as ref-server applies to client messages (prompts carry pasted images).
const MAX_BROWSER_MESSAGE: usize = 64 << 20;
/// Pre-auth WebSocket buffer sizes; widened to `MAX_BROWSER_MESSAGE` after the key handshake.
const PRE_AUTH_BUFFER: usize = 4096;
/// "Internal error": the backend could not be reached or went away.
const CLOSE_BACKEND_UNAVAILABLE: u16 = 1011;
/// "Going away": ref-web is shutting down.
const CLOSE_GOING_AWAY: u16 = 1001;
const SHUTDOWN_REASON: &str = "ref-web is shutting down";
/// Application close codes; the page knows them (`web/src/net/channel.ts`).
const CLOSE_BAD_MESSAGE: u16 = 4400;
const CLOSE_KEY_REJECTED: u16 = 4401;
const CLOSE_HANDSHAKE_TIMEOUT: u16 = 4408;
const CLOSE_UPSTREAM_LIMIT: u16 = 4413;
const CLOSE_BUSY: u16 = 4429;
/// Close reasons are fixed texts: details go to the log, not to a browser that may not know
/// the key.
const REASON_BACKEND_UNAVAILABLE: &str = "backend unavailable";
const REASON_KEY_REJECTED: &str = "key rejected";
const REASON_BAD_HANDSHAKE: &str = "bad handshake";
const REASON_BAD_FRAME: &str = "bad frame";
const REASON_HANDSHAKE_TIMEOUT: &str = "handshake timed out";
/// Unauthenticated tunnels at once; more are refused with 503.
pub const MAX_HANDSHAKES: usize = 16;
pub const MAX_ACTIVE: usize = 16;
pub(crate) const FAST_BYTES: usize = 64 << 10;
pub(crate) const STAGE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_SLOW_WORK: usize = 8;
static SLOW_WORK: Semaphore = Semaphore::const_new(MAX_SLOW_WORK);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);
const CONTROL_TIMEOUT: Duration = Duration::from_secs(60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(90);
/// The handshake messages are tiny.
const MAX_HANDSHAKE_MESSAGE: usize = 1024;
/// Pause before a rejected key is answered: limits guessing on one connection.
const WRONG_KEY_PAUSE: Duration = Duration::from_secs(1);
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// A close reason must fit a control frame (125 bytes) next to the 2-byte code.
const MAX_CLOSE_REASON: usize = 123;

/// How often a tab is pinged, and how long it may stay silent (no frame at all) or refuse
/// data before its connection is dropped.
/// A tab that went away without closing (sleeping laptop, dead network) would otherwise keep
/// its upstream connection, and with it a session subscription, until the TCP stack gives up.
#[derive(Clone, Copy)]
pub struct Heartbeat {
    pub ping_interval: Duration,
    pub pong_timeout: Duration,
}

impl Heartbeat {
    pub const DEFAULT: Heartbeat = Heartbeat {
        ping_interval: Duration::from_secs(30),
        pong_timeout: Duration::from_secs(60),
    };
}

fn pre_auth_config() -> WebSocketConfig {
    WebSocketConfig::default()
        .read_buffer_size(PRE_AUTH_BUFFER)
        .write_buffer_size(PRE_AUTH_BUFFER)
        .max_message_size(Some(MAX_HANDSHAKE_MESSAGE))
        .max_frame_size(Some(MAX_HANDSHAKE_MESSAGE))
}

fn post_auth_config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_write_buffer_size(MAX_UPSTREAM_MESSAGE + 4096)
        .max_message_size(Some(MAX_BROWSER_MESSAGE))
        .max_frame_size(Some(MAX_BROWSER_MESSAGE))
}

pub async fn ws_handler(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let headers = req.headers();
    let origin = headers
        .get(ORIGIN)
        .zip(headers.get(HOST))
        .and_then(|(origin, host)| Some((origin.to_str().ok()?, host.to_str().ok()?)))
        .filter(|(origin, host)| origin_matches_host(origin, host, state.hosts.tls()))
        .filter(|_| {
            headers.get_all(ORIGIN).iter().count() == 1 && headers.get_all(HOST).iter().count() == 1
        })
        .map(|(origin, _)| origin.to_owned());
    let Some(origin) = origin else {
        return text_response(StatusCode::FORBIDDEN, "Forbidden: origin not allowed\n");
    };
    let Ok(permit) = state.handshakes.clone().try_acquire_owned() else {
        return unavailable();
    };
    let upgrade = match ws::prepare_upgrade(req, pre_auth_config()) {
        Ok(pair) => pair,
        Err((status, message)) => return text_response(status, message),
    };
    register_upgrade(state, upgrade, permit, origin)
}

fn unavailable() -> Response {
    text_response(
        StatusCode::SERVICE_UNAVAILABLE,
        "Too many connections are starting\n",
    )
}

fn register_upgrade(
    state: Arc<AppState>,
    (response, pending): (Response, ws::PendingUpgrade),
    permit: OwnedSemaphorePermit,
    origin: String,
) -> Response {
    let tab = state.clone();
    let task = async move {
        if let Some(browser) = wait_upgrade(&tab.shutdown, pending.finish()).await {
            tunnel(tab, browser, permit, origin).await;
        }
    };
    if state.tunnels.try_spawn(&state.shutdown, task) {
        response
    } else {
        unavailable()
    }
}

async fn wait_upgrade(
    shutdown: &CancellationToken,
    finish: impl Future<Output = Option<BrowserSocket>>,
) -> Option<BrowserSocket> {
    tokio::select! {
        biased;
        _ = shutdown.cancelled() => None,
        browser = finish => browser,
    }
}

/// What sealed frame 0 tells the page (it replaces the former `GET /api/info`).
#[derive(Serialize)]
struct Info {
    version: &'static str,
    cwd: String,
    mock: bool,
    cli_server: bool,
    channel_control: bool,
    image_get_v1: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    readonly: bool,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum ControlRequest {
    ConnectUpstream {
        mode: ConnectMode,
        #[serde(default)]
        url: Option<String>,
        #[serde(default)]
        token: Option<String>,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ConnectMode {
    Auto,
    Explicit,
    CliDefault,
}

#[derive(Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum ControlResponse {
    UpstreamReady { cwd: String },
    UpstreamError { error: &'static str },
}

enum ControlOutcome {
    Request(UpstreamRequest),
    InvalidTarget,
    BrowserClosed,
    BadFrame,
    Shutdown,
    ShutdownWritingBrowser,
}

fn seal_control(sealer: &mut Sealer, response: &ControlResponse) -> UpMessage {
    let bytes = serde_json::to_vec(response).expect("plain data serialises");
    UpMessage::Binary(sealer.seal(Kind::Binary, &bytes).into())
}

// Endpoint::url_with_token appends a separate, literal query parameter. Do not let an
// embedded credential win over it, or a delimiter turn that parameter into something else.
pub(crate) fn valid_target(url: &str, token: Option<&str>) -> bool {
    let unsafe_char = |c: char| c.is_control() || c.is_whitespace();
    if url.contains(['#', '\\'])
        || url.contains(unsafe_char)
        || token.is_some_and(|s| s.contains(['&', '#']) || s.contains(unsafe_char))
    {
        return false;
    }
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    let authority = rest.split(['/', '?']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    scheme.eq_ignore_ascii_case(parsed.scheme())
        && matches!(parsed.scheme(), "ws" | "wss")
        && parsed.has_host()
        && !parsed
            .query_pairs()
            .any(|(key, _)| key.eq_ignore_ascii_case("token"))
}

fn parse_control_frame(opener: &mut Opener, wire: &[u8]) -> Result<ControlOutcome, BadFrame> {
    let (kind, plain) = opener.open(wire)?;
    if kind != Kind::Binary {
        return Err(BadFrame);
    }
    let ControlRequest::ConnectUpstream { mode, url, token } =
        serde_json::from_slice(&plain).map_err(|_| BadFrame)?;
    let request = match (mode, url, token) {
        (ConnectMode::CliDefault, None, None) => UpstreamRequest::CliDefault,
        (ConnectMode::Auto, None, None) => UpstreamRequest::Auto,
        (ConnectMode::Explicit, Some(url), token) if valid_target(&url, token.as_deref()) => {
            UpstreamRequest::Explicit { url, token }
        }
        _ => return Ok(ControlOutcome::InvalidTarget),
    };
    Ok(ControlOutcome::Request(request))
}

async fn await_upstream_request(
    state: &AppState,
    browser: &mut BrowserSocket,
    opener: &mut Opener,
) -> ControlOutcome {
    let heartbeat = state.heartbeat;
    let mut ticker = tokio::time::interval_at(
        Instant::now() + heartbeat.ping_interval,
        heartbeat.ping_interval,
    );
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut last_heard = Instant::now();
    loop {
        tokio::select! {
            biased;
            _ = state.shutdown.cancelled() => return ControlOutcome::Shutdown,
            _ = ticker.tick() => {
                if last_heard.elapsed() >= heartbeat.pong_timeout {
                    tracing::debug!("browser went silent before connect_upstream, dropping it");
                    return ControlOutcome::BrowserClosed;
                }
                let ping = UpMessage::Ping(Bytes::new());
                if let Err(stop) = send_to_browser(browser, ping, state).await {
                    return match stop {
                        WriteStop::Cancelled { started: false } => ControlOutcome::Shutdown,
                        WriteStop::Cancelled { started: true } => ControlOutcome::ShutdownWritingBrowser,
                        WriteStop::Io | WriteStop::TimedOut => ControlOutcome::BrowserClosed,
                    };
                }
            }
            frame = browser.recv() => {
                let message = match frame {
                    Some(Ok(UpMessage::Close(_))) | None => return ControlOutcome::BrowserClosed,
                    Some(Err(e)) => {
                        tracing::debug!("browser read failed before connect_upstream: {e}");
                        return ControlOutcome::BrowserClosed;
                    }
                    Some(Ok(message)) => message,
                };
                last_heard = Instant::now();
                match message {
                    UpMessage::Ping(_) | UpMessage::Pong(_) | UpMessage::Frame(_) => continue,
                    UpMessage::Text(_) => return ControlOutcome::BadFrame,
                    UpMessage::Close(_) => return ControlOutcome::BrowserClosed,
                    UpMessage::Binary(wire) => match parse_control_frame(opener, &wire) {
                        Ok(outcome) => return outcome,
                        Err(BadFrame) => return ControlOutcome::BadFrame,
                    },
                }
            }
        }
    }
}

async fn tunnel(
    state: Arc<AppState>,
    mut browser: BrowserSocket,
    handshake_slot: OwnedSemaphorePermit,
    origin: String,
) {
    let Some((mut sealer, opener, readonly)) = authenticate(&state, &mut browser).await else {
        return;
    };

    let client_cwd = if readonly {
        String::new()
    } else {
        state.cwd.clone()
    };
    let info = Info {
        version: ref_proto::APP_VERSION,
        cwd: client_cwd,
        mock: state.upstream.is_mock(),
        cli_server: state.upstream.is_cli_server(),
        channel_control: true,
        image_get_v1: true,
        readonly,
    };
    let info = serde_json::to_vec(&info).expect("plain data serialises");
    let frame_zero = UpMessage::Binary(sealer.seal(Kind::Text, &info).into());
    if let Err(stop) = send_to_browser(&mut browser, frame_zero, &state).await {
        stop.close_if_unstarted(&mut browser).await;
        return;
    }
    let Ok(active) = state.active.clone().try_acquire_owned() else {
        close_browser(&mut browser, CLOSE_BUSY, "bridge busy").await;
        return;
    };
    drop(handshake_slot);
    admitted(state, browser, origin, readonly, sealer, opener).await;
    // The inner future (including both sockets) has already been dropped.
    drop(active);
}

async fn admitted(
    state: Arc<AppState>,
    mut browser: BrowserSocket,
    origin: String,
    readonly: bool,
    mut sealer: Sealer,
    mut opener: Opener,
) {
    browser.set_config(|config| *config = post_auth_config());
    let control = await_upstream_request(&state, &mut browser, &mut opener);
    let Ok(control) = tokio::time::timeout(CONTROL_TIMEOUT, control).await else {
        return;
    };
    let request = match control {
        ControlOutcome::Request(req) => Ok(req),
        ControlOutcome::InvalidTarget => Err("Expected a ws:// or wss:// URL and separate token."),
        ControlOutcome::BrowserClosed | ControlOutcome::ShutdownWritingBrowser => return,
        ControlOutcome::BadFrame => {
            close_browser(&mut browser, CLOSE_BAD_MESSAGE, REASON_BAD_FRAME).await;
            return;
        }
        ControlOutcome::Shutdown => {
            close_browser(&mut browser, CLOSE_GOING_AWAY, SHUTDOWN_REASON).await;
            return;
        }
    };

    let connect_fut = async {
        let request = request?;
        if readonly {
            match request {
                UpstreamRequest::Explicit { .. } => {
                    Err("Read-only observer cannot switch backend.")
                }
                UpstreamRequest::CliDefault | UpstreamRequest::Auto => state
                    .upstream
                    .connect_observer()
                    .await
                    .map_err(|_| "Observer unavailable: no running backend or invalid token."),
            }
        } else {
            state
                .upstream
                .connect_for(request)
                .await
                .map_err(|_| REASON_BACKEND_UNAVAILABLE)
        }
    };
    let upstream = tokio::select! {
        biased;
        _ = state.shutdown.cancelled() => {
            close_browser(&mut browser, CLOSE_GOING_AWAY, SHUTDOWN_REASON).await;
            return;
        }
        r = tokio::time::timeout(CONNECT_TIMEOUT, connect_fut) => {
            r.unwrap_or(Err(REASON_BACKEND_UNAVAILABLE))
        }
    };
    let mut upstream = match upstream {
        Ok(ws) => ws,
        Err(error) => {
            tracing::warn!("backend connection failed: {error}");
            let err_frame = seal_control(&mut sealer, &ControlResponse::UpstreamError { error });
            if let Err(stop) = send_to_browser(&mut browser, err_frame, &state).await {
                stop.close_if_unstarted(&mut browser).await;
                return;
            }
            close_browser(
                &mut browser,
                CLOSE_BACKEND_UNAVAILABLE,
                REASON_BACKEND_UNAVAILABLE,
            )
            .await;
            return;
        }
    };
    let ready = seal_control(
        &mut sealer,
        &ControlResponse::UpstreamReady {
            cwd: if readonly {
                String::new()
            } else {
                state.cwd.clone()
            },
        },
    );
    if let Err(stop) = send_to_browser(&mut browser, ready, &state).await {
        finish(&mut browser, &mut upstream, stop.writing_browser()).await;
        return;
    }
    let mut images = ImageBridge::new(state.images.clone(), origin, readonly);
    let ended = pump(
        &state,
        &mut browser,
        &mut upstream,
        sealer,
        &mut opener,
        &mut images,
    )
    .await;
    // Abort any pending conversion workers before the closing handshake.
    drop(images);
    finish(&mut browser, &mut upstream, ended).await;
}

async fn finish(browser: &mut BrowserSocket, upstream: &mut Ws, ended: Ended) {
    match ended {
        Ended::BrowserClosed | Ended::ShutdownWritingBrowser => {
            close_upstream(upstream).await;
        }
        Ended::BadFrame => {
            close_upstream(upstream).await;
            close_browser(browser, CLOSE_BAD_MESSAGE, REASON_BAD_FRAME).await;
        }
        Ended::UpstreamLimit => {
            close_browser(browser, CLOSE_UPSTREAM_LIMIT, "upstream limit").await;
        }
        Ended::UpstreamClosed(close) => {
            let (code, reason) = close.unwrap_or((
                CLOSE_BACKEND_UNAVAILABLE,
                "backend connection closed".to_string(),
            ));
            close_browser(browser, code, &reason).await;
        }
        Ended::Shutdown => {
            close_upstream(upstream).await;
            close_browser(browser, CLOSE_GOING_AWAY, SHUTDOWN_REASON).await;
        }
        Ended::ShutdownWritingUpstream => {
            close_browser(browser, CLOSE_GOING_AWAY, SHUTDOWN_REASON).await;
        }
    }
}

/// Why a handshake did not succeed.
enum Reject {
    /// The browser is gone; nothing to answer.
    Gone,
    /// Not the messages of the handshake.
    Malformed,
    KeyRejected,
}

/// The key handshake. On success, returns the channel; otherwise the browser has been told
/// and the tunnel ends. The backend is not touched before this succeeds.
async fn authenticate(
    state: &AppState,
    browser: &mut BrowserSocket,
) -> Option<(Sealer, Opener, bool)> {
    let mut writing_hello = false;
    let outcome = tokio::select! {
        biased;
        _ = state.shutdown.cancelled() => None,
        r = tokio::time::timeout(
            state.handshake_timeout,
            handshake(state, browser, &mut writing_hello),
        ) => Some(r),
    };
    if writing_hello {
        return None;
    }
    let Some(outcome) = outcome else {
        close_browser(browser, CLOSE_GOING_AWAY, SHUTDOWN_REASON).await;
        return None;
    };
    match outcome {
        Ok(Ok(channel)) => return Some(channel),
        Ok(Err(Reject::Gone)) => {}
        Ok(Err(Reject::Malformed)) => {
            close_browser(browser, CLOSE_BAD_MESSAGE, REASON_BAD_HANDSHAKE).await;
        }
        Ok(Err(Reject::KeyRejected)) => {
            tokio::time::sleep(WRONG_KEY_PAUSE).await;
            close_browser(browser, CLOSE_KEY_REJECTED, REASON_KEY_REJECTED).await;
        }
        Err(_) => {
            close_browser(browser, CLOSE_HANDSHAKE_TIMEOUT, REASON_HANDSHAKE_TIMEOUT).await;
        }
    }
    None
}

async fn handshake(
    state: &AppState,
    browser: &mut BrowserSocket,
    writing_hello: &mut bool,
) -> Result<(Sealer, Opener, bool), Reject> {
    let sn = token::random_bytes::<NONCE_LEN>();
    let hello = channel::hello_json(state.key.salt(), &sn);
    *writing_hello = true;
    browser
        .send(UpMessage::text(hello))
        .await
        .map_err(|_| Reject::Gone)?;
    *writing_hello = false;
    let auth = loop {
        match browser.recv().await {
            Some(Ok(UpMessage::Text(text))) if text.len() <= MAX_HANDSHAKE_MESSAGE => break text,
            Some(Ok(UpMessage::Ping(_) | UpMessage::Pong(_))) => {}
            Some(Ok(UpMessage::Close(_))) | None => return Err(Reject::Gone),
            Some(Err(WsError::Capacity(_))) | Some(Ok(_)) => return Err(Reject::Malformed),
            Some(Err(_)) => return Err(Reject::Gone),
        }
    };
    let (cn, mac) = channel::parse_auth(auth.as_str()).ok_or(Reject::Malformed)?;
    let root = state.key.root();
    if root.verify_auth(&sn, &cn, &mac) {
        let (sealer, opener) = root.server_channel(&sn, &cn);
        return Ok((sealer, opener, false));
    }
    if let Some(obs) = &state.observer_key {
        let obs_root = obs.root();
        if obs_root.verify_auth(&sn, &cn, &mac) {
            let (sealer, opener) = obs_root.server_channel(&sn, &cn);
            return Ok((sealer, opener, true));
        }
    }
    tracing::debug!("a browser presented the wrong key");
    Err(Reject::KeyRejected)
}

enum Ended {
    BrowserClosed,
    /// The browser sent something that does not open.
    BadFrame,
    /// The close code and reason the backend sent, if any.
    UpstreamClosed(Option<(u16, String)>),
    UpstreamLimit,
    Shutdown,
    ShutdownWritingUpstream,
    ShutdownWritingBrowser,
}

impl From<InspectError> for Ended {
    fn from(error: InspectError) -> Self {
        match error {
            InspectError::BadFrame => Self::BadFrame,
            InspectError::Limit => Self::UpstreamLimit,
        }
    }
}

/// Liveness is independent of the browser and of individual RPC deadlines.
/// A matching Pong may interleave with fragments; this is not a FIN deadline.
pub(crate) struct Probe {
    serial: u64,
    last_data: Instant,
    outstanding: Option<(u64, Instant)>,
}

impl Probe {
    pub(crate) fn new(now: Instant) -> Self {
        Self {
            serial: 0,
            last_data: now,
            outstanding: None,
        }
    }

    pub(crate) fn due(&self) -> Instant {
        match self.outstanding {
            None => self.last_data + Heartbeat::DEFAULT.ping_interval,
            Some((_, sent)) => sent + Heartbeat::DEFAULT.pong_timeout,
        }
    }

    pub(crate) fn tick(&mut self, now: Instant) -> Result<UpMessage, ()> {
        if self.outstanding.is_some() {
            return Err(());
        }
        self.serial = self.serial.wrapping_add(1);
        self.outstanding = Some((self.serial, now));
        Ok(UpMessage::Ping(self.serial.to_be_bytes().to_vec().into()))
    }

    pub(crate) fn received(&mut self, msg: &UpMessage, now: Instant) {
        let matched = matches!(
            (msg, self.outstanding),
            (UpMessage::Pong(data), Some((serial, _))) if data.as_ref() == serial.to_be_bytes()
        );
        if matched || msg.is_text() || msg.is_binary() {
            self.last_data = now;
            self.outstanding = None;
        }
    }
}

/// Acquire before spawning, not inside the blocking pool. Cancellation cannot
/// free a slot while the detached worker is still retaining a message.
pub(crate) async fn slow<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, BadFrame> {
    let permit = SLOW_WORK.acquire().await.map_err(|_| BadFrame)?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        work()
    })
    .await
    .map_err(|_| BadFrame)
}

struct PumpHeart {
    ticker: tokio::time::Interval,
    last_heard: Instant,
    deferred: Option<UpMessage>,
}

impl PumpHeart {
    async fn ping(&self, browser: &mut BrowserSocket, state: &AppState) -> Result<(), Ended> {
        if self.last_heard.elapsed() >= state.heartbeat.pong_timeout {
            return Err(Ended::BrowserClosed);
        }
        send_to_browser(browser, UpMessage::Ping(Bytes::new()), state)
            .await
            .map_err(WriteStop::writing_browser)
    }
}

fn stage_deadline() -> Instant {
    Instant::now() + STAGE_TIMEOUT
}

async fn await_stage<T>(
    browser: &mut BrowserSocket,
    state: &AppState,
    wait: impl Future<Output = Result<T, BadFrame>>,
    heart: &mut PumpHeart,
    deadline: Instant,
    observer_unconfirmed: bool,
) -> Result<T, Ended> {
    tokio::pin!(wait);
    loop {
        tokio::select! {
            biased;
            _ = state.shutdown.cancelled() => return Err(Ended::Shutdown),
            _ = tokio::time::sleep_until(deadline) => return Err(Ended::UpstreamLimit),
            result = &mut wait => return result.map_err(|_| Ended::BadFrame),
            _ = heart.ticker.tick() => {
                tokio::time::timeout_at(deadline, heart.ping(browser, state))
                    .await.map_err(|_| Ended::BrowserClosed)??;
            }
            frame = browser.recv(), if heart.deferred.is_none() => {
                heart.last_heard = Instant::now();
                match frame {
                    Some(Ok(UpMessage::Ping(_) | UpMessage::Pong(_))) => {}
                    Some(Ok(UpMessage::Close(_))) | None | Some(Err(_)) => {
                        return Err(Ended::BrowserClosed);
                    }
                    Some(Ok(_)) if observer_unconfirmed => return Err(Ended::BadFrame),
                    Some(Ok(message)) => heart.deferred = Some(message),
                }
            }
        }
    }
}

async fn upstream_reply(
    state: &AppState,
    browser: &mut BrowserSocket,
    images: &mut ImageBridge,
    heart: &mut PumpHeart,
    message: UpMessage,
) -> Result<Option<UpMessage>, Ended> {
    let dispatch = images
        .begin_response(message)
        .map_err(|_| Ended::BadFrame)?;
    match dispatch {
        Dispatch::Done(reply) => Ok(reply),
        Dispatch::Inspect {
            message,
            observer_hello,
        } => {
            let inspected = if message.len() > FAST_BYTES {
                await_stage(
                    browser,
                    state,
                    slow(move || inspect(message, observer_hello)),
                    heart,
                    stage_deadline(),
                    observer_hello,
                )
                .await??
            } else {
                inspect(message, observer_hello)?
            };
            Ok(images.apply(inspected)?)
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum WriteStop {
    Cancelled { started: bool },
    TimedOut,
    Io,
}

impl WriteStop {
    fn writing_upstream(self) -> Ended {
        match self {
            Self::Cancelled { started: false } => Ended::Shutdown,
            Self::Cancelled { started: true } => Ended::ShutdownWritingUpstream,
            Self::TimedOut | Self::Io => Ended::UpstreamClosed(None),
        }
    }

    fn writing_browser(self) -> Ended {
        match self {
            Self::Cancelled { started: false } => Ended::Shutdown,
            Self::Cancelled { started: true } => Ended::ShutdownWritingBrowser,
            Self::TimedOut | Self::Io => Ended::BrowserClosed,
        }
    }

    async fn close_if_unstarted(self, browser: &mut BrowserSocket) {
        if let Self::Cancelled { started: false } = self {
            close_browser(browser, CLOSE_GOING_AWAY, SHUTDOWN_REASON).await;
        }
    }
}

async fn write_until(
    shutdown: &CancellationToken,
    deadline: Instant,
    send: impl Future<Output = Result<(), WsError>>,
) -> Result<(), WriteStop> {
    // Even the first poll may have buffered a frame awaiting flush.
    let mut started = false;
    let result = tokio::select! {
        biased;
        _ = shutdown.cancelled() => None,
        _ = tokio::time::sleep_until(deadline) => Some(Err(WriteStop::TimedOut)),
        result = async {
            started = true;
            send.await
        } => Some(result.map_err(|_| WriteStop::Io)),
    };
    result.unwrap_or(Err(WriteStop::Cancelled { started }))
}

async fn send_upstream(
    state: &AppState,
    upstream: &mut Ws,
    message: UpMessage,
) -> Result<(), WriteStop> {
    let send = upstream.send(message);
    #[cfg(all(test, windows))]
    let send = tests::observe_write(send);
    write_until(
        &state.shutdown,
        Instant::now() + state.heartbeat.pong_timeout,
        send,
    )
    .await
}

/// Copies frames both ways until one side ends. Pings from either side are answered by
/// the connection itself and not forwarded. The browser is pinged on its own schedule.
async fn pump(
    state: &AppState,
    browser: &mut BrowserSocket,
    upstream: &mut Ws,
    mut sealer: Sealer,
    opener: &mut Opener,
    images: &mut ImageBridge,
) -> Ended {
    let heartbeat = state.heartbeat;
    let mut ticker = tokio::time::interval_at(
        Instant::now() + heartbeat.ping_interval,
        heartbeat.ping_interval,
    );
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut heart = PumpHeart {
        ticker,
        last_heard: Instant::now(),
        deferred: None,
    };
    let mut probe = Probe::new(Instant::now());
    loop {
        if state.shutdown.is_cancelled() {
            return Ended::Shutdown;
        }
        // A deferred browser frame is next, before polling either peer or the jobs.
        // The bounded ordinary-id table only survives a successful upstream
        // write. Its final reply is complete data and resets any old probe.
        let probing = !images.awaiting_rpc();
        let direction = if let Some(message) = heart.deferred.take() {
            Direction::Upstream(message)
        } else {
            tokio::select! {
                _ = state.shutdown.cancelled() => return Ended::Shutdown,
                _ = heart.ticker.tick() => {
                    if let Err(ended) = heart.ping(browser, state).await {
                        return ended;
                    }
                    continue;
                }
                _ = tokio::time::sleep_until(probe.due()), if probing => {
                    let Ok(ping) = probe.tick(Instant::now()) else {
                        return Ended::UpstreamClosed(None);
                    };
                    if let Err(stop) = send_upstream(state, upstream, ping).await {
                        return stop.writing_upstream();
                    }
                    continue;
                }
                frame = browser.recv() => {
                    heart.last_heard = Instant::now();
                    match frame {
                        Some(Ok(UpMessage::Close(_))) | None | Some(Err(_)) => {
                            return Ended::BrowserClosed;
                        }
                        Some(Ok(message)) => Direction::Upstream(message),
                    }
                }
                frame = upstream.next() => {
                    let message = match frame {
                        Some(Ok(UpMessage::Close(close))) => {
                            return Ended::UpstreamClosed(close.map(close_code_and_reason));
                        }
                        Some(Ok(message)) => message,
                        Some(Err(WsError::Capacity(CapacityError::MessageTooLong { .. }))) => {
                            return Ended::UpstreamLimit;
                        }
                        _ => return Ended::UpstreamClosed(None),
                    };
                    probe.received(&message, Instant::now());
                    if !message.is_binary() && !message.is_text() {
                        continue;
                    }
                    match upstream_reply(state, browser, images, &mut heart, message).await {
                        Ok(Some(reply)) => Direction::Browser(reply),
                        Ok(None) => continue,
                        Err(ended) => return ended,
                    }
                }
                reply = images.completed() => match reply {
                    Ok(reply) => Direction::Browser(reply),
                    Err(BadFrame) => return Ended::BadFrame,
                },
            }
        };
        let reply = match direction {
            Direction::Browser(reply) => reply,
            Direction::Upstream(message) => {
                let forward = match to_upstream(opener, message) {
                    Ok(Some(forward)) => forward,
                    Ok(None) => continue,
                    Err(BadFrame) => return Ended::BadFrame,
                };
                match images.request(forward) {
                    Err(BadFrame) => return Ended::BadFrame,
                    Ok(Direction::Browser(reply)) => reply,
                    Ok(Direction::Upstream(request)) => {
                        if let Err(stop) = send_upstream(state, upstream, request).await {
                            return stop.writing_upstream();
                        }
                        continue;
                    }
                }
            }
        };
        if state.shutdown.is_cancelled() {
            return Ended::Shutdown;
        }
        let wire = if reply.len() > FAST_BYTES {
            let work = slow(move || {
                let wire = to_browser(&mut sealer, reply);
                (sealer, wire)
            });
            match await_stage(
                browser,
                state,
                work,
                &mut heart,
                stage_deadline(),
                images.awaiting_observer_hello(),
            )
            .await
            {
                Ok((next, wire)) => {
                    sealer = next;
                    wire
                }
                Err(ended) => return ended,
            }
        } else {
            to_browser(&mut sealer, reply)
        };
        if let Some(wire) = wire
            && let Err(stop) = send_to_browser(browser, wire, state).await
        {
            return stop.writing_browser();
        }
    }
}

async fn send_to_browser(
    browser: &mut BrowserSocket,
    message: UpMessage,
    state: &AppState,
) -> Result<(), WriteStop> {
    write_until(
        &state.shutdown,
        Instant::now() + state.heartbeat.pong_timeout,
        browser.send(message),
    )
    .await
}

async fn close_upstream(upstream: &mut Ws) {
    let _ = tokio::time::timeout(CLOSE_TIMEOUT, upstream.close(None)).await;
}

/// Opens what the browser sent. After the handshake every data message is a sealed binary one.
fn to_upstream(opener: &mut Opener, message: UpMessage) -> Result<Option<UpMessage>, BadFrame> {
    match message {
        UpMessage::Binary(wire) => {
            let (kind, plain) = opener.open(&wire)?;
            Ok(Some(match kind {
                Kind::Text => UpMessage::text(String::from_utf8(plain).map_err(|_| BadFrame)?),
                Kind::Binary => UpMessage::Binary(plain.into()),
            }))
        }
        UpMessage::Text(_) => Err(BadFrame),
        UpMessage::Ping(_) | UpMessage::Pong(_) | UpMessage::Close(_) | UpMessage::Frame(_) => {
            Ok(None)
        }
    }
}

fn to_browser(sealer: &mut Sealer, message: UpMessage) -> Option<UpMessage> {
    let wire = match message {
        UpMessage::Text(text) => sealer.seal(Kind::Text, text.as_bytes()),
        UpMessage::Binary(bytes) => sealer.seal(Kind::Binary, &bytes),
        UpMessage::Ping(_) | UpMessage::Pong(_) | UpMessage::Close(_) | UpMessage::Frame(_) => {
            return None;
        }
    };
    Some(UpMessage::Binary(wire.into()))
}

fn close_code_and_reason(close: UpCloseFrame) -> (u16, String) {
    match u16::from(close.code) {
        CLOSE_BAD_MESSAGE
        | CLOSE_KEY_REJECTED
        | CLOSE_HANDSHAKE_TIMEOUT
        | CLOSE_UPSTREAM_LIMIT
        | CLOSE_BUSY => (
            CLOSE_BACKEND_UNAVAILABLE,
            REASON_BACKEND_UNAVAILABLE.to_owned(),
        ),
        code => (code, close.reason.to_string()),
    }
}

async fn close_browser(browser: &mut BrowserSocket, code: u16, reason: &str) {
    let reason: String = reason
        .chars()
        .scan(0, |len, c| {
            *len += c.len_utf8();
            (*len <= MAX_CLOSE_REASON).then_some(c)
        })
        .collect();
    let frame = UpCloseFrame {
        code: CloseCode::from(code),
        reason: reason.into(),
    };
    let mut sent = false;
    let close = async {
        browser.send(UpMessage::Close(Some(frame))).await?;
        sent = true;
        // Drain in-flight frames so dropping the socket won't reset TCP on Windows.
        // A suspended tab may not read our Close until after we exit.
        loop {
            match browser.recv().await.transpose()? {
                None | Some(UpMessage::Close(_)) => return Ok::<_, WsError>(()),
                Some(_) => {}
            }
        }
    };
    match tokio::time::timeout(CLOSE_TIMEOUT, close).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => tracing::debug!(code, %e, "browser close failed"),
        Err(_) if sent => tracing::debug!(code, "browser close reply timed out"),
        Err(_) => tracing::warn!(code, "browser close timed out"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel::{SALT_LEN, auth_json, parse_hello};
    use crate::guard::HostPolicy;
    use crate::key::Key;
    use crate::routes::TunnelGroup;
    use crate::upstream::Upstream;
    use axum::Router;
    use axum::routing::get;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream};
    use tokio::net::TcpListener;
    use tokio::sync::oneshot;
    use tokio::time::timeout;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
    use tokio_tungstenite::tungstenite::handshake::client::Request as ClientRequest;

    const TEST_HEARTBEAT: Heartbeat = Heartbeat {
        ping_interval: Duration::from_millis(50),
        pong_timeout: Duration::from_millis(500),
    };
    const LOOPBACK: &str = "127.0.0.1";
    const WAIT: Duration = Duration::from_secs(10);
    /// Several pong timeouts: a healthy tab must stay connected for this long.
    const HEALTHY_FOR: Duration = Duration::from_millis(1500);

    /// Enough data to fill the socket buffers of a tab that does not read.
    const FLOOD_MESSAGES: usize = 256;
    const FLOOD_MESSAGE_BYTES: usize = 1 << 20;
    /// How often a busy tab sends something.
    const BUSY_TAB_SENDS_EVERY: Duration = Duration::from_millis(50);

    /// A backend that reports (once) when its connection ends.
    async fn upstream_that_reports_close() -> (String, oneshot::Receiver<()>) {
        let listener = TcpListener::bind(format!("{LOOPBACK}:0")).await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let (closed_tx, closed_rx) = oneshot::channel();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            while let Some(Ok(message)) = ws.next().await {
                if message.is_close() {
                    break;
                }
            }
            closed_tx.send(()).unwrap();
        });
        (url, closed_rx)
    }

    /// Like `upstream_that_reports_close`, but the backend also sends `FLOOD_MESSAGES` large
    /// binary frames as soon as the tab connects.
    async fn flooding_upstream_that_reports_close() -> (String, oneshot::Receiver<()>) {
        let listener = TcpListener::bind(format!("{LOOPBACK}:0")).await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let (closed_tx, closed_rx) = oneshot::channel();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let (mut sink, mut source) = ws.split();
            tokio::spawn(async move {
                for _ in 0..FLOOD_MESSAGES {
                    let chunk = vec![0u8; FLOOD_MESSAGE_BYTES];
                    if sink.send(UpMessage::Binary(chunk.into())).await.is_err() {
                        return;
                    }
                }
            });
            while let Some(Ok(message)) = source.next().await {
                if message.is_close() {
                    break;
                }
            }
            closed_tx.send(()).unwrap();
        });
        (url, closed_rx)
    }

    const TEST_KEY: &str = "a key for the tunnel tests";

    fn test_state(upstream_url: String) -> AppState {
        AppState {
            key: Key::new(TEST_KEY.to_string(), [3; SALT_LEN]),
            images: Arc::new(crate::image_get::ImageStore::new()),
            observer_key: None,
            handshakes: Arc::new(Semaphore::new(MAX_HANDSHAKES)),
            active: Arc::new(Semaphore::new(MAX_ACTIVE)),
            handshake_timeout: HANDSHAKE_TIMEOUT,
            hosts: HostPolicy::new(LOOPBACK, 0, false),
            cwd: "/tmp/ref-web-tunnel-test".to_string(),
            upstream: Upstream::explicit(upstream_url, None, None),
            heartbeat: TEST_HEARTBEAT,
            shutdown: CancellationToken::new(),
            tunnels: TunnelGroup::new(),
        }
    }

    /// Serves the tunnel route alone; returns the page address.
    async fn serve_tunnel(upstream_url: String) -> String {
        let state = Arc::new(test_state(upstream_url));
        let app = Router::new()
            .route("/ws", get(ws_handler))
            .with_state(state);
        let listener = TcpListener::bind(format!("{LOOPBACK}:0")).await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        address.to_string()
    }

    type Tab = tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >;

    /// A tab that has signed in and read `frame_zero`, before sending `connect_upstream`.
    async fn sign_in_control(address: &str) -> (Tab, Sealer, Opener, serde_json::Value) {
        let mut request = format!("ws://{address}/ws").into_client_request().unwrap();
        request
            .headers_mut()
            .insert(ORIGIN, format!("http://{address}").parse().unwrap());
        let (mut tab, _) = tokio_tungstenite::connect_async(request).await.unwrap();
        let hello = tab.next().await.unwrap().unwrap().into_text().unwrap();
        let (salt, sn) = parse_hello(hello.as_str()).unwrap();
        let root = crate::channel::Root::derive(TEST_KEY.as_bytes(), &salt);
        let cn = [9; NONCE_LEN];
        tab.send(UpMessage::text(auth_json(&cn, &root.auth_mac(&sn, &cn))))
            .await
            .unwrap();
        let (sealer, mut opener) = root.client_channel(&sn, &cn);
        let frame_zero = loop {
            match tab.next().await.unwrap().unwrap() {
                UpMessage::Binary(wire) => {
                    let (kind, plain) = opener.open(&wire).unwrap();
                    assert_eq!(kind, Kind::Text);
                    break serde_json::from_slice(&plain).unwrap();
                }
                UpMessage::Ping(_) | UpMessage::Pong(_) => continue,
                other => panic!("expected frame_zero, got {other:?}"),
            }
        };
        (tab, sealer, opener, frame_zero)
    }

    /// A tab that has signed in and completed the `connect_upstream` handshake;
    /// `Sealer` seals what it sends.
    async fn open_tab(address: &str) -> (Tab, Sealer) {
        let (mut tab, mut sealer, mut opener, _) = sign_in_control(address).await;
        let wire = sealer.seal(
            Kind::Binary,
            br#"{"op":"connect_upstream","mode":"cli_default"}"#,
        );
        tab.send(UpMessage::Binary(wire.into())).await.unwrap();
        loop {
            match tab.next().await.unwrap().unwrap() {
                UpMessage::Binary(wire) => {
                    let (kind, plain) = opener.open(&wire).unwrap();
                    assert_eq!(kind, Kind::Binary);
                    let reply: serde_json::Value = serde_json::from_slice(&plain).unwrap();
                    assert_eq!(reply["op"], "upstream_ready");
                    break;
                }
                UpMessage::Ping(_) | UpMessage::Pong(_) => continue,
                other => panic!("expected upstream_ready, got {other:?}"),
            }
        }
        (tab, sealer)
    }

    #[test]
    fn probe_requires_complete_data_or_a_matching_pong() {
        let start = Instant::now();
        let mut probe = Probe::new(start);
        let ping = probe.tick(probe.due()).unwrap();
        let deadline = probe.due();
        probe.received(&UpMessage::Pong(Bytes::new()), deadline);
        probe.received(&ping, deadline);
        assert_eq!(probe.due(), deadline);
        let UpMessage::Ping(bytes) = ping else {
            unreachable!()
        };
        probe.received(&UpMessage::Pong(bytes.clone()), deadline);
        assert!(probe.due() > deadline);
        probe.tick(probe.due()).unwrap();
        probe.received(&UpMessage::text("done"), probe.due());
        probe.tick(probe.due()).unwrap();
        let resumed = probe.due();
        probe.received(&UpMessage::Pong(bytes), resumed);
        assert_eq!(probe.due(), resumed);
        assert!(probe.tick(probe.due()).is_err());
        for code in [4400_u16, 4401, 4408, 4413, 4429] {
            let close = UpCloseFrame {
                code: CloseCode::from(code),
                reason: "not from bridge".into(),
            };
            assert_eq!(close_code_and_reason(close).0, 1011);
        }
    }

    async fn check_write_priority() {
        let stop = CancellationToken::new();
        stop.cancel();
        let never = async { panic!("polled after cancellation") };
        let result = write_until(&stop, Instant::now() - WAIT, never).await;
        assert_eq!(result, Err(WriteStop::Cancelled { started: false }));
        let stop = CancellationToken::new();
        let ready = std::future::ready(Ok(()));
        let result = write_until(&stop, Instant::now() - WAIT, ready).await;
        assert_eq!(result, Err(WriteStop::TimedOut));

        let stop = CancellationToken::new();
        let (started, pending) = oneshot::channel();
        let (release, resume) = oneshot::channel();
        let send = async {
            started.send(()).unwrap();
            resume.await.unwrap();
            panic!("resumed a cancelled write");
        };
        let cancel = async {
            pending.await.unwrap();
            release.send(()).unwrap();
            stop.cancel();
        };
        let (_, result) = tokio::join!(cancel, write_until(&stop, Instant::now() + WAIT, send));
        assert_eq!(result, Err(WriteStop::Cancelled { started: true }));

        let stop = CancellationToken::new();
        let io = async { Err(WsError::Io(std::io::ErrorKind::BrokenPipe.into())) };
        let failure = write_until(&stop, Instant::now() + WAIT, io).await;
        stop.cancel();
        assert_eq!(failure, Err(WriteStop::Io));
        let result = write_until(
            &CancellationToken::new(),
            Instant::now(),
            std::future::pending(),
        )
        .await;
        assert_eq!(result, Err(WriteStop::TimedOut));
        assert!(matches!(
            WriteStop::TimedOut.writing_upstream(),
            Ended::UpstreamClosed(None)
        ));
        assert!(matches!(
            WriteStop::Io.writing_browser(),
            Ended::BrowserClosed
        ));
    }

    type TestPipe = tokio::io::Join<tokio::io::DuplexStream, tokio::io::DuplexStream>;
    type TestPage = tokio_tungstenite::WebSocketStream<TestPipe>;

    fn upgrade_request() -> ClientRequest {
        let mut request = format!("ws://{LOOPBACK}/ws").into_client_request().unwrap();
        request
            .headers_mut()
            .insert(ORIGIN, format!("http://{LOOPBACK}").parse().unwrap());
        request
    }

    async fn narrow_client(
        request: ClientRequest,
        mut down_read: DuplexStream,
        up_write: DuplexStream,
    ) -> Result<TestPage, WsError> {
        // Tungstenite rejects a handshake split into too many tiny reads.
        // Coalesce only the HTTP head; leave even the first WS byte in the
        // real one-byte pipe so it still blocks the server's frame write.
        let (head_read, mut head_write) = tokio::io::duplex(PRE_AUTH_BUFFER);
        let client = tokio_tungstenite::client_async(request, tokio::io::join(head_read, up_write));
        let relay = async move {
            let mut head = Vec::with_capacity(PRE_AUTH_BUFFER);
            loop {
                head.push(down_read.read_u8().await?);
                if head.ends_with(b"\r\n\r\n") {
                    head_write.write_all(&head).await?;
                    return Ok(down_read);
                }
                if head.len() == PRE_AUTH_BUFFER {
                    return Err(WsError::Io(std::io::ErrorKind::InvalidData.into()));
                }
            }
        };
        let ((mut page, _response), down_read) = tokio::try_join!(client, relay)?;
        *page.get_mut().reader_mut() = down_read;
        Ok(page)
    }

    async fn test_upgrade<F>(
        window: usize,
        handler: impl Fn(Request) -> F + Send + 'static,
    ) -> Result<TestPage, WsError>
    where
        F: Future<Output = Response> + Send + 'static,
    {
        let (up_read, up_write) = tokio::io::duplex(FAST_BYTES);
        let (down_read, down_write) = tokio::io::duplex(window);
        let server = tokio::io::join(up_read, down_write);
        tokio::spawn(async move {
            let service = hyper::service::service_fn(move |req: Request<hyper::body::Incoming>| {
                let response = handler(req.map(|_| axum::body::Body::empty()));
                async move { Ok::<_, std::convert::Infallible>(response.await) }
            });
            hyper::server::conn::http1::Builder::new()
                .serve_connection(hyper_util::rt::TokioIo::new(server), service)
                .with_upgrades()
                .await
                .unwrap();
        });
        let request = upgrade_request();
        if window == 1 {
            return narrow_client(request, down_read, up_write).await;
        }
        let client = tokio::io::join(down_read, up_write);
        tokio_tungstenite::client_async(request, client)
            .await
            .map(|(page, _)| page)
    }

    async fn test_page(state: Arc<AppState>, window: usize) -> TestPage {
        test_upgrade(window, move |req| ws_handler(State(state.clone()), req))
            .await
            .unwrap()
    }

    // A single byte of any server frame (even Ping) proves the write is pending.
    async fn narrow_page(state: Arc<AppState>) -> TestPage {
        test_page(state, 1).await
    }

    async fn sealed_reply(page: &mut TestPage, opener: &mut Opener) -> serde_json::Value {
        loop {
            match page.next().await.unwrap().unwrap() {
                UpMessage::Binary(wire) => {
                    break serde_json::from_slice(&opener.open(&wire).unwrap().1).unwrap();
                }
                UpMessage::Ping(_) => page.flush().await.unwrap(),
                UpMessage::Pong(_) => continue,
                other => panic!("expected sealed reply, got {other:?}"),
            }
        }
    }

    async fn pump_page(state: &Arc<AppState>, window: usize) -> (TestPage, Sealer, Opener) {
        let mut page = test_page(state.clone(), window).await;
        let hello = page.next().await.unwrap().unwrap().into_text().unwrap();
        let (_, sn) = parse_hello(&hello).unwrap();
        let cn = [9; NONCE_LEN];
        let root = state.key.root();
        let auth = auth_json(&cn, &root.auth_mac(&sn, &cn));
        page.send(UpMessage::text(auth)).await.unwrap();
        let (mut sealer, mut opener) = root.client_channel(&sn, &cn);
        let info = sealed_reply(&mut page, &mut opener).await;
        assert_eq!(info["channel_control"], true);
        let wire = sealer.seal(
            Kind::Binary,
            br#"{"op":"connect_upstream","mode":"cli_default"}"#,
        );
        page.send(UpMessage::binary(wire)).await.unwrap();
        let ready = sealed_reply(&mut page, &mut opener).await;
        assert_eq!(ready["op"], "upstream_ready");
        (page, sealer, opener)
    }

    async fn narrow_pump(state: &Arc<AppState>) -> (TestPage, Sealer, Opener) {
        pump_page(state, 1).await
    }

    async fn buffered_pump(state: &Arc<AppState>) -> (TestPage, Sealer, Opener) {
        pump_page(state, FAST_BYTES * 2).await
    }

    type Backend = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;

    async fn accept_backend(listener: &TcpListener) -> Backend {
        let stream = listener.accept().await.unwrap().0;
        tokio_tungstenite::accept_async(stream).await.unwrap()
    }

    async fn blocked_browser_write(ping: bool) {
        let listener = TcpListener::bind((LOOPBACK, 0)).await.unwrap();
        let mut state = test_state(format!("ws://{}", listener.local_addr().unwrap()));
        if !ping {
            state.heartbeat = Heartbeat::DEFAULT;
        }
        let state = Arc::new(state);
        let ((page, _, _), mut backend) =
            tokio::join!(narrow_pump(&state), accept_backend(&listener));
        if !ping {
            backend.send(UpMessage::text("data")).await.unwrap();
        }
        let mut raw = page.into_inner();
        assert_eq!(raw.read_u8().await.unwrap(), if ping { 0x89 } else { 0x82 });
        state.shutdown.cancel();
        state.tunnels.close();
        let close = backend.next().await.unwrap().unwrap();
        assert!(close.is_close());
        let mut rest = Vec::new();
        raw.read_to_end(&mut rest).await.unwrap();
        assert!(rest.is_empty(), "resumed the half-written frame");
        state.tunnels.wait().await;
        assert_eq!(state.active.available_permits(), MAX_ACTIVE);
    }

    async fn bind_test_image(
        http: &Arc<AppState>,
        page: &mut TestPage,
        sealer: &mut Sealer,
        opener: &mut Opener,
        backend: &mut Backend,
    ) -> (String, String) {
        use serde_json::json;

        let hello = json!({"id":1,"op":"hello"});
        let image = json!({"id":2,"op":"get_image","session_id":"s","image_id":"m:0:0"});
        let gif = "R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==";
        let data = json!({"image":{"mime":"image/gif","data":gif}});
        let mut reply = serde_json::Value::Null;
        for (request, result) in [(hello, json!({})), (image, data)] {
            let wire = sealer.seal(Kind::Text, request.to_string().as_bytes());
            page.send(UpMessage::binary(wire)).await.unwrap();
            let forwarded = backend.next().await.unwrap().unwrap();
            let rpc: serde_json::Value = serde_json::from_slice(&forwarded.into_data()).unwrap();
            assert_eq!(rpc["id"], request["id"]);
            let answer = json!({
                "kind":"response", "id":rpc["id"], "ok":true, "result":result
            });
            backend
                .send(UpMessage::text(answer.to_string()))
                .await
                .unwrap();
            reply = sealed_reply(page, opener).await;
            assert_eq!(reply["ok"], true);
        }
        let link = &reply["result"]["image"];
        let object = link["object"].as_str().unwrap();
        let body = json!({"bind": link["bind"]}).to_string();
        let req = axum::http::Request::post("/api/image/v1/bind")
            .header(HOST, LOOPBACK)
            .header(ORIGIN, format!("http://{LOOPBACK}"))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body))
            .unwrap();
        let bound = crate::image_get::bind(State(http.clone()), req).await;
        assert_eq!(bound.status(), StatusCode::NO_CONTENT);
        let cookie = bound.headers()["set-cookie"].to_str().unwrap();
        let pair = cookie.split_once(';').unwrap().0;
        (format!("/api/image/v1/{object}"), pair.to_owned())
    }

    async fn image_status(http: &Arc<AppState>, image: &(String, String)) -> StatusCode {
        let req = axum::http::Request::get(image.0.as_str())
            .header(HOST, LOOPBACK)
            .header("cookie", image.1.as_str())
            .body(axum::body::Body::empty())
            .unwrap();
        crate::image_get::serve(State(http.clone()), req)
            .await
            .status()
    }

    // The current-thread test and its pump share a thread, not a global hook.
    #[cfg(windows)]
    thread_local! {
        static WRITE_PENDING: std::cell::Cell<Option<oneshot::Sender<bool>>> =
            const { std::cell::Cell::new(None) };
    }

    #[cfg(windows)]
    pub(super) async fn observe_write<F: Future>(send: F) -> F::Output {
        let Some(tx) = WRITE_PENDING.take() else {
            return send.await;
        };
        // A first-poll Pending can also be a cooperative yield. Keep polling
        // the very same send under write_until's original deadline.
        tokio::pin!(send);
        let probe = timeout(Duration::from_millis(100), &mut send).await;
        tx.send(probe.is_err()).expect("write observer");
        match probe {
            Ok(result) => result,
            Err(_) => send.await,
        }
    }

    async fn blocked_upstream_write() {
        use tokio_tungstenite::tungstenite::protocol::Role;

        const PART: usize = if cfg!(windows) { 1 << 20 } else { 8 << 20 };
        const WINDOW: u32 = 16 << 10;
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.set_recv_buffer_size(WINDOW).unwrap();
        socket
            .bind((std::net::Ipv4Addr::LOCALHOST, 0).into())
            .unwrap();
        let listener = socket.listen(1).unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let mut state = test_state(url.clone());
        state.heartbeat = Heartbeat::DEFAULT;
        // A cancelled HTTP handler would return 404 even for a live grant.
        let mut http = test_state(url);
        http.images = state.images.clone();
        let http = Arc::new(http);
        let state = Arc::new(state);
        let ((mut page, mut sealer, mut opener), mut backend) =
            tokio::join!(narrow_pump(&state), accept_backend(&listener));
        #[cfg(windows)]
        {
            use std::os::windows::io::AsSocket;

            // Constrain the accepted socket, not just the listener.
            let handle = backend.get_ref().as_socket().try_clone_to_owned().unwrap();
            let socket = tokio::net::TcpSocket::from_std_stream(handle.into());
            socket.set_recv_buffer_size(WINDOW).unwrap();
            assert!(socket.recv_buffer_size().unwrap() <= WINDOW);
        }
        let image = bind_test_image(&http, &mut page, &mut sealer, &mut opener, &mut backend).await;
        assert_eq!(image_status(&http, &image).await, StatusCode::OK);

        #[cfg(not(windows))]
        let payload = {
            let wire = sealer.seal(Kind::Binary, &vec![b'x'; PART]);
            page.send(UpMessage::binary(wire)).await.unwrap();
            PART
        };
        // A fixed number of sends cannot predict Winsock's queue depth. Stop
        // at the first blocked write: the pump cannot read another frame.
        #[cfg(windows)]
        let payload = {
            const MAX_BYTES: usize = 64 << 20;
            let mut sent = 0;
            loop {
                assert!(sent < MAX_BYTES, "no pending write after {sent} bytes");
                let (tx, pending) = oneshot::channel();
                WRITE_PENDING.set(Some(tx));
                let wire = sealer.seal(Kind::Binary, &vec![b'x'; PART]);
                page.send(UpMessage::binary(wire)).await.unwrap();
                sent += PART;
                if pending.await.expect("upstream write not polled") {
                    break sent;
                }
            }
        };
        let mut raw = backend.into_inner();
        let mut prefix = [0; 32];
        raw.read_exact(&mut prefix).await.unwrap();
        assert_eq!(&prefix[..2], &[0x82, 0xff]);
        let size = u64::from_be_bytes(prefix[2..10].try_into().unwrap());
        assert_eq!(size, PART as u64);
        assert_eq!(image_status(&http, &image).await, StatusCode::OK);
        state.shutdown.cancel();
        state.tunnels.close();

        // Stop halfway through close: shutdown stops serving on `state`, while closing one
        // tunnel leaves the global image cache intact for other connections (`http`).
        let mut client = page.into_inner();
        let first = client.read_u8().await.unwrap();
        assert_eq!(first, 0x88);
        assert_eq!(state.active.available_permits(), MAX_ACTIVE - 1);
        assert_eq!(image_status(&state, &image).await, StatusCode::NOT_FOUND);
        assert_eq!(image_status(&http, &image).await, StatusCode::OK);
        let mut page = TestPage::from_partially_read(client, vec![first], Role::Client, None).await;
        let UpMessage::Close(Some(frame)) = page.next().await.unwrap().unwrap() else {
            panic!("healthy tab lost shutdown close");
        };
        assert_eq!(u16::from(frame.code), CLOSE_GOING_AWAY);
        assert_eq!(frame.reason.as_str(), SHUTDOWN_REASON);
        state.tunnels.wait().await;
        assert_eq!(state.active.available_permits(), MAX_ACTIVE);
        let mut tail = Vec::new();
        raw.read_to_end(&mut tail).await.unwrap();
        assert!(prefix.len() + tail.len() < payload, "write did not block");
    }

    #[tokio::test]
    async fn write_cancellation_preserves_the_healthy_peer() {
        timeout(WAIT, check_write_priority()).await.unwrap();
        for ping in [false, true] {
            timeout(WAIT, blocked_browser_write(ping)).await.unwrap();
        }
        timeout(Heartbeat::DEFAULT.ping_interval, blocked_upstream_write())
            .await
            .unwrap();
    }

    async fn pause_registration(state: Arc<AppState>, registered: bool) {
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let http = state.clone();
        let paused = barrier.clone();
        let request = test_upgrade(PRE_AUTH_BUFFER, move |req| {
            let state = http.clone();
            let barrier = paused.clone();
            async move {
                let permit = state.handshakes.clone().try_acquire_owned().unwrap();
                let upgrade = ws::prepare_upgrade(req, pre_auth_config()).unwrap();
                let origin = format!("http://{LOOPBACK}");
                let register = || register_upgrade(state, upgrade, permit, origin);
                let pause = async {
                    barrier.wait().await;
                    barrier.wait().await;
                };
                if registered {
                    let response = register();
                    // Hyper cannot finish the upgrade until we return this 101.
                    pause.await;
                    response
                } else {
                    pause.await;
                    register()
                }
            }
        });
        let shutdown = async {
            barrier.wait().await;
            assert_eq!(state.handshakes.available_permits(), MAX_HANDSHAKES - 1);
            assert_eq!(state.tunnels.is_empty(), !registered);
            state.shutdown.cancel();
            state.tunnels.close();
            state.tunnels.wait().await;
            assert!(state.tunnels.is_empty());
            let free = if registered {
                MAX_HANDSHAKES
            } else {
                MAX_HANDSHAKES - 1
            };
            assert_eq!(state.handshakes.available_permits(), free);
            barrier.wait().await;
        };
        let (response, ()) = tokio::join!(request, shutdown);
        match response {
            Ok(_) if registered => {}
            Err(WsError::Http(response)) if !registered => {
                assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            }
            _ => panic!("wrong upgrade decision"),
        }
    }

    async fn rejected_narrow(head: &[u8], eof: bool) -> WsError {
        let (_up_read, up_write) = tokio::io::duplex(FAST_BYTES);
        let (down_read, mut down_write) = tokio::io::duplex(1);
        let client = narrow_client(upgrade_request(), down_read, up_write);
        // Borrow the writer so non-EOF cases have to finish with it still open.
        let reply = async {
            down_write.write_all(head).await.unwrap();
            if eof {
                down_write.shutdown().await.unwrap();
            }
        };
        let (result, ()) = tokio::join!(client, reply);
        let Err(error) = result else {
            panic!("unexpected upgrade success");
        };
        error
    }

    #[tokio::test]
    async fn upgrade_registration_is_fenced() {
        let stop = CancellationToken::new();
        let (started, waiting) = oneshot::channel();
        let pending = async {
            started.send(()).unwrap();
            std::future::pending().await
        };
        let cancel = async {
            waiting.await.unwrap();
            stop.cancel();
        };
        let interrupted = async { tokio::join!(wait_upgrade(&stop, pending), cancel) };
        let (socket, ()) = timeout(WAIT, interrupted).await.unwrap();
        assert!(socket.is_none());
        let never = async { panic!("upgrade polled after shutdown") };
        assert!(wait_upgrade(&stop, never).await.is_none());

        let listener = TcpListener::bind((LOOPBACK, 0)).await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        for registered in [false, true] {
            let state = Arc::new(test_state(url.clone()));
            timeout(WAIT, pause_registration(state.clone(), registered))
                .await
                .unwrap();
            assert!(state.tunnels.is_empty());
            assert_eq!(state.handshakes.available_permits(), MAX_HANDSHAKES);
            assert_eq!(state.active.available_permits(), MAX_ACTIVE);
        }

        let state = Arc::new(test_state(url));
        let mut page = timeout(WAIT, narrow_page(state.clone())).await.unwrap();
        let hello = timeout(WAIT, page.next()).await.unwrap().unwrap().unwrap();
        assert!(hello.is_text());
        state.shutdown.cancel();
        state.tunnels.close();
        let close = timeout(WAIT, page.next()).await.unwrap().unwrap().unwrap();
        let UpMessage::Close(Some(frame)) = close else {
            panic!("upgraded page lost shutdown close");
        };
        assert_eq!(u16::from(frame.code), CLOSE_GOING_AWAY);
        timeout(WAIT, state.tunnels.wait()).await.unwrap();
        assert!(state.tunnels.is_empty());
        assert_eq!(state.handshakes.available_permits(), MAX_HANDSHAKES);
        assert_eq!(state.active.available_permits(), MAX_ACTIVE);
        assert!(
            timeout(TEST_HEARTBEAT.ping_interval, listener.accept())
                .await
                .is_err()
        );

        timeout(WAIT, async {
            use std::io::ErrorKind;
            use tokio_tungstenite::tungstenite::error::ProtocolError;

            let short = rejected_narrow(b"HTTP/1.1 101\r\n", true).await;
            assert!(matches!(short, WsError::Io(e) if e.kind() == ErrorKind::UnexpectedEof));
            let full = rejected_narrow(&[b'x'; PRE_AUTH_BUFFER], false).await;
            assert!(matches!(full, WsError::Io(e) if e.kind() == ErrorKind::InvalidData));

            let mut head = b"HTTP/1.1 503 Service Unavailable\r\nX-Pad: ".to_vec();
            head.resize(PRE_AUTH_BUFFER - 4, b'x');
            head.extend_from_slice(b"\r\n\r\n");
            let limit = rejected_narrow(&head, false).await;
            assert!(
                matches!(limit, WsError::Http(r) if r.status() == StatusCode::SERVICE_UNAVAILABLE)
            );
            let bad = rejected_narrow(b"HTTP/1.1 101 Switching Protocols\r\n\r\n", false).await;
            assert!(matches!(
                bad,
                WsError::Protocol(ProtocolError::MissingUpgradeWebSocketHeader)
            ));
        })
        .await
        .unwrap();
    }

    async fn stage_sockets() -> (TestPage, BrowserSocket) {
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let page = test_upgrade(FAST_BYTES, move |req| {
            let (response, pending) = ws::prepare_upgrade(req, pre_auth_config()).unwrap();
            assert!(tx.try_send(pending).is_ok());
            std::future::ready(response)
        })
        .await
        .unwrap();
        (page, rx.recv().await.unwrap().finish().await.unwrap())
    }

    // Block inside the worker, then cancel its waiter, not the worker itself.
    async fn detach_seal(state: &AppState) -> oneshot::Sender<()> {
        let (mut page, mut browser) = stage_sockets().await;
        let (mut sealer, _) = state
            .key
            .root()
            .server_channel(&[1; NONCE_LEN], &[2; NONCE_LEN]);
        let (started, waiting) = oneshot::channel();
        let (release, resume) = oneshot::channel();
        let work = slow(move || {
            let reply = UpMessage::binary(vec![0; FAST_BYTES + 1]);
            started.send(()).unwrap();
            resume.blocking_recv().unwrap();
            to_browser(&mut sealer, reply).unwrap()
        });
        let mut heart = PumpHeart {
            ticker: tokio::time::interval_at(Instant::now() + WAIT, WAIT),
            last_heard: Instant::now(),
            deferred: None,
        };
        let deadline = Instant::now() + STAGE_TIMEOUT;
        let first = UpMessage::binary(vec![1]);
        let second = UpMessage::binary(vec![2]);
        {
            let stage = await_stage(&mut browser, state, work, &mut heart, deadline, false);
            tokio::pin!(stage);
            tokio::select! {
                _ = &mut stage => panic!("worker did not block"),
                result = waiting => result.unwrap(),
            }
            page.send(first.clone()).await.unwrap();
            page.send(second.clone()).await.unwrap();
            assert!(futures_util::poll!(&mut stage).is_pending());
            state.shutdown.cancel();
            assert!(matches!(stage.await, Err(Ended::Shutdown)));
        }
        assert_eq!(heart.deferred, Some(first));
        assert_eq!(browser.recv().await.unwrap().unwrap(), second);
        release
    }

    async fn stage_near_image_expiry(release: oneshot::Sender<()>) {
        let listener = TcpListener::bind((LOOPBACK, 0)).await.unwrap();
        let mut state = test_state(format!("ws://{}", listener.local_addr().unwrap()));
        state.heartbeat.ping_interval = Duration::from_secs(2);
        state.heartbeat.pong_timeout = WAIT;
        let state = Arc::new(state);
        let ((mut page, mut sealer, mut opener), mut peer) =
            tokio::join!(buffered_pump(&state), accept_backend(&listener));
        let hello = br#"{"id":1,"op":"hello"}"#;
        let image = br#"{"id":2,"op":"get_image","session_id":"s","image_id":"m:0:0"}"#;
        let ordinary = br#"{"id":3,"op":"get_config"}"#;
        let mut start = Instant::now();
        for request in [hello.as_slice(), ordinary, image] {
            start = Instant::now();
            let wire = sealer.seal(Kind::Text, request);
            page.send(UpMessage::binary(wire)).await.unwrap();
            let forwarded = peer.next().await.unwrap().unwrap().into_data();
            let actual: serde_json::Value = serde_json::from_slice(&forwarded).unwrap();
            let expected: serde_json::Value = serde_json::from_slice(request).unwrap();
            assert_eq!(actual, expected);
            if request == hello {
                let reply = r#"{"kind":"response","id":1,"ok":true,"result":{}}"#;
                peer.send(UpMessage::text(reply)).await.unwrap();
                assert_eq!(sealed_reply(&mut page, &mut opener).await["ok"], true);
            }
        }

        // The image has five seconds left, less than a fresh ten-second stage. Release one
        // slow-work slot shortly after image expiry (still well within STAGE_TIMEOUT): the large
        // chat frame must pass without 4400/4413, followed by a single preview_timeout for id 2.
        let expiry = start + Duration::from_secs(60);
        let enter = expiry - STAGE_TIMEOUT / 2;
        while let Ok(msg) = tokio::time::timeout_at(enter, page.next()).await {
            assert!(msg.unwrap().unwrap().is_ping());
            page.flush().await.unwrap();
        }
        let release_at = expiry + Duration::from_secs(1);
        tokio::spawn(async move {
            tokio::time::sleep_until(release_at).await;
            let _ = release.send(());
        });
        let payload = vec![b'x'; FAST_BYTES + 1];
        peer.send(UpMessage::binary(payload.clone())).await.unwrap();
        let mut saw_large = false;
        let mut saw_timeout = false;
        while !(saw_large && saw_timeout) {
            match page.next().await.unwrap().unwrap() {
                UpMessage::Ping(_) => page.flush().await.unwrap(),
                UpMessage::Binary(wire) => {
                    let (kind, plain) = opener.open(&wire).unwrap();
                    match kind {
                        Kind::Binary => {
                            assert_eq!(plain, payload);
                            saw_large = true;
                        }
                        Kind::Text => {
                            let reply: serde_json::Value = serde_json::from_slice(&plain).unwrap();
                            assert_eq!(reply["id"], 2);
                            assert_eq!(reply["ok"], false);
                            assert_eq!(reply["code"], "preview_timeout");
                            saw_timeout = true;
                        }
                    }
                }
                other => panic!("unexpected frame near image expiry: {other:?}"),
            }
        }
        assert!(Instant::now() >= expiry);
        assert!(Instant::now() < expiry + Duration::from_secs(4));

        // Tunnel stays healthy: heartbeat ping and subsequent ordinary RPCs both succeed.
        let mut saw_ping = false;
        let next_rpc = br#"{"id":4,"op":"ping"}"#;
        let wire = sealer.seal(Kind::Text, next_rpc);
        page.send(UpMessage::binary(wire)).await.unwrap();
        let forwarded = peer.next().await.unwrap().unwrap().into_data();
        let actual: serde_json::Value = serde_json::from_slice(&forwarded).unwrap();
        assert_eq!(actual["id"], 4);
        for reply in [
            r#"{"kind":"response","id":3,"ok":true,"result":{}}"#,
            r#"{"kind":"response","id":4,"ok":true,"result":{}}"#,
        ] {
            peer.send(UpMessage::text(reply)).await.unwrap();
        }
        let mut replied = Vec::new();
        while replied.len() < 2 || !saw_ping {
            match page.next().await.unwrap().unwrap() {
                UpMessage::Ping(_) => {
                    saw_ping = true;
                    page.flush().await.unwrap();
                }
                UpMessage::Binary(wire) => {
                    let (kind, plain) = opener.open(&wire).unwrap();
                    assert_eq!(kind, Kind::Text);
                    let reply: serde_json::Value = serde_json::from_slice(&plain).unwrap();
                    assert_eq!(reply["ok"], true);
                    replied.push(reply["id"].as_u64().unwrap());
                }
                other => panic!("unexpected frame after image expiry: {other:?}"),
            }
        }
        assert_eq!(replied, vec![3, 4]);
        page.close(None).await.unwrap();
        state.tunnels.close();
        state.tunnels.wait().await;
        assert_eq!(state.active.available_permits(), MAX_ACTIVE);
    }

    async fn saturated_pump() {
        let until = Instant::now() + Duration::from_secs(5);
        tokio::time::timeout_at(until, image_bridge::tests::real_conversion_slots())
            .await
            .unwrap();
        assert!(Instant::now() <= until, "conversion checks timed out");

        let listener = TcpListener::bind((LOOPBACK, 0)).await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let mut state = test_state(url.clone());
        state.heartbeat = Heartbeat {
            ping_interval: Duration::from_millis(250),
            pong_timeout: WAIT,
        };
        let state = Arc::new(state);
        let mut waiter = test_state(url);
        let mut releases = Vec::new();
        for remaining in (0..MAX_SLOW_WORK).rev() {
            waiter.shutdown = CancellationToken::new();
            releases.push(timeout(WAIT, detach_seal(&waiter)).await.unwrap());
            assert_eq!(SLOW_WORK.available_permits(), remaining);
        }

        let ((mut page, mut sealer, _), mut peer) =
            tokio::join!(buffered_pump(&state), accept_backend(&listener));
        let wire = sealer.seal(Kind::Text, br#"{"id":7,"op":"get_config"}"#);
        page.send(UpMessage::binary(wire)).await.unwrap();
        assert!(peer.next().await.unwrap().unwrap().is_text());
        let start = Instant::now();
        peer.send(UpMessage::binary(vec![0; FAST_BYTES + 1]))
            .await
            .unwrap();
        let stalled = async {
            let mut pings = 0;
            loop {
                match page.next().await.unwrap().unwrap() {
                    UpMessage::Ping(_) => {
                        pings += 1;
                        page.flush().await.unwrap();
                    }
                    UpMessage::Close(Some(frame)) => {
                        assert_eq!(u16::from(frame.code), CLOSE_UPSTREAM_LIMIT);
                        break;
                    }
                    _ => panic!("slow work bypassed admission"),
                }
            }
            assert!(pings > 1);
            assert!(start.elapsed() >= STAGE_TIMEOUT);
            assert!(start.elapsed() < STAGE_TIMEOUT + Duration::from_secs(3));
            assert_eq!(SLOW_WORK.available_permits(), 0);
        };
        let fast = async {
            let ((mut page, _, mut opener), mut peer) =
                tokio::join!(buffered_pump(&state), accept_backend(&listener));
            peer.send(UpMessage::text("true")).await.unwrap();
            assert_eq!(sealed_reply(&mut page, &mut opener).await, true);
            page.close(None).await.unwrap();
            assert!(peer.next().await.unwrap().unwrap().is_close());
        };
        tokio::join!(stalled, async {
            timeout(STAGE_TIMEOUT / 2, fast).await.unwrap()
        });
        state.tunnels.close();
        state.tunnels.wait().await;
        assert_eq!(state.active.available_permits(), MAX_ACTIVE);

        stage_near_image_expiry(releases.pop().unwrap()).await;
        assert_eq!(SLOW_WORK.available_permits(), 1);
        let (done, finished) = oneshot::channel();
        let completed = tokio::spawn(slow(move || {
            let frame = UpMessage::binary(vec![0; FAST_BYTES + 1]);
            let inspected = inspect(frame, false).unwrap();
            done.send(()).unwrap();
            inspected
        }));
        finished.await.unwrap();
        // The result is still unclaimed. The remaining detached workers still hold their slots.
        let one = SLOW_WORK.acquire().await.unwrap();
        assert!(SLOW_WORK.try_acquire().is_err());
        let _inspected = completed.await.unwrap().unwrap();
        for release in releases {
            release.send(()).unwrap();
        }
        let rest = SLOW_WORK
            .acquire_many((MAX_SLOW_WORK - 1) as u32)
            .await
            .unwrap();
        drop((one, rest));
        assert_eq!(SLOW_WORK.available_permits(), MAX_SLOW_WORK);
    }

    const LIST_LIMIT: usize = 64 << 10;
    const REPORT_LIMIT: usize = 4 << 10;
    const EXACT_BUDGET: Duration = Duration::from_secs(90);

    async fn capped(
        r: impl tokio::io::AsyncRead + Unpin,
        limit: usize,
    ) -> std::io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        r.take(limit as u64 + 1).read_to_end(&mut bytes).await?;
        if bytes.len() > limit {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        Ok(bytes)
    }

    async fn reap_failed(child: &mut tokio::process::Child) -> bool {
        let until = Instant::now() + Duration::from_secs(2);
        let (kill_failed, status) = match child.try_wait() {
            Ok(Some(status)) => (false, Some(status)),
            _ => {
                // A failed kill may race a normal exit. Still require a real wait.
                let failed = child.start_kill().is_err();
                let waited = tokio::time::timeout_at(until, child.wait()).await;
                (failed, waited.ok().and_then(Result::ok))
            }
        };
        let reaped = status.is_some() && Instant::now() <= until;
        eprintln!("isolated cleanup: kill_failed={kill_failed}, status={status:?}");
        reaped
    }

    async fn child_report(args: &[&str], budget: Duration) -> Vec<u8> {
        use std::process::Stdio;

        let limit = if args == ["--list", "--format=terse"] {
            LIST_LIMIT
        } else {
            REPORT_LIMIT
        };
        let until = Instant::now() + budget;
        let mut child = tokio::process::Command::new(std::env::current_exe().unwrap())
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        // Own both pipes in the timed future: on the first error close both
        // before attempting to kill or reap, even if the child exited first.
        let collect = async {
            tokio::try_join!(
                async {
                    capped(stdout, limit)
                        .await
                        .map_err(|e| ("stdout", e.kind()))
                },
                async {
                    capped(stderr, REPORT_LIMIT)
                        .await
                        .map_err(|e| ("stderr", e.kind()))
                },
                async { child.wait().await.map_err(|e| ("wait", e.kind())) },
            )
        };
        let failure = match tokio::time::timeout_at(until, collect).await {
            Ok(Err(first)) => first,
            Ok(Ok((out, err, status))) if Instant::now() <= until => {
                assert_eq!(
                    status.code(),
                    Some(0),
                    "isolated exit: {status:?}\nstdout:\n{}\nstderr:\n{}",
                    String::from_utf8_lossy(&out),
                    String::from_utf8_lossy(&err)
                );
                assert!(err.is_empty(), "isolated child wrote stderr");
                return out;
            }
            _ => ("deadline", std::io::ErrorKind::TimedOut),
        };
        let reaped = reap_failed(&mut child).await;
        panic!("isolated child: {failure:?}, reaped={reaped}");
    }

    fn child_names(out: &[u8], name: &str, marker: &str) -> usize {
        // The pinned terse formatter writes one LF per name, no summary.
        // The independent receipt must also compare the entire frozen roster.
        let parse = |bytes: &[u8]| -> Option<usize> {
            let mut names = std::collections::HashSet::new();
            let text = std::str::from_utf8(bytes).ok()?.strip_suffix('\n')?;
            for row in text.split('\n') {
                let test = row.strip_suffix(": test")?;
                let valid = test.split("::").all(|part| {
                    !part.is_empty()
                        && part != "_"
                        && !part.as_bytes()[0].is_ascii_digit()
                        && part.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
                });
                if !valid || !test.contains("::") || test.contains(marker) || !names.insert(test) {
                    return None;
                }
            }
            names.contains(name).then_some(names.len())
        };
        let good = format!("{name}: test\nm::other: test\n");
        assert_eq!(parse(good.as_bytes()), Some(2));
        for bad in [
            format!("{good}unknown\n"),
            format!("{good}{name}: test\n"),
            good.replace(name, "m::swapped"),
            good.replace("other", ""),
            good.replace("other", marker),
            good.replace(": test", ": bench"),
            good.replace('\n', "\r"),
            good.replace("other", "\u{1b}other"),
            good.replace("other", "\u{fffd}"),
            format!("{good}\n"),
        ] {
            assert!(parse(bad.as_bytes()).is_none());
        }
        assert!(parse(&good.as_bytes()[..good.len() - 1]).is_none());
        assert!(parse(b"m::\xff: test\n").is_none());
        parse(out).expect("invalid isolated test list")
    }

    fn check_child(out: &[u8], name: &str, n: usize) -> Duration {
        let filtered = n - 1;
        let parse = |bytes: &[u8]| -> Option<Duration> {
            let text = std::str::from_utf8(bytes).ok()?;
            let (_, seconds) = text.strip_suffix("s\n\n")?.rsplit_once(' ')?;
            let seconds = seconds.parse::<f64>().ok()?;
            // The two sequential stages assert >= 10 s and >= 60 s.
            if !(70.0..=EXACT_BUDGET.as_secs_f64()).contains(&seconds) {
                return None;
            }
            let pretty = format!(
                "\nrunning 1 test\ntest {name} ... ok\n\n\
                 test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; \
                 {filtered} filtered out; finished in {seconds:.2}s\n\n"
            );
            (text == pretty).then(|| Duration::from_secs_f64(seconds))
        };
        let good = format!(
            "\nrunning 1 test\ntest {name} ... ok\n\n\
             test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; \
             {filtered} filtered out; finished in 70.01s\n\n"
        );
        assert_eq!(parse(good.as_bytes()), Some(Duration::from_millis(70_010)));
        for bad in [
            format!("{good}tail\n"),
            good.replace("70.01s", "70.01s tail"),
            good.replace("running", "running\r"),
            good.replace(name, "m::swapped"),
            good.replace("0 failed", "1 failed"),
            good.replace(&format!("{filtered} filtered"), &format!("{n} filtered")),
            good.replace("70.01", "NaN"),
            good.replace("70.01", "inf"),
            good.replace("70.01", "70.010"),
            good.replace("70.01", "69.99"),
            good.replace("70.01", "90.01"),
            good.replace("ok\n\n", "ok\n"),
        ] {
            assert!(parse(bad.as_bytes()).is_none());
        }
        assert!(parse(&good.as_bytes()[..good.len() - 1]).is_none());
        parse(out).expect("invalid isolated test result")
    }

    #[tokio::test]
    async fn pump_holds_slots_until_workers_return() {
        // Isolate both process-wide pools even in the default parallel libtest run.
        const NAME: &str = "tunnel::tests::pump_holds_slots_until_workers_return";
        const MARKER: &str = "isolated-slow-pool";
        let child_args = [
            "--exact",
            NAME,
            "--skip",
            MARKER,
            "--format=pretty",
            "--test-threads=1",
            "--color=never",
        ];
        let expected = child_args.map(std::ffi::OsString::from);
        let matches_child = |args: &[std::ffi::OsString]| args == expected.as_slice();
        let argv: Vec<_> = std::env::args_os().skip(1).collect();
        if argv.iter().any(|arg| arg == std::ffi::OsStr::new(MARKER)) {
            assert!(matches_child(&argv), "invalid isolated child arguments");
            let until = Instant::now() + Duration::from_secs(85);
            tokio::time::timeout_at(until, saturated_pump())
                .await
                .unwrap();
            assert!(Instant::now() <= until, "isolated pump body timed out");
            return;
        }

        let mut wrong = expected.clone();
        wrong[3] = "wrong-marker".into();
        assert!(matches_child(&expected) && !matches_child(&wrong));
        for limit in [LIST_LIMIT, REPORT_LIMIT] {
            let bytes = vec![0; limit + 1];
            assert_eq!(capped(&bytes[..limit], limit).await.unwrap().len(), limit);
            let error = capped(bytes.as_slice(), limit).await.unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        }

        let start = Instant::now();
        let list = child_report(&["--list", "--format=terse"], WAIT).await;
        let n = child_names(&list, NAME, MARKER);
        assert!(start.elapsed() <= WAIT, "isolated list audit timed out");

        let start = Instant::now();
        let report = child_report(&child_args, EXACT_BUDGET).await;
        let elapsed = start.elapsed();
        let printed = check_child(&report, NAME, n);
        // Pretty rounds to the nearest hundredth, excluding spawn and reap.
        assert!(printed <= elapsed + Duration::from_millis(5));
        assert!(start.elapsed() <= EXACT_BUDGET, "isolated audit timed out");
    }

    #[tokio::test]
    async fn slow_stage_and_close_release_slots() {
        let (started, waiting) = oneshot::channel();
        let (release, resume) = oneshot::channel();
        let task = tokio::spawn(slow(move || {
            let _ = started.send(());
            let _ = resume.blocking_recv();
        }));
        timeout(WAIT, waiting).await.unwrap().unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        // Abort only cancels the waiter, not the holding worker.
        assert!(SLOW_WORK.available_permits() < MAX_SLOW_WORK);
        release.send(()).unwrap();
        let permits = timeout(WAIT, SLOW_WORK.acquire_many(MAX_SLOW_WORK as u32))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(SLOW_WORK.available_permits(), 0);
        drop(permits);
    }

    #[tokio::test]
    async fn a_tab_that_never_answers_pings_loses_its_upstream_connection() {
        let (url, closed) = upstream_that_reports_close().await;
        let address = serve_tunnel(url).await;
        // The client library only answers pings while it is being read, so this tab stays mute.
        let _silent_tab = open_tab(&address).await;
        timeout(WAIT, closed)
            .await
            .expect("upstream connection was not closed")
            .unwrap();
    }

    #[tokio::test]
    async fn a_tab_that_answers_pings_keeps_its_upstream_connection() {
        let (url, mut closed) = upstream_that_reports_close().await;
        let address = serve_tunnel(url).await;
        let (mut tab, _) = open_tab(&address).await;
        // Reading makes the library answer each ping with a pong.
        let reader = tokio::spawn(async move { while tab.next().await.is_some() {} });
        assert!(timeout(HEALTHY_FOR, &mut closed).await.is_err());
        reader.abort();
    }

    #[tokio::test]
    async fn a_tab_that_stops_reading_is_dropped_even_when_data_is_waiting_for_it() {
        let (url, closed) = flooding_upstream_that_reports_close().await;
        let address = serve_tunnel(url).await;
        // Never read: the tunnel ends up blocked writing to this tab.
        let _stuck_tab = open_tab(&address).await;
        timeout(WAIT, closed)
            .await
            .expect("the tunnel stayed stuck on the tab")
            .unwrap();
    }

    #[tokio::test]
    async fn a_tab_that_keeps_sending_is_alive_without_answering_pings() {
        let (url, mut closed) = upstream_that_reports_close().await;
        let address = serve_tunnel(url).await;
        let (mut tab, mut sealer) = open_tab(&address).await;
        // Sending only: the library does not get to answer the pings.
        let deadline = Instant::now() + HEALTHY_FOR;
        while Instant::now() < deadline {
            let frame = sealer.seal(Kind::Text, b"busy");
            tab.send(UpMessage::Binary(frame.into())).await.unwrap();
            tokio::time::sleep(BUSY_TAB_SENDS_EVERY).await;
        }
        assert!(closed.try_recv().is_err(), "the tab was dropped while busy");
    }

    #[tokio::test]
    async fn control_handshake_waits_before_connecting_upstream() {
        let listener = TcpListener::bind(format!("{LOOPBACK}:0")).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (accepted_tx, mut accepted_rx) = oneshot::channel();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let _ = accepted_tx.send(());
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            while ws.next().await.is_some() {}
        });

        let address = serve_tunnel(format!("ws://{addr}/")).await;
        let (mut tab, mut sealer, mut opener, frame_zero) = sign_in_control(&address).await;
        assert_eq!(frame_zero["cli_server"], true);
        assert_eq!(frame_zero["channel_control"], true);
        assert_eq!(frame_zero["image_get_v1"], true);
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(
            accepted_rx.try_recv().is_err(),
            "upstream must not be connected before connect_upstream"
        );

        let wire = sealer.seal(
            Kind::Binary,
            br#"{"op":"connect_upstream","mode":"cli_default"}"#,
        );
        tab.send(UpMessage::Binary(wire.into())).await.unwrap();
        timeout(WAIT, accepted_rx)
            .await
            .expect("upstream was not connected after connect_upstream")
            .unwrap();
        loop {
            match tab.next().await.unwrap().unwrap() {
                UpMessage::Binary(wire) => {
                    let (kind, plain) = opener.open(&wire).unwrap();
                    assert_eq!(kind, Kind::Binary);
                    let reply: serde_json::Value = serde_json::from_slice(&plain).unwrap();
                    assert_eq!(reply["op"], "upstream_ready");
                    assert_eq!(reply["cwd"], frame_zero["cwd"]);
                    break;
                }
                UpMessage::Ping(_) | UpMessage::Pong(_) => continue,
                other => panic!("expected upstream_ready, got {other:?}"),
            }
        }
    }

    #[test]
    fn explicit_target_separates_url_and_credentials() {
        assert!(valid_target("wss://[::1]:8443/path?x=y", Some("token")));
        assert!(valid_target("ws://localhost", None));
        for url in [
            "http://server",
            "ws:///path",
            "ws://owner:pass@server",
            "ws://@server",
            "ws://server/#",
            "ws://server?x=y&to%6Ben=secret",
            "ws://server?TOKEN",
            "ws://server\\path",
            "ws://server/\n",
        ] {
            assert!(!valid_target(url, None));
        }
        for token in ["x&token=y", "x#y", "x\ty"] {
            assert!(!valid_target("ws://server", Some(token)));
        }
    }

    #[tokio::test]
    async fn control_handshake_invalid_explicit_url_sends_error_and_closes() {
        let address = serve_tunnel(format!("ws://{LOOPBACK}:1/")).await;
        let (mut tab, mut sealer, mut opener, _) = sign_in_control(&address).await;
        let wire = sealer.seal(
            Kind::Binary,
            br#"{"op":"connect_upstream","mode":"explicit","url":"http://127.0.0.1:1234/?x=private","token":"secret"}"#,
        );
        tab.send(UpMessage::Binary(wire.into())).await.unwrap();
        let err_msg = loop {
            match tab.next().await.unwrap().unwrap() {
                UpMessage::Binary(wire) => {
                    let (kind, plain) = opener.open(&wire).unwrap();
                    assert_eq!(kind, Kind::Binary);
                    let reply: serde_json::Value = serde_json::from_slice(&plain).unwrap();
                    assert_eq!(reply["op"], "upstream_error");
                    break reply["error"].as_str().unwrap().to_string();
                }
                UpMessage::Ping(_) | UpMessage::Pong(_) => continue,
                other => panic!("expected upstream_error, got {other:?}"),
            }
        };
        assert!(err_msg.contains("ws:// or wss://"), "{err_msg}");
        assert!(!err_msg.contains("private") && !err_msg.contains("secret"));
        let close = loop {
            match tab.next().await.unwrap().unwrap() {
                UpMessage::Close(Some(frame)) => break frame,
                UpMessage::Ping(_) | UpMessage::Pong(_) => continue,
                other => panic!("expected close after upstream_error, got {other:?}"),
            }
        };
        assert_eq!(u16::from(close.code), CLOSE_BACKEND_UNAVAILABLE);
        assert_eq!(close.reason.as_str(), REASON_BACKEND_UNAVAILABLE);
    }

    #[tokio::test]
    async fn control_handshake_rejects_text_frame_before_connect_upstream() {
        let address = serve_tunnel(format!("ws://{LOOPBACK}:1/")).await;
        let (mut tab, mut sealer, _, _) = sign_in_control(&address).await;
        let wire = sealer.seal(Kind::Text, br#"{"id":1,"op":"hello"}"#);
        tab.send(UpMessage::Binary(wire.into())).await.unwrap();
        let close = loop {
            match tab.next().await.unwrap().unwrap() {
                UpMessage::Close(Some(frame)) => break frame,
                UpMessage::Ping(_) | UpMessage::Pong(_) => continue,
                other => panic!("expected close 4400, got {other:?}"),
            }
        };
        assert_eq!(u16::from(close.code), CLOSE_BAD_MESSAGE);
        assert_eq!(close.reason.as_str(), REASON_BAD_FRAME);
    }
}
