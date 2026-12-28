//! WebSocket accept (IP allow-list + token check before upgrade), per-connection reader/writer.

use crate::hub::{Conn, Hub, PreviewPermits};
use crate::util::lock;
use futures_util::stream::SplitStream;
use futures_util::{SinkExt, StreamExt};
use ref_proto::{ClientFrame, InstanceInfo, Request, RestoreOffer, ServerFrame};
use serde::Serialize;
use serde_json::{Value, json};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message as WsMsg;
use tokio_tungstenite::tungstenite::handshake::server::{
    ErrorResponse, Request as HsRequest, Response as HsResponse,
};
use tokio_tungstenite::tungstenite::http::StatusCode;

/// Client name used by `ref-server --status/--stop`; such connections do not count as frontends.
pub(crate) const CONTROL_CLIENT: &str = "ref-server-cli";

/// Largest frame/message accepted from a client.
const MAX_CLIENT_MESSAGE: usize = 64 << 20;

/// Pause after a failed `accept` before trying again.
const ACCEPT_RETRY_DELAY: Duration = Duration::from_millis(100);

/// Time allowed to write the 403 answer to a rejected host.
const REJECT_WRITE_TIMEOUT: Duration = Duration::from_secs(2);

/// Time a client has to finish the WebSocket handshake.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Wait before sending a queue that holds only deltas, so that they go out in one batch.
const DELTA_COALESCE_WAIT: Duration = Duration::from_millis(30);

/// Pause that lets an error response reach the client before the connection is closed.
const CLOSE_GRACE: Duration = Duration::from_millis(50);

/// Time the writer task gets to finish after the connection ended.
const WRITER_JOIN_TIMEOUT: Duration = Duration::from_secs(2);
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);

/// `--allow-host` entry that admits every host.
const WILDCARD_HOST: &str = "*";

/// Query parameter that carries the token in the handshake URL.
const TOKEN_PARAM: &str = "token=";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessRole {
    Full,
    Observer,
}

#[derive(Debug, Clone, Default)]
pub struct Auth {
    pub any: bool,
    pub allowed: Vec<IpAddr>,
    /// Empty = no token required.
    pub token: String,
    /// Optional read-only observer token (must differ from `token` when set).
    pub observer_token: Option<String>,
}

impl Auth {
    pub fn with_observer_token(mut self, token: Option<String>) -> Self {
        self.observer_token = token.filter(|t| !t.is_empty());
        self
    }

    pub fn classify(&self, presented: Option<&str>) -> Option<AccessRole> {
        let obs = self.observer_token.as_deref().filter(|o| !o.is_empty());
        if self.token.is_empty() {
            if let Some(t) = presented
                && obs == Some(t)
            {
                return Some(AccessRole::Observer);
            }
            return Some(AccessRole::Full);
        }
        match presented {
            Some(t) if t == self.token => Some(AccessRole::Full),
            Some(t) if obs == Some(t) => Some(AccessRole::Observer),
            _ => None,
        }
    }

    fn ip_allowed(&self, ip: IpAddr) -> bool {
        let ip = ip.to_canonical();
        self.any || self.allowed.iter().any(|a| a.to_canonical() == ip)
    }
}

/// A host name or IP without whitespace and the brackets of an IPv6 literal.
pub fn bare_host(h: &str) -> &str {
    h.trim().trim_start_matches('[').trim_end_matches(']')
}

/// Resolve `--allow-host` entries (IPs, hostnames, `*`) into an [`Auth`].
pub fn resolve_hosts(hosts: &[String], token: String) -> (Auth, Vec<String>) {
    use std::net::ToSocketAddrs;
    let mut auth = Auth {
        token,
        ..Default::default()
    };
    let mut warnings = Vec::new();
    for h in hosts {
        let h = bare_host(h);
        if h.is_empty() {
            continue;
        }
        if h == WILDCARD_HOST {
            auth.any = true;
            continue;
        }
        if let Ok(ip) = h.parse::<IpAddr>() {
            auth.allowed.push(ip);
            continue;
        }
        match (h, 0u16).to_socket_addrs() {
            Ok(addrs) => {
                let mut n = 0;
                for a in addrs {
                    auth.allowed.push(a.ip());
                    n += 1;
                }
                if n == 0 {
                    warnings.push(format!("allow-host {h}: resolved to no addresses"));
                }
            }
            Err(e) => warnings.push(format!("allow-host {h}: cannot resolve: {e}")),
        }
    }
    if hosts.iter().any(|h| h.trim() == ref_proto::LOCALHOST) {
        auth.allowed.push(Ipv4Addr::LOCALHOST.into());
        auth.allowed.push(Ipv6Addr::LOCALHOST.into());
    }
    (auth, warnings)
}

fn query_token(uri: &str) -> Option<String> {
    let q = uri.split_once('?')?.1;
    for kv in q.split('&') {
        if let Some(v) = kv.strip_prefix(TOKEN_PARAM) {
            return Some(v.to_string());
        }
    }
    None
}

fn forbidden(text: &str) -> ErrorResponse {
    let mut r = ErrorResponse::new(Some(text.to_string()));
    *r.status_mut() = StatusCode::FORBIDDEN;
    r
}

/// Accept loop; returns when the hub shuts down.
pub(crate) async fn serve(hub: Arc<Hub>, listener: TcpListener, auth: Arc<Auth>) {
    loop {
        let accepted = tokio::select! {
            r = listener.accept() => r,
            _ = hub.shutdown.cancelled() => return,
        };
        match accepted {
            Ok((stream, peer)) => {
                let (hub, auth) = (hub.clone(), auth.clone());
                tokio::spawn(async move { handle_conn(hub, stream, peer, auth).await });
            }
            Err(e) => {
                tracing::warn!("accept failed: {e}");
                tokio::time::sleep(ACCEPT_RETRY_DELAY).await;
            }
        }
    }
}

async fn reject_raw(mut stream: TcpStream) {
    use tokio::io::AsyncWriteExt;
    let body = "Forbidden: host not allowed\n";
    let resp = format!(
        "HTTP/1.1 {}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        StatusCode::FORBIDDEN,
        body.len()
    );
    // Best effort: the peer is being turned away, a failed write or shutdown changes nothing.
    let _ = tokio::time::timeout(REJECT_WRITE_TIMEOUT, stream.write_all(resp.as_bytes())).await;
    let _ = stream.shutdown().await;
}

async fn handle_conn(hub: Arc<Hub>, stream: TcpStream, peer: SocketAddr, auth: Arc<Auth>) {
    if !auth.ip_allowed(peer.ip()) {
        tracing::warn!(%peer, "rejected connection: host not allowed");
        reject_raw(stream).await;
        return;
    }
    // Only a latency tweak; the connection works without it.
    let _ = stream.set_nodelay(true);
    let Some((ws, query_role)) = accept_ws(stream, peer, &auth).await else {
        return;
    };
    let conn = hub.add_conn();
    {
        conn.lock().is_local = peer.ip().to_canonical().is_loopback();
    }
    tracing::info!(%peer, conn = conn.id, "connection opened");
    let (sink, source) = ws.split();
    let mut writer = tokio::spawn(write_loop(conn.clone(), sink, WRITE_TIMEOUT));
    read_loop(&hub, &conn, source, &auth, query_role).await;
    tracing::info!(conn = conn.id, "connection closed");
    finish(&hub, &conn);
    let joined = match tokio::time::timeout(WRITER_JOIN_TIMEOUT, &mut writer).await {
        Ok(result) => result,
        Err(_) => {
            writer.abort();
            writer.await
        }
    };
    if joined.is_err() {
        tracing::warn!(conn = conn.id, "websocket writer terminated");
    }
}

/// WebSocket handshake with the token check of the URL. Returns the stream and the role
/// granted by `?token=`, if any.
async fn accept_ws(
    stream: TcpStream,
    peer: SocketAddr,
    auth: &Auth,
) -> Option<(WebSocketStream<TcpStream>, Option<AccessRole>)> {
    let mut query_role = None;
    // The handshake callback signature (and its large `ErrorResponse`) is fixed by tungstenite.
    #[allow(clippy::result_large_err)]
    let cb = |req: &HsRequest, resp: HsResponse| -> Result<HsResponse, ErrorResponse> {
        match query_token(&req.uri().to_string()) {
            Some(t) => match auth.classify(Some(&t)) {
                Some(role) => {
                    query_role = Some(role);
                    Ok(resp)
                }
                None => Err(forbidden("invalid token")),
            },
            None => Ok(resp),
        }
    };
    // Prompts carry pasted images: allow one frame up to the whole message limit (the 16 MiB
    // default frame limit is lower than the 64 MiB message limit).
    let cfg = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default()
        .max_message_size(Some(MAX_CLIENT_MESSAGE))
        .max_frame_size(Some(MAX_CLIENT_MESSAGE));
    let accepted = tokio::time::timeout(
        HANDSHAKE_TIMEOUT,
        tokio_tungstenite::accept_hdr_async_with_config(stream, cb, Some(cfg)),
    )
    .await;
    match accepted {
        Ok(Ok(ws)) => Some((ws, query_role)),
        Ok(Err(_)) => {
            tracing::debug!(%peer, "websocket handshake failed");
            None
        }
        Err(_) => {
            tracing::debug!(%peer, "websocket handshake timed out");
            None
        }
    }
}

/// Sends the queued frames of the connection until it is killed or the client is too slow.
async fn write_loop<S>(conn: Arc<Conn>, mut sink: S, deadline: Duration)
where
    S: futures_util::Sink<WsMsg> + Unpin,
{
    loop {
        tokio::select! {
            _ = conn.out.notify.notified() => {}
            _ = conn.kill.cancelled() => break,
        }
        if conn.out.only_deltas() && !conn.kill.is_cancelled() {
            tokio::time::sleep(DELTA_COALESCE_WAIT).await;
        }
        if conn.out.overflow.load(std::sync::atomic::Ordering::SeqCst) {
            tracing::warn!(conn = conn.id, "client too slow; dropping connection");
            break;
        }
        let flush = async {
            for (frame, permits) in conn.out.take() {
                let txt = serde_json::to_string(&frame).expect("ServerFrame serializes");
                sink.feed(WsMsg::text(txt)).await?;
                if permits.is_some() {
                    sink.flush().await?;
                    drop(permits);
                }
            }
            sink.flush().await
        };
        tokio::select! {
            biased;
            result = tokio::time::timeout(deadline, flush) => {
                if !matches!(result, Ok(Ok(()))) {
                    break;
                }
            }
            _ = conn.kill.cancelled() => break,
        }
        if conn.kill.is_cancelled() {
            break;
        }
    }
    conn.kill.cancel();
    drop(conn.out.take());
}

/// Reads client frames until the connection ends: the hello first, then requests.
async fn read_loop(
    hub: &Arc<Hub>,
    conn: &Arc<Conn>,
    mut source: SplitStream<WebSocketStream<TcpStream>>,
    auth: &Auth,
    query_role: Option<AccessRole>,
) {
    let mut control_only = false;
    loop {
        let msg = tokio::select! {
            m = source.next() => m,
            _ = conn.kill.cancelled() => break,
            _ = hub.shutdown.cancelled() => break,
        };
        let text = match msg {
            Some(Ok(WsMsg::Text(t))) => t.to_string(),
            Some(Ok(WsMsg::Binary(b))) => String::from_utf8_lossy(&b).to_string(),
            Some(Ok(WsMsg::Close(_))) | None => break,
            Some(Err(_)) => {
                tracing::debug!(conn = conn.id, "websocket read failed");
                break;
            }
            Some(Ok(_)) => continue,
        };
        let frame: ClientFrame = match serde_json::from_str(&text) {
            Ok(f) => f,
            Err(_) => {
                invalid_frame(conn, &text);
                if !conn.lock().hello {
                    tokio::time::sleep(CLOSE_GRACE).await;
                    break;
                }
                continue;
            }
        };
        if !conn.lock().hello {
            let mismatched_control = matches!(
                &frame.req,
                Request::Hello { client, version, .. }
                    if client == CONTROL_CLIENT && *version != ref_proto::PROTOCOL_VERSION
            );
            if !handle_hello(hub, conn, auth, query_role, frame).await {
                break;
            }
            control_only = mismatched_control;
            continue;
        }
        // Cross-version CLI compatibility covers --status and --stop only. Gate
        // before any dispatch, including spawned image and update requests.
        if control_only && !matches!(&frame.req, Request::ListSessions | Request::Shutdown) {
            let error = crate::api::ApiError::coded(
                ref_proto::ERR_PROTOCOL_MISMATCH,
                "Protocol mismatch. Only status and shutdown are available.",
            );
            send_rpc_result(conn, frame.id, Err(error), None);
            continue;
        }
        if let Request::GetImage { image_id, .. } = &frame.req
            && ref_proto::parse_markdown_image_id(image_id).is_some()
            && !conn.lock().readonly
        {
            dispatch_preview(hub, conn, frame);
            continue;
        }
        if !conn.lock().readonly && is_async_update_request(&frame.req) {
            let hub = hub.clone();
            let conn = conn.clone();
            let id = frame.id;
            let req = frame.req;
            tokio::spawn(async move {
                let res = tokio::select! {
                    r = crate::api::handle(&hub, &conn, req) => r,
                    _ = hub.shutdown.cancelled() => return,
                };
                send_rpc_result(&conn, id, res, None);
            });
            continue;
        }
        #[cfg(test)]
        let attach = matches!(&frame.req, Request::Attach { .. });
        let res = crate::api::handle(hub, conn, frame.req).await;
        #[cfg(test)]
        if attach && res.is_ok() && let Some(id) = frame.id {
            after_attach(hub, id).await;
        }
        send_rpc_result(conn, frame.id, res, None);
    }
}

#[cfg(test)]
async fn after_attach(hub: &Hub, id: u64) {
    if let Some((target, hit, release)) = hub.attach_gate.get() && id == *target {
        hit.notify_one();
        assert!(tokio::time::timeout(crate::ops::SESSION_STOP_WAIT, release.notified()).await.is_ok());
    }
}

// Serde diagnostics can quote arbitrary request keys and values. Read only the
// envelope, independently so that a bad or ambiguous op cannot hide a valid id.
fn invalid_frame(conn: &Conn, text: &str) {
    #[derive(serde::Deserialize)]
    struct Correlation {
        id: u64,
    }
    #[derive(serde::Deserialize)]
    struct Operation {
        op: String,
    }

    // Derived structs also accept positional arrays; those are not RPC envelopes.
    let (id, reset) = if text.trim_start().starts_with('{') {
        let id = serde_json::from_str::<Correlation>(text).ok().map(|f| f.id);
        let reset = serde_json::from_str::<Operation>(text)
            .is_ok_and(|f| f.op == "preview_config_reset");
        (id, reset)
    } else {
        (None, false)
    };
    let error = if reset {
        crate::api::ApiError::coded(ref_proto::ERR_INVALID_RESET, "Invalid reset target.")
    } else if id.is_some() {
        "Invalid request.".into()
    } else {
        "Invalid frame.".into()
    };
    send_rpc_result(conn, id, Err(error), None);
}

/// Handles the first frame, which must be an authorized hello. Returns false to close the
/// connection.
async fn handle_hello(
    hub: &Arc<Hub>,
    conn: &Arc<Conn>,
    auth: &Auth,
    query_role: Option<AccessRole>,
    frame: ClientFrame,
) -> bool {
    let Request::Hello {
        client,
        version,
        cwd,
        token,
        notify,
        client_pid,
        relaunch_args,
        client_cwd,
    } = frame.req
    else {
        reject_frame(conn, frame.id, "first frame must be hello".into()).await;
        return false;
    };
    let role = match query_role {
        Some(r) => r,
        None => match auth.classify(token.as_deref()) {
            Some(r) => r,
            None => {
                reject_frame(conn, frame.id, "invalid or missing token".into()).await;
                return false;
            }
        },
    };
    let readonly = role == AccessRole::Observer;
    // Keep custom client names out of logs and error responses.
    let label = match client.as_str() {
        name @ ("ref" | "ref-tui" | "ref-web" | "ref-gui" | CONTROL_CLIENT) => name,
        _ => "unknown",
    };
    if version != ref_proto::PROTOCOL_VERSION && (readonly || client != CONTROL_CLIENT) {
        reject_frame(
            conn,
            frame.id,
            crate::api::ApiError::coded(
                ref_proto::ERR_PROTOCOL_MISMATCH,
                protocol_mismatch_text(label, version),
            ),
        )
        .await;
        return false;
    }
    let is_frontend = !readonly && client != CONTROL_CLIENT;
    let cwd = if readonly {
        String::new()
    } else {
        hub.effective_cwd(&cwd)
    };
    {
        let mut st = conn.lock();
        st.hello = true;
        st.readonly = readonly;
        st.frontend = is_frontend;
        st.cwd = cwd.clone();
        st.client = client.clone();
        if !readonly {
            st.notify = notify.into_iter().collect();
            st.client_pid = client_pid;
            st.relaunch_args = relaunch_args.unwrap_or_default();
            st.client_cwd = client_cwd;
        }
    }
    if is_frontend {
        hub.frontend_joined();
    }
    tracing::info!(conn = conn.id, client = label, version, readonly, "hello");
    if let Some(id) = frame.id {
        hub.last_open.send_with_offer(|offer| {
            conn.send(ServerFrame::Response {
                id,
                ok: true,
                result: hello_result(hub, &cwd, readonly, offer),
                error: None,
                code: None,
            });
        });
    }
    conn.send(ServerFrame::Sessions {
        sessions: hub.infos(),
    });
    true
}

/// Answers a refused first frame and gives the answer time to arrive before the close.
async fn reject_frame(conn: &Conn, id: Option<u64>, err: crate::api::ApiError) {
    if let Some(id) = id {
        conn.send(err_frame(id, err));
    }
    tokio::time::sleep(CLOSE_GRACE).await;
}

fn protocol_mismatch_text(client: &str, version: u32) -> String {
    let server_ver = ref_proto::APP_VERSION;
    let proto = ref_proto::PROTOCOL_VERSION;
    if version < proto {
        format!(
            "ref-server {server_ver} speaks protocol {proto}, but this client ({client}) speaks protocol {version}. Update the client to the same version as ref-server."
        )
    } else {
        format!(
            "ref-server {server_ver} speaks protocol {proto}, but this client ({client}) speaks protocol {version}. Restart the backend with the same version as the client (ref-server --stop, then start ref again)."
        )
    }
}

/// The instance as clients see it: everything but the token.
#[derive(Serialize)]
struct PublicInstance {
    pid: u32,
    port: u16,
    bind: String,
    allow_hosts: Vec<String>,
    idle_timeout: i64,
    started_at: i64,
    version: String,
}

impl From<&InstanceInfo> for PublicInstance {
    fn from(i: &InstanceInfo) -> Self {
        PublicInstance {
            pid: i.pid,
            port: i.port,
            bind: i.bind.clone(),
            allow_hosts: i.allow_hosts.clone(),
            idle_timeout: i.idle_timeout,
            started_at: i.started_at,
            version: i.version.clone(),
        }
    }
}

/// Result of the hello request.
fn hello_result(hub: &Hub, cwd: &str, readonly: bool, offer: Option<RestoreOffer>) -> Value {
    let instance = (!readonly)
        .then(|| lock(&hub.instance).as_ref().map(PublicInstance::from))
        .flatten();
    let mut res = json!({
        "server_version": ref_proto::APP_VERSION,
        "protocol": ref_proto::PROTOCOL_VERSION,
        "instance": instance,
        "cwd": cwd,
    });
    if readonly {
        res["readonly"] = Value::Bool(true);
    } else {
        res["restore_offer"] = json!(offer);
    }
    res
}

fn finish(hub: &Arc<Hub>, conn: &Arc<Conn>) {
    conn.out.notify.notify_one();
    hub.remove_conn(conn.id);
}

fn dispatch_preview(hub: &Arc<Hub>, conn: &Arc<Conn>, frame: ClientFrame) {
    let permits = conn
        .preview_slots
        .clone()
        .try_acquire_owned()
        .and_then(|c| {
            hub.preview_slots
                .clone()
                .try_acquire_owned()
                .map(|h| (c, h))
        });
    let Ok(permits) = permits else {
        let busy = crate::markdown_preview::PreviewError::Busy;
        send_rpc_result(conn, frame.id, Err(busy.into()), None);
        return;
    };
    let (hub, conn) = (hub.clone(), conn.clone());
    tokio::spawn(async move {
        let res = tokio::select! {
            biased;
            _ = conn.kill.cancelled() => return,
            _ = hub.shutdown.cancelled() => return,
            r = crate::api::handle(&hub, &conn, frame.req) => r,
        };
        send_rpc_result(&conn, frame.id, res, Some(permits));
    });
}

fn is_async_update_request(req: &Request) -> bool {
    matches!(
        req,
        Request::CheckUpdate { .. }
            | Request::ListReleases { .. }
            | Request::GetReleaseNotes { .. }
            | Request::ApplyUpdate { .. }
    )
}

fn send_rpc_result(
    conn: &Conn,
    id: Option<u64>,
    res: Result<Value, crate::api::ApiError>,
    permits: Option<PreviewPermits>,
) {
    if let Some(id) = id {
        let reply = match res {
            Ok(result) => ServerFrame::Response {
                id,
                ok: true,
                result,
                error: None,
                code: None,
            },
            Err(e) => err_frame(id, e),
        };
        conn.out.enqueue(reply, permits);
    } else if let Err(e) = res {
        conn.send(ServerFrame::Toast {
            level: ref_proto::ToastLevel::Error,
            text: e.message,
        });
    }
}

fn err_frame(id: u64, e: crate::api::ApiError) -> ServerFrame {
    ServerFrame::Response {
        id,
        ok: false,
        result: Value::Null,
        error: Some(e.message),
        code: e.code.map(str::to_string),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type ClientWs = tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >;

    #[tokio::test]
    async fn stalled_writer_releases_preview_slots() {
        use tokio::io::AsyncReadExt;
        use tokio_tungstenite::tungstenite::protocol::Role;

        let name = format!("ref-stall-{}", crate::util::random_hex(6));
        let hub = Hub::new(crate::HubOptions::new(std::env::temp_dir().join(name)));
        let slots = hub.preview_slots.available_permits();
        for cancel in [true, false] {
            let conn = hub.add_conn();
            let (writer, mut peer) = tokio::io::duplex(16);
            let ws = WebSocketStream::from_raw_socket(writer, Role::Server, None).await;
            let permits = (
                conn.preview_slots.clone().try_acquire_owned().unwrap(),
                hub.preview_slots.clone().try_acquire_owned().unwrap(),
            );
            let result = Ok(json!({"data": "a".repeat(1024)}));
            send_rpc_result(&conn, Some(1), result, Some(permits));
            let deadline = if cancel {
                WRITE_TIMEOUT
            } else {
                Duration::from_millis(100)
            };
            let writer = tokio::spawn(write_loop(conn.clone(), ws, deadline));
            peer.read_u8().await.unwrap();
            if cancel {
                conn.kill.cancel();
            }
            tokio::time::timeout(WRITER_JOIN_TIMEOUT, writer)
                .await
                .unwrap()
                .unwrap();
            assert!(conn.kill.is_cancelled());
            assert_eq!(hub.preview_slots.available_permits(), slots);
            let other = hub.add_conn();
            assert!(other.preview_slots.try_acquire().is_ok());
            assert!(hub.preview_slots.try_acquire().is_ok());
        }
    }

    async fn through_ping(ws: &mut ClientWs) -> Vec<ServerFrame> {
        send_frame(ws, 99, Request::Ping).await;
        tokio::time::timeout(crate::ops::SESSION_STOP_WAIT, async {
            let mut seen = vec![];
            while let Some(Ok(WsMsg::Text(t))) = ws.next().await {
                let f = serde_json::from_str(&t).unwrap_or_else(|_| panic!("decode"));
                if matches!(f, ServerFrame::Response { id: 99, ok: true, .. }) {
                    return seen;
                }
                seen.push(f);
            }
            panic!("missing ping");
        }).await.expect("ping timeout")
    }

    #[tokio::test]
    async fn attach_response_precedes_later_changes() {
        use crate::ops::tests::attach_req;
        use ref_proto::{MessageSource, SessionEvent};
        for watch in [false, true] {
            let dir = std::env::temp_dir().join(crate::util::random_hex(16));
            assert!(std::fs::create_dir(&dir).is_ok());
            let mut opts = crate::HubOptions::new(dir.clone());
            opts.home = None;
            opts.config_loader = Arc::new(|_| ref_config::Config::default());
            let (auth, _) = resolve_hosts(&["127.0.0.1".into()], String::new());
            let running = crate::start(opts, "127.0.0.1", 0, auth).await.unwrap_or_else(|_| panic!("start"));
            let hub = &running.hub;
            let (_, hit, release) = hub.attach_gate.get_or_init(|| (3, Default::default(), Default::default()));
            let cwd = dir.to_string_lossy().to_string();
            let s = crate::ops::create_session(hub, crate::ops::CreateOpts {
                cwd: cwd.clone(), agent: None, model: None, name: None, unique_suffix: false,
                parent: None, must_report: false, goal: None,
            }).await.unwrap_or_else(|_| panic!("create"));
            let msg = crate::session::user_message(MessageSource::Human, "withdraw".into(), vec![]);
            s.lock().messages.push(msg.clone());
            let url = format!("ws://{}/", running.addr);
            let connect = || async {
                let (mut ws, _) = tokio_tungstenite::connect_async(&url).await.unwrap_or_else(|_| panic!("connect"));
                send_frame(&mut ws, 1, Request::Hello {
                    client: "test".into(), version: ref_proto::PROTOCOL_VERSION, cwd: cwd.clone(),
                    token: None, notify: vec![], client_pid: None, relaunch_args: None, client_cwd: None,
                }).await;
                assert!(next_response(&mut ws, crate::ops::SESSION_STOP_WAIT).await.1);
                ws
            };
            let (mut c, mut d) = (connect().await, connect().await);
            send_frame(&mut c, 2, Request::WatchAll { enabled: watch }).await;
            assert!(next_response(&mut c, crate::ops::SESSION_STOP_WAIT).await.1);
            send_frame(&mut c, 3, attach_req(&s, true)).await;
            assert!(tokio::time::timeout(crate::ops::SESSION_STOP_WAIT, hit.notified()).await.is_ok());
            send_frame(&mut d, 4, Request::Undo { session_id: s.id.clone(), message_id: Some(msg.id) }).await;
            let undone = next_response(&mut d, crate::ops::SESSION_STOP_WAIT).await.1;
            release.notify_one();
            let frames = through_ping(&mut c).await;
            let mut order = vec![];
            for frame in frames {
                match frame {
                    ServerFrame::Response { id: 3, ok: true, result, .. } => {
                        assert!(result["snapshot"]["messages"].as_array().is_some_and(|m| m.len() == 1));
                        order.push(1);
                    }
                    ServerFrame::Response { .. } => panic!("unexpected reply"),
                    ServerFrame::Event { session_id, event: SessionEvent::Reset { messages, .. } } => {
                        assert!(session_id == s.id && messages.is_empty());
                        order.push(2);
                    }
                    _ => {}
                }
            }
            assert!(undone);
            assert_eq!(order, [1, 2]);
            send_frame(&mut d, 5, attach_req(&s, false)).await;
            let (_, ok, result, _) = next_response(&mut d, crate::ops::SESSION_STOP_WAIT).await;
            assert!(ok && result["snapshot"]["messages"] == json!([]));
            hub.shutdown.cancel();
            assert!(running.task.await.is_ok());
        }
    }

    #[tokio::test]
    async fn slow_preview_does_not_block_ping() {
        use crate::session::{Session, user_message};
        use ref_proto::{MessageSource, Role, SessionInfo, SessionStatus};
        use sha2::{Digest, Sha256};

        let name = format!("preview-race-{}", crate::util::random_hex(6));
        let dir = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        image::DynamicImage::new_rgba8(2, 2)
            .save(dir.join("preview.png"))
            .unwrap();
        let mut opts = crate::HubOptions::new(dir.join("data"));
        opts.home = None;
        opts.config_loader = Arc::new(|_| ref_config::Config::default());
        let (auth, _) = resolve_hosts(&["127.0.0.1".into()], String::new());
        let running = crate::start(opts, "127.0.0.1", 0, auth).await.unwrap();
        let hub = &running.hub;
        let (entered, release) = hub.preview_gate.get_or_init(Default::default);
        let raw = include_str!("../../proto/fixtures/session_event/info.json");
        let fixture: Value = serde_json::from_str(raw).unwrap();
        let mut info: SessionInfo = serde_json::from_value(fixture["info"].clone()).unwrap();
        info.cwd = dir.to_str().unwrap().into();
        info.status = SessionStatus::Idle;
        let human = user_message(MessageSource::Human, "show".into(), vec![]);
        let mut answer = user_message(MessageSource::Human, "![](preview.png)".into(), vec![]);
        answer.role = Role::Assistant;
        answer.time_end = Some(1);
        let digest = Sha256::digest(b"preview.png");
        let image_id = format!("{}:m0:{digest:x}", answer.id);
        let messages = vec![human.clone(), answer];
        let s = Session::new(info, messages, Default::default(), false, false);
        hub.insert_session(s.clone());
        crate::ops::persist(hub, &s);
        {
            let mut st = s.lock();
            st.messages.clear();
            st.window_start_seq = 2;
        }
        let url = format!("ws://{}/", running.addr);
        let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
        let hello = Request::Hello {
            client: "test".into(),
            version: ref_proto::PROTOCOL_VERSION,
            cwd: dir.to_string_lossy().into(),
            token: None,
            notify: vec![],
            client_pid: None,
            relaunch_args: None,
            client_cwd: None,
        };
        let wait = Duration::from_secs(5);
        send_frame(&mut ws, 1, hello).await;
        assert!(next_response(&mut ws, wait).await.1);
        send_frame(&mut ws, 2, Request::WatchAll { enabled: true }).await;
        assert!(next_response(&mut ws, wait).await.1);
        let preview = Request::GetImage {
            session_id: s.id.clone(),
            image_id,
        };
        send_frame(&mut ws, 3, preview).await;
        tokio::time::timeout(wait, entered.notified())
            .await
            .unwrap();
        send_frame(&mut ws, 4, Request::Ping).await;
        let (id, ok, _, _) = next_response(&mut ws, wait).await;
        assert_eq!((id, ok), (4, true));
        let undo = Request::Undo {
            session_id: s.id.clone(),
            message_id: Some(human.id),
        };
        send_frame(&mut ws, 5, undo).await;
        let (id, ok, _, err) = next_response(&mut ws, wait).await;
        assert_eq!((id, ok), (5, true), "{err:?}");
        assert!(s.lock().messages.is_empty());
        release.notify_one();
        let response = async {
            while let Some(Ok(WsMsg::Text(text))) = ws.next().await {
                let frame: Value = serde_json::from_str(&text).unwrap();
                if frame["id"] == 3 {
                    return frame;
                }
            }
            panic!("connection closed during preview");
        };
        let frame = tokio::time::timeout(wait, response).await.unwrap();
        assert_eq!(frame["code"], "preview_unbound");
        assert_eq!(frame["ok"], false);
        assert!(frame["result"].is_null());
        running.hub.shutdown.cancel();
        running.task.await.unwrap();
    }

    #[tokio::test]
    async fn saturated_preview_slots_reject_before_spawn() {
        let name = format!("ref-preview-{}", crate::util::random_hex(6));
        let hub = Hub::new(crate::HubOptions::new(std::env::temp_dir().join(name)));
        let conn = hub.add_conn();
        conn.lock().hello = true;
        conn.lock().frontend = true;
        let slots = hub.preview_slots.available_permits();
        // The current-thread executor cannot poll these tasks before we yield.
        for id in 1..=3 {
            let frame = ClientFrame {
                id: Some(id),
                req: Request::GetImage {
                    session_id: "live".into(),
                    image_id: format!("msg:m0:{}", "a".repeat(64)),
                },
            };
            dispatch_preview(&hub, &conn, frame);
        }
        let pong = crate::api::handle(&hub, &conn, Request::Ping)
            .await
            .unwrap();
        assert_eq!(pong, json!({}));
        assert_eq!(conn.preview_slots.available_permits(), 0);
        let frames = conn.out.drain();
        assert!(
            matches!(&frames[..], [ServerFrame::Response { id: 3, code: Some(code), .. }] if code == "preview_busy")
        );
        conn.kill.cancel();
        tokio::task::yield_now().await;
        assert_eq!(hub.preview_slots.available_permits(), slots);
        assert!(conn.out.drain().is_empty());
    }

    #[tokio::test]
    async fn hello_result_carries_the_offer_for_frontends_only() {
        let name = format!("ref-hello-{}", crate::util::random_hex(6));
        let hub = Hub::new(crate::HubOptions::new(std::env::temp_dir().join(name)));
        let offer = RestoreOffer {
            sessions: Vec::new(),
            viewed: None,
        };

        let frontend = hello_result(&hub, "/work", false, Some(offer.clone()));
        assert_eq!(frontend["restore_offer"], json!(offer));

        let observer = hello_result(&hub, "", true, Some(offer));
        assert!(observer.get("restore_offer").is_none());
    }

    async fn send_frame(ws: &mut ClientWs, id: u64, req: Request) {
        let text = serde_json::to_string(&ClientFrame { id: Some(id), req })
            .unwrap_or_else(|_| panic!("encode"));
        assert!(ws.send(WsMsg::text(text)).await.is_ok());
    }

    async fn next_response(
        ws: &mut ClientWs,
        timeout: Duration,
    ) -> (u64, bool, Value, Option<String>) {
        let fut = async {
            while let Some(msg) = ws.next().await {
                let Ok(WsMsg::Text(text)) = msg else {
                    continue;
                };
                if let ServerFrame::Response {
                    id,
                    ok,
                    result,
                    error,
                    ..
                } = serde_json::from_str(&text).unwrap()
                {
                    return (id, ok, result, error);
                }
            }
            panic!("websocket closed before response");
        };
        tokio::time::timeout(timeout, fut)
            .await
            .expect("timed out waiting for response")
    }

    #[test]
    fn hosts() {
        let (a, _) = resolve_hosts(
            &["127.0.0.1".into(), "::1".into(), "localhost".into()],
            "t".into(),
        );
        assert!(a.ip_allowed("127.0.0.1".parse().unwrap()));
        assert!(a.ip_allowed("::ffff:127.0.0.1".parse().unwrap()));
        assert!(!a.ip_allowed("10.0.0.1".parse().unwrap()));
        let (b, _) = resolve_hosts(&["*".into()], String::new());
        assert!(b.ip_allowed("10.0.0.1".parse().unwrap()));
        assert_eq!(query_token("/?a=1&token=abc").as_deref(), Some("abc"));
        assert_eq!(query_token("/"), None);
    }

    #[tokio::test]
    async fn slow_update_rpc_does_not_head_of_line_block_other_requests() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio_util::sync::CancellationToken;

        assert!(is_async_update_request(&Request::CheckUpdate {
            force: None,
            include_prerelease: None,
        }));
        assert!(is_async_update_request(&Request::ListReleases {
            page: None,
            per_page: None,
            include_prerelease: None,
            summary_only: None,
        }));
        assert!(is_async_update_request(&Request::GetReleaseNotes {
            tag: "v0.2.7".into(),
        }));
        assert!(is_async_update_request(&Request::ApplyUpdate {
            tag: None,
            include_prerelease: None,
        }));
        assert!(!is_async_update_request(&Request::GetUpdateStatus));
        assert!(!is_async_update_request(&Request::ListSessions));

        let gh_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gh_addr = gh_listener.local_addr().unwrap();
        let http_reached = CancellationToken::new();
        let http_release = CancellationToken::new();
        let http_stop = CancellationToken::new();
        let gh_server = tokio::spawn({
            let http_reached = http_reached.clone();
            let http_release = http_release.clone();
            let http_stop = http_stop.clone();
            async move {
                loop {
                    let accepted = tokio::select! {
                        r = gh_listener.accept() => r,
                        _ = http_stop.cancelled() => break,
                    };
                    let Ok((mut stream, _)) = accepted else {
                        break;
                    };
                    let http_reached = http_reached.clone();
                    let http_release = http_release.clone();
                    let http_stop = http_stop.clone();
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        let Ok(n) = stream.read(&mut buf).await else {
                            return;
                        };
                        if n == 0 {
                            return;
                        }
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let path = req
                            .lines()
                            .next()
                            .and_then(|l| l.split_whitespace().nth(1))
                            .unwrap_or("/");
                        http_reached.cancel();
                        tokio::select! {
                            _ = http_release.cancelled() => {}
                            _ = http_stop.cancelled() => return,
                        }
                        let (status, reason, body) = if path == "/index.json" {
                            (
                                200,
                                "OK",
                                r#"{"schema_version":1,"generated_at":"2026-12-13T16:10:00Z","latest_stable":null,"latest_all":null,"releases":[]}"#,
                            )
                        } else {
                            (404, "Not Found", r#"{"message":"Not Found"}"#)
                        };
                        let resp = format!(
                            "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                        let _ = stream.shutdown().await;
                    });
                }
            }
        });

        let dir =
            std::env::temp_dir().join(format!("ref-ws-update-hol-{}", crate::util::random_hex(8)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let cfg = ref_config::Config {
            proxy: ref_config::ProxyConfig::Direct,
            ..Default::default()
        };
        let mut opts = crate::HubOptions::new(dir.join("data"));
        opts.home = None;
        opts.state_dir = Some(dir.join("state"));
        opts.config_loader = Arc::new(move |_| cfg.clone());

        let (auth, _) = resolve_hosts(&["127.0.0.1".into()], String::new());
        let running = crate::start(opts, "127.0.0.1", 0, auth).await.unwrap();
        running.hub.update.set_api_base(format!("http://{gh_addr}"));

        let ws_url = format!("ws://127.0.0.1:{}/", running.addr.port());
        let (mut ws, _) = tokio_tungstenite::connect_async(ws_url).await.unwrap();

        send_frame(
            &mut ws,
            1,
            Request::Hello {
                client: "test".into(),
                version: ref_proto::PROTOCOL_VERSION,
                cwd: dir.to_string_lossy().into(),
                token: None,
                notify: Vec::new(),
                client_pid: None,
                relaunch_args: None,
                client_cwd: None,
            },
        )
        .await;
        let (id, ok, _, err) = next_response(&mut ws, Duration::from_secs(5)).await;
        assert_eq!(id, 1);
        assert!(ok, "{err:?}");

        // Park a slow ListReleases request on the mock GitHub HTTP handler.
        send_frame(
            &mut ws,
            2,
            Request::ListReleases {
                page: Some(1),
                per_page: Some(10),
                include_prerelease: Some(true),
                summary_only: None,
            },
        )
        .await;
        tokio::time::timeout(Duration::from_secs(5), http_reached.cancelled())
            .await
            .expect("mock GitHub server did not receive ListReleases");

        // While ListReleases is still blocked, GetUpdateStatus on the same WS must return first.
        send_frame(&mut ws, 3, Request::GetUpdateStatus).await;
        let (id, ok, res, err) = next_response(&mut ws, Duration::from_secs(2)).await;
        assert_eq!(id, 3, "GetUpdateStatus was head-of-line blocked");
        assert!(ok, "{err:?}");
        assert_eq!(res["status"]["current_version"], ref_proto::APP_VERSION);
        assert!(!http_release.is_cancelled());

        // Unblock the mock GitHub server and verify the original ListReleases completes.
        http_release.cancel();
        let (id, ok, res, err) = next_response(&mut ws, Duration::from_secs(5)).await;
        assert_eq!(id, 2);
        assert!(ok, "{err:?}");
        assert_eq!(res["include_prerelease"], json!(true));
        assert_eq!(res["releases"], json!([]));

        let _ = ws.close(None).await;
        running.hub.shutdown.cancel();
        let _ = running.task.await;
        http_stop.cancel();
        let _ = gh_server.await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn ws_list_releases_summary_only_and_get_release_notes_roundtrip() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        use tokio_util::sync::CancellationToken;

        let index_hits = Arc::new(AtomicUsize::new(0));
        let release_hits = Arc::new(AtomicUsize::new(0));
        let index_hits_c = index_hits.clone();
        let release_hits_c = release_hits.clone();

        let index_json = json!({
            "schema_version": 1,
            "generated_at": "2026-12-14T00:00:00Z",
            "latest_stable": "v0.2.7",
            "latest_all": "v0.2.8-rc.1",
            "releases": [
                {
                    "tag": "v0.2.8-rc.1",
                    "prerelease": true,
                    "published_at": "2026-12-14T00:00:00Z",
                    "path": "releases/0/2/8/rc.1.json"
                },
                {
                    "tag": "v0.2.7",
                    "prerelease": false,
                    "published_at": "2026-12-10T12:00:00Z",
                    "path": "releases/0/2/7/release.json"
                }
            ]
        })
        .to_string();
        let v027_json = json!({
            "tag": "v0.2.7",
            "name": "Ref 0.2.7",
            "body": "## Release 0.2.7\n- On-demand notes.",
            "published_at": "2026-12-10T12:00:00Z",
            "html_url": "https://github.com/GDNDZZK/ref/releases/tag/v0.2.7",
            "prerelease": false,
            "assets": []
        })
        .to_string();

        let gh_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gh_addr = gh_listener.local_addr().unwrap();
        let http_stop = CancellationToken::new();
        let gh_server = tokio::spawn({
            let http_stop = http_stop.clone();
            async move {
                loop {
                    let accepted = tokio::select! {
                        r = gh_listener.accept() => r,
                        _ = http_stop.cancelled() => break,
                    };
                    let Ok((mut stream, _)) = accepted else {
                        break;
                    };
                    let index_hits_c = index_hits_c.clone();
                    let release_hits_c = release_hits_c.clone();
                    let index_json = index_json.clone();
                    let v027_json = v027_json.clone();
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        let Ok(n) = stream.read(&mut buf).await else {
                            return;
                        };
                        if n == 0 {
                            return;
                        }
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let path = req
                            .lines()
                            .next()
                            .and_then(|l| l.split_whitespace().nth(1))
                            .unwrap_or("/");
                        let (status, reason, body) = match path {
                            "/index.json" => {
                                index_hits_c.fetch_add(1, Ordering::SeqCst);
                                (200, "OK", index_json)
                            }
                            "/releases/0/2/7/release.json" => {
                                release_hits_c.fetch_add(1, Ordering::SeqCst);
                                (200, "OK", v027_json)
                            }
                            _ => (404, "Not Found", r#"{"message":"Not Found"}"#.to_string()),
                        };
                        let resp = format!(
                            "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                        let _ = stream.shutdown().await;
                    });
                }
            }
        });

        let dir = std::env::temp_dir().join(format!(
            "ref-ws-release-notes-{}",
            crate::util::random_hex(8)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let cfg = ref_config::Config {
            proxy: ref_config::ProxyConfig::Direct,
            ..Default::default()
        };
        let mut opts = crate::HubOptions::new(dir.join("data"));
        opts.home = None;
        opts.state_dir = Some(dir.join("state"));
        opts.config_loader = Arc::new(move |_| cfg.clone());
        let (auth, _) = resolve_hosts(&["127.0.0.1".into()], String::new());
        let running = crate::start(opts, "127.0.0.1", 0, auth).await.unwrap();
        running.hub.update.set_api_base(format!("http://{gh_addr}"));

        let ws_url = format!("ws://127.0.0.1:{}/", running.addr.port());
        let (mut ws, _) = tokio_tungstenite::connect_async(ws_url).await.unwrap();

        send_frame(
            &mut ws,
            1,
            Request::Hello {
                client: "test".into(),
                version: ref_proto::PROTOCOL_VERSION,
                cwd: dir.to_string_lossy().into(),
                token: None,
                notify: Vec::new(),
                client_pid: None,
                relaunch_args: None,
                client_cwd: None,
            },
        )
        .await;
        let (id, ok, _, err) = next_response(&mut ws, Duration::from_secs(5)).await;
        assert_eq!(id, 1);
        assert!(ok, "{err:?}");

        send_frame(
            &mut ws,
            2,
            Request::ListReleases {
                page: None,
                per_page: None,
                include_prerelease: Some(false),
                summary_only: Some(true),
            },
        )
        .await;
        let (id, ok, res, err) = next_response(&mut ws, Duration::from_secs(5)).await;
        assert_eq!(id, 2);
        assert!(ok, "{err:?}");
        let page: ref_proto::ReleaseListPage = serde_json::from_value(res).unwrap();
        assert!(!page.has_more);
        assert_eq!(page.page, 1);
        assert_eq!(page.next_page, None);
        assert!(!page.include_prerelease);
        assert_eq!(page.releases.len(), 1);
        assert_eq!(page.releases[0].tag, "v0.2.7");
        assert_eq!(page.releases[0].body, "");
        assert_eq!(page.releases[0].published_at, "2026-12-10T12:00:00Z");
        assert_eq!(index_hits.load(Ordering::SeqCst), 1);
        assert_eq!(release_hits.load(Ordering::SeqCst), 0);

        send_frame(
            &mut ws,
            3,
            Request::GetReleaseNotes {
                tag: "v0.2.7".into(),
            },
        )
        .await;
        let (id, ok, res, err) = next_response(&mut ws, Duration::from_secs(5)).await;
        assert_eq!(id, 3);
        assert!(ok, "{err:?}");
        let summary: ref_proto::ReleaseSummary = serde_json::from_value(res).unwrap();
        assert_eq!(summary.tag, "v0.2.7");
        assert_eq!(summary.name, "Ref 0.2.7");
        assert_eq!(summary.body, "## Release 0.2.7\n- On-demand notes.");
        assert_eq!(summary.published_at, "2026-12-10T12:00:00Z");
        assert_eq!(release_hits.load(Ordering::SeqCst), 1);

        send_frame(
            &mut ws,
            4,
            Request::GetReleaseNotes {
                tag: "v9.9.9".into(),
            },
        )
        .await;
        let (id, ok, _, err) = next_response(&mut ws, Duration::from_secs(5)).await;
        assert_eq!(id, 4);
        assert!(!ok);
        assert!(err.unwrap_or_default().contains("not found"));

        let _ = ws.close(None).await;
        running.hub.shutdown.cancel();
        let _ = running.task.await;
        http_stop.cancel();
        let _ = gh_server.await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn ws_check_update_returns_status_and_optional_catalog() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        use tokio_util::sync::CancellationToken;

        let fail_index = Arc::new(AtomicBool::new(false));
        let fail_index_c = fail_index.clone();
        let index_json = json!({
            "schema_version": 1,
            "generated_at": "2026-12-14T00:00:00Z",
            "latest_stable": "v99.2.7",
            "latest_all": "v99.2.8-rc.1",
            "releases": [
                {
                    "tag": "v99.2.8-rc.1",
                    "prerelease": true,
                    "published_at": "2026-12-14T00:00:00Z",
                    "path": "releases/99/2/8/rc.1.json"
                },
                {
                    "tag": "v99.2.7",
                    "prerelease": false,
                    "published_at": "2026-12-10T12:00:00Z",
                    "path": "releases/99/2/7/release.json"
                }
            ]
        })
        .to_string();
        let v99_json = json!({
            "tag": "v99.2.7",
            "name": "Ref 99.2.7",
            "body": "Notes",
            "published_at": "2026-12-10T12:00:00Z",
            "html_url": "https://github.com/GDNDZZK/ref/releases/tag/v99.2.7",
            "prerelease": false,
            "assets": []
        })
        .to_string();

        let gh_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gh_addr = gh_listener.local_addr().unwrap();
        let http_stop = CancellationToken::new();
        let gh_server = tokio::spawn({
            let http_stop = http_stop.clone();
            async move {
                loop {
                    let accepted = tokio::select! {
                        r = gh_listener.accept() => r,
                        _ = http_stop.cancelled() => break,
                    };
                    let Ok((mut stream, _)) = accepted else {
                        break;
                    };
                    let fail_index_c = fail_index_c.clone();
                    let index_json = index_json.clone();
                    let v99_json = v99_json.clone();
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        let Ok(n) = stream.read(&mut buf).await else {
                            return;
                        };
                        if n == 0 {
                            return;
                        }
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let path = req
                            .lines()
                            .next()
                            .and_then(|l| l.split_whitespace().nth(1))
                            .unwrap_or("/");
                        let (status, reason, body) = match path {
                            "/index.json" => {
                                if fail_index_c.load(Ordering::SeqCst) {
                                    (500, "Internal Server Error", "boom".to_string())
                                } else {
                                    (200, "OK", index_json)
                                }
                            }
                            "/releases/99/2/7/release.json" => (200, "OK", v99_json),
                            _ => (404, "Not Found", r#"{"message":"Not Found"}"#.to_string()),
                        };
                        let resp = format!(
                            "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                        let _ = stream.shutdown().await;
                    });
                }
            }
        });

        let dir = std::env::temp_dir().join(format!(
            "ref-ws-check-catalog-{}",
            crate::util::random_hex(8)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let cfg = ref_config::Config {
            proxy: ref_config::ProxyConfig::Direct,
            ..Default::default()
        };
        let mut opts = crate::HubOptions::new(dir.join("data"));
        opts.home = None;
        opts.state_dir = Some(dir.join("state"));
        opts.config_loader = Arc::new(move |_| cfg.clone());
        let (auth, _) = resolve_hosts(&["127.0.0.1".into()], String::new());
        let running = crate::start(opts, "127.0.0.1", 0, auth).await.unwrap();
        running.hub.update.set_api_base(format!("http://{gh_addr}"));

        let ws_url = format!("ws://127.0.0.1:{}/", running.addr.port());
        let (mut ws, _) = tokio_tungstenite::connect_async(ws_url).await.unwrap();

        send_frame(
            &mut ws,
            1,
            Request::Hello {
                client: "test".into(),
                version: ref_proto::PROTOCOL_VERSION,
                cwd: dir.to_string_lossy().into(),
                token: None,
                notify: Vec::new(),
                client_pid: None,
                relaunch_args: None,
                client_cwd: None,
            },
        )
        .await;
        let (id, ok, _, err) = next_response(&mut ws, Duration::from_secs(5)).await;
        assert_eq!(id, 1);
        assert!(ok, "{err:?}");

        // 1. Success response includes `status` and `catalog`.
        send_frame(
            &mut ws,
            2,
            Request::CheckUpdate {
                force: Some(true),
                include_prerelease: Some(false),
            },
        )
        .await;
        let (id, ok, res, err) = next_response(&mut ws, Duration::from_secs(5)).await;
        assert_eq!(id, 2);
        assert!(ok, "{err:?}");
        let status: ref_proto::UpdateStatusInfo =
            serde_json::from_value(res["status"].clone()).unwrap();
        assert_eq!(status.latest_tag.as_deref(), Some("v99.2.7"));
        let catalog: ref_proto::ReleaseListPage =
            serde_json::from_value(res["catalog"].clone()).unwrap();
        assert!(!catalog.include_prerelease);
        assert_eq!(catalog.releases.len(), 1);
        assert_eq!(catalog.releases[0].tag, "v99.2.7");

        // 2. Error response omits `catalog` field completely (not null).
        fail_index.store(true, Ordering::SeqCst);
        send_frame(
            &mut ws,
            3,
            Request::CheckUpdate {
                force: Some(true),
                include_prerelease: Some(false),
            },
        )
        .await;
        let (id, ok, res, err) = next_response(&mut ws, Duration::from_secs(5)).await;
        assert_eq!(id, 3);
        assert!(ok, "{err:?}");
        let err_status: ref_proto::UpdateStatusInfo =
            serde_json::from_value(res["status"].clone()).unwrap();
        assert_eq!(err_status.phase, ref_proto::UpdatePhase::Error);
        assert!(!res.as_object().unwrap().contains_key("catalog"));

        let _ = ws.close(None).await;
        running.hub.shutdown.cancel();
        let _ = running.task.await;
        http_stop.cancel();
        let _ = gh_server.await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
