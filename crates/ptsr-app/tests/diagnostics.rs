#![cfg(feature = "desktop")]

use ptsr_model::{PasswordChange, ProfileDraft, Protocol, SecretText};
use ptsr_profiles::Store;
use std::{collections::BTreeMap, ffi::OsString, fs, path::Path, process::Command};

const HOST: &str = "fixture.private.test";
const SSH: &str = "SHA256:tLW2t7i5uru8vb6/wMHCw8TFxsfIycrLzM3Oz9DR0tM";
const NEIGHBOR: &str = "SHA256:2tvc3d7f4OHi4+Tl5ufo6err7O3u7/Dx8vP09fb3+Pk";
const RDP: &str = "SHA256:00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

fn files(dir: &Path) -> BTreeMap<OsString, Vec<u8>> {
    fs::read_dir(dir)
        .unwrap()
        .map(|e| {
            let entry = e.unwrap();
            (entry.file_name(), fs::read(entry.path()).unwrap())
        })
        .collect()
}

fn diagnostics(dir: &Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_ptsr"))
        .arg("--diagnostics")
        .arg(dir)
        .output()
        .unwrap()
}

#[test]
fn diagnostics_missing_directory_is_private() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("private-location");
    let output = diagnostics(&dir);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(!dir.exists());
    assert_eq!(output.stderr, b"Profile directory not found\n");
}

#[test]
fn diagnostics_separates_protocols_across_restarts() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("private-location");
    seed_profiles(&dir);
    check_report(&dir, 0, 2);

    let mut store = Store::open(&dir).unwrap();
    store.pin_ssh_key(HOST, 4001, NEIGHBOR).unwrap();
    store.pin_ssh_key(HOST, 4000, SSH).unwrap();
    drop(store);
    check_report(&dir, 2, 2);

    let mut store = Store::open(&dir).unwrap();
    store.forget_rdp_pin(HOST, 4000, RDP).unwrap();
    store.forget_rdp_pin(HOST, 4002, RDP).unwrap();
    drop(store);
    check_report(&dir, 2, 0);

    // Revoking the shared port must not lose or misapply the adjacent key.
    Store::open(&dir)
        .unwrap()
        .forget_ssh_pin(HOST, 4000, SSH)
        .unwrap();
    check_report(&dir, 1, 0);
}

fn seed_profiles(dir: &Path) {
    let mut store = Store::open(dir).unwrap();
    for (protocol, port) in [
        (Protocol::Telnet, 4000),
        (Protocol::Ssh, 4001),
        (Protocol::Ssh, 4000),
        (Protocol::Rdp, 4000),
    ] {
        let draft = ProfileDraft {
            id: None,
            name: format!("Private-{protocol:?}-{port}"),
            folder: String::new(),
            protocol,
            host: HOST.into(),
            port,
            username: "private-user".into(),
            icon: None,
            resolution: Default::default(),
            rdp_options: Default::default(),
            gateway: None,
            tags: Vec::new(),
        };
        let change = if cfg!(windows) && protocol == Protocol::Rdp {
            PasswordChange::New(SecretText::new("synthetic-marker".into()))
        } else {
            PasswordChange::Clear
        };
        store.save_profile(draft, change).unwrap();
    }
    // One trust entry without any corresponding profile must still count.
    store.pin_rdp_leaf(HOST, 4002, RDP).unwrap();
    store.pin_rdp_leaf(HOST, 4000, RDP).unwrap();
}

fn check_report(dir: &Path, ns: usize, nr: usize) {
    let store = Store::open(dir).unwrap();
    assert_eq!(store.ssh_pins().unwrap().len(), ns);
    assert_eq!(store.rdp_pins().unwrap().len(), nr);
    drop(store);
    let before = files(dir);
    assert!(repeated_report(dir) == expected(ns, nr, EMPTY));
    assert!(files(dir) == before);
    println!("ssh_pins={ns} rdp_pins={nr} exact stdout twice, stderr empty, files unchanged");
}

const EMPTY: &str = "used=0 limit=32 protected=0 legacy=0 ignored=0 room=yes";

fn repeated_report(dir: &Path) -> Vec<u8> {
    let read = || {
        let output = diagnostics(dir);
        assert_eq!(output.status.code(), Some(0));
        assert!(output.stderr.is_empty());
        output.stdout
    };
    let first = read();
    assert!(read() == first);
    first
}

fn expected(ns: usize, nr: usize, quota: &str) -> Vec<u8> {
    let auth = if cfg!(windows) { "yes" } else { "no" };
    let cert = if nr > 0 {
        " pin=SHA256:00:11:22:33…ee:ff"
    } else {
        ""
    };
    let key = if ns == 2 {
        " pin=SHA256:tLW2t7i5…R0tM"
    } else {
        ""
    };
    let neighbor = if ns > 0 {
        " pin=SHA256:2tvc3d7f…3+Pk"
    } else {
        ""
    };
    format!(
        "ptsr-diagnostics 1\napp: {}\nplatform: {} {}\n\
            profiles: 4\nfolders: 0\nrdp_pins: {nr}\nssh_pins: {ns}\ndrafts: {quota}\nitems: 4\n\
            - profile rdp f***.p***.test:4000 stored_auth={auth}{cert}\n\
            - profile ssh f***.p***.test:4000 stored_auth=no{key}\n\
            - profile ssh f***.p***.test:4001 stored_auth=no{neighbor}\n\
            - profile telnet f***.p***.test:4000 stored_auth=no\ntruncated: no\n",
        ptsr_model::build_label(),
        std::env::consts::OS,
        std::env::consts::ARCH
    )
    .into_bytes()
}

#[cfg(windows)]
#[test]
fn diagnostics_reports_quota_without_opening_drafts() {
    use std::os::windows::fs::OpenOptionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("private-location");
    seed_profiles(&dir);
    let book = files(&dir);
    let copies = dir.join("editor-recovery");
    let absent = repeated_report(&dir);
    assert!(files(&dir) == book);
    fs::create_dir(&copies).unwrap();
    for i in 0..31 {
        fs::write(copies.join(format!("draft-legacy{i}.txt")), [i]).unwrap();
    }
    fs::write(copies.join("unrelated.txt"), b"private-marker").unwrap();
    let locked_report = || {
        let before = files(&copies);
        let locks: Vec<_> = before
            .keys()
            .map(|name| {
                let path = copies.join(name);
                let handle = fs::File::options()
                    .read(true)
                    .share_mode(0)
                    .open(&path)
                    .unwrap();
                assert!(fs::File::open(path).is_err());
                handle
            })
            .collect();
        let report = repeated_report(&dir);
        drop(locks);
        assert!(files(&copies) == before);
        report
    };
    let partial = locked_report();
    let original = files(&copies);
    let protected = Store::open(&dir)
        .unwrap()
        .save_editor_recovery(b"synthetic draft")
        .unwrap();
    let full = locked_report();
    assert!(absent != full, "absent and full quota reports identical");
    let check = |report: &[u8], quota: &str| {
        assert!(report == expected(0, 2, quota));
        println!("quota {quota}: exact stdout twice, exit=0, stderr empty");
    };
    check(&absent, EMPTY);
    check(
        &partial,
        "used=31 limit=32 protected=0 legacy=31 ignored=1 room=yes",
    );
    check(
        &full,
        "used=32 limit=32 protected=1 legacy=31 ignored=1 room=no",
    );
    fs::write(copies.join("draft-extra.txt"), b"extra").unwrap();
    let over = locked_report();
    check(
        &over,
        "used=33 limit=32 protected=1 legacy=32 ignored=1 room=no",
    );
    assert!(protected.is_file());
    for (name, bytes) in original {
        assert!(fs::read(copies.join(name)).unwrap() == bytes);
    }
    let held = tmp.path().join("held");
    fs::rename(&copies, &held).unwrap();
    assert!(files(&dir) == book);
    fs::write(&copies, b"not a directory").unwrap();
    let lock = fs::File::options()
        .read(true)
        .share_mode(0)
        .open(&copies)
        .unwrap();
    check(&repeated_report(&dir), "unavailable");
    drop(lock);
    assert_eq!(fs::read(&copies).unwrap(), b"not a directory");
    fs::rename(&copies, tmp.path().join("sentinel")).unwrap();
    assert!(files(&dir) == book);
    fs::rename(held, &copies).unwrap();
    assert!(locked_report() == over);
    println!("quota retry exact; locked bodies, original bytes and book unchanged");
}
