#![cfg(windows)]
use portico_model::SecretText;
use portico_profiles::Store;
use std::fs;
#[test]
fn manual_macros_private_named_restore_delete_and_refuse_changed_owner() {
    let temp = tempfile::tempdir().unwrap();
    let p = temp.path();
    let path = p.join("macros-v1.json");
    let mut s = Store::open(p).unwrap();
    let script = "echo SAFE_MACRO_SENTINEL\necho Тест";
    let m = s
        .save_macro("Example".into(), SecretText::new(script.into()))
        .unwrap();
    assert!(
        s.save_macro("example".into(), SecretText::new("echo duplicate".into()))
            .is_err()
    );
    let raw = fs::read_to_string(&path).unwrap();
    assert!(!raw.contains("SAFE_MACRO_SENTINEL"));
    assert!(!format!("{:?}", s.snapshot()).contains("SAFE_MACRO_SENTINEL"));
    assert!(
        !serde_json::to_string(&s.export_metadata().unwrap())
            .unwrap()
            .contains("Example")
    );
    drop(s);
    let mut s = Store::open(p).unwrap();
    assert_eq!(s.snapshot().macros.as_slice(), std::slice::from_ref(&m));
    assert_eq!(s.use_macro(&m.id, |body| body.to_owned()).unwrap(), script);
    assert!(
        s.save_macro(
            "disallowed".into(),
            SecretText::new("echo ok\rsecond".into())
        )
        .is_err()
    );
    assert!(
        s.save_macro("empty step".into(), SecretText::new("one\n\ntwo".into()))
            .is_err()
    );
    assert_eq!(raw, fs::read_to_string(&path).unwrap());
    let mut altered: serde_json::Value = serde_json::from_str(&raw).unwrap();
    altered["items"][0]["meta"]["name"] = "Other".into();
    let changed = serde_json::to_string(&altered).unwrap();
    fs::write(&path, &changed).unwrap();
    assert!(
        s.use_macro(&m.id, |_| panic!("modified macro executed"))
            .is_err()
    );
    assert!(s.remove_macro(&m.id).is_err());
    drop(s);
    assert!(Store::open(p).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), changed);
    fs::write(&path, raw).unwrap();
    let mut s = Store::open(p).unwrap();
    s.remove_macro(&m.id).unwrap();
    drop(s);
    let s = Store::open(p).unwrap();
    assert!(s.snapshot().macros.is_empty());
    assert!(
        s.use_macro(&m.id, |_| panic!("deleted macro executed"))
            .is_err()
    );
}
