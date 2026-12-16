//! The RDP drive grant: denied until one folder is chosen, never exported,
//! never inherited by a copy and dropped with the profile it belonged to.
use std::fs;

use ptsr_model::{PasswordChange, ProfileDraft, Protocol};
use ptsr_profiles::{Error, Store};

const SHARES: &str = "rdp-shares-v1.json";

fn fixture() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("ptsr-rdp-share-")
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
fn read_only_folder_grant_survives_restart_without_writable_fallback() {
    use ptsr_model::rdp::DriveAccess;
    let tmp = fixture();
    let chosen = tmp.path().join("chosen");
    fs::create_dir(&chosen).unwrap();
    let grants = tmp.path().join(SHARES);
    let mut store = Store::open(tmp.path()).unwrap();
    let id = store.save_profile(rdp(), PasswordChange::Clear).unwrap().id;
    store.set_rdp_share(&id, &chosen).unwrap();
    let writable = fs::read(&grants).unwrap();
    store.set_rdp_read_only_folder(&id, &chosen).unwrap();
    drop(store);
    let saved = fs::read(&grants).unwrap();
    let mut store = Store::open(tmp.path()).unwrap();
    assert_eq!(
        store.rdp_grant(&id).unwrap(),
        Some((chosen.canonicalize().unwrap(), DriveAccess::ReadOnlyFolder))
    );
    assert_eq!(store.rdp_share(&id).unwrap(), None);
    assert_eq!(store.rdp_file(&id).unwrap(), None);
    let mut edit = rdp();
    edit.id = Some(id.clone());
    edit.port += 1;
    assert!(matches!(
        store.save_profiles(vec![edit]),
        Err(Error::RdpShareActive)
    ));
    assert_eq!(fs::read(&grants).unwrap(), saved);
    store.set_rdp_share(&id, &chosen).unwrap();
    assert_eq!(fs::read(&grants).unwrap(), writable);
    drop(store);
    for (field, value) in [
        ("single_file", serde_json::json!(true)),
        ("read_only_directory", serde_json::json!("invalid")),
        ("mode", serde_json::json!("unknown")),
    ] {
        let mut data: serde_json::Value = serde_json::from_slice(&saved).unwrap();
        assert_eq!(data["entries"][0]["read_only_directory"], true);
        data["entries"][0][field] = value;
        let invalid = serde_json::to_vec(&data).unwrap();
        fs::write(&grants, &invalid).unwrap();
        assert!(Store::open(tmp.path()).is_err());
        assert_eq!(fs::read(&grants).unwrap(), invalid);
    }
}

#[test]
fn single_file_grant_keeps_its_kind_across_restart_and_replacement() {
    let tmp = fixture();
    let chosen = tmp.path().join("one.txt");
    fs::write(&chosen, b"one").unwrap();
    let canonical = fs::canonicalize(&chosen).unwrap();
    let mut store = Store::open(tmp.path()).unwrap();
    let p = store.save_profile(rdp(), PasswordChange::Clear).unwrap();
    store.set_rdp_file(&p.id, &chosen).unwrap();
    assert!(store.set_rdp_share(&p.id, &chosen).is_err());
    assert!(store.set_rdp_file(&p.id, tmp.path()).is_err());
    drop(store);
    fs::remove_file(&chosen).unwrap();
    let mut store = Store::open(tmp.path()).unwrap();
    assert_eq!(store.rdp_file(&p.id).unwrap().as_ref(), Some(&canonical));
    fs::create_dir(&chosen).unwrap();
    assert_eq!(store.rdp_share(&p.id).unwrap(), None);
    assert_eq!(store.rdp_file(&p.id).unwrap(), Some(canonical));
    let mut edit = rdp();
    edit.id = Some(p.id.clone());
    edit.port += 1;
    assert!(matches!(
        store.save_profiles(vec![edit]),
        Err(Error::RdpShareActive)
    ));
    store.clear_rdp_share(&p.id).unwrap();
    assert_eq!(store.rdp_file(&p.id).unwrap(), None);
    store.set_rdp_share(&p.id, &chosen).unwrap();
    assert!(
        !fs::read_to_string(tmp.path().join(SHARES))
            .unwrap()
            .contains("single_file")
    );
}

#[test]
fn text_sharing_requires_a_separate_save_after_changing_destination() {
    let tmp = fixture();
    let mut store = Store::open(tmp.path()).unwrap();
    let mut edit = rdp();
    edit.rdp_options.clipboard.to_remote = true;
    edit.rdp_options.clipboard.to_local = true;
    let p = store
        .save_profile(edit.clone(), PasswordChange::Clear)
        .unwrap();
    assert!(!p.has_password && store.rdp_grant(&p.id).unwrap().is_none());
    edit.id = Some(p.id.clone());
    let mut other = rdp();
    other.name = "Neighbor".into();
    let peer = store
        .save_profile(other.clone(), PasswordChange::Clear)
        .unwrap();
    other.id = Some(peer.id.clone());
    other.tags.push("valid".into());
    let before = store.snapshot();
    let disk = || fs::read(tmp.path().join("profiles-v1.json")).unwrap();
    let original = disk();
    let mut moved = edit.clone();
    moved.port += 1;
    let mut host = edit.clone();
    host.host = "other.invalid".into();
    host.rdp_options.clipboard.to_local = false;
    let mut user = edit.clone();
    user.username = "another".into();
    user.rdp_options.clipboard.to_remote = false;
    let mut routed = edit.clone();
    routed.gateway = Some(ptsr_model::GatewayRef::from_profile(&peer));
    for changed in [moved.clone(), host, user, routed] {
        assert!(matches!(
            store.save_profile(changed.clone(), PasswordChange::Clear),
            Err(Error::RdpTextSharingActive)
        ));
        assert!(matches!(
            store.save_profiles(vec![other.clone(), changed]),
            Err(Error::RdpTextSharingActive)
        ));
        assert_eq!(store.snapshot(), before);
        assert_eq!(disk(), original);
    }
    edit.tags.push("ok".into());
    let saved = store.save_profiles(vec![other, edit]).unwrap();
    assert_eq!(saved[1].rdp_options.clipboard, p.rdp_options.clipboard);
    moved.rdp_options.clipboard = Default::default();
    store
        .save_profile(moved.clone(), PasswordChange::Clear)
        .unwrap();
    moved.rdp_options.clipboard.to_local = true;
    let granted = store.save_profile(moved, PasswordChange::Keep).unwrap();
    drop(store);
    let reopened = Store::open(tmp.path()).unwrap();
    assert_eq!(reopened.snapshot().profiles, [granted, saved[0].clone()]);
}

#[test]
fn changing_a_shared_destination_requires_revocation_even_without_a_password() {
    let tmp = fixture();
    let chosen = tmp.path().join("chosen");
    fs::create_dir(&chosen).unwrap();
    let canonical = fs::canonicalize(&chosen).unwrap();
    let mut store = Store::open(tmp.path()).unwrap();
    let p = store.save_profile(rdp(), PasswordChange::Clear).unwrap();
    assert!(!p.has_password);
    store.set_rdp_share(&p.id, &chosen).unwrap();
    let mut edit = rdp();
    edit.id = Some(p.id.clone());
    edit.tags.push("kept".into());
    let mut other = rdp();
    other.name = "Other".into();
    let peer = store
        .save_profile(other.clone(), PasswordChange::Clear)
        .unwrap();
    let mut routed = edit.clone();
    routed.gateway = Some(ptsr_model::GatewayRef::from_profile(&peer));
    other.id = Some(peer.id);
    other.port += 1;
    store.save_profiles(vec![edit.clone()]).unwrap();
    let before = store.snapshot().profiles;
    let disk = || ["profiles-v1.json", SHARES].map(|f| fs::read(tmp.path().join(f)).unwrap());
    let original = disk();
    drop(store);
    let mut store = Store::open(tmp.path()).unwrap();
    let mut moved = edit.clone();
    moved.port += 1;
    let mut host = edit.clone();
    host.host = "other.invalid".into();
    let mut user = edit.clone();
    user.username = "another".into();
    let mut protocol = edit.clone();
    protocol.protocol = Protocol::Ssh;
    for changed in [moved.clone(), host, user, protocol, routed] {
        assert!(matches!(
            store.save_profile(changed.clone(), PasswordChange::Clear),
            Err(Error::RdpShareActive)
        ));
        assert!(matches!(
            store.save_profiles(vec![other.clone(), changed]),
            Err(Error::RdpShareActive)
        ));
        assert_eq!(store.snapshot().profiles, before);
        assert_eq!(disk(), original);
        assert_eq!(store.rdp_share(&p.id).unwrap().as_ref(), Some(&canonical));
    }
    drop(store);
    let mut store = Store::open(tmp.path()).unwrap();
    assert_eq!(store.snapshot().profiles, before);
    assert_eq!(store.rdp_share(&p.id).unwrap(), Some(canonical));
    store.clear_rdp_share(&p.id).unwrap();
    let saved = store.save_profiles(vec![other, moved.clone()]).unwrap();
    assert_eq!(saved[0].port, moved.port);
    assert_eq!(saved[1].port, moved.port);
    assert_eq!(saved[1].tags, edit.tags);
    assert_eq!(store.rdp_share(&p.id).unwrap(), None);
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
