use crate::start;
use anyhow::{Result, anyhow, bail};
use ptsr_model::Event;
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::mpsc,
    thread,
};
const USAGE: &str = "PTSR\n  ptsr [--profile-dir <absolute local directory>]\n  ptsr --recover-draft <absolute .dpapi file> <new absolute plaintext file>\n  ptsr --list-drafts <absolute profile directory>\n  ptsr --delete-draft <absolute draft file> --confirm\n  ptsr --list-rdp-pins <absolute profile directory> [--full]\n  ptsr --forget-rdp-pin <absolute profile directory> <host> <port> <SHA256:hex> --confirm\n  ptsr --set-rdp-share <absolute profile directory> <profile id> <absolute folder>\n  ptsr --clear-rdp-share <absolute profile directory> <profile id> --confirm\n  ptsr --diagnostics <absolute profile directory>\n  ptsr --version | --help\n";
enum Action {
    Run(PathBuf),
    Recover(PathBuf, PathBuf),
    List(PathBuf),
    Delete(PathBuf),
    Diagnostics(PathBuf),
    ListPins {
        dir: PathBuf,
        full: bool,
    },
    ForgetPin {
        dir: PathBuf,
        host: String,
        port: u16,
        fingerprint: String,
    },
    SetShare {
        dir: PathBuf,
        id: String,
        folder: PathBuf,
    },
    ClearShare {
        dir: PathBuf,
        id: String,
    },
    Help,
    Version,
}
fn default_home() -> Result<PathBuf> {
    #[cfg(windows)]
    {
        let base = PathBuf::from(
            std::env::var_os("LOCALAPPDATA").ok_or_else(|| anyhow!("LOCALAPPDATA is not set"))?,
        );
        Ok(base.join("PTSR/profile"))
    }
    #[cfg(not(windows))]
    {
        let base = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
            .ok_or_else(|| anyhow!("No user data directory"))?;
        Ok(base.join("ptsr/profile"))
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
/// Normalize a user-supplied SHA-256 fingerprint to the store's own form:
/// `SHA256:` followed by 64 lowercase hex digits. Uppercase hex is accepted
/// because it is the same value; anything else is a usage error, not a store
/// decision, so a typo never rewrites a trust file.
fn normalized_pin(fp: &str) -> Result<String> {
    let body = fp
        .strip_prefix("SHA256:")
        .or_else(|| fp.strip_prefix("sha256:"))
        .ok_or_else(|| anyhow!("Fingerprint must be SHA256:<64 hex>"))?;
    let body = body.to_ascii_lowercase();
    if body.len() != 64
        || !body
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        bail!("Fingerprint must be SHA256:<64 hex>");
    }
    Ok(format!("SHA256:{body}"))
}
/// Host shape accepted by the profile store; checked here so a typo is a usage
/// error rather than a lookup miss.
fn checked_host(host: &str) -> Result<String> {
    if host.is_empty()
        || host.len() > 255
        || !host.bytes().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b':' | b'[' | b']' | b'-')
        })
    {
        bail!("Host must be non-empty and contain only letters, digits, . _ : [ ] -");
    }
    Ok(host.to_owned())
}
/// A profile id as the store writes it: a lowercase hyphenated UUID version 4.
/// Checked here so a typo is refused as an argument instead of being looked up.
fn checked_profile_id(id: &str) -> Result<String> {
    let bytes = id.as_bytes();
    if bytes.len() != 36
        || !bytes
            .iter()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b) || *b == b'-')
        || ![8, 13, 18, 23].iter().all(|i| bytes[*i] == b'-')
    {
        bail!("Profile id must be a lowercase hyphenated UUID");
    }
    Ok(id.to_owned())
}
fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Action> {
    let args: Vec<OsString> = args.into_iter().collect();
    match args.as_slice() {
        // no args → default home
        [] => Ok(Action::Run(default_home()?)),
        // --version / --help
        [a] if a == "--version" => Ok(Action::Version),
        [a] if a == "--help" || a == "-h" => Ok(Action::Help),
        // --profile-dir <dir>
        [a, p] if a == "--profile-dir" => {
            let p = PathBuf::from(p);
            validate_local_absolute(&p, "profile directory")?;
            Ok(Action::Run(p))
        }
        // --list-drafts <profile-dir>
        [a, p] if a == "--list-drafts" => {
            let p = PathBuf::from(p);
            validate_local_absolute(&p, "profile directory")?;
            Ok(Action::List(p))
        }
        // --diagnostics <profile-dir>
        [a, p] if a == "--diagnostics" => {
            let p = PathBuf::from(p);
            validate_local_absolute(&p, "profile directory")?;
            Ok(Action::Diagnostics(p))
        }
        // --list-rdp-pins <profile-dir> [--full]
        [a, p] if a == "--list-rdp-pins" => {
            let p = PathBuf::from(p);
            validate_local_absolute(&p, "profile directory")?;
            Ok(Action::ListPins {
                dir: p,
                full: false,
            })
        }
        [a, p, f] if a == "--list-rdp-pins" && f == "--full" => {
            let p = PathBuf::from(p);
            validate_local_absolute(&p, "profile directory")?;
            Ok(Action::ListPins { dir: p, full: true })
        }
        // --recover-draft <src> <dst>
        [a, s, d] if a == "--recover-draft" => {
            let (s, d) = (PathBuf::from(s), PathBuf::from(d));
            validate_local_absolute(&s, "source draft")?;
            validate_local_absolute(&d, "destination file")?;
            Ok(Action::Recover(s, d))
        }
        // --delete-draft <file> --confirm
        [a, p, c] if a == "--delete-draft" && c == "--confirm" => {
            let p = PathBuf::from(p);
            validate_local_absolute(&p, "draft file")?;
            Ok(Action::Delete(p))
        }
        // --forget-rdp-pin <dir> <host> <port> <fingerprint> --confirm
        [a, p, h, port, fp, c] if a == "--forget-rdp-pin" && c == "--confirm" => {
            let p = PathBuf::from(p);
            validate_local_absolute(&p, "profile directory")?;
            let host = checked_host(&h.to_string_lossy())?;
            let port: u16 = port
                .to_string_lossy()
                .parse()
                .map_err(|_| anyhow!("Port must be a number from 1 to 65535"))?;
            if port == 0 {
                bail!("Port must be a number from 1 to 65535");
            }
            let fingerprint = normalized_pin(&fp.to_string_lossy())?;
            Ok(Action::ForgetPin {
                dir: p,
                host,
                port,
                fingerprint,
            })
        }
        // --set-rdp-share <dir> <profile id> <absolute folder>
        [a, p, id, folder] if a == "--set-rdp-share" => {
            let (p, folder) = (PathBuf::from(p), PathBuf::from(folder));
            validate_local_absolute(&p, "profile directory")?;
            validate_local_absolute(&folder, "shared folder")?;
            let id = checked_profile_id(&id.to_string_lossy())?;
            Ok(Action::SetShare { dir: p, id, folder })
        }
        // --clear-rdp-share <dir> <profile id> --confirm
        [a, p, id, c] if a == "--clear-rdp-share" && c == "--confirm" => {
            let p = PathBuf::from(p);
            validate_local_absolute(&p, "profile directory")?;
            let id = checked_profile_id(&id.to_string_lossy())?;
            Ok(Action::ClearShare { dir: p, id })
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
/// Eight leading and four trailing hex digits of a `SHA256:` fingerprint,
/// grouped by bytes. The middle of the value never reaches a screen or a log
/// line; the full form is printed only when the user asks for `--full` to
/// compare it with an administrator.
fn mask_pin(fingerprint: &str) -> String {
    let hex = fingerprint.strip_prefix("SHA256:").unwrap_or(fingerprint);
    if hex.len() != 64 {
        return "SHA256:invalid".to_owned();
    }
    let group = |s: &str| {
        s.as_bytes()
            .chunks(2)
            .map(|c| std::str::from_utf8(c).unwrap_or("??"))
            .collect::<Vec<_>>()
            .join(":")
    };
    format!("SHA256:{}…{}", group(&hex[..8]), group(&hex[60..]))
}
/// Rows for the security command: one line per pin, sorted by host and port,
/// tab separated. Masked by default; an empty store prints nothing.
fn pins_report(dir: &Path, full: bool) -> Result<String> {
    if !dir.is_dir() {
        bail!("Profile directory not found: {}", dir.display());
    }
    let store = ptsr_profiles::Store::open(dir)?;
    let mut out = String::new();
    for (host, port, fingerprint) in store.rdp_pins()? {
        let shown = if full {
            fingerprint
        } else {
            mask_pin(&fingerprint)
        };
        out.push_str(&format!("{host}\t{port}\t{shown}\n"));
    }
    Ok(out)
}
/// The security report the CLI prints: what is configured, never what it holds.
///
/// Only the presence of stored credentials is reported. The two trust stores
/// are independent even when an SSH and an RDP profile share an endpoint.
fn diagnostics_report(dir: &Path) -> Result<String> {
    use ptsr_model::{Protocol, pins};

    if !dir.is_dir() {
        bail!("Profile directory not found");
    }
    let store = ptsr_profiles::Store::open(dir)?;
    let snapshot = store.snapshot();
    let rdp = store.rdp_pins()?;
    let ssh = store.ssh_pins()?;
    let mut rows = Vec::with_capacity(snapshot.profiles.len());
    for profile in &snapshot.profiles {
        // Both Store lists are sorted by the exact host and numeric port.
        let lookup = |entries: &[(String, u16, String)], mask: fn(&str) -> String| {
            entries
                .binary_search_by(|(host, port, _)| {
                    (host, *port).cmp(&(&profile.host, profile.port))
                })
                .ok()
                .map(|i| mask(&entries[i].2))
        };
        let (protocol, pin) = match profile.protocol {
            Protocol::Ssh => ("ssh", lookup(&ssh, pins::mask_ssh)),
            Protocol::Telnet => ("telnet", None),
            Protocol::Rdp => ("rdp", lookup(&rdp, pins::mask)),
        };
        rows.push(ptsr_model::diagnostics::Row {
            kind: "profile",
            protocol,
            host_masked: ptsr_model::diagnostics::mask_host(&profile.host),
            port: profile.port,
            stored_auth: profile.has_password,
            pin_masked: pin,
        });
    }
    let label = ptsr_model::build_label();
    let platform = format!("{} {}", std::env::consts::OS, std::env::consts::ARCH);
    let profiles = snapshot.profiles.len().to_string();
    let folders = snapshot.folders.len().to_string();
    // Only the counts are public. Neither names nor filesystem errors belong here.
    let drafts = match store.draft_inventory() {
        Ok(inventory) => {
            let used = inventory.used();
            let limit = ptsr_model::DraftInventory::LIMIT;
            let room = if used < limit { "yes" } else { "no" };
            format!(
                "used={used} limit={limit} protected={} legacy={} ignored={} room={room}",
                inventory.protected.len(),
                inventory.legacy,
                inventory.ignored
            )
        }
        Err(_) => "unavailable".to_owned(),
    };
    Ok(ptsr_model::diagnostics::render(
        &[
            ("app", &label),
            ("platform", &platform),
            ("profiles", &profiles),
            ("folders", &folders),
            ("rdp_pins", &rdp.len().to_string()),
            ("ssh_pins", &ssh.len().to_string()),
            ("drafts", &drafts),
        ],
        &rows,
        ptsr_model::diagnostics::MAX_LINES,
    ))
}
/// Revoke exactly one pin. The store itself refuses a stale row, a missing row
/// and a malformed fingerprint, so the command cannot widen the blast radius.
fn forget_pin(dir: &Path, host: &str, port: u16, fingerprint: &str) -> Result<()> {
    if !dir.is_dir() {
        bail!("Profile directory not found: {}", dir.display());
    }
    let mut store = ptsr_profiles::Store::open(dir)?;
    store.forget_rdp_pin(host, port, fingerprint)?;
    Ok(())
}
/// Record one explicit folder choice for one RDP profile. The store canonicalizes
/// the path and refuses a relative path, a plain file and an unknown identity, so
/// this command cannot grant more than one existing directory; the volume name is
/// the same fixed one the session announces.
fn set_share(dir: &Path, id: &str, folder: &Path) -> Result<()> {
    if !dir.is_dir() {
        bail!("Profile directory not found: {}", dir.display());
    }
    if !folder.is_absolute() {
        bail!("The shared folder must be an absolute path");
    }
    let mut store = ptsr_profiles::Store::open(dir)?;
    store.set_rdp_share(id, folder)?;
    let root = store
        .rdp_share(id)?
        .ok_or_else(|| anyhow!("The folder choice was not recorded"))?;
    println!("{}\t{}", ptsr_profiles::RDP_SHARE_DOS_NAME, root.display());
    Ok(())
}
/// Revoke the grant. A profile without one is not an error: the decision on disk
/// stays as it was, which is what the caller asked for.
fn clear_share(dir: &Path, id: &str) -> Result<()> {
    if !dir.is_dir() {
        bail!("Profile directory not found: {}", dir.display());
    }
    let mut store = ptsr_profiles::Store::open(dir)?;
    store.clear_rdp_share(id)?;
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
    let _ = ptsr_desktop::run(tx, rx);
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
        Action::Recover(src, dst) => match ptsr_profiles::Store::recover_editor_copy(&src, &dst) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("Recovery failed (original draft kept): {e}");
                ExitCode::FAILURE
            }
        },
        Action::List(path) => match ptsr_profiles::Store::list_editor_copies(&path) {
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
        Action::Delete(path) => match ptsr_profiles::Store::delete_editor_copy(&path) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("{e}");
                ExitCode::FAILURE
            }
        },
        Action::Diagnostics(dir) => match diagnostics_report(&dir) {
            Ok(report) => {
                print!("{report}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("{e}");
                ExitCode::FAILURE
            }
        },
        Action::ListPins { dir, full } => match pins_report(&dir, full) {
            Ok(report) => {
                print!("{report}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("{e}");
                ExitCode::FAILURE
            }
        },
        Action::ForgetPin {
            dir,
            host,
            port,
            fingerprint,
        } => match forget_pin(&dir, &host, port, &fingerprint) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("{e}");
                ExitCode::FAILURE
            }
        },
        Action::SetShare { dir, id, folder } => match set_share(&dir, &id, &folder) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("{e}");
                ExitCode::FAILURE
            }
        },
        Action::ClearShare { dir, id } => match clear_share(&dir, &id) {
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
            println!("{}", ptsr_model::build_label());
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
            let view = ptsr_desktop::run_with(tx, rx, Some(path.join("journals")));
            let result = backend.join();
            if let Err(err) = view {
                eprintln!("PTSR window: {err}");
                return ExitCode::FAILURE;
            }
            if let Err(err) = result {
                eprintln!("PTSR backend: {err}");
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
    const PIN_A: &str = "SHA256:00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
    const PIN_B: &str = "SHA256:ffeeddccbbaa99887766554433221100ffeeddccbbaa99887766554433221100";
    fn scratch_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ptsr-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
    #[test]
    fn pin_commands_refuse_bad_input_before_touching_a_store() {
        let dir = scratch_dir("pins-parse");
        let d = dir.to_string_lossy().into_owned();
        for args in [
            vec!["--forget-rdp-pin", &d, "host", "3389", PIN_A],
            vec!["--forget-rdp-pin", &d, "host", "3389", PIN_A, "yes"],
            vec!["--forget-rdp-pin", &d, "", "3389", PIN_A, "--confirm"],
            vec!["--forget-rdp-pin", &d, "ho st", "3389", PIN_A, "--confirm"],
            vec!["--forget-rdp-pin", &d, "host", "0", PIN_A, "--confirm"],
            vec!["--forget-rdp-pin", &d, "host", "65536", PIN_A, "--confirm"],
            vec!["--forget-rdp-pin", &d, "host", "abc", PIN_A, "--confirm"],
            vec!["--forget-rdp-pin", &d, "host", "3389", "0011", "--confirm"],
            vec![
                "--forget-rdp-pin",
                &d,
                "host",
                "3389",
                PIN_A,
                "--confirm",
                "extra",
            ],
            vec!["--list-rdp-pins", "relative", "--full"],
        ] {
            assert!(parse(args.into_iter().map(OsString::from)).is_err(), "{d}");
        }
        let upper = PIN_A.to_uppercase();
        let ok = parse(
            ["--forget-rdp-pin", &d, "host", "3389", &upper, "--confirm"]
                .into_iter()
                .map(OsString::from),
        );
        // Uppercase hex is the same value, so it is normalized rather than
        // refused: the store only ever sees `SHA256:` plus lowercase hex.
        assert!(matches!(
            ok,
            Ok(Action::ForgetPin { ref fingerprint, .. }) if fingerprint == PIN_A
        ));
        let ok = parse(
            ["--forget-rdp-pin", &d, "host", "3389", PIN_A, "--confirm"]
                .into_iter()
                .map(OsString::from),
        );
        assert!(matches!(ok, Ok(Action::ForgetPin { port: 3389, .. })));
    }
    #[test]
    fn share_commands_refuse_bad_paths_a_foreign_id_and_a_missing_confirm() {
        let dir = scratch_dir("share-parse");
        let d = dir.to_string_lossy().into_owned();
        let uuid = "00000000-0000-4000-8000-000000000000";
        for args in [
            vec!["--set-rdp-share", &d, uuid],
            vec!["--set-rdp-share", "relative", uuid, &d],
            vec!["--set-rdp-share", &d, "not-a-uuid", &d],
            vec!["--set-rdp-share", &d, uuid, "relative"],
            vec!["--clear-rdp-share", &d, uuid],
            vec!["--clear-rdp-share", &d, uuid, "yes"],
            vec!["--clear-rdp-share", "relative", uuid, "--confirm"],
            vec!["--clear-rdp-share", &d, "not-a-uuid", "--confirm"],
        ] {
            assert!(
                parse(args.clone().into_iter().map(OsString::from)).is_err(),
                "{args:?}"
            );
        }
        let ok = parse(
            ["--set-rdp-share", &d, uuid, &d]
                .into_iter()
                .map(OsString::from),
        );
        assert!(matches!(ok, Ok(Action::SetShare { ref id, .. }) if id == uuid));
        let ok = parse(
            ["--clear-rdp-share", &d, uuid, "--confirm"]
                .into_iter()
                .map(OsString::from),
        );
        assert!(matches!(ok, Ok(Action::ClearShare { ref id, .. }) if id == uuid));
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn a_share_is_recorded_only_for_an_existing_folder_and_can_be_revoked() {
        let dir = scratch_dir("share-cli");
        let folder = scratch_dir("share-cli-folder");
        let plain = dir.join("plain.txt");
        std::fs::write(&plain, b"not a folder").unwrap();
        let id = {
            let mut store = ptsr_profiles::Store::open(&dir).unwrap();
            store
                .save_profile(
                    ptsr_model::ProfileDraft {
                        icon: None,
                        resolution: Default::default(),
                        rdp_options: Default::default(),
                        gateway: None,
                        tags: Vec::new(),
                        id: None,
                        name: "QA Share".to_owned(),
                        folder: String::new(),
                        protocol: ptsr_model::Protocol::Rdp,
                        host: "localhost".to_owned(),
                        port: 3389,
                        username: "synthetic".to_owned(),
                    },
                    ptsr_model::PasswordChange::Clear,
                )
                .unwrap()
                .id
        };
        let grant_file = |dir: &Path| {
            std::fs::read_dir(dir).unwrap().any(|entry| {
                entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with("rdp-shares")
            })
        };
        // Nothing is granted by default, and every refusal leaves no file behind.
        assert!(!grant_file(&dir));
        assert!(set_share(&dir, &id, &plain).is_err());
        assert!(set_share(&dir, &id, &dir.join("absent")).is_err());
        assert!(set_share(&dir, &id, Path::new("relative")).is_err());
        assert!(set_share(&dir, "00000000-0000-4000-8000-000000000000", &folder).is_err());
        assert!(!grant_file(&dir));
        // Revoking a profile without a grant is not an error and writes nothing.
        clear_share(&dir, &id).unwrap();
        assert!(!grant_file(&dir));
        set_share(&dir, &id, &folder).unwrap();
        let canonical = std::fs::canonicalize(&folder).unwrap();
        {
            let store = ptsr_profiles::Store::open(&dir).unwrap();
            assert_eq!(store.rdp_share(&id).unwrap(), Some(canonical));
        }
        // The grant survives a reopen, and the revoke is on disk as well.
        clear_share(&dir, &id).unwrap();
        {
            let store = ptsr_profiles::Store::open(&dir).unwrap();
            assert_eq!(store.rdp_share(&id).unwrap(), None);
        }
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&folder);
    }
    #[test]
    fn pin_mask_shows_eight_and_four_digits_and_hides_the_middle() {
        let mask = mask_pin(PIN_A);
        assert_eq!(mask, "SHA256:00:11:22:33…ee:ff");
        assert!(!mask.contains("44556677"));
        assert!(!mask.contains(&PIN_A[7..]));
        assert_eq!(mask_pin("SHA256:short"), "SHA256:invalid");
    }
    #[test]
    fn a_missing_profile_directory_is_refused_instead_of_created() {
        let dir = scratch_dir("pins-missing");
        let missing = dir.join("not-a-profile");
        assert!(pins_report(&missing, false).is_err());
        assert!(forget_pin(&missing, "host", 3389, PIN_A).is_err());
        assert!(
            !missing.exists(),
            "read-only commands must not create a profile"
        );
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn pins_are_listed_sorted_masked_and_revoked_one_at_a_time() {
        let dir = scratch_dir("pins-cli");
        {
            let mut store = ptsr_profiles::Store::open(&dir).unwrap();
            store.pin_rdp_leaf("b.example", 3389, PIN_B).unwrap();
            store.pin_rdp_leaf("a.example", 3390, PIN_A).unwrap();
        }
        let masked = pins_report(&dir, false).unwrap();
        let lines: Vec<&str> = masked.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].starts_with("a.example\t3390\tSHA256:00:11:22:33…ee:ff"));
        assert!(lines[1].starts_with("b.example\t3389\tSHA256:ff:ee:dd:cc…11:00"));
        let full = pins_report(&dir, true).unwrap();
        assert!(full.contains(PIN_A) && full.contains(PIN_B));
        // A stale row is refused: the pin is still there and the neighbour is
        // untouched.
        assert!(forget_pin(&dir, "a.example", 3390, PIN_B).is_err());
        assert_eq!(pins_report(&dir, true).unwrap().lines().count(), 2);
        forget_pin(&dir, "a.example", 3390, PIN_A).unwrap();
        let left = pins_report(&dir, true).unwrap();
        assert_eq!(left.lines().count(), 1);
        assert!(left.contains("b.example"));
        assert!(forget_pin(&dir, "a.example", 3390, PIN_A).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn diagnostics_report_masks_every_value_and_reads_no_password() {
        let dir = scratch_dir("diag-cli");
        {
            let mut store = ptsr_profiles::Store::open(&dir).unwrap();
            let draft = ptsr_model::ProfileDraft {
                icon: None,
                resolution: Default::default(),
                rdp_options: Default::default(),
                gateway: None,
                tags: Vec::new(),
                id: None,
                name: "Проект Лира".to_owned(),
                folder: String::new(),
                protocol: ptsr_model::Protocol::Rdp,
                host: "srv01.corp.example.lan".to_owned(),
                port: 3389,
                username: "operator17".to_owned(),
            };
            store
                .save_profile(
                    draft,
                    ptsr_model::PasswordChange::New(ptsr_model::SecretText::new(
                        "Pw-marker-42".to_owned(),
                    )),
                )
                .unwrap();
            store
                .pin_rdp_leaf("srv01.corp.example.lan", 3389, PIN_A)
                .unwrap();
        }
        let report = diagnostics_report(&dir).unwrap();
        assert!(report.starts_with(ptsr_model::diagnostics::HEADER));
        assert!(report.contains("items: 1"), "{report}");
        assert!(
            report.contains("s***.c***.e***.lan:3389 stored_auth=yes"),
            "{report}"
        );
        assert!(report.contains("pin=SHA256:00:11:22:33…ee:ff"), "{report}");
        let local = dir.to_string_lossy().into_owned();
        for forbidden in [
            "Проект",
            "operator17",
            "Pw-marker-42",
            "srv01",
            "corp",
            "example.lan",
            PIN_A,
            local.as_str(),
        ] {
            assert!(!report.contains(forbidden), "{forbidden} leaked: {report}");
        }
        assert!(!report.contains("password="));
        // The same store always produces the same bytes, and a missing profile
        // directory is refused instead of being created.
        assert_eq!(report, diagnostics_report(&dir).unwrap());
        let missing = dir.join("not-a-profile");
        assert!(diagnostics_report(&missing).is_err());
        assert!(!missing.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
