use std::fs;

use portico_model::{
    Language, PasswordChange, ProfileDraft, ProfileMeta, Protocol, Settings, Theme,
};
use portico_profiles::{Error, MetadataExport, Store};

#[test]
fn key_catalog_roundtrips_unicode_and_refuses_a_stale_save() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("keys-v1.txt");
    let text = format!(
        "portico-keys;1\nE\t1\ted25519\t{}\tОфис\tтолько тест\tC:/Ключи/пример\nD\t1\n",
        "A".repeat(43)
    );
    {
        let mut store = Store::open(tmp.path()).unwrap();
        assert_eq!(store.keys().as_deref(), Some(""));
        store.save_keys(&text).unwrap();
    }
    let mut store = Store::open(tmp.path()).unwrap();
    assert_eq!(store.keys().as_ref(), Some(&text));
    let other = text.replace("Офис", "Новая запись");
    fs::write(&path, &other).unwrap();
    assert!(matches!(store.save_keys(&text), Err(Error::ChangedOnDisk)));
    assert_eq!(fs::read_to_string(path).unwrap(), other);
}

#[test]
fn key_catalog_never_turns_foreign_or_unreadable_data_into_a_blank_list() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("keys-v1.txt");
    for input in [
        b"".to_vec(),
        b"foreign".to_vec(),
        b"portico-keys;1\r\n".to_vec(),
        vec![0xff],
        vec![65; 65537],
    ] {
        fs::write(&path, &input).unwrap();
        let mut store = Store::open(tmp.path()).unwrap();
        assert!(store.keys().is_none());
        assert!(store.save_keys("portico-keys;1\n").is_err());
        assert_eq!(fs::read(&path).unwrap(), input);
    }
}

#[test]
fn key_catalog_rejects_malformed_new_records() {
    let tmp = tempfile::tempdir().unwrap();
    let mut store = Store::open(tmp.path()).unwrap();
    for text in [
        "",
        "foreign",
        "portico-keys;1\nD\t8\n",
        "portico-keys;1\n\n",
    ] {
        assert!(store.save_keys(text).is_err());
    }
    assert!(!tmp.path().join("keys-v1.txt").exists());
}

const DB: &str = "profiles-v1.json";
const PINS: &str = "ssh-pins-v1.json";
const HOST: &str = "example.invalid";
const USER: &str = "ДОМЕН\\оператор";
const KEY_1: &str = "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
const KEY_2: &str = "SHA256:BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBE";

fn draft() -> ProfileDraft {
    ProfileDraft {
        icon: None,
        resolution: Default::default(),
        rdp_options: Default::default(),
        gateway: None,
        id: None,
        name: "Профиль".into(),
        folder: "Сеансы/Лаборатория".into(),
        protocol: Protocol::Ssh,
        host: HOST.into(),
        port: 22,
        username: USER.into(),
        tags: Vec::new(),
    }
}

fn edit(profile: &ProfileMeta) -> ProfileDraft {
    ProfileDraft {
        icon: profile.icon,
        resolution: profile.resolution,
        rdp_options: profile.rdp_options,
        gateway: profile.gateway.clone(),
        id: Some(profile.id.clone()),
        name: profile.name.clone(),
        folder: profile.folder.clone(),
        protocol: profile.protocol,
        host: profile.host.clone(),
        port: profile.port,
        username: profile.username.clone(),
        tags: Vec::new(),
    }
}

#[test]
fn recent_durations_are_bounded_local_and_follow_profile_identity() {
    let dir = fixture();
    let mut store = Store::open(dir.path()).unwrap();
    let profiles = store
        .save_profiles(
            (0..10)
                .map(|i| ProfileDraft {
                    name: format!("Profile {i}"),
                    ..draft()
                })
                .collect(),
        )
        .unwrap();
    let export = store.export_metadata().unwrap();
    for (i, p) in profiles.iter().enumerate() {
        store.record_session(&p.id, i as u64).unwrap();
    }
    let id = &profiles[3].id;
    store.record_session(id, 4200).unwrap();
    assert_eq!(store.export_metadata().unwrap(), export);
    drop(store);
    let mut store = Store::open(dir.path()).unwrap();
    let mut expected = vec![(id.clone(), 4200)];
    for i in [9, 8, 7, 6, 5, 4, 2] {
        expected.push((profiles[i].id.clone(), i as u64));
    }
    assert_eq!(store.snapshot().recent, expected);
    let mut renamed = edit(&profiles[3]);
    renamed.name = "Renamed".into();
    store.save_profiles(vec![renamed]).unwrap();
    assert_eq!(store.snapshot().recent, expected);
    store.delete_profile(id).unwrap();
    store.record_session(id, 8888).unwrap();
    assert_eq!(store.snapshot().recent, expected[1..]);
    store.delete_folder("Сеансы").unwrap();
    drop(store);
    assert!(
        Store::open(dir.path())
            .unwrap()
            .snapshot()
            .recent
            .is_empty()
    );
}

#[test]
fn folder_tags_follow_subtrees_and_outlive_the_last_profile_not_the_folder() {
    let dir = fixture();
    let mut store = Store::open(dir.path()).unwrap();
    let mut row = draft();
    row.folder = "A/Sub".into();
    row.tags = vec!["own".into()];
    let p = store.save_profile(row, PasswordChange::Clear).unwrap();
    store.add_folder("AA").unwrap();
    let file = dir.path().join(DB);
    assert!(!fs::read_to_string(&file).unwrap().contains("folder_tags"));
    drop(store);
    let mut store = Store::open(dir.path()).unwrap();
    assert!(store.set_folder_tags("missing", &["tag".into()]).is_err());
    store.set_folder_tags("AA", &["other".into()]).unwrap();
    store.set_folder_tags("A", &["parent".into()]).unwrap();
    store
        .set_folder_tags("A/Sub", &["#Тест".into(), "тест".into()])
        .unwrap();
    store.move_profile(&p.id, "").unwrap();
    store.rename_folder("A", "B").unwrap();
    store.move_folder("B", "AA").unwrap();
    drop(store);
    let mut store = Store::open(dir.path()).unwrap();
    let s = store.snapshot();
    assert_eq!(s.profiles[0].tags, ["own"]);
    assert_eq!(s.folder_tags["AA/B/Sub"], ["тест"]);
    assert_eq!(s.folder_tags["AA/B"], ["parent"]);
    store.delete_folder("AA/B").unwrap();
    store.add_folder("AA/B/Sub").unwrap();
    let tags = store.snapshot().folder_tags;
    assert_eq!(tags.len(), 1);
    assert_eq!(tags["AA"], ["other"]);
    store.set_folder_tags("AA", &[]).unwrap();
    assert!(!fs::read_to_string(&file).unwrap().contains("folder_tags"));
}

#[test]
fn dynamic_groups_are_local_and_removed_only_by_exact_rule() {
    let dir = fixture();
    let mut store = Store::open(dir.path()).unwrap();
    let profile = store.save_profile(draft(), PasswordChange::Clear).unwrap();
    store.set_favorite(&profile.id, true).unwrap();
    let before = store.snapshot();
    let file = dir.path().join(DB);
    let old = fs::read(&file).unwrap();
    assert!(!String::from_utf8_lossy(&old).contains("dynamic_groups"));
    let export = store.export_metadata().unwrap();
    drop(store);
    let mut store = Store::open(dir.path()).unwrap();
    let group = portico_model::DynamicGroup {
        name: "Отдел".into(),
        tag: "смена".into(),
        protocol: Protocol::Ssh,
    };
    store.add_dynamic_group(group.clone()).unwrap();
    assert_eq!(store.export_metadata().unwrap(), export);
    drop(store);
    let mut store = Store::open(dir.path()).unwrap();
    let saved = fs::read(&file).unwrap();
    assert_eq!(
        store.snapshot().dynamic_groups,
        std::slice::from_ref(&group)
    );
    let mut other = group.clone();
    other.name = "ОТДЕЛ".into();
    assert!(store.add_dynamic_group(other).is_err());
    let mut changed = group.clone();
    changed.protocol = Protocol::Rdp;
    assert!(store.remove_dynamic_group(&changed).is_err());
    assert_eq!(fs::read(&file).unwrap(), saved);
    store.remove_dynamic_group(&group).unwrap();
    assert_eq!(store.snapshot(), before);
    assert_eq!(fs::read(file).unwrap(), old);
}

#[test]
fn favorites_follow_identity_but_not_copies_or_portable_exports() {
    let dir = fixture();
    let mut store = Store::open(dir.path()).unwrap();
    let original = store.save_profile(draft(), PasswordChange::Clear).unwrap();
    let file = dir.path().join(DB);
    assert!(!fs::read_to_string(&file).unwrap().contains("\"favorite\""));
    drop(store);
    let mut store = Store::open(dir.path()).unwrap();
    assert!(store.snapshot().favorites.is_empty());
    let export = store.export_metadata().unwrap();
    store.set_favorite(&original.id, true).unwrap();
    assert_eq!(store.export_metadata().unwrap(), export);
    let mut renamed = edit(&original);
    renamed.name = "Новое имя".into();
    store.save_profiles(vec![renamed]).unwrap();
    store.duplicate_profile(&original.id).unwrap();
    drop(store);
    let mut store = Store::open(dir.path()).unwrap();
    assert_eq!(store.snapshot().favorites, [original.id.clone()].into());
    store.delete_folder(&original.folder).unwrap();
    assert!(store.snapshot().favorites.is_empty());
    let deleted = fs::read(&file).unwrap();
    assert!(store.set_favorite(&original.id, true).is_err());
    assert_eq!(fs::read(file).unwrap(), deleted);
}

#[test]
fn icon_roundtrip_copy_import_reset_and_old_profiles() {
    use portico_model::SessionIcon::*;
    let dir = fixture();
    let mut store = Store::open(dir.path()).unwrap();
    let original = store.save_profile(draft(), PasswordChange::Clear).unwrap();
    let legacy = fs::read_to_string(dir.path().join(DB)).unwrap();
    assert!(!legacy.contains("\"icon\""));
    drop(store);
    let mut store = Store::open(dir.path()).unwrap();
    assert_eq!(store.snapshot().profiles[0].icon, None);
    let mut d = edit(&original);
    d.icon = Some(Database);
    let custom = store.save_profile(d, PasswordChange::Keep).unwrap();
    assert!(custom.same_destination(&original));
    let exported = store.export_metadata().unwrap();
    let copy = store.duplicate_profile(&custom.id).unwrap();
    assert_eq!(copy.icon, Some(Database));
    drop(store);
    let mut store = Store::open(dir.path()).unwrap();
    assert!(store.snapshot().profiles.contains(&custom));
    let mut d = edit(&custom);
    d.icon = None;
    store.save_profile(d, PasswordChange::Keep).unwrap();
    assert_eq!(store.import_metadata(exported.clone()).unwrap(), 0);
    let other = fixture();
    let mut other = Store::open(other.path()).unwrap();
    assert_eq!(other.import_metadata(exported).unwrap(), 1);
    assert_eq!(other.snapshot().profiles[0].icon, Some(Database));
}

fn fixture() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("portico-profiles-test-")
        .tempdir()
        .unwrap()
}

#[test]
fn jump_route_pins_both_gateways_across_restart() {
    use portico_model::GatewayRef;
    let tmp = fixture();
    let mut store = Store::open(tmp.path()).unwrap();
    let mut first = draft();
    first.host = "first.invalid".into();
    let a = store.save_profile(first, PasswordChange::Clear).unwrap();
    let mut second = draft();
    second.host = "second.invalid".into();
    second.gateway = Some(GatewayRef::from_profile(&a));
    let b = store.save_profile(second, PasswordChange::Clear).unwrap();
    let mut target = draft();
    target.gateway = Some(GatewayRef::from_profile(&b));
    let t = store.save_profile(target, PasswordChange::Clear).unwrap();
    drop(store);
    let mut store = Store::open(tmp.path()).unwrap();
    assert!(store.snapshot().profiles.contains(&t));
    let mut changed = edit(&b);
    changed.gateway = None;
    assert!(store.save_profile(changed, PasswordChange::Clear).is_err());
    let mut stale = edit(&t);
    stale.gateway.as_mut().unwrap().via = None;
    assert!(store.save_profile(stale, PasswordChange::Clear).is_err());
    let mut third = draft();
    third.host = "fourth.invalid".into();
    third.gateway = Some(GatewayRef::from_profile(&t));
    assert!(store.save_profile(third, PasswordChange::Clear).is_err());
    let mut cycle = edit(&a);
    cycle.gateway = Some(GatewayRef::from_profile(&b));
    assert!(store.save_profile(cycle, PasswordChange::Clear).is_err());
    let mut alias = edit(&t);
    alias.host = a.host.clone();
    alias.port = a.port;
    assert!(store.save_profile(alias, PasswordChange::Clear).is_err());
    assert!(store.snapshot().profiles.contains(&t));
}

#[test]
fn jump_profile_survives_restart_and_refuses_unsafe_graph_changes() {
    let tmp = fixture();
    let mut s = Store::open(tmp.path()).unwrap();
    let mut g = draft();
    g.host = "gateway.invalid".into();
    let gateway = s.save_profile(g, PasswordChange::Clear).unwrap();
    let mut target = draft();
    target.gateway = Some(portico_model::GatewayRef::from_profile(&gateway));
    let t = s.save_profile(target, PasswordChange::Clear).unwrap();
    assert_eq!(
        t.gateway.as_ref(),
        Some(&portico_model::GatewayRef::from_profile(&gateway))
    );
    drop(s);
    let mut s = Store::open(tmp.path()).unwrap();
    assert!(s.snapshot().profiles.contains(&t));
    assert!(s.export_metadata().is_err());
    assert!(s.delete_profile(&gateway.id).is_err());
    let mut modified = edit(&gateway);
    modified.port = 2200;
    assert!(s.save_profile(modified, PasswordChange::Clear).is_err());
    let mut cycle = edit(&gateway);
    cycle.gateway = Some(portico_model::GatewayRef::from_profile(&t));
    assert!(s.save_profile(cycle, PasswordChange::Clear).is_err());
    let mut invalid = edit(&t);
    invalid.gateway = Some(portico_model::GatewayRef::from_profile(&t));
    assert!(
        s.save_profile(invalid.clone(), PasswordChange::Clear)
            .is_err()
    );
    invalid.protocol = Protocol::Rdp;
    invalid.gateway = Some(portico_model::GatewayRef::from_profile(&gateway));
    assert!(s.save_profile(invalid, PasswordChange::Clear).is_err());
    assert_eq!(s.snapshot().profiles.len(), 2);
}

#[cfg(windows)]
#[test]
fn jump_credential_is_bound_to_route_and_export_refuses_before_writing() {
    use portico_model::{GatewayRef, SecretText};
    use portico_profiles::adapter::ExportFormat;
    let tmp = fixture();
    let mut s = Store::open(tmp.path()).unwrap();
    let mut gateway = draft();
    gateway.host = "gw.invalid".into();
    let g = s.save_profile(gateway, PasswordChange::Clear).unwrap();
    let mut target = draft();
    target.gateway = Some(GatewayRef::from_profile(&g));
    let dest = s
        .save_profile(
            target,
            PasswordChange::New(SecretText::new("disposable-test-only".into())),
        )
        .unwrap();
    let mut direct = edit(&dest);
    direct.gateway = None;
    assert!(matches!(
        s.save_profile(direct, PasswordChange::Keep),
        Err(Error::ConsentRequired)
    ));
    for (name, fmt) in [
        ("native.json", ExportFormat::NativeJson),
        ("legacy.json", ExportFormat::PorticoJson),
    ] {
        let path = tmp.path().join(name);
        assert!(s.export_metadata_file(&path, fmt).is_err());
        assert!(!path.exists());
    }
    drop(s);
    let path = tmp.path().join(DB);
    let mut db: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    db["profiles"][1].as_object_mut().unwrap().remove("gateway");
    let bytes = serde_json::to_vec(&db).unwrap();
    fs::write(&path, &bytes).unwrap();
    assert!(matches!(
        Store::open(tmp.path()),
        Err(Error::CredentialLocked)
    ));
    assert_eq!(fs::read(path).unwrap(), bytes);
}
#[test]
fn appearance_reads_legacy_settings_and_round_trips_independently() {
    use portico_model::UiFontWeight;
    let tmp = fixture();
    let base: Settings =
        serde_json::from_str(r#"{"theme":"dark","font_size":20,"language":"en"}"#).unwrap();
    assert_eq!(
        (base.ui_scale_percent, base.ui_font_weight),
        (100, UiFontWeight::Regular)
    );
    let mut store = Store::open(tmp.path()).unwrap();
    for scale in [80, 90, 100, 110, 125, 150] {
        for weight in [
            UiFontWeight::Light,
            UiFontWeight::Regular,
            UiFontWeight::Bold,
        ] {
            let s = Settings {
                theme: Theme::BlackGreen,
                ui_scale_percent: scale,
                ui_font_weight: weight,
                ..base.clone()
            };
            store.save_settings(s.clone()).unwrap();
            drop(store);
            store = Store::open(tmp.path()).unwrap();
            assert_eq!(store.snapshot().settings, s);
            assert_eq!(serde_json::to_value(&s).unwrap()["theme"], "black-green");
        }
    }
    let kept = store.snapshot().settings;
    for bad in [0, 79, 99, 151, u16::MAX] {
        assert!(matches!(
            store.save_settings(Settings {
                ui_scale_percent: bad,
                ..kept.clone()
            }),
            Err(Error::InvalidInput("settings"))
        ));
    }
    drop(store);
    assert_eq!(Store::open(tmp.path()).unwrap().snapshot().settings, kept);
}

#[test]
fn stores_long_cyrillic_names_and_settings_across_reopen() {
    let tmp = fixture();
    let mut store = Store::open(tmp.path()).unwrap();
    let mut row = draft();
    row.name = "Ж".repeat(1024);
    let folder = "Я".repeat(720);
    row.folder = format!("Сеансы\\{folder}");
    let profile = store.save_profile(row, PasswordChange::Keep).unwrap();
    store.add_folder("Пустая/Дочерняя").unwrap();
    let settings = Settings {
        theme: Theme::Dark,
        language: Language::En,
        font_size: 20,
        ..Settings::default()
    };
    store.save_settings(settings.clone()).unwrap();
    assert!(matches!(
        store.save_settings(Settings {
            font_size: 91,
            ..Settings::default()
        }),
        Err(Error::InvalidInput("settings"))
    ));
    assert!(matches!(
        store.delete_profile("../profiles-v1.json"),
        Err(Error::InvalidInput("identifier"))
    ));
    let before = store.snapshot();
    assert_eq!(before.settings, settings);
    assert_eq!(before.profiles, std::slice::from_ref(&profile));
    assert!(before.folders.contains(&format!("Сеансы/{folder}")));
    assert!(before.folders.contains(&"Пустая".into()));
    drop(store);
    let mut reopened = Store::open(tmp.path()).unwrap();
    assert_eq!(reopened.snapshot(), before);
    reopened.delete_profile(&profile.id).unwrap();
    drop(reopened);
    assert!(
        Store::open(tmp.path())
            .unwrap()
            .snapshot()
            .profiles
            .is_empty()
    );
}

#[test]
fn folder_subtree_operations_are_atomic_and_do_not_escape() {
    let tmp = fixture();
    let mut store = Store::open(tmp.path()).unwrap();
    let first = store.save_profile(draft(), PasswordChange::Clear).unwrap();
    let mut sibling = draft();
    sibling.folder = "Сеансы/Лаборатория-2".into();
    let sibling = store.save_profile(sibling, PasswordChange::Clear).unwrap();
    store.add_folder("Сеансы/Лаборатория/Пустая").unwrap();
    store.add_folder("Архив").unwrap();
    assert!(matches!(
        store.move_folder("Сеансы", "Сеансы/Лаборатория"),
        Err(Error::InvalidInput("folder destination"))
    ));
    assert!(matches!(
        store.rename_folder("Сеансы/Лаборатория", "Лаборатория-2"),
        Err(Error::DuplicateName)
    ));
    assert!(store.add_folder("Сеансы/../Запрещено").is_err());
    store
        .rename_folder("Сеансы/Лаборатория", "Испытания")
        .unwrap();
    store.move_folder("Сеансы/Испытания", "Архив").unwrap();
    let snap = store.snapshot();
    assert_eq!(snap.profiles[0].id, first.id);
    assert_eq!(snap.profiles[0].folder, "Архив/Испытания");
    assert_eq!(snap.profiles[1], sibling);
    assert!(snap.folders.contains(&"Архив/Испытания/Пустая".into()));
    store.delete_folder("Архив/Испытания").unwrap();
    assert_eq!(store.snapshot().profiles, [sibling]);
}

#[test]
fn duplicate_profile_and_folder_copy_without_touching_the_source() {
    let tmp = fixture();
    let mut store = Store::open(tmp.path()).unwrap();
    let original = store
        .save_profile(
            draft(),
            PasswordChange::New(portico_model::SecretText::new("qa-secret".into())),
        )
        .unwrap();
    store.add_folder("Сеансы/Лаборатория/Вложенная").unwrap();
    let mut nested = draft();
    nested.folder = "Сеансы/Лаборатория/Вложенная".into();
    nested.name = "Вложенный".into();
    let nested = store.save_profile(nested, PasswordChange::Clear).unwrap();

    // A copy gets a new identity and a free name in the same folder; the saved
    // password travels with it and is re-bound to the new row inside the store.
    let copy = store.duplicate_profile(&original.id).unwrap();
    assert_ne!(copy.id, original.id);
    assert_eq!(copy.name, "Профиль (copy)");
    assert_eq!(copy.folder, original.folder);
    assert_eq!(copy.host, original.host);
    assert_eq!(copy.username, original.username);
    for id in [&original.id, &copy.id] {
        assert_eq!(
            store
                .with_transport_password(id, Protocol::Ssh, HOST, 22, USER, |p| p
                    .map(str::to_owned))
                .unwrap(),
            Some("qa-secret".into())
        );
    }
    // The original password still decrypts under its own binding: a transplanted
    // ciphertext would be refused, so the comparison above is not a tautology.
    assert!(matches!(
        store.with_transport_password(&copy.id, Protocol::Ssh, HOST, 22, "чужой", |p| p
            .map(str::to_owned)),
        Err(_) | Ok(None)
    ));
    // A second copy never reuses the first name.
    let second = store.duplicate_profile(&original.id).unwrap();
    assert_eq!(second.name, "Профиль (copy 2)");
    assert!(matches!(
        store.duplicate_profile("missing"),
        Err(Error::InvalidInput("identifier"))
    ));

    // Duplicating the folder copies the subtree, subfolders and every row.
    let target = store.duplicate_folder("Сеансы/Лаборатория").unwrap();
    assert_eq!(target, "Сеансы/Лаборатория (copy)");
    let snap = store.snapshot();
    // Four rows before (two originals, two copies), four more copied with the
    // folder subtree — the nested folder's row is inside that subtree.
    assert_eq!(snap.profiles.len(), 8);
    assert!(snap.folders.contains(&"Сеансы/Лаборатория (copy)".into()));
    assert!(
        snap.folders
            .contains(&"Сеансы/Лаборатория (copy)/Вложенная".into())
    );
    // Originals keep their identities, folders and names.
    for id in [&original.id, &copy.id, &second.id, &nested.id] {
        assert!(snap.profiles.iter().any(|p| &p.id == id));
    }
    assert_eq!(
        snap.profiles
            .iter()
            .filter(|p| p.folder == "Сеансы/Лаборатория")
            .count(),
        3
    );
    assert_eq!(
        snap.profiles
            .iter()
            .filter(|p| p.folder == "Сеансы/Лаборатория (copy)")
            .count(),
        3
    );
    assert_eq!(
        snap.profiles
            .iter()
            .filter(|p| p.folder == "Сеансы/Лаборатория (copy)/Вложенная")
            .count(),
        1
    );
    // Copied rows carry the secret too, and one name copy is enough for a folder
    // whose rows already ended in " (copy)".
    let copied_row = snap
        .profiles
        .iter()
        .find(|p| p.folder == "Сеансы/Лаборатория (copy)" && p.name == "Профиль (copy)")
        .unwrap();
    assert_eq!(
        store
            .with_transport_password(&copied_row.id, Protocol::Ssh, HOST, 22, USER, |p| p
                .map(str::to_owned))
            .unwrap(),
        Some("qa-secret".into())
    );
    // A second folder copy is refused by name rules only when the name is taken:
    // here it simply picks the next free name.
    assert_eq!(
        store.duplicate_folder("Сеансы/Лаборатория").unwrap(),
        "Сеансы/Лаборатория (copy 2)"
    );
    // Unknown and root folders are refused, and nothing is written.
    let before = store.snapshot();
    assert!(matches!(
        store.duplicate_folder("Нет/Такой"),
        Err(Error::NotFound)
    ));
    assert!(matches!(store.duplicate_folder(""), Err(Error::NotFound)));
    assert!(matches!(
        store.duplicate_folder("Сеансы/../Сеансы"),
        Err(Error::InvalidInput(_))
    ));
    assert_eq!(store.snapshot().profiles, before.profiles);
    assert_eq!(store.snapshot().folders, before.folders);

    // Both copies must survive a restart, i.e. they were committed to disk.
    let count = store.snapshot().profiles.len();
    drop(store);
    let reopened = Store::open(tmp.path()).unwrap();
    assert_eq!(reopened.snapshot().profiles.len(), count);
    assert!(
        reopened
            .snapshot()
            .profiles
            .iter()
            .any(|p| p.name == "Профиль (copy)")
    );
}

#[test]
fn profile_move_changes_only_the_folder_and_refuses_a_name_clash() {
    let tmp = fixture();
    let mut store = Store::open(tmp.path()).unwrap();
    let moving = store
        .save_profile(
            draft(),
            PasswordChange::New(portico_model::SecretText::new("qa-secret".into())),
        )
        .unwrap();
    store.add_folder("Архив").unwrap();
    store.move_profile(&moving.id, "Архив").unwrap();
    let snap = store.snapshot();
    assert_eq!(snap.profiles.len(), 1);
    assert_eq!(snap.profiles[0].id, moving.id);
    assert_eq!(snap.profiles[0].folder, "Архив");
    // Identity, route and the saved password are untouched by the move: the
    // route check inside with_transport_password must still match.
    assert_eq!(
        store
            .with_transport_password(&moving.id, Protocol::Ssh, HOST, 22, USER, |p| {
                p.map(str::to_owned)
            })
            .unwrap(),
        Some("qa-secret".into())
    );
    // The same drop again is a successful no-op.
    store.move_profile(&moving.id, "Архив").unwrap();
    // Root move, then refusal of an unknown folder and an unknown profile.
    store.move_profile(&moving.id, "").unwrap();
    assert_eq!(store.snapshot().profiles[0].folder, "");
    assert!(matches!(
        store.move_profile(&moving.id, "Нет/Такой"),
        Err(Error::NotFound)
    ));
    assert!(matches!(
        store.move_profile("missing", ""),
        Err(Error::InvalidInput("identifier"))
    ));
    assert!(matches!(
        store.move_profile("00000000-0000-4000-8000-000000000000", ""),
        Err(Error::NotFound)
    ));
    // Two connections with one name cannot share a folder.
    let mut twin = draft();
    twin.folder = "Архив".into();
    let twin = store.save_profile(twin, PasswordChange::Clear).unwrap();
    assert!(matches!(
        store.move_profile(&twin.id, ""),
        Err(Error::DuplicateName)
    ));
    assert_eq!(
        store
            .snapshot()
            .profiles
            .iter()
            .find(|p| p.id == twin.id)
            .unwrap()
            .folder,
        "Архив"
    );
    drop(store);
    let reopened = Store::open(tmp.path()).unwrap();
    assert_eq!(reopened.snapshot().profiles[0].folder, "");
}

#[test]
fn exclusive_open_and_corruption_never_rewrite_either_file() {
    let tmp = fixture();
    let mut store = Store::open(tmp.path()).unwrap();
    assert!(matches!(Store::open(tmp.path()), Err(Error::InUse)));
    store.add_folder("Сеансы").unwrap();
    store.pin_ssh_key(HOST, 22, KEY_1).unwrap();
    let path = tmp.path().join(DB);
    let pin_path = tmp.path().join(PINS);
    let old_db = fs::read(&path).unwrap();
    let old_pins = fs::read(&pin_path).unwrap();
    let corrupt = b"{not valid json";
    fs::write(&path, corrupt).unwrap();
    assert!(matches!(
        store.save_settings(Settings::default()),
        Err(Error::ChangedOnDisk)
    ));
    assert!(matches!(
        store.pin_ssh_key(HOST, 2222, KEY_2),
        Err(Error::ChangedOnDisk)
    ));
    assert_eq!(fs::read(&path).unwrap(), corrupt);
    assert_eq!(fs::read(&pin_path).unwrap(), old_pins);
    drop(store);
    assert!(matches!(Store::open(tmp.path()), Err(Error::InvalidStore)));
    assert_eq!(fs::read(&path).unwrap(), corrupt);
    fs::write(&path, &old_db).unwrap();
    let malformed_pins = format!(
        r#"{{"version":1,"entries":[{{"host":"{HOST}","port":22,"fingerprint":"{KEY_1}"}},{{"host":"{HOST}","port":22,"fingerprint":"{KEY_2}"}}]}}"#
    );
    fs::write(&pin_path, &malformed_pins).unwrap();
    assert!(matches!(Store::open(tmp.path()), Err(Error::InvalidStore)));
    assert_eq!(fs::read(&path).unwrap(), old_db);
    assert_eq!(fs::read_to_string(&pin_path).unwrap(), malformed_pins);
}

#[test]
fn import_does_not_copy_or_replace_pins_or_existing_profiles() {
    let tmp = fixture();
    let mut source = Store::open(&tmp.path().join("source")).unwrap();
    let mut target = Store::open(&tmp.path().join("target")).unwrap();
    source.save_profile(draft(), PasswordChange::Clear).unwrap();
    let mut different_port = draft();
    different_port.port = 2222;
    source
        .save_profile(different_port, PasswordChange::Clear)
        .unwrap();
    source.pin_ssh_key(HOST, 22, KEY_1).unwrap();
    target.pin_ssh_key(HOST, 22, KEY_2).unwrap();
    let old_pins = fs::read(tmp.path().join("target").join(PINS)).unwrap();
    let data = serde_json::to_value(source.export_metadata().unwrap()).unwrap();
    assert!(data.get("fingerprint").is_none());
    assert!(data["sessions"][0].get("id").is_none());
    let mut foreign_pin = data.clone();
    foreign_pin["pins"] = serde_json::json!([]);
    assert!(serde_json::from_value::<MetadataExport>(foreign_pin).is_err());
    let mut foreign_password = data.clone();
    foreign_password["sessions"][0]["password"] = serde_json::Value::Null;
    assert!(serde_json::from_value::<MetadataExport>(foreign_password).is_err());
    let data: MetadataExport = serde_json::from_value(data).unwrap();
    assert_eq!(target.import_metadata(data.clone()).unwrap(), 2);
    assert_eq!(target.import_metadata(data).unwrap(), 0);
    assert_eq!(target.ssh_pin(HOST, 22).unwrap(), Some(KEY_2));
    assert_eq!(target.ssh_pin(HOST, 2222).unwrap(), None);
    assert_eq!(target.ssh_pin("Example.invalid", 22).unwrap(), None);
    assert!(matches!(
        target.pin_ssh_key(HOST, 22, KEY_1),
        Err(Error::PinConflict)
    ));
    target.pin_ssh_key(HOST, 22, KEY_2).unwrap();
    assert_eq!(
        fs::read(tmp.path().join("target").join(PINS)).unwrap(),
        old_pins
    );
    assert!(target.snapshot().profiles.iter().all(|r| !r.has_password));
    drop(target);
    let target = Store::open(&tmp.path().join("target")).unwrap();
    assert_eq!(target.ssh_pin(HOST, 22).unwrap(), Some(KEY_2));
}

#[cfg(windows)]
mod windows {
    use super::*;
    use portico_model::SecretText;
    use std::{ffi::OsStr, path::Path, process::Command};

    const FIRST: &str = "Synthetic-only-Юникод-73z5!";
    const SECOND: &str = "Synthetic-only-other-4yB3!";
    const CHILD: &str = "PORTICO_PROFILES_TEST_CHILD_DIRECTORY";

    fn secret(value: &str) -> SecretText {
        SecretText::new(value.into())
    }

    fn password_matches(store: &Store, row: &ProfileMeta, expected: Option<&str>) {
        assert!(
            store
                .with_transport_password(
                    &row.id,
                    row.protocol,
                    &row.host,
                    row.port,
                    &row.username,
                    |actual| actual == expected
                )
                .unwrap()
        );
    }

    fn no_secret(bytes: &[u8]) {
        for marker in [FIRST, SECOND] {
            assert!(
                !bytes
                    .windows(marker.len())
                    .any(|part| part == marker.as_bytes())
            );
            // JSON arrays of UTF-8 bytes must not be used as plaintext "encryption" either.
            let numeric = serde_json::to_vec(marker.as_bytes()).unwrap();
            let numeric = &numeric[1..numeric.len() - 1];
            assert!(!bytes.windows(numeric.len()).any(|part| part == numeric));
        }
    }

    #[test]
    fn dpapi_native_round_trip_and_child_reopen_no_secret_output() {
        let tmp = fixture();
        let mut store = Store::open(tmp.path()).unwrap();
        let account = store
            .create_account("Д".repeat(160), USER.into(), secret(FIRST))
            .unwrap();
        let row = store
            .save_profile(draft(), PasswordChange::FromAccount(account.id))
            .unwrap();
        assert!(row.has_password);
        password_matches(&store, &row, Some(FIRST));
        let bytes = fs::read(tmp.path().join(DB)).unwrap();
        no_secret(&bytes);
        let on_disk: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let book_blob = on_disk["accounts"][0]["password"]["dpapi"]
            .as_array()
            .unwrap();
        let session_blob = on_disk["profiles"][0]["password"]["dpapi"]
            .as_array()
            .unwrap();
        assert!(book_blob.len() > FIRST.len() && session_blob.len() > FIRST.len());
        assert!(book_blob != session_blob);
        let debug = format!(
            "{:?} {:?} {:?} {:?}",
            store,
            secret(FIRST),
            PasswordChange::New(secret(SECOND)),
            store.snapshot()
        );
        no_secret(debug.as_bytes());
        assert!(!debug.contains("dpapi"));
        let snapshot = serde_json::to_string(&store.snapshot()).unwrap();
        no_secret(snapshot.as_bytes());
        assert!(!snapshot.contains("dpapi"));
        let export = serde_json::to_string(&store.export_metadata().unwrap()).unwrap();
        no_secret(export.as_bytes());
        assert!(
            !export.contains("dpapi")
                && !export.contains("password")
                && !export.contains("accounts")
        );
        let launch_child = |mode: &str| {
            Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "windows::dpapi_child_entry"])
                .env(CHILD, tmp.path())
                .env("PORTICO_PROFILES_TEST_CHILD_MODE", mode)
                .output()
                .unwrap()
        };
        let locked = launch_child("exclusive");
        no_secret(&locked.stdout);
        no_secret(&locked.stderr);
        assert!(locked.status.success());
        assert_eq!(
            fs::read_to_string(tmp.path().join("child-ok")).unwrap(),
            "locked"
        );
        drop(store);
        let child = launch_child("reopen");
        no_secret(&child.stdout);
        no_secret(&child.stderr);
        assert!(child.status.success());
        assert_eq!(
            fs::read_to_string(tmp.path().join("child-ok")).unwrap(),
            "reopened"
        );
    }

    #[test]
    fn dpapi_child_entry() {
        let Some(path) = std::env::var_os(CHILD) else {
            return;
        };
        let path = Path::new(&path);
        // Never open a supplied application directory: only the parent's newly created fixture.
        assert!(path.starts_with(std::env::temp_dir()));
        assert!(
            path.file_name()
                .and_then(OsStr::to_str)
                .is_some_and(|name| name.starts_with("portico-profiles-test-"))
        );
        if std::env::var("PORTICO_PROFILES_TEST_CHILD_MODE").as_deref() == Ok("exclusive") {
            assert!(matches!(Store::open(path), Err(Error::InUse)));
            fs::write(path.join("child-ok"), "locked").unwrap();
            return;
        }
        let store = Store::open(path).unwrap();
        let snap = store.snapshot();
        assert_eq!(snap.profiles.len(), 1);
        password_matches(&store, &snap.profiles[0], Some(FIRST));
        fs::write(path.join("child-ok"), "reopened").unwrap();
    }

    #[test]
    fn copied_credentials_survive_book_edit_delete_and_profile_clear() {
        let tmp = fixture();
        let mut store = Store::open(tmp.path()).unwrap();
        let account = store
            .create_account("Дежурный".into(), USER.into(), secret(FIRST))
            .unwrap();
        assert!(matches!(
            store.create_account("  дЕЖУРНЫЙ ".into(), USER.into(), secret(SECOND)),
            Err(Error::DuplicateName)
        ));
        let mut wrong = draft();
        wrong.username = "иной".into();
        assert!(matches!(
            store.save_profile(wrong, PasswordChange::FromAccount(account.id.clone())),
            Err(Error::AccountMismatch)
        ));
        let old = store
            .save_profile(draft(), PasswordChange::FromAccount(account.id.clone()))
            .unwrap();
        let copy = store.promote_profile(&old.id, "Из профиля".into()).unwrap();
        assert!(matches!(
            store.edit_account(&account.id, account.name.clone(), "другой".into(), None),
            Err(Error::ConsentRequired)
        ));
        store
            .edit_account(&account.id, "Дежурный 2".into(), USER.into(), None)
            .unwrap();
        store
            .edit_account(
                &account.id,
                "Дежурный 2".into(),
                USER.into(),
                Some(secret(SECOND)),
            )
            .unwrap();
        let newer = store
            .save_profile(draft(), PasswordChange::FromAccount(account.id.clone()))
            .unwrap();
        store.remove_account(&account.id).unwrap();
        password_matches(&store, &old, Some(FIRST));
        password_matches(&store, &newer, Some(SECOND));
        let cleared = store
            .save_profile(edit(&old), PasswordChange::Clear)
            .unwrap();
        password_matches(&store, &cleared, None);
        let upgraded = store
            .save_profile(draft(), PasswordChange::FromAccount(copy.id))
            .unwrap();
        password_matches(&store, &upgraded, Some(FIRST));
    }

    #[test]
    fn destination_edits_and_password_use_require_exact_identity() {
        let tmp = fixture();
        let mut store = Store::open(tmp.path()).unwrap();
        let row = store
            .save_profile(draft(), PasswordChange::New(secret(FIRST)))
            .unwrap();
        let mut changes = [edit(&row), edit(&row), edit(&row), edit(&row)];
        changes[0].host = "different.invalid".into();
        changes[1].port = 2222;
        changes[2].username = "другой".into();
        changes[3].protocol = Protocol::Rdp;
        for new in changes {
            let result = store.with_transport_password(
                &row.id,
                new.protocol,
                &new.host,
                new.port,
                &new.username,
                |_| panic!("callback ran for wrong destination"),
            );
            assert!(matches!(result, Err(Error::DestinationMismatch)));
            assert!(matches!(
                store.save_profile(new, PasswordChange::Keep),
                Err(Error::ConsentRequired)
            ));
        }
        let mut rename = edit(&row);
        rename.name = "Новое имя".into();
        let renamed = store.save_profile(rename, PasswordChange::Keep).unwrap();
        password_matches(&store, &renamed, Some(FIRST));
        let mut moved = edit(&row);
        moved.host = "different.invalid".into();
        let moved = store
            .save_profile(moved, PasswordChange::New(secret(SECOND)))
            .unwrap();
        password_matches(&store, &moved, Some(SECOND));
    }

    #[test]
    fn dpapi_rejects_rebinding_and_damaged_envelopes_without_rewrite() {
        let tmp = fixture();
        let mut store = Store::open(tmp.path()).unwrap();
        store
            .save_profile(draft(), PasswordChange::New(secret(FIRST)))
            .unwrap();
        store
            .save_profile(draft(), PasswordChange::New(secret(SECOND)))
            .unwrap();
        store.pin_ssh_key(HOST, 22, KEY_1).unwrap();
        drop(store);
        let path = tmp.path().join(DB);
        let original: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let pins = fs::read(tmp.path().join(PINS)).unwrap();
        for case in 0..4 {
            let mut bad = original.clone();
            match case {
                0 => bad["profiles"][0]["fields"]["host"] = "different.invalid".into(),
                1 => bad["profiles"][0]["password"] = original["profiles"][1]["password"].clone(),
                2 => bad["profiles"][0]["password"]["dpapi"][0] = 255.into(),
                _ => {
                    bad["profiles"][0]
                        .as_object_mut()
                        .unwrap()
                        .remove("password");
                }
            }
            let tampered = serde_json::to_vec(&bad).unwrap();
            assert!(bad != original);
            fs::write(&path, &tampered).unwrap();
            assert!(matches!(
                Store::open(tmp.path()),
                Err(Error::CredentialLocked | Error::InvalidStore)
            ));
            assert!(fs::read(&path).unwrap() == tampered);
            assert_eq!(fs::read(tmp.path().join(PINS)).unwrap(), pins);
        }
    }
}

#[cfg(not(windows))]
#[test]
fn without_verified_backend_refuses_to_persist_even_a_new_secret() {
    let tmp = fixture();
    let mut store = Store::open(tmp.path()).unwrap();
    let secret = || portico_model::SecretText::new("Synthetic-value-only".into());
    assert!(matches!(
        store.save_profile(draft(), PasswordChange::New(secret())),
        Err(Error::VaultUnavailable)
    ));
    assert!(matches!(
        store.create_account("Alias".into(), USER.into(), secret()),
        Err(Error::VaultUnavailable)
    ));
    assert!(!tmp.path().join(DB).exists());
    let row = store.save_profile(draft(), PasswordChange::Keep).unwrap();
    assert!(
        store
            .save_profile(edit(&row), PasswordChange::Clear)
            .is_ok()
    );
}

#[test]
fn tags_are_normalized_on_save_and_survive_a_restart() {
    let dir = fixture();
    let mut store = Store::open(dir.path()).unwrap();
    let mut d = draft();
    d.tags = vec![
        "  База  ".into(),
        "ОТЧЁТ".into(),
        "отчёт".into(),
        String::new(),
        "x".repeat(40),
    ];
    let saved = store.save_profile(d, PasswordChange::Clear).unwrap();
    let long = "x".repeat(24);
    assert_eq!(
        saved.tags,
        vec!["база".to_string(), "отчёт".to_string(), long.clone()]
    );
    // The tag list is the only new field and carries no secret.
    let raw = fs::read_to_string(dir.path().join(DB)).unwrap();
    assert!(raw.contains("база") && raw.contains(&long));
    assert!(!raw.contains("Synthetic"));
    drop(store);
    let store = Store::open(dir.path()).unwrap();
    assert_eq!(
        store.snapshot().profiles[0].tags,
        vec!["база".to_string(), "отчёт".to_string(), long]
    );
}

#[test]
fn seventeen_tags_are_capped_at_sixteen_in_visible_order() {
    let dir = fixture();
    let mut store = Store::open(dir.path()).unwrap();
    let mut d = draft();
    d.tags = (0..17).map(|i| format!("tag{i:02}")).collect();
    let saved = store.save_profile(d, PasswordChange::Clear).unwrap();
    assert_eq!(saved.tags.len(), 16);
    assert_eq!(saved.tags.first().map(String::as_str), Some("tag00"));
    assert_eq!(saved.tags.last().map(String::as_str), Some("tag15"));
    let raw = fs::read_to_string(dir.path().join(DB)).unwrap();
    assert!(!raw.contains("tag16"));
}

#[test]
fn a_leading_hash_is_search_syntax_not_part_of_the_stored_tag() {
    let dir = fixture();
    let mut store = Store::open(dir.path()).unwrap();
    let mut d = draft();
    d.tags = vec![
        "#Смена".into(),
        "смена".into(),
        "#".into(),
        "  #База ".into(),
    ];
    let saved = store.save_profile(d, PasswordChange::Clear).unwrap();
    assert_eq!(saved.tags, vec!["смена".to_string(), "база".to_string()]);
    let raw = fs::read_to_string(dir.path().join(DB)).unwrap();
    assert!(!raw.contains("#смена"), "{raw}");
    drop(store);
    let store = Store::open(dir.path()).unwrap();
    assert_eq!(
        store.snapshot().profiles[0].tags,
        vec!["смена".to_string(), "база".to_string()]
    );
}

#[test]
fn control_character_tag_is_dropped_on_save_not_stored() {
    let dir = fixture();
    let mut store = Store::open(dir.path()).unwrap();
    let mut d = draft();
    d.tags = vec!["de\u{7}mo".into(), "база".into()];
    let saved = store.save_profile(d, PasswordChange::Clear).unwrap();
    assert_eq!(saved.tags, vec!["база".to_string()]);
}

#[test]
fn hand_edited_tags_are_refused_on_open_without_rewrite() {
    let dir = fixture();
    let mut store = Store::open(dir.path()).unwrap();
    let mut d = draft();
    d.tags = vec!["база".into()];
    store.save_profile(d, PasswordChange::Clear).unwrap();
    let path = dir.path().join(DB);
    let tampered = fs::read_to_string(&path)
        .unwrap()
        .replace("\"база\"", "\"de\\u0007mo\"");
    fs::write(&path, tampered.as_bytes()).unwrap();
    assert!(Store::open(dir.path()).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), tampered);
}

#[test]
fn layout_round_trips_atomically_and_survives_restart() {
    let dir = fixture();
    let mut store = Store::open(dir.path()).unwrap();
    assert_eq!(store.layout(), "");
    let record = "portico-layout;0\n2;1;0,1;p1";
    store.save_layout(record).unwrap();
    assert_eq!(store.layout(), record);
    let path = dir.path().join("layout-v1.txt");
    assert_eq!(fs::read_to_string(&path).unwrap(), record);
    assert!(fs::read_dir(dir.path()).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .contains("layout-v1.txt.tmp")
    }));
    drop(store);
    let mut reopened = Store::open(dir.path()).unwrap();
    assert_eq!(reopened.layout(), record);
    // A second save replaces the record instead of appending to it.
    reopened.save_layout("portico-layout;0").unwrap();
    assert_eq!(reopened.layout(), "portico-layout;0");
    assert_eq!(fs::read_to_string(&path).unwrap(), "portico-layout;0");
}

#[test]
fn layout_rejects_control_bytes_and_oversize_records() {
    let dir = fixture();
    let mut store = Store::open(dir.path()).unwrap();
    let oversize = "a".repeat(4097);
    for bad in [
        "portico-layout;0\u{7}",
        "portico-layout;\t1",
        oversize.as_str(),
    ] {
        assert!(
            matches!(store.save_layout(bad), Err(Error::InvalidInput("layout"))),
            "{bad:?}"
        );
    }
    assert_eq!(store.layout(), "");
    assert!(!dir.path().join("layout-v1.txt").exists());
    // Exactly 4096 printable bytes is still accepted.
    let limit = "b".repeat(4096);
    store.save_layout(&limit).unwrap();
    assert_eq!(store.layout().len(), 4096);
}

#[test]
fn forward_size_limit_is_for_the_whole_record_and_survives_restart() {
    let dir = fixture();
    let mut store = Store::open(dir.path()).unwrap();
    let mut exact = String::from("portico-forward;1\nr1 socks proxy 1 1080 0\n");
    exact.push_str(&"\n".repeat(8192 - exact.len()));
    store.save_forwards_checked(&exact, "").unwrap();
    let too_large = format!("{exact}\n");
    assert!(portico_model::ForwardList::parse(&too_large).is_ok());
    assert!(matches!(
        store.save_forwards_checked(&too_large, &exact),
        Err(Error::InvalidInput("forwards"))
    ));
    drop(store);
    let store = Store::open(dir.path()).unwrap();
    assert_eq!(store.forward_record(), Some(exact));
}

#[test]
fn forward_disk_checked_write_distinguishes_absence_and_exact_bytes() {
    let dir = fixture();
    let mut store = Store::open(dir.path()).unwrap();
    let file = dir.path().join("forwards-v1.txt");
    let empty = "portico-forward;1\n";
    let rule = "portico-forward;1\nrule-a socks proxy 1 1080 0\n";
    assert_eq!(store.forward_record().as_deref(), Some(""));
    store.save_forwards_checked(empty, "").unwrap();
    store.save_forwards_checked(rule, empty).unwrap();
    assert_eq!(store.forward_record().as_deref(), Some(rule));
    for bad in ["", "foreign", "portico-forward;1\nbad\n"] {
        assert!(matches!(
            store.save_forwards_checked(bad, rule),
            Err(Error::InvalidInput("forwards"))
        ));
        assert_eq!(fs::read_to_string(&file).unwrap(), rule);
    }
    let external = rule.trim_end();
    fs::write(&file, external).unwrap();
    assert_eq!(store.forward_record().as_deref(), Some(external));
    assert!(matches!(
        store.save_forwards_checked(empty, rule),
        Err(Error::ChangedOnDisk)
    ));
    assert_eq!(fs::read_to_string(&file).unwrap(), external);
    fs::remove_file(&file).unwrap();
    assert!(matches!(
        store.save_forwards_checked(empty, external),
        Err(Error::ChangedOnDisk)
    ));
    assert!(!file.exists());
    fs::create_dir(&file).unwrap();
    assert_eq!(store.forward_record(), None);
    assert!(store.save_forwards_checked(empty, "").is_err());
    assert!(file.is_dir());
}

#[test]
fn forwards_round_trip_atomically_and_survive_restart() {
    let dir = fixture();
    let mut store = Store::open(dir.path()).unwrap();
    assert_eq!(store.forwards(), "");
    let record =
        "portico-forward;1\nfwd-1 local my%20rule 1 2222 22 10.0.0.5\nfwd-2 socks proxy 0 1080 0\n";
    store.save_forwards(record).unwrap();
    assert_eq!(store.forwards(), record);
    let path = dir.path().join("forwards-v1.txt");
    assert_eq!(fs::read_to_string(&path).unwrap(), record);
    assert!(fs::read_dir(dir.path()).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .contains("forwards-v1.txt.tmp")
    }));
    drop(store);
    let mut reopened = Store::open(dir.path()).unwrap();
    assert_eq!(reopened.forwards(), record);
    // A second save replaces the record instead of appending to it.
    reopened.save_forwards("portico-forward;1\n").unwrap();
    assert_eq!(reopened.forwards(), "portico-forward;1\n");
    assert_eq!(fs::read_to_string(&path).unwrap(), "portico-forward;1\n");
}

#[test]
fn forwards_reject_bad_records_and_ignore_foreign_files() {
    let dir = fixture();
    let mut store = Store::open(dir.path()).unwrap();
    let path = dir.path().join("forwards-v1.txt");
    let oversize = "a".repeat(8193);
    for bad in [
        "portico-forward;1\nfwd-1 local a\u{7}b 1 2222 22 host\n",
        "portico-forward;1\nfwd-1 local a\tb 1 2222 22 host\n",
        oversize.as_str(),
    ] {
        assert!(
            matches!(
                store.save_forwards(bad),
                Err(Error::InvalidInput("forwards"))
            ),
            "{bad:?}"
        );
    }
    assert_eq!(store.forwards(), "");
    assert!(!path.exists());
    // A foreign file written straight to disk reads back as empty and stays on disk.
    fs::write(&path, [0xffu8, 0x00, 0x07]).unwrap();
    assert_eq!(store.forwards(), "");
    assert_eq!(fs::read(&path).unwrap(), vec![0xffu8, 0x00, 0x07]);
    // Exactly 8192 printable bytes is still accepted.
    let limit = "b".repeat(8192);
    store.save_forwards(&limit).unwrap();
    assert_eq!(store.forwards().len(), 8192);
}

/// Save a batch of new profiles through the group-edit path.
fn new_named(name: &str, port: u16) -> ProfileDraft {
    let mut d = draft();
    d.name = name.into();
    d.port = port;
    d.id = None;
    d
}

#[test]
fn an_empty_batch_is_refused_before_any_write() {
    let dir = fixture();
    let mut store = Store::open(dir.path()).unwrap();
    store
        .save_profile(new_named("Существующий", 22), PasswordChange::Clear)
        .unwrap();
    let before = fs::read(dir.path().join(DB)).unwrap();

    let err = store.save_profiles(Vec::new()).unwrap_err();
    assert!(matches!(err, Error::InvalidInput("empty batch")), "{err:?}");
    assert_eq!(fs::read(dir.path().join(DB)).unwrap(), before);
    assert_eq!(store.snapshot().profiles.len(), 1);
}

#[test]
fn a_batch_creates_every_profile_once_and_survives_a_restart() {
    let dir = fixture();
    let mut store = Store::open(dir.path()).unwrap();
    let metas = store
        .save_profiles(vec![
            new_named("Первый", 22),
            new_named("Второй", 2222),
            new_named("Третий", 2223),
        ])
        .unwrap();
    assert_eq!(metas.len(), 3);
    let ids: Vec<&str> = metas.iter().map(|m| m.id.as_str()).collect();
    for (index, id) in ids.iter().enumerate() {
        assert!(!id.is_empty(), "draft {index} must get a generated id");
        assert!(
            !ids[..index].contains(id),
            "draft {index} reused an earlier id"
        );
    }
    assert_eq!(store.snapshot().profiles.len(), 3);

    drop(store);
    let store = Store::open(dir.path()).unwrap();
    let snap = store.snapshot();
    let names: Vec<&str> = snap.profiles.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, vec!["Первый", "Второй", "Третий"]);
    let ports: Vec<u16> = snap.profiles.iter().map(|p| p.port).collect();
    assert_eq!(ports, vec![22, 2222, 2223]);
    // No secret reached the file through the batch path.
    let raw = fs::read_to_string(dir.path().join(DB)).unwrap();
    assert!(!raw.contains("Synthetic"));
}

#[test]
fn a_batch_updates_existing_profiles_in_place_without_duplicates() {
    let dir = fixture();
    let mut store = Store::open(dir.path()).unwrap();
    let first = store
        .save_profile(new_named("Первый", 22), PasswordChange::Clear)
        .unwrap();
    let second = store
        .save_profile(new_named("Второй", 2222), PasswordChange::Clear)
        .unwrap();

    let mut a = edit(&first);
    a.folder = "Сеансы/Новая".into();
    a.tags = vec!["#Смена".into()];
    let mut b = edit(&second);
    b.folder = "Сеансы/Новая".into();
    b.tags = vec!["#Смена".into()];
    let metas = store.save_profiles(vec![a, b]).unwrap();
    assert_eq!(metas.len(), 2);
    assert_eq!(store.snapshot().profiles.len(), 2);
    assert_eq!(metas[0].id, first.id);
    assert_eq!(metas[1].id, second.id);

    drop(store);
    let store = Store::open(dir.path()).unwrap();
    for profile in &store.snapshot().profiles {
        assert_eq!(profile.folder, "Сеансы/Новая");
        assert_eq!(profile.tags, vec!["смена".to_string()]);
        // Endpoints are untouched by a folder/tag-only group edit.
        assert_eq!(profile.host, HOST);
        assert_eq!(profile.username, USER);
    }
    assert_eq!(store.snapshot().profiles.len(), 2);
}

#[test]
fn a_failing_draft_leaves_the_whole_batch_and_the_file_untouched() {
    let dir = fixture();
    let mut store = Store::open(dir.path()).unwrap();
    let existing = store
        .save_profile(new_named("Существующий", 22), PasswordChange::Clear)
        .unwrap();
    let before = fs::read(dir.path().join(DB)).unwrap();

    // The second draft has port 0: nothing from the batch may be written.
    let err = store
        .save_profiles(vec![new_named("Годный", 2222), new_named("Плохой", 0)])
        .unwrap_err();
    assert!(matches!(err, Error::InvalidInput("endpoint")), "{err:?}");
    assert_eq!(fs::read(dir.path().join(DB)).unwrap(), before);
    assert_eq!(store.snapshot().profiles.len(), 1);
    assert_eq!(store.snapshot().profiles[0].id, existing.id);

    // The same holds when the failing draft comes first: no partial prefix.
    let err = store
        .save_profiles(vec![new_named("Плохой", 0), new_named("Годный", 2222)])
        .unwrap_err();
    assert!(matches!(err, Error::InvalidInput("endpoint")), "{err:?}");
    assert_eq!(fs::read(dir.path().join(DB)).unwrap(), before);
    assert_eq!(store.snapshot().profiles.len(), 1);
}
