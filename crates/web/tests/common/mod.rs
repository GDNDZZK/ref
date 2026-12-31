//! Test harness: a ref-web process in a private state directory, HTTP and WebSocket clients
//! that behave like a browser (Origin, the key handshake), a fake upstream and a real
//! ref-server.

// Each test file uses a different part of this module.
#![allow(dead_code)]

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};
use std::time::Duration;

use futures_util::{SinkExt as _, StreamExt as _};
use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::Instant;
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, WebSocketConfig};

/// The page's half of the channel is the code ref-web uses, from the same file.
#[path = "../../src/channel.rs"]
pub mod channel;
#[path = "../../src/tls_pin.rs"]
pub mod tls_pin;

use channel::{Kind, NONCE_LEN, Nonce, Opener, Root, Sealer};

#[derive(Debug)]
pub enum TestStream {
    Plain(TcpStream),
    Tls(Box<tokio_rustls::client::TlsStream<TcpStream>>),
}

impl AsyncRead for TestStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            TestStream::Plain(s) => Pin::new(s).poll_read(cx, buf),
            TestStream::Tls(s) => Pin::new(s.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for TestStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            TestStream::Plain(s) => Pin::new(s).poll_write(cx, buf),
            TestStream::Tls(s) => Pin::new(s.as_mut()).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            TestStream::Plain(s) => Pin::new(s).poll_flush(cx),
            TestStream::Tls(s) => Pin::new(s.as_mut()).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            TestStream::Plain(s) => Pin::new(s).poll_shutdown(cx),
            TestStream::Tls(s) => Pin::new(s.as_mut()).poll_shutdown(cx),
        }
    }
}

pub type Ws = tokio_tungstenite::WebSocketStream<TestStream>;
const START_TIMEOUT: Duration = Duration::from_secs(15);
/// The loopback address the tests listen on and connect to.
pub const LOOPBACK: &str = "127.0.0.1";
pub const STEP_TIMEOUT: Duration = Duration::from_secs(10);
/// Poll intervals: for conditions that turn true quickly, and for a process that starts up.
pub const POLL_FAST: Duration = Duration::from_millis(20);
const POLL_SLOW: Duration = Duration::from_millis(50);
/// Sent by the fake upstream: close the connection with `FAKE_CLOSE_CODE` / `FAKE_CLOSE_REASON`.
pub const FAKE_CLOSE_TRIGGER: &str = "close-me";
pub const FAKE_CLOSE_CODE: u16 = 4001;
pub const FAKE_CLOSE_REASON: &str = "bye";

static COUNTER: AtomicU32 = AtomicU32::new(0);

pub fn temp_dir(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let base = std::env::temp_dir();
    #[cfg(windows)]
    let base = dunce::canonicalize(base).expect("long TEMP path");
    let dir = base.join(format!("ref-web-{tag}-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

pub fn free_port() -> u16 {
    std::net::TcpListener::bind((LOOPBACK, 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// Private state and data directories for ref-web (and a real ref-server).
pub struct Env {
    pub dir: PathBuf,
    startup: Option<StartupProbe>,
}

impl Drop for Env {
    fn drop(&mut self) {
        // An unfinished startup case may still have a detached backend. Leave its
        // private root for the supervisor rather than erase evidence or race it.
        if self.startup.is_none() {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

impl Env {
    pub fn new(tag: &str) -> Env {
        Env {
            dir: temp_dir(tag),
            startup: None,
        }
    }

    pub fn state_dir(&self) -> PathBuf {
        self.dir.join("state")
    }

    /// `TMPDIR` of the processes we start: a mock backend creates its directory here.
    pub fn tmp_dir(&self) -> PathBuf {
        self.dir.join("tmp")
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ref-web"));
        command.args(args);
        if self.startup.is_some() {
            self.scope_startup(&mut command, false);
        } else {
            fs::create_dir_all(self.tmp_dir()).unwrap();
            command
                .env("TMPDIR", self.tmp_dir())
                .env("REF_STATE_DIR", self.state_dir())
                .env("REF_DATA_DIR", self.dir.join("data"));
        }
        command
    }

    /// Runs ref-web to completion (for the "already running" and "port in use" cases).
    pub fn run(&self, args: &[&str]) -> std::process::Output {
        let log_id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let stdout_path = self.dir.join(format!("run-stdout-{log_id}.log"));
        let stderr_path = self.dir.join(format!("run-stderr-{log_id}.log"));
        let mut child = self
            .command(args)
            .stdout(Stdio::from(std::fs::File::create(&stdout_path).unwrap()))
            .stderr(Stdio::from(std::fs::File::create(&stderr_path).unwrap()))
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + START_TIMEOUT;
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                if self.startup.is_some() {
                    assert!(std::time::Instant::now() < deadline, "S13");
                }
                break status;
            }
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                let out = std::fs::read_to_string(&stdout_path).unwrap_or_default();
                let err = std::fs::read_to_string(&stderr_path).unwrap_or_default();
                panic!(
                    "ref-web {args:?} did not exit within {START_TIMEOUT:?}\nstdout: {out}\nstderr: {err}"
                );
            }
            std::thread::sleep(POLL_SLOW);
        };
        std::process::Output {
            status,
            stdout: std::fs::read(&stdout_path).unwrap_or_default(),
            stderr: std::fs::read(&stderr_path).unwrap_or_default(),
        }
    }

    /// Starts ref-web in the background (it picks its own port) and waits until it listens.
    pub async fn start(&self, args: &[&str]) -> Web {
        self.start_with_port(None, args).await
    }

    /// Like `start`, on a given port.
    pub async fn start_on(&self, port: u16, args: &[&str]) -> Web {
        self.start_with_port(Some(port), args).await
    }

    async fn start_with_port(&self, port: Option<u16>, args: &[&str]) -> Web {
        match self.try_start(port, args).await {
            Ok(web) => web,
            Err(EarlyExit {
                status,
                stdout,
                stderr,
            }) => panic!("ref-web exited early: {status}\nstdout: {stdout}\nstderr: {stderr}"),
        }
    }

    /// Starts a managed child without waiting for discovery, a record or a login key.
    pub(crate) fn spawn_unready(&self, port: Option<u16>, args: &[&str]) -> Web {
        let mut all = vec!["--no-open".to_string()];
        if let Some(port) = port {
            all.extend(["--port".to_string(), port.to_string()]);
        }
        all.extend(args.iter().map(|a| a.to_string()));
        let all: Vec<&str> = all.iter().map(String::as_str).collect();
        let log_id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let stdout_path = self.dir.join(format!("stdout-{log_id}.log"));
        let stderr_path = self.dir.join(format!("stderr-{log_id}.log"));
        let child = self
            .command(&all)
            .stdout(Stdio::from(std::fs::File::create(&stdout_path).unwrap()))
            .stderr(Stdio::from(std::fs::File::create(&stderr_path).unwrap()))
            .spawn()
            .unwrap();
        Web {
            child,
            host: LOOPBACK.to_string(),
            port: 0,
            tls: false,
            key: String::new(),
            state_dir: self.state_dir(),
            stdout_path,
            stderr_path,
            http: reqwest::Client::builder()
                .no_proxy()
                .danger_accept_invalid_certs(true)
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
        }
    }

    /// `Err` holds the exit status and captured logs of a ref-web that stopped before it listened.
    async fn try_start(&self, port: Option<u16>, args: &[&str]) -> Result<Web, EarlyExit> {
        let mut web = self.spawn_unready(port, args);
        let (port, host, tls) = web
            .wait_for_record(&self.state_dir())
            .await
            .map_err(|status| EarlyExit {
                status,
                stdout: web.stdout(),
                stderr: web.stderr(),
            })?;
        web.port = port;
        web.tls = tls;
        web.host = match host.as_str() {
            "0.0.0.0" => LOOPBACK.to_string(),
            "::" => "::1".to_string(),
            _ => host,
        };
        web.wait_until_listening()
            .await
            .map_err(|status| EarlyExit {
                status,
                stdout: web.stdout(),
                stderr: web.stderr(),
            })?;
        web.key = match args.iter().position(|a| *a == "--key") {
            Some(i) => args[i + 1].to_string(),
            None => std::fs::read_to_string(self.state_dir().join("web/login-token")).unwrap(),
        };
        Ok(web)
    }
}

// Only the five tests that expect a normal (not --mock) server opt in.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum StartupRoute {
    Direct,
    DirectWithAuto,
    Auto,
}

struct StartupProbe {
    route: StartupRoute,
    root: File,
    listener: std::net::TcpListener,
    server: OnceLock<(Vec<u8>, u64)>, // exact record and, for Auto, Linux start ticks
    web: OnceLock<Vec<u8>>,
    proved: bool,
}

// Never format errors from private files, commands or the wire.
pub(crate) fn startup_ok<T, E>(result: Result<T, E>, stage: &'static str) -> T {
    result.unwrap_or_else(|_| panic!("{stage}"))
}

pub(crate) async fn startup_step<T>(until: Instant, step: impl Future<Output = T>) -> T {
    let value = startup_ok(tokio::time::timeout_at(until, step).await, "S01");
    assert!(Instant::now() < until, "S02");
    value
}

// Include the stop signal (if any) and reject even a successful poll observed too late.
pub(crate) async fn startup_exit(step: impl Future<Output = ()>) {
    let until = Instant::now() + STEP_TIMEOUT;
    startup_step(until, step).await;
}

impl Env {
    pub(crate) async fn for_startup(tag: &str, route: StartupRoute) -> Self {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("ref-web-{tag}-{}-{n}", std::process::id()));
        assert!(dir.is_absolute(), "S03");
        let mut builder = fs::DirBuilder::new();
        builder.recursive(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            builder.mode(0o700);
        }
        startup_ok(builder.create(&dir), "S04"); // exclusive; never adopt an old root
        let root = open_private(&dir, true);
        for name in ["work", "config", "tmp"] {
            startup_ok(builder.create(dir.join(name)), "S05");
        }
        let listener = startup_ok(TcpListener::bind((LOOPBACK, 0)).await, "S06");
        Self {
            dir,
            startup: Some(StartupProbe {
                route,
                root,
                listener: startup_ok(listener.into_std(), "S07"),
                server: OnceLock::new(),
                web: OnceLock::new(),
                proved: false,
            }),
        }
    }

    fn probe(&self) -> &StartupProbe {
        let probe = self.startup.as_ref().expect("S08");
        let current = open_private(&self.dir, true);
        assert!(file_id(&probe.root) == file_id(&current), "S09");
        probe
    }

    pub(crate) fn startup_cwd(&self) -> String {
        self.dir
            .join("work")
            .into_os_string()
            .into_string()
            .unwrap_or_else(|_| panic!("S10"))
    }

    pub(crate) fn scope_startup(&self, cmd: &mut Command, direct: bool) {
        let probe = self.probe();
        assert!(!direct || probe.route != StartupRoute::Auto, "S11");
        for name in ["work", "config", "tmp"] {
            open_private(&self.dir.join(name), true);
        }
        cmd.current_dir(self.dir.join("work"))
            .env("XDG_CONFIG_HOME", self.dir.join("config"))
            .env("TMPDIR", self.tmp_dir())
            .env("TEMP", self.tmp_dir())
            .env("TMP", self.tmp_dir())
            .env("REF_STATE_DIR", self.state_dir())
            .env("REF_DATA_DIR", self.dir.join("data"))
            .env_remove("REF_OBSERVER_TOKEN")
            .env_remove("REF_CONFIG")
            .env_remove("OPENCODE_CONFIG")
            .env_remove("OPENCODE_CONFIG_DIR")
            .env_remove("REF_UPDATE_API_BASE");
        // Auto children inherit this command. Cover even an erroneous second
        // spawn on the DirectWithAuto path, but never count it as a success.
        if direct || probe.route != StartupRoute::Direct {
            let addr = probe.addr();
            cmd.env("REF_UPDATE_API_BASE", format!("http://{addr}"));
        }
    }
}

impl StartupProbe {
    fn addr(&self) -> std::net::SocketAddr {
        let addr = startup_ok(self.listener.local_addr(), "H01");
        assert!(
            addr.ip() == std::net::Ipv4Addr::LOCALHOST && addr.port() != 0,
            "H02"
        );
        addr
    }

    fn no_pending(&self) {
        assert!(
            matches!(self.listener.accept(), Err(e) if e.kind() == io::ErrorKind::WouldBlock),
            "H03"
        );
    }

    async fn hold_index(&self) -> TcpStream {
        // Keep the original nonblocking listener through process retirement.
        let copy = startup_ok(self.listener.try_clone(), "H04");
        let listener = startup_ok(TcpListener::from_std(copy), "H05");
        let (mut stream, peer) = startup_ok(listener.accept().await, "H06");
        let addr = self.addr();
        assert!(peer.ip() == addr.ip() && peer.port() != 0, "H07");
        assert!(startup_ok(stream.local_addr(), "H08") == addr, "H09");

        let mut head = [0; 8192];
        let mut len = 0;
        loop {
            assert!(len < head.len(), "H26");
            let read = startup_ok(stream.read(&mut head[len..]).await, "H10");
            assert!(read != 0, "H11");
            len += read;
            if head[..len].windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        let text = startup_ok(std::str::from_utf8(&head[..len]), "H12");
        let mut lines = text.strip_suffix("\r\n\r\n").expect("H13").split("\r\n");
        assert!(lines.next() == Some("GET /index.json HTTP/1.1"), "H14");
        let mut names = std::collections::HashSet::new();
        for line in lines {
            let (name, value) = line.split_once(':').expect("H15");
            assert!(value.bytes().all(|b| (32..=126).contains(&b)), "H16");
            let name = name.to_ascii_lowercase();
            let value = value.trim();
            match name.as_str() {
                "host" => assert!(value == addr.to_string(), "H17"),
                "content-length" => assert!(value == "0", "H18"),
                "accept" | "accept-encoding" | "user-agent" => {}
                _ => panic!("H19"), // includes folded, conditional, proxy and credential fields
            }
            assert!(names.insert(name), "H20");
        }
        assert!(names.contains("host"), "H21");
        stream
    }
}

pub(crate) enum StatusPeer<'a> {
    Direct(&'a mut ref_client::Ws),
    Tab(&'a mut Channel),
}

impl StatusPeer<'_> {
    pub(crate) async fn request(&mut self, id: u64, req: ref_proto::Request) -> serde_json::Value {
        use ref_proto::{ClientFrame, ServerFrame};

        let frame = ClientFrame { id: Some(id), req };
        let text = startup_ok(serde_json::to_string(&frame), "W01");
        let sent = match self {
            Self::Direct(ws) => ws.send(Message::text(text)).await,
            Self::Tab(tab) => {
                let wire = tab.seal(Kind::Text, text.as_bytes());
                tab.ws.send(Message::Binary(wire.into())).await
            }
        };
        startup_ok(sent, "W02");
        loop {
            let text = match self {
                Self::Direct(ws) => match ws.next().await {
                    Some(Ok(Message::Text(t))) => t.to_string(),
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                    _ => panic!("W03"),
                },
                Self::Tab(tab) => match tab.next_event().await {
                    Event::Text(t) => t,
                    _ => panic!("W04"),
                },
            };
            assert!(text.len() <= 1024 * 1024, "W05");
            match startup_ok(serde_json::from_str::<ServerFrame>(&text), "W06") {
                ServerFrame::Response {
                    id: got,
                    ok: true,
                    error: None,
                    code: None,
                    result,
                } if got == id => return result,
                ServerFrame::Sessions { .. } | ServerFrame::UpdateStatus { .. } => {}
                _ => panic!("W07"),
            }
        }
    }
}

fn checked_status(result: &serde_json::Value) -> ref_proto::UpdateStatusInfo {
    let status = result.get("status").expect("W08");
    for field in ["checked_at", "latest_tag", "latest_version", "latest_url"] {
        assert!(status.get(field).is_some(), "W09");
    }
    let info: ref_proto::UpdateStatusInfo =
        startup_ok(serde_json::from_value(status.clone()), "W10");
    assert!(
        info.latest_tag.is_none()
            && info.latest_version.is_none()
            && info.latest_url.is_none()
            && !info.has_update
            && info.downloaded_bytes == 0,
        "W11"
    );
    info
}

impl Env {
    pub(crate) async fn prove_startup(
        &mut self,
        mut peer: StatusPeer<'_>,
        first_id: u64,
        until: Instant,
    ) {
        use ref_proto::Request::GetUpdateStatus;

        let probe = self.probe();
        assert!(!probe.proved && probe.server.get().is_some(), "W12");
        startup_step(until, async {
            let mut stream = probe.hold_index().await;
            let mut id = first_id;
            let before = peer.request(id, GetUpdateStatus).await;
            assert!(checked_status(&before).checked_at.is_none(), "W13");
            probe.no_pending();
            let reply = b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            startup_ok(stream.write_all(reply).await, "H22");
            startup_ok(stream.shutdown().await, "H23");
            // Even a body or pipelined request in a later TCP segment is an error.
            assert!(startup_ok(stream.read(&mut [0]).await, "H24") == 0, "H25");
            drop(stream);

            loop {
                id = id.checked_add(1).expect("W14");
                let after = peer.request(id, GetUpdateStatus).await;
                if let Some(checked) = checked_status(&after).checked_at {
                    assert!(checked > 0, "W15");
                    break;
                }
                tokio::time::sleep(POLL_FAST).await;
            }
            // A duplicate of the final status must not precede this same-connection RPC reply.
            let fence = id.checked_add(1).expect("W14");
            let result = peer.request(fence, ref_proto::Request::Ping).await;
            assert!(result == serde_json::json!({}), "W20");
            probe.no_pending();
        })
        .await;
        self.startup.as_mut().expect("W16").proved = true;
    }
}

fn open_private(path: &Path, directory: bool) -> File {
    let meta = startup_ok(path.symlink_metadata(), "F01");
    assert!(
        if directory {
            meta.is_dir()
        } else {
            meta.is_file()
        },
        "F02"
    );
    let mut options = File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        // Open directories and inspect reparse points rather than following them.
        options.custom_flags(0x02000000 | 0x00200000);
    }
    let file = startup_ok(options.open(path), "F03");
    let _ = file_id(&file);
    file
}

#[cfg(unix)]
fn file_id(file: &File) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt as _;
    let meta = startup_ok(file.metadata(), "F04");
    assert!(
        meta.is_dir() || (meta.is_file() && meta.nlink() == 1),
        "F05"
    );
    (meta.dev(), meta.ino())
}

#[cfg(windows)]
fn file_id(file: &File) -> (u64, u64) {
    use std::os::windows::io::{AsRawHandle as _, RawHandle};

    // Stable std MetadataExt doesn't expose the file index or link count.
    #[repr(C)]
    #[derive(Default)]
    struct FileInfo {
        attributes: u32,
        times: [u32; 6],
        volume: u32,
        size: [u32; 2],
        links: u32,
        index_high: u32,
        index_low: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandle(handle: RawHandle, info: *mut FileInfo) -> i32;
    }
    let mut info = FileInfo::default();
    // SAFETY: the borrowed handle is live and info has the Win32
    // BY_HANDLE_FILE_INFORMATION layout (13 DWORDs, including three FILETIMEs).
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
    let index = (u64::from(info.index_high) << 32) | u64::from(info.index_low);
    assert!(
        ok != 0 && info.attributes & 0x400 == 0 && info.links == 1,
        "F06"
    );
    assert!(info.volume != 0 && index != 0, "F21");
    (info.volume.into(), index)
}

#[cfg(target_os = "linux")]
fn auto_birth(web: u32, info: &ref_proto::InstanceInfo) -> u64 {
    use std::os::unix::fs::MetadataExt as _;

    let proc = PathBuf::from(format!("/proc/{}", info.pid));
    let stat = startup_ok(fs::read_to_string(proc.join("stat")), "P01");
    // comm can contain spaces and parentheses. Field 3 is state, 4 ppid, 22 starttime.
    let mut fields = stat.rsplit_once(')').expect("P02").1.split_whitespace();
    assert!(
        !matches!(fields.next(), None | Some("Z" | "X" | "x")),
        "P03"
    );
    assert!(fields.next() == Some(web.to_string().as_str()), "P04");
    let birth = startup_ok(fields.nth(17).expect("P05").parse(), "P06");
    let sibling = Path::new(env!("CARGO_BIN_EXE_ref-web")).with_file_name("ref-server");
    let exe = startup_ok(fs::metadata(proc.join("exe")), "P07");
    let expected = startup_ok(fs::metadata(sibling), "P08");
    assert!(
        (exe.dev(), exe.ino()) == (expected.dev(), expected.ino()),
        "P09"
    );
    let argv = startup_ok(fs::read(proc.join("cmdline")), "P10");
    let args = format!(
        "\0--port\0{}\0--idle-timeout\0{}\0",
        info.port, info.idle_timeout
    );
    assert!(argv.ends_with(args.as_bytes()), "P11");
    birth
}

#[cfg(target_os = "linux")]
fn check_children(web: u32, expected: Option<u32>) {
    // A worker thread, not necessarily the leader, may have spawned the backend.
    let mut children = Vec::new();
    for task in startup_ok(fs::read_dir(format!("/proc/{web}/task")), "P12") {
        let task = startup_ok(task, "P13").path();
        let ids = match fs::read_to_string(task.join("children")) {
            // Web's wait thread can disappear between listing tasks and opening children.
            Err(e)
                if e.kind() == io::ErrorKind::NotFound
                    && matches!(task.try_exists(), Ok(false)) =>
            {
                continue;
            }
            other => startup_ok(other, "P14"),
        };
        for id in ids.split_whitespace() {
            children.push(startup_ok(id.parse::<u32>(), "P15"));
        }
    }
    assert!(children.as_slice() == expected.as_slice(), "P16");
}

impl Env {
    // No flatten/filter_map here: an unreadable, malformed, stale or second record
    // must not look like a single live server (or an empty directory at shutdown).
    fn startup_record(&self, web: bool) -> Option<Vec<u8>> {
        let probe = self.probe();
        let mut dir = self.state_dir();
        open_private(&dir, true);
        if web {
            dir.push("web");
            open_private(&dir, true);
        }
        dir.push("instances");
        open_private(&dir, true);
        let mut record = None;
        let mut saw_lock = false;
        for entry in startup_ok(fs::read_dir(dir), "F07") {
            let entry = startup_ok(entry, "F08");
            let mut file = open_private(&entry.path(), false);
            if !web && entry.file_name() == ".spawn.lock" {
                startup_ok(file.try_lock(), "F09");
                saw_lock = true;
                continue;
            }
            assert!(record.is_none(), "F10");
            let mut bytes = Vec::new();
            startup_ok(std::io::Read::read_to_end(&mut file, &mut bytes), "F11");
            let value: serde_json::Value = startup_ok(serde_json::from_slice(&bytes), "F12");
            let pid = value["pid"].as_u64().expect("F13");
            assert!(
                entry.file_name() == std::ffi::OsStr::new(&format!("{pid}.json")),
                "F14"
            );
            record = Some(bytes);
        }
        assert!(
            saw_lock == (!web && probe.route == StartupRoute::Auto),
            "F15"
        );
        record
    }

    pub(crate) fn startup_instance(
        &self,
        direct: Option<(u32, u16)>,
        web: Option<u32>,
        idle: i64,
    ) -> ref_proto::InstanceInfo {
        let probe = self.probe();
        let raw = self.startup_record(false).expect("P17");
        let info: ref_proto::InstanceInfo = startup_ok(serde_json::from_slice(&raw), "P18");
        let observer = info.observer_token.as_deref().expect("P19");
        assert!(
            ref_sys::pid_alive(info.pid)
                && info.version == ref_proto::APP_VERSION
                && info.started_at > 0
                && info.bind == LOOPBACK
                && info.port != 0
                && info.port != probe.addr().port()
                && info.idle_timeout == idle
                && !info.token.is_empty()
                && !observer.is_empty()
                && info.token != observer,
            "P20"
        );
        let birth = match (probe.route, direct, web) {
            (StartupRoute::Direct | StartupRoute::DirectWithAuto, Some(pair), None) => {
                assert!(pair == (info.pid, info.port), "P21");
                0
            }
            #[cfg(target_os = "linux")]
            (StartupRoute::Auto, None, Some(parent)) => auto_birth(parent, &info),
            _ => panic!("P22"),
        };
        let identity = (raw, birth);
        assert!(
            probe.server.get_or_init(|| identity.clone()) == &identity,
            "P23"
        );
        info
    }

    pub(crate) fn direct_instance(
        &self,
        child: &mut Child,
        port: u16,
        idle: i64,
    ) -> ref_proto::InstanceInfo {
        let info = self.startup_instance(Some((child.id(), port)), None, idle);
        assert!(startup_ok(child.try_wait(), "P24").is_none(), "P25");
        info
    }

    pub(crate) fn check_web(&self, web: &mut Web, child: Option<u32>) {
        let probe = self.probe();
        let raw = self.startup_record(true).expect("P26");
        let record: serde_json::Value = startup_ok(serde_json::from_slice(&raw), "P27");
        assert!(
            record["pid"] == web.pid() && record["port"] == web.port,
            "P28"
        );
        assert!(probe.web.get_or_init(|| raw.clone()) == &raw, "P29");
        assert!(startup_ok(web.child.try_wait(), "P30").is_none(), "P31");
        #[cfg(target_os = "linux")]
        check_children(web.pid(), child);
        #[cfg(not(target_os = "linux"))]
        assert!(child.is_none(), "P32");
        probe.no_pending();
    }

    pub(crate) fn check_cold(&self, web: &mut Web) {
        self.check_web(web, None);
        assert!(
            matches!(self.state_dir().join("instances").symlink_metadata(),
                Err(e) if e.kind() == io::ErrorKind::NotFound),
            "P33"
        );
    }

    pub(crate) fn check_backend_retired(&self) {
        assert!(self.startup_record(false).is_none(), "P38");
    }

    pub(crate) fn finish_startup(mut self) {
        let probe = self.probe();
        assert!(probe.proved, "F16");
        let (server, _) = probe.server.get().expect("F17");
        let web = probe.web.get().expect("F18");
        // Windows Child::kill is TerminateProcess, so only the exact stale
        // records we verified while both processes were alive may remain.
        for (is_web, original) in [(false, server), (true, web)] {
            let record = self.startup_record(is_web);
            assert!(record.as_ref() == cfg!(windows).then_some(original), "F19");
        }
        probe.no_pending();
        let dir = self.dir.clone();
        drop(self.startup.take());
        drop(self);
        assert!(
            matches!(dir.symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound),
            "F20"
        );
    }
}

pub(crate) fn match_hello(result: &serde_json::Value, info: &ref_proto::InstanceInfo) {
    assert!(
        result["protocol"] == 8 && result["protocol"] == ref_proto::PROTOCOL_VERSION,
        "W17"
    );
    assert!(
        result.get("readonly").is_none() && result["server_version"] == info.version,
        "W18"
    );
    let public = serde_json::json!({
        "pid": info.pid, "port": info.port, "bind": info.bind, "allow_hosts": info.allow_hosts,
        "idle_timeout": info.idle_timeout, "started_at": info.started_at, "version": info.version,
    });
    assert!(result["instance"] == public, "W19");
}

pub(crate) async fn wait_direct(child: &mut Child) {
    let status = poll_until("P34", STEP_TIMEOUT, POLL_FAST, async || {
        startup_ok(child.try_wait(), "P35")
    })
    .await;
    #[cfg(unix)]
    assert!(status.success(), "P36");
    #[cfg(windows)]
    assert!(status.code() == Some(1), "P37");
}

struct EarlyExit {
    status: std::process::ExitStatus,
    stdout: String,
    stderr: String,
}

pub struct Web {
    child: Child,
    pub host: String,
    pub port: u16,
    pub tls: bool,
    /// The key the page signs in with: `--key`, or the login token.
    pub key: String,
    state_dir: PathBuf,
    stdout_path: PathBuf,
    stderr_path: PathBuf,
    pub http: reqwest::Client,
}
impl Drop for Web {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Web {
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Waits for the process to exit by itself.
    pub async fn wait_exit(&mut self) -> std::process::ExitStatus {
        poll_until("ref-web to exit", STEP_TIMEOUT, POLL_FAST, async || {
            self.child.try_wait().unwrap()
        })
        .await
    }

    /// SIGKILL: no chance to clean up.
    pub fn kill_hard(&mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }

    // Leave exit observation to wait_exit within the same startup_exit deadline.
    #[cfg(windows)]
    pub(crate) fn kill_startup(&mut self) {
        startup_ok(self.child.kill(), "P39");
    }

    pub fn cert_path(&self) -> PathBuf {
        self.state_dir.join("web/tls/cert.pem")
    }

    pub fn stdout(&self) -> String {
        std::fs::read_to_string(&self.stdout_path).unwrap_or_default()
    }

    pub fn stderr(&self) -> String {
        std::fs::read_to_string(&self.stderr_path).unwrap_or_default()
    }

    /// The port, host and TLS flag ref-web chose, from its instance record (written once it has bound).
    async fn wait_for_record(
        &mut self,
        state_dir: &std::path::Path,
    ) -> Result<(u16, String, bool), std::process::ExitStatus> {
        let record = state_dir.join(format!("web/instances/{}.json", self.child.id()));
        poll_until(
            "ref-web to record its port",
            START_TIMEOUT,
            POLL_SLOW,
            async || {
                if let Some(status) = self.child.try_wait().unwrap() {
                    return Some(Err(status));
                }
                let text = std::fs::read_to_string(&record).ok()?;
                let record: serde_json::Value = serde_json::from_str(&text).ok()?;
                let port = record["port"].as_u64()? as u16;
                let host = record["host"].as_str()?.to_string();
                let tls = record["tls"].as_bool().unwrap_or(false);
                Some(Ok((port, host, tls)))
            },
        )
        .await
    }

    async fn wait_until_listening(&mut self) -> Result<(), std::process::ExitStatus> {
        poll_until("ref-web to start", START_TIMEOUT, POLL_SLOW, async || {
            if let Some(status) = self.child.try_wait().unwrap() {
                return Some(Err(status));
            }
            tokio::net::TcpStream::connect((self.host.as_str(), self.port))
                .await
                .is_ok()
                .then_some(Ok(()))
        })
        .await
    }

    pub fn url(&self, path: &str) -> String {
        let scheme = if self.tls { "https" } else { "http" };
        format!("{scheme}://{LOOPBACK}:{}{path}", self.port)
    }

    pub fn origin(&self) -> String {
        let scheme = if self.tls { "https" } else { "http" };
        format!("{scheme}://{LOOPBACK}:{}", self.port)
    }

    pub async fn get(&self, path: &str) -> reqwest::Response {
        self.http.get(self.url(path)).send().await.unwrap()
    }

    /// WebSocket handshake with the given headers (`None` = leave out / keep the default).
    pub async fn try_ws(
        &self,
        origin: Option<String>,
        host: Option<&str>,
    ) -> Result<Ws, tokio_tungstenite::tungstenite::Error> {
        self.try_ws_with_config(origin, host, None).await
    }

    pub async fn try_ws_with_config(
        &self,
        origin: Option<String>,
        host: Option<&str>,
        config: Option<WebSocketConfig>,
    ) -> Result<Ws, tokio_tungstenite::tungstenite::Error> {
        let scheme = if self.tls { "wss" } else { "ws" };
        let mut request = format!("{scheme}://{LOOPBACK}:{}/ws", self.port)
            .into_client_request()
            .unwrap();
        let headers = request.headers_mut();
        if let Some(origin) = origin {
            headers.insert("origin", HeaderValue::from_str(&origin).unwrap());
        }
        if let Some(host) = host {
            headers.insert("host", HeaderValue::from_str(host).unwrap());
        }
        let tcp = TcpStream::connect((LOOPBACK, self.port)).await?;
        let stream = if self.tls {
            let cert_der = tls_pin::load_cert_der(&self.cert_path()).map_err(io::Error::other)?;
            let connector = TlsConnector::from(Arc::new(tls_pin::pinned_client_config(cert_der)));
            let server_name = ServerName::try_from("localhost").unwrap();
            let tls = connector.connect(server_name, tcp).await?;
            TestStream::Tls(Box::new(tls))
        } else {
            TestStream::Plain(tcp)
        };
        tokio_tungstenite::client_async_with_config(request, stream, config)
            .await
            .map(|(ws, _)| ws)
    }
    /// A WebSocket as the page opens it (same-origin Origin), before any handshake.
    pub async fn ws(&self) -> Ws {
        self.try_ws(Some(self.origin()), None).await.unwrap()
    }

    /// A tab that has signed in with the key.
    pub async fn channel(&self) -> Channel {
        match Channel::sign_in(self.ws().await, &self.key).await {
            Ok(channel) => channel,
            Err(close) => panic!("the key was refused: {close:?}"),
        }
    }
}

/// What a tab receives.
#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    Text(String),
    Binary(Vec<u8>),
    /// Close code and reason (1006 and nothing when the socket ended without a frame).
    Close(u16, String),
}

/// A tab as the page is: it did the key handshake and seals what it sends.
pub struct Channel {
    pub ws: Ws,
    sealer: Sealer,
    opener: Opener,
    /// Sealed frame 0: version, cwd, mock, cli_server, channel_control.
    pub info: serde_json::Value,
    /// Detailed upstream connection error from `upstream_error`, if any.
    pub upstream_error: Option<String>,
}

/// Close code and reason.
pub type Closed = (u16, String);

impl Channel {
    /// Reads hello, proves key, and receives frame 0 (before `connect_upstream`).
    pub async fn sign_in_only(mut ws: Ws, key: &str) -> Result<Channel, Closed> {
        let (root, sn, cn) = Self::start_handshake(&mut ws, key).await;
        let mac = root.auth_mac(&sn, &cn);
        ws.send(Message::text(channel::auth_json(&cn, &mac)))
            .await
            .unwrap();
        let (sealer, opener) = root.client_channel(&sn, &cn);
        let mut channel = Channel {
            ws,
            sealer,
            opener,
            info: serde_json::Value::Null,
            upstream_error: None,
        };
        match channel.next_event().await {
            Event::Text(frame_zero) => {
                channel.info = serde_json::from_str(&frame_zero).unwrap();
                Ok(channel)
            }
            Event::Close(code, reason) => Err((code, reason)),
            other => panic!("frame 0 should be text, got {other:?}"),
        }
    }

    /// Sends the sealed `connect_upstream` control frame and awaits `upstream_ready`.
    pub async fn connect_upstream(
        &mut self,
        mode: &str,
        url: Option<&str>,
        token: Option<&str>,
    ) -> Result<(), Closed> {
        let mut payload = serde_json::json!({ "op": "connect_upstream", "mode": mode });
        if let Some(url) = url {
            payload["url"] = serde_json::Value::String(url.to_string());
        }
        if let Some(token) = token {
            payload["token"] = serde_json::Value::String(token.to_string());
        }
        let bytes = serde_json::to_vec(&payload).unwrap();
        self.send_binary(&bytes).await;
        match self.next_event().await {
            Event::Binary(data) => {
                let msg: serde_json::Value = serde_json::from_slice(&data).unwrap();
                match msg["op"].as_str() {
                    Some("upstream_ready") => Ok(()),
                    Some("upstream_error") => {
                        self.upstream_error = msg["error"].as_str().map(str::to_string);
                        Err(self.next_close().await)
                    }
                    other => panic!("unexpected control response op: {other:?}"),
                }
            }
            Event::Close(code, reason) => Err((code, reason)),
            other => panic!("expected binary control response or close, got {other:?}"),
        }
    }

    /// Reads the hello, answers it, and connects to the CLI default upstream.
    pub async fn sign_in(ws: Ws, key: &str) -> Result<Channel, Closed> {
        let mut channel = Self::sign_in_only(ws, key).await?;
        channel.connect_upstream("cli_default", None, None).await?;
        Ok(channel)
    }
    /// Reads the hello; returns the root for `key` and both nonces (the client's is fixed).
    pub async fn start_handshake(ws: &mut Ws, key: &str) -> (Root, Nonce, Nonce) {
        let hello = next_text(ws).await;
        let (salt, sn) = channel::parse_hello(&hello).expect("a hello message");
        let root = Root::derive(key.as_bytes(), &salt);
        (root, sn, [0x5a; NONCE_LEN])
    }

    pub async fn send_text(&mut self, text: &str) {
        self.send_sealed(Kind::Text, text.as_bytes()).await;
    }

    pub async fn send_binary(&mut self, data: &[u8]) {
        self.send_sealed(Kind::Binary, data).await;
    }

    async fn send_sealed(&mut self, kind: Kind, data: &[u8]) {
        let wire = self.seal(kind, data);
        self.send_wire(wire).await;
    }

    /// Seals the next frame without sending it (to tamper with it, repeat it or reorder it).
    pub fn seal(&mut self, kind: Kind, data: &[u8]) -> Vec<u8> {
        self.sealer.seal(kind, data)
    }

    pub async fn send_wire(&mut self, wire: Vec<u8>) {
        let _ = self.ws.send(Message::Binary(wire.into())).await;
    }

    /// The next data frame, opened, or the close.
    pub async fn next_event(&mut self) -> Event {
        loop {
            let message = match tokio::time::timeout(STEP_TIMEOUT, self.ws.next()).await {
                Err(_) => panic!("timed out waiting for a frame"),
                Ok(None | Some(Err(_))) => return Event::Close(1006, String::new()),
                Ok(Some(Ok(message))) => message,
            };
            match message {
                Message::Binary(wire) => {
                    let (kind, plain) = self.opener.open(&wire).expect("a frame that opens");
                    return match kind {
                        Kind::Text => Event::Text(String::from_utf8(plain).unwrap()),
                        Kind::Binary => Event::Binary(plain),
                    };
                }
                Message::Close(frame) => {
                    return match frame {
                        Some(frame) => {
                            Event::Close(u16::from(frame.code), frame.reason.to_string())
                        }
                        None => Event::Close(1005, String::new()),
                    };
                }
                Message::Ping(_) | Message::Pong(_) => {}
                other => panic!("unexpected plain message after the handshake: {other:?}"),
            }
        }
    }

    pub async fn next_text(&mut self) -> String {
        match self.next_event().await {
            Event::Text(text) => text,
            other => panic!("expected text, got {other:?}"),
        }
    }

    pub async fn next_close(&mut self) -> Closed {
        match self.next_event().await {
            Event::Close(code, reason) => (code, reason),
            other => panic!("expected a close, got {other:?}"),
        }
    }
}

pub async fn next_message(ws: &mut Ws) -> Message {
    tokio::time::timeout(STEP_TIMEOUT, ws.next())
        .await
        .expect("timed out waiting for a frame")
        .expect("socket ended")
        .expect("socket error")
}

pub async fn next_text(ws: &mut Ws) -> String {
    match next_message(ws).await {
        Message::Text(t) => t.to_string(),
        other => panic!("expected text, got {other:?}"),
    }
}

/// What the fake upstream saw and did.
pub struct FakeUpstream {
    pub port: u16,
    /// Query string of the handshake request (`token=…`).
    pub handshake_query: tokio::sync::watch::Receiver<Option<String>>,
}

/// A WebSocket server that echoes every text and binary frame unchanged, and closes the
/// connection when it gets `FAKE_CLOSE_TRIGGER`.
pub async fn fake_upstream() -> FakeUpstream {
    let listener = TcpListener::bind((LOOPBACK, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (query_tx, handshake_query) = tokio::sync::watch::channel(None);
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let query_tx = query_tx.clone();
            tokio::spawn(async move {
                // The callback signature (and its large error type) is fixed by tungstenite.
                #[allow(clippy::result_large_err)]
                let callback =
                    |request: &tokio_tungstenite::tungstenite::handshake::server::Request,
                     response| {
                        let query = request.uri().query().map(str::to_string);
                        query_tx.send(query).unwrap();
                        Ok(response)
                    };
                let mut ws = tokio_tungstenite::accept_hdr_async(stream, callback)
                    .await
                    .unwrap();
                while let Some(Ok(message)) = ws.next().await {
                    let reply = match message {
                        Message::Text(t) if t.as_str() == FAKE_CLOSE_TRIGGER => {
                            let close = CloseFrame {
                                code: CloseCode::from(FAKE_CLOSE_CODE),
                                reason: FAKE_CLOSE_REASON.into(),
                            };
                            ws.send(Message::Close(Some(close))).await.unwrap();
                            return;
                        }
                        Message::Text(_) | Message::Binary(_) => message,
                        _ => continue,
                    };
                    if ws.send(reply).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    FakeUpstream {
        port,
        handshake_query,
    }
}

/// A real ref-server in this process, requiring `token`.
pub async fn real_backend(env: &Env, token: &str) -> (ref_server::Running, u16) {
    let mut options = ref_server::HubOptions::new(env.dir.join("server-data"));
    options.home = None;
    options.config_loader = std::sync::Arc::new(|_| ref_config::Config::default());
    let (auth, _) = ref_server::ws::resolve_hosts(&[LOOPBACK.into()], token.into());
    let running = ref_server::start(options, LOOPBACK, 0, auth).await.unwrap();
    let port = running.addr.port();
    (running, port)
}

/// Fails with a hint unless `ref-server` sits next to `ref-web`, where ref-web looks for it.
/// `cargo test -p ref-web` does not build the binaries of other packages, and a test must not
/// run `cargo build` from inside cargo.
pub fn require_ref_server() {
    let web = PathBuf::from(env!("CARGO_BIN_EXE_ref-web"));
    let server = web.with_file_name(format!("ref-server{}", std::env::consts::EXE_SUFFIX));
    assert!(
        server.exists(),
        "{} is missing: run `cargo build -p ref-server` first, or `cargo test --workspace`",
        server.display()
    );
}

/// Direct children of `parent` (`pgrep -P`; the process tests are Linux-only).
#[cfg(target_os = "linux")]
pub fn child_pids(parent: u32) -> Vec<u32> {
    let output = Command::new("pgrep")
        .args(["-P", &parent.to_string()])
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|l| l.trim().parse().ok())
        .collect()
}

/// True once `pid` is gone or only a zombie waiting to be reaped (reads `/proc`).
#[cfg(target_os = "linux")]
pub fn process_gone(pid: u32) -> bool {
    if !ref_sys::pid_alive(pid) {
        return true;
    }
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    stat.rsplit(')')
        .next()
        .is_some_and(|rest| rest.trim_start().starts_with('Z'))
}

/// Polls `check` every `poll` until it returns `Some`; panics after `timeout`.
async fn poll_until<T>(
    what: &str,
    timeout: Duration,
    poll: Duration,
    mut check: impl AsyncFnMut() -> Option<T>,
) -> T {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if let Some(found) = check().await {
            return found;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(poll).await;
    }
}

pub async fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    poll_until(what, STEP_TIMEOUT, POLL_FAST, async || {
        condition().then_some(())
    })
    .await;
}
