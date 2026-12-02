use portico_app::start;
use portico_model::{
    Command, Event,
    command_queue::CommandSender,
    interchange::{Destination, Operation, ResultEvent, Source},
};
use std::{path::Path, sync::mpsc::Receiver, time::Duration};
fn send(tx: &CommandSender, op: Operation) {
    tx.send(Command::Interchange(op)).unwrap()
}
fn read(rx: &Receiver<Event>) -> ResultEvent {
    loop {
        if let Event::Interchange(result) = rx
            .recv_timeout(Duration::from_secs(8))
            .expect("interchange completed")
        {
            return result;
        }
    }
}
fn source(path: &Path, names: &[&str]) {
    let rows=names.iter().map(|name|serde_json::json!({"id":"never-reuse", "name": name, "folder":"Imported", "protocol":"ssh", "cfg":{"host":"127.0.0.1","port":22,"username":"synthetic","password":"secret-must-not-leak","privateKey":"another-secret","auth":"password"}})).collect::<Vec<_>>();
    std::fs::write(path,serde_json::to_vec(&serde_json::json!({"format":"portico-sessions-v1","sessions":rows,"folders":["Extra"]})).unwrap()).unwrap();
}
#[test]
fn selection_is_explicit_frozen_one_use_and_export_is_metadata_only() {
    let temp = tempfile::tempdir().unwrap();
    let input = temp.path().join("source.json");
    source(&input, &["Keep One", "Skip Two"]);
    let db = temp.path().join("profile");
    let (tx, rx, backend) = start(&db).unwrap();
    assert!(matches!(rx.recv().unwrap(), Event::Snapshot(_)));
    send(
        &tx,
        Operation::Preview {
            request: 1,
            path: input.clone(),
            format: Source::PorticoJson,
        },
    );
    let p = read(&rx);
    assert!(!format!("{p:?}").contains("secret-must-not-leak"));
    let ResultEvent::Preview { rows, folders, .. } = p else {
        panic!("no preview")
    };
    assert_eq!((rows.len(), folders), (2, 1));
    send(
        &tx,
        Operation::Apply {
            request: 2,
            selected: vec![0],
            include_folders: true,
        },
    );
    assert!(matches!(
        read(&rx),
        ResultEvent::Rejected { request: 2, .. }
    ));
    source(&input, &["Changed after preview"]);
    send(
        &tx,
        Operation::Apply {
            request: 1,
            selected: vec![0],
            include_folders: false,
        },
    );
    assert!(matches!(read(&rx), ResultEvent::Applied { added: 1, .. }));
    send(
        &tx,
        Operation::Apply {
            request: 1,
            selected: vec![1],
            include_folders: true,
        },
    );
    assert!(matches!(read(&rx), ResultEvent::Rejected { .. }));
    let out = temp.path().join("export.json");
    send(
        &tx,
        Operation::Export {
            request: 3,
            path: out.clone(),
            format: Destination::PorticoJson,
        },
    );
    assert!(matches!(read(&rx), ResultEvent::Exported { request: 3 }));
    let saved = std::fs::read_to_string(&out).unwrap();
    for s in [
        "secret-must-not-leak",
        "another-secret",
        "privateKey",
        "Changed after preview",
        "Skip Two",
        "Extra",
    ] {
        assert!(!saved.contains(s));
    }
    assert!(saved.contains("Keep One"));
    send(
        &tx,
        Operation::Export {
            request: 4,
            path: out.clone(),
            format: Destination::NativeJson,
        },
    );
    assert!(matches!(read(&rx), ResultEvent::Rejected { .. }));
    assert_eq!(saved, std::fs::read_to_string(&out).unwrap());
    send(
        &tx,
        Operation::Preview {
            request: 5,
            path: out,
            format: Source::PorticoJson,
        },
    );
    assert!(matches!(read(&rx), ResultEvent::Preview { .. }));
    send(
        &tx,
        Operation::Apply {
            request: 5,
            selected: vec![0],
            include_folders: false,
        },
    );
    assert!(matches!(read(&rx), ResultEvent::Applied { added: 0, .. }));
    source(&input, &["Cancelled source"]);
    send(
        &tx,
        Operation::Preview {
            request: 6,
            path: input,
            format: Source::PorticoJson,
        },
    );
    assert!(matches!(read(&rx), ResultEvent::Preview { request: 6, .. }));
    send(&tx, Operation::Cancel { request: 6 });
    send(
        &tx,
        Operation::Apply {
            request: 6,
            selected: vec![0],
            include_folders: true,
        },
    );
    assert!(matches!(read(&rx), ResultEvent::Rejected { .. }));
    drop(tx);
    drop(rx);
    backend.join().unwrap();
    let s = portico_profiles::Store::open(&db).unwrap();
    assert_eq!(s.snapshot().profiles.len(), 1);
    assert!(!s.snapshot().profiles[0].has_password);
    assert!(s.ssh_pin("127.0.0.1", 22).unwrap().is_none());
}
