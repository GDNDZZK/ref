//! Instance files, port selection, `--status` and `--stop`.

use crate::util::{fmt_duration, fmt_time, write_atomic};
use futures_util::{SinkExt, StreamExt};
use ref_proto::{ClientFrame, IDLE_EXIT_NOW, InstanceInfo, Request, ServerFrame};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message as WsMsg;

fn instance_path(dir: &Path, pid: u32) -> PathBuf {
    dir.join(format!("{pid}.json"))
}

pub fn write_instance(dir: &Path, info: &InstanceInfo) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let p = instance_path(dir, info.pid);
    let data = serde_json::to_vec_pretty(info).map_err(std::io::Error::other)?;
    write_atomic(&p, &data, true)?;
    Ok(p)
}

/// Live instances (stale files of dead processes are removed), newest first.
fn list_instances(dir: &Path) -> Vec<InstanceInfo> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return out;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().and_then(|x| x.to_str()) != Some("json") {
            continue;
        }
        let raw = match std::fs::read(&p) {
            Ok(raw) => raw,
            Err(e) => {
                tracing::debug!("cannot read instance file {}: {e}", p.display());
                continue;
            }
        };
        match serde_json::from_slice::<InstanceInfo>(&raw) {
            Ok(i) if ref_sys::pid_alive(i.pid) => out.push(i),
            Ok(_) => {
                // Best effort: a stale file left behind is skipped again next time.
                if let Err(e) = std::fs::remove_file(&p) {
                    tracing::debug!("cannot remove stale instance file {}: {e}", p.display());
                }
            }
            Err(e) => tracing::debug!("corrupt instance file {}: {e}", p.display()),
        }
    }
    out.sort_by_key(|i| std::cmp::Reverse(i.started_at));
    out
}

/// Whether `dir` currently holds at least one live `ref-server` instance file.
pub(crate) fn has_live_instance(dir: &Path) -> bool {
    !list_instances(dir).is_empty()
}

/// Ports `pick_port` chooses from.
const PORT_RANGE: std::ops::RangeInclusive<u16> = 10_000..=65_535;

/// How many random ports `pick_port` tries before giving up.
const PORT_ATTEMPTS: u32 = 500;

/// Random free port in `PORT_RANGE` (bind-tested on `host`).
pub fn pick_port(host: &str) -> Option<u16> {
    use rand::Rng;
    let mut rng = rand::rng();
    for _ in 0..PORT_ATTEMPTS {
        let p: u16 = rng.random_range(PORT_RANGE);
        if std::net::TcpListener::bind((host, p)).is_ok() {
            return Some(p);
        }
    }
    None
}

fn connect_url(i: &InstanceInfo) -> String {
    let host = match i.bind.as_str() {
        ref_proto::ANY_V4 | "" | "::" | "[::]" => ref_proto::LOOPBACK_V4.to_string(),
        h if h.contains(':') && !h.starts_with('[') => format!("[{h}]"),
        h => h.to_string(),
    };
    format!("ws://{host}:{}/", i.port)
}

fn idle_meaning(t: i64) -> String {
    match t {
        t if t < 0 => "never exits when idle".into(),
        IDLE_EXIT_NOW => "exits as soon as the last frontend disconnects".into(),
        t => format!("exits {t}s after the last frontend disconnects"),
    }
}

/// Connects, says Hello, sends `req`, returns the response result.
async fn request(
    i: &InstanceInfo,
    req: Request,
    timeout: Duration,
) -> Result<serde_json::Value, String> {
    let fut = async {
        let url = format!("{}?token={}", connect_url(i), i.token);
        // Responses (session lists, snapshots) can exceed the 16 MiB default frame limit.
        let cfg = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default()
            .max_message_size(None)
            .max_frame_size(None);
        let (mut ws, _) = tokio_tungstenite::connect_async_with_config(url, Some(cfg), false)
            .await
            .map_err(|e| e.to_string())?;
        let cwd = std::env::current_dir()
            .map_err(|e| format!("cannot read the working directory: {e}"))?
            .to_string_lossy()
            .to_string();
        let frames = [
            ClientFrame {
                id: Some(1),
                req: Request::Hello {
                    client: crate::ws::CONTROL_CLIENT.into(),
                    version: ref_proto::PROTOCOL_VERSION,
                    cwd,
                    token: Some(i.token.clone()),
                    notify: Vec::new(),
                    client_pid: None,
                    relaunch_args: None,
                    client_cwd: None,
                },
            },
            ClientFrame { id: Some(2), req },
        ];
        for f in frames {
            let t = serde_json::to_string(&f).map_err(|e| e.to_string())?;
            ws.send(WsMsg::text(t)).await.map_err(|e| e.to_string())?;
        }
        while let Some(m) = ws.next().await {
            let msg = m.map_err(|e| e.to_string())?;
            let WsMsg::Text(t) = msg else {
                continue;
            };
            if let Ok(ServerFrame::Response {
                id,
                ok,
                result,
                error,
                ..
            }) = serde_json::from_str::<ServerFrame>(&t)
            {
                if id == 1 && !ok {
                    return Err(error.unwrap_or_else(|| "hello rejected".into()));
                }
                if id == 2 {
                    let _ = ws.close(None).await;
                    return if ok {
                        Ok(result)
                    } else {
                        Err(error.unwrap_or_else(|| "request failed".into()))
                    };
                }
            }
        }
        Err("connection closed".to_string())
    };
    tokio::time::timeout(timeout, fut)
        .await
        .map_err(|_| "timed out".to_string())?
}

/// Process exit codes of `--status` / `--stop` and of the server itself.
pub const EXIT_OK: i32 = 0;
pub const EXIT_FAILURE: i32 = 1;

/// How long `--status` waits for the session count of an instance.
const STATUS_TIMEOUT: Duration = Duration::from_secs(3);

/// How long `--stop` waits for the answer to the shutdown request.
const STOP_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// `--stop` polls `STOP_POLL_ATTEMPTS` times, `STOP_POLL_INTERVAL` apart (10 s in all), for the
/// process to exit.
const STOP_POLL_ATTEMPTS: u32 = 100;
const STOP_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// An instance with the number of its live sessions (`None`: could not ask).
type Row = (InstanceInfo, Option<usize>);

/// `--status`: exit code 0 if any instance is running.
pub async fn status(json_out: bool) -> i32 {
    let dir = match ref_proto::instances_dir() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("ref-server: {e}");
            return EXIT_FAILURE;
        }
    };
    let rows = collect_rows(&list_instances(&dir)).await;
    if json_out {
        print_json(&rows);
    } else {
        print_table(&rows, &dir);
    }
    if rows.is_empty() {
        EXIT_FAILURE
    } else {
        EXIT_OK
    }
}

async fn collect_rows(list: &[InstanceInfo]) -> Vec<Row> {
    let mut rows = Vec::new();
    for i in list {
        let sessions = request(i, Request::ListSessions, STATUS_TIMEOUT)
            .await
            .ok()
            .and_then(|v| {
                v.get("sessions")
                    .and_then(|s| s.as_array())
                    .map(|a| a.len())
            });
        rows.push((i.clone(), sessions));
    }
    rows
}

fn print_json(rows: &[Row]) {
    let arr: Vec<serde_json::Value> = rows
        .iter()
        .map(|(i, n)| {
            let mut v = serde_json::to_value(i).expect("InstanceInfo serialises");
            if let Some(o) = v.as_object_mut() {
                o.insert("sessions".into(), serde_json::json!(n));
                o.insert("url".into(), serde_json::json!(connect_url(i)));
            }
            v
        })
        .collect();
    println!(
        "{}",
        serde_json::to_string_pretty(&arr).expect("JSON values serialise")
    );
}

fn print_table(rows: &[Row], dir: &Path) {
    if rows.is_empty() {
        println!(
            "No ref-server instances running (instances dir: {}).",
            dir.display()
        );
        return;
    }
    let now = ref_proto::now_ms();
    for (k, (i, n)) in rows.iter().enumerate() {
        if k > 0 {
            println!();
        }
        println!("ref-server pid {}", i.pid);
        println!("  url:           {}", connect_url(i));
        println!("  bind:          {}:{}", i.bind, i.port);
        println!("  allowed hosts: {}", i.allow_hosts.join(", "));
        println!(
            "  idle timeout:  {} ({})",
            i.idle_timeout,
            idle_meaning(i.idle_timeout)
        );
        println!(
            "  started:       {} (up {})",
            fmt_time(i.started_at),
            fmt_duration((now - i.started_at) / 1000)
        );
        println!("  version:       {}", i.version);
        if i.observer_token.as_deref().is_some_and(|t| !t.is_empty()) {
            println!("  observer:      enabled");
        }
        match n {
            Some(n) => println!("  live sessions: {n}"),
            None => println!("  live sessions: unknown (could not connect)"),
        }
        println!("  instance file: {}", instance_path(dir, i.pid).display());
    }
}

/// `--stop [PID]`.
pub async fn stop(pid: Option<u32>) -> i32 {
    let dir = match ref_proto::instances_dir() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("ref-server: {e}");
            return EXIT_FAILURE;
        }
    };
    let list: Vec<InstanceInfo> = list_instances(&dir)
        .into_iter()
        .filter(|i| pid.is_none_or(|p| p == i.pid))
        .collect();
    if list.is_empty() {
        match pid {
            Some(p) => eprintln!("No ref-server instance with pid {p}."),
            None => eprintln!("No ref-server instances running."),
        }
        return EXIT_FAILURE;
    }
    let mut code = EXIT_OK;
    for i in list {
        match request(&i, Request::Shutdown, STOP_REQUEST_TIMEOUT).await {
            Ok(_) => {
                let mut gone = false;
                for _ in 0..STOP_POLL_ATTEMPTS {
                    if !ref_sys::pid_alive(i.pid) {
                        gone = true;
                        break;
                    }
                    tokio::time::sleep(STOP_POLL_INTERVAL).await;
                }
                if gone {
                    println!("Stopped ref-server pid {}.", i.pid);
                } else {
                    println!(
                        "Shutdown requested for ref-server pid {} (still exiting).",
                        i.pid
                    );
                }
            }
            Err(e) => {
                eprintln!(
                    "Could not reach ref-server pid {} ({e}); terminating it.",
                    i.pid
                );
                if !ref_sys::terminate(i.pid) {
                    code = EXIT_FAILURE;
                }
            }
        }
    }
    code
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn fake_ws_server(
        response_after_hello: Option<&'static [u8]>,
        raw_frame: Option<&'static [u8]>,
    ) -> InstanceInfo {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            // Read Hello.
            let _ = ws.next().await;
            let hello_ok = serde_json::to_string(&ServerFrame::Response {
                id: 1,
                ok: true,
                result: serde_json::json!({"protocol": ref_proto::PROTOCOL_VERSION}),
                error: None,
                code: None,
            })
            .unwrap();
            let _ = ws.send(WsMsg::text(hello_ok)).await;
            // Read request 2.
            let _ = ws.next().await;
            if let Some(bytes) = response_after_hello {
                let text = std::str::from_utf8(bytes).unwrap().to_string();
                let _ = ws.send(WsMsg::text(text)).await;
            }
            if let Some(bad) = raw_frame {
                let mut tcp = ws.into_inner();
                let _ = tcp.write_all(bad).await;
                let _ = tcp.flush().await;
                let mut buf = [0u8; 8];
                let _ = tcp.read(&mut buf).await;
            }
        });
        InstanceInfo {
            pid: std::process::id(),
            port,
            bind: "127.0.0.1".into(),
            allow_hosts: vec!["127.0.0.1".into()],
            idle_timeout: 0,
            started_at: 0,
            version: "0.2.1".into(),
            token: "t".into(),
            observer_token: None,
        }
    }

    #[tokio::test]
    async fn request_propagates_ws_error_and_default_failure_text() {
        // RUST-203: invalid WebSocket frame bytes fail with the WS error, not "connection closed".
        let info = fake_ws_server(None, Some(&[0x88, 0x01])).await;
        let err = request(&info, Request::Ping, Duration::from_secs(5))
            .await
            .unwrap_err();
        assert_ne!(err, "connection closed", "{err}");

        // RUST-204: ok=false with error=None falls back to "request failed".
        let body = br#"{"kind":"response","id":2,"ok":false,"result":null}"#;
        let info2 = fake_ws_server(Some(body), None).await;
        let err2 = request(&info2, Request::Ping, Duration::from_secs(5))
            .await
            .unwrap_err();
        assert_eq!(err2, "request failed");
    }
}
