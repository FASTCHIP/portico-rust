//! The RDP drive grant: denied until one folder is chosen, never exported,
//! never inherited by a copy and dropped with the profile it belonged to.
use std::fs;

use portico_model::{PasswordChange, ProfileDraft, Protocol};
use portico_profiles::{Error, Store};

const SHARES: &str = "rdp-shares-v1.json";

fn fixture() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("portico-rdp-share-")
        .tempdir()
        .unwrap()
}

fn rdp() -> ProfileDraft {
    ProfileDraft {
        icon: None,
        resolution: Default::default(),
        rdp_options: Default::default(),
        gateway: None,
        id: None,
        name: "Рабочий стол".into(),
        folder: "Сеансы/Лаборатория".into(),
        protocol: Protocol::Rdp,
        host: "rdp.invalid".into(),
        port: 3389,
        username: "user".into(),
        tags: Vec::new(),
    }
}

#[test]
fn a_share_exists_only_after_an_explicit_choice() {
    let tmp = fixture();
    let chosen = tmp.path().join("chosen");
    fs::create_dir(&chosen).unwrap();
    let canonical = fs::canonicalize(&chosen).unwrap();
    let mut s = Store::open(tmp.path()).unwrap();
    let p = s.save_profile(rdp(), PasswordChange::Clear).unwrap();
    // Deny by default: a saved profile carries no consent and creates no file.
    assert!(s.rdp_share(&p.id).unwrap().is_none());
    assert!(!tmp.path().join(SHARES).exists());
    s.set_rdp_share(&p.id, &chosen).unwrap();
    assert_eq!(s.rdp_share(&p.id).unwrap(), Some(canonical.clone()));
    // The choice is on disk for the next instance, in its own file.
    drop(s);
    let s = Store::open(tmp.path()).unwrap();
    assert_eq!(s.rdp_share(&p.id).unwrap(), Some(canonical));
    assert!(tmp.path().join(SHARES).exists());
    // A local path never travels inside portable metadata.
    let export = serde_json::to_string(&s.export_metadata().unwrap()).unwrap();
    assert!(!export.contains("chosen"), "export leaked the local path");
}

#[test]
fn a_share_is_refused_for_a_missing_file_relative_path_or_other_protocol() {
    let tmp = fixture();
    let chosen = tmp.path().join("chosen");
    fs::create_dir(&chosen).unwrap();
    let file = tmp.path().join("plain.txt");
    fs::write(&file, b"x").unwrap();
    let mut s = Store::open(tmp.path()).unwrap();
    let p = s.save_profile(rdp(), PasswordChange::Clear).unwrap();
    assert!(matches!(
        s.set_rdp_share(&p.id, &tmp.path().join("absent")),
        Err(Error::InvalidInput(_))
    ));
    assert!(matches!(
        s.set_rdp_share(&p.id, &file),
        Err(Error::InvalidInput(_))
    ));
    assert!(matches!(
        s.set_rdp_share(&p.id, std::path::Path::new("relative/dir")),
        Err(Error::InvalidInput(_))
    ));
    assert!(s.rdp_share(&p.id).unwrap().is_none());
    // An SSH profile cannot be given a disk: the channel does not exist there.
    let mut ssh = rdp();
    ssh.protocol = Protocol::Ssh;
    ssh.port = 22;
    ssh.host = "ssh.invalid".into();
    let other = s.save_profile(ssh, PasswordChange::Clear).unwrap();
    assert!(s.set_rdp_share(&other.id, &chosen).is_err());
    // An unknown identity is refused instead of creating a row nobody can revoke.
    assert!(s.rdp_share("no-such-profile").unwrap().is_none());
    assert!(s.set_rdp_share("no-such-profile", &chosen).is_err());
}

#[test]
fn a_copy_starts_refused_and_deleting_the_profile_drops_the_grant() {
    let tmp = fixture();
    let chosen = tmp.path().join("chosen");
    fs::create_dir(&chosen).unwrap();
    let mut s = Store::open(tmp.path()).unwrap();
    let p = s.save_profile(rdp(), PasswordChange::Clear).unwrap();
    s.set_rdp_share(&p.id, &chosen).unwrap();
    let copy = s.duplicate_profile(&p.id).unwrap();
    assert!(
        s.rdp_share(&copy.id).unwrap().is_none(),
        "copy inherited consent"
    );
    // Revocation is recorded, not forgotten: the file survives with no rows.
    s.clear_rdp_share(&p.id).unwrap();
    assert!(s.rdp_share(&p.id).unwrap().is_none());
    assert!(
        fs::read_to_string(tmp.path().join(SHARES))
            .unwrap()
            .contains("\"entries\":[]")
    );
    // Grant, then delete: no row may outlive the profile it was given for.
    s.set_rdp_share(&p.id, &chosen).unwrap();
    s.delete_profile(&p.id).unwrap();
    let raw = fs::read_to_string(tmp.path().join(SHARES)).unwrap();
    assert!(!raw.contains(&p.id), "a grant survived its profile");
    drop(s);
    let s = Store::open(tmp.path()).unwrap();
    assert!(!s.snapshot().profiles.iter().any(|x| x.id == p.id));
    assert!(s.rdp_share(&p.id).unwrap().is_none());
}

#[test]
fn a_hand_edited_grant_file_is_a_corrupt_store_not_a_wider_permission() {
    let tmp = fixture();
    let chosen = tmp.path().join("chosen");
    fs::create_dir(&chosen).unwrap();
    let mut s = Store::open(tmp.path()).unwrap();
    let p = s.save_profile(rdp(), PasswordChange::Clear).unwrap();
    s.set_rdp_share(&p.id, &chosen).unwrap();
    drop(s);
    let path = tmp.path().join(SHARES);
    let good = fs::read_to_string(&path).unwrap();
    let root = fs::canonicalize(&chosen).unwrap();
    let row = serde_json::json!({ "profile": p.id, "root": root.to_string_lossy() });
    for bad in [
        // A relative root cannot be honoured and is not silently resolved.
        serde_json::json!({ "version": 1, "entries": [{ "profile": p.id, "root": "chosen" }] })
            .to_string(),
        // Two rows for one profile would make "which folder" ambiguous.
        serde_json::json!({ "version": 1, "entries": [row.clone(), row.clone()] }).to_string(),
        serde_json::json!({ "version": 2, "entries": [] }).to_string(),
        "{\"version\":1,\"entries\":[],\"extra\":1}".to_owned(),
        "{\"version\":1,\"entries\":[{\"profile\":\"\",\"root\":\"x\"}]}".to_owned(),
    ] {
        fs::write(&path, &bad).unwrap();
        assert!(
            matches!(Store::open(tmp.path()), Err(Error::InvalidStore)),
            "edited grant file was accepted: {bad}"
        );
    }
    fs::write(&path, &good).unwrap();
    let s = Store::open(tmp.path()).unwrap();
    assert!(s.rdp_share(&p.id).unwrap().is_some());
}
