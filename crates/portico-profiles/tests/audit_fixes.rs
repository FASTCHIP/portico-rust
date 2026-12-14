use portico_model::{
    PasswordChange, ProfileDraft, Protocol, SessionIcon, Settings,
    interchange::{Destination, Source},
    rdp::{Depth, Options, Resolution},
};
use portico_profiles::{
    Store,
    adapter::{ExportFormat, ImportFormat, preview_import_file},
};
use std::fs;
#[test]
fn default_format_reopens_in_empty_store_with_all_rdp_options() {
    let h = tempfile::tempdir().unwrap();
    let mut src = Store::open(&h.path().join("source")).unwrap();
    let opts = Options {
        strict_name: true,
        depth: Depth::Bpp16,
        wallpaper: false,
        dragging: true,
        animations: true,
        styles: false,
        smoothing: false,
        composition: true,
        // Текстовый канал буфера обмена тоже обязан пережить экспорт и импорт.
        clipboard: portico_model::rdp::clipboard::Policy {
            to_remote: true,
            to_local: false,
        },
    };
    src.save_profile(
        ProfileDraft {
            gateway: None,
            icon: Some(SessionIcon::Rack),
            rdp_options: opts,
            resolution: Resolution::FullHd,
            id: None,
            name: "QA".into(),
            folder: "grp".into(),
            protocol: Protocol::Rdp,
            host: "qa.invalid".into(),
            port: 3389,
            username: "qa".into(),
            tags: Vec::new(),
        },
        PasswordChange::Clear,
    )
    .unwrap();
    let p = h.path().join("book.json");
    assert_eq!(Destination::default(), Destination::NativeJson);
    assert_eq!(Source::default(), Source::NativeJson);
    src.export_metadata_file(&p, ExportFormat::NativeJson)
        .unwrap();
    let prev = preview_import_file(&p, ImportFormat::NativeJson).unwrap();
    let target = h.path().join("target");
    let mut dest = Store::open(&target).unwrap();
    dest.apply_import_preview(&prev, &[0], true).unwrap();
    drop(dest);
    let s = Store::open(&target).unwrap().snapshot().profiles.remove(0);
    assert_eq!(
        (s.icon, s.resolution, s.rdp_options),
        (Some(SessionIcon::Rack), Resolution::FullHd, opts)
    );
}
#[test]
fn old_mouse_behaviour_migrated_once_and_explicit_off_survives() {
    let h = tempfile::tempdir().unwrap();
    let dir = h.path().join("profile");
    let mut s = Store::open(&dir).unwrap();
    s.save_settings(Settings {
        font_size: 18,
        ..Settings::default()
    })
    .unwrap();
    drop(s);
    let p = dir.join("profiles-v1.json");
    let mut db: serde_json::Value = serde_json::from_slice(&fs::read(&p).unwrap()).unwrap();
    let opt = &mut db["settings"];
    opt["terminal_font"] = "Consolas".into();
    opt["rdp_quality"] = "slow".into();
    opt["copy_on_select"] = false.into();
    fs::write(&p, serde_json::to_vec(&db).unwrap()).unwrap();
    let mut s = Store::open(&dir).unwrap();
    let mut opt = s.snapshot().settings;
    assert_eq!(opt.font_size, 18);
    assert!(opt.copy_on_select);
    opt.copy_on_select = false;
    s.save_settings(opt).unwrap();
    drop(s);
    assert!(
        !Store::open(&dir)
            .unwrap()
            .snapshot()
            .settings
            .copy_on_select
    );
    let db = fs::read_to_string(&p).unwrap();
    assert!(!db.contains("terminal_font") && !db.contains("rdp_quality"));
}
#[cfg(windows)]
#[test]
fn recovery_is_private_survives_reopen_and_never_clobbers_or_prunes() {
    let h = tempfile::tempdir().unwrap();
    let dir = h.path().join("profile");
    let s = Store::open(&dir).unwrap();
    let body = b"\xef\xbb\xbfQA recovery fixture\r\n";
    let draft = s.save_editor_recovery(body).unwrap();
    assert!(
        !fs::read(&draft)
            .unwrap()
            .windows(body.len())
            .any(|x| x == body)
    );
    let other = draft.parent().unwrap().join("draft-old.txt");
    fs::write(&other, b"old fixture").unwrap();
    assert!(Store::delete_editor_copy(&draft).is_err());
    for _ in 2..32 {
        s.save_editor_recovery(b"x").unwrap();
    }
    assert!(s.save_editor_recovery(body).is_err());
    drop(s);
    let list = Store::list_editor_copies(&dir).unwrap();
    assert_eq!(list.len(), 32);
    let output = h.path().join("plain.txt");
    Store::recover_editor_copy(&draft, &output).unwrap();
    assert_eq!(fs::read(&output).unwrap(), body);
    assert!(Store::recover_editor_copy(&draft, &output).is_err());
    let corrupt = h.path().join("broken.dpapi");
    fs::write(&corrupt, b"bad").unwrap();
    assert!(Store::recover_editor_copy(&corrupt, &h.path().join("absent")).is_err());
    assert!(!h.path().join("absent").exists());
    assert!(Store::delete_editor_copy(&output).is_err());
    Store::delete_editor_copy(&draft).unwrap();
    assert_eq!(fs::read(other).unwrap(), b"old fixture");
    let s = Store::open(&dir).unwrap();
    let empty = s.save_editor_recovery(b"").unwrap();
    let q = h.path().join("empty.txt");
    Store::recover_editor_copy(&empty, &q).unwrap();
    assert_eq!(fs::metadata(q).unwrap().len(), 0);
}

#[cfg(windows)]
#[test]
fn audit_recovery_quota_counts_only_real_drafts_and_preserves_after_drop() {
    let h = tempfile::tempdir().unwrap();
    let dir = h.path().join("profile");
    let s = Store::open(&dir).unwrap();

    // Create the editor-recovery directory via one legitimate save.
    let first = s.save_editor_recovery(b"seed").unwrap();
    let rec_dir = first.parent().unwrap().to_owned();

    // 30 more real drafts → 31 total.
    for i in 0..30 {
        s.save_editor_recovery(format!("payload-{i}").as_bytes())
            .unwrap();
    }

    // Unrelated files that must NOT count toward the quota.
    fs::write(rec_dir.join("notes.txt"), b"unrelated").unwrap();
    fs::write(rec_dir.join("draft-.dpapi"), b"empty-suffix").unwrap(); // empty token
    fs::create_dir(rec_dir.join("draft-subdir.dpapi")).unwrap(); // directory

    // 32nd save must succeed (quota is 32).
    let thirty_second = s.save_editor_recovery(b"32nd").unwrap();

    // 33rd save must fail with Limit.
    assert!(matches!(
        s.save_editor_recovery(b"33rd"),
        Err(portico_profiles::Error::Limit)
    ));

    drop(s);

    // Exactly 32 real drafts are listed; unrelated files are excluded.
    let list = Store::list_editor_copies(&dir).unwrap();
    assert_eq!(list.len(), 32);
    assert!(!list.contains(&rec_dir.join("notes.txt")));
    assert!(!list.contains(&rec_dir.join("draft-.dpapi")));

    // All 32 files survive the drop (no pruning on reopen).
    for p in &list {
        assert!(p.exists(), "draft {} was pruned", p.display());
    }
    let actual = fs::canonicalize(&thirty_second).unwrap();
    assert!(list.iter().any(|p| fs::canonicalize(p).unwrap() == actual));
    let dest = h.path().join("check.txt");
    Store::recover_editor_copy(&thirty_second, &dest).unwrap();
    assert_eq!(fs::read(dest).unwrap(), b"32nd");
    assert_eq!(fs::read(rec_dir.join("notes.txt")).unwrap(), b"unrelated");
    assert_eq!(
        fs::read(rec_dir.join("draft-.dpapi")).unwrap(),
        b"empty-suffix"
    );
    assert!(rec_dir.join("draft-subdir.dpapi").is_dir());
}

/// Свойства текстового канала буфера: направление переживает сохранение,
/// а профиль старого формата без ключа `clipboard` читается как выключенный.
#[test]
fn clipboard_directions_survive_save_and_reopen() {
    use portico_model::rdp::clipboard::Policy;
    let h = tempfile::tempdir().unwrap();
    let root = h.path().join("store");
    {
        let mut s = Store::open(&root).unwrap();
        s.save_profile(
            draft_with(Policy {
                to_remote: true,
                to_local: false,
            }),
            PasswordChange::Clear,
        )
        .unwrap();
    }
    let p = Store::open(&root).unwrap().snapshot().profiles.remove(0);
    assert_eq!(
        p.rdp_options.clipboard,
        Policy {
            to_remote: true,
            to_local: false
        }
    );
}

#[test]
fn profile_without_clipboard_key_loads_with_both_directions_off() {
    use portico_model::rdp::clipboard::Policy;
    let h = tempfile::tempdir().unwrap();
    let root = h.path().join("store");
    {
        let mut s = Store::open(&root).unwrap();
        s.save_profile(
            draft_with(Policy {
                to_remote: true,
                to_local: true,
            }),
            PasswordChange::Clear,
        )
        .unwrap();
    }
    // Профиль старой версии: ключа `clipboard` в сохранённых параметрах нет.
    let path = root.join("profiles-v1.json");
    let mut db: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let options = db["profiles"][0]["fields"]["rdp_options"]
        .as_object_mut()
        .expect("rdp_options записаны, потому что отличаются от умолчаний");
    assert!(
        options.remove("clipboard").is_some(),
        "предпосылка теста: ключ был записан"
    );
    fs::write(&path, serde_json::to_vec(&db).unwrap()).unwrap();

    let p = Store::open(&root).unwrap().snapshot().profiles.remove(0);
    assert_eq!(
        p.rdp_options.clipboard,
        Policy::default(),
        "без ключа — оба направления выключены"
    );
    assert!(!p.rdp_options.wallpaper, "остальные параметры не сброшены");
    assert_eq!(p.resolution, Resolution::FullHd);
}

#[test]
fn partial_clipboard_object_keeps_the_other_options() {
    use portico_model::rdp::clipboard::Policy;
    let h = tempfile::tempdir().unwrap();
    let root = h.path().join("store");
    {
        let mut s = Store::open(&root).unwrap();
        s.save_profile(
            draft_with(Policy {
                to_remote: false,
                to_local: true,
            }),
            PasswordChange::Clear,
        )
        .unwrap();
    }
    let path = root.join("profiles-v1.json");
    let mut db: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    db["profiles"][0]["fields"]["rdp_options"]["clipboard"] =
        serde_json::json!({ "to_local": true });
    fs::write(&path, serde_json::to_vec(&db).unwrap()).unwrap();
    let p = Store::open(&root).unwrap().snapshot().profiles.remove(0);
    assert_eq!(
        p.rdp_options.clipboard,
        Policy {
            to_remote: false,
            to_local: true
        }
    );
    assert!(p.rdp_options.dragging && p.rdp_options.animations);
}

fn draft_with(policy: portico_model::rdp::clipboard::Policy) -> ProfileDraft {
    ProfileDraft {
        gateway: None,
        icon: None,
        rdp_options: Options {
            strict_name: true,
            depth: Depth::Bpp24,
            wallpaper: false,
            dragging: true,
            animations: true,
            styles: true,
            smoothing: true,
            composition: false,
            clipboard: policy,
        },
        resolution: Resolution::FullHd,
        id: None,
        name: "QA".into(),
        folder: String::new(),
        protocol: Protocol::Rdp,
        host: "qa.invalid".into(),
        port: 3389,
        username: "qa".into(),
        tags: Vec::new(),
    }
}
