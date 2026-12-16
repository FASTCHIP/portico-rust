//! Real SSH and SFTP packets against the independent npm ssh2 fixture.
use ptsr_ssh::{
    Credential, Endpoint, Error, HostPin, KeyFileProbe, Outcome, Pty, PtyEvent, ReconnectPolicy,
    Supervisor, TerminalSize, TransferLimits, TreeLimits, TreeReport, connect_verified,
    key_fingerprint, probe_host_key, probe_key_file,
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

#[path = "cases/agent.rs"]
mod agent;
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

// No assumptions about the random suffix: only files we observe our test own.
fn partials_in(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "part"))
        .collect();
    files.sort();
    files
}

#[tokio::test]
async fn a_foreign_partial_is_discarded_and_the_remote_bytes_are_fetched_from_zero() {
    let mut server = Fixture::start();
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
    let dir = tempfile::tempdir().unwrap();
    let name = "resume.bin";
    let remote = "/faults/resume.bin";
    assert!(sftp.download(remote, dir.path(), name).await.is_err());
    assert_eq!(partials_in(dir.path()).len(), 1);
    // Same name, same size, same recorded time; only the bytes differ. The
    // hidden stage of the other document must neither be published nor be able
    // to block the download forever.
    for size in [68_000usize, 70_001] {
        server.command(b"download-fault\n");
        let _ = server.status();
        assert!(sftp.download(remote, dir.path(), name).await.is_err());
        let stale = partials_in(dir.path());
        assert_eq!(stale.len(), 1, "{stale:?}");
        let mut foreign = vec![0x11; size];
        foreign[66_000] = 0xff;
        std::fs::write(&stale[0], &foreign).unwrap();
        server.command(b"download-heal\n");
        let _ = server.status();
        let result = sftp
            .download_controlled(remote, dir.path(), name, ptsr_ssh::TransferGate::default())
            .await;
        assert_eq!(result.unwrap(), 70_001, "size={size}");
        let published = std::fs::read(dir.path().join(name)).unwrap();
        assert_eq!(published.len(), 70_001);
        assert!(
            published.iter().all(|byte| *byte == 0x11),
            "foreign bytes survived size={size}"
        );
        assert!(
            partials_in(dir.path()).is_empty(),
            "the foreign stage stayed behind"
        );
        std::fs::remove_file(dir.path().join(name)).unwrap();
    }
}

#[tokio::test]
async fn resume_never_cleans_unowned_matching_names_or_a_second_sessions_partial() {
    let mut server = Fixture::start();
    let port: u16 = server.line().parse().unwrap();
    let fingerprint = server.line();
    drop(zeroize::Zeroizing::new(server.line()));
    let endpoint = Endpoint::new("127.0.0.1", port).unwrap();
    let observed = probe_host_key(&endpoint).await.unwrap();
    assert_eq!(observed.fingerprint(), fingerprint);
    let pin = observed.approve();
    let session = connect_verified(&endpoint, &pin)
        .await
        .unwrap()
        .authenticate("synthetic", || async {
            Ok(Credential::password("fixture-only"))
        })
        .await
        .unwrap();
    let mut sftp = session.open_sftp(TransferLimits::default()).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let name = "same.bin";
    let remote = "/faults/read.bin";
    assert!(sftp.download(remote, dir.path(), name).await.is_err());
    let files = partials_in(dir.path());
    assert_eq!(files.len(), 1);
    let partial = &files[0];
    let prefix = partial
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .split('.')
        .nth(1)
        .unwrap();
    let unrelated = dir.path().join(format!(".{prefix}.123.456.part"));
    std::fs::write(&unrelated, b"unrelated").unwrap();
    server.command(b"download-heal\n");
    let _ = server.status();
    assert_eq!(
        sftp.download(remote, dir.path(), name).await.unwrap(),
        65_536
    );
    assert!(
        unrelated.is_file(),
        "a lookalike is not owned by the transfer"
    );
    assert_eq!(std::fs::read(&unrelated).unwrap(), b"unrelated");
    assert!(!partial.exists());
    std::fs::remove_file(dir.path().join(name)).unwrap();
    server.command(b"download-fault\n");
    let _ = server.status();
    assert!(sftp.download(remote, dir.path(), name).await.is_err());
    let before = partials_in(dir.path());
    let second = connect_verified(&endpoint, &pin)
        .await
        .unwrap()
        .authenticate("synthetic", || async {
            Ok(Credential::password("fixture-only"))
        })
        .await
        .unwrap();
    let mut peer = second.open_sftp(TransferLimits::default()).await.unwrap();
    server.command(b"download-heal\n");
    let _ = server.status();
    assert_eq!(
        peer.download(remote, dir.path(), name).await.unwrap(),
        65_536
    );
    assert_eq!(
        partials_in(dir.path()),
        before,
        "another session lost its pending download"
    );
    assert!(matches!(
        sftp.download(remote, dir.path(), name).await,
        Err(Error::DestinationExists)
    ));
    assert_eq!(
        std::fs::read(dir.path().join(name)).unwrap(),
        vec![0xa5; 65_536]
    );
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
    let partials = |dir: &std::path::Path| -> Vec<std::path::PathBuf> {
        let mut found: Vec<std::path::PathBuf> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "part"))
            .collect();
        found.sort();
        found
    };
    // The interrupted attempt keeps exactly one staging file with the bytes it
    // already wrote, and no short file under the target name.
    let first = partials(dir.path());
    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(std::fs::metadata(&first[0]).unwrap().len(), 32 * 1024);
    // A staging file proves nothing by its name and size: bytes that are not
    // the remote bytes must never be appended to or published.
    let original = std::fs::read(&first[0]).unwrap();
    assert_eq!(original.len(), 32 * 1024);
    // Heal the peer first: the corruption checks below must reach the staging
    // comparison instead of the fixture's injected read failure.
    server.command(b"download-heal\n");
    {
        let mut padded = original.clone();
        padded.resize(65536, 0);
        std::fs::write(&first[0], &padded).unwrap();
    }
    let padded_outcome = sftp
        .download("/faults/read.bin", dir.path(), "interrupted.bin")
        .await;
    assert_eq!(
        padded_outcome.unwrap(),
        65536,
        "a fully sized foreign stage is refetched from zero"
    );
    let padded_file = std::fs::read(dir.path().join("interrupted.bin")).unwrap();
    assert!(padded_file.iter().all(|byte| *byte == 0xa5));
    assert!(partials(dir.path()).is_empty());
    std::fs::remove_file(dir.path().join("interrupted.bin")).unwrap();
    // A foreign head byte is the same fact: the stage is discarded, never
    // appended to, and the file is fetched again from zero.
    server.command(b"download-fault\n");
    assert!(
        sftp.download("/faults/read.bin", dir.path(), "interrupted.bin")
            .await
            .is_err()
    );
    let again = partials(dir.path());
    assert_eq!(again.len(), 1, "{again:?}");
    {
        let mut spoiled = original.clone();
        spoiled[0] ^= 0xff;
        std::fs::write(&again[0], &spoiled).unwrap();
    }
    server.command(b"download-heal\n");
    assert_eq!(
        sftp.download("/faults/read.bin", dir.path(), "interrupted.bin")
            .await
            .unwrap(),
        65536
    );
    let head_read = std::fs::read(dir.path().join("interrupted.bin")).unwrap();
    assert_eq!(head_read.len(), 65536);
    assert!(head_read.iter().all(|byte| *byte == 0xa5));
    assert!(partials(dir.path()).is_empty());
    std::fs::remove_file(dir.path().join("interrupted.bin")).unwrap();
    // An authentic partial is resumed, not downloaded again.
    server.command(b"download-fault\n");
    assert!(
        sftp.download("/faults/read.bin", dir.path(), "interrupted.bin")
            .await
            .is_err()
    );
    let matching = partials(dir.path());
    assert_eq!(matching.len(), 1, "{matching:?}");
    assert_eq!(std::fs::metadata(&matching[0]).unwrap().len(), 32 * 1024);
    server.command(b"download-heal\n");
    assert_eq!(
        sftp.download("/faults/read.bin", dir.path(), "interrupted.bin")
            .await
            .unwrap(),
        65536
    );
    let resumed_read = std::fs::read(dir.path().join("interrupted.bin")).unwrap();
    assert_eq!(resumed_read.len(), 65536);
    assert!(resumed_read.iter().all(|byte| *byte == 0xa5));
    assert!(partials(dir.path()).is_empty());
    // A changed remote file of the same size gets its own staging name: the
    // partial of the old version is never appended to.
    server.command(b"download-fault\n");
    assert!(
        sftp.download("/faults/resume.bin", dir.path(), "resume.bin")
            .await
            .is_err()
    );
    let stale = partials(dir.path());
    assert_eq!(stale.len(), 1, "{stale:?}");
    assert_eq!(std::fs::metadata(&stale[0]).unwrap().len(), 32 * 1024);
    server.command(b"download-replace\n");
    assert!(
        sftp.download("/faults/resume.bin", dir.path(), "resume.bin")
            .await
            .is_err()
    );
    let changed = partials(dir.path());
    assert_eq!(changed.len(), 2, "{changed:?}");
    assert!(changed.iter().any(|path| path == &stale[0]), "{changed:?}");
    server.command(b"download-heal\n");
    assert_eq!(
        sftp.download("/faults/resume.bin", dir.path(), "resume.bin")
            .await
            .unwrap(),
        70_001
    );
    let resumed = std::fs::read(dir.path().join("resume.bin")).unwrap();
    assert_eq!(resumed.len(), 70_001);
    assert!(resumed.iter().all(|byte| *byte == 0x22));
    // The unreachable partial of the superseded version is dropped.
    assert!(partials(dir.path()).is_empty());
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
    server.command(b"release\n");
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
    // A zero-byte remote file must arrive as a real empty file; a staging name
    // that was never created must not be published.
    assert_eq!(
        sftp.download("/nested/empty.bin", dir.path(), "empty-down.bin")
            .await
            .unwrap(),
        0
    );
    let empty_down = std::fs::metadata(dir.path().join("empty-down.bin")).unwrap();
    assert!(empty_down.is_file());
    assert_eq!(empty_down.len(), 0);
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
                expected_fingerprint: None,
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
    server.command(b"delete-mutate 1\n");
    // Fence fixture stdin before sending LSTAT on the independent SSH socket.
    assert_eq!(requests(&mut server), 0);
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

/// Plan item 6.1: a bounded reconnect sequence against a peer that is briefly
/// down. The peer accepts the first two TCP connections and destroys them before
/// the SSH banner, so both attempts fail for a real reason; the third connects.
#[tokio::test]
async fn reconnect_survives_a_peer_that_drops_two_handshakes() {
    let mut server = Fixture::start_args(&["--drop-first", "2"]);
    let endpoint = Endpoint::new("127.0.0.1", server.line().parse().unwrap()).unwrap();
    let expected_fingerprint = server.line();
    assert_ne!(expected_fingerprint, "");
    let _user_key = server.line();
    let mut supervisor = Supervisor::new(ReconnectPolicy::new(3, 20, 80).expect("policy"));
    let waited = Mutex::new(Vec::new());
    let started = std::time::Instant::now();
    let outcome = supervisor
        .run(
            || {
                let endpoint = endpoint.clone();
                async move {
                    let pin = probe_host_key(&endpoint).await?.approve();
                    connect_verified(&endpoint, &pin)
                        .await?
                        .authenticate("synthetic", || async {
                            Ok(Credential::password("fixture-only"))
                        })
                        .await
                }
            },
            |attempt, delay| {
                if let Ok(mut log) = waited.lock() {
                    log.push((attempt, delay.as_millis() as u64));
                }
            },
        )
        .await;
    let session = match outcome {
        Outcome::Connected(session) => session,
        Outcome::Exhausted => panic!("reconnect gave up while the peer was still down"),
        Outcome::Cancelled => panic!("reconnect was cancelled unexpectedly"),
    };
    let waited = waited.lock().map(|log| log.clone()).unwrap_or_default();
    assert_eq!(waited, vec![(1, 20), (2, 40), (3, 80)]);
    assert!(started.elapsed() >= Duration::from_millis(60));
    let report = server.status();
    // Each attempt opens one TCP connection for the key probe and one for the
    // session, so two dropped attempts plus one good pair make four accepts and
    // two completed handshakes (the probe handshake and the authenticated one).
    assert!(report.contains(r#""accepts":4"#), "{report}");
    assert!(report.contains(r#""connections":2"#), "{report}");
    assert_eq!(
        report.matches("\"method\":\"password\"").count(),
        1,
        "{report}"
    );
    let mut pty = session
        .open_pty("xterm-256color", TerminalSize::cells(80, 24))
        .await
        .unwrap();
    expect_output(&mut pty, b"fixture-pty-ready").await;
    println!("reconnect after two dropped handshakes: waits {waited:?}; server {report}");
    drop(pty);
    session.close().await.unwrap();
}

/// Plan item 6.1: cancellation wins over the timer and adds no connection to a
/// peer that stays down.
#[tokio::test]
async fn a_cancelled_reconnect_stops_during_the_wait_and_connects_once() {
    let mut server = Fixture::start_args(&["--drop-first", "64"]);
    let endpoint = Endpoint::new("127.0.0.1", server.line().parse().unwrap()).unwrap();
    let _fingerprint = server.line();
    let _user_key = server.line();
    let mut supervisor = Supervisor::new(ReconnectPolicy::new(5, 50, 400).expect("policy"));
    let token = supervisor.token();
    let started = std::time::Instant::now();
    let run = supervisor.run(
        || {
            let endpoint = endpoint.clone();
            async move { probe_host_key(&endpoint).await.map(|probe| probe.approve()) }
        },
        |_, _| {},
    );
    let cancel = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        token.cancel();
    };
    let (outcome, ()) = tokio::join!(run, cancel);
    assert!(
        matches!(outcome, Outcome::Cancelled),
        "a cancelled reconnect must not connect"
    );
    assert!(
        started.elapsed() < Duration::from_millis(1_000),
        "cancellation waited {:?} past the 50/100/200/400 ms schedule",
        started.elapsed()
    );
    let report = server.status();
    // One or two probes may reach the peer before the cancel lands in a wait,
    // never a session: the peer refuses every handshake while the test runs.
    let accepts = report
        .split(r#""accepts":"#)
        .nth(1)
        .map(|rest| {
            rest.chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>()
        })
        .and_then(|value| value.parse::<u32>().ok())
        .unwrap_or(u32::MAX);
    assert!((1..=3).contains(&accepts), "{report}");
    assert!(report.contains(r#""connections":0"#), "{report}");
    println!("cancelled reconnect: one TCP attempt, no session; server {report}");
}

/// Plan item 6.3 (permissions): the row's mode is re-checked, the entry's kind
/// is carried over from the server, and an answer that does not match the
/// request is reported instead of being shown as a successful change.
#[tokio::test]
async fn mode_change_carries_the_kind_and_checks_the_server_answer() {
    let mut server = Fixture::start_args(&["--mode-fixture"]);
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
    let listing = sftp.read_dir("/mode").await.unwrap();
    let shown = |name: &str| {
        listing
            .entries
            .iter()
            .find(|e| e.name == name)
            .and_then(|e| e.mode)
            .unwrap()
    };
    assert_eq!(
        ptsr_ssh::parse_mode("0640").unwrap(),
        0o640,
        "the dialog's spelling"
    );
    assert!(ptsr_ssh::parse_mode("0640 ").is_err());
    assert_eq!(ptsr_ssh::describe_mode(0o100640), "-rw-r-----");

    // A file and a directory each keep their own kind; the peer stores exactly
    // the combined value it received.
    assert_eq!(
        sftp.set_permissions("/mode", "report.txt", shown("report.txt"), 0o640)
            .await
            .unwrap(),
        0o100640
    );
    assert_eq!(
        sftp.set_permissions("/mode", "sub", shown("sub"), 0o700)
            .await
            .unwrap(),
        0o040700
    );

    // The mode the row showed is re-checked: a change since the listing is
    // refused before any request reaches the peer.
    assert!(matches!(
        sftp.set_permissions("/mode", "report.txt", 0o600, 0o600)
            .await,
        Err(Error::EntryChanged)
    ));
    // setuid is not silently cleared, an unknown high bit is not masked away,
    // and a symbolic link is not a file that can be chmod-ed through.
    assert!(matches!(
        sftp.set_permissions("/mode", "keep.txt", shown("keep.txt"), 0o600)
            .await,
        Err(Error::InvalidMode)
    ));
    assert!(matches!(
        sftp.set_permissions("/mode", "unknown", shown("unknown"), 0o600)
            .await,
        Err(Error::InvalidMode)
    ));
    assert!(matches!(
        sftp.set_permissions("/mode", "link", shown("link"), 0o600)
            .await,
        Err(Error::EntryChanged)
    ));
    // A name is never a path.
    assert!(matches!(
        sftp.set_permissions("/mode", "../mode/report.txt", 0o644, 0o600)
            .await,
        Err(Error::InvalidBasename)
    ));
    server.command(b"mode-stats\n");
    let stats = server.line();
    assert!(
        stats.contains(r#""requests":2"#) && stats.contains(r#""modes":[33184,16832]"#),
        "{stats}"
    );

    // The server refuses the change: the pane must hear an error.
    server.command(b"mode-refuse\n");
    assert_eq!(server.line(), "ok");
    assert!(
        sftp.set_permissions("/mode", "script.sh", shown("script.sh"), 0o700)
            .await
            .is_err()
    );
    // The server answers OK but keeps the old mode: that is not a success, and
    // the row still shows the unchanged mode.
    server.command(b"mode-allow\n");
    assert_eq!(server.line(), "ok");
    server.command(b"mode-silent\n");
    assert_eq!(server.line(), "ok");
    assert!(matches!(
        sftp.set_permissions("/mode", "lying.txt", shown("lying.txt"), 0o600)
            .await,
        Err(Error::ModeUnconfirmed)
    ));
    let after = sftp.read_dir("/mode").await.unwrap();
    assert_eq!(
        after
            .entries
            .iter()
            .find(|e| e.name == "lying.txt")
            .and_then(|e| e.mode),
        Some(0o100640)
    );
    println!(
        "mode change verified: 2 applied, 4 refused locally, 1 refused by the peer, 1 unconfirmed"
    );
    sftp.close().await.unwrap();
    session.close().await.unwrap();
}

/// A one-off local folder for the tree tests, removed when the test ends.
struct LocalTree(std::path::PathBuf);
impl LocalTree {
    fn new(tag: &str) -> Self {
        use std::hash::{BuildHasher, RandomState};
        let unique = RandomState::new().hash_one((tag, std::process::id()));
        let path = std::env::temp_dir().join(format!("ptsr-tree-qa-{unique:016x}"));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn write(&self, relative: &str, bytes: &[u8]) {
        let path = self.0.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }
}
impl Drop for LocalTree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn tree_fixture(flags: &[&str]) -> (Fixture, ptsr_ssh::Session) {
    let mut server = Fixture::start_args(flags);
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
    (server, session)
}

/// Lower-case hex of the bytes, for comparing against the peer's own dump.
fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[tokio::test]
async fn tree_upload_root_uses_one_separator_for_publish_and_verification() {
    let (mut server, session) = tree_fixture(&[]).await;
    let folder = LocalTree::new("tree-root");
    let downloads = LocalTree::new("tree-readback");
    let mut sftp = session.open_sftp(TransferLimits::default()).await.unwrap();
    folder.write("first.bin", b"abc");
    folder.write("tree-sub/leaf.bin", b"defg");
    sftp.mkdir("/uploaded").await.unwrap();
    for (root, tag, prefix) in [("/", "root", ""), ("/uploaded///", "trailing", "/uploaded")] {
        let report = sftp
            .upload_tree(&folder.0, root, TreeLimits::default())
            .await
            .unwrap();
        assert_eq!(
            report,
            TreeReport {
                dirs: 1,
                files: 2,
                bytes: 7
            }
        );
        // A second upload into the same root must not replace the first file.
        let conflict = LocalTree::new("tree-conflict");
        conflict.write("first.bin", b"XYZ");
        assert!(matches!(
            sftp.upload_tree(&conflict.0, root, TreeLimits::default())
                .await,
            Err(Error::DestinationExists)
        ));
        let status = server.status();
        for (leaf, data) in [
            ("first.bin", b"abc".as_slice()),
            ("tree-sub/leaf.bin", b"defg".as_slice()),
        ] {
            let path = format!("{prefix}/{leaf}");
            assert!(status.contains(&format!("\"{path}\"")));
            let name = format!("{tag}-{}", leaf.replace('/', "-"));
            sftp.download(&path, &downloads.0, &name).await.unwrap();
            assert_eq!(std::fs::read(downloads.0.join(name)).unwrap(), data);
        }
        assert!(!status.contains(".portico-"));
    }
    sftp.close().await.unwrap();
    session.close().await.unwrap();
}

/// Poll through the synchronous scan into the paused first checkpoint. No
/// sleeps or racing the upload worker: the peer is still empty at this point.
#[tokio::test]
async fn tree_pause_changed_length_is_refused_before_publication() {
    let (mut server, session) = tree_fixture(&["--text-editor"]).await;
    let mut sftp = session.open_sftp(TransferLimits::default()).await.unwrap();
    sftp.mkdir("/uploaded").await.unwrap();
    for replacement in [b"larger".as_slice(), b""] {
        let folder = LocalTree::new("pause-size");
        folder.write("one.txt", b"a");
        let gate = ptsr_ssh::TransferGate::default();
        assert!(gate.set_paused(true));
        let caps = TreeLimits {
            max_total_bytes: 1,
            ..TreeLimits::default()
        };
        let result = {
            let mut copy = std::pin::pin!(sftp.upload_tree_controlled(
                &folder.0,
                "/uploaded",
                caps,
                gate.clone()
            ));
            assert!(
                copy.as_mut()
                    .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
                    .is_pending()
            );
            folder.write("one.txt", replacement);
            assert!(gate.set_paused(false));
            copy.await
        };
        assert!(matches!(result, Err(Error::LengthChanged)), "{result:?}");
        server.command(b"tree-dump\n");
        assert_eq!(server.line().matches("\"path\":").count(), 0);
        server.command(b"save-stats\n");
        assert_eq!(server.line(), "0 0 0 0 0 0");
    }
    sftp.close().await.unwrap();
    session.close().await.unwrap();
}

#[cfg(any(unix, windows))]
fn substitute_parent(folder: &LocalTree) {
    let selected = folder.0.join("selected");
    std::fs::rename(&selected, folder.0.join("original")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("other", &selected).unwrap();
    #[cfg(windows)]
    assert!(
        Command::new("cmd.exe")
            .current_dir(&folder.0)
            .args(["/d", "/c", "mklink", "/j", "selected", "other"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(
        selected.canonicalize().unwrap(),
        folder.0.join("other").canonicalize().unwrap()
    );
}

#[cfg(any(unix, windows))]
#[tokio::test]
async fn upload_parent_substitution_is_refused_before_staging() {
    let (mut server, session) = tree_fixture(&["--text-editor"]).await;
    let mut sftp = session.open_sftp(TransferLimits::default()).await.unwrap();
    sftp.mkdir("/uploaded").await.unwrap();
    let folder = LocalTree::new("upload-link");
    folder.write("selected/report.txt", b"first");
    folder.write("other/report.txt", b"other");
    let path = folder.0.join("selected/report.txt");
    assert_eq!(std::fs::read(&path).unwrap(), b"first");
    let upload = sftp.upload(&path, "/uploaded", "report.txt");
    substitute_parent(&folder);
    assert_eq!(std::fs::read(&path).unwrap(), b"other");
    let result = upload.await;
    server.command(b"save-stats\ntree-dump\n");
    let stats = server.line();
    let files = server.line();
    assert_eq!(stats, "0 0 0 0 0 0", "{result:?} {files}");
    assert_eq!(files, "[]");
    assert!(matches!(result, Err(Error::Io(e)) if e.kind()==std::io::ErrorKind::InvalidInput));
    let source = folder.0.join("original/report.txt");
    #[cfg(unix)]
    {
        let link = folder.0.join("link.txt");
        std::os::unix::fs::symlink(&source, &link).unwrap();
        assert!(matches!(
            sftp.upload(&link, "/uploaded", "report.txt").await,
            Err(Error::NotAFile)
        ));
    }
    assert_eq!(
        sftp.upload(&source, "/uploaded", "report.txt")
            .await
            .unwrap(),
        5
    );
    assert!(matches!(
        sftp.upload(&source, "/uploaded", "report.txt").await,
        Err(Error::DestinationExists)
    ));
    server.command(b"save-stats\ntree-dump\n");
    assert_eq!(server.line(), "0 1 1 0 0 0");
    assert_eq!(
        server.line(),
        format!(
            r#"[{{"path":"/uploaded/report.txt","hex":"{}"}}]"#,
            hex(b"first")
        )
    );
    sftp.close().await.unwrap();
    session.close().await.unwrap();
}

#[cfg(any(unix, windows))]
#[tokio::test]
async fn download_parent_substitution_is_refused_before_remote_stat() {
    let (mut server, session) = tree_fixture(&["--delete-fixture"]).await;
    let mut sftp = session.open_sftp(TransferLimits::default()).await.unwrap();
    // Arm the peer's stat counter without reaching its mutation threshold.
    server.command(b"delete-mutate 100\ndelete-stats\n");
    assert_eq!(server.line(), "0 0 0");
    let folder = LocalTree::new("download-link");
    let selected = folder.0.join("selected");
    let original = folder.0.join("original");
    let other = folder.0.join("other");
    std::fs::create_dir(&selected).unwrap();
    std::fs::create_dir(&other).unwrap();
    substitute_parent(&folder);
    let remote = "/trash/file.txt";
    for suffix in ["", "/", "/."] {
        let mut path = selected.clone();
        path.as_mut_os_string().push(suffix);
        let result = sftp.download(remote, &path, "copy.txt").await;
        server.command(b"delete-stats\n");
        assert_eq!(server.line(), "0 0 0", "{result:?}");
        assert!(matches!(result, Err(Error::Io(e)) if e.kind()==std::io::ErrorKind::InvalidInput));
        for dir in [&original, &other] {
            assert_eq!(std::fs::read_dir(dir).unwrap().count(), 0);
        }
    }
    assert_eq!(
        sftp.download(remote, &original, "copy.txt").await.unwrap(),
        9
    );
    assert!(matches!(
        sftp.download(remote, &original, "copy.txt").await,
        Err(Error::DestinationExists)
    ));
    assert_eq!(
        std::fs::read(original.join("copy.txt")).unwrap(),
        b"remove me"
    );
    server.command(b"delete-stats\n");
    assert_eq!(server.line(), "0 0 2");
    sftp.close().await.unwrap();
    session.close().await.unwrap();
}

#[cfg(any(unix, windows))]
#[tokio::test]
async fn tree_pause_rechecks_the_selected_directory_before_the_first_step() {
    let (mut server, session) = tree_fixture(&["--text-editor"]).await;
    let mut sftp = session.open_sftp(TransferLimits::default()).await.unwrap();
    sftp.mkdir("/uploaded").await.unwrap();
    let folder = LocalTree::new("pause-link");
    folder.write("selected/file", b"a");
    folder.write("other/file", b"b");
    let root = folder.0.join("selected");
    let gate = ptsr_ssh::TransferGate::default();
    assert!(gate.set_paused(true));
    let result = {
        let mut copy = std::pin::pin!(sftp.upload_tree_controlled(
            &root,
            "/uploaded",
            TreeLimits::default(),
            gate.clone()
        ));
        assert!(
            copy.as_mut()
                .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
                .is_pending()
        );
        std::fs::rename(&root, folder.0.join("original")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("other", &root).unwrap();
        #[cfg(windows)]
        assert!(
            Command::new("cmd.exe")
                .current_dir(&folder.0)
                .args(["/d", "/c", "mklink", "/j", "selected", "other"])
                .output()
                .unwrap()
                .status
                .success()
        );
        assert_eq!(std::fs::read(root.join("file")).unwrap(), b"b");
        assert!(gate.set_paused(false));
        copy.await
    };
    server.command(b"tree-dump\n");
    assert_eq!(server.line().matches("\"path\":").count(), 0);
    assert!(matches!(result, Err(Error::TreeRefused(_))), "{result:?}");
    server.command(b"save-stats\n");
    assert_eq!(server.line(), "0 0 0 0 0 0");
    sftp.close().await.unwrap();
    session.close().await.unwrap();
}

/// Plan item 6.3 (recursion): a real local folder is walked, its directories
/// are created on the peer, and every published file is read back and compared
/// with the local source. The expectation comes from the peer's own bytes, not
/// from the client's report.
#[tokio::test]
async fn tree_upload_creates_real_directories_and_verifies_published_bytes() {
    let (mut server, session) = tree_fixture(&[]).await;
    let folder = LocalTree::new("tree-ok");
    // 40 000 bytes spans more than one 32 KiB comparison block; the empty file
    // is real content, not a missing destination.
    let big: Vec<u8> = (0..40_000u32).map(|i| (i % 251) as u8).collect();
    folder.write("top.txt", b"top level");
    folder.write("sub/empty.bin", b"");
    folder.write("sub/deep/big.bin", &big);
    let mut sftp = session.open_sftp(TransferLimits::default()).await.unwrap();
    // The caller owns the destination root; an existing name is refused
    // instead of being merged into.
    sftp.mkdir("/uploaded").await.unwrap();
    assert!(matches!(
        sftp.mkdir("/uploaded").await,
        Err(Error::DirectoryExists(_))
    ));
    server.command(b"tree-stats\n");
    assert_eq!(server.line(), "1 0");

    let report = sftp
        .upload_tree(&folder.0, "/uploaded", TreeLimits::default())
        .await
        .unwrap();
    assert_eq!(
        report,
        TreeReport {
            dirs: 2,
            files: 3,
            bytes: 9 + big.len() as u64
        }
    );
    server.command(b"tree-stats\n");
    assert_eq!(
        server.line(),
        "3 0",
        "one caller directory plus two planned ones, nothing corrupted"
    );

    server.command(b"tree-dump\n");
    let dump = server.line();
    for (path, bytes) in [
        ("/uploaded/top.txt", b"top level".as_slice()),
        ("/uploaded/sub/empty.bin", b"".as_slice()),
        ("/uploaded/sub/deep/big.bin", big.as_slice()),
    ] {
        assert!(
            dump.contains(&format!(r#"{{"path":"{path}","hex":"{}"}}"#, hex(bytes))),
            "peer bytes differ for {path}: {dump}"
        );
    }
    assert_eq!(dump.matches("\"path\":").count(), 3, "{dump}");
    sftp.close().await.unwrap();
    session.close().await.unwrap();
}

/// Plan item 6.3 (recursion): when the peer publishes different bytes than the
/// local file, the walk stops at that file and names it instead of reporting a
/// finished copy.
#[tokio::test]
async fn tree_upload_stops_when_published_bytes_differ_from_the_source() {
    let (mut server, session) = tree_fixture(&["--tree-corrupt"]).await;
    let folder = LocalTree::new("tree-corrupt");
    folder.write("one.txt", b"first");
    folder.write("second.txt", b"second");
    let mut sftp = session.open_sftp(TransferLimits::default()).await.unwrap();
    sftp.mkdir("/uploaded").await.unwrap();
    match sftp
        .upload_tree(&folder.0, "/uploaded", TreeLimits::default())
        .await
    {
        Err(Error::TreeMismatch(relative)) => {
            assert_eq!(relative, "one.txt", "the refused file is named")
        }
        other => panic!("expected a byte mismatch on the first file, got {other:?}"),
    }
    server.command(b"tree-stats\n");
    assert_eq!(
        server.line(),
        "1 1",
        "the peer corrupted one file and the second was never sent"
    );
    server.command(b"tree-dump\n");
    assert_eq!(
        server.line().matches("\"path\":").count(),
        1,
        "nothing after the mismatch was published"
    );
    sftp.close().await.unwrap();
    session.close().await.unwrap();
}

#[tokio::test]
async fn tree_upload_preflights_remote_paths_before_mkdir() {
    let (mut server, session) = tree_fixture(&["--text-editor"]).await;
    let mut sftp = session.open_sftp(TransferLimits::default()).await.unwrap();
    let folder = LocalTree::new("tree-remote-paths");
    let limits = TreeLimits::default();
    // The peer stores paths in memory. Only the short relative names go to disk.
    folder.write("root/x", b"x");
    let parent = |root_len: usize| format!("/{}", "p".repeat(root_len - "/".len() - "/root".len()));
    let too_long = parent(4066);
    sftp.mkdir(&too_long).await.unwrap();
    let result = sftp
        .upload_new_folder(&folder.0, &too_long, "root", limits, Default::default())
        .await;
    assert!(
        matches!(result, Err(Error::InvalidRemotePath)),
        "{result:?}"
    );
    server.command(b"tree-stats\n");
    assert_eq!(server.line(), "1 0", "only the fixture parent may exist");
    server.command(b"save-stats\n");
    assert_eq!(server.line(), "0 0 0 0 0 0");

    let fits = parent(4065);
    sftp.mkdir(&fits).await.unwrap();
    let report = sftp
        .upload_new_folder(&folder.0, &fits, "root", limits, Default::default())
        .await
        .unwrap();
    assert_eq!((report.dirs, report.files, report.bytes), (1, 1, 1));
    // Cancellation is checked after validation and before the first dispatch.
    // Test a nested stage, then a UTF-8 leaf longer than the stage, then a directory.
    for (name, boundary, dir) in [
        ("zz/x".to_owned(), 4062, false),
        ("界".repeat(12), 4059, false),
        ("界".repeat(13), 4056, true),
    ] {
        if dir {
            std::fs::create_dir(folder.0.join("root").join(name)).unwrap();
        } else {
            folder.write(&format!("root/{name}"), b"z");
        }
        for extra in [0, 1] {
            let gate = ptsr_ssh::TransferGate::default();
            assert!(gate.try_cancel());
            let result = sftp
                .upload_new_folder(&folder.0, &parent(boundary + extra), "root", limits, gate)
                .await;
            assert!(
                matches!(
                    (extra, &result),
                    (0, Err(Error::Cancelled)) | (1, Err(Error::InvalidRemotePath))
                ),
                "{boundary}+{extra}: {result:?}"
            );
        }
    }
    server.command(b"tree-stats\n");
    assert_eq!(server.line(), "3 0");
    sftp.close().await.unwrap();
    session.close().await.unwrap();
}

#[tokio::test]
async fn tree_upload_checks_the_channel_file_limit_before_publishing_siblings() {
    let (mut server, session) = tree_fixture(&["--text-editor"]).await;
    let folder = LocalTree::new("tree-file-limit");
    folder.write("uploaded/a", b"a");
    folder.write("uploaded/sub/b", b"abc");
    let mut sftp = session
        .open_sftp(TransferLimits {
            max_file_bytes: 2,
            ..TransferLimits::default()
        })
        .await
        .unwrap();
    let limits = TreeLimits::default();
    let gate = ptsr_ssh::TransferGate::default();
    let result = sftp
        .upload_new_folder(&folder.0, "/", "uploaded", limits, gate)
        .await;
    assert!(
        matches!(result, Err(Error::Limit("upload bytes"))),
        "{result:?}"
    );
    server.command(b"tree-dump\n");
    assert_eq!(server.line(), "[]");
    server.command(b"tree-stats\n");
    assert_eq!(server.line(), "0 0");
    server.command(b"save-stats\n");
    assert_eq!(server.line(), "0 0 0 0 0 0");

    folder.write("uploaded/sub/b", b"ab");
    let cancelled = ptsr_ssh::TransferGate::default();
    assert!(cancelled.try_cancel());
    assert!(matches!(
        sftp.upload_new_folder(&folder.0, "/", "uploaded", limits, cancelled)
            .await,
        Err(Error::Cancelled)
    ));
    server.command(b"tree-stats\n");
    assert_eq!(server.line(), "0 0");
    let report = sftp
        .upload_new_folder(&folder.0, "/", "uploaded", limits, Default::default())
        .await
        .unwrap();
    assert_eq!(
        report,
        TreeReport {
            dirs: 2,
            files: 2,
            bytes: 3
        }
    );
    assert!(matches!(
        sftp.upload_new_folder(&folder.0, "/", "uploaded", limits, Default::default())
            .await,
        Err(Error::DirectoryExists(_))
    ));
    server.command(b"tree-stats\n");
    assert_eq!(server.line(), "2 0");
    server.command(b"tree-dump\n");
    assert_eq!(
        server.line(),
        r#"[{"path":"/uploaded/a","hex":"61"},{"path":"/uploaded/sub/b","hex":"6162"}]"#
    );
    sftp.close().await.unwrap();
    session.close().await.unwrap();
}

/// Plan item 6.3 (recursion): a tree over the local limits is refused before a
/// single directory is created, so a hostile or mistaken folder cannot leave a
/// half-built destination behind.
#[tokio::test]
async fn tree_upload_refuses_a_local_limit_before_creating_anything() {
    let (mut server, session) = tree_fixture(&[]).await;
    let folder = LocalTree::new("tree-limit");
    folder.write("a.txt", b"a");
    folder.write("sub/b.txt", b"b");
    folder.write("sub/c.txt", b"c");
    let caps = TreeLimits {
        max_entries: 3,
        ..TreeLimits::default()
    };
    let mut sftp = session.open_sftp(TransferLimits::default()).await.unwrap();
    assert!(matches!(
        sftp.upload_tree(&folder.0, "/uploaded/tree", caps).await,
        Err(Error::TreeRefused(_))
    ));
    server.command(b"tree-stats\n");
    assert_eq!(
        server.line(),
        "0 0",
        "a refused tree never reaches the peer"
    );
    let root = sftp.read_dir("/").await.unwrap();
    assert!(
        !root.entries.iter().any(|entry| entry.name == "uploaded"),
        "no directory was created for a refused tree"
    );
    sftp.close().await.unwrap();
    session.close().await.unwrap();
}

/// The key-file probe is the only thing between a stored key entry and a silent
/// login with a file that has since changed, so it is checked against real
/// files on disk: what it can prove, and what it must refuse rather than guess.
#[tokio::test]
async fn key_file_probe_reports_only_what_it_can_prove() {
    let mut server = Fixture::start();
    let _port = server.line();
    let _host_fingerprint = server.line();
    let text = zeroize::Zeroizing::new(server.line().replace("\\n", "\n"));
    let key = russh::keys::decode_secret_key(&text, None).unwrap();
    let want = key_fingerprint(&key);
    // Independent cross-check of the stored spelling: the transport prints the
    // OpenSSH form, the key list stores the bare one.
    let openssh = key
        .public_key()
        .fingerprint(russh::keys::HashAlg::Sha256)
        .to_string();
    assert!(openssh.starts_with("SHA256:"), "{openssh}");
    assert_eq!(ptsr_ssh::normalize_fingerprint(&openssh), want);

    let dir = tempfile::tempdir().unwrap();
    let good = dir.path().join("id_ed25519");
    std::fs::write(&good, text.as_bytes()).unwrap();
    assert_eq!(
        probe_key_file(&good).await,
        KeyFileProbe::Usable(want.clone()),
        "an unencrypted key file reports the fingerprint of the key it holds"
    );

    assert_eq!(
        probe_key_file(&dir.path().join("absent")).await,
        KeyFileProbe::Unusable,
        "a missing file is reported, never guessed"
    );
    assert_eq!(
        probe_key_file(dir.path()).await,
        KeyFileProbe::Unusable,
        "a directory is not a key file"
    );
    let not_a_key = dir.path().join("notes.txt");
    std::fs::write(&not_a_key, b"hello\n").unwrap();
    assert_eq!(probe_key_file(&not_a_key).await, KeyFileProbe::Unusable);

    // Trash after the key must not be mistaken for the key itself: whatever the
    // decoder does with it, the answer stays the recorded fingerprint or a
    // refusal, never a different usable key.
    let padded = dir.path().join("padded");
    let mut bytes = text.as_bytes().to_vec();
    bytes.extend_from_slice(b"\n# written by hand\n");
    std::fs::write(&padded, &bytes).unwrap();
    match probe_key_file(&padded).await {
        KeyFileProbe::Usable(fingerprint) => assert_eq!(fingerprint, want),
        KeyFileProbe::NeedsPassphrase | KeyFileProbe::Unusable => {}
    }

    // A file over the cap is refused by size alone: the same key with 1 MiB of
    // trailing bytes never reaches the decoder.
    let huge = dir.path().join("huge");
    let mut bytes = text.as_bytes().to_vec();
    bytes.resize(1024 * 1024 + 1, b'#');
    std::fs::write(&huge, &bytes).unwrap();
    assert_eq!(
        probe_key_file(&huge).await,
        KeyFileProbe::Unusable,
        "a key file over the size cap is refused, not read"
    );

    // A passphrase-protected key is reported as such, so the caller can offer
    // the prompt that takes a passphrase instead of treating it as broken.
    // Vector: public test data of the `ssh-key` crate, the plaintext key is
    // `tests/examples/id_ed25519` there; it is not a secret and logs nobody in.
    let encrypted = dir.path().join("id_ed25519.aes256-ctr.enc");
    std::fs::write(&encrypted, include_bytes!("data/id_ed25519.aes256-ctr.enc")).unwrap();
    assert_eq!(
        probe_key_file(&encrypted).await,
        KeyFileProbe::NeedsPassphrase,
        "an encrypted key is not usable silently, but it is not broken either"
    );
}

/// A key list entry whose file no longer holds that key stops the login before
/// the server sees any authentication attempt at all.
#[tokio::test]
async fn a_changed_key_file_stops_the_login_before_any_authentication() {
    let mut server = Fixture::start();
    let endpoint = Endpoint::new("127.0.0.1", server.line().parse().unwrap()).unwrap();
    let host_fingerprint = server.line();
    let text = zeroize::Zeroizing::new(server.line().replace("\\n", "\n"));
    let key = russh::keys::decode_secret_key(&text, None).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("id_ed25519");
    std::fs::write(&path, text.as_bytes()).unwrap();

    let observed = probe_host_key(&endpoint).await.unwrap();
    assert_eq!(observed.fingerprint(), host_fingerprint);
    let pin = observed.approve();

    // The recorded fingerprint matches the file: the stored key logs in.
    connect_verified(&endpoint, &pin)
        .await
        .unwrap()
        .authenticate("synthetic", || {
            let path = path.clone();
            let fingerprint = key_fingerprint(&key);
            async move {
                Ok(Credential::KeyFile {
                    path,
                    passphrase: None,
                    expected_fingerprint: Some(fingerprint),
                })
            }
        })
        .await
        .unwrap()
        .close()
        .await
        .unwrap();

    // The same file, now claimed by an entry that records another key: the
    // login stops and nothing is sent to the server.
    let replaced = "A".repeat(43);
    let refused = connect_verified(&endpoint, &pin)
        .await
        .unwrap()
        .authenticate("synthetic", || {
            let path = path.clone();
            let replaced = replaced.clone();
            async move {
                Ok(Credential::KeyFile {
                    path,
                    passphrase: None,
                    expected_fingerprint: Some(replaced),
                })
            }
        })
        .await;
    let error = match refused {
        Ok(_) => panic!("a changed key file must not log in"),
        Err(error) => error,
    };
    assert!(
        matches!(error, Error::KeyFingerprintMismatch),
        "a changed key file must stop the login: {error:?}"
    );
    let report = server.status();
    assert_eq!(
        report.matches("\"method\":\"publickey\"").count(),
        2,
        "only the accepted login spoke to the server (key offer + signature): {report}"
    );
    assert!(
        !report.contains(r#"{"connection":3,"method":"publickey""#),
        "the refused attempt sent no authentication at all: {report}"
    );
}
