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
