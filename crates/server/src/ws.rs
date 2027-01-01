//! WebSocket accept (IP allow-list + token check before upgrade), per-connection reader/writer.

use crate::hub::{Conn, Hub, PreviewPermits};
use crate::util::lock;
use futures_util::{FutureExt, SinkExt, Stream, StreamExt};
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
    conn.out.stop();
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

struct WriterExit(Arc<Conn>);

impl Drop for WriterExit {
    fn drop(&mut self) {
        self.0.kill.cancel();
        self.0.out.stop();
    }
}

/// Sends the queued frames of the connection until it is killed or the client is too slow.
async fn write_loop<S>(conn: Arc<Conn>, mut sink: S, deadline: Duration)
where
    S: futures_util::Sink<WsMsg> + Unpin,
{
    let _exit = WriterExit(conn.clone());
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
            for item in conn.out.take() {
                let (txt, preview, attach) = item.into_wire_json();
                sink.feed(WsMsg::text(txt)).await?;
                if preview.is_some() || attach.is_some() {
                    sink.flush().await?;
                    drop((preview, attach));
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
}

/// Reads client frames until the connection ends: the hello first, then requests.
async fn read_loop(
    hub: &Arc<Hub>,
    conn: &Arc<Conn>,
    mut source: impl Stream<Item = tokio_tungstenite::tungstenite::Result<WsMsg>> + Unpin,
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
            Some(Ok(WsMsg::Close(_))) => {
                // Tungstenite queues the reply. Drive it before finish cancels the writer.
                match tokio::time::timeout(WRITER_JOIN_TIMEOUT, source.next()).await {
                    Ok(None) => {}
                    Ok(Some(Err(e))) => tracing::debug!(conn = conn.id, %e, "close reply failed"),
                    Ok(Some(Ok(_))) => tracing::debug!(conn = conn.id, "frame after close"),
                    Err(_) => tracing::warn!(conn = conn.id, "close reply timed out"),
                }
                break;
            }
            None => break,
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
        if let Some(id) = frame.id
            && let Request::Attach {
                session_id,
                goal: None,
                ..
            } = &frame.req
        {
            if let Err(err) = crate::api::check_access(conn, &frame.req) {
                send_rpc_result(conn, Some(id), Err(err), None);
                continue;
            }
            let Ok(queue_permit) = conn.attach_queue.clone().try_acquire_owned() else {
                let busy = crate::api::ApiError::from(
                    "Too many concurrent attach requests. Please retry.",
                );
                send_rpc_result(conn, Some(id), Err(busy), None);
                continue;
            };
            let guard = crate::api::register_pending_attach(conn, session_id, id);
            let hub = hub.clone();
            let conn = conn.clone();
            let req = frame.req;
            tokio::spawn(async move {
                let _queue_permit = queue_permit;
                let _guard = guard;
                let Ok(permits) = crate::api::acquire_attach_wait(&hub, &conn).await else {
                    return;
                };
                let res = tokio::select! {
                    biased;
                    _ = conn.kill.cancelled() => return,
                    _ = hub.shutdown.cancelled() => return,
                    r = crate::api::attach_socket(&hub, &conn, id, req, permits) => r,
                };
                match res {
                    Ok(()) => {
                        #[cfg(test)]
                        after_attach(&hub, id).await;
                    }
                    Err(e) => send_rpc_result(&conn, Some(id), Err(e), None),
                }
            });
            continue;
        }
        if let Some(id) = frame.id
            && let Request::Attach { session_id, .. } = &frame.req
        {
            if let Err(err) = crate::api::check_access(conn, &frame.req) {
                send_rpc_result(conn, Some(id), Err(err), None);
                continue;
            }
            let Ok(_queue_permit) = conn.attach_queue.clone().try_acquire_owned() else {
                let busy = crate::api::ApiError::from(
                    "Too many concurrent attach requests. Please retry.",
                );
                send_rpc_result(conn, Some(id), Err(busy), None);
                continue;
            };
            let _guard = crate::api::register_pending_attach(conn, session_id, id);
            let permits = match crate::api::acquire_attach_wait(hub, conn).await {
                Ok(p) => p,
                Err(err) => {
                    send_rpc_result(conn, Some(id), Err(err), None);
                    continue;
                }
            };
            match crate::api::attach_socket(hub, conn, id, frame.req, permits).await {
                Ok(()) => {
                    #[cfg(test)]
                    after_attach(hub, id).await;
                }
                Err(e) => send_rpc_result(conn, Some(id), Err(e), None),
            }
            continue;
        }
        if frame.id.is_some()
            && matches!(
                &frame.req,
                Request::GetImage { .. } | Request::ListHistory { .. }
            )
        {
            if let Err(err) = crate::api::check_access(conn, &frame.req) {
                send_rpc_result(conn, frame.id, Err(err), None);
                continue;
            }
            dispatch_read(hub, conn, frame);
            continue;
        }
        // Keep subscription changes, directory sampling and reply enqueue together.
        let _directory = match &frame.req {
            Request::ListSessions if is_control(conn) => {
                // --status reports an unknown count rather than timing out on a batch.
                let Some(guard) = hub.directory_guard().now_or_never() else {
                    let busy = "Session directory busy. Please retry.".into();
                    send_rpc_result(conn, frame.id, Err(busy), None);
                    continue;
                };
                Some(guard)
            }
            Request::ListSessions | Request::WatchAll { .. } => Some(hub.directory_guard().await),
            _ => None,
        };
        let res = crate::api::handle(hub, conn, frame.req).await;
        send_rpc_result(conn, frame.id, res, None);
    }
}

fn is_control(conn: &Conn) -> bool {
    let st = conn.lock();
    !st.readonly && st.client == CONTROL_CLIENT
}

#[cfg(test)]
async fn after_attach(hub: &Hub, id: u64) {
    if let Some((target, hit, release)) = hub.attach_gate.get()
        && id == *target
    {
        hit.notify_one();
        assert!(
            tokio::time::timeout(crate::ops::SESSION_STOP_WAIT, release.notified())
                .await
                .is_ok()
        );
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
        let reset =
            serde_json::from_str::<Operation>(text).is_ok_and(|f| f.op == "preview_config_reset");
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
    let control = is_control(conn);
    hub.last_open.send_with_offer(|offer| {
        if let Some(id) = frame.id {
            conn.send(ServerFrame::Response {
                id,
                ok: true,
                result: hello_result(hub, &cwd, readonly, offer),
                error: None,
                code: None,
            });
        }
        // Don't admit broadcasts before the Hello reply. The CLI requests its own list.
        let mut st = conn.lock();
        st.hello = true;
        st.initial_directory_pending = !control;
    });
    if !control {
        hub.send_initial_directory(conn);
    }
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

fn dispatch_read(hub: &Arc<Hub>, conn: &Arc<Conn>, frame: ClientFrame) {
    let Ok(queue_permit) = conn.read_queue.clone().try_acquire_owned() else {
        let busy = crate::api::ApiError::from("Server busy reading session data. Please retry.");
        send_rpc_result(conn, frame.id, Err(busy), None);
        return;
    };
    let (hub, conn) = (hub.clone(), conn.clone());
    tokio::spawn(async move {
        let _queue_permit = queue_permit;
        let local = tokio::select! {
            biased;
            _ = conn.kill.cancelled() => return,
            _ = hub.shutdown.cancelled() => return,
            res = conn.read_slots.clone().acquire_owned() => match res {
                Ok(p) => p,
                Err(_) => return,
            },
        };
        let global = tokio::select! {
            biased;
            _ = conn.kill.cancelled() => return,
            _ = hub.shutdown.cancelled() => return,
            res = hub.read_slots.clone().acquire_owned() => match res {
                Ok(p) => p,
                Err(_) => return,
            },
        };
        let permits = (local, global);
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
    use crate::api::{acquire_attach, attach_socket, register_pending_attach};
    use crate::hub::tests::load_refs;
    use crate::hub::{CONNECTION_ATTACHES, GLOBAL_ATTACHES};

    async fn try_attach_socket(
        hub: &Arc<Hub>,
        conn: &Arc<Conn>,
        id: u64,
        req: Request,
    ) -> Result<(), crate::api::ApiError> {
        let permits = acquire_attach(hub, conn)?;
        let _guard = match &req {
            Request::Attach { session_id, .. } => {
                Some(register_pending_attach(conn, session_id, id))
            }
            _ => None,
        };
        attach_socket(hub, conn, id, req, permits).await
    }
    use crate::ops::tests::{Point, Probe, Release, attach_req, fixture};
    use crate::ops::tests::{barrier_fixture, check_cancelled, edits_free, history, load_state};
    use crate::ops::{SAVE_CONFLICT, SESSION_STOP_WAIT};
    use futures_util::poll;
    use std::panic::AssertUnwindSafe;
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    use tokio::time::timeout;

    const BARRIER: &str =
        "历史记录损坏或消息标识冲突，原记录已保留。模型只使用隔离点之后的上下文，较早文字可翻阅。";

    type ClientWs = tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >;

    async fn admission_cut(stop: bool) {
        let (hub, x, y) = history().await;
        let starts = hub.mcp.counts()[1];
        assert!(edits_free(&hub).await);
        assert_eq!(load_refs(&hub, &x.id), None);
        let p = Probe::install(&hub, None);
        let guard = p.lock_config().await;
        let preview = hub.preview_slots.available_permits();
        let clients: [_; GLOBAL_ATTACHES] = std::array::from_fn(|_| hub.add_conn());
        let mut pending = Vec::new();
        for (i, c) in clients.iter().enumerate() {
            let mut work = Box::pin(try_attach_socket(&hub, c, 1, attach_req(&x, true)));
            p.drive(&mut work, Point::ConfigWait, i + 1).await;
            assert_eq!(
                load_state(&hub, &x, c).await,
                (
                    false,
                    Some(i + 1),
                    CONNECTION_ATTACHES - 1,
                    GLOBAL_ATTACHES - 1 - i
                )
            );
            assert!(hub.session(&x.id).is_none());
            pending.push(work);
        }
        assert_eq!(hub.attach_slots.available_permits(), 0);
        let other = hub.add_conn();
        assert!(acquire_attach(&hub, &other).is_err());
        assert_eq!(other.attach_slots.available_permits(), CONNECTION_ATTACHES);
        assert_eq!(hub.attach_slots.available_permits(), 0);
        assert_eq!(load_refs(&hub, &y.id), None);
        assert!(other.lock().watch.is_empty() && other.out.drain().is_empty());
        if stop {
            hub.shutdown.cancel();
        }
        let mut rejected = 0;
        for (i, (work, c)) in pending.iter_mut().zip(&clients).enumerate() {
            if !stop {
                c.kill.cancel();
            }
            if matches!(poll!(work), std::task::Poll::Ready(Err(e)) if e.message == "Connection closed.")
            {
                rejected += 1;
            }
            if !stop {
                let remaining = GLOBAL_ATTACHES - 1 - i;
                assert_eq!(
                    load_state(&hub, &x, c).await,
                    (
                        remaining == 0,
                        (remaining != 0).then_some(remaining),
                        CONNECTION_ATTACHES,
                        i + 1
                    )
                );
                assert!(hub.session(&x.id).is_none());
            }
        }
        let locals = clients
            .each_ref()
            .map(|c| c.attach_slots.available_permits());
        let global = hub.attach_slots.available_permits();
        let settled = edits_free(&hub).await;
        let refs = load_refs(&hub, &x.id);
        assert_eq!(locals, [CONNECTION_ATTACHES; GLOBAL_ATTACHES]);
        assert_eq!((global, settled, refs), (GLOBAL_ATTACHES, true, None));
        assert_eq!(rejected, GLOBAL_ATTACHES);
        assert_eq!(p.count(Point::ConfigWait), GLOBAL_ATTACHES);
        assert_eq!(p.count(Point::WorkerDone), GLOBAL_ATTACHES);
        check_cancelled(&hub, &x, &p, starts, &clients);
        if !stop {
            let mut next =
                std::pin::pin!(try_attach_socket(&hub, &other, 3, attach_req(&y, false)));
            assert!(matches!(poll!(&mut next), std::task::Poll::Ready(Ok(()))));
            assert!(matches!(
                other.out.drain().first(),
                Some(ServerFrame::Response {
                    id: 3,
                    ok: true,
                    ..
                })
            ));
            assert_eq!(other.attach_slots.available_permits(), CONNECTION_ATTACHES);
        }
        assert_eq!(p.count(Point::ConfigWork), 0);
        assert_eq!(hub.preview_slots.available_permits(), preview);
        assert_eq!(hub.attach_slots.available_permits(), GLOBAL_ATTACHES);
        drop(guard);
        assert!(
            timeout(SESSION_STOP_WAIT, hub.config_files_lock.lock())
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn killed_load_releases_admission_and_edit() {
        admission_cut(false).await;
    }

    #[tokio::test]
    async fn stopped_load_releases_edit() {
        admission_cut(true).await;
    }

    #[tokio::test]
    async fn peer_close_is_answered_before_writer_cancellation() {
        use tokio_tungstenite::tungstenite::protocol::{
            CloseFrame, Role, frame::coding::CloseCode,
        };

        let (hub, _, _) = history().await;
        let conn = hub.add_conn();
        let (server, client) = tokio::io::duplex(256);
        let server = WebSocketStream::from_raw_socket(server, Role::Server, None).await;
        let mut client = WebSocketStream::from_raw_socket(client, Role::Client, None).await;
        let (sink, source) = server.split();
        let close = CloseFrame {
            code: CloseCode::Normal,
            reason: "done".into(),
        };
        client.close(Some(close.clone())).await.unwrap();
        read_loop(&hub, &conn, source, &Auth::default(), None).await;
        finish(&hub, &conn);
        // Simulate a writer that observes cancellation without polling its sink.
        drop(sink);
        let reply = client.next().await.unwrap().unwrap();
        assert_eq!(reply, WsMsg::Close(Some(close)));
    }

    #[tokio::test]
    async fn writer_exit_interrupts_loading() {
        use tokio::io::AsyncReadExt;
        use tokio_tungstenite::tungstenite::protocol::Role;
        let (hub, x, _) = history().await;
        let starts = hub.mcp.counts()[1];
        let p = Probe::install(&hub, None);
        let c = hub.add_conn();
        assert_eq!(
            load_state(&hub, &x, &c).await,
            (true, None, CONNECTION_ATTACHES, GLOBAL_ATTACHES)
        );
        let guard = p.lock_config().await;
        let (writer, mut peer) = tokio::io::duplex(16);
        let ws = WebSocketStream::from_raw_socket(writer, Role::Server, None).await;
        send_rpc_result(&c, Some(1), Ok(json!({})), None);
        let mut work = Box::pin(try_attach_socket(&hub, &c, 2, attach_req(&x, true)));
        let mark = hub.task();
        let mut writer = tokio::spawn(write_loop(c.clone(), ws, WRITE_TIMEOUT));
        let stage = AssertUnwindSafe(async {
            assert!(matches!(
                timeout(WRITER_JOIN_TIMEOUT, peer.read_u8()).await,
                Ok(Ok(_))
            ));
            p.drive(&mut work, Point::ConfigWait, 1).await;
            let during = load_state(&hub, &x, &c).await;
            drop(peer);
            during
        })
        .catch_unwind()
        .await;
        if stage.is_err() {
            c.kill.cancel();
        }
        let joined = timeout(WRITER_JOIN_TIMEOUT, &mut writer).await;
        if joined.is_err() {
            c.kill.cancel();
            drop(guard);
            assert!(abort_and_reap(&mut writer).await, "writer cleanup");
            mark.reaped();
            panic!("writer timeout");
        }
        mark.reaped();
        assert!(matches!(joined, Ok(Ok(()))), "writer failed");
        assert_eq!(
            stage.ok(),
            Some((false, Some(1), CONNECTION_ATTACHES - 1, GLOBAL_ATTACHES - 1))
        );
        send_rpc_result(&c, Some(3), Ok(json!({})), None);
        assert!(c.kill.is_cancelled() && c.out.drain().is_empty());
        let status = poll!(&mut work);
        let after = load_state(&hub, &x, &c).await;
        drop(guard);
        assert!(
            timeout(SESSION_STOP_WAIT, hub.config_files_lock.lock())
                .await
                .is_ok()
        );
        assert!(
            matches!(status, std::task::Poll::Ready(Err(e)) if e.message == "Connection closed.")
        );
        assert_eq!(after, (true, None, CONNECTION_ATTACHES, GLOBAL_ATTACHES));
        assert_eq!(p.count(Point::ConfigWork), 0);
        assert_eq!(p.count(Point::WorkerDone), 1);
        check_cancelled(&hub, &x, &p, starts, std::slice::from_ref(&c));
    }

    async fn late_install(point: Point, direct: bool) {
        let (hub, x, _) = history().await;
        let starts = hub.mcp.counts()[1];
        let c = hub.add_conn();
        c.lock().hello = true;
        c.lock().frontend = true;
        let all = hub.add_conn();
        all.lock().hello = true;
        all.lock().watch_all = true;
        assert_eq!(
            load_state(&hub, &x, &c).await,
            (true, None, CONNECTION_ATTACHES, GLOBAL_ATTACHES)
        );
        let p = Probe::install(&hub, Some(point));
        let release = Release(p.clone());
        let guard = if point == Point::ConfigWait {
            Some(p.lock_config().await)
        } else {
            None
        };
        let mut work = std::pin::pin!(async {
            let req = Request::Attach {
                session_id: x.id.clone(),
                foreground: true,
                limit: None,
                goal: Some(ref_proto::GoalUpdate {
                    text: Some("skip".into()),
                    files: None,
                }),
            };
            if direct {
                crate::api::handle(&hub, &c, req).await.map(|_| ())
            } else {
                try_attach_socket(&hub, &c, 2, req).await
            }
        });
        p.drive(&mut work, point, 1).await;
        let during = load_state(&hub, &x, &c).await;
        let before_lock_free = hub.config_files_lock.try_lock().is_ok();
        c.kill.cancel();
        let status = poll!(&mut work);
        let after = load_state(&hub, &x, &c).await;
        let after_lock_free = hub.config_files_lock.try_lock().is_ok();
        let counts = (p.count(Point::ConfigWait), p.count(Point::ConfigWork));
        drop(guard);
        drop(release);
        if status.is_pending() {
            let _ = timeout(SESSION_STOP_WAIT, &mut work).await.expect("load");
        }
        let done = if point == Point::ConfigWork { 2 } else { 1 };
        p.reached(Point::WorkerDone, done).await;
        assert!(
            timeout(SESSION_STOP_WAIT, hub.config_files_lock.lock())
                .await
                .is_ok()
        );
        let used = usize::from(!direct);
        assert_eq!(
            during,
            (
                false,
                Some(1),
                CONNECTION_ATTACHES - used,
                GLOBAL_ATTACHES - used
            )
        );
        assert_eq!(after, (true, None, CONNECTION_ATTACHES, GLOBAL_ATTACHES));
        assert!(
            matches!(status, std::task::Poll::Ready(Err(e)) if e.message == "Connection closed.")
        );
        assert!(before_lock_free && after_lock_free);
        assert_eq!(
            counts,
            (
                usize::from(point != Point::DbResult),
                usize::from(point == Point::ConfigWork)
            )
        );
        assert_eq!(
            (p.count(Point::ConfigWait), p.count(Point::ConfigWork)),
            counts
        );
        assert_eq!(p.count(Point::WorkerDone), done);
        check_cancelled(&hub, &x, &p, starts, &[c.clone(), all]);
    }

    #[tokio::test]
    async fn cancelled_history_has_no_late_install() {
        late_install(Point::ConfigWait, false).await;
    }

    #[tokio::test]
    async fn cancelled_db_has_no_late_install() {
        late_install(Point::DbResult, false).await;
    }

    #[tokio::test]
    async fn cancelled_config_has_no_late_install() {
        late_install(Point::ConfigWork, false).await;
    }

    #[tokio::test]
    async fn cancelled_direct_handle_drops_edit() {
        late_install(Point::ConfigWork, true).await;
    }

    // Only for a handle whose result has not already been consumed.
    async fn abort_and_reap(task: &mut tokio::task::JoinHandle<()>) -> bool {
        task.abort();
        match timeout(WRITER_JOIN_TIMEOUT, &mut *task).await {
            Ok(Ok(())) => true,
            Ok(Err(e)) => e.is_cancelled(),
            Err(_) => false,
        }
    }

    #[tokio::test]
    async fn aborted_fixture_is_reaped() {
        struct Mark(Arc<AtomicBool>);
        impl Drop for Mark {
            fn drop(&mut self) {
                self.0.store(true, SeqCst);
            }
        }
        let dropped = Arc::new(AtomicBool::new(false));
        let mark = Mark(dropped.clone());
        let (started, ready) = tokio::sync::oneshot::channel();
        let mut task = tokio::spawn(async move {
            let _mark = mark;
            let _ = started.send(());
            std::future::pending::<()>().await;
        });
        let running = matches!(timeout(WRITER_JOIN_TIMEOUT, ready).await, Ok(Ok(())));
        let before = dropped.load(SeqCst);
        let reaped = abort_and_reap(&mut task).await;
        assert!(running && !before && reaped && dropped.load(SeqCst));
    }

    async fn loopback(hub: &Arc<Hub>, readonly: bool) -> (ClientWs, tokio::task::JoinHandle<()>) {
        loopback_role(hub, readonly, false).await
    }

    async fn loopback_role(
        hub: &Arc<Hub>,
        readonly: bool,
        mismatch: bool,
    ) -> (ClientWs, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|_| panic!("bind"));
        let addr = listener.local_addr().unwrap_or_else(|_| panic!("addr"));
        let (auth, _) = resolve_hosts(&["127.0.0.1".into()], String::new());
        let auth = auth.with_observer_token(Some("fixture".into()));
        let h = hub.clone();
        let prior = hub.conns();
        let mut task = tokio::spawn(async move {
            let (stream, peer) = listener.accept().await.unwrap_or_else(|_| panic!("accept"));
            handle_conn(h, stream, peer, Arc::new(auth)).await;
        });
        let hello = AssertUnwindSafe(async {
            let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/"))
                .await
                .unwrap_or_else(|_| panic!("connect"));
            send_frame(
                &mut ws,
                1,
                Request::Hello {
                    client: if mismatch { CONTROL_CLIENT } else { "test" }.into(),
                    version: ref_proto::PROTOCOL_VERSION + u32::from(mismatch),
                    cwd: hub.opts.data_dir.to_string_lossy().into_owned(),
                    token: readonly.then(|| "fixture".into()),
                    notify: vec![],
                    client_pid: None,
                    relaunch_args: None,
                    client_cwd: None,
                },
            )
            .await;
            let (id, ok, _, _) = next_response(&mut ws, SESSION_STOP_WAIT).await;
            assert!(ok && id == 1);
            ws
        })
        .catch_unwind();
        if let Ok(Ok(ws)) = timeout(SESSION_STOP_WAIT, hello).await {
            return (ws, task);
        }
        for c in hub.conns() {
            if !prior.iter().any(|old| Arc::ptr_eq(old, &c)) {
                c.kill.cancel();
            }
        }
        assert!(abort_and_reap(&mut task).await, "handshake cleanup");
        panic!("handshake failed");
    }

    async fn reader_cut(id: Option<u64>) {
        let (hub, x, _) = history().await;
        let starts = hub.mcp.counts()[1];
        let p = Probe::install(&hub, None);
        let guard = p.lock_config().await;
        let mark = hub.task(); // Includes the handshake; unwinding cannot certify a join.
        let (mut ws, mut task) = loopback(&hub, false).await;
        let clients = hub.conns();
        let stage = AssertUnwindSafe(async {
            let [c] = clients.as_slice() else {
                panic!("connections");
            };
            assert_eq!(
                load_state(&hub, &x, c).await,
                (true, None, CONNECTION_ATTACHES, GLOBAL_ATTACHES)
            );
            let frame = ClientFrame {
                id,
                req: attach_req(&x, true),
            };
            let text = serde_json::to_string(&frame).unwrap_or_else(|_| panic!("encode"));
            assert!(matches!(
                timeout(SESSION_STOP_WAIT, ws.send(WsMsg::text(text))).await,
                Ok(Ok(()))
            ));
            p.reached(Point::ConfigWait, 1).await;
            load_state(&hub, &x, c).await
        })
        .catch_unwind()
        .await;
        for c in &clients {
            c.kill.cancel();
        }
        let joined = timeout(WRITER_JOIN_TIMEOUT, &mut task).await;
        // No business locks on timeout. Cleanup cannot turn missing evidence into success.
        let snapshot = if matches!(joined, Ok(Ok(()))) && stage.is_ok() {
            p.reached(Point::WorkerDone, 1).await;
            tokio::task::yield_now().await;
            Some((
                hub.conns().is_empty(),
                load_state(&hub, &x, &clients[0]).await,
            ))
        } else {
            None
        };
        drop(guard);
        drop(ws);
        if joined.is_err() {
            assert!(abort_and_reap(&mut task).await, "reader cleanup");
        }
        mark.reaped();
        assert!(
            matches!(joined, Ok(Ok(()))),
            "reader did not finish normally"
        );
        let used = usize::from(id.is_some());
        assert_eq!(
            stage.ok(),
            Some((
                false,
                Some(1),
                CONNECTION_ATTACHES - used,
                GLOBAL_ATTACHES - used
            ))
        );
        assert_eq!(
            snapshot,
            Some((true, (true, None, CONNECTION_ATTACHES, GLOBAL_ATTACHES)))
        );
        assert!(
            timeout(SESSION_STOP_WAIT, hub.config_files_lock.lock())
                .await
                .is_ok()
        );
        assert_eq!(p.count(Point::ConfigWork), 0);
        assert_eq!(p.count(Point::WorkerDone), 1);
        check_cancelled(&hub, &x, &p, starts, &clients);
    }

    #[tokio::test]
    async fn killed_reader_finishes_loading() {
        reader_cut(Some(2)).await;
    }

    #[tokio::test]
    async fn killed_idless_reader_finishes_loading() {
        reader_cut(None).await;
    }

    #[tokio::test]
    async fn stalled_attach_holds_only_its_slots() {
        use tokio::io::AsyncReadExt;
        use tokio_tungstenite::tungstenite::protocol::Role;
        for end in ["kill", "abort", "timeout", "disconnect"] {
            let (hub, s) = fixture(false).await;
            let conn = hub.add_conn();
            conn.lock().hello = true;
            let preview = hub.preview_slots.available_permits();
            assert!(
                try_attach_socket(&hub, &conn, 1, attach_req(&s, true))
                    .await
                    .is_ok()
            );
            let (writer, mut peer) = tokio::io::duplex(16);
            let ws = WebSocketStream::from_raw_socket(writer, Role::Server, None).await;
            let deadline = if end == "timeout" {
                Duration::from_millis(250)
            } else {
                WRITE_TIMEOUT
            };
            let writer = tokio::spawn(write_loop(conn.clone(), ws, deadline));
            assert!(matches!(
                tokio::time::timeout(WRITER_JOIN_TIMEOUT, peer.read_u8()).await,
                Ok(Ok(_))
            ));
            assert_eq!(
                conn.attach_slots.available_permits(),
                CONNECTION_ATTACHES - 1
            );
            assert_eq!(hub.attach_slots.available_permits(), GLOBAL_ATTACHES - 1);
            assert_eq!(hub.preview_slots.available_permits(), preview);
            assert!(s.state.try_lock().is_ok() && conn.st.try_lock().is_ok());

            // Connection can acquire up to CONNECTION_ATTACHES slots, then rejects synchronously.
            let mut extra = Vec::new();
            for _ in 1..CONNECTION_ATTACHES {
                extra.push(acquire_attach(&hub, &conn).unwrap());
            }
            assert_eq!(conn.attach_slots.available_permits(), 0);
            assert!(acquire_attach(&hub, &conn).is_err());
            drop(extra);
            assert_eq!(hub.attach_slots.available_permits(), GLOBAL_ATTACHES - 1);
            assert!(conn.out.drain().is_empty());

            let other = hub.add_conn();
            other.lock().hello = true;
            assert!(
                try_attach_socket(&hub, &other, 3, attach_req(&s, false))
                    .await
                    .is_ok()
            );
            assert!(matches!(
                other.out.drain().first(),
                Some(ServerFrame::Response { ok: true, .. })
            ));
            let undo = Request::Undo {
                session_id: s.id.clone(),
                message_id: None,
            };
            assert!(crate::api::handle(&hub, &other, undo).await.is_ok());
            assert!(s.lock().messages.is_empty());
            match end {
                "kill" => conn.kill.cancel(),
                "abort" => writer.abort(),
                "disconnect" => drop(peer),
                _ => {}
            }
            let joined = tokio::time::timeout(WRITER_JOIN_TIMEOUT, writer)
                .await
                .expect("writer timeout");
            assert!(joined.is_ok() || (end == "abort" && joined.is_err_and(|e| e.is_cancelled())));
            assert!(conn.kill.is_cancelled());
            assert_eq!(hub.attach_slots.available_permits(), GLOBAL_ATTACHES);
            assert_eq!(conn.attach_slots.available_permits(), CONNECTION_ATTACHES);
            send_rpc_result(&conn, Some(4), Ok(json!({})), None);
            assert!(conn.out.drain().is_empty());
        }
    }

    #[tokio::test]
    async fn attach_waiters_release_partial_permits() {
        let (hub, s) = fixture(false).await;
        let mut occupied = vec![];
        for id in 1..=(GLOBAL_ATTACHES as u64) {
            let conn = hub.add_conn();
            assert!(
                try_attach_socket(&hub, &conn, id, attach_req(&s, false))
                    .await
                    .is_ok()
            );
            occupied.push(conn);
        }
        assert_eq!(hub.attach_slots.available_permits(), 0);
        let other = hub.add_conn();
        // Saturated global slots reject synchronously and must not leak local permit.
        assert!(acquire_attach(&hub, &other).is_err());
        assert_eq!(other.attach_slots.available_permits(), CONNECTION_ATTACHES);
        assert!(other.lock().watch.is_empty() && other.out.drain().is_empty());
        let fence = tokio::time::timeout(WRITER_JOIN_TIMEOUT, hub.update.settle_edits())
            .await
            .expect("edit held");
        drop(fence);

        occupied[0].out.stop();
        assert!(
            try_attach_socket(&hub, &other, 100, attach_req(&s, false))
                .await
                .is_ok()
        );
        assert!(other.lock().watch.contains(&s.id));

        let last = hub.add_conn();
        hub.shutdown.cancel();
        assert!(acquire_attach(&hub, &last).is_err());
        assert_eq!(last.attach_slots.available_permits(), CONNECTION_ATTACHES);
        for c in occupied {
            c.out.stop();
        }
        other.out.stop();
        assert_eq!(hub.attach_slots.available_permits(), GLOBAL_ATTACHES);
    }

    fn permission(sid: &str) -> ref_proto::PermissionRequest {
        ref_proto::PermissionRequest {
            session_id: sid.into(),
            message_id: "m".into(),
            call_id: "c".into(),
            tool: "tool".into(),
            purpose: "ask".into(),
            input: json!({"arg": "\0\"中文"}),
            time: 1,
            preview: None,
        }
    }

    async fn compare_wire(id: u64, large: bool) {
        use crate::session::{PendingPerm, PendingQuestion, user_message};
        use ref_proto::{MessageSource, QuestionRequest};
        use tokio_tungstenite::tungstenite::protocol::{Role, WebSocketConfig};
        let (hub, s) = fixture(false).await;
        let conn = hub.add_conn();
        conn.lock().hello = true;
        {
            let mut st = s.lock();
            let text = "\0\"多字节\n".repeat(128 * 1024);
            st.messages
                .push(user_message(MessageSource::Human, text, vec![]));
            let queued = if large { 65 } else { 128 };
            for _ in 0..queued {
                let text = if large {
                    "q".repeat(1 << 20)
                } else {
                    "q".into()
                };
                st.queue
                    .push_back(user_message(MessageSource::Human, text, vec![]));
            }
            st.perms.push(PendingPerm {
                request: permission(&s.id),
                tx: None,
            });
            st.questions.push(PendingQuestion {
                request: QuestionRequest {
                    session_id: s.id.clone(),
                    message_id: "m".into(),
                    call_id: "q".into(),
                    questions: vec![],
                    time: 1,
                },
                tx: None,
            });
        }
        let direct = crate::api::handle(&hub, &conn, attach_req(&s, true))
            .await
            .unwrap_or_else(|_| panic!("direct"));
        assert!(
            !conn
                .out
                .drain()
                .iter()
                .any(|f| matches!(f, ServerFrame::Response { .. }))
        );
        assert!(
            try_attach_socket(&hub, &conn, id, attach_req(&s, true))
                .await
                .is_ok()
        );
        let (tx, rx) = tokio::io::duplex(65536);
        let ws = WebSocketStream::from_raw_socket(tx, Role::Server, None).await;
        let cfg = WebSocketConfig::default()
            .max_message_size(None)
            .max_frame_size(None);
        let mut client = WebSocketStream::from_raw_socket(rx, Role::Client, Some(cfg)).await;
        let writer = tokio::spawn(write_loop(conn.clone(), ws, WRITE_TIMEOUT));
        let Ok(Some(Ok(WsMsg::Text(text)))) =
            tokio::time::timeout(WRITE_TIMEOUT, client.next()).await
        else {
            panic!("wire");
        };
        let minimum = if large { 64 << 20 } else { 1 << 20 };
        assert!(text.len() > minimum);
        let frame: Value = serde_json::from_str(&text).unwrap_or_else(|_| panic!("decode"));
        assert!(frame["kind"] == "response" && frame["id"] == id && frame["ok"] == true);
        assert!(frame.get("error") == Some(&Value::Null) && frame.get("code").is_none());
        assert!(frame["result"] == direct);
        assert!(
            tokio::time::timeout(WRITER_JOIN_TIMEOUT, conn.attach_slots.acquire())
                .await
                .is_ok_and(|p| p.is_ok())
        );
        conn.kill.cancel();
        assert!(
            tokio::time::timeout(WRITER_JOIN_TIMEOUT, writer)
                .await
                .is_ok_and(|j| j.is_ok())
        );
        assert_eq!(hub.attach_slots.available_permits(), GLOBAL_ATTACHES);
    }

    #[tokio::test]
    async fn attach_wire_matches_direct_result() {
        for id in [7, u64::MAX] {
            compare_wire(id, false).await;
        }
    }

    #[tokio::test]
    #[ignore = "isolated large snapshot compatibility case; not a capacity bound"]
    async fn attach_wire_above_client_inbound_limit() {
        compare_wire(u64::MAX, true).await;
    }

    #[tokio::test]
    async fn attach_warnings_and_later_events_follow_acceptance() {
        use ref_proto::{SessionEvent as E, ToastLevel};
        for readonly in [false, true] {
            let (hub, s) = fixture(false).await;
            let conn = hub.add_conn();
            conn.lock().hello = true;
            conn.lock().readonly = readonly;
            let fence = hub.update.settle_edits().await;
            assert!(
                try_attach_socket(&hub, &conn, 1, attach_req(&s, true))
                    .await
                    .is_err()
            );
            drop(fence);
            assert!(
                conn.out.drain().is_empty()
                    && hub.attach_slots.available_permits() == GLOBAL_ATTACHES
            );
            {
                let mut st = s.lock();
                st.history_barrier = true;
                st.messages.clear();
                st.window_start_seq = 1;
                st.dup_anchor = Some(crate::session::history_gap(0));
                st.text_base.mark_conflict();
            }
            // No yield between marking the conflict and inspecting the FIFO:
            // the independent conflict watcher cannot supply this warning.
            assert!(
                try_attach_socket(&hub, &conn, 2, attach_req(&s, true))
                    .await
                    .is_ok()
            );
            hub.emit_from(&s, E::Queue { messages: vec![] });
            hub.emit_from(
                &s,
                E::Permission {
                    request: permission(&s.id),
                },
            );
            hub.emit_from(
                &s,
                E::CompactionStream {
                    reset: true,
                    text_delta: String::new(),
                    reasoning_delta: String::new(),
                    model: None,
                    note: None,
                    done: false,
                },
            );
            hub.emit_from(&s, E::Closed);
            let frames = conn.out.drain();
            let mut events = frames.iter();
            assert!(
                matches!(events.next(), Some(ServerFrame::Response { id: 2, ok: true, result, .. })
                if result["snapshot"]["messages"].as_array().is_some_and(|m| m.len() == 1)
                    && result["snapshot"]["messages"][0]["id"] == "history-gap@0"
                    && result["snapshot"]["total_messages"] == 1 && result["snapshot"]["start_seq"] == 0)
            );
            assert!(s.lock().messages.is_empty());
            if readonly {
                assert!(
                    matches!(events.next(), Some(ServerFrame::Event { session_id, event: E::Error { text } })
                    if session_id == &s.id && text == &format!("{SAVE_CONFLICT}\n{BARRIER}"))
                );
                assert_eq!(s.info().attached, 0);
            } else {
                assert!(matches!(
                    events.next(),
                    Some(ServerFrame::Event {
                        event: E::Info { .. },
                        ..
                    })
                ));
                for expected in [BARRIER, SAVE_CONFLICT] {
                    assert!(
                        matches!(events.next(), Some(ServerFrame::Toast { level: ToastLevel::Warn, text })
                        if text == expected)
                    );
                }
            }
            assert!(matches!(
                events.next(),
                Some(ServerFrame::Event {
                    event: E::Queue { .. },
                    ..
                })
            ));
            assert!(matches!(
                events.next(),
                Some(ServerFrame::Event {
                    event: E::Permission { .. },
                    ..
                })
            ));
            assert!(matches!(
                events.next(),
                Some(ServerFrame::Event {
                    event: E::CompactionStream { .. },
                    ..
                })
            ));
            assert!(matches!(
                events.next(),
                Some(ServerFrame::Event {
                    event: E::Closed,
                    ..
                })
            ));
            assert!(events.next().is_none());
        }
    }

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
        through_barrier(ws, Request::Ping).await
    }

    async fn through_barrier(ws: &mut ClientWs, barrier: Request) -> Vec<ServerFrame> {
        send_frame(ws, 99, barrier).await;
        tokio::time::timeout(crate::ops::SESSION_STOP_WAIT, async {
            let mut seen = vec![];
            while let Some(Ok(WsMsg::Text(t))) = ws.next().await {
                let f = serde_json::from_str(&t).unwrap_or_else(|_| panic!("decode"));
                if matches!(
                    f,
                    ServerFrame::Response {
                        id: 99,
                        ok: true,
                        ..
                    }
                ) {
                    return seen;
                }
                seen.push(f);
            }
            panic!("missing ping");
        })
        .await
        .expect("ping timeout")
    }

    // Ready input lets one poll distinguish a directory wait from socket latency.
    async fn read_requests(hub: &Arc<Hub>, conn: &Arc<Conn>, requests: Vec<Request>) {
        let frames = requests.into_iter().enumerate().map(|(i, req)| {
            let frame = ClientFrame {
                id: Some(i as u64 + 1),
                req,
            };
            Ok(WsMsg::text(serde_json::to_string(&frame).unwrap()))
        });
        read_loop(
            hub,
            conn,
            futures_util::stream::iter(frames),
            &Auth::default(),
            None,
        )
        .await;
    }

    fn hello(client: &str, version: u32) -> Request {
        Request::Hello {
            client: client.into(),
            version,
            cwd: String::new(),
            token: None,
            notify: vec![],
            client_pid: None,
            relaunch_args: None,
            client_cwd: None,
        }
    }

    #[tokio::test]
    async fn frozen_directory_does_not_block_control() {
        for version in [ref_proto::PROTOCOL_VERSION, ref_proto::PROTOCOL_VERSION + 1] {
            let (hub, _) = fixture(false).await;
            let c = hub.add_conn();
            let _batch = hub.close_batch().await;
            let requests = vec![
                hello(CONTROL_CLIENT, version),
                Request::ListSessions,
                Request::Shutdown,
            ];
            let mut reader = std::pin::pin!(read_requests(&hub, &c, requests));
            assert!(poll!(&mut reader).is_ready());
            assert!(hub.shutdown.is_cancelled() && !c.lock().frontend);
            assert!(matches!(c.out.drain().as_slice(), [
                ServerFrame::Response { id: 1, ok: true, .. },
                ServerFrame::Response { id: 2, ok: false, result, error: Some(_), .. },
                ServerFrame::Response { id: 3, ok: true, .. },
            ] if result.is_null()));
        }
    }

    #[tokio::test]
    async fn frozen_directory_defers_only_the_initial_sessions() {
        let (hub, s) = fixture(false).await;
        let c = hub.add_conn();
        let mut batch = hub.close_batch().await;
        let requests = vec![hello("ref-web", ref_proto::PROTOCOL_VERSION), Request::Ping];
        let mut reader = std::pin::pin!(read_requests(&hub, &c, requests));
        assert!(poll!(&mut reader).is_ready());
        assert!(matches!(
            c.out.drain().as_slice(),
            [
                ServerFrame::Response {
                    id: 1,
                    ok: true,
                    ..
                },
                ServerFrame::Response {
                    id: 2,
                    ok: true,
                    ..
                },
            ]
        ));

        let edit = hub.update.session_edit().unwrap();
        crate::ops::close_in_batch(&hub, &s, &edit, Some(&mut batch), None)
            .await
            .unwrap();
        drop(batch);
        let frames = c.out.drain();
        let mut lists = frames
            .iter()
            .filter(|f| matches!(f, ServerFrame::Sessions { .. }));
        assert!(
            matches!(lists.next(), Some(ServerFrame::Sessions { sessions }) if sessions.is_empty())
        );
        assert!(lists.next().is_none());

        // A no-op batch won't publish on drop. Only the newcomer needs the unchanged list.
        let batch = hub.close_batch().await;
        let newcomer = hub.add_conn();
        let frame = ClientFrame {
            id: None,
            req: hello("ref-web", ref_proto::PROTOCOL_VERSION),
        };
        assert!(
            handle_hello(
                &hub,
                &newcomer,
                &Auth::default(),
                Some(AccessRole::Observer),
                frame
            )
            .await
        );
        assert!(newcomer.out.drain().is_empty());
        drop(batch);
        timeout(SESSION_STOP_WAIT, newcomer.out.notify.notified())
            .await
            .unwrap();
        assert!(
            matches!(newcomer.out.drain().as_slice(), [ServerFrame::Sessions { sessions }] if sessions.is_empty())
        );
        assert!(c.out.drain().is_empty());
    }

    #[tokio::test]
    async fn frozen_directory_serializes_subscriptions_and_replies() {
        for req in [
            Request::WatchAll { enabled: true },
            Request::WatchAll { enabled: false },
            Request::ListSessions,
        ] {
            let (hub, s) = fixture(false).await;
            let c = hub.add_conn();
            let before = matches!(req, Request::WatchAll { enabled: false });
            let after = matches!(req, Request::WatchAll { enabled: true });
            c.lock().hello = true;
            c.lock().watch_all = before;
            let mut batch = hub.close_batch().await;
            let mut reader = std::pin::pin!(read_requests(&hub, &c, vec![req]));
            assert!(poll!(&mut reader).is_pending());
            assert_eq!(c.lock().watch_all, before);
            assert!(c.out.drain().is_empty());

            let edit = hub.update.session_edit().unwrap();
            crate::ops::close_in_batch(&hub, &s, &edit, Some(&mut batch), None)
                .await
                .unwrap();
            drop(batch);
            timeout(SESSION_STOP_WAIT, reader).await.unwrap();
            assert_eq!(c.lock().watch_all, after);
            let frames = c.out.drain();
            let mut events = frames.iter().filter(|f| {
                matches!(
                    f,
                    ServerFrame::Sessions { .. }
                        | ServerFrame::Event {
                            event: ref_proto::SessionEvent::Closed,
                            ..
                        }
                        | ServerFrame::Response { .. }
                )
            });
            assert!(
                matches!(events.next(), Some(ServerFrame::Sessions { sessions }) if sessions.is_empty())
            );
            if before {
                assert!(
                    matches!(events.next(), Some(ServerFrame::Event { session_id, .. }) if *session_id == s.id)
                );
            }
            assert!(
                matches!(events.next(), Some(ServerFrame::Response { id: 1, ok: true, result, .. })
                if result["sessions"] == json!([]))
            );
            assert!(events.next().is_none());
        }
    }

    #[tokio::test]
    async fn stash_directory_precedes_closed_on_wire() {
        let (hub, a) = fixture(false).await;
        let b = crate::ops::tests::new_live(&hub).await;
        let mark = hub.task();
        let (mut ws, task) = loopback(&hub, false).await;
        send_frame(&mut ws, 2, attach_req(&a, true)).await;
        let (id, ok, _, _) = next_response(&mut ws, SESSION_STOP_WAIT).await;
        assert_eq!((id, ok), (2, true));
        send_frame(&mut ws, 3, attach_req(&b, false)).await;
        let (id, ok, _, _) = next_response(&mut ws, SESSION_STOP_WAIT).await;
        assert_eq!((id, ok), (3, true));
        through_ping(&mut ws).await;
        let frames = through_barrier(&mut ws, Request::StashAll { name: None }).await;
        ws.close(None).await.unwrap();
        timeout(SESSION_STOP_WAIT, task).await.unwrap().unwrap();
        mark.reaped();

        let mut events = frames.iter().filter(|f| match f {
            // A pre-stash directory can still be in flight.
            ServerFrame::Sessions { sessions } => sessions.len() != 2,
            ServerFrame::Event {
                event: ref_proto::SessionEvent::Closed,
                ..
            } => true,
            _ => false,
        });
        assert!(
            matches!(events.next(), Some(ServerFrame::Sessions { sessions }) if sessions.is_empty())
        );
        let mut expected = std::collections::HashSet::from([&a.id, &b.id]);
        for frame in events {
            let ServerFrame::Event { session_id, .. } = frame else {
                panic!("extra directory")
            };
            assert!(expected.remove(session_id));
        }
        assert!(expected.is_empty());
    }

    async fn rejected_on_wire(prompt: bool, id: Option<u64>, observer: bool, mismatch: bool) {
        use crate::ops::tests::{BUSY, paused_close, reload_fixture};
        let f = reload_fixture(!prompt).await;
        let (mut ws, task) = loopback_role(&f.hub, observer, mismatch).await;
        let before = f.baseline();
        let close = paused_close(&f.hub, &f.a);
        let req = if prompt {
            Request::Prompt {
                session_id: f.a.id.clone(),
                text: "probe".into(),
                images: vec![],
            }
        } else {
            Request::ReloadConfig { cwd: None }
        };
        let frame = serde_json::to_string(&ClientFrame { id, req }).unwrap();
        assert!(ws.send(WsMsg::text(frame)).await.is_ok());
        let frames = if mismatch {
            through_barrier(&mut ws, Request::ListSessions).await
        } else {
            through_ping(&mut ws).await
        };
        let refused = close.finish();
        let unchanged = f.unchanged(before);
        let _ = ws.close(None).await;
        assert!(matches!(
            tokio::time::timeout(SESSION_STOP_WAIT, task).await,
            Ok(Ok(()))
        ));
        assert!(unchanged && refused.is_err_and(|e| e.contains("foreground session")));
        let expected = if observer {
            Some(ref_proto::ERR_READ_ONLY)
        } else if mismatch {
            Some(ref_proto::ERR_PROTOCOL_MISMATCH)
        } else {
            None
        };
        if expected.is_some() {
            assert_eq!(f.reads.load(std::sync::atomic::Ordering::SeqCst), 0);
        }
        let replies: Vec<_> = frames
            .iter()
            .filter(|f| !matches!(f, ServerFrame::Sessions { .. }))
            .collect();
        match replies.as_slice() {
            [
                ServerFrame::Response {
                    id: got,
                    ok: false,
                    result,
                    error: Some(e),
                    code,
                },
            ] => {
                assert!(Some(*got) == id && result.is_null() && code.as_deref() == expected);
                assert!(expected.is_some() || e == BUSY);
            }
            [
                ServerFrame::Toast {
                    level: ref_proto::ToastLevel::Error,
                    text,
                },
            ] => {
                assert!(id.is_none() && text == BUSY);
            }
            _ => panic!("expected one rejection"),
        }
    }

    #[tokio::test]
    async fn reload_and_prompt_rejections_on_wire() {
        for prompt in [true, false] {
            for id in [Some(2), None] {
                rejected_on_wire(prompt, id, false, false).await;
            }
        }
    }

    #[tokio::test]
    async fn reload_and_prompt_access_precedes_loading() {
        for prompt in [true, false] {
            rejected_on_wire(prompt, Some(2), true, false).await;
            rejected_on_wire(prompt, Some(2), false, true).await;
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Order {
        WatchFirst,
        AttachFirst,
        ConflictLast,
        ReattachFirst,
        WatchBeforeReattach,
        WatchAllBeforeAttach,
    }

    async fn phase(ws: &mut ClientWs, ping: u64) -> Vec<ServerFrame> {
        timeout(SESSION_STOP_WAIT, async {
            send_frame(ws, ping, Request::Ping).await;
            let mut seen = vec![];
            while let Some(Ok(WsMsg::Text(text))) = ws.next().await {
                let frame: ServerFrame =
                    serde_json::from_str(&text).unwrap_or_else(|_| panic!("phase decode"));
                if let ServerFrame::Response {
                    id,
                    ok,
                    result,
                    error,
                    code,
                } = &frame
                    && *id == ping
                {
                    assert!(*ok && result == &json!({}) && error.is_none() && code.is_none());
                    return seen;
                }
                seen.push(frame);
            }
            panic!("missing phase marker");
        })
        .await
        .expect("phase timeout")
    }

    fn warnings(frames: &[ServerFrame], sid: &str, reply: Option<u64>) -> Vec<String> {
        use ref_proto::SessionEvent;
        let mut pending = reply;
        let mut errors = vec![];
        for frame in frames {
            match frame {
                ServerFrame::Response {
                    id,
                    ok: true,
                    result,
                    error: None,
                    code: None,
                } if pending == Some(*id) => {
                    if *id == 4 {
                        assert!(
                            result["sessions"]
                                .as_array()
                                .is_some_and(|rows| rows.len() == 1 && rows[0]["id"] == sid)
                        );
                    } else {
                        assert!(result["snapshot"]["info"]["id"] == sid);
                    }
                    pending = None;
                }
                ServerFrame::Event {
                    session_id,
                    event: SessionEvent::Error { text },
                } => {
                    assert!(pending.is_none() && session_id == sid);
                    errors.push(text.clone());
                }
                ServerFrame::Response { .. }
                | ServerFrame::Toast { .. }
                | ServerFrame::Event {
                    event: SessionEvent::Closed,
                    ..
                } => panic!("unexpected frame"),
                _ => {}
            }
        }
        assert!(pending.is_none());
        errors
    }

    async fn warning_order(order: Order, empty: bool, text_only: bool) {
        let (hub, s, connection) = barrier_fixture(empty, text_only).await;
        let db = connection; // close the trigger connection before fixture cleanup
        let base = s.lock().text_base.clone();
        let p = Probe::install(&hub, Some(Point::WatchReady));
        let mut release = Some(Release(p.clone()));
        let both = format!("{SAVE_CONFLICT}\n{BARRIER}");
        let quiet = (None, None);
        let pre = (Some(3), Some(BARRIER));
        let current = (Some(2), Some(both.as_str()));
        let notice = (None, Some(both.as_str()));
        // Before the conflict, at WatchReady, after WatchDone, optional late Attach, final fence.
        let schedule = match order {
            Order::WatchFirst => [quiet, quiet, quiet, current, quiet],
            Order::WatchBeforeReattach => [pre, quiet, notice, current, quiet],
            Order::WatchAllBeforeAttach => [
                (Some(4), None),
                quiet,
                (None, Some(SAVE_CONFLICT)),
                current,
                quiet,
            ],
            Order::ReattachFirst => [pre, current, notice, quiet, quiet],
            Order::AttachFirst => [quiet, current, notice, quiet, quiet],
            Order::ConflictLast => [(Some(2), Some(BARRIER)), quiet, notice, quiet, quiet],
        };

        let mark = hub.task();
        let (mut ws, mut task) = loopback(&hub, true).await;
        let peers = hub.conns();
        let stage = AssertUnwindSafe(async {
            let [peer] = peers.as_slice() else {
                panic!("observer count");
            };
            let clients: [_; 7] = std::array::from_fn(|_| {
                let c = hub.add_conn();
                c.lock().hello = true;
                c.lock().readonly = true;
                c
            });
            let [full, attached, all, _idle, silent, killed, other] = &clients;
            full.lock().readonly = false;
            full.lock().watch.insert(s.id.clone());
            attached.lock().watch.insert(s.id.clone());
            all.lock().watch_all = true;
            silent.lock().hello = false;
            silent.lock().watch_all = true;
            killed.lock().watch_all = true;
            killed.kill.cancel();
            other.lock().watch.insert("other".into());

            let mut explicit = false;
            let mut watch_all = false;
            let mut batches = vec![];
            for (step, (reply, expected)) in schedule.into_iter().enumerate() {
                if step == 1 {
                    base.mark_conflict();
                    p.reached(Point::WatchReady, 1).await;
                } else if step == 2 {
                    assert!(base.conflicted() && Arc::ptr_eq(&base, &s.lock().text_base));
                    assert_eq!(p.count(Point::WatchDone), 0);
                    drop(release.take());
                    p.reached(Point::WatchDone, 1).await;
                } else if step == 3 && reply.is_none() {
                    continue; // no late Attach in this schedule
                }
                let frames = timeout(SESSION_STOP_WAIT, async {
                    let mut seen = vec![];
                    if let Some(id) = reply {
                        let req = if id == 4 {
                            watch_all = true;
                            Request::WatchAll { enabled: true }
                        } else {
                            explicit = true;
                            attach_req(&s, false)
                        };
                        send_frame(&mut ws, id, req).await;
                        while let Some(Ok(WsMsg::Text(text))) = ws.next().await {
                            let frame: ServerFrame = serde_json::from_str(&text).unwrap();
                            let done = matches!(
                                &frame,
                                ServerFrame::Response { id: rid, .. } if *rid == id
                            );
                            seen.push(frame);
                            if done {
                                break;
                            }
                        }
                        // Ensure attach() has exited the session lock and enqueued any warnings.
                        drop(s.lock());
                    }
                    seen.extend(phase(&mut ws, 90 + step as u64).await);
                    seen
                })
                .await
                .expect("warning phase");
                // The ping fences only this socket. These queues have no writer;
                // Attach and WatchDone have already passed the respective enqueues.
                let side = clients.each_ref().map(|c| c.out.drain());
                {
                    let st = peer.lock();
                    assert!(st.hello && st.readonly && st.fg.is_empty());
                    assert_eq!(st.watch_all, watch_all);
                    assert_eq!(st.watch.contains(&s.id), explicit);
                    assert_eq!(st.watch.len(), usize::from(explicit));
                }
                assert_eq!(s.info().attached, 0);
                batches.push((step, reply, expected, frames, side));
            }

            let mut last = None;
            for (step, reply, expected, frames, side) in batches {
                let errors = warnings(&frames, &s.id, reply);
                assert!(
                    errors.iter().map(String::as_str).eq(expected),
                    "observer phase {step}"
                );
                if let Some(text) = errors.into_iter().last() {
                    last = Some(text);
                }
                for (i, frames) in side.iter().enumerate() {
                    let expected = match (step, i) {
                        (2, 0 | 2) => Some(SAVE_CONFLICT),
                        (2, 1) => Some(both.as_str()),
                        _ => None,
                    };
                    let errors = warnings(frames, &s.id, None);
                    assert!(
                        errors.iter().map(String::as_str).eq(expected),
                        "control {i} phase {step}"
                    );
                }
            }
            assert!(last.as_deref() == Some(both.as_str()));
            assert_eq!(p.count(Point::WatchReady), 1);
            assert_eq!(p.count(Point::WatchDone), 1);
            assert!(Arc::ptr_eq(&base, &s.lock().text_base));
        })
        .catch_unwind()
        .await;
        drop(release);
        if stage.is_err() {
            for peer in &peers {
                peer.kill.cancel();
            }
        }
        drop(ws);
        let joined = timeout(SESSION_STOP_WAIT, &mut task).await;
        if joined.is_err() {
            for peer in &peers {
                peer.kill.cancel();
            }
            assert!(abort_and_reap(&mut task).await, "warning cleanup");
        }
        mark.reaped();
        hub.close_db(db);
        assert!(
            matches!(joined, Ok(Ok(()))),
            "warning reader did not finish normally"
        );
        assert!(stage.is_ok(), "warning sequence");
        assert!(!p.expired.load(SeqCst));
    }

    #[tokio::test]
    async fn watcher_after_combined_warning() {
        warning_order(Order::AttachFirst, false, false).await;
    }

    #[tokio::test]
    async fn watcher_after_empty_window() {
        warning_order(Order::AttachFirst, true, false).await;
    }

    #[tokio::test]
    async fn watcher_before_attach() {
        warning_order(Order::WatchFirst, false, false).await;
    }

    #[tokio::test]
    async fn conflict_after_barrier_attach() {
        warning_order(Order::ConflictLast, false, false).await;
    }

    #[tokio::test]
    async fn reattach_before_watcher() {
        warning_order(Order::ReattachFirst, false, false).await;
    }

    #[tokio::test]
    async fn watcher_before_reattach() {
        warning_order(Order::WatchBeforeReattach, false, false).await;
    }

    #[tokio::test]
    async fn watch_all_before_explicit_attach() {
        warning_order(Order::WatchAllBeforeAttach, false, false).await;
    }

    #[tokio::test]
    async fn attach_response_precedes_later_changes() {
        use ref_proto::{MessageSource, SessionEvent};
        for (watch, observer) in [(false, false), (true, false), (false, true), (true, true)] {
            let dir = std::env::temp_dir().join(crate::util::random_hex(16));
            assert!(std::fs::create_dir(&dir).is_ok());
            let mut opts = crate::HubOptions::new(dir.clone());
            opts.home = None;
            opts.config_loader = Arc::new(|_| ref_config::Config::default());
            let (auth, _) = resolve_hosts(&["127.0.0.1".into()], String::new());
            let auth = auth.with_observer_token(Some("fixture".into()));
            let running = crate::start(opts, "127.0.0.1", 0, auth)
                .await
                .unwrap_or_else(|_| panic!("start"));
            let hub = &running.hub;
            let (_, hit, release) = hub
                .attach_gate
                .get_or_init(|| (3, Default::default(), Default::default()));
            let cwd = dir.to_string_lossy().to_string();
            let s = crate::ops::create_session(
                hub,
                crate::ops::CreateOpts {
                    cwd: cwd.clone(),
                    agent: None,
                    model: None,
                    name: None,
                    unique_suffix: false,
                    parent: None,
                    must_report: false,
                    goal: None,
                },
            )
            .await
            .unwrap_or_else(|_| panic!("create"));
            let msg = crate::session::user_message(MessageSource::Human, "withdraw".into(), vec![]);
            s.lock().messages.push(msg.clone());
            let url = format!("ws://{}/", running.addr);
            let connect = |readonly: bool, control: bool| {
                let (url, cwd) = (url.as_str(), cwd.clone());
                async move {
                    let (mut ws, _) = tokio_tungstenite::connect_async(url)
                        .await
                        .unwrap_or_else(|_| panic!("connect"));
                    send_frame(
                        &mut ws,
                        1,
                        Request::Hello {
                            client: if control { CONTROL_CLIENT } else { "test" }.into(),
                            version: if control {
                                ref_proto::PROTOCOL_VERSION + 1
                            } else {
                                ref_proto::PROTOCOL_VERSION
                            },
                            cwd,
                            token: readonly.then(|| "fixture".into()),
                            notify: vec![],
                            client_pid: None,
                            relaunch_args: None,
                            client_cwd: None,
                        },
                    )
                    .await;
                    assert!(
                        next_response(&mut ws, crate::ops::SESSION_STOP_WAIT)
                            .await
                            .1
                    );
                    ws
                }
            };
            let (mut c, mut d) = (connect(observer, false).await, connect(false, false).await);
            send_frame(&mut c, 2, Request::WatchAll { enabled: watch }).await;
            assert!(next_response(&mut c, crate::ops::SESSION_STOP_WAIT).await.1);
            send_frame(&mut c, 3, attach_req(&s, true)).await;
            assert!(
                tokio::time::timeout(crate::ops::SESSION_STOP_WAIT, hit.notified())
                    .await
                    .is_ok()
            );
            send_frame(
                &mut d,
                4,
                Request::Undo {
                    session_id: s.id.clone(),
                    message_id: Some(msg.id),
                },
            )
            .await;
            let undone = next_response(&mut d, crate::ops::SESSION_STOP_WAIT).await.1;
            release.notify_one();
            let frames = through_ping(&mut c).await;
            let mut order = vec![];
            for frame in frames {
                match frame {
                    ServerFrame::Response {
                        id: 3,
                        ok: true,
                        result,
                        ..
                    } => {
                        assert!(
                            result["snapshot"]["messages"]
                                .as_array()
                                .is_some_and(|m| m.len() == 1)
                        );
                        order.push(1);
                    }
                    ServerFrame::Response { .. } => panic!("unexpected reply"),
                    ServerFrame::Event {
                        session_id,
                        event: SessionEvent::Reset { messages, .. },
                    } => {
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
            let missing = || Request::Attach {
                session_id: "not-registered".into(),
                foreground: false,
                limit: None,
                goal: None,
            };
            for req in [attach_req(&s, false), missing()] {
                let text = serde_json::to_string(&ClientFrame { id: None, req })
                    .unwrap_or_else(|_| panic!("encode"));
                assert!(c.send(WsMsg::text(text)).await.is_ok());
            }
            let mut responses = std::collections::HashMap::new();
            let mut errors = 0;
            send_frame(&mut c, 6, attach_req(&s, false)).await;
            while !responses.contains_key(&6) {
                let Some(Ok(WsMsg::Text(text))) = timeout(crate::ops::SESSION_STOP_WAIT, c.next())
                    .await
                    .expect("responses timeout")
                else {
                    panic!("closed while waiting for responses");
                };
                match serde_json::from_str::<ServerFrame>(&text).unwrap() {
                    ServerFrame::Response { id, ok, .. } => {
                        responses.insert(id, ok);
                    }
                    ServerFrame::Toast {
                        level: ref_proto::ToastLevel::Error,
                        ..
                    } => errors += 1,
                    _ => {}
                }
            }
            assert_eq!(responses.get(&6), Some(&true));
            send_frame(&mut c, 60, attach_req(&s, false)).await;
            send_frame(&mut c, 7, missing()).await;
            if observer {
                send_frame(
                    &mut c,
                    8,
                    Request::Attach {
                        session_id: s.id.clone(),
                        foreground: true,
                        limit: None,
                        goal: Some(ref_proto::GoalUpdate {
                            text: Some("deny".into()),
                            files: None,
                        }),
                    },
                )
                .await;
            }
            let expected_count = if observer { 4 } else { 3 };
            while responses.len() < expected_count || errors < 1 {
                let Some(Ok(WsMsg::Text(text))) = timeout(crate::ops::SESSION_STOP_WAIT, c.next())
                    .await
                    .expect("responses timeout")
                else {
                    panic!("closed while waiting for responses");
                };
                match serde_json::from_str::<ServerFrame>(&text).unwrap() {
                    ServerFrame::Response { id, ok, code, .. } => {
                        if id == 8 {
                            assert!(code.as_deref() == Some(ref_proto::ERR_READ_ONLY));
                        }
                        responses.insert(id, ok);
                    }
                    ServerFrame::Toast {
                        level: ref_proto::ToastLevel::Error,
                        ..
                    } => errors += 1,
                    _ => {}
                }
            }
            assert_eq!(responses.get(&60), Some(&true));
            assert_eq!(responses.get(&7), Some(&false));
            if observer {
                assert_eq!(responses.get(&8), Some(&false));
            }
            assert!(errors == 1 && s.info().goal.is_none());
            let mut control = connect(false, true).await;
            send_frame(&mut control, 9, attach_req(&s, true)).await;
            let (id, ok, _, _) = next_response(&mut control, crate::ops::SESSION_STOP_WAIT).await;
            assert!(id == 9 && !ok);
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
                } = serde_json::from_str(&text).unwrap_or_else(|_| panic!("decode reply"))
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

    #[tokio::test]
    async fn slow_attach_and_reads_do_not_block_ping_or_other_sid() {
        let (hub, x, y) = history().await;
        let p = Probe::install(&hub, Some(Point::DbResult));
        let release = Release(p.clone());
        let (mut ws, mut task) = loopback(&hub, false).await;

        // Start a slow cold Attach for x (blocks at DbResult without holding config_files_lock).
        send_frame(&mut ws, 10, attach_req(&x, true)).await;
        p.reached(Point::DbResult, 1).await;
        // While x is stalled in cold load, Ping, Attach(y - already live), and ListHistory must respond!
        send_frame(&mut ws, 11, Request::Ping).await;
        let (id, ok, _, err) = next_response(&mut ws, crate::ops::SESSION_STOP_WAIT).await;
        assert_eq!((id, ok), (11, true), "{err:?}");

        send_frame(&mut ws, 12, attach_req(&y, true)).await;
        let (id, ok, _, err) = next_response(&mut ws, crate::ops::SESSION_STOP_WAIT).await;
        assert_eq!((id, ok), (12, true), "{err:?}");

        send_frame(
            &mut ws,
            13,
            Request::ListHistory {
                cwd: None,
                limit: Some(10),
                offset: None,
                exclude_live: None,
                creator: None,
                query: None,
            },
        )
        .await;
        let (id, ok, _, err) = next_response(&mut ws, crate::ops::SESSION_STOP_WAIT).await;
        assert_eq!((id, ok), (13, true), "{err:?}");

        // Release x's cold load and verify its attach completes too.
        drop(release);
        let (id, ok, _, err) = next_response(&mut ws, crate::ops::SESSION_STOP_WAIT).await;
        assert_eq!((id, ok), (10, true), "{err:?}");

        let _ = ws.close(None).await;
        let _ = timeout(WRITER_JOIN_TIMEOUT, &mut task).await;
    }

    #[tokio::test]
    async fn detach_cancels_inflight_attach_without_resurrecting_subscription() {
        let (hub, x, _) = history().await;
        let p = Probe::install(&hub, Some(Point::DbResult));
        let release = Release(p.clone());
        let (mut ws, mut task) = loopback(&hub, false).await;

        // Start cold attach for x (stalls before x is even loaded in hub).
        send_frame(&mut ws, 20, attach_req(&x, true)).await;
        p.reached(Point::DbResult, 1).await;

        // Detach x BEFORE x finishes loading!
        send_frame(
            &mut ws,
            21,
            Request::Detach {
                session_id: x.id.clone(),
            },
        )
        .await;
        let (id, ok, _, err) = next_response(&mut ws, crate::ops::SESSION_STOP_WAIT).await;
        assert_eq!((id, ok), (21, true), "{err:?}");

        // Release the slow load; attach 20 must fail cleanly and NOT subscribe the connection.
        drop(release);
        let (id, ok, _, _) = next_response(&mut ws, crate::ops::SESSION_STOP_WAIT).await;
        assert_eq!((id, ok), (20, false));

        for c in hub.conns() {
            let st = c.lock();
            assert!(!st.fg.contains(&x.id));
            assert!(!st.watch.contains(&x.id));
            assert!(!st.pending_attach.contains_key(&x.id));
        }
        if let Some(loaded) = hub.session(&x.id) {
            assert_eq!(loaded.info().attached, 0);
        }

        let _ = ws.close(None).await;
        let _ = timeout(WRITER_JOIN_TIMEOUT, &mut task).await;
    }

    #[tokio::test]
    async fn attach_only_change_does_not_broadcast_sessions() {
        let (hub, s) = fixture(false).await;
        let watcher = hub.add_conn();
        watcher.lock().hello = true;
        watcher.lock().watch_all = true;
        let other = hub.add_conn();
        other.lock().hello = true;

        // Let initial directory settle.
        tokio::time::sleep(Duration::from_millis(300)).await;
        watcher.out.drain();
        other.out.drain();

        // Foreground attach and detach change only `attached`.
        assert!(
            try_attach_socket(&hub, &other, 1, attach_req(&s, true))
                .await
                .is_ok()
        );
        assert_eq!(s.info().attached, 1);
        crate::api::handle(
            &hub,
            &other,
            Request::Detach {
                session_id: s.id.clone(),
            },
        )
        .await
        .unwrap();
        assert_eq!(s.info().attached, 0);

        tokio::time::sleep(Duration::from_millis(300)).await;
        let watcher_frames = watcher.out.drain();
        assert!(
            !watcher_frames
                .iter()
                .any(|f| matches!(f, ServerFrame::Sessions { .. })),
            "attach/detach must not broadcast Sessions: {watcher_frames:?}"
        );
        let info_count = watcher_frames
            .iter()
            .filter(|f| {
                matches!(
                    f,
                    ServerFrame::Event {
                        event: ref_proto::SessionEvent::Info { .. },
                        ..
                    }
                )
            })
            .count();
        assert_eq!(info_count, 2);
    }

    #[tokio::test]
    async fn burst_attaches_and_reads_queue_without_false_busy() {
        let (hub, s) = fixture(false).await;
        let extra = crate::hub::CONNECTION_ATTACHES + 2;
        let mut sids = vec![s.id.clone()];
        let cwd = s.info().cwd;
        for i in 1..extra {
            let sid = format!("ses_burst_{i}");
            let other = crate::session::Session::new(
                ref_proto::SessionInfo {
                    id: sid.clone(),
                    name: sid.clone(),
                    cwd: cwd.clone(),
                    ..s.info()
                },
                Vec::new(),
                Arc::new(ref_config::Config::default()),
                false,
                false,
            );
            hub.insert_session(other);
            sids.push(sid);
        }
        let (mut ws, mut task) = loopback(&hub, false).await;
        for (i, sid) in sids.iter().enumerate() {
            let req = Request::Attach {
                session_id: sid.clone(),
                foreground: true,
                limit: None,
                goal: None,
            };
            send_frame(&mut ws, 10 + i as u64, req).await;
        }
        let mut attach_ok = std::collections::HashSet::new();
        for _ in 0..sids.len() {
            let (id, ok, _, err) = next_response(&mut ws, SESSION_STOP_WAIT).await;
            assert!(ok, "attach {id} failed: {err:?}");
            attach_ok.insert(id);
        }
        assert_eq!(attach_ok.len(), sids.len());

        let read_burst = crate::hub::CONNECTION_READS + 2;
        for i in 0..read_burst {
            let req = Request::ListHistory {
                cwd: None,
                limit: Some(10),
                offset: None,
                exclude_live: Some(false),
                creator: None,
                query: None,
            };
            send_frame(&mut ws, 100 + i as u64, req).await;
        }
        let mut read_ok = std::collections::HashSet::new();
        for _ in 0..read_burst {
            let (id, ok, _, err) = next_response(&mut ws, SESSION_STOP_WAIT).await;
            assert!(ok, "read {id} failed: {err:?}");
            read_ok.insert(id);
        }
        assert_eq!(read_ok.len(), read_burst);

        let _ = ws.close(None).await;
        let _ = timeout(WRITER_JOIN_TIMEOUT, &mut task).await;
    }
}
