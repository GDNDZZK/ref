//! One browser WebSocket ⇄ one upstream connection. The browser proves it knows the key first
//! (`channel`); the image bridge exchanges authorized get_image results for short-lived
//! same-origin links before the pump seals frames for the browser.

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
static SLOW_WORK: Semaphore = Semaphore::const_new(2);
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
            headers.get_all(ORIGIN).iter().count() == 1
                && headers.get_all(HOST).iter().count() == 1
        })
        .map(|(origin, _)| origin.to_owned());
    let Some(origin) = origin else {
        return text_response(StatusCode::FORBIDDEN, "Forbidden: origin not allowed\n");
    };
    let Ok(permit) = state.handshakes.clone().try_acquire_owned() else {
        return text_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "Too many connections are starting\n",
        );
    };
    let (response, pending) = match ws::prepare_upgrade(req, pre_auth_config()) {
        Ok(pair) => pair,
        Err((status, message)) => return text_response(status, message),
    };
    let tunnels = state.tunnels.clone();
    tunnels.spawn(async move {
        if let Some(browser) = pending.finish().await {
            tunnel(state, browser, permit, origin).await;
        }
    });
    response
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
            _ = state.shutdown.cancelled() => return ControlOutcome::Shutdown,
            _ = ticker.tick() => {
                if last_heard.elapsed() >= heartbeat.pong_timeout {
                    tracing::debug!("browser went silent before connect_upstream, dropping it");
                    return ControlOutcome::BrowserClosed;
                }
                if !send_to_browser(browser, UpMessage::Ping(Bytes::new()), state).await {
                    return ControlOutcome::BrowserClosed;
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
    if !send_to_browser(&mut browser, frame_zero, &state).await {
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
        ControlOutcome::BrowserClosed => return,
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
            if !send_to_browser(&mut browser, err_frame, &state).await {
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
    if !send_to_browser(&mut browser, ready, &state).await {
        close_upstream(&mut upstream).await;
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
    // Invalidate first: even the closing handshake can stall on a broken peer.
    drop(images);
    finish(&mut browser, &mut upstream, ended).await;
}
async fn finish(browser: &mut BrowserSocket, upstream: &mut Ws, ended: Ended) {
    match ended {
        Ended::BrowserClosed => {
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
    let outcome = tokio::select! {
        r = tokio::time::timeout(state.handshake_timeout, handshake(state, browser)) => r,
        _ = state.shutdown.cancelled() => {
            close_browser(browser, CLOSE_GOING_AWAY, SHUTDOWN_REASON).await;
            return None;
        }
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
) -> Result<(Sealer, Opener, bool), Reject> {
    let sn = token::random_bytes::<NONCE_LEN>();
    let hello = channel::hello_json(state.key.salt(), &sn);
    browser
        .send(UpMessage::text(hello))
        .await
        .map_err(|_| Reject::Gone)?;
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
        if self.last_heard.elapsed() >= state.heartbeat.pong_timeout
            || !send_to_browser(browser, UpMessage::Ping(Bytes::new()), state).await
        {
            return Err(Ended::BrowserClosed);
        }
        Ok(())
    }
}

fn stage_deadline(images: &ImageBridge) -> Instant {
    let end = Instant::now() + STAGE_TIMEOUT;
    images
        .nearest_deadline()
        .map_or(end, |(t, _)| end.min(t.into()))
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
    let dispatch = images.begin_response(message).map_err(|_| Ended::BadFrame)?;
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
                    stage_deadline(images),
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

async fn send_upstream(state: &AppState, upstream: &mut Ws, message: UpMessage) -> bool {
    tokio::select! {
        _ = state.shutdown.cancelled() => false,
        res = tokio::time::timeout(state.heartbeat.pong_timeout, upstream.send(message)) => {
            matches!(res, Ok(Ok(())))
        }
    }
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
                    if !send_upstream(state, upstream, ping).await {
                        return Ended::UpstreamClosed(None);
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
                        if !send_upstream(state, upstream, request).await {
                            return Ended::UpstreamClosed(None);
                        }
                        continue;
                    }
                }
            }
        };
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
                stage_deadline(images),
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
            && !send_to_browser(browser, wire, state).await
        {
            return Ended::BrowserClosed;
        }
    }
}

/// False when the tab is gone or does not take the frame within the pong timeout (its
/// receive buffer is full). Waiting longer would also stop the pings.
async fn send_to_browser(
    browser: &mut BrowserSocket,
    message: UpMessage,
    state: &AppState,
) -> bool {
    tokio::select! {
        _ = state.shutdown.cancelled() => false,
        res = tokio::time::timeout(state.heartbeat.pong_timeout, browser.send(message)) => {
            matches!(res, Ok(Ok(())))
        }
    }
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
        CLOSE_BAD_MESSAGE | CLOSE_KEY_REJECTED | CLOSE_HANDSHAKE_TIMEOUT | CLOSE_UPSTREAM_LIMIT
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
    let _ = tokio::time::timeout(CLOSE_TIMEOUT, browser.send(UpMessage::Close(Some(frame)))).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel::{SALT_LEN, auth_json, parse_hello};
    use crate::guard::HostPolicy;
    use crate::key::Key;
    use crate::upstream::Upstream;
    use axum::Router;
    use axum::routing::get;
    use tokio::net::TcpListener;
    use tokio::sync::oneshot;
    use tokio::time::timeout;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
    use tokio_util::sync::CancellationToken;
    use tokio_util::task::TaskTracker;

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

    /// Serves the tunnel route alone; returns the page address.
    async fn serve_tunnel(upstream_url: String) -> String {
        let state = Arc::new(AppState {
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
            tunnels: TaskTracker::new(),
        });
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
        assert!(SLOW_WORK.available_permits() < 2);
        release.send(()).unwrap();
        let permits = timeout(WAIT, SLOW_WORK.acquire_many(2)).await.unwrap().unwrap();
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
