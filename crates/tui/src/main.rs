//! `ref` — TUI frontend for ref-server.

mod app;
mod clipboard;
mod input;
mod mock;
mod net;
mod prefs;
#[cfg(test)]
mod question_tests;
mod render;
mod state;
#[cfg(test)]
mod tests;
mod text;
mod ui;
mod util;

use std::io::Write;
use std::time::Duration;

use clap::Parser;
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    EventStream, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use crossterm::{cursor, execute};
use futures_util::StreamExt;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ref_proto::{GoalUpdate, ModelRef};
use tokio::sync::mpsc;

use crate::app::{App, InitPlan};
use crate::net::Client;
use crate::prefs::BackendSource;
use ref_client::BackendTarget;

#[derive(Parser, Debug)]
#[command(name = "ref", version = ref_proto::APP_VERSION, about = "ref — coding agent TUI")]
struct Cli {
    /// Directory to open a new session in (default: current directory).
    path: Option<String>,
    /// Attach to an existing session (live or history) by id.
    #[arg(short, long)]
    session: Option<String>,
    /// Continue the most recent session for this directory.
    #[arg(short = 'c', long = "continue")]
    continue_last: bool,
    /// Split view of all live background sessions (does not create a session).
    #[arg(short, long)]
    watch: bool,
    /// Agent for the new session.
    #[arg(long)]
    agent: Option<String>,
    /// Model for the new session (`provider/model[#variant]`).
    #[arg(long)]
    model: Option<String>,
    /// Explicit backend URL (ws://host:port); disables auto-spawn.
    #[arg(long)]
    server: Option<String>,
    /// Token for --server.
    #[arg(long)]
    token: Option<String>,
    /// Initial prompt to send.
    #[arg(short, long)]
    prompt: Option<String>,
    /// Run against a built-in fake backend (development).
    #[arg(long)]
    mock: bool,
    /// Set the session's inline goal text.
    #[arg(long)]
    goal: Option<String>,
    /// Bind a text or image file to the session's goal (repeatable).
    #[arg(long = "goal-file")]
    goal_file: Vec<String>,
}

/// Frames are drawn at most this often (~60 fps).
const MIN_FRAME_INTERVAL: Duration = Duration::from_millis(14);
/// Pretend the last draw was this long ago so the first frame is drawn at once.
const FIRST_DRAW_DELAY: Duration = Duration::from_secs(1);
/// Shortest sleep between loop iterations.
const MIN_WAIT: Duration = Duration::from_millis(1);
/// Sleep when nothing is scheduled.
const IDLE_WAIT: Duration = Duration::from_secs(3600);
/// Backend frames handled before the next render.
const MAX_COALESCED_NET_EVENTS: usize = 512;
/// Time for the Detach frame to leave before the process ends.
const DETACH_GRACE: Duration = Duration::from_millis(30);
/// How long background tasks get to finish when the runtime shuts down.
const RUNTIME_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(200);
/// How the TUI exited: normal exit screen or update reload/exit.
enum ExitAction {
    Normal(Option<String>),
    UpdateApplying {
        from_version: String,
        to_version: String,
        relaunch: bool,
    },
}

fn setup_terminal() -> std::io::Result<()> {
    enable_raw_mode()?;
    let mut out = std::io::stdout();
    execute!(
        out,
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableBracketedPaste,
        cursor::SetCursorStyle::SteadyBar
    )?;
    if crossterm::terminal::supports_keyboard_enhancement().unwrap_or(false) {
        // Best effort: some terminals report support they do not have.
        let _ = execute!(
            out,
            PushKeyboardEnhancementFlags(
                KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                    | KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS
            )
        );
    }
    Ok(())
}

/// Undoes `setup_terminal`. Every step runs even if an earlier one fails; the first error is returned.
fn restore_terminal() -> std::io::Result<()> {
    let mut out = std::io::stdout();
    // Nothing was pushed on terminals without keyboard enhancement, so a failed pop is expected.
    let _ = execute!(out, PopKeyboardEnhancementFlags);
    let screen = execute!(
        out,
        DisableBracketedPaste,
        DisableMouseCapture,
        LeaveAlternateScreen,
        cursor::SetCursorStyle::DefaultUserShape,
        cursor::Show
    );
    let raw = disable_raw_mode();
    let flushed = out.flush();
    screen.and(raw).and(flushed)
}

/// Suspends the TUI, runs $VISUAL/$EDITOR on the prompt text, returns the edited text.
fn run_external_editor(initial: &str) -> std::io::Result<Option<String>> {
    let default = if cfg!(windows) { "notepad" } else { "vi" };
    let editor = std::env::var("VISUAL")
        .or_else(|_| std::env::var("EDITOR"))
        .unwrap_or_else(|_| default.into());
    let path = std::env::temp_dir().join(format!(
        "ref-prompt-{}-{}.md",
        std::process::id(),
        ref_proto::now_ms()
    ));
    if std::fs::write(&path, initial).is_err() {
        return Ok(None);
    }
    let edited = edit_file(&editor, &path);
    // The temp file is only a scratch copy; if it cannot be removed, nothing breaks.
    let _ = std::fs::remove_file(&path);
    edited
}

/// Runs `editor` on `path` with the terminal restored; returns the file's text if it exited well.
fn edit_file(editor: &str, path: &std::path::Path) -> std::io::Result<Option<String>> {
    restore_terminal()?;
    let status = editor_command(editor, path).status();
    setup_terminal()?;
    let out = std::fs::read_to_string(path).ok();
    Ok(match status {
        Ok(s) if s.success() => out.map(|s| s.trim_end_matches('\n').to_string()),
        _ => None,
    })
}

/// `$EDITOR` may contain arguments (`code --wait`), so it goes through the shell.
#[cfg(unix)]
fn editor_command(editor: &str, path: &std::path::Path) -> std::process::Command {
    let mut cmd = std::process::Command::new("sh");
    cmd.arg("-c")
        .arg(format!("{editor} \"$1\""))
        .arg("sh")
        .arg(path);
    cmd
}

#[cfg(windows)]
fn editor_command(editor: &str, path: &std::path::Path) -> std::process::Command {
    use std::os::windows::process::CommandExt;
    let mut cmd = std::process::Command::new("cmd");
    cmd.arg("/C")
        .raw_arg(format!("{editor} \"{}\"", path.display()));
    cmd
}

/// The absolute start directory. `dunce` keeps Windows paths free of the `\\?\` prefix, which
/// the server never reports for its own paths.
fn start_dir(path: Option<&str>) -> anyhow::Result<String> {
    let dir = match path {
        Some(p) => dunce::canonicalize(p).map_err(|e| anyhow::anyhow!("{p}: {e}"))?,
        None => std::env::current_dir()?,
    };
    if !dir.is_dir() {
        anyhow::bail!("{} is not a directory", dir.display());
    }
    Ok(dir.to_string_lossy().into_owned())
}

fn resolve_goal_files(cwd: &str, files: &[String]) -> anyhow::Result<Vec<String>> {
    let mut out = Vec::with_capacity(files.len());
    for raw in files {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            anyhow::bail!("--goal-file path cannot be empty");
        }
        let expanded = crate::app::expand_home_path(trimmed);
        let joined = if expanded.is_absolute() {
            expanded
        } else {
            std::path::Path::new(cwd).join(expanded)
        };
        let meta = std::fs::metadata(&joined)
            .map_err(|e| anyhow::anyhow!("--goal-file {trimmed}: {e}"))?;
        if !meta.is_file() {
            anyhow::bail!("--goal-file {trimmed}: not a regular file");
        }
        let canonical = dunce::canonicalize(&joined).unwrap_or(joined);
        out.push(canonical.to_string_lossy().into_owned());
    }
    Ok(out)
}

fn main() -> anyhow::Result<()> {
    #[cfg(windows)]
    let _run_guard = ref_sys::install_gate::enter_product(&std::env::current_exe()?)?;
    let cli = Cli::parse();
    let cwd = start_dir(cli.path.as_deref())?;
    let model = match &cli.model {
        Some(m) => Some(
            ModelRef::parse(m)
                .ok_or_else(|| anyhow::anyhow!("invalid --model {m:?}; expected provider/model"))?,
        ),
        None => None,
    };
    let goal_files = resolve_goal_files(&cwd, &cli.goal_file)?;
    let goal = if cli.goal.is_some() || !goal_files.is_empty() {
        Some(GoalUpdate {
            text: cli.goal.clone(),
            files: (!goal_files.is_empty()).then_some(goal_files),
        })
    } else {
        None
    };
    let plan = InitPlan {
        session: cli.session.clone(),
        continue_last: cli.continue_last,
        watch: cli.watch,
        agent: cli.agent.clone(),
        model,
        prompt: cli.prompt.clone(),
        goal,
    };
    let (target, source, message_window_size, prefs_warn) = if cli.mock {
        (
            BackendTarget::Mock,
            BackendSource::Auto,
            crate::state::DEFAULT_MESSAGE_WINDOW_SIZE,
            None,
        )
    } else {
        let (prefs, warn) = match prefs::load_prefs() {
            Ok(p) => (p, None),
            Err(e) => (prefs::TuiPrefs::default(), Some(e)),
        };
        let window_size = prefs.resolved_message_window_size();
        match prefs::resolve_target(cli.server.as_deref(), cli.token.as_deref(), &prefs) {
            Ok((t, s)) => (t, s, window_size, warn),
            Err(e) if cli.server.is_some() => anyhow::bail!("{e}"),
            Err(e) => {
                let combined = match warn {
                    Some(w) => format!("{w}; {e}"),
                    None => e,
                };
                (
                    BackendTarget::Auto,
                    BackendSource::Auto,
                    window_size,
                    Some(combined),
                )
            }
        }
    };

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    // Panic hook: restore the terminal before printing.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // Best effort: the panic message matters more than a failed restore.
        let _ = restore_terminal();
        default_hook(info);
    }));
    setup_terminal()?;
    let res = rt.block_on(run(
        cli.mock,
        target,
        source,
        message_window_size,
        prefs_warn,
        cwd,
        plan,
    ));
    let restored = restore_terminal();
    rt.shutdown_timeout(RUNTIME_SHUTDOWN_TIMEOUT);
    let exit_action = res?;
    restored?;
    match exit_action {
        ExitAction::Normal(exit_text) => {
            // Exit screen (logo + how to resume), printed to the normal screen like opencode does.
            if let Some(text) = exit_text {
                let mut out = std::io::stdout();
                out.write_all(text.as_bytes())?;
                out.flush()?;
            }
        }
        ExitAction::UpdateApplying {
            from_version,
            to_version,
            relaunch,
        } => {
            handle_update_relaunch(&from_version, &to_version, relaunch)?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn handle_update_relaunch(
    from_version: &str,
    to_version: &str,
    relaunch: bool,
) -> anyhow::Result<()> {
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::process::CommandExt;

    let mut out = std::io::stdout();
    writeln!(out, "Updating ref {from_version} -> {to_version}...")?;
    out.flush()?;
    if !relaunch {
        return Ok(());
    }

    let exe = std::env::current_exe()?;
    let orig_id = std::fs::metadata(&exe)
        .ok()
        .map(|m| (m.dev(), m.ino(), m.modified().ok()));
    let instances_dir = ref_proto::instances_dir().ok();
    let started_wait = ref_proto::now_ms();
    let start_instant = std::time::Instant::now();
    let deadline = start_instant + Duration::from_secs(15);

    while std::time::Instant::now() < deadline {
        let binary_replaced = std::fs::metadata(&exe)
            .ok()
            .map(|m| (m.dev(), m.ino(), m.modified().ok()))
            .is_some_and(|cur| orig_id.as_ref() != Some(&cur));
        let server_ready = instances_dir
            .as_deref()
            .is_some_and(|dir| has_fresh_instance(dir, to_version, started_wait));
        if server_ready && (binary_replaced || start_instant.elapsed() >= Duration::from_secs(3)) {
            break;
        }
        std::thread::sleep(Duration::from_millis(150));
    }

    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let err = std::process::Command::new(&exe).args(args).exec();
    Err(anyhow::anyhow!("failed to reload {}: {err}", exe.display()))
}

#[cfg(unix)]
fn has_fresh_instance(dir: &std::path::Path, target_version: &str, started_wait_ms: i64) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(raw) = std::fs::read(p) else {
            continue;
        };
        let Ok(info) = serde_json::from_slice::<ref_proto::InstanceInfo>(&raw) else {
            continue;
        };
        if !ref_sys::pid_alive(info.pid) {
            continue;
        }
        if info.version == target_version || info.started_at >= started_wait_ms.saturating_sub(2000)
        {
            return true;
        }
    }
    false
}

#[cfg(not(unix))]
fn handle_update_relaunch(
    from_version: &str,
    to_version: &str,
    _relaunch: bool,
) -> anyhow::Result<()> {
    let mut out = std::io::stdout();
    writeln!(
        out,
        "Updating ref {from_version} -> {to_version}. Re-run `ref` after update completes to resume your session."
    )?;
    out.flush()?;
    Ok(())
}

/// Clears the screen and forces a full repaint (without the cursor-position query that
/// `Terminal::clear` performs, which some PTYs never answer).
fn full_clear(t: &mut Terminal<CrosstermBackend<std::io::Stdout>>) -> std::io::Result<()> {
    let (w, h) = crossterm::terminal::size()?;
    t.resize(ratatui::layout::Rect::new(0, 0, w, h))
}

/// Handles `first` and the backend frames already queued, so a burst renders once.
fn drain_net_events(
    app: &mut App,
    first: net::NetEvent,
    rx: &mut mpsc::UnboundedReceiver<net::NetEvent>,
) {
    app.on_net(first);
    for _ in 0..MAX_COALESCED_NET_EVENTS {
        let Ok(e) = rx.try_recv() else {
            break;
        };
        app.on_net(e);
    }
}

/// Runs the TUI; returns the exit-screen text to print after the terminal is restored.
async fn run(
    mock: bool,
    target: BackendTarget,
    source: BackendSource,
    message_window_size: usize,
    prefs_warn: Option<String>,
    cwd: String,
    plan: InitPlan,
) -> anyhow::Result<ExitAction> {
    let (out_tx, out_rx) = mpsc::unbounded_channel();
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let client = if mock {
        tokio::spawn(mock::run(cwd.clone(), out_rx, ev_tx));
        Client::new(out_tx)
    } else {
        let (ctrl_tx, ctrl_rx) = mpsc::unbounded_channel();
        tokio::spawn(net::run_with_control(
            target.clone(),
            cwd.clone(),
            out_rx,
            ctrl_rx,
            ev_tx,
        ));
        Client::with_control(out_tx, ctrl_tx)
    };

    let mut app = App::new(client, cwd, plan)
        .with_backend(target, source)
        .with_message_window_size(message_window_size);
    if let Some(w) = prefs_warn {
        app.toasts.warn(w);
    }
    let mut terminal = Terminal::new(CrosstermBackend::new(std::io::stdout()))?;
    full_clear(&mut terminal)?;
    let mut events = EventStream::new();
    let mut last_draw = std::time::Instant::now() - FIRST_DRAW_DELAY;

    loop {
        if app.run_editor {
            app.run_editor = false;
            // Stop the terminal reader thread so it doesn't steal the editor's input.
            drop(events);
            let initial = app.editor.text.clone();
            if let Some(t) = run_external_editor(&initial)? {
                app.editor.set_text(&t);
            }
            events = EventStream::new();
            full_clear(&mut terminal)?;
            app.dirty = true;
        }

        if app.force_clear {
            app.force_clear = false;
            full_clear(&mut terminal)?;
            app.dirty = true;
        }

        if app.quit {
            break;
        }

        let interval = app.frame_interval();
        // Animation frames are due relative to the last draw, so a stream of input / network
        // events (each re-creating the sleep below) can never starve the spinners.
        if let Some(iv) = interval
            && last_draw.elapsed() >= iv
        {
            app.dirty = true;
        }

        if app.dirty {
            // Cap at ~60fps.
            let since = last_draw.elapsed();
            if since >= MIN_FRAME_INTERVAL {
                // Advance scroll easing once per drawn frame.
                for v in app.views.values_mut() {
                    v.chat.step_anim();
                }
                terminal.draw(|f| render::draw(f, &mut app))?;
                last_draw = std::time::Instant::now();
                app.dirty = false;
                app.schedule_history_window();
                let title = app.terminal_title();
                if app.last_title.as_deref() != Some(title.as_str()) {
                    execute!(std::io::stdout(), crossterm::terminal::SetTitle(&title))?;
                    app.last_title = Some(title);
                }
            }
        }

        let wait = if app.dirty {
            MIN_FRAME_INTERVAL.saturating_sub(last_draw.elapsed())
        } else {
            interval
                .map(|iv| iv.saturating_sub(last_draw.elapsed()).max(MIN_WAIT))
                .unwrap_or(IDLE_WAIT)
        };

        tokio::select! {
            ev = events.next() => {
                match ev {
                    Some(Ok(e)) => input::handle(&mut app, e),
                    Some(Err(_)) | None => break,
                }
            }
            ev = ev_rx.recv() => {
                match ev {
                    Some(first) => drain_net_events(&mut app, first, &mut ev_rx),
                    None => break,
                }
            }
            _ = tokio::time::sleep(wait) => {
                if interval.is_some() {
                    app.dirty = true;
                }
            }
        }
        app.housekeeping();
    }
    if let Some((from_version, to_version, relaunch)) = app.pending_update_relaunch.take() {
        if app.last_title.is_some() {
            execute!(std::io::stdout(), crossterm::terminal::SetTitle(""))?;
        }
        return Ok(ExitAction::UpdateApplying {
            from_version,
            to_version,
            relaunch,
        });
    }

    // Detach politely (server counts frontends; idle-timeout handles the rest).
    if let Some(sid) = app.current.clone() {
        app.client
            .notify(ref_proto::Request::Detach { session_id: sid });
        tokio::time::sleep(DETACH_GRACE).await;
    }

    if app.last_title.is_some() {
        execute!(std::io::stdout(), crossterm::terminal::SetTitle(""))?;
    }
    Ok(ExitAction::Normal(app.epilogue()))
}

#[cfg(test)]
mod start_dir_tests {
    use super::start_dir;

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
        assert!(!start_dir(Some(".")).unwrap().starts_with(r"\\?\"));
        let manifest = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
        assert!(start_dir(Some(manifest)).is_err(), "a file is no directory");
        assert!(start_dir(Some("/no/such/ref-dir")).is_err());
    }
}
