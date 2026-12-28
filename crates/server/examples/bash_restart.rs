//! Offline rc.11 diagnostic. Run only in the workflow's disposable installation.
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use std::{env, fs, io};

use anyhow::{Context, Result, bail, ensure};
use futures_util::{SinkExt, StreamExt};
use ref_client::{Target, Ws, connect_target};
use ref_proto::{
    APP_VERSION, ClientFrame, IDLE_EXIT_NOW, InstanceInfo, LOOPBACK_V4, Message, MessageSource,
    PROTOCOL_VERSION, Request, ServerFrame,
};
use ref_server::update::apply::{
    BACKUP_DIR_NAME, STAGING_DIR_NAME, UpdatePlan, spawn_updater_process,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::time::{interval, timeout};
use tokio_tungstenite::tungstenite::{Error as WsError, Message as Frame, error::ProtocolError};

const COMMAND: &str = r#"echo "BASH=$BASH_VERSION OS=$OSTYPE"; git --version"#;
const SERVER: &str = "ref-server.exe";
const MARKER: &str = "swap.marker";
const COMMAND_NOT_FOUND: i32 = 127;
const ROOT_CASES: [&str; 3] = ["default-root", "defaults-all", "local-copy"];
const CACHE_CASES: [&str; 2] = ["negative-cache", "restore-before-shell"];
const POLL: Duration = Duration::from_millis(100);
const RPC_LIMIT: Duration = Duration::from_secs(8);
const EXIT_LIMIT: Duration = Duration::from_secs(12);
const START_LIMIT: Duration = Duration::from_secs(20);
const SHELL_LIMIT: Duration = Duration::from_secs(15);
const OFFLINE: &str = r#"{"update":{"check":"off","auto_download":false},"proxy":"direct"}"#;

fn sandbox() -> Result<(PathBuf, PathBuf)> {
    ensure!(cfg!(windows), "Windows required");
    let cwd = dunce::canonicalize(env::current_dir()?)?;
    let root = cwd.parent().context("sandbox root")?;
    let runner = dunce::canonicalize(env::var("RUNNER_TEMP")?)?;
    ensure!(root.parent() == Some(runner.as_path()), "sandbox location");
    ensure!(cwd == root.join("work space"), "sandbox cwd");
    for (key, dir) in [
        ("REF_STATE_DIR", "server state"),
        ("REF_DATA_DIR", "session data"),
        ("XDG_CONFIG_HOME", "config home"),
        ("HOME", "user home"),
    ] {
        let path = dunce::canonicalize(env::var(key)?)?;
        ensure!(path == root.join(dir), "sandbox directory");
    }
    let temp = dunce::canonicalize(env::temp_dir())?;
    ensure!(temp == root.join("temp files"), "sandbox temp");
    let install = root.join("app install");
    let exe = dunce::canonicalize(env::current_exe()?)?;
    ensure!(exe == install.join("bash_restart.exe"), "sandbox executable");
    ensure!(install.join(SERVER).is_file(), "missing sibling server");
    Ok((install, cwd))
}

fn disconnected(err: &WsError) -> bool {
    match err {
        WsError::ConnectionClosed => true,
        WsError::Protocol(ProtocolError::ResetWithoutClosingHandshake) => true,
        WsError::Io(e) => matches!(
            e.kind(),
            io::ErrorKind::ConnectionReset
                | io::ErrorKind::ConnectionAborted
                | io::ErrorKind::UnexpectedEof
        ),
        _ => false,
    }
}

async fn rpc(ws: &mut Ws, id: u64, req: Request) -> Result<Value> {
    let shutdown = matches!(req, Request::Shutdown);
    let frame = ClientFrame { id: Some(id), req };
    timeout(RPC_LIMIT, async {
        let request = serde_json::to_string(&frame)?;
        ws.send(Frame::Text(request.into())).await?;
        while let Some(next) = ws.next().await {
            let text = match next {
                Ok(Frame::Text(text)) => text,
                Ok(Frame::Ping(_) | Frame::Pong(_)) => continue,
                Ok(Frame::Close(_)) => break,
                Err(e) if shutdown && disconnected(&e) => break,
                Err(e) => return Err(e.into()),
                _ => bail!("unexpected frame"),
            };
            if let ServerFrame::Response {
                id: got,
                ok,
                result,
                ..
            } = serde_json::from_str(&text)?
            {
                ensure!(got == id && ok, "RPC rejected or mismatched");
                return Ok(result);
            }
        }
        // Shutdown can close the socket before its ACK. The caller also verifies process exit.
        ensure!(shutdown, "RPC disconnected");
        Ok(Value::Null)
    })
    .await
    .context("RPC timeout")?
}

fn instance() -> Result<Option<InstanceInfo>> {
    let dir = ref_proto::instances_dir().map_err(anyhow::Error::msg)?;
    let mut found = None;
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        ensure!(found.is_none(), "multiple instances");
        let info: InstanceInfo = serde_json::from_slice(&fs::read(&path)?)?;
        let name = format!("{}.json", info.pid);
        ensure!(path.ends_with(name), "instance filename");
        ensure!(info.bind == LOOPBACK_V4 && info.port != 0, "instance address");
        ensure!(info.version == APP_VERSION, "wrong build");
        ensure!(info.idle_timeout == IDLE_EXIT_NOW, "idle policy");
        ensure!(ref_sys::pid_alive(info.pid), "dead instance");
        ensure!(!info.token.is_empty(), "missing credentials");
        found = Some(info);
    }
    Ok(found)
}

async fn connect(target: &Target, cwd: &Path) -> Result<(Ws, InstanceInfo)> {
    let (mut ws, endpoint) = timeout(START_LIMIT, connect_target(target, || {})).await??;
    let request = Request::Hello {
        client: "bash-restart-probe".into(),
        version: PROTOCOL_VERSION,
        cwd: cwd.to_string_lossy().into_owned(),
        token: endpoint.token.clone(),
        notify: vec![],
        client_pid: Some(std::process::id()),
        relaunch_args: None,
        client_cwd: None,
    };
    let hello = rpc(&mut ws, 1, request).await.context("Hello")?;
    ensure!(hello["protocol"] == PROTOCOL_VERSION, "protocol mismatch");
    let info = instance()?.context("missing instance")?;
    let public = &hello["instance"];
    let same_endpoint = public["pid"] == info.pid && public["port"] == info.port;
    let same_start = public["started_at"] == info.started_at && public["version"] == APP_VERSION;
    ensure!(same_endpoint && same_start, "Hello identity");
    let authenticated = endpoint.token.as_ref() == Some(&info.token);
    ensure!(authenticated, "endpoint authentication");
    Ok((ws, info))
}

async fn probe(ws: &mut Ws, cwd: &Path) -> Result<String> {
    let create = Request::CreateSession {
        cwd: cwd.to_string_lossy().into_owned(),
        agent: None,
        model: None,
        name: None,
        goal: None,
    };
    let created = rpc(ws, 2, create).await.context("CreateSession")?;
    let session = &created["session"];
    let actual = session["cwd"].as_str().context("missing cwd")?;
    ensure!(dunce::canonicalize(actual)? == cwd, "session cwd");
    let session_id = session["id"].as_str().context("session id")?;
    let shell = Request::Shell {
        session_id: session_id.into(),
        command: COMMAND.into(),
    };
    rpc(ws, 3, shell).await.context("Shell ACK")?;
    let mut tick = interval(POLL);
    let mut id = 4;
    loop {
        tick.tick().await;
        let messages = Request::Messages {
            session_id: session_id.into(),
            before: None,
            start_seq: Some(0),
            end_seq: None,
            limit: None,
        };
        let mut page = rpc(ws, id, messages).await.context("Messages")?;
        id += 1;
        let items: Vec<Message> = serde_json::from_value(page["messages"].take())
            .context("decode messages")?;
        let Some(msg) = items.iter().find(|m| m.source == MessageSource::Shell) else {
            continue;
        };
        // This fresh session has exactly one command. Match its entire envelope, not its echo.
        let echo = format!("I ran this command:\n```\n$ {COMMAND}\n");
        let raw = msg.raw_text();
        let output = raw.strip_prefix(&echo).and_then(|s| s.strip_suffix("\n```"));
        return Ok(output.context("Shell envelope")?.to_owned());
    }
}

async fn exited(pid: u32) -> Result<()> {
    let mut tick = interval(POLL);
    timeout(EXIT_LIMIT, async {
        while ref_sys::pid_alive(pid) {
            tick.tick().await;
        }
    })
    .await
    .context("process exit timeout")?;
    Ok(())
}

async fn shutdown(ws: &mut Ws, pid: u32) -> Result<()> {
    rpc(ws, u64::MAX, Request::Shutdown)
        .await
        .context("Shutdown")?;
    exited(pid).await
}

async fn swap(ws: &mut Ws, old: &InstanceInfo, install: &Path, cwd: &Path) -> Result<InstanceInfo> {
    let staging = install.join(STAGING_DIR_NAME);
    let payload = staging.join("payload");
    let backup = install.join(BACKUP_DIR_NAME);
    ensure!(!backup.try_exists()?, "unexpected backup");
    fs::create_dir(&staging)?;
    fs::create_dir(&payload)?;
    let server = install.join(SERVER);
    fs::copy(&server, payload.join(SERVER))?;
    let nonce = rand::random::<u128>().to_le_bytes();
    ensure!(!install.join(MARKER).try_exists()?, "stale marker");
    fs::write(payload.join(MARKER), nonce)?;
    let plan = UpdatePlan {
        server_pid: old.pid,
        server_exe: server,
        server_args: vec![
            "--port".into(),
            old.port.to_string(),
            "--idle-timeout".into(),
            old.idle_timeout.to_string(),
        ],
        server_cwd: cwd.to_owned(),
        clients: vec![],
        install_dir: install.to_owned(),
        staging_root: payload,
        backup_dir: backup,
        macos_app_only: false,
        state_dir: ref_proto::state_dir().map_err(anyhow::Error::msg)?,
        from_version: old.version.clone(),
        to_version: old.version.clone(),
    };
    spawn_updater_process(&plan).context("handoff")?;
    shutdown(ws, old.pid).await?;
    let mut tick = interval(POLL);
    let new = timeout(START_LIMIT, async {
        loop {
            tick.tick().await;
            if let Some(info) = instance()? {
                return Ok::<_, anyhow::Error>(info);
            }
        }
    })
    .await
    .context("relaunch timeout")??;
    ensure!(fs::read(install.join(MARKER))? == nonce, "swap marker");
    ensure!(new.pid != old.pid, "old PID");
    ensure!(new.started_at > old.started_at, "stale start");
    ensure!(new.port == old.port, "wrong relaunch port");
    ensure!(new.token != old.token, "stale credentials");
    Ok(new)
}

// The only data allowed across the check process's stdout boundary.
#[derive(Serialize, Deserialize)]
struct Observation {
    pid: u32,
    started_at: i64,
    port: u16,
    marker: bool,
    invalid_cwd: bool,
    spawn_error: bool,
    no_bash: bool,
    bash_version: bool,
    matched_os: bool,
    git_version: bool,
    exit_code: Option<i32>,
    os_error: Option<i32>,
}

async fn observe(ws: &mut Ws, info: &InstanceInfo, cwd: &Path) -> Result<Observation> {
    let output = timeout(SHELL_LIMIT, probe(ws, cwd))
        .await
        .context("Shell timeout")??;
    let fields = output
        .lines()
        .find_map(|line| line.strip_prefix("BASH=")?.split_once(" OS="));
    let git_version = output.lines().any(|line| {
        line.strip_prefix("git version ")
            .is_some_and(|v| v.starts_with(|c: char| c.is_ascii_digit()))
    });
    let exit_code = output.lines().find_map(|line| {
        line.strip_prefix("[exit code ")?
            .strip_suffix(']')?
            .parse()
            .ok()
    });
    let os_error = output
        .split_once("(os error ")
        .and_then(|(_, rest)| rest.split_once(')')?.0.parse().ok());
    let start_error = output.strip_prefix("Error: failed to start shell: ");
    let no_bash = start_error.is_some_and(|s| s.starts_with("no bash found ("));
    let expected_os = env::var("PROBE_GIT_OSTYPE").context("missing preflight type")?;
    Ok(Observation {
        pid: info.pid,
        started_at: info.started_at,
        port: info.port,
        marker: env::current_exe()?.with_file_name(MARKER).try_exists()?,
        invalid_cwd: output.starts_with("Working directory does not exist:"),
        spawn_error: start_error.is_some() && !no_bash,
        no_bash,
        bash_version: fields.is_some_and(|(v, _)| !v.is_empty()),
        matched_os: fields.is_some_and(|(_, os)| os == expected_os),
        git_version,
        exit_code,
        os_error,
    })
}

fn report(case: &str, phase: &str, obs: &Observation) -> Result<bool> {
    let missing = match case {
        "old-env" => phase != "C",
        "shadow-first" => true,
        "negative-cache" => matches!(phase, "B" | "reuse"),
        _ => false,
    };
    let bash_ok = obs.bash_version && obs.matched_os && !obs.no_bash;
    let git_ok = obs.git_version && obs.exit_code.is_none();
    let git_missing = !obs.git_version && obs.exit_code == Some(COMMAND_NOT_FOUND);
    let expected = if missing {
        obs.no_bash && !obs.bash_version && !obs.git_version
    } else {
        bash_ok && (git_ok || (ROOT_CASES.contains(&case) && git_missing))
    };
    let result = serde_json::to_string(obs)?;
    println!("case={case} phase={phase} version={APP_VERSION} {result} expected={expected}");
    ensure!(obs.marker == (phase != "A"), "marker state");
    Ok(expected)
}

async fn check(case: &str) -> Result<Observation> {
    let mut child = tokio::process::Command::new(env::current_exe()?);
    child
        .arg("check")
        .kill_on_drop(true)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    if case == "old-env" {
        let path = env::var_os("PROBE_REOPEN_PATH").context("reopen environment")?;
        child.env("PATH", path);
    } else if CACHE_CASES.contains(&case) {
        child.env("PROBE_CHECK_COPY", "1");
    }
    let output = timeout(START_LIMIT + SHELL_LIMIT, child.spawn()?.wait_with_output()).await??;
    ensure!(output.status.success(), "check failed");
    Ok(serde_json::from_slice(&output.stdout)?)
}

async fn run(case: &str, install: &Path, cwd: &Path) -> Result<()> {
    match case {
        "runner" | "cmd-only" | "old-env" | "shadow-first" | "real-first" => {}
        _ if ROOT_CASES.contains(&case) || CACHE_CASES.contains(&case) => {}
        _ => bail!("unknown case"),
    }
    fs::create_dir(ref_proto::instances_dir().map_err(anyhow::Error::msg)?)?;
    let mut ok = true;
    #[cfg(windows)]
    let mut metadata_error = None;
    #[cfg(windows)]
    if ROOT_CASES.contains(&case) {
        // This OnceLock belongs to the probe, not to any of the servers.
        let shells = ref_tools::windows_shells();
        let list = if shells.is_empty() { "empty" } else { "nonempty" };
        println!("detail=probe candidates {list}");
        let mut matched = false;
        for (key, label) in [
            ("ProgramFiles", "Program Files"),
            ("ProgramW6432", "Program W"),
            ("ProgramFiles(x86)", "Program Files x"),
            ("LOCALAPPDATA", "Local App Data"),
        ] {
            let Some(base) = env::var_os(key).map(PathBuf::from) else {
                println!("detail=probe {label} unset");
                ok = false;
                continue;
            };
            for (layout, parent) in [("direct", base.clone()), ("nested", base.join("Programs"))] {
                let bash = parent.join("Git").join("bin").join("bash.exe");
                let listed = shells.contains(&bash);
                let candidate = if listed { "listed" } else { "not listed" };
                let state = match fs::metadata(&bash) {
                    Ok(meta) if meta.is_file() => {
                        let expected = case != "local-copy"
                            || (key == "LOCALAPPDATA" && layout == "nested");
                        matched |= expected;
                        ok &= listed;
                        "file"
                    }
                    Ok(_) => "not a file",
                    Err(e) if e.kind() == io::ErrorKind::NotFound => "missing",
                    Err(e) => {
                        // Keep the first error, but still collect the other roots and all phases.
                        metadata_error.get_or_insert(e);
                        "inaccessible"
                    }
                };
                println!("detail=probe {label} {layout} {state} {candidate}");
            }
        }
        ok &= matched;
    }
    let (mut a, old) = connect(&Target::Auto, cwd).await.context("A connect")?;
    let first = observe(&mut a, &old, cwd).await.context("A probe")?;
    ok &= report(case, "A", &first)?;

    let new = swap(&mut a, &old, install, cwd).await.context("swap")?;
    let target = Target::Explicit {
        url: format!("ws://{LOOPBACK_V4}:{}/", new.port),
        token: Some(new.token.clone()),
    };
    let (mut b, live) = connect(&target, cwd).await.context("B connect")?;
    let same_process = live.pid == new.pid && live.started_at == new.started_at;
    ensure!(same_process && live.port == new.port, "B identity");

    // B is already connected with the original PATH. Vary only the first Shell window.
    let root = install.parent().context("install root")?;
    let copy = root.join("Git copy");
    let hidden = root.join("Git hidden");
    if CACHE_CASES.contains(&case) {
        fs::rename(&copy, &hidden).context("hide copy")?;
        if case == "restore-before-shell" {
            fs::rename(&hidden, &copy).context("restore copy")?;
        }
    }
    let second = observe(&mut b, &live, cwd).await.context("B probe")?;
    ok &= report(case, "B", &second)?;
    if case == "negative-cache" {
        fs::rename(&hidden, &copy).context("restore copy")?;
    }

    // Keep B connected: the second Auto client must not start a replacement.
    let reuse = check(case).await.context("reuse")?;
    ok &= report(case, "reuse", &reuse)?;
    let same_process = reuse.pid == live.pid && reuse.started_at == live.started_at;
    ensure!(same_process && reuse.port == live.port, "reuse identity");
    shutdown(&mut b, live.pid).await?;
    ensure!(instance()?.is_none(), "instance before cold start");
    let cold = check(case).await.context("C")?;
    ok &= report(case, "C", &cold)?;
    ensure!(cold.pid != old.pid && cold.pid != live.pid, "C PID");
    ensure!(cold.started_at > live.started_at, "C start");
    exited(cold.pid).await?;
    ensure!(instance()?.is_none(), "remaining instance");
    #[cfg(windows)]
    if let Some(e) = metadata_error {
        return Err(e).context("default root metadata");
    }
    ensure!(ok, "unexpected observations");
    Ok(())
}

async fn dispatch() -> Result<()> {
    let (install, cwd) = sandbox().context("isolation")?;
    let config = PathBuf::from(env::var("XDG_CONFIG_HOME")?).join("ref/ref.json");
    ensure!(fs::read_to_string(config)? == OFFLINE, "offline configuration");
    let args: Vec<_> = env::args().skip(1).collect();
    match args.as_slice() {
        [mode, case] if mode == "run" => run(case, &install, &cwd).await,
        #[cfg(windows)]
        [mode] if mode == "roots" => {
            use std::ffi::OsStr;

            let bits = match usize::BITS {
                32 => "thirty two",
                64 => "sixty four",
                _ => bail!("unknown probe width"),
            };
            // Snapshot both views before discovery. Only key names ignore ASCII case.
            let names = [
                "PROBE_ROOT_R",
                "PROBE_ROOT_E",
                "PROBE_ROOT_X",
                "PROBE_ROOT_L",
                "ProgramFiles",
                "ProgramW6432",
                "ProgramFiles(x86)",
                "LOCALAPPDATA",
            ];
            let values = names.map(env::var_os);
            let block: Vec<_> = env::vars_os().collect();
            let mut consistent = true;
            for (name, value) in names.into_iter().zip(&values) {
                let mut entries = block.iter().filter(|(key, _)| {
                    key.as_os_str().eq_ignore_ascii_case(OsStr::new(name))
                });
                consistent &= value.is_some()
                    && entries.next().map(|(_, v)| v.as_os_str()) == value.as_deref()
                    && entries.next().is_none();
            }
            let (aliases, roots) = values.split_at(4);
            for (i, alias) in aliases.iter().enumerate() {
                let path = alias.as_deref().context("missing root alias")?;
                ensure!(
                    !path.is_empty() && !aliases[..i].contains(alias),
                    "invalid root alias"
                );
            }
            let labels = ["P", "W", "X", "L"];
            let mut summary = format!("detail=roots bits {bits}");
            for (label, value) in labels.into_iter().zip(roots) {
                let class = match value.as_deref() {
                    None => "unset",
                    Some(path) => aliases
                        .iter()
                        .position(|alias| alias.as_deref() == Some(path))
                        .map_or("other", |i| ["R", "E", "X", "L"][i]),
                };
                summary.push_str(&format!(" {label} {class}"));
            }
            summary.push_str(if consistent {
                " enumeration consistent"
            } else {
                " enumeration inconsistent"
            });

            // R can be visible yet absent from the list if none of the actual keys points to it.
            let shells = ref_tools::windows_shells();
            let mut metadata_error = None;
            let mut real_file = false;
            let reference = std::iter::once(("R", &aliases[0]));
            for (label, value) in reference.chain(labels.into_iter().zip(roots)) {
                let Some(base) = value else {
                    summary.push_str(&format!(" {label} unset absent"));
                    continue;
                };
                let bash = Path::new(base).join("Git").join("bin").join("bash.exe");
                let state = match fs::metadata(&bash) {
                    Ok(meta) if meta.is_file() => {
                        real_file |= label == "R";
                        "file"
                    }
                    Ok(_) => "nonfile",
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        if value == &aliases[0] {
                            metadata_error.get_or_insert(e);
                        }
                        "missing"
                    }
                    Err(e) => {
                        metadata_error.get_or_insert(e);
                        "inaccessible"
                    }
                };
                let listed = if shells.contains(&bash) { "listed" } else { "absent" };
                summary.push_str(&format!(" {label} {state} {listed}"));
            }
            println!("{summary}");
            if let Some(e) = metadata_error {
                return Err(e).context("roots metadata");
            }
            ensure!(real_file, "invalid reference file");
            ensure!(consistent, "roots enumeration mismatch");
            Ok(())
        }
        [mode] if mode == "check" => {
            #[cfg(windows)]
            if env::var_os("PROBE_CHECK_COPY").is_some() {
                let root = install.parent().context("install root")?;
                let bash = root.join("Git copy").join("bin").join("bash.exe");
                let listed = ref_tools::windows_shells().contains(&bash);
                let result = if listed { "listed" } else { "not listed" };
                eprintln!("detail=check restored copy {result}");
                ensure!(listed, "restored copy missing");
            }
            let (mut ws, info) = connect(&Target::Auto, &cwd)
                .await
                .context("check connect")?;
            let obs = observe(&mut ws, &info, &cwd).await.context("check probe")?;
            println!("{}", serde_json::to_string(&obs)?);
            Ok(())
        }
        _ => bail!("invalid invocation"),
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    // Never display chained errors: they may contain URLs, tokens, paths or server output.
    dispatch().await.map_err(|err| {
        for cause in err.chain() {
            let label = cause.to_string();
            if matches!(label.as_str(), "CreateSession" | "session cwd" | "session id"
                | "missing cwd" | "Shell ACK" | "Messages" | "decode messages"
                | "Shell envelope" | "unexpected frame" | "RPC rejected or mismatched"
                | "RPC disconnected" | "Hello" | "missing instance" | "stale start"
                | "wrong relaunch port" | "stale credentials" | "instance filename"
                | "multiple instances" | "dead instance" | "swap marker" | "old PID"
                | "missing preflight type" | "relaunch timeout" | "idle policy") {
                eprintln!("detail={label}");
            }
        }
        let stage = err
            .downcast_ref::<&'static str>()
            .copied()
            .unwrap_or("diagnostic");
        let code = err
            .chain()
            .find_map(|e| e.downcast_ref::<io::Error>()?.raw_os_error());
        anyhow::anyhow!("stage={stage} os_error={code:?}")
    })
}
