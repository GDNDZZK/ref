//! Where tabs get their backend connection from.

use std::time::Duration;

use futures_util::{SinkExt as _, StreamExt as _};
use ref_client::{ConnectError, Connector, Endpoint, MockBackend, Target, Ws};
use ref_proto::{ClientFrame, Request};
use serde::Deserialize;
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Message as WsMessage, Utf8Bytes};
use tokio_util::sync::CancellationToken;

use crate::tunnel::{CappedStr, FAST_BYTES, MAX_ACTIVE, Probe, STAGE_TIMEOUT, slow};

pub(crate) const MAX_UPSTREAM_MESSAGE: usize = 128 << 20;
const MAX_UPSTREAM_FRAME: usize = 128 << 20;

fn web_connector() -> Connector {
    Connector::new(
        WebSocketConfig::default()
            .max_frame_size(Some(MAX_UPSTREAM_FRAME))
            .max_message_size(Some(MAX_UPSTREAM_MESSAGE))
            .read_buffer_size(64 << 10)
            .max_write_buffer_size((64 << 20) + 4096),
    )
}

const MOCK_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const KEEPALIVE_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const KEEPALIVE_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(3);
const KEEPALIVE_CLOSE_TIMEOUT: Duration = Duration::from_secs(3);
const KEEPALIVE_HELLO_ID: u64 = 1;
const KEEPALIVE_CLIENT_NAME: &str = "ref-web";
/// Delay before shutting down `ref-web` on `UpdateApplying` so browser frames flush cleanly.
const UPDATE_APPLYING_FLUSH_GRACE: Duration = Duration::from_millis(250);

pub enum Upstream {
    /// Local `Target::Auto` mode with a lightweight keepalive frontend connection.
    Auto(Keepalive),
    /// Explicit `--server` URL (+ optional tokens); never spawns or keeps alive.
    Explicit {
        url: String,
        token: Option<String>,
        observer_token: Option<String>,
    },
    /// A private `ref-server --mock`, started on demand.
    Mock(Box<Mutex<Option<MockBackend>>>),
}

pub enum UpstreamRequest {
    CliDefault,
    Auto,
    Explicit { url: String, token: Option<String> },
}

impl Upstream {
    pub fn auto(cwd: String, shutdown: CancellationToken) -> Self {
        Upstream::Auto(Keepalive::new(cwd, shutdown))
    }

    pub fn explicit(url: String, token: Option<String>, observer_token: Option<String>) -> Self {
        Upstream::Explicit {
            url,
            token,
            observer_token,
        }
    }

    pub fn mock() -> Self {
        Upstream::Mock(Box::new(Mutex::new(None)))
    }

    pub fn is_mock(&self) -> bool {
        matches!(self, Upstream::Mock(_))
    }

    pub fn is_cli_server(&self) -> bool {
        matches!(self, Upstream::Explicit { .. })
    }

    /// Attaches a keepalive connection to an already-running local backend, if one exists.
    /// Never creates `instances` and never spawns `ref-server`.
    pub async fn attach_existing(&self) {
        let Upstream::Auto(keepalive) = self else {
            return;
        };
        let connector = web_connector();
        let discovered = tokio::select! {
            biased;
            _ = keepalive.shutdown.cancelled() => return,
            result = connector.discover_existing() => result,
        };
        match discovered {
            Ok(Some((ws, endpoint))) if !keepalive.shutdown.is_cancelled() => {
                keepalive.attach_existing(ws, endpoint).await;
            }
            Ok(_) => {}
            Err(e) => {
                tracing::debug!("skipping initial backend discovery: {e}");
            }
        }
    }

    /// Stops the mock backend or the keepalive connection so it cleans up after itself.
    pub async fn shutdown(&self) {
        match self {
            Upstream::Auto(keepalive) => keepalive.shutdown().await,
            Upstream::Explicit { .. } => {}
            Upstream::Mock(slot) => {
                if let Some(backend) = slot.lock().await.take()
                    && let Err(e) = backend.shutdown().await
                {
                    tracing::warn!("stopping the mock backend failed: {e}");
                }
            }
        }
    }

    /// Opens a new connection to the backend, starting it when needed.
    pub async fn connect(&self) -> Result<Ws, ConnectError> {
        match self {
            Upstream::Auto(keepalive) => {
                let (ws, endpoint) = web_connector().connect_target(&Target::Auto, || {}).await?;
                keepalive.ensure(endpoint).await;
                Ok(ws)
            }
            Upstream::Explicit { url, token, .. } => {
                let target = Target::Explicit {
                    url: url.clone(),
                    token: token.clone(),
                };
                let (ws, _) = web_connector().connect_target(&target, || {}).await?;
                Ok(ws)
            }
            Upstream::Mock(slot) => connect_mock(slot).await,
        }
    }

    /// Opens a read-only observer connection without spawning or keeping any backend alive.
    pub async fn connect_observer(&self) -> Result<Ws, ConnectError> {
        match self {
            Upstream::Auto(_) => {
                let Some((ws, _)) = web_connector().discover_existing_observer().await? else {
                    return Err(ConnectError::ObserverUnavailable(
                        "no running backend found".into(),
                    ));
                };
                Ok(ws)
            }
            Upstream::Explicit {
                url,
                observer_token,
                ..
            } => {
                let Some(token) = observer_token.as_ref().filter(|t| !t.is_empty()) else {
                    return Err(ConnectError::ObserverUnavailable(
                        "observer token is not configured for explicit backend".into(),
                    ));
                };
                let target = Target::Explicit {
                    url: url.clone(),
                    token: Some(token.clone()),
                };
                let (ws, _) = web_connector().connect_target(&target, || {}).await?;
                Ok(ws)
            }
            Upstream::Mock(slot) => connect_mock_observer(slot).await,
        }
    }

    /// Connects according to the browser's `connect_upstream` control frame.
    pub async fn connect_for(&self, request: UpstreamRequest) -> Result<Ws, ConnectError> {
        match request {
            UpstreamRequest::CliDefault => self.connect().await,
            UpstreamRequest::Auto => match self {
                Upstream::Mock(_) | Upstream::Auto(_) => self.connect().await,
                Upstream::Explicit { .. } => {
                    let (ws, _) = web_connector().connect_target(&Target::Auto, || {}).await?;
                    Ok(ws)
                }
            },
            UpstreamRequest::Explicit { url, token } => {
                let target = Target::Explicit { url, token };
                let (ws, _) = web_connector().connect_target(&target, || {}).await?;
                Ok(ws)
            }
        }
    }
}

pub struct Keepalive {
    tx: mpsc::Sender<KeepaliveCmd>,
    shutdown: CancellationToken,
    task: Mutex<Option<JoinHandle<()>>>,
}

enum KeepaliveCmd {
    AttachExisting {
        ws: Box<Ws>,
        endpoint: Endpoint,
        done: oneshot::Sender<()>,
    },
    Ensure {
        endpoint: Endpoint,
        done: oneshot::Sender<()>,
    },
}

struct ActiveKeepalive {
    url: String,
    ws: Ws,
    probe: Probe,
}

enum IdleStep {
    Stay,
    Connected(Box<ActiveKeepalive>),
    Shutdown,
}

enum ConnectedStep {
    Stay,
    ClosedByPeer,
    Replace(Box<ActiveKeepalive>),
    Shutdown,
}

impl Keepalive {
    pub fn new(cwd: String, shutdown: CancellationToken) -> Self {
        let (tx, rx) = mpsc::channel(MAX_ACTIVE);
        let task_shutdown = shutdown.clone();
        let handle = tokio::spawn(run_keepalive(cwd, task_shutdown, rx));
        Self {
            tx,
            shutdown,
            task: Mutex::new(Some(handle)),
        }
    }

    pub async fn attach_existing(&self, ws: Ws, endpoint: Endpoint) {
        let (done_tx, done_rx) = oneshot::channel();
        let cmd = KeepaliveCmd::AttachExisting {
            ws: Box::new(ws),
            endpoint,
            done: done_tx,
        };
        self.submit(cmd, done_rx).await;
    }

    pub async fn ensure(&self, endpoint: Endpoint) {
        let (done_tx, done_rx) = oneshot::channel();
        let cmd = KeepaliveCmd::Ensure {
            endpoint,
            done: done_tx,
        };
        self.submit(cmd, done_rx).await;
    }

    async fn submit(&self, cmd: KeepaliveCmd, done: oneshot::Receiver<()>) {
        tokio::select! {
            biased;
            _ = self.shutdown.cancelled() => {}
            _ = async {
                if self.tx.send(cmd).await.is_err() {
                    tracing::debug!("keepalive task stopped");
                } else if done.await.is_err() {
                    tracing::debug!("keepalive command not committed");
                }
            } => {}
        }
    }

    pub async fn shutdown(&self) {
        self.shutdown.cancel();
        let Some(handle) = self.task.lock().await.take() else {
            return;
        };
        match tokio::time::timeout(KEEPALIVE_CLOSE_TIMEOUT, handle).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => tracing::warn!("keepalive task failed: {e}"),
            Err(_) => tracing::warn!("keepalive connection did not close in time"),
        }
    }
}

async fn run_keepalive(
    cwd: String,
    shutdown: CancellationToken,
    mut rx: mpsc::Receiver<KeepaliveCmd>,
) {
    let mut active: Option<ActiveKeepalive> = None;
    loop {
        let Some(conn) = active.as_mut() else {
            match step_idle(&cwd, &shutdown, &mut rx).await {
                IdleStep::Stay => continue,
                IdleStep::Connected(next) => {
                    active = Some(*next);
                    continue;
                }
                IdleStep::Shutdown => return,
            }
        };
        match step_connected(conn, &cwd, &shutdown, &mut rx).await {
            ConnectedStep::Stay => {}
            ConnectedStep::ClosedByPeer => active = None,
            ConnectedStep::Replace(next) => {
                let mut old = std::mem::replace(conn, *next);
                close_ws(&mut old.ws).await;
            }
            ConnectedStep::Shutdown => {
                close_ws(&mut conn.ws).await;
                return;
            }
        }
    }
}

async fn step_idle(
    cwd: &str,
    shutdown: &CancellationToken,
    rx: &mut mpsc::Receiver<KeepaliveCmd>,
) -> IdleStep {
    let cmd = tokio::select! {
        _ = shutdown.cancelled() => return IdleStep::Shutdown,
        cmd = rx.recv() => match cmd {
            Some(cmd) => cmd,
            None => return IdleStep::Shutdown,
        }
    };
    match handle_cmd_when_idle(cmd, cwd, shutdown).await {
        Some(mut conn) if shutdown.is_cancelled() => {
            close_ws(&mut conn.ws).await;
            IdleStep::Shutdown
        }
        Some(conn) => IdleStep::Connected(Box::new(conn)),
        None if shutdown.is_cancelled() => IdleStep::Shutdown,
        None => IdleStep::Stay,
    }
}

async fn step_connected(
    conn: &mut ActiveKeepalive,
    cwd: &str,
    shutdown: &CancellationToken,
    rx: &mut mpsc::Receiver<KeepaliveCmd>,
) -> ConnectedStep {
    tokio::select! {
        _ = shutdown.cancelled() => ConnectedStep::Shutdown,
        cmd = rx.recv() => match cmd {
            Some(cmd) => handle_cmd_when_connected(cmd, &conn.url, cwd, shutdown).await,
            None => ConnectedStep::Shutdown,
        },
        _ = tokio::time::sleep_until(conn.probe.due()) => {
            match conn.probe.tick(Instant::now()) {
                Ok(ping) => send_control(conn, ping, shutdown).await,
                Err(()) => ConnectedStep::ClosedByPeer,
            }
        }
        frame = conn.ws.next() => handle_server_frame(conn, frame, shutdown).await,
    }
}

async fn accept_candidate(
    mut done: oneshot::Sender<()>,
    shutdown: &CancellationToken,
    candidate: impl Future<Output = Option<ActiveKeepalive>>,
) -> Option<ActiveKeepalive> {
    if shutdown.is_cancelled() || done.is_closed() {
        return None;
    }
    let next = tokio::select! {
        biased;
        _ = shutdown.cancelled() => return None,
        _ = done.closed() => return None,
        result = candidate => result?,
    };

    if shutdown.is_cancelled() {
        return None;
    }
    // Sending commits the handoff, even if the caller never polls the reply.
    done.send(()).ok()?;
    Some(next)
}

async fn handle_cmd_when_idle(
    cmd: KeepaliveCmd,
    cwd: &str,
    shutdown: &CancellationToken,
) -> Option<ActiveKeepalive> {
    match cmd {
        KeepaliveCmd::AttachExisting { ws, endpoint, done } => {
            let candidate = finish_keepalive_handshake(*ws, endpoint, cwd, shutdown);
            accept_candidate(done, shutdown, candidate).await
        }
        KeepaliveCmd::Ensure { endpoint, done } => {
            let candidate = connect_and_handshake(endpoint, cwd, shutdown);
            accept_candidate(done, shutdown, candidate).await
        }
    }
}

async fn handle_cmd_when_connected(
    cmd: KeepaliveCmd,
    current_url: &str,
    cwd: &str,
    shutdown: &CancellationToken,
) -> ConnectedStep {
    let done = match cmd {
        KeepaliveCmd::AttachExisting {
            mut ws,
            endpoint,
            done,
        } if endpoint.url == current_url => {
            close_ws(&mut ws).await;
            done
        }
        KeepaliveCmd::Ensure { endpoint, done } if endpoint.url == current_url => done,
        cmd => {
            let next = handle_cmd_when_idle(cmd, cwd, shutdown).await;
            return next_step(next, shutdown).await;
        }
    };
    if done.send(()).is_err() {
        tracing::debug!("keepalive reuse no longer requested");
    }
    ConnectedStep::Stay
}

async fn next_step(next: Option<ActiveKeepalive>, shutdown: &CancellationToken) -> ConnectedStep {
    if shutdown.is_cancelled() {
        if let Some(mut conn) = next {
            close_ws(&mut conn.ws).await;
        }
        return ConnectedStep::Shutdown;
    }
    match next {
        Some(conn) => ConnectedStep::Replace(Box::new(conn)),
        None => ConnectedStep::Stay,
    }
}

async fn send_control(
    conn: &mut ActiveKeepalive,
    frame: WsMessage,
    shutdown: &CancellationToken,
) -> ConnectedStep {
    tokio::select! {
        _ = shutdown.cancelled() => ConnectedStep::ClosedByPeer,
        result = timeout(KEEPALIVE_HANDSHAKE_TIMEOUT, conn.ws.send(frame)) => match result {
            Ok(Ok(())) => ConnectedStep::Stay,
            _ => ConnectedStep::ClosedByPeer,
        }
    }
}

async fn handle_server_frame(
    conn: &mut ActiveKeepalive,
    frame: Option<Result<WsMessage, tokio_tungstenite::tungstenite::Error>>,
    shutdown: &CancellationToken,
) -> ConnectedStep {
    let Some(Ok(message)) = frame else {
        return ConnectedStep::ClosedByPeer;
    };
    conn.probe.received(&message, Instant::now());
    match message {
        WsMessage::Text(txt) => {
            let event = tokio::select! {
                _ = shutdown.cancelled() => return ConnectedStep::Shutdown,
                res = timeout(STAGE_TIMEOUT, inspect_keepalive(txt)) => res,
            };
            match event {
                Ok(Ok(KeepaliveEvent::Applying)) => {
                    tracing::info!("backend applying update; shutting down ref-web for relaunch");
                    // Allow the proxied update notifications to flush first.
                    tokio::time::sleep(UPDATE_APPLYING_FLUSH_GRACE).await;
                    shutdown.cancel();
                    ConnectedStep::Shutdown
                }
                Ok(Ok(_)) => ConnectedStep::Stay,
                _ => ConnectedStep::ClosedByPeer,
            }
        }
        WsMessage::Ping(payload) => send_control(conn, WsMessage::Pong(payload), shutdown).await,
        WsMessage::Close(_) => ConnectedStep::ClosedByPeer,
        _ => ConnectedStep::Stay,
    }
}

async fn connect_and_handshake(
    endpoint: Endpoint,
    cwd: &str,
    shutdown: &CancellationToken,
) -> Option<ActiveKeepalive> {
    let connector = web_connector();
    let ws = tokio::select! {
        _ = shutdown.cancelled() => return None,
        res = connector.connect(&endpoint, KEEPALIVE_CONNECT_TIMEOUT) => match res {
            Ok(ws) => ws,
            Err(_) => {
                tracing::debug!("keepalive connect failed");
                return None;
            }
        }
    };
    finish_keepalive_handshake(ws, endpoint, cwd, shutdown).await
}

async fn finish_keepalive_handshake(
    mut ws: Ws,
    endpoint: Endpoint,
    cwd: &str,
    shutdown: &CancellationToken,
) -> Option<ActiveKeepalive> {
    let ok = tokio::select! {
        biased;
        _ = shutdown.cancelled() => return None,
        res = tokio::time::timeout(
            KEEPALIVE_HANDSHAKE_TIMEOUT,
            send_keepalive_hello(&mut ws, cwd, endpoint.token.clone()),
        ) => match res {
            Ok(Ok(())) => true,
            Ok(Err(_)) => {
                tracing::debug!("keepalive hello failed");
                false
            }
            Err(_) => {
                tracing::debug!("keepalive hello timed out");
                false
            }
        }
    };
    if ok {
        Some(ActiveKeepalive {
            url: endpoint.url,
            ws,
            probe: Probe::new(Instant::now()),
        })
    } else {
        close_ws(&mut ws).await;
        None
    }
}

async fn send_keepalive_hello(ws: &mut Ws, cwd: &str, token: Option<String>) -> anyhow::Result<()> {
    let hello = ClientFrame {
        id: Some(KEEPALIVE_HELLO_ID),
        req: Request::Hello {
            client: KEEPALIVE_CLIENT_NAME.into(),
            version: ref_proto::PROTOCOL_VERSION,
            cwd: cwd.to_string(),
            token,
            notify: Vec::new(),
            client_pid: Some(std::process::id()),
            relaunch_args: Some(std::env::args().skip(1).collect()),
            client_cwd: std::env::current_dir()
                .ok()
                .map(|p| p.to_string_lossy().into_owned()),
        },
    };
    let text = serde_json::to_string(&hello)?;
    ws.send(WsMessage::text(text)).await?;
    while let Some(frame) = ws.next().await {
        match frame? {
            WsMessage::Text(txt) => match inspect_keepalive(txt).await? {
                KeepaliveEvent::Hello(true) => return Ok(()),
                KeepaliveEvent::Hello(false) => anyhow::bail!("hello rejected"),
                _ => {}
            },
            WsMessage::Ping(payload) => {
                ws.send(WsMessage::Pong(payload)).await?;
            }
            WsMessage::Close(_) => anyhow::bail!("backend closed during hello"),
            WsMessage::Binary(_) | WsMessage::Pong(_) | WsMessage::Frame(_) => {}
        }
    }
    anyhow::bail!("backend disconnected during hello")
}

enum KeepaliveEvent {
    Hello(bool),
    Applying,
    Other,
}

async fn inspect_keepalive(text: Utf8Bytes) -> anyhow::Result<KeepaliveEvent> {
    #[derive(Deserialize)]
    struct Header {
        kind: CappedStr<256>,
        id: Option<u64>,
        ok: Option<bool>,
        from_version: Option<CappedStr<256>>,
        to_version: Option<CappedStr<256>>,
        relaunch: Option<bool>,
    }

    let large = text.len() > FAST_BYTES;
    let inspect = move || {
        if !text.trim_start().starts_with('{') {
            return Ok(KeepaliveEvent::Other);
        }
        let Ok(header) = serde_json::from_str::<Header>(text.as_str()) else {
            return Ok(KeepaliveEvent::Other);
        };
        for field in [&header.from_version, &header.to_version] {
            if field.as_ref().is_some_and(|s| s.0.is_none()) {
                anyhow::bail!("keepalive metadata limit");
            }
        }
        let Some(kind) = header.kind.0 else {
            anyhow::bail!("keepalive metadata limit");
        };
        Ok(match kind.as_str() {
            "response" if header.id == Some(KEEPALIVE_HELLO_ID) => header
                .ok
                .map_or(KeepaliveEvent::Other, KeepaliveEvent::Hello),
            "update_applying"
                if header.from_version.is_some()
                    && header.to_version.is_some()
                    && header.relaunch.is_some() =>
            {
                KeepaliveEvent::Applying
            }
            _ => KeepaliveEvent::Other,
        })
    };
    if large {
        slow(inspect)
            .await
            .map_err(|_| anyhow::anyhow!("keepalive scan failed"))?
    } else {
        inspect()
    }
}

async fn close_ws(ws: &mut Ws) {
    match tokio::time::timeout(KEEPALIVE_CLOSE_TIMEOUT, ws.close(None)).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => tracing::debug!("cannot close keepalive connection: {e}"),
        Err(_) => tracing::debug!("timed out closing keepalive connection"),
    }
}

/// The mock exits after its last client leaves, so a later tab may find it gone (or going):
/// start a new one, once, if connecting fails.
async fn connect_mock(slot: &Mutex<Option<MockBackend>>) -> Result<Ws, ConnectError> {
    let mut slot = slot.lock().await;
    let mut restarted = false;
    loop {
        let backend = running_mock(&mut slot).await?;
        match web_connector()
            .connect(backend.endpoint(), MOCK_CONNECT_TIMEOUT)
            .await
        {
            Ok(ws) => return Ok(ws),
            Err(e) if restarted => return Err(e),
            Err(_) => {
                if let Some(old) = slot.take()
                    && let Err(e) = old.shutdown().await
                {
                    tracing::warn!("stopping the mock backend failed: {e}");
                }
                restarted = true;
            }
        }
    }
}

async fn running_mock(slot: &mut Option<MockBackend>) -> Result<&MockBackend, ConnectError> {
    let running = match slot.as_mut() {
        Some(backend) => !backend
            .has_exited()
            .map_err(|e| ConnectError::MockStartFailed(e.to_string()))?,
        None => false,
    };
    if !running {
        return Ok(slot.insert(MockBackend::spawn().await?));
    }
    Ok(slot.as_ref().expect("checked above"))
}

async fn connect_mock_observer(slot: &Mutex<Option<MockBackend>>) -> Result<Ws, ConnectError> {
    let mut slot = slot.lock().await;
    let running = match slot.as_mut() {
        Some(backend) => !backend
            .has_exited()
            .map_err(|e| ConnectError::MockStartFailed(e.to_string()))?,
        None => false,
    };
    if !running {
        return Err(ConnectError::ObserverUnavailable(
            "no running backend found".into(),
        ));
    }
    let backend = slot.as_ref().expect("checked above");
    let Some(endpoint) = backend.observer_endpoint() else {
        return Err(ConnectError::ObserverUnavailable(
            "observer token is not configured for mock backend".into(),
        ));
    };
    web_connector()
        .connect(endpoint, MOCK_CONNECT_TIMEOUT)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use ref_proto::ServerFrame;
    use serde_json::json;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::net::TcpListener;

    const TEST_WAIT: Duration = Duration::from_secs(3);
    const NO_RESPAWN_WAIT: Duration = Duration::from_millis(150);

    type Peer = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;

    fn target(listener: &TcpListener) -> Endpoint {
        Endpoint {
            url: format!("ws://{}/", listener.local_addr().unwrap()),
            token: None,
        }
    }

    fn hello() -> WsMessage {
        WsMessage::text(r#"{"kind":"response","id":1,"ok":true,"result":{}}"#)
    }

    fn enqueue(keepalive: &Keepalive, listener: &TcpListener) -> oneshot::Receiver<()> {
        let (done, waiter) = oneshot::channel();
        let cmd = KeepaliveCmd::Ensure {
            endpoint: target(listener),
            done,
        };
        assert!(keepalive.tx.try_send(cmd).is_ok());
        waiter
    }

    async fn accept_hello(listener: &TcpListener) -> Peer {
        let stream = listener.accept().await.unwrap().0;
        let mut peer = tokio_tungstenite::accept_async(stream).await.unwrap();
        let text = peer.next().await.unwrap().unwrap().into_text().unwrap();
        let frame: ClientFrame = serde_json::from_str(text.as_str()).unwrap();
        assert_eq!(frame.id, Some(KEEPALIVE_HELLO_ID));
        assert!(matches!(frame.req, Request::Hello { .. }));
        peer
    }

    async fn ensure_peer(keepalive: &Keepalive, listener: &TcpListener) -> Peer {
        let confirm = async {
            let mut peer = accept_hello(listener).await;
            peer.send(hello()).await.unwrap();
            peer
        };
        let ((), mut peer) = tokio::join!(keepalive.ensure(target(listener)), confirm);
        check_ping(&mut peer).await;
        peer
    }

    async fn check_ping(peer: &mut Peer) {
        let ping = WsMessage::Ping(vec![1, 2, 3].into());
        peer.send(ping).await.unwrap();
        let WsMessage::Pong(data) = peer.next().await.unwrap().unwrap() else {
            panic!("expected a pong");
        };
        assert_eq!(data.as_ref(), [1u8, 2, 3]);
    }

    async fn check_disconnected(peer: &mut Peer) {
        assert!(matches!(peer.next().await, None | Some(Err(_))));
    }

    #[tokio::test]
    async fn ensure_commit_requires_live_waiter() {
        use futures_util::poll;

        let a = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let b = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let shutdown = CancellationToken::new();
        let keepalive = Keepalive::new(String::new(), shutdown.clone());

        // An idle, already upgraded candidate must be dropped without waiting for hello.
        let (done, waiter) = oneshot::channel();
        let attach = async {
            let endpoint = target(&b);
            let ws = web_connector().connect(&endpoint, TEST_WAIT).await.unwrap();
            let cmd = KeepaliveCmd::AttachExisting {
                ws: Box::new(ws),
                endpoint,
                done,
            };
            assert!(keepalive.tx.try_send(cmd).is_ok());
        };
        timeout(TEST_WAIT, async {
            let ((), mut idle) = tokio::join!(attach, accept_hello(&b));
            drop(waiter);
            check_disconnected(&mut idle).await;
        })
        .await
        .unwrap();

        let mut old = timeout(TEST_WAIT, ensure_peer(&keepalive, &a))
            .await
            .unwrap();
        timeout(TEST_WAIT, async {
            // Hold B at hello while filling the queue with cancelled commands.
            let waiter = enqueue(&keepalive, &b);
            let mut pending = accept_hello(&b).await;
            for _ in 0..MAX_ACTIVE {
                drop(enqueue(&keepalive, &b));
            }
            assert_eq!(keepalive.tx.capacity(), 0);
            drop(waiter);
            if let Err(error) = pending.send(hello()).await {
                use tokio_tungstenite::tungstenite::Error;
                assert!(matches!(error, Error::Io(_) | Error::ConnectionClosed));
            }
            check_disconnected(&mut pending).await;
            // This same-address command fences all earlier ones.
            keepalive.ensure(target(&a)).await;
            assert_eq!(keepalive.tx.capacity(), MAX_ACTIVE);
            assert!(timeout(NO_RESPAWN_WAIT, b.accept()).await.is_err());
            check_ping(&mut old).await;
        })
        .await
        .unwrap();

        // Lose the receiver in the final poll, after closed() was checked.
        timeout(TEST_WAIT, async {
            let (done, waiter) = oneshot::channel();
            let candidate = async {
                let next = connect_and_handshake(target(&b), "", &shutdown)
                    .await
                    .unwrap();
                drop(waiter);
                Some(next)
            };
            let confirm = async {
                let mut peer = accept_hello(&b).await;
                peer.send(hello()).await.unwrap();
                peer
            };
            let accept = accept_candidate(done, &shutdown, candidate);
            let (next, mut peer) = tokio::join!(accept, confirm);
            let step = next_step(next, &shutdown).await;
            assert!(matches!(step, ConnectedStep::Stay));
            check_disconnected(&mut peer).await;
            check_ping(&mut old).await;
        })
        .await
        .unwrap();

        // The old peer's close proves handoff. The receiver has never been polled.
        let mut new = timeout(TEST_WAIT, async {
            let waiter = enqueue(&keepalive, &b);
            let mut new = accept_hello(&b).await;
            assert!(timeout(NO_RESPAWN_WAIT, old.next()).await.is_err());
            new.send(hello()).await.unwrap();
            assert!(old.next().await.unwrap().unwrap().is_close());
            drop(waiter);
            check_disconnected(&mut old).await;
            check_ping(&mut new).await;
            new
        })
        .await
        .unwrap();

        timeout(TEST_WAIT, async {
            let waiter = enqueue(&keepalive, &a);
            let mut pending = accept_hello(&a).await;
            let queued: Vec<_> = (0..MAX_ACTIVE).map(|_| enqueue(&keepalive, &a)).collect();
            let submit = keepalive.ensure(target(&a));
            tokio::pin!(submit);
            assert!(poll!(&mut submit).is_pending());
            shutdown.cancel();
            assert!(poll!(&mut submit).is_ready());
            keepalive.shutdown().await;
            assert!(waiter.await.is_err());
            for waiter in queued {
                assert!(waiter.await.is_err());
            }
            check_disconnected(&mut pending).await;
            assert!(new.next().await.unwrap().unwrap().is_close());
            assert!(timeout(NO_RESPAWN_WAIT, a.accept()).await.is_err());
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn management_failure_is_local() {
        use tokio::sync::oneshot::error::TryRecvError;

        let a = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let b = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let shutdown = CancellationToken::new();
        let keepalive = Keepalive::new(String::new(), shutdown.clone());
        let mut old = timeout(TEST_WAIT, ensure_peer(&keepalive, &a))
            .await
            .unwrap();

        timeout(TEST_WAIT, async {
            let mut waiter = enqueue(&keepalive, &b);
            let mut peer = accept_hello(&b).await;
            let wrong = r#"{"kind":"response","id":2,"ok":true}"#;
            peer.send(WsMessage::text(wrong)).await.unwrap();
            check_ping(&mut peer).await;
            assert!(matches!(waiter.try_recv(), Err(TryRecvError::Empty)));
            let rejected = r#"{"kind":"response","id":1,"ok":false}"#;
            peer.send(WsMessage::text(rejected)).await.unwrap();
            assert!(waiter.await.is_err());
            assert!(peer.next().await.unwrap().unwrap().is_close());
            check_ping(&mut old).await;
        })
        .await
        .unwrap();

        // Keep the candidate open and silent for the real hello deadline.
        let started = Instant::now();
        timeout(KEEPALIVE_HANDSHAKE_TIMEOUT + TEST_WAIT, async {
            let waiter = enqueue(&keepalive, &b);
            let mut peer = accept_hello(&b).await;
            assert!(waiter.await.is_err());
            assert!(started.elapsed() >= KEEPALIVE_HANDSHAKE_TIMEOUT);
            assert!(peer.next().await.unwrap().unwrap().is_close());
            check_ping(&mut old).await;
        })
        .await
        .unwrap();

        timeout(TEST_WAIT, async {
            for fake in [
                json!({"kind":"sessions", "text":"update_applying"}),
                json!({"kind":"update_applying", "from_version":"a", "to_version":"b"}),
                json!({
                    "kind":"update_applying", "from_version":"a",
                    "to_version":"b", "relaunch":1
                }),
            ] {
                old.send(WsMessage::text(fake.to_string())).await.unwrap();
            }
            check_ping(&mut old).await;

            let oversized = json!({
                "kind":"update_applying", "from_version":"a".repeat(257),
                "to_version":"b", "relaunch":true
            });
            let oversized = WsMessage::text(oversized.to_string());
            old.send(oversized).await.unwrap();
            check_disconnected(&mut old).await;
            assert!(!shutdown.is_cancelled());
            assert!(timeout(NO_RESPAWN_WAIT, a.accept()).await.is_err());
            assert!(timeout(NO_RESPAWN_WAIT, b.accept()).await.is_err());

            let mut restored = ensure_peer(&keepalive, &a).await;
            let real = ServerFrame::UpdateApplying {
                from_version: "old".into(),
                to_version: "new".into(),
                relaunch: true,
            };
            let update = WsMessage::text(serde_json::to_string(&real).unwrap());
            let started = Instant::now();
            restored.send(update).await.unwrap();
            shutdown.cancelled().await;
            assert!(started.elapsed() >= UPDATE_APPLYING_FLUSH_GRACE);
            assert!(restored.next().await.unwrap().unwrap().is_close());
        })
        .await
        .unwrap();
        keepalive.shutdown().await;
    }

    #[tokio::test]
    async fn bounded_keepalive_replacement() {
        use futures_util::FutureExt as _;
        use tokio::io::AsyncWriteExt as _;

        let stopped = CancellationToken::new();
        stopped.cancel();
        let upstream = Upstream::auto(String::new(), stopped);
        assert!(upstream.attach_existing().now_or_never().is_some());
        upstream.shutdown().await;

        let local = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let other = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let shutdown = CancellationToken::new();
        let keepalive = Keepalive::new(String::new(), shutdown.clone());
        assert_eq!(keepalive.tx.max_capacity(), MAX_ACTIVE);
        let connector = web_connector();
        let endpoint = target(&local);
        let accept = async || {
            let stream = local.accept().await.unwrap().0;
            tokio_tungstenite::accept_async(stream).await.unwrap()
        };
        let (ws, mut old) = tokio::join!(connector.connect(&endpoint, TEST_WAIT), accept());
        let ws = ws.unwrap();
        assert_eq!(ws.get_config().max_frame_size, Some(MAX_UPSTREAM_FRAME));
        assert_eq!(ws.get_config().max_message_size, Some(MAX_UPSTREAM_MESSAGE));
        let confirm = async {
            assert!(old.next().await.unwrap().unwrap().is_text());
            old.send(hello()).await.unwrap();
        };
        tokio::join!(keepalive.attach_existing(ws, endpoint.clone()), confirm);
        timeout(TEST_WAIT, async {
            let dial = connector.connect(&endpoint, TEST_WAIT);
            let (ws, mut extra) = tokio::join!(dial, accept());
            let ws = ws.unwrap();
            keepalive.attach_existing(ws, endpoint.clone()).await;
            assert!(extra.next().await.unwrap().unwrap().is_close());
            check_ping(&mut old).await;
        })
        .await
        .unwrap();
        timeout(TEST_WAIT, keepalive.ensure(endpoint))
            .await
            .unwrap();
        assert!(timeout(NO_RESPAWN_WAIT, local.accept()).await.is_err());

        let replace = async {
            let stream = other.accept().await.unwrap().0;
            let mut new = tokio_tungstenite::accept_async(stream).await.unwrap();
            assert!(new.next().await.unwrap().unwrap().is_text());
            assert!(timeout(NO_RESPAWN_WAIT, old.next()).await.is_err());
            new.send(hello()).await.unwrap();
            assert!(old.next().await.unwrap().unwrap().is_close());
            new
        };
        let ((), mut new) = tokio::join!(keepalive.ensure(target(&other)), replace);
        let fake = json!({"kind":"sessions", "text":"update_applying"});
        let large = format!("{}{fake}", " ".repeat(FAST_BYTES));
        new.send(WsMessage::text(large)).await.unwrap();
        new.send(WsMessage::Ping(vec![7].into())).await.unwrap();
        assert!(new.next().await.unwrap().unwrap().is_pong());
        let mut header = vec![0x81, 127];
        header.extend_from_slice(&(MAX_UPSTREAM_FRAME as u64 + 1).to_be_bytes());
        new.get_mut().write_all(&header).await.unwrap();
        assert!(matches!(
            timeout(TEST_WAIT, new.next()).await,
            Ok(None | Some(Err(_)))
        ));
        assert!(!shutdown.is_cancelled());
        assert!(timeout(NO_RESPAWN_WAIT, other.accept()).await.is_err());
        keepalive.shutdown().await;
    }

    #[tokio::test]
    async fn keepalive_sends_hello_reuses_same_url_and_closes_on_shutdown() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let accept_count = Arc::new(AtomicUsize::new(0));
        let (hello_tx, hello_rx) = oneshot::channel();
        let (closed_tx, closed_rx) = oneshot::channel();
        let accepts = accept_count.clone();
        tokio::spawn(async move {
            let mut hello_tx = Some(hello_tx);
            let mut closed_tx = Some(closed_tx);
            while let Ok((stream, _)) = listener.accept().await {
                accepts.fetch_add(1, Ordering::SeqCst);
                let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                while let Some(Ok(msg)) = ws.next().await {
                    match msg {
                        WsMessage::Text(txt) => {
                            let frame: ClientFrame = serde_json::from_str(txt.as_str()).unwrap();
                            let id = frame.id.unwrap_or(0);
                            if let Some(tx) = hello_tx.take() {
                                let _ = tx.send(frame);
                            }
                            let resp = ServerFrame::Response {
                                id,
                                ok: true,
                                result: json!({ "protocol": ref_proto::PROTOCOL_VERSION }),
                                error: None,
                                code: None,
                            };
                            ws.send(WsMessage::text(serde_json::to_string(&resp).unwrap()))
                                .await
                                .unwrap();
                        }
                        WsMessage::Close(_) => {
                            if let Some(tx) = closed_tx.take() {
                                let _ = tx.send(());
                            }
                            break;
                        }
                        _ => {}
                    }
                }
            }
        });

        let shutdown = CancellationToken::new();
        let keepalive = Keepalive::new("/tmp/ref-web-ka-test".into(), shutdown);
        let endpoint = Endpoint {
            url: format!("ws://{addr}/"),
            token: Some("secret-token".into()),
        };
        keepalive.ensure(endpoint.clone()).await;
        let hello = tokio::time::timeout(TEST_WAIT, hello_rx)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(hello.id, Some(KEEPALIVE_HELLO_ID));
        match hello.req {
            Request::Hello {
                client,
                version,
                cwd,
                token,
                notify,
                client_pid,
                relaunch_args,
                client_cwd,
            } => {
                assert_eq!(client, KEEPALIVE_CLIENT_NAME);
                assert_eq!(version, ref_proto::PROTOCOL_VERSION);
                assert_eq!(cwd, "/tmp/ref-web-ka-test");
                assert_eq!(token.as_deref(), Some("secret-token"));
                assert!(notify.is_empty());
                assert_eq!(client_pid, Some(std::process::id()));
                assert!(relaunch_args.is_some());
                assert!(client_cwd.is_some());
            }
            other => panic!("expected Hello, got {other:?}"),
        }
        keepalive.ensure(endpoint).await;
        assert_eq!(accept_count.load(Ordering::SeqCst), 1);

        keepalive.shutdown().await;
        tokio::time::timeout(TEST_WAIT, closed_rx)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn keepalive_does_not_reconnect_when_server_closes() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let accept_count = Arc::new(AtomicUsize::new(0));
        let accepts = accept_count.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                accepts.fetch_add(1, Ordering::SeqCst);
                let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                if let Some(Ok(WsMessage::Text(txt))) = ws.next().await {
                    let frame: ClientFrame = serde_json::from_str(txt.as_str()).unwrap();
                    let resp = ServerFrame::Response {
                        id: frame.id.unwrap_or(0),
                        ok: true,
                        result: json!({ "protocol": ref_proto::PROTOCOL_VERSION }),
                        error: None,
                        code: None,
                    };
                    ws.send(WsMessage::text(serde_json::to_string(&resp).unwrap()))
                        .await
                        .unwrap();
                    let _ = ws.close(None).await;
                }
            }
        });

        let shutdown = CancellationToken::new();
        let keepalive = Keepalive::new("/tmp/ref-web-ka-close".into(), shutdown);
        keepalive
            .ensure(Endpoint {
                url: format!("ws://{addr}/"),
                token: None,
            })
            .await;
        tokio::time::sleep(NO_RESPAWN_WAIT).await;
        assert_eq!(accept_count.load(Ordering::SeqCst), 1);
        keepalive.shutdown().await;
    }

    #[tokio::test]
    async fn keepalive_answers_ping_and_ignores_broadcasts() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (pong_tx, pong_rx) = oneshot::channel();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let Some(Ok(WsMessage::Text(txt))) = ws.next().await else {
                panic!("expected Hello");
            };
            let frame: ClientFrame = serde_json::from_str(txt.as_str()).unwrap();
            let resp = ServerFrame::Response {
                id: frame.id.unwrap_or(0),
                ok: true,
                result: json!({ "protocol": ref_proto::PROTOCOL_VERSION }),
                error: None,
                code: None,
            };
            ws.send(WsMessage::text(serde_json::to_string(&resp).unwrap()))
                .await
                .unwrap();
            let broadcast = ServerFrame::Sessions {
                sessions: Vec::new(),
            };
            ws.send(WsMessage::text(serde_json::to_string(&broadcast).unwrap()))
                .await
                .unwrap();
            ws.send(WsMessage::Ping(vec![1, 2, 3].into()))
                .await
                .unwrap();
            while let Some(Ok(msg)) = ws.next().await {
                if let WsMessage::Pong(data) = msg {
                    assert_eq!(data.as_ref(), [1u8, 2, 3]);
                    let _ = pong_tx.send(());
                    break;
                }
            }
        });

        let shutdown = CancellationToken::new();
        let keepalive = Keepalive::new("/tmp/ref-web-ka-ping".into(), shutdown);
        keepalive
            .ensure(Endpoint {
                url: format!("ws://{addr}/"),
                token: None,
            })
            .await;
        tokio::time::timeout(TEST_WAIT, pong_rx)
            .await
            .unwrap()
            .unwrap();
        keepalive.shutdown().await;
    }

    #[tokio::test]
    async fn keepalive_triggers_graceful_shutdown_on_update_applying() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let Some(Ok(WsMessage::Text(txt))) = ws.next().await else {
                panic!("expected Hello");
            };
            let frame: ClientFrame = serde_json::from_str(txt.as_str()).unwrap();
            let resp = ServerFrame::Response {
                id: frame.id.unwrap_or(0),
                ok: true,
                result: json!({ "protocol": ref_proto::PROTOCOL_VERSION }),
                error: None,
                code: None,
            };
            ws.send(WsMessage::text(serde_json::to_string(&resp).unwrap()))
                .await
                .unwrap();
            let applying = ServerFrame::UpdateApplying {
                from_version: "0.2.6".into(),
                to_version: "0.2.7".into(),
                relaunch: true,
            };
            ws.send(WsMessage::text(serde_json::to_string(&applying).unwrap()))
                .await
                .unwrap();
            // Keep socket open briefly while ref-web flushes and closes.
            tokio::time::sleep(Duration::from_secs(1)).await;
        });

        let shutdown = CancellationToken::new();
        let keepalive = Keepalive::new("/tmp/ref-web-ka-update".into(), shutdown.clone());
        keepalive
            .ensure(Endpoint {
                url: format!("ws://{addr}/"),
                token: None,
            })
            .await;
        tokio::time::timeout(TEST_WAIT, shutdown.cancelled())
            .await
            .expect("shutdown should be cancelled on UpdateApplying");
        keepalive.shutdown().await;
    }
}
