//! Offline maintenance entry point. No free-form command, registry path or removal target.
use std::process::ExitCode;

#[cfg(not(windows))]
fn main() -> ExitCode {
    ExitCode::FAILURE
}

#[cfg(windows)]
fn main() -> ExitCode {
    cli::main()
}

#[cfg(windows)]
mod cli {
    use std::collections::BTreeMap;
    use std::ffi::OsString;
    use std::io::{self, Write};
    use std::path::PathBuf;
    use std::process::ExitCode;

    use ref_win_install::txn::{self, Action, Report};
    use ref_win_install::{ErrorKind, MaintenanceError, R, preflight};

    const VERBS: &[&str] = &[
        "inspect",
        "preflight",
        "init",
        "entries-plan",
        "entries-commit",
        "entries-shortcuts",
        "entries-read",
        "check",
        "recover",
        "remove-plan",
        "remove-execute",
    ];

    enum Command {
        Inspect {
            archive: PathBuf,
            manifest: PathBuf,
            tag: String,
            version: String,
            target: String,
        },
        Preflight {
            app: PathBuf,
            portable: bool,
            create_root: bool,
        },
        Installed(Action),
    }

    fn invalid() -> MaintenanceError {
        MaintenanceError::new(ErrorKind::Arguments, "none")
    }

    struct Args(BTreeMap<String, String>);

    impl Args {
        fn value(&mut self, name: &str) -> R<String> {
            self.0.remove(name).ok_or_else(invalid)
        }

        fn bit(&mut self, name: &str) -> R<bool> {
            match self.value(name)?.as_str() {
                "0" => Ok(false),
                "1" => Ok(true),
                _ => Err(invalid()),
            }
        }

        fn path(&mut self, name: &str) -> R<PathBuf> {
            let raw = self.value(name)?;
            let path = PathBuf::from(&raw);
            let clean = raw.strip_prefix(r"\\?\").unwrap_or(&raw).as_bytes();
            if !path.is_absolute()
                || clean.len() < 4
                || !clean[0].is_ascii_alphabetic()
                || clean[1] != b':'
                || clean[2] != b'\\'
                || raw.contains('/')
            {
                return Err(invalid());
            }
            Ok(path)
        }
    }

    fn parse(cmd: &str, mut args: impl Iterator<Item = OsString>) -> R<Command> {
        let mut options = Args(BTreeMap::new());
        while let Some(option) = args.next() {
            let key = option.into_string().map_err(|_| invalid())?;
            if !key.starts_with("--") || key.contains('=') || options.0.contains_key(&key) {
                return Err(invalid());
            }
            let value =
                if cmd == "preflight" && matches!(key.as_str(), "--portable" | "--create-root") {
                    String::new()
                } else {
                    args.next()
                        .and_then(|s| s.into_string().ok())
                        .filter(|s| !s.is_empty() && !s.starts_with("--") && !s.starts_with('@'))
                        .ok_or_else(invalid)?
                };
            options.0.insert(key, value);
        }
        let command = match cmd {
            "inspect" => Command::Inspect {
                archive: options.path("--archive")?,
                manifest: options.path("--manifest")?,
                tag: options.value("--package-version")?,
                version: options.value("--display-version")?,
                target: options.value("--target")?,
            },
            "preflight" => Command::Preflight {
                app: options.path("--app")?,
                portable: options.0.remove("--portable").is_some(),
                create_root: options.0.remove("--create-root").is_some(),
            },
            _ => Command::Installed(match cmd {
                "init" => Action::Init {
                    archive: options.path("--archive")?,
                    manifest: options.path("--manifest")?,
                    uninstaller: options.path("--uninstaller")?,
                    created: options.bit("--created-app")?,
                },
                "entries-plan" => {
                    let added = options.bit("--added")?;
                    let existed = options.bit("--path-existed")?;
                    let sep = options.bit("--added-separator")?;
                    if !added && (existed || sep) {
                        return Err(invalid());
                    }
                    Action::Plan {
                        added,
                        existed,
                        sep,
                    }
                }
                "entries-commit" => Action::Commit(options.bit("--added")?),
                "entries-shortcuts" => Action::Shortcuts {
                    desktop: options.bit("--desktop")?,
                    menu: options.bit("--menu")?,
                },
                "entries-read" => Action::Read,
                "check" => Action::Check,
                "recover" => Action::Recover,
                "remove-plan" => Action::RemovePlan,
                "remove-execute" => Action::RemoveExecute,
                _ => return Err(invalid()),
            }),
        };
        if !options.0.is_empty() {
            return Err(invalid());
        }
        Ok(command)
    }

    fn run(command: Command) -> R<Report> {
        match command {
            Command::Inspect {
                archive,
                manifest,
                tag,
                version,
                target,
            } => {
                txn::write_manifest(&archive, &manifest, target, tag, version)?;
                Ok(Report::default())
            }
            Command::Preflight {
                app,
                portable,
                create_root,
            } => {
                let created = preflight(&app, portable, create_root)?;
                Ok(Report {
                    created,
                    ..Report::default()
                })
            }
            Command::Installed(action) => txn::maintain(action),
        }
    }

    fn encode(command: &str, result: R<Report>) -> (u8, String) {
        use ErrorKind::*;
        let (code, field, os, report) = match result {
            Ok(report) => (0, "none", 0, report),
            Err(error) => {
                let (code, default) = match error.kind {
                    Arguments => (10, "none"),
                    Identity => (11, "identity"),
                    Busy => (12, "work"),
                    UnsafePath => (13, "root"),
                    Conflict => (14, "app"),
                    Capacity => (15, "app"),
                    InvalidPackage => (16, "archive"),
                    Registry => (17, "registry"),
                    Io => (18, "work"),
                    NeedsRecovery => (19, "state"),
                };
                let field = match error.stage {
                    "root" | "app" | "portable" | "archive" | "manifest" | "uninstaller"
                    | "identity" | "registry" | "path" | "desktop" | "menu" | "state" | "work" => {
                        error.stage
                    }
                    _ => default,
                };
                let mut report = Report::default();
                if let Some((id, created)) = error.binding() {
                    report.id = Some(id);
                    report.created = created;
                }
                (code, field, error.code.unwrap_or_default() as u32, report)
            }
        };
        let id = report
            .id
            .map_or_else(|| "-".to_owned(), |id| id.to_string());
        let line = format!(
            "REFMAINT1 cmd={command} code={code} field={field} id={id} created={} added={} existed={} sep={} desktop={} menu={} kept={} pending={} os={os}",
            report.created as u8,
            report.added as u8,
            report.existed as u8,
            report.sep as u8,
            report.desktop as u8,
            report.menu as u8,
            report.kept,
            report.pending as u8,
        );
        (code, line)
    }

    pub fn main() -> ExitCode {
        let mut args = std::env::args_os().skip(1);
        let raw = args.next();
        let cmd = raw
            .as_deref()
            .and_then(|s| s.to_str())
            .filter(|s| VERBS.contains(s))
            .unwrap_or("invalid");
        let (code, line) = encode(cmd, parse(cmd, args).and_then(run));
        if writeln!(io::stdout().lock(), "{line}").is_err() {
            return ExitCode::from(18);
        }
        ExitCode::from(code)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn reject_ambient_overrides() {
            for (cmd, args) in [
                ("remove-execute", "--app C:\\other"),
                ("check", "--root x"),
                ("init", "@file"),
                ("entries-commit", "--added 1 --added 1"),
                (
                    "entries-plan",
                    "--added 0 --path-existed 1 --added-separator 0",
                ),
                ("entries-shortcuts", "--desktop 2 --menu 0"),
                ("recover", "--key=other"),
                ("preflight", "--app ref --create-root"),
                ("preflight", "--app C:\\ref --portable 0"),
            ] {
                assert!(parse(cmd, args.split_whitespace().map(OsString::from)).is_err());
            }
            assert!(
                parse(
                    "preflight",
                    ["--portable", "--app", r"D:\应用 工具\ref"]
                        .into_iter()
                        .map(OsString::from)
                )
                .is_ok()
            );
        }

        #[test]
        fn fixed_report() -> R<()> {
            let (code, line) = encode("init", Err(invalid()));
            assert_eq!(code, 10);
            assert_eq!(
                line,
                "REFMAINT1 cmd=init code=10 field=none id=- created=0 added=0 existed=0 sep=0 desktop=0 menu=0 kept=0 pending=0 os=0"
            );

            let mut error = MaintenanceError::new(ErrorKind::Io, "state");
            error.path = Some("not for stdout".into());
            error.code = Some(5);
            let (code, line) = encode("entries-commit", Err(error));
            assert_eq!(code, 18);
            assert_eq!(
                line,
                "REFMAINT1 cmd=entries-commit code=18 field=state id=- created=0 added=0 existed=0 sep=0 desktop=0 menu=0 kept=0 pending=0 os=5"
            );
            Ok(())
        }
    }
}
