use std::{
    fs,
    path::{Path, PathBuf},
};

use portico_model::{PasswordChange, ProfileDraft, Protocol};
use portico_profiles::{
    Error, Store,
    adapter::{ExportFormat, ImportFormat, preview_import_file},
};
use serde_json::{Value, json};

const PINS: &str = "ssh-pins-v1.json";
const KEY: &str = "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
const SECRET: &str = "never-retain-secret-marker";

fn fixture() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("portico-adapter-test-")
        .tempdir()
        .unwrap()
}

fn write(root: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = root.join(name);
    fs::write(&path, bytes).unwrap();
    path
}

#[test]
fn imported_rdp_domain_user_can_save_a_manual_password_and_resolution_then_reopen() {
    use portico_model::{SecretText, rdp::Resolution};
    let tmp = fixture();
    let root = tmp.path();
    let path = write(
        root,
        "bookmarks.ini",
        b"[Bookmarks]\nQA=#42#4%127.0.0.1%3389%LAB\\tester\n",
    );
    let preview = preview_import_file(&path, ImportFormat::MobaBookmarks).unwrap();
    let mut store = Store::open(&root.join("store")).unwrap();
    assert_eq!(
        store.apply_import_preview(&preview, &[0], false).unwrap(),
        1
    );
    let p = store.snapshot().profiles.remove(0);
    assert!(!p.has_password);
    assert_eq!(p.username, r"LAB\tester");
    let id = p.id.clone();
    let draft = ProfileDraft {
        id: Some(p.id),
        name: p.name,
        folder: p.folder,
        protocol: p.protocol,
        gateway: None,
        icon: None,
        resolution: Resolution::FullHd,
        rdp_options: portico_model::rdp::Options {
            strict_name: true,
            depth: portico_model::rdp::Depth::Bpp16,
            ..Default::default()
        },
        host: p.host,
        port: p.port,
        username: p.username,
        tags: Vec::new(),
    };
    store
        .save_profile(
            draft,
            PasswordChange::New(SecretText::new("temporary-fixture".into())),
        )
        .unwrap();
    drop(store);
    let store = Store::open(&root.join("store")).unwrap();
    let p = store.snapshot().profiles.remove(0);
    assert!(p.has_password);
    assert_eq!(p.resolution, Resolution::FullHd);
    assert!(p.rdp_options.strict_name);
    assert_eq!(p.rdp_options.depth, portico_model::rdp::Depth::Bpp16);
    assert!(
        store
            .with_transport_password(&id, Protocol::Rdp, &p.host, p.port, &p.username, |v| v
                == Some("temporary-fixture"))
            .unwrap()
    );
}
#[test]
fn legacy_whitelist_is_independent_of_secret_options_and_selection_is_atomic() {
    let tmp = fixture();
    let root = tmp.path();
    let session = json!({
        "id": "legacy-id-ignored", "name": "Тест $(echo text)", "folder": "Группа\\Подгруппа",
        "protocol": "ssh", "cfg": {"auth": "key", "host": "legacy.invalid", "port": "0022", "username": "DOMAIN\\%USERNAME%"}
    });
    let mut tainted = session.clone();
    tainted["cfg"]["password"] = format!("enc2:{SECRET}").into();
    tainted["cfg"]["privateKeyPath"] = format!("target/{SECRET}").into();
    tainted["cfg"]["jump"] = json!({"host": "jump.invalid", "password": SECRET});
    tainted["cfg"]["pin"] = SECRET.into();
    tainted["cfg"]["rdpCardLogin"] = true.into();
    tainted["macro"] = SECRET.into();
    tainted["accountPick"] = SECRET.into();
    let mut rdp = json!({"name":"desktop", "protocol":"rdp", "cfg":{"host":"rdp.invalid", "port":3389,"auth":"password", "rdpCardLogin":true,"password":SECRET}});
    let bare = write(
        root,
        "bare.json",
        &serde_json::to_vec(&json!([session])).unwrap(),
    );
    let bundle = |sessions: Vec<Value>| json!({"format":"portico-sessions-v1", "sessions":sessions, "folders":["Пустая"], "pins":[SECRET], "accounts":[SECRET]});
    let full = write(
        root,
        "bundle.json",
        &serde_json::to_vec(&bundle(vec![tainted, rdp.clone()])).unwrap(),
    );
    let pristine = fs::read(&full).unwrap();
    let p0 = preview_import_file(&bare, ImportFormat::PorticoJson).unwrap();
    let p = preview_import_file(&full, ImportFormat::PorticoJson).unwrap();
    assert_eq!(p.rows()[0], p0.rows()[0]);
    assert_eq!(
        p.source_folders().iter().collect::<Vec<_>>(),
        vec!["Пустая"]
    );
    assert_eq!(p.skipped(), 0);
    assert_eq!(
        serde_json::to_value(p.rows()).unwrap(),
        json!([
            {"name":"Тест $(echo text)","folder":"Группа/Подгруппа","protocol":"ssh","host":"legacy.invalid","port":22,"username":"DOMAIN\\%USERNAME%"},
            {"name":"desktop","folder":"","protocol":"rdp","host":"rdp.invalid","port":3389,"username":""}
        ])
    );
    assert!(!format!("{p:?}").contains(SECRET));
    let store_path = root.join("store");
    let mut store = Store::open(&store_path).unwrap();
    assert_eq!(store.apply_import_preview(&p, &[], false).unwrap(), 0);
    let db = store_path.join("profiles-v1.json");
    assert!(!db.exists());
    store.pin_ssh_key("legacy.invalid", 22, KEY).unwrap();
    let pins_before = fs::read(store_path.join(PINS)).unwrap();
    assert!(matches!(
        store.apply_import_preview(&p, &[0, 2], true),
        Err(Error::InvalidInput(_))
    ));
    assert!(!db.exists());
    assert_eq!(store.apply_import_preview(&p, &[0, 0], false).unwrap(), 1);
    let s = store.snapshot();
    assert_eq!(s.profiles.len(), 1);
    assert!(s.accounts.is_empty());
    assert!(!s.profiles[0].has_password);
    assert!(!s.folders.contains(&"Пустая".to_owned()));
    assert_ne!(s.profiles[0].id, "legacy-id-ignored");
    let stored = fs::read(&db).unwrap();
    // Applying a captured preview should not re-read the input, even if it has changed.
    assert_eq!(fs::read(&full).unwrap(), pristine);
    rdp["cfg"]["host"] = "replacement.invalid".into();
    fs::write(&full, serde_json::to_vec(&bundle(vec![rdp])).unwrap()).unwrap();
    assert_eq!(store.apply_import_preview(&p, &[0], false).unwrap(), 0);
    assert_eq!(fs::read(&db).unwrap(), stored);
    assert_eq!(store.apply_import_preview(&p, &[1, 0], true).unwrap(), 1);
    let final_snapshot = store.snapshot();
    assert_eq!(final_snapshot.profiles[1].host, "rdp.invalid");
    assert!(final_snapshot.profiles.iter().all(|r| !r.has_password));
    assert!(final_snapshot.folders.contains(&"Пустая".to_owned()));
    assert_eq!(fs::read(store_path.join(PINS)).unwrap(), pins_before);
    assert!(
        !String::from_utf8(fs::read(&db).unwrap())
            .unwrap()
            .contains(SECRET)
    );
    drop(store);
    let mut store = Store::open(&store_path).unwrap();
    assert_eq!(store.apply_import_preview(&p, &[0, 1], true).unwrap(), 0);
    assert_eq!(store.snapshot(), final_snapshot);
}

#[test]
fn source_style_moba_bookmarks_only_across_encodings() {
    let tmp = fixture();
    // This uses the pinned parser's #icon#kind%host%port%user layout, incl. late SubRep.
    let fixture = format!(
        "[Passwords]\r\nWrong=#11#0%password.invalid%22%{SECRET}\r\n[Bookmarks]\r\nЯ=#12#7%ssh.invalid%%user%{SECRET}#ignored\r\nUnsupported=#3#2%file.invalid%%user\r\nSubRep=Team\\Ops\r\n[Bookmarks_3]\r\nRDP=#4#4%rdp.invalid%%domain\\user#{SECRET}\r\nTelnet=#5#1%tn.invalid%99%\r\nBad=#4#0%invalid.example%70000%user\r\n[Macros]\r\nWrong2=#3#0%macro.invalid%%{SECRET}\r\n"
    );
    let utf8 = write(tmp.path(), "bookmarks.mxtsessions", fixture.as_bytes());
    let utf16_bytes: Vec<_> = [0xff, 0xfe]
        .into_iter()
        .chain(fixture.encode_utf16().flat_map(u16::to_le_bytes))
        .collect();
    let utf16 = write(tmp.path(), "bookmarks-utf16.ini", &utf16_bytes);
    let cp1251_bytes: Vec<_> = fixture
        .chars()
        .map(|ch| {
            if ch == 'Я' {
                0xdf
            } else {
                u8::try_from(u32::from(ch)).unwrap()
            }
        })
        .collect();
    let cp1251 = write(tmp.path(), "bookmarks-cp1251.ini", &cp1251_bytes);
    let a = preview_import_file(&utf8, ImportFormat::MobaBookmarks).unwrap();
    assert_eq!(
        a,
        preview_import_file(&utf16, ImportFormat::MobaBookmarks).unwrap()
    );
    assert_eq!(
        a,
        preview_import_file(&cp1251, ImportFormat::MobaBookmarks).unwrap()
    );
    assert_eq!(a.skipped(), 2);
    assert_eq!(
        a.source_folders().iter().collect::<Vec<_>>(),
        vec!["Team/Ops"]
    );
    let rows = a.rows();
    assert_eq!(
        rows.iter()
            .map(|r| (
                r.name.as_str(),
                r.protocol,
                r.host.as_str(),
                r.port,
                r.username.as_str()
            ))
            .collect::<Vec<_>>(),
        vec![
            ("Я", Protocol::Ssh, "ssh.invalid", 22, "user"),
            ("RDP", Protocol::Rdp, "rdp.invalid", 3389, "domain\\user"),
            ("Telnet", Protocol::Telnet, "tn.invalid", 99, "")
        ]
    );
    assert!(!format!("{a:?}").contains(SECRET));
    let unrelated = write(tmp.path(), "unrelated.ini", b"[Credentials]\nitem=foo\n");
    assert!(preview_import_file(&unrelated, ImportFormat::MobaBookmarks).is_err());
}

#[test]
fn moba_rejects_preview_folder_amplification() {
    let tmp = fixture();
    let segment = "Я".repeat(1000);
    let mut text = format!("[Bookmarks]\nSubRep={segment}/{segment}\n");
    let valid_path = write(tmp.path(), "long-folder.ini", text.as_bytes());
    assert_eq!(
        preview_import_file(&valid_path, ImportFormat::MobaBookmarks)
            .unwrap()
            .source_folders()
            .len(),
        1
    );
    // Stay within the file and row caps; repeated long folder paths exceed the preview cap.
    for i in 0..5000 {
        text.push_str(&format!("row{i}=#1#0%host.invalid%22%name\n"));
    }
    let path = write(tmp.path(), "amplified.ini", text.as_bytes());
    assert!(matches!(
        preview_import_file(&path, ImportFormat::MobaBookmarks),
        Err(Error::Limit)
    ));
}

#[test]
fn parses_selected_putty_reg_file_only_and_never_expands_values() {
    let tmp = fixture();
    let reg = format!(
        r#"Windows Registry Editor Version 5.00

[HKEY_CURRENT_USER\Software\SimonTatham\PuTTY\Sessions\Ops%20%F0%9F%94%91]
"HostName"="putty.invalid"
"PortNumber"=dword:000008ae
"UserName"="DOMAIN\\%USERNAME%"
"Protocol"="ssh"
"PublicKeyFile"="{SECRET}.ppk"
"Password"="{SECRET}"
"ProxyCommand"="{SECRET}"
"HostKey"="{SECRET}"
[HKEY_CURRENT_USER\Software\SimonTatham\PuTTY\Sessions\unsupported]
"HostName"="other.invalid"
"Protocol"="telnet"
[HKEY_CURRENT_USER\Software\SimonTatham\PuTTY\Sessions\bad]
"HostName"="%COMPUTERNAME%"
[HKEY_CURRENT_USER\Software\SimonTatham\PuTTY\SshHostKeys]
"HostName"="ignored.invalid"
"PortNumber"=dword:00000016
"#
    );
    let path = write(
        tmp.path(),
        "chosen.reg",
        &[0xff, 0xfe]
            .into_iter()
            .chain(reg.encode_utf16().flat_map(u16::to_le_bytes))
            .collect::<Vec<_>>(),
    );
    let preview = preview_import_file(&path, ImportFormat::PuttyReg).unwrap();
    assert_eq!(preview.skipped(), 2);
    assert_eq!(
        serde_json::to_value(preview.rows()).unwrap(),
        json!([{
            "name":"Ops 🔑", "protocol":"ssh", "folder":"", "host":"putty.invalid", "port":2222, "username":"DOMAIN\\%USERNAME%"
        }])
    );
    assert!(preview_import_file(&path, ImportFormat::MobaBookmarks).is_err());
    assert!(!format!("{preview:?}").contains(SECRET));
}

#[test]
fn native_preview_preserves_only_the_selected_profiles_tags_after_restart() {
    let tmp = fixture();
    let root = tmp.path();
    let mut source = Store::open(&root.join("source")).unwrap();
    let draft = |port, tags| ProfileDraft {
        id: None,
        icon: None,
        resolution: Default::default(),
        rdp_options: Default::default(),
        gateway: None,
        name: "Demo".into(),
        folder: "One/Two".into(),
        protocol: Protocol::Ssh,
        host: "host.invalid".into(),
        port,
        username: "qa".into(),
        tags,
    };
    let tags = vec!["отдел 7".to_owned(), "a,b".into(), "смена".into()];
    source
        .save_profiles(vec![draft(22, vec![]), draft(2222, tags.clone())])
        .unwrap();
    let file = root.join("book.json");
    source
        .export_metadata_file(&file, ExportFormat::NativeJson)
        .unwrap();
    let data: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert!(data["sessions"][0].get("tags").is_none());
    assert_eq!(data["sessions"][1]["tags"], json!(tags));
    let preview = preview_import_file(&file, ImportFormat::NativeJson).unwrap();
    fs::remove_file(file).unwrap();
    let target = root.join("target");
    let mut dest = Store::open(&target).unwrap();
    for added in [1, 0] {
        assert_eq!(
            dest.apply_import_preview(&preview, &[1, 1], false).unwrap(),
            added
        );
    }
    drop(dest);
    let rows = Store::open(&target).unwrap().snapshot().profiles;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].port, 2222);
    assert_eq!(rows[0].tags, tags);
}

#[test]
fn legacy_export_shape_matches_source_contract_and_native_shape_is_unchanged() {
    let tmp = fixture();
    let root = tmp.path();
    let store_path = root.join("store");
    let mut store = Store::open(&store_path).unwrap();
    store.add_folder("Empty/Child").unwrap();
    let row = store
        .save_profile(
            ProfileDraft {
                icon: None,
                resolution: Default::default(),
                rdp_options: Default::default(),
                gateway: None,
                id: None,
                name: "Display".into(),
                folder: "One/Two".into(),
                protocol: Protocol::Rdp,
                host: "host.invalid".into(),
                port: 3390,
                username: "some-user".into(),
                tags: Vec::new(),
            },
            PasswordChange::Clear,
        )
        .unwrap();
    store.pin_ssh_key("host.invalid", 22, KEY).unwrap();
    let targets = [
        (
            ExportFormat::NativeJson,
            ImportFormat::NativeJson,
            "native.json",
        ),
        (
            ExportFormat::PorticoJson,
            ImportFormat::PorticoJson,
            "legacy.json",
        ),
    ];
    for (export, import, name) in targets {
        let file = root.join(name);
        store.export_metadata_file(&file, export).unwrap();
        let bytes = fs::read(&file).unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        match export {
            ExportFormat::NativeJson => assert_eq!(
                value,
                serde_json::to_value(store.export_metadata().unwrap()).unwrap()
            ),
            // Fixed independently of the Rust parser: profileIpc requires format/folders/sessions;
            // profiles.ts metadata requires a valid ID and a cfg.auth enum value.
            ExportFormat::PorticoJson => assert_eq!(
                value,
                json!({
                    "format":"portico-sessions-v1", "folders":["Empty/Child"], "sessions":[{
                        "id":"sess-export-0","name":"Display","folder":"One/Two","protocol":"rdp",
                        "cfg":{"host":"host.invalid","port":3390,"username":"some-user","auth":"password"}
                    }]
                })
            ),
        }
        let text = std::str::from_utf8(&bytes).unwrap();
        assert!(!text.contains(&row.id) && !text.contains(KEY));
        assert!(store.export_metadata_file(&file, export).is_err());
        assert_eq!(fs::read(&file).unwrap(), bytes);
        let preview = preview_import_file(&file, import).unwrap();
        assert_eq!(store.apply_import_preview(&preview, &[0], true).unwrap(), 0);
    }
}

#[test]
fn selected_file_boundary_is_bounded_and_rejects_live_names_and_bad_json() {
    let tmp = fixture();
    let root = tmp.path();
    let path = write(root, "bounded.json", b"[]");
    let mut padding = vec![b' '; 16 * 1024 * 1024];
    padding[..2].copy_from_slice(b"[]");
    fs::write(&path, &padding).unwrap();
    assert!(
        preview_import_file(&path, ImportFormat::PorticoJson)
            .unwrap()
            .rows()
            .is_empty()
    );
    fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(16 * 1024 * 1024 + 1)
        .unwrap();
    assert!(matches!(
        preview_import_file(&path, ImportFormat::PorticoJson),
        Err(Error::Limit)
    ));
    assert!(preview_import_file(root, ImportFormat::PorticoJson).is_err());
    assert!(preview_import_file(Path::new("relative.json"), ImportFormat::PorticoJson).is_err());
    let working = write(root, "profiles-v1.json", b"[]");
    assert!(matches!(
        preview_import_file(&working, ImportFormat::PorticoJson),
        Err(Error::InvalidInput(_))
    ));
    for raw in [
        r#"{"format":"portico-sessions-v1","folders":[],"sessions":[] }{}"#,
        r#"{"version":1,"rows":[],"folders":[],"accounts":[]}"#,
        r#"[{"name":"Bad","protocol":"ssh","cfg":{"host":"host.invalid","port":0}}]"#,
        r#"[{"name":"Bad","protocol":"ssh","cfg":{"host":"host.invalid","port":22,"username":"x\nscript"}}]"#,
        r#"[{"name":"Bad","protocol":"telnet","cfg":{"host":"%ENV%","port":23}}]"#,
    ] {
        fs::write(&path, raw).unwrap();
        assert!(
            matches!(
                preview_import_file(&path, ImportFormat::PorticoJson),
                Err(Error::InvalidInput(_))
            ),
            "accepted malformed fixture: {raw}"
        );
    }
}
