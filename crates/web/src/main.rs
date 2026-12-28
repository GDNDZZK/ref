//! `ref-web` — serves the web UI and forwards its WebSocket frames to ref-server.

#[macro_use]
mod console;

mod assets;
mod channel;
#[cfg(test)]
mod channel_tests;
mod guard;
mod image_get;
mod instance;
mod key;
mod launch;
mod listen;
mod ping;
mod routes;
mod tls;
mod tls_pin;
mod token;
mod tunnel;
mod upstream;
mod ws;

use anyhow::Context as _;
use clap::Parser;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use crate::guard::HostPolicy;
use crate::image_get::ImageStore;
use crate::key::Key;
use crate::routes::{AppState, ClientAddr, TunnelGroup};
use crate::tunnel::{HANDSHAKE_TIMEOUT, Heartbeat, MAX_ACTIVE, MAX_HANDSHAKES};
use crate::upstream::Upstream;

const DEFAULT_HOST: &str = "127.0.0.1";
/// Shared shutdown grace for HTTP drains and WebSocket close frames.
const TUNNEL_CLOSE_GRACE: Duration = Duration::from_secs(3);

#[derive(Parser, Debug)]
#[command(
    name = "ref-web",
    version = ref_proto::APP_VERSION,
    about = "ref-web — web UI for ref-server",
    after_help = "Starting ref-web again opens the browser on the running one (and passes DIR on \
        to the page) when it has the same key.\n\n\
        Without --key, the key is a random login token, created on first start and kept in \
        <state dir>/web/login-token. Without --observer-key, a random read-only observer token \
        is created and kept in <state dir>/web/observer-token (except with --server and no \
        --observer-token). Delete a token file (while ref-web is stopped) to get a new one; \
        every browser using it then has to enter the new key. Addresses ref-web prints end with \
        #key=<key>: the browser never sends that part to a server.\n\n\
        Non-loopback --host enables HTTPS with a self-signed certificate kept in \
        <state dir>/web/tls/ (check the printed SHA-256 fingerprint on first visit); pass \
        --no-tls to serve plain HTTP instead (for example behind a reverse proxy). Chat images \
        use same-origin HTTP GET outside the encrypted WebSocket. Without TLS, images, binding \
        codes and image cookies travel in plaintext; use a trusted link or a TLS/SSH tunnel."
)]
struct Cli {
    /// Directory new sessions start in (default: current directory).
    dir: Option<String>,
    /// Port to listen on (1-65535). Default: a random free port in 10000-65535; the port of the
    /// last run is tried first, so the address stays the same.
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
    port: Option<u16>,
    /// Address to listen on. Anything other than a loopback address opens ref-web to the network
    /// and enables HTTPS with a self-signed certificate by default (pass --no-tls for plain HTTP).
    #[arg(long, default_value = DEFAULT_HOST)]
    host: String,
    /// Serve plain HTTP even on a non-loopback --host (e.g. behind a TLS-terminating reverse proxy).
    /// Exposes chat images, binding codes and image cookies in plaintext.
    /// On a loopback --host this is a silent no-op.
    #[arg(long)]
    no_tls: bool,
    /// Key the browser signs in with, at least 16 characters. Default: a random login token
    /// kept in <state dir>/web/login-token. It shows up in `ps` and the shell history; the
    /// environment variable REF_WEB_KEY does not.
    #[arg(long, env = "REF_WEB_KEY", hide_env_values = true)]
    key: Option<String>,
    /// Read-only observer key the browser signs in with, at least 16 characters. Default: a
    /// random observer token kept in <state dir>/web/observer-token (disabled when --server is
    /// used without --observer-token). REF_WEB_OBSERVER_KEY avoids exposing it in `ps`.
    #[arg(
        long = "observer-key",
        env = "REF_WEB_OBSERVER_KEY",
        hide_env_values = true
    )]
    observer_key: Option<String>,
    /// Do not open the browser.
    #[arg(long)]
    no_open: bool,
    /// Explicit backend URL (ws:// or wss://, without credentials); disables auto-spawn.
    #[arg(long, conflicts_with = "mock")]
    server: Option<String>,
    /// Token of the backend given with --server (not the key of the browser, see --key).
    #[arg(long, requires = "server")]
    token: Option<String>,
    /// Read-only observer token of the backend given with --server (required with --server and
    /// --observer-key; when omitted with --server, observer mode is disabled).
    #[arg(
        long = "observer-token",
        env = "REF_WEB_OBSERVER_TOKEN",
        hide_env_values = true
    )]
    observer_token: Option<String>,
    /// Use a private fake backend (development).
    #[arg(long)]
    mock: bool,
}
fn main() -> anyhow::Result<()> {
    #[cfg(windows)]
    let _run_guard = ref_sys::install_gate::enter_product(&std::env::current_exe()?)?;
    init_logging();
    let cli = Cli::parse();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(run(cli))
}

fn log_filter(
    var: Result<String, std::env::VarError>,
) -> (tracing_subscriber::EnvFilter, Option<String>) {
    let default = || tracing_subscriber::EnvFilter::new("warn");
    match var {
        Ok(val) => match tracing_subscriber::EnvFilter::try_new(&val) {
            Ok(filter) => (filter, None),
            Err(e) => (
                default(),
                Some(format!("invalid REF_LOG={val:?}: {e}; using \"warn\"")),
            ),
        },
        Err(std::env::VarError::NotPresent) => (default(), None),
        Err(std::env::VarError::NotUnicode(_)) => (
            default(),
            Some("invalid REF_LOG: non-UTF-8 value; using \"warn\"".to_string()),
        ),
    }
}

fn init_logging() {
    let (filter, warning) = log_filter(std::env::var("REF_LOG"));
    if let Some(w) = warning {
        say_err!("{w}");
    }
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(filter)
        .init();
}

/// The absolute start directory. `dunce` keeps Windows paths free of the `\\?\` prefix, which
/// the backend and the page would show to the user.
fn start_dir(dir: Option<&str>) -> anyhow::Result<String> {
    let path = match dir {
        Some(p) => dunce::canonicalize(p).with_context(|| p.to_string())?,
        None => std::env::current_dir()?,
    };
    anyhow::ensure!(path.is_dir(), "{} is not a directory", path.display());
    Ok(path.to_string_lossy().into_owned())
}

fn upstream_for(cli: &Cli, cwd: String, shutdown: CancellationToken) -> Upstream {
    if cli.mock {
        return Upstream::mock();
    }
    match &cli.server {
        Some(url) => Upstream::explicit(
            url.clone(),
            cli.token.clone(),
            cli.observer_token.clone().filter(|t| !t.is_empty()),
        ),
        None => Upstream::auto(cwd, shutdown),
    }
}

async fn run(cli: Cli) -> anyhow::Result<()> {
    if let Some(url) = &cli.server {
        anyhow::ensure!(
            tunnel::valid_target(url, cli.token.as_deref())
                && tunnel::valid_target(url, cli.observer_token.as_deref()),
            "invalid --server or token: expected a ws:// or wss:// URL and separate tokens"
        );
        anyhow::ensure!(
            cli.token != cli.observer_token || cli.token.as_deref().is_none_or(str::is_empty),
            "--observer-token must differ from --token"
        );
    }
    let cwd = start_dir(cli.dir.as_deref())?;
    let key = key::load(cli.key.as_deref()).await?;
    let has_explicit_observer_token = cli.observer_token.as_deref().is_some_and(|t| !t.is_empty());
    let observer_key = match cli.observer_key.as_deref() {
        Some(explicit) => {
            if cli.server.is_some() && !has_explicit_observer_token {
                anyhow::bail!(
                    "--observer-token is required when combining --server with --observer-key"
                );
            }
            anyhow::ensure!(
                explicit != key.text(),
                "--observer-key must differ from --key"
            );
            Some(key::load_observer(Some(explicit), key.salt()).await?)
        }
        None if cli.server.is_none() || has_explicit_observer_token => {
            let obs = key::load_observer(None, key.salt()).await?;
            anyhow::ensure!(
                obs.text() != key.text(),
                "observer key must differ from full-access key; delete \
                 <state dir>/web/observer-token or pass --observer-key"
            );
            Some(obs)
        }
        None => None,
    };
    if open_running(&cli, &key, observer_key.as_ref(), &cwd).await? {
        return Ok(());
    }

    let stop_signal = stop_signal_future().context("cannot install signal handler")?;
    let use_tls = !tls::is_loopback(&cli.host) && !cli.no_tls;
    let loaded_tls = if use_tls {
        Some(tls::load_or_create(&cli.host)?)
    } else {
        None
    };
    let listener = listen::bind(&cli.host, cli.port).await?;
    let port = listener.local_addr()?.port();
    let shutdown = CancellationToken::new();
    let stop = shutdown.clone();
    tokio::spawn(async move {
        if let Err(e) = stop_signal.await {
            tracing::warn!("signal handler failed: {e}");
        }
        stop.cancel();
    });
    let upstream = upstream_for(&cli, cwd.clone(), shutdown.clone());
    upstream.attach_existing().await;
    if shutdown.is_cancelled() {
        upstream.shutdown().await;
        return Ok(());
    }
    let url_host = launch::reachable_host(&cli.host);
    let url = launch::key_url(&url_host, port, key.text(), Some(&cwd), use_tls);
    let record_path = instance::write(&instance::Record::current(&cli.host, port, use_tls))?;

    if let Some(loaded) = &loaded_tls {
        if loaded.renewed {
            say!("certificate renewed; new SHA-256 {}", loaded.fingerprint);
        }
        say!("certificate SHA-256 {}", loaded.fingerprint);
    }
    match &observer_key {
        Some(obs) => {
            let observer_url = launch::key_url(&url_host, port, obs.text(), None, use_tls);
            say!("full:      {url}");
            say!("read-only: {observer_url}");
        }
        None => say!("{url}"),
    }
    if let Some(loaded) = &loaded_tls {
        say_err!(
            "listening on {}, reachable from the network. WebSocket data is protected by the key \
             and TLS; chat images rely on TLS alone (self-signed certificate, SHA-256 {}). Check \
             the fingerprint in the browser's warning page. Anyone with the key can run commands as you.",
            cli.host,
            loaded.fingerprint
        );
    } else if !tls::is_loopback(&cli.host) {
        say_err!(
            "listening on {} without TLS. Only WebSocket data is encrypted with the key. Chat \
             images, paths, binding codes and image cookies are plaintext and can be replayed \
             briefly. Anyone on the network can change images or the page and steal the key. \
             Anyone with the key can run commands as you. Use TLS/SSH or a trusted link.",
            cli.host
        );
    }
    if !cli.no_open {
        launch::open_browser(&url);
    }

    let hosts = HostPolicy::new(&cli.host, port, use_tls);
    let state = Arc::new(AppState {
        key,
        observer_key,
        handshakes: Arc::new(Semaphore::new(MAX_HANDSHAKES)),
        active: Arc::new(Semaphore::new(MAX_ACTIVE)),
        handshake_timeout: HANDSHAKE_TIMEOUT,
        hosts: hosts.clone(),
        images: Arc::new(ImageStore::new()),
        cwd,
        upstream,
        heartbeat: Heartbeat::DEFAULT,
        shutdown: shutdown.clone(),
        tunnels: TunnelGroup::new(),
    });
    let cleanup = tokio::spawn(state.images.clone().cleanup(shutdown.clone()));
    let app = routes::router(state.clone()).into_make_service_with_connect_info::<ClientAddr>();
    let serve = async move {
        if let Some(loaded) = loaded_tls {
            let tls_listener = tls::TlsListener::new(listener, loaded.acceptor, hosts);
            axum::serve(tls_listener, app)
                .with_graceful_shutdown(async move { shutdown.cancelled().await })
                .await
        } else {
            axum::serve(listener, app)
                .with_graceful_shutdown(async move { shutdown.cancelled().await })
                .await
        }
    };
    let served = drain_server(serve, &state.shutdown, &state.tunnels).await;
    let _ = cleanup.await;
    state.upstream.shutdown().await;
    instance::remove(&record_path);
    served.context("server failed")
}

async fn drain_server(
    serve: impl Future<Output = std::io::Result<()>>,
    shutdown: &CancellationToken,
    tunnels: &TunnelGroup,
) -> std::io::Result<()> {
    tokio::pin!(serve);
    let finished = tokio::select! {
        result = &mut serve => Some(result),
        _ = shutdown.cancelled() => None,
    };
    let deadline = tokio::time::Instant::now() + TUNNEL_CLOSE_GRACE;
    shutdown.cancel();
    tunnels.close();
    // Axum waits for every HTTP writer, including a slow image GET. Do not
    // let one prevent either tunnel cleanup or instance-record retirement.
    // Dropping the waiter does not uncharge a response held by a connection.
    let http = async {
        match finished {
            Some(result) => Some(result),
            None => tokio::time::timeout_at(deadline, serve).await.ok(),
        }
    };
    let (result, closed) = tokio::join!(http, tokio::time::timeout_at(deadline, tunnels.wait()));
    let mut tab_timeout = closed.is_err();
    if !tab_timeout && !tunnels.is_empty() {
        tab_timeout = tokio::time::timeout_at(deadline, tunnels.wait())
            .await
            .is_err();
    }
    if tab_timeout || !tunnels.is_empty() {
        say_err!("some tabs did not close in time");
    }
    result.unwrap_or_else(|| {
        say_err!("HTTP drain timed out; closing remaining connections on exit");
        Ok(())
    })
}

/// If a ref-web with our key is running (on `--port` when given), points the browser at it
/// and returns true. With `--port`, another key on that port is an error.
async fn open_running(
    cli: &Cli,
    key: &Key,
    observer_key: Option<&Key>,
    cwd: &str,
) -> anyhow::Result<bool> {
    for record in instance::list_live()? {
        if cli.port.is_some_and(|port| port != record.port) {
            continue;
        }
        let host = launch::reachable_host(&record.host);
        let Some(probe) =
            ping::probe_our_ref_web(&host, record.port, key, observer_key, record.tls).await
        else {
            anyhow::ensure!(
                cli.port.is_none(),
                "a ref-web with a different key is running on port {} (pid {}); stop it, or pass \
                 the same --key",
                record.port,
                record.pid
            );
            continue;
        };
        let url = launch::key_url(&host, record.port, key.text(), Some(cwd), record.tls);
        if record.tls {
            match tls::cert_path().and_then(|cert| tls_pin::load_cert_der(&cert)) {
                Ok(der) => say!(
                    "certificate SHA-256 {}",
                    tls_pin::cert_fingerprint(der.as_ref())
                ),
                Err(err) => say_err!("could not read TLS certificate fingerprint: {err:#}"),
            }
        }
        if let Some(obs) = observer_key.filter(|_| probe.observer_matches) {
            let observer_url = launch::key_url(&host, record.port, obs.text(), None, record.tls);
            println!(
                "{} is already running on port {} (pid {}):",
                routes::APP_NAME,
                record.port,
                record.pid
            );
            say!("full:      {url}");
            say!("read-only: {observer_url}");
        } else {
            println!(
                "{} is already running on port {} (pid {}): {url}",
                routes::APP_NAME,
                record.port,
                record.pid
            );
        }
        let ignored_options =
            cli.server.is_some() || cli.mock || cli.host != DEFAULT_HOST || cli.no_tls;
        if ignored_options {
            say_err!("the running instance keeps its own --server, --mock, --host and --no-tls");
        }
        if cli.observer_key.is_some() || (cli.server.is_some() && cli.observer_token.is_some()) {
            say_err!("the running instance keeps its own --observer-key and --observer-token");
        }
        if !cli.no_open {
            launch::open_browser(&url);
        }
        return Ok(true);
    }
    Ok(false)
}

#[cfg(unix)]
fn stop_signal_future() -> std::io::Result<impl std::future::Future<Output = std::io::Result<()>>> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate())?;
    Ok(async move {
        tokio::select! {
            res = tokio::signal::ctrl_c() => res,
            _ = term.recv() => Ok(()),
        }
    })
}

#[cfg(not(unix))]
fn stop_signal_future() -> std::io::Result<impl std::future::Future<Output = std::io::Result<()>>> {
    Ok(tokio::signal::ctrl_c())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn server_failure_survives_shutdown() {
        for already_cancelled in [false, true] {
            let shutdown = CancellationToken::new();
            if already_cancelled {
                shutdown.cancel();
            }
            let tunnels = TunnelGroup::new();
            let server = async {
                tokio::task::yield_now().await;
                Err(std::io::Error::other("synthetic serve failure"))
            };
            let error = drain_server(server, &shutdown, &tunnels).await.unwrap_err();
            assert!(shutdown.is_cancelled());
            assert!(tunnels.is_closed());
            assert_eq!(error.to_string(), "synthetic serve failure");
        }
    }

    async fn stalled_drain(http: bool, tab: bool) {
        let shutdown = CancellationToken::new();
        let tunnels = TunnelGroup::new();
        let (release, held) = tokio::sync::oneshot::channel();
        if tab {
            assert!(tunnels.try_spawn(&shutdown, async move {
                held.await.unwrap();
            }));
        }
        shutdown.cancel();
        let server = async {
            if http {
                std::future::pending().await
            } else {
                Err(std::io::Error::other("serve failed during drain"))
            }
        };
        let started = tokio::time::Instant::now();
        let result = drain_server(server, &shutdown, &tunnels).await;
        assert!(started.elapsed() >= TUNNEL_CLOSE_GRACE);
        assert!(tunnels.is_closed());
        assert_eq!(tunnels.is_empty(), !tab);
        if http {
            result.unwrap();
        } else {
            assert_eq!(result.unwrap_err().to_string(), "serve failed during drain");
        }
        if tab {
            release.send(()).unwrap();
            tunnels.wait().await;
        }
        assert!(tunnels.is_empty());
    }

    #[tokio::test]
    async fn shutdown_fences_late_upgrades_at_one_deadline() {
        let shutdown = CancellationToken::new();
        let tunnels = TunnelGroup::new();
        shutdown.cancel();
        assert!(!tunnels.try_spawn(&shutdown, async { panic!("cancelled admission") }));
        let late_http = async {
            tunnels.wait().await;
            assert!(tunnels.is_closed() && tunnels.is_empty());
            let live = CancellationToken::new();
            assert!(!tunnels.try_spawn(&live, async { panic!("late admission") }));
            Ok(())
        };
        drain_server(late_http, &shutdown, &tunnels).await.unwrap();
        assert!(tunnels.is_empty());

        let cases = async {
            tokio::join!(
                stalled_drain(true, false),
                stalled_drain(false, true),
                stalled_drain(true, true),
            );
        };
        tokio::time::timeout(TUNNEL_CLOSE_GRACE + TUNNEL_CLOSE_GRACE / 2, cases)
            .await
            .expect("HTTP and tabs must not get consecutive grace periods");
    }

    #[test]
    fn start_dir_is_absolute_and_must_be_a_directory() {
        let here = std::env::current_dir().unwrap();
        assert_eq!(
            start_dir(None).unwrap(),
            here.to_string_lossy().into_owned()
        );
        assert_eq!(
            start_dir(Some(".")).unwrap(),
            dunce::canonicalize(&here).unwrap().to_string_lossy()
        );
        let manifest = format!("{}/Cargo.toml", env!("CARGO_MANIFEST_DIR"));
        assert!(start_dir(Some(&manifest)).is_err());
        assert!(start_dir(Some("/no/such/dir/anywhere")).is_err());
    }

    #[test]
    fn log_filter_reports_invalid_ref_log_only_when_set() {
        let (_f, warn) = log_filter(Err(std::env::VarError::NotPresent));
        assert!(warn.is_none());
        let (_f, warn) = log_filter(Ok("info".into()));
        assert!(warn.is_none());
        let (_f, warn) = log_filter(Ok("not[valid".into()));
        assert!(
            warn.as_deref()
                .is_some_and(|w| w.contains("invalid REF_LOG"))
        );
    }

    #[tokio::test]
    async fn stop_signal_future_installs_cleanly() {
        let fut = stop_signal_future().unwrap();
        drop(fut);
    }
}
