use clap::Parser;
use ref_proto::InstanceInfo;
use ref_server::util::lock;
use ref_server::{HubOptions, instance, ops, ws};
use std::path::PathBuf;
use std::time::Duration;

#[cfg(windows)]
#[used]
#[unsafe(link_section = ".refver")]
static BUILD_STAMP: [u8; 176] = ref_win_install::build_stamp(
    ref_proto::APP_VERSION,
    ref_server::update::install::windows_target(),
);

/// How long to wait for sessions to be saved on shutdown.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(15);

/// How long to wait for runtime tasks to finish before the process exits.
const RUNTIME_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Parser, Debug)]
#[command(
    name = "ref-server",
    version = ref_proto::APP_VERSION,
    about = "Backend of the ref coding agent (WebSocket server)"
)]
struct Cli {
    /// Port to listen on (0 or absent: random free port in 10000..=65535).
    #[arg(long)]
    port: Option<u16>,
    /// Bind address (default 127.0.0.1, or 0.0.0.0 when a non-loopback host is allowed).
    #[arg(long)]
    host: Option<String>,
    /// Hosts allowed to connect (repeatable / comma separated; `*` = any).
    /// Default: 127.0.0.1, ::1, localhost.
    #[arg(long = "allow-host", value_delimiter = ',')]
    allow_host: Vec<String>,
    /// Seconds to keep running after the last frontend disconnects
    /// (0 = exit immediately, -1 = never). Only effective after the first connection.
    /// Default: -1 (with --mock: 0).
    #[arg(long, allow_negative_numbers = true)]
    idle_timeout: Option<i64>,
    /// Shared secret clients must present (default: random).
    #[arg(long)]
    token: Option<String>,
    /// Read-only observer secret (default: random; written to instance file).
    #[arg(
        long = "observer-token",
        env = "REF_OBSERVER_TOKEN",
        hide_env_values = true
    )]
    observer_token: Option<String>,
    /// Log file (default: <state_dir>/logs/server-<pid>.log).
    #[arg(long)]
    log: Option<PathBuf>,
    /// List running instances and their configuration.
    #[arg(long)]
    status: bool,
    /// With --status: print JSON.
    #[arg(long)]
    json: bool,
    /// Stop running instance(s) (all, or the one with PID).
    #[arg(long, value_name = "PID", num_args = 0..=1)]
    stop: Option<Option<u32>>,
    /// Run a self-contained mock backend with a scripted model, in a temporary directory that
    /// is deleted on exit. Prints one line `{"port":N,"token":"..."}`. Exits when the last
    /// client leaves (unless --idle-timeout says otherwise), and at once when stdin is closed
    /// (started with `&`, or with stdin from /dev/null): keep stdin open, e.g.
    /// `sleep 3600 | ref-server --mock`.
    #[arg(
        long,
        conflicts_with_all = ["status", "stop", "host", "allow_host", "token", "log"]
    )]
    mock: bool,
    /// Internal: apply a staged update plan and relaunch.
    #[arg(long, hide = true)]
    apply_update: Option<PathBuf>,
    /// Internal: one local update pipe suffix, never a handle or plan path.
    #[cfg(windows)]
    #[arg(long, hide = true)]
    apply_owned: Option<String>,
}

fn is_loopback(h: &str) -> bool {
    let h = ws::bare_host(h);
    h == ref_proto::LOCALHOST
        || h.parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

fn init_logging(path: &PathBuf) -> anyhow::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    let filter =
        tracing_subscriber::EnvFilter::try_from_env("REF_LOG").unwrap_or_else(|_| "info".into());
    tracing_subscriber::fmt()
        .with_writer(std::sync::Mutex::new(file))
        .with_ansi(false)
        .with_env_filter(filter)
        .init();
    Ok(())
}

fn main() {
    // Only the transaction-bound updater copy may bypass the shared run lock.
    // Dispatch it before ordinary parsing so even --version is guarded. Check
    // the exact argv, not clap conflicts (some options have environment defaults).
    #[cfg(windows)]
    let _run_guard = {
        std::hint::black_box(&BUILD_STAMP);
        let args = std::env::args_os().skip(1).collect::<Vec<_>>();
        if args.len() == 2 && args[0] == "--apply-owned" {
            let cli = Cli::parse();
            match ref_server::update::run_managed(cli.apply_owned.as_deref().unwrap_or_default()) {
                Ok(()) => std::process::exit(instance::EXIT_OK),
                Err(e) => {
                    eprintln!("ref-server --apply-owned: {e:#}");
                    std::process::exit(instance::EXIT_FAILURE);
                }
            }
        }
        match std::env::current_exe().and_then(|exe| ref_sys::install_gate::enter_product(&exe)) {
            Ok(guard) => guard,
            Err(e) => {
                eprintln!("ref-server: {e}");
                std::process::exit(instance::EXIT_FAILURE);
            }
        }
    };
    // ref-server is headless and never uses Qt; strip inherited GUI scale vars so
    // neither tool subprocesses nor update-relaunched frontends inherit stale scaling.
    // SAFETY: main() is still single-threaded before any runtime or worker thread starts.
    unsafe {
        std::env::remove_var("QT_SCALE_FACTOR");
        std::env::remove_var("REF_GUI_QT_SCALE_BASE");
    }
    let cli = Cli::parse();
    #[cfg(windows)]
    if cli.apply_owned.is_some() {
        eprintln!("ref-server: invalid --apply-owned invocation");
        std::process::exit(instance::EXIT_FAILURE);
    }
    if let Some(plan_path) = cli.apply_update {
        #[cfg(windows)]
        if _run_guard.is_some() {
            eprintln!("ref-server: cannot apply a portable update from an installed server");
            std::process::exit(instance::EXIT_FAILURE);
        }
        let code = match ref_server::update::run_apply_update(&plan_path) {
            Ok(()) => instance::EXIT_OK,
            Err(e) => {
                eprintln!("ref-server --apply-update: {e:#}");
                instance::EXIT_FAILURE
            }
        };
        std::process::exit(code);
    }
    #[cfg(unix)]
    if cli.status || cli.stop.is_some() {
        // Behave like a normal CLI when piped into `head` etc. (exit quietly on EPIPE).
        // SAFETY: setting a signal disposition before any threads are started.
        unsafe {
            libc::signal(libc::SIGPIPE, libc::SIG_DFL);
        }
    }
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("ref-server: cannot start runtime: {e}");
            std::process::exit(instance::EXIT_FAILURE);
        }
    };
    #[cfg(windows)]
    let expected = _run_guard.as_ref().map(|guard| guard.owner());
    let code = rt.block_on(async move {
        if cli.status {
            return instance::status(cli.json).await;
        }
        if let Some(pid) = cli.stop {
            return instance::stop(pid).await;
        }
        let result = if cli.mock {
            serve_mock(cli.port, cli.idle_timeout).await
        } else {
            serve(
                cli,
                #[cfg(windows)]
                expected,
            )
            .await
        };
        match result {
            Ok(()) => instance::EXIT_OK,
            Err(e) => {
                eprintln!("ref-server: {e:#}");
                tracing::error!("fatal: {e:#}");
                instance::EXIT_FAILURE
            }
        }
    });
    rt.shutdown_timeout(RUNTIME_SHUTDOWN_TIMEOUT);
    std::process::exit(code);
}

/// Hosts allowed to connect: `--allow-host`, or the loopback names.
fn allowed_hosts(cli: &Cli) -> Vec<String> {
    if cli.allow_host.is_empty() {
        return vec![
            ref_proto::LOOPBACK_V4.into(),
            ref_proto::LOOPBACK_V6.into(),
            ref_proto::LOCALHOST.into(),
        ];
    }
    cli.allow_host
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Address to bind: `--host`, else any address when a non-loopback host is allowed.
fn bind_address(cli: &Cli, allow: &[String]) -> String {
    match &cli.host {
        Some(h) => ws::bare_host(h).to_string(),
        None if allow.iter().any(|h| !is_loopback(h)) => ref_proto::ANY_V4.into(),
        None => ref_proto::LOOPBACK_V4.into(),
    }
}

/// `--port`, or a random free port when it is absent or 0.
fn pick_or_given_port(cli: &Cli, bind: &str) -> anyhow::Result<u16> {
    match cli.port {
        Some(p) if p != 0 => Ok(p),
        _ => instance::pick_port(bind).ok_or_else(|| anyhow::anyhow!("no free port found")),
    }
}

/// Generates a random 32-hex token distinct from `other`.
fn random_distinct_token(other: &str) -> String {
    loop {
        let candidate = ref_server::util::random_hex(32);
        if candidate != other {
            return candidate;
        }
    }
}

async fn serve(
    cli: Cli,
    #[cfg(windows)] expected: Option<&ref_win_install::Identity>,
) -> anyhow::Result<()> {
    #[cfg(windows)]
    ref_server::update::install::ensure_server_ready(expected)?;
    let pid = std::process::id();
    let log = match cli.log.clone() {
        Some(p) => p,
        None => ref_proto::state_dir()
            .map_err(anyhow::Error::msg)?
            .join("logs")
            .join(format!("server-{pid}.log")),
    };
    if let Err(e) = init_logging(&log) {
        eprintln!("ref-server: cannot open log file {}: {e}", log.display());
    }
    #[cfg(windows)]
    {
        ref_server::update::cleanup_stale_artifacts(expected)?;
        ref_server::update::install::ensure_server_ready(expected)?;
    }
    let allow = allowed_hosts(&cli);
    let bind = bind_address(&cli, &allow);
    let port = pick_or_given_port(&cli, &bind)?;
    let token = cli
        .token
        .clone()
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| ref_server::util::random_hex(32));
    let observer_token = match cli.observer_token.clone().filter(|t| !t.is_empty()) {
        Some(t) => {
            anyhow::ensure!(t != token, "--observer-token must differ from --token");
            t
        }
        None => random_distinct_token(&token),
    };
    let (auth, warnings) = ws::resolve_hosts(&allow, token.clone());
    let auth = auth.with_observer_token(Some(observer_token.clone()));
    for w in warnings {
        tracing::warn!("{w}");
        eprintln!("ref-server: warning: {w}");
    }
    let mut opts = HubOptions::new(ref_proto::data_dir().map_err(anyhow::Error::msg)?);
    opts.config_dir = ref_server::default_config_dir();
    let idle_timeout = cli.idle_timeout.unwrap_or(ref_proto::IDLE_NEVER);
    opts.idle_timeout = idle_timeout;
    opts.server_args = std::env::args().skip(1).collect();
    opts.server_cwd = std::env::current_dir().ok();
    opts.is_mock = false;
    opts.state_dir = ref_proto::state_dir().ok();
    #[cfg(not(windows))]
    ref_server::update::cleanup_stale_artifacts();
    let running = ref_server::start(opts, &bind, port, auth).await?;
    #[cfg(windows)]
    let managed = expected.is_some();
    #[cfg(not(windows))]
    let managed = false;
    if !managed {
        ref_server::update::restore_after_update(&running.hub).await;
        ref_server::last_open::start(&running.hub).await;
    }
    let info = InstanceInfo {
        pid,
        port: running.addr.port(),
        bind: bind.clone(),
        allow_hosts: allow.clone(),
        idle_timeout,
        started_at: ref_proto::now_ms(),
        version: ref_proto::APP_VERSION.to_string(),
        token,
        observer_token: Some(observer_token),
    };
    *lock(&running.hub.instance) = Some(info.clone());
    let dir = ref_proto::instances_dir().map_err(anyhow::Error::msg)?;
    let inst_file = instance::write_instance(&dir, &info)?;
    if managed {
        ref_server::update::restore_after_update(&running.hub).await;
        ref_server::last_open::start(&running.hub).await;
    }
    tracing::info!(port = info.port, %bind, idle_timeout, "ref-server listening");
    eprintln!(
        "ref-server listening on ws://{}:{} (pid {pid})",
        bind, info.port
    );

    let hub = running.hub.clone();
    ref_server::update::spawn_startup_check(hub.clone());
    ref_server::subscriptions::spawn_auto_update_loop(hub.clone(), hub.shutdown.clone());
    let mut signals = StopSignals::new()?;
    tokio::select! {
        _ = hub.shutdown.cancelled() => {}
        _ = tokio::signal::ctrl_c() => tracing::info!("SIGINT"),
        name = signals.recv() => tracing::info!("{name}"),
    }
    hub.shutdown.cancel();
    tracing::info!("shutting down");
    if tokio::time::timeout(SHUTDOWN_TIMEOUT, ops::shutdown_all(&hub))
        .await
        .is_err()
    {
        tracing::warn!("saving the sessions timed out; some may not have been saved");
    }
    if let Err(e) = std::fs::remove_file(&inst_file)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!("cannot remove {}: {e}", inst_file.display());
    }
    running.task.abort();
    tracing::info!("bye");
    Ok(())
}

/// Resolves when stdin reaches end of file: the process that started the mock backend is gone.
async fn stdin_closed() {
    use tokio::io::AsyncReadExt;
    let mut stdin = tokio::io::stdin();
    let mut buf = [0u8; 256];
    loop {
        match stdin.read(&mut buf).await {
            Ok(0) => return,
            Err(e) => {
                tracing::debug!("stdin read failed: {e}");
                return;
            }
            Ok(_) => {}
        }
    }
}

/// `--mock`: serve until stdin closes, a signal arrives or the last client leaves.
async fn serve_mock(port: Option<u16>, idle_timeout: Option<i64>) -> anyhow::Result<()> {
    let token = ref_server::util::random_hex(32);
    let observer_token = random_distinct_token(&token);
    let idle_timeout = idle_timeout.unwrap_or(ref_server::mock::DEFAULT_IDLE_TIMEOUT);
    let mock = ref_server::mock::start_with_observer(
        port.unwrap_or(0),
        token.clone(),
        Some(observer_token.clone()),
        idle_timeout,
    )
    .await?;
    let log = mock.log_path();
    if let Err(e) = init_logging(&log) {
        eprintln!("ref-server: cannot open log file {}: {e}", log.display());
    }
    let port = mock.running.addr.port();
    tracing::info!(port, root = %mock.root().display(), "ref-server mock listening");
    println!(
        "{}",
        serde_json::json!({ "port": port, "token": token, "observer_token": observer_token })
    );

    let hub = mock.running.hub.clone();
    let mut signals = StopSignals::new()?;
    tokio::select! {
        _ = hub.shutdown.cancelled() => {}
        _ = stdin_closed() => tracing::info!("stdin closed"),
        _ = tokio::signal::ctrl_c() => tracing::info!("SIGINT"),
        name = signals.recv() => tracing::info!("{name}"),
    }
    hub.shutdown.cancel();
    if tokio::time::timeout(SHUTDOWN_TIMEOUT, ops::shutdown_all(&hub))
        .await
        .is_err()
    {
        tracing::warn!("saving the sessions timed out; some may not have been saved");
    }
    mock.running.task.abort();
    tracing::info!("bye");
    Ok(())
}

/// OS requests to stop, besides ctrl-c.
#[cfg(unix)]
struct StopSignals {
    term: tokio::signal::unix::Signal,
    hup: tokio::signal::unix::Signal,
}

#[cfg(unix)]
impl StopSignals {
    fn new() -> std::io::Result<Self> {
        use tokio::signal::unix::{SignalKind, signal};
        Ok(StopSignals {
            term: signal(SignalKind::terminate())?,
            hup: signal(SignalKind::hangup())?,
        })
    }

    async fn recv(&mut self) -> &'static str {
        tokio::select! {
            _ = self.term.recv() => "SIGTERM",
            _ = self.hup.recv() => "SIGHUP",
        }
    }
}

/// OS requests to stop, besides ctrl-c.
#[cfg(windows)]
struct StopSignals {
    brk: tokio::signal::windows::CtrlBreak,
    close: tokio::signal::windows::CtrlClose,
    shutdown: tokio::signal::windows::CtrlShutdown,
}

#[cfg(windows)]
impl StopSignals {
    fn new() -> std::io::Result<Self> {
        use tokio::signal::windows::{ctrl_break, ctrl_close, ctrl_shutdown};
        Ok(StopSignals {
            brk: ctrl_break()?,
            close: ctrl_close()?,
            shutdown: ctrl_shutdown()?,
        })
    }

    async fn recv(&mut self) -> &'static str {
        tokio::select! {
            _ = self.brk.recv() => "CTRL_BREAK",
            _ = self.close.recv() => "CTRL_CLOSE",
            _ = self.shutdown.recv() => "CTRL_SHUTDOWN",
        }
    }
}
