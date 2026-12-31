//! Port choice, instance records and finding a running instance.

mod common;

use common::*;

/// A backend address nothing listens on; these tests never open a tab.
const NO_BACKEND: &str = "ws://127.0.0.1:1/";
const RANDOM_PORTS: std::ops::RangeInclusive<u16> = 10000..=65535;

fn record_path(env: &Env, pid: u32) -> std::path::PathBuf {
    env.state_dir().join(format!("web/instances/{pid}.json"))
}

fn read_record(env: &Env, pid: u32) -> serde_json::Value {
    let text = std::fs::read_to_string(record_path(env, pid)).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn stdout_of(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[tokio::test]
async fn without_port_ref_web_picks_a_random_port_and_records_it() {
    let env = Env::new("random-port");
    let web = env.start(&["--server", NO_BACKEND]).await;
    assert!(RANDOM_PORTS.contains(&web.port), "{}", web.port);

    let record = read_record(&env, web.pid());
    assert_eq!(record["pid"], web.pid());
    assert_eq!(record["port"], web.port);
    assert_eq!(record["host"], "127.0.0.1");
    assert_eq!(record["tls"], false);
    assert_eq!(record["version"], ref_proto::APP_VERSION);
    assert!(record["started_at"].as_i64().unwrap() > 0);
}

#[cfg(unix)]
#[tokio::test]
async fn the_record_is_private_and_goes_away_on_a_graceful_exit() {
    use std::os::unix::fs::PermissionsExt as _;
    let env = Env::new("record-life");
    let mut web = env.start(&["--server", NO_BACKEND]).await;
    let path = record_path(&env, web.pid());
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&path), 0o600);
    assert_eq!(mode(path.parent().unwrap()), 0o700);

    assert!(ref_sys::terminate(web.pid()));
    assert!(web.wait_exit().await.success());
    assert!(!path.exists(), "removed on exit");
}

#[tokio::test]
async fn sigterm_interrupts_startup_discovery() {
    use futures_util::{SinkExt as _, StreamExt as _};
    use tokio::io::AsyncReadExt as _;
    use tokio::net::{TcpListener, TcpStream};
    use tokio::time::timeout;
    use tokio_tungstenite::tungstenite::Message;

    async fn pending_upgrade(listener: &TcpListener) -> TcpStream {
        let mut stream = listener.accept().await.unwrap().0;
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            assert!(request.len() < 4096);
            request.push(stream.read_u8().await.unwrap());
        }
        let headers = std::str::from_utf8(&request).unwrap().to_ascii_lowercase();
        assert!(headers.starts_with("get /"));
        assert!(headers.contains("\r\nupgrade: websocket\r\n"));
        stream
    }

    // Eight pending upgrades would outlast the process exit budget.
    const RECORDS: i64 = 8;
    let env = Env::new("startup-discovery");
    let dir = env.state_dir().join("instances");
    std::fs::create_dir_all(&dir).unwrap();
    let mut listeners = Vec::new();
    let mut records = Vec::new();
    for index in 0..RECORDS {
        let listener = TcpListener::bind((LOOPBACK, 0)).await.unwrap();
        let info = ref_proto::InstanceInfo {
            pid: std::process::id(),
            port: listener.local_addr().unwrap().port(),
            bind: LOOPBACK.into(),
            allow_hosts: vec![],
            idle_timeout: ref_proto::IDLE_NEVER,
            started_at: RECORDS - index,
            version: ref_proto::APP_VERSION.into(),
            token: String::new(),
            observer_token: None,
        };
        let path = dir.join(format!("{index}.json"));
        let bytes = serde_json::to_vec(&info).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        records.push((path, bytes));
        listeners.push(listener);
    }
    let check_records = || {
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), records.len());
        for (path, expected) in &records {
            assert_eq!(&std::fs::read(path).unwrap(), expected);
        }
    };

    #[cfg(target_os = "linux")]
    {
        let port = free_port();
        let mut web = env.spawn_unready(Some(port), &[]);
        let mut pending = timeout(STEP_TIMEOUT, pending_upgrade(&listeners[0]))
            .await
            .unwrap();
        let pid = web.pid();
        assert!(!record_path(&env, pid).exists());
        assert!(child_pids(pid).is_empty());
        let start = std::time::Instant::now();
        assert!(ref_sys::terminate(pid));
        assert!(web.wait_exit().await.success());
        assert!(start.elapsed() <= STEP_TIMEOUT);
        assert!(process_gone(pid));
        assert!(!record_path(&env, pid).exists());
        assert!(TcpStream::connect((LOOPBACK, port)).await.is_err());
        let mut byte = [0];
        let eof = timeout(STEP_TIMEOUT, pending.read(&mut byte))
            .await
            .unwrap();
        assert_eq!(eof.unwrap(), 0);
        for listener in &listeners {
            assert!(timeout(POLL_FAST, listener.accept()).await.is_err());
        }
        check_records();
    }

    // Without cancellation a failed upgrade must still fall through to the next record.
    let mut web = env.spawn_unready(None, &[]);
    let path = record_path(&env, web.pid());
    timeout(STEP_TIMEOUT, async {
        drop(pending_upgrade(&listeners[0]).await);
        let stream = listeners[1].accept().await.unwrap().0;
        let mut peer = tokio_tungstenite::accept_async(stream).await.unwrap();
        let hello = peer.next().await.unwrap().unwrap().into_text().unwrap();
        let frame: ref_proto::ClientFrame = serde_json::from_str(&hello).unwrap();
        assert!(matches!(frame.req, ref_proto::Request::Hello { .. }));
        assert!(!path.exists());
        let reply = serde_json::json!({"kind":"response", "id":frame.id.unwrap(), "ok":true});
        peer.send(Message::text(reply.to_string())).await.unwrap();
        wait_until("startup discovery to finish", || path.exists()).await;
        peer.send(Message::Ping(vec![1].into())).await.unwrap();
        assert!(peer.next().await.unwrap().unwrap().is_pong());

        let update = ref_proto::ServerFrame::UpdateApplying {
            from_version: "old".into(),
            to_version: "new".into(),
            relaunch: false,
        };
        let text = serde_json::to_string(&update).unwrap();
        peer.send(Message::text(text)).await.unwrap();
        assert!(peer.next().await.unwrap().unwrap().is_close());
    })
    .await
    .unwrap();
    assert!(web.wait_exit().await.success());
    assert!(!path.exists());
    check_records();
}

#[tokio::test]
async fn a_restart_gets_the_same_port() {
    let env = Env::new("same-port");
    let mut first = env.start(&["--server", NO_BACKEND]).await;
    let port = first.port;
    assert!(ref_sys::terminate(first.pid()));
    first.wait_exit().await;

    let second = env.start(&["--server", NO_BACKEND]).await;
    assert_eq!(second.port, port);
}

#[tokio::test]
async fn a_killed_instance_leaves_a_stale_record_that_the_next_start_removes() {
    let env = Env::new("stale");
    let mut first = env.start(&["--server", NO_BACKEND]).await;
    let stale = record_path(&env, first.pid());
    first.kill_hard();
    assert!(stale.exists(), "SIGKILL cannot clean up");

    let second = env.start(&["--server", NO_BACKEND]).await;
    assert!(!stale.exists(), "removed by the next start");
    assert!(record_path(&env, second.pid()).exists());
}

#[tokio::test]
async fn a_second_start_without_port_opens_the_running_instance() {
    let env = Env::new("find-running");
    let web = env.start(&["--server", NO_BACKEND]).await;

    let second = env.run(&["--no-open", "--server", NO_BACKEND]);
    assert!(second.status.success(), "{second:?}");
    let out = stdout_of(&second);
    assert!(
        out.contains(&format!("already running on port {}", web.port)),
        "{out}"
    );
    let records = std::fs::read_dir(env.state_dir().join("web/instances"))
        .unwrap()
        .count();
    assert_eq!(records, 1, "no second instance was started");
}

#[tokio::test]
async fn options_of_a_second_start_are_reported_as_ignored() {
    let env = Env::new("ignored-options");
    let _web = env.start(&["--server", NO_BACKEND]).await;

    let second = env.run(&["--no-open", "--mock"]);
    assert!(second.status.success(), "{second:?}");
    let err = String::from_utf8_lossy(&second.stderr);
    assert!(
        err.contains("keeps its own --server, --mock, --host and --no-tls"),
        "{err}"
    );
}

#[tokio::test]
async fn a_second_start_with_another_port_starts_its_own_instance() {
    let env = Env::new("other-port");
    let first = env.start(&["--server", NO_BACKEND]).await;
    let free = free_port();
    assert_ne!(free, first.port);

    let second = env.start_on(free, &["--server", NO_BACKEND]).await;
    assert_eq!(second.port, free);
    assert_ne!(second.pid(), first.pid());
}

#[tokio::test]
async fn a_second_start_recognises_a_non_loopback_instance_and_keeps_its_host_in_the_url() {
    let Some(lan_ip) = std::net::UdpSocket::bind(("0.0.0.0", 0))
        .ok()
        .and_then(|s| {
            s.connect(("192.0.2.1", 9)).ok()?;
            let ip = s.local_addr().ok()?.ip();
            (!ip.is_unspecified() && !ip.is_loopback()).then_some(ip.to_string())
        })
    else {
        return;
    };
    let env = Env::new("lan-second");
    let first = env
        .start(&["--host", &lan_ip, "--server", NO_BACKEND])
        .await;
    let port = first.port.to_string();

    let second = env.run(&["--no-open", "--server", NO_BACKEND]);
    assert!(second.status.success(), "{second:?}");
    let out = stdout_of(&second);
    assert!(
        out.contains(&format!("already running on port {port}")),
        "{out}"
    );
    assert!(out.contains(&format!("://{lan_ip}:{port}/")), "{out}");
    let records = std::fs::read_dir(env.state_dir().join("web/instances"))
        .unwrap()
        .count();
    assert_eq!(records, 1, "no second instance was started");

    let other = env.run(&[
        "--no-open",
        "--port",
        &port,
        "--key",
        "a different key of enough length",
    ]);
    assert!(!other.status.success());
    let err = String::from_utf8_lossy(&other.stderr);
    assert!(
        err.contains(&format!(
            "a ref-web with a different key is running on port {port} (pid {})",
            first.pid()
        )),
        "{err}"
    );
}
