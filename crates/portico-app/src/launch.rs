use crate::start;
use anyhow::{Result, anyhow, bail};
use portico_model::Event;
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::mpsc,
    thread,
};
const USAGE: &str = "Portico (Rust)\n  portico [--profile-dir <absolute local directory>]\n  portico --recover-draft <absolute .dpapi file> <new absolute plaintext file>\n  portico --list-drafts <absolute profile directory>\n  portico --delete-draft <absolute draft file> --confirm\n  portico --version | --help\n";
enum Action {
    Run(PathBuf),
    Recover(PathBuf, PathBuf),
    List(PathBuf),
    Delete(PathBuf),
    Help,
    Version,
}
fn default_home() -> Result<PathBuf> {
    #[cfg(windows)]
    {
        Ok(PathBuf::from(
            std::env::var_os("LOCALAPPDATA").ok_or_else(|| anyhow!("LOCALAPPDATA is not set"))?,
        )
        .join("Portico-Rust")
        .join("profile"))
    }
    #[cfg(not(windows))]
    {
        let base = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
            .ok_or_else(|| anyhow!("No user data directory"))?;
        Ok(base.join("portico-rust/profile"))
    }
}
fn validate_local_absolute(path: &Path, label: &str) -> Result<()> {
    if !path.is_absolute() {
        bail!("Absolute path required for {label}");
    }
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        match path.components().next() {
            Some(Component::Prefix(p))
                if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) => {}
            _ => bail!("Local disk path required for {label} (no UNC or device paths)"),
        }
    }
    Ok(())
}
fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Action> {
    let mut args = args.into_iter();
    match (args.next(), args.next(), args.next()) {
        // --recover-draft <src> <dst>
        (Some(a), Some(s), Some(d)) if a == "--recover-draft" && args.next().is_none() => {
            let (s, d) = (PathBuf::from(s), PathBuf::from(d));
            validate_local_absolute(&s, "source draft")?;
            validate_local_absolute(&d, "destination file")?;
            Ok(Action::Recover(s, d))
        }
        // --list-drafts <profile-dir>
        (Some(a), Some(p), None) if a == "--list-drafts" => {
            let p = PathBuf::from(p);
            validate_local_absolute(&p, "profile directory")?;
            Ok(Action::List(p))
        }
        // --delete-draft <file> --confirm
        (Some(a), Some(p), Some(c))
            if a == "--delete-draft" && c == "--confirm" && args.next().is_none() =>
        {
            let p = PathBuf::from(p);
            validate_local_absolute(&p, "draft file")?;
            Ok(Action::Delete(p))
        }
        // no args → default home
        (None, None, None) => Ok(Action::Run(default_home()?)),
        // --version / --help
        (Some(a), None, None) if a == "--version" => Ok(Action::Version),
        (Some(a), None, None) if a == "--help" || a == "-h" => Ok(Action::Help),
        // --profile-dir <dir>
        (Some(a), Some(p), None) if a == "--profile-dir" => {
            let p = PathBuf::from(p);
            validate_local_absolute(&p, "profile directory")?;
            Ok(Action::Run(p))
        }
        _ => bail!("Invalid arguments. {USAGE}"),
    }
}
fn secure_dir(path: &Path) -> Result<()> {
    if !path.is_absolute() {
        bail!("Invalid profile directory");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)?;
        let m = std::fs::symlink_metadata(path)?;
        if !m.is_dir() || (m.mode() & 0o077) != 0 {
            bail!("The profile directory must be private (0700)");
        }
    }
    Ok(())
}
fn show_start_failure(message: String) {
    eprintln!("{message}");
    let (tx, commands) = mpsc::channel();
    let (events, rx) = mpsc::channel();
    let _ = events.send(Event::Notice(message.clone()));
    let sink = thread::spawn(move || {
        while commands.recv().is_ok() {
            if events.send(Event::Notice(message.clone())).is_err() {
                break;
            }
        }
    });
    let _ = portico_desktop::run(tx, rx);
    let _ = sink.join();
}
pub fn desktop_entry(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    let action = match parse(args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    match action {
        Action::Recover(src, dst) => match portico_profiles::Store::recover_editor_copy(&src, &dst)
        {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("Recovery failed (original draft kept): {e}");
                ExitCode::FAILURE
            }
        },
        Action::List(path) => match portico_profiles::Store::list_editor_copies(&path) {
            Ok(rows) => {
                for p in rows {
                    println!("{}", p.display());
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("{e}");
                ExitCode::FAILURE
            }
        },
        Action::Delete(path) => match portico_profiles::Store::delete_editor_copy(&path) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("{e}");
                ExitCode::FAILURE
            }
        },
        Action::Help => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        Action::Version => {
            println!("{}", portico_model::build_label());
            ExitCode::SUCCESS
        }
        Action::Run(path) => {
            let (tx, rx, backend) = match secure_dir(&path).and_then(|_| start(&path)) {
                Ok(v) => v,
                Err(e) => {
                    show_start_failure(format!(
                        "Профиль не открыт, данные не сброшены / Profile not opened, existing data kept: {e}"
                    ));
                    return ExitCode::FAILURE;
                }
            };
            let view = portico_desktop::run_with(tx, rx, Some(path.join("journals")));
            let result = backend.join();
            if let Err(err) = view {
                eprintln!("Portico window: {err}");
                return ExitCode::FAILURE;
            }
            if let Err(err) = result {
                eprintln!("Portico backend: {err}");
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn audit_paths_require_absolute_disk_syntax_before_io() {
        let local = r"C:\qa\file.dpapi";
        for p in [
            r"\\example.invalid\share\draft.dpapi",
            r"\\?\UNC\example.invalid\share\a",
            r"\\.\pipe\fixture",
            r"Z:relative",
            r"relative",
        ] {
            for args in [
                vec!["--profile-dir", p],
                vec!["--list-drafts", p],
                vec!["--delete-draft", p, "--confirm"],
                vec!["--recover-draft", p, local],
                vec!["--recover-draft", local, p],
            ] {
                assert!(parse(args.into_iter().map(OsString::from)).is_err());
            }
        }
        for p in [local, r"\\?\C:\qa\draft.dpapi"] {
            assert!(matches!(
                parse(["--recover-draft".into(), p.into(), local.into()]),
                Ok(Action::Recover(..))
            ));
        }
    }
    #[test]
    fn no_unknown_or_implicit_argument() {
        assert!(parse(["--profile-dir".into(), "relative-folder".into()]).is_err());
        assert!(parse(["--pass".into(), "not-a-feature".into()]).is_err());
        assert!(parse(["--version".into(), "extra".into()]).is_err());
        assert!(matches!(parse(["--help".into()]), Ok(Action::Help)));
    }
}
