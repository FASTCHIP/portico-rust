use std::{fs, path::Path, process::Command};

use portico_model::{PasswordChange, ProfileDraft, Protocol, SecretText};
use serde_json::Value;

use super::PASSWORD_OPENS;
use crate::{Error, Store};

const CHILD: &str = "PORTICO_TEST_ATTESTATION_FIXTURE";
const DB: &str = "profiles-v1.json";
const PINS: &str = "ssh-pins-v1.json";
const HOST: &str = "attestation.invalid";
const USER: &str = "test-user";
const MARKER: &str = "test-only-passphrase-90a822c7";
const PREFIX: &str = "portico-attestation-test-";

fn fixture() -> tempfile::TempDir {
    tempfile::Builder::new().prefix(PREFIX).tempdir().unwrap()
}

fn opens() -> usize {
    PASSWORD_OPENS.with(std::cell::Cell::get)
}

fn populate(path: &Path) {
    let mut store = Store::open(path).unwrap();
    let secret = || SecretText::new(MARKER.into());
    store
        .create_account("fixture account".into(), USER.into(), secret())
        .unwrap();
    store
        .save_profile(
            ProfileDraft {
                icon: None,
                resolution: Default::default(),
                rdp_options: Default::default(),
                gateway: None,
                id: None,
                name: "fixture profile".into(),
                folder: "fixture".into(),
                protocol: Protocol::Ssh,
                host: HOST.into(),
                port: 22,
                username: USER.into(),
                tags: Vec::new(),
            },
            PasswordChange::New(secret()),
        )
        .unwrap();
    assert_eq!(opens(), 2); // Positive control: instrument the real DPAPI password call.
}

fn check_read_only(path: &Path) {
    let before = opens();
    let store = Store::open(path).unwrap();
    assert_eq!(opens(), before, "open decrypted a password");
    let snapshot = store.snapshot();
    assert_eq!(opens(), before, "snapshot decrypted a password");
    assert_eq!(snapshot.accounts.len(), 1);
    assert_eq!(snapshot.profiles.len(), 1);
    // Both file formats use metadata only even when both credential classes exist.
    for (name, format) in [
        (
            "native-fixture.json",
            crate::adapter::ExportFormat::NativeJson,
        ),
        (
            "legacy-fixture.json",
            crate::adapter::ExportFormat::PorticoJson,
        ),
    ] {
        let file = path.join(name);
        store.export_metadata_file(&file, format).unwrap();
        let output = fs::read_to_string(&file).unwrap();
        for forbidden in [
            MARKER,
            "\"attestation\"",
            "\"dpapi\"",
            "\"has_password\"",
            "\"accounts\"",
            "\"password\":",
        ] {
            assert!(!output.contains(forbidden));
        }
        fs::remove_file(file).unwrap();
        assert_eq!(opens(), before, "export decrypted a password");
    }
    let row = &snapshot.profiles[0];
    assert!(row.has_password);
    assert!(
        store
            .with_transport_password(&row.id, Protocol::Ssh, HOST, 22, USER, |pw| pw
                == Some(MARKER))
            .unwrap()
    );
    assert_eq!(opens(), before + 1);
}

#[test]
fn real_dpapi_password_opens_are_lazy_even_after_process_restart() {
    let tmp = fixture();
    populate(tmp.path());
    check_read_only(tmp.path());
    let db = fs::read(tmp.path().join(DB)).unwrap();
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "vault::tests::fresh_process_attestation_probe"])
        .env(CHILD, tmp.path())
        .output()
        .unwrap();
    assert!(
        child.status.success(),
        "fresh process failed: {:?}",
        child.status
    );
    assert_eq!(
        fs::read(tmp.path().join("attestation-probe-ok")).unwrap(),
        b"0/0/1"
    );
    for bytes in [&db, &child.stdout, &child.stderr] {
        assert!(!bytes.windows(MARKER.len()).any(|p| p == MARKER.as_bytes()));
    }
    assert_eq!(fs::read(tmp.path().join(DB)).unwrap(), db);
}

#[test]
fn a_manual_macro_is_not_opened_for_startup_snapshot_or_metadata_export() {
    let tmp = fixture();
    let mut store = Store::open(tmp.path()).unwrap();
    let m = store
        .save_macro(
            "Short macro".into(),
            SecretText::new("echo private-fixture-step".into()),
        )
        .unwrap();
    drop(store);
    let baseline = opens();
    let s = Store::open(tmp.path()).unwrap();
    assert_eq!(s.snapshot().macros.len(), 1);
    assert_eq!(opens(), baseline);
    let dest = tmp.path().join("control.json");
    s.export_metadata_file(&dest, crate::adapter::ExportFormat::PorticoJson)
        .unwrap();
    assert!(!fs::read_to_string(dest).unwrap().contains("Short macro"));
    assert_eq!(opens(), baseline);
    s.use_macro(&m.id, |line| assert_eq!(line, "echo private-fixture-step"))
        .unwrap();
    assert_eq!(opens(), baseline + 1);
}

#[test]
fn fresh_process_attestation_probe() {
    let Some(path) = std::env::var_os(CHILD) else {
        return;
    };
    let path = Path::new(&path);
    assert_eq!(path.parent(), Some(std::env::temp_dir().as_path()));
    assert!(
        path.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with(PREFIX))
    );
    assert_eq!(opens(), 0);
    check_read_only(path);
    assert_eq!(opens(), 1);
    fs::write(path.join("attestation-probe-ok"), b"0/0/1").unwrap();
}

#[test]
fn tampered_dpapi_key_reference_ciphertext_attestation_and_binding_never_open_passwords_or_write() {
    let tmp = fixture();
    populate(tmp.path());
    let db = tmp.path().join(DB);
    let pins = tmp.path().join(PINS);
    let pin_bytes = br#"{"version":1,"entries":[]}"#;
    fs::write(&pins, pin_bytes).unwrap();
    let original: Value = serde_json::from_slice(&fs::read(&db).unwrap()).unwrap();
    for case in 0..8 {
        let mut bad = original.clone();
        let profile = &mut bad["profiles"][0];
        match case {
            // DPAPI blob master-key GUID starts at offset 24; mutate its serialized reference,
            // not the real key store. Test both independent ciphertexts.
            0 => flip(&mut profile["password"]["dpapi"], 24),
            1 => flip(&mut profile["password"]["attestation"], 24),
            2 => flip(&mut profile["password"]["dpapi"], 100),
            3 => profile["fields"]["host"] = "elsewhere.invalid".into(),
            4 => {
                profile["password"]["version"] = 1.into();
                profile["password"]
                    .as_object_mut()
                    .unwrap()
                    .remove("attestation");
            }
            5 => profile["password"]["attestation"] = profile["password"]["dpapi"].clone(),
            6 => bad["accounts"][0]["meta"]["username"] = "wrong-user".into(),
            _ => profile["password"] = original["accounts"][0]["password"].clone(),
        }
        assert_ne!(bad, original);
        let bytes = serde_json::to_vec(&bad).unwrap();
        fs::write(&db, &bytes).unwrap();
        let before = opens();
        assert!(
            matches!(
                Store::open(tmp.path()),
                Err(Error::CredentialLocked | Error::InvalidStore)
            ),
            "mutation {case} accepted"
        );
        assert_eq!(opens(), before);
        assert_eq!(fs::read(&db).unwrap(), bytes);
        assert_eq!(fs::read(&pins).unwrap(), pin_bytes);
    }
}

fn flip(bytes: &mut Value, index: usize) {
    let val = &mut bytes[index];
    *val = (val.as_u64().unwrap() ^ 1).into();
}
