//! Real SSH and SFTP packets against the independent npm ssh2 fixture.
use portico_ssh::{
    Credential, Endpoint, Error, HostPin, Pty, PtyEvent, TerminalSize, TransferLimits,
    connect_verified, probe_host_key,
};
use std::{
    io::{BufRead, BufReader, Read, Write},
    path::PathBuf,
    process::{Child, ChildStdout, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

#[path = "cases/editor.rs"]
mod editor;
#[path = "cases/interactive.rs"]
mod interactive;
#[path = "cases/jump.rs"]
mod jump;
#[path = "cases/socks5.rs"]
mod socks5;

struct Fixture {
    child: Child,
    output: BufReader<ChildStdout>,
    // The peer only writes to stderr when it fails to start (missing module,
    // rejected key, bind error). Keep it so an early exit is diagnosable.
    errors: Arc<Mutex<String>>,
}
impl Fixture {
    fn start() -> Self {
        Self::start_args(&[])
    }
    fn start_args(args: &[&str]) -> Self {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let node = std::env::var_os("PORTICO_QA_NODE")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                let known = PathBuf::from("C:/Program Files/nodejs/node.exe");
                if cfg!(windows) && known.is_file() {
                    known
                } else {
                    PathBuf::from("node")
                }
            });
        let mut child = Command::new(node)
            .arg(root.join("tests/fixture.cjs"))
            .args(args)
            .env_remove("SSH_AUTH_SOCK")
            .env_remove("SSH_AGENT_PID")
            .env_remove("NODE_OPTIONS")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start local ssh2 QA");
        let output = BufReader::new(child.stdout.take().unwrap());
        let errors = Arc::new(Mutex::new(String::new()));
        if let Some(mut pipe) = child.stderr.take() {
            let sink = Arc::clone(&errors);
            // Detached reader: the peer writes nothing on success, so this
            // thread ends with the process and never blocks a test.
            std::thread::spawn(move || {
                let mut text = String::new();
                let _ = pipe.read_to_string(&mut text);
                if let Ok(mut slot) = sink.lock() {
                    slot.push_str(&text);
                }
            });
        }
        Self {
            child,
            output,
            errors,
        }
    }
    fn line(&mut self) -> String {
        let mut result = String::new();
        if self.output.read_line(&mut result).unwrap() == 0 {
            panic!("fixture exited early: {}", self.failure_text());
        }
        result.trim_end().into()
    }
    // Give the stderr reader a bounded moment to finish, then report it.
    fn failure_text(&mut self) -> String {
        let exited = matches!(self.child.try_wait(), Ok(Some(_)));
        for _ in 0..50 {
            let text = self
                .errors
                .lock()
                .map(|s| s.trim().to_owned())
                .unwrap_or_default();
            if !text.is_empty() || exited {
                if exited {
                    std::thread::sleep(Duration::from_millis(20));
                    return self
                        .errors
                        .lock()
                        .map(|s| s.trim().to_owned())
                        .unwrap_or_default();
                }
                return text;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        self.errors
            .lock()
            .map(|s| s.trim().to_owned())
            .unwrap_or_default()
    }
    fn status(&mut self) -> String {
        self.command(b"status\n");
        self.line()
    }
    // A stdin write and an SFTP request go through different transports. Wait for
    // the peer to apply the mutation instead of assuming their arrival order.
    fn mutate(&mut self, command: &[u8]) {
        self.command(command);
        self.command(b"sync\n");
        assert_eq!(self.line(), "synced");
    }
    fn command(&mut self, command: &[u8]) {
        self.child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(command)
            .unwrap();
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(mut pipe) = self.child.stdin.take() {
            let _ = pipe.write_all(b"quit\n");
        }
        for _ in 0..50 {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

async fn expect_output(pty: &mut Pty, expected: &[u8]) {
    let mut actual = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !actual
            .windows(expected.len())
            .any(|window| window == expected)
        {
            let PtyEvent::Output(bytes) = pty.read().await else {
                panic!(
                    "expected PTY data, received {:?}",
                    String::from_utf8_lossy(&actual)
                )
            };
            actual.extend(bytes);
            assert!(
                actual.len() <= 16 * 1024,
                "PTY output limit exceeded in fixture"
            );
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "PTY reply timeout; got {:?}, wanted {:?}",
            String::from_utf8_lossy(&actual),
            String::from_utf8_lossy(expected)
        )
    });
}

#[tokio::test]
async fn independent_loopback() {
    let mut server = Fixture::start();
    let endpoint = Endpoint::new("127.0.0.1", server.line().parse().unwrap()).unwrap();
    let expected_fingerprint = server.line();
    let encoded = zeroize::Zeroizing::new(server.line().replace("\\n", "\n"));
    let key = russh::keys::decode_secret_key(&encoded, None).unwrap();
    assert_ne!(expected_fingerprint, "");
    let observed = probe_host_key(&endpoint).await.unwrap();
    assert_eq!(observed.fingerprint(), expected_fingerprint);
    let observed = observed.approve();
    let wrong_pin = HostPin::new(endpoint.clone(), key.public_key().clone());
    let source_calls = AtomicUsize::new(0);
    let attempt = async {
        let connection = connect_verified(&endpoint, &wrong_pin).await?;
        connection
            .authenticate("synthetic", || async {
                source_calls.fetch_add(1, Ordering::SeqCst);
                Ok(Credential::password("fixture-only"))
            })
            .await
    }
    .await;
    assert!(
        matches!(attempt, Err(Error::HostKeyMismatch { actual, .. }) if actual == expected_fingerprint)
    );
    assert_eq!(source_calls.load(Ordering::SeqCst), 0);
    let before_auth = server.status();
    assert!(before_auth.contains(r#""connections":2,"auth":[]"#));
    println!("probe + wrong pin: credential source calls=0; server {before_auth}");
    let wrong_port = if endpoint.port() == 65535 {
        65534
    } else {
        endpoint.port() + 1
    };
    assert!(matches!(
        connect_verified(&Endpoint::new("127.0.0.1", wrong_port).unwrap(), &observed).await,
        Err(Error::WrongPinEndpoint { .. })
    ));
    assert!(server.status().contains(r#""connections":2,"auth":[]"#));

    let session = connect_verified(&endpoint, &observed)
        .await
        .unwrap()
        .authenticate("synthetic", || async {
            source_calls.fetch_add(1, Ordering::SeqCst);
            Ok(Credential::password("fixture-only"))
        })
        .await
        .unwrap();
    assert_eq!(source_calls.load(Ordering::SeqCst), 1);
    let mut pty = session
        .open_pty("xterm-256color", TerminalSize::cells(80, 24))
        .await
        .unwrap();
    expect_output(&mut pty, b"fixture-pty-ready").await;
    pty.write(b"size\r").await.unwrap();
    expect_output(&mut pty, b"fixture-size:80x24").await;
    pty.write(b"typed input\r").await.unwrap();
    expect_output(&mut pty, b"fixture-echo:typed input").await;
    pty.resize(TerminalSize::cells(132, 38)).await.unwrap();
    pty.write(b"wait-resize\r").await.unwrap();
    expect_output(&mut pty, b"fixture-size:132x38").await;
    let limits = TransferLimits {
        max_file_bytes: 150_000,
        max_entries: 3,
    };
    let mut sftp = session.open_sftp(limits).await.unwrap();
    assert!(matches!(
        session.open_sftp(limits).await,
        Err(Error::Limit(_))
    ));
    let root = sftp.read_dir(".").await.unwrap();
    assert_eq!(root.path, "/");
    assert!(
        root.entries
            .iter()
            .any(|entry| entry.name == "nested" && entry.is_dir())
    );
    let nested = sftp.read_dir("/nested").await.unwrap();
    assert_eq!(nested.entries[0].name, "seed.bin");
    assert_eq!(nested.entries[0].size, Some(3));
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.bin");
    let expected: Vec<u8> = (0..100_003).map(|i| (i * 37) as u8).collect();
    std::fs::write(&source, &expected).unwrap();
    let oversized = dir.path().join("over-limit.bin");
    std::fs::File::create(&oversized)
        .unwrap()
        .set_len(150_001)
        .unwrap();
    assert!(matches!(
        sftp.upload(&oversized, "/nested", "over-limit.bin").await,
        Err(Error::Limit("upload bytes"))
    ));
    assert!(matches!(
        sftp.download("/faults/big.bin", dir.path(), "too-large.bin")
            .await,
        Err(Error::Limit("download bytes"))
    ));
    assert!(
        sftp.download("/faults/read.bin", dir.path(), "interrupted.bin")
            .await
            .is_err()
    );
    assert!(!dir.path().join("interrupted.bin").exists());
    {
        let mut upload = Box::pin(sftp.upload(&source, "/cancel", "canceled.bin"));
        let wait_until_pending = async {
            loop {
                if server.status().contains(r#""writePending":true"#) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        };
        tokio::select! {
            result = &mut upload => panic!("expected an in-flight write, got {result:?}"),
            result = tokio::time::timeout(Duration::from_secs(5), wait_until_pending) => result.unwrap(),
        }
    }
    server.mutate(b"release\n");
    assert!(sftp.read_dir("/cancel").await.unwrap().entries.is_empty());
    assert!(matches!(
        sftp.upload(&source, "/nested", "seed.bin").await,
        Err(Error::DestinationExists)
    ));
    assert!(matches!(
        sftp.upload(&source, "/nested", "race.bin").await,
        Err(Error::DestinationExists)
    ));
    assert!(sftp.upload(&source, "/faults", "write.bin").await.is_err());
    assert_eq!(
        sftp.upload(&source, "/nested", "roundtrip.bin")
            .await
            .unwrap(),
        expected.len() as u64
    );
    assert!(matches!(
        sftp.upload(&source, "/nested", "roundtrip.bin").await,
        Err(Error::DestinationExists)
    ));
    assert!(matches!(
        sftp.download("/nested/roundtrip.bin", dir.path(), "source.bin")
            .await,
        Err(Error::DestinationExists)
    ));
    assert_eq!(
        sftp.download("/nested/roundtrip.bin", dir.path(), "roundtrip.bin")
            .await
            .unwrap(),
        expected.len() as u64
    );
    assert_eq!(
        std::fs::read(dir.path().join("roundtrip.bin")).unwrap(),
        expected
    );
    sftp.download("/nested/seed.bin", dir.path(), "seed.bin")
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(dir.path().join("seed.bin")).unwrap(),
        [0, 0xff, 1]
    );
    sftp.download("/nested/race.bin", dir.path(), "race.bin")
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(dir.path().join("race.bin")).unwrap(),
        b"created by another writer"
    );
    let empty = dir.path().join("empty");
    std::fs::write(&empty, []).unwrap();
    sftp.upload(&empty, "/nested", "empty.bin").await.unwrap();
    assert!(matches!(
        sftp.read_dir("/nested").await,
        Err(Error::Limit("SFTP directory entries"))
    ));
    assert!(
        std::fs::read_dir(dir.path()).unwrap().all(|e| !e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".part"))
    );
    let report = server.status();
    assert!(
        report.contains(r#""auth":[{"connection":3,"method":"password"}]"#),
        "{report}"
    );
    for event in ["pty", "shell", "resize", "sftp"] {
        assert!(
            report.contains(&format!(r#"{{"connection":3,"kind":"{event}""#)),
            "{report}"
        );
    }
    assert!(!report.contains(".part"), "{report}");
    assert!(!report.contains("/faults/write.bin"), "{report}");
    pty.close().await.unwrap();
    sftp.close().await.unwrap();
    session.close().await.unwrap();

    connect_verified(&endpoint, &observed)
        .await
        .unwrap()
        .authenticate("synthetic", || async {
            Ok(Credential::PrivateKey(Box::new(key)))
        })
        .await
        .unwrap()
        .close()
        .await
        .unwrap();
    let key_path = dir.path().join("identity");
    std::fs::write(&key_path, encoded.as_bytes()).unwrap();
    connect_verified(&endpoint, &observed)
        .await
        .unwrap()
        .authenticate("synthetic", || async {
            Ok(Credential::KeyFile {
                path: key_path,
                passphrase: None,
            })
        })
        .await
        .unwrap()
        .close()
        .await
        .unwrap();
    let report = server.status();
    assert!(
        report.contains(r#"{"connection":4,"method":"publickey","signed":true}"#),
        "{report}"
    );
    assert!(
        report.contains(r#"{"connection":5,"method":"publickey","signed":true}"#),
        "{report}"
    );
    assert!(
        report.contains(r#"{"connection":3,"kind":"close"}"#),
        "{report}"
    );
    println!(
        "OS PTY verified at 80x24 and 132x38, echo succeeded; SFTP 100003 byte-identical bytes, no clobber or partial files; server {report}"
    );
}

/// Deletion is one explicit entry at a time. The type the row showed must
/// still match, a concurrent change cancels, and no recursive delete exists.
#[tokio::test]
async fn delete_refuses_a_changed_or_mistyped_entry_and_removes_only_one() {
    let mut server = Fixture::start_args(&["--delete-fixture"]);
    let port: u16 = server.line().parse().unwrap();
    let fingerprint = server.line();
    drop(zeroize::Zeroizing::new(server.line()));
    let endpoint = Endpoint::new("127.0.0.1", port).unwrap();
    let observed = probe_host_key(&endpoint).await.unwrap();
    assert_eq!(observed.fingerprint(), fingerprint);
    let session = connect_verified(&endpoint, &observed.approve())
        .await
        .unwrap()
        .authenticate("synthetic", || async {
            Ok(Credential::password("fixture-only"))
        })
        .await
        .unwrap();
    let mut sftp = session.open_sftp(TransferLimits::default()).await.unwrap();
    let listing = sftp.read_dir("/trash").await.unwrap();
    assert!(
        listing
            .entries
            .iter()
            .any(|e| e.name == "file.txt" && !e.is_dir())
    );
    assert!(
        listing
            .entries
            .iter()
            .any(|e| e.name == "empty" && e.is_dir())
    );
    let requests = |server: &mut Fixture| -> u64 {
        let report = server.status();
        let marker = r#""removeRequests":"#;
        let at = report.find(marker).unwrap() + marker.len();
        report[at..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
            .parse()
            .unwrap()
    };

    // A file confirmed as a folder, and a folder confirmed as a file, are both
    // refused locally: no REMOVE or RMDIR reaches the peer.
    assert!(matches!(
        sftp.remove("/trash", "file.txt", true).await,
        Err(Error::EntryChanged)
    ));
    assert!(matches!(
        sftp.remove("/trash", "empty", false).await,
        Err(Error::EntryChanged)
    ));
    assert_eq!(requests(&mut server), 0);
    // Names are never paths, and a missing entry is not "already gone".
    assert!(matches!(
        sftp.remove("/trash", "../trash/file.txt", false).await,
        Err(Error::InvalidBasename)
    ));
    assert!(sftp.remove("/trash", "ghost.txt", false).await.is_err());
    assert_eq!(requests(&mut server), 0);

    // A change after the first check (here: a new mtime) cancels the deletion.
    server.mutate(b"delete-mutate 1\n");
    assert!(matches!(
        sftp.remove("/trash", "file.txt", false).await,
        Err(Error::EntryChanged)
    ));
    assert_eq!(requests(&mut server), 0);
    assert!(
        sftp.read_dir("/trash")
            .await
            .unwrap()
            .entries
            .iter()
            .any(|e| e.name == "file.txt")
    );

    // An empty folder is removed; a non-empty one is refused by the server and
    // keeps its only child. Nothing is deleted recursively.
    sftp.remove("/trash", "empty", true).await.unwrap();
    assert!(sftp.remove("/trash", "full", true).await.is_err());
    sftp.remove("/trash", "file.txt", false).await.unwrap();
    let after = sftp.read_dir("/trash").await.unwrap();
    assert!(!after.entries.iter().any(|e| e.name == "file.txt"));
    assert!(!after.entries.iter().any(|e| e.name == "empty"));
    assert!(after.entries.iter().any(|e| e.name == "full"));
    let nested = sftp.read_dir("/trash/full").await.unwrap();
    assert_eq!(nested.entries.len(), 1);
    assert_eq!(nested.entries[0].name, "child.txt");
    let report = server.status();
    assert!(report.contains(r#""removeRequests":3"#), "{report}");
    assert!(report.contains(r#""deletes":2"#), "{report}");
    println!(
        "single-entry delete verified: 2 removals, 3 requests, one refused non-empty folder; server {report}"
    );
    sftp.close().await.unwrap();
    session.close().await.unwrap();
}
