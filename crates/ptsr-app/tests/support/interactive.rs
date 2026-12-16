use super::*;
use ptsr_model::{ProfileMeta, command_queue::SubmitError};
use serde_json::Value;

fn save(app: &App, protocol: Protocol, port: u16) -> ProfileMeta {
    let mut profile = draft(protocol, port);
    profile.username = "interactive-fixture".into();
    #[cfg(windows)]
    let password = PasswordChange::New(SecretText::new("saved-not-for-interactive".into()));
    #[cfg(not(windows))]
    let password = PasswordChange::Clear;
    app.send(Command::SaveProfile {
        draft: profile,
        password,
    });
    app.snapshot().profiles.remove(0)
}

fn open(app: &App, pane: u64, target: &ProfileMeta) {
    app.send(Command::ConnectInteractive {
        pane,
        target: target.clone(),
        cols: 80,
        rows: 24,
    });
}

fn trust(app: &App, pane: u64, server: &peer::Peer, accept: bool) {
    let Event::Trust {
        host,
        port,
        fingerprint,
        ..
    } = app.until(|e| {
        assert!(!matches!(
            e,
            Event::Interactive { .. } | Event::Password { .. }
        ));
        matches!(e, Event::Trust { pane: p, .. } if *p == pane)
    })
    else {
        unreachable!()
    };
    assert_eq!(
        (host.as_str(), port, &fingerprint),
        ("127.0.0.1", server.port, &server.fp)
    );
    app.send(Command::AnswerTrust {
        pane,
        fingerprint,
        accept,
    });
}

fn prompt(app: &App, pane: u64, label: &str) -> u64 {
    let Event::Interactive {
        round,
        title,
        instructions,
        fields,
        ..
    } = app.until(|e| {
        assert!(
            !matches!(
                e,
                Event::Password { .. }
                    | Event::State {
                        stage: Stage::Failed,
                        ..
                    }
            ),
            "{e:?}"
        );
        matches!(e, Event::Interactive { pane: p, .. } if *p == pane)
    })
    else {
        unreachable!()
    };
    assert_eq!(title, "QA");
    assert_eq!(instructions, "Local fixture only");
    assert_eq!(fields, [label]);
    assert_ne!(round, 0);
    round
}

fn command(pane: u64, round: u64, answers: &[&str]) -> Command {
    Command::AnswerInteractive {
        pane,
        round,
        answers: answers
            .iter()
            .map(|s| SecretText::new((*s).into()))
            .collect(),
    }
}

fn stage(app: &App, pane: u64, stage: Stage) {
    app.until(|e| {
        assert!(
            !matches!(e, Event::Password { .. }),
            "unexpected password fallback"
        );
        matches!(e, Event::State { pane: p, stage: s, .. } if *p == pane && *s == stage)
    });
}

fn count(report: &Value, conn: u64, kind: &str) -> usize {
    report["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["connection"] == conn && e["kind"] == kind)
        .count()
}

fn wait_closed(server: &mut peer::Peer, conn: u64) -> Value {
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        let report = server.status();
        if count(&report, conn, "interactive-closed") == 1 {
            return report;
        }
        assert!(Instant::now() < until, "test connection did not close");
        std::thread::sleep(Duration::from_millis(15));
    }
}

#[test]
fn two_rounds_one_login_cross_pane_replay_and_close() {
    let tmp = tempfile::tempdir().unwrap();
    let mut server = peer::Peer::new(None);
    let app = App::new(tmp.path());
    app.snapshot();
    let target = save(&app, Protocol::Ssh, server.port);

    open(&app, 1, &target);
    trust(&app, 1, &server, false);
    stage(&app, 1, Stage::Failed);
    assert_eq!(server.status()["auth"].as_array().unwrap().len(), 0);
    assert!(!tmp.path().join("ssh-pins-v1.json").exists());

    open(&app, 2, &target);
    trust(&app, 2, &server, true);
    let first = prompt(&app, 2, "First factor:");
    let conn = server.status()["auth"][0]["connection"].as_u64().unwrap();
    open(&app, 3, &target);
    let neighbor_first = prompt(&app, 3, "First factor:");
    let neighbor_conn = server.status()["auth"][1]["connection"].as_u64().unwrap();
    assert_ne!(first, neighbor_first);

    // The neighbor has a real, simultaneous prompt with the same field shape.
    for wrong in [
        command(3, first, &["dummy-first"]),
        command(2, first, &["dummy-first", "excess"]),
        Command::AnswerPassword {
            pane: 2,
            answer: SecretText::new("not-requested".into()),
        },
    ] {
        app.send(wrong);
        assert!(matches!(app.event(), Event::Notice(_)));
    }
    let report = server.status();
    assert_eq!(count(&report, conn, "interactive-answer"), 0);
    assert_eq!(count(&report, neighbor_conn, "interactive-answer"), 0);

    app.send(command(2, first, &["dummy-first"]));
    let second = prompt(&app, 2, "Second factor:");
    assert_ne!(first, second);
    app.send(command(2, first, &["dummy-second"]));
    assert!(matches!(app.event(), Event::Notice(_)));
    app.send(command(3, neighbor_first, &["dummy-first"]));
    let neighbor_second = prompt(&app, 3, "Second factor:");
    app.send(Command::Close(3));
    stage(&app, 3, Stage::Closed);
    assert_eq!(
        app.tx
            .as_ref()
            .unwrap()
            .send(command(3, neighbor_second, &["dummy-second"])),
        Err(SubmitError::PaneClosed)
    );
    let report = wait_closed(&mut server, neighbor_conn);
    assert_eq!(count(&report, neighbor_conn, "interactive-answer"), 1);
    assert_eq!(count(&report, neighbor_conn, "interactive-accepted"), 0);

    app.send(command(2, second, &["dummy-second"]));
    no_question_connected(&app, 2);
    term_contains(&app, 2, b"fixture-pty-ready");
    app.send(Command::ListDir {
        pane: 2,
        request: 11,
        path: "/nested".into(),
    });
    assert!(
        matches!(app.until(|e| matches!(e, Event::Directory { pane: 2, request: 11, .. })),
        Event::Directory { entries, .. } if entries.iter().any(|e| e.name == "seed.bin"))
    );
    let report = server.status();
    assert_eq!(count(&report, conn, "interactive-answer"), 2);
    for marker in ["interactive-accepted", "pty", "shell", "sftp"] {
        assert_eq!(count(&report, conn, marker), 1);
        assert_eq!(count(&report, neighbor_conn, marker), 0);
    }
    let auth = report["auth"].as_array().unwrap();
    assert_eq!(auth.len(), 2);
    assert!(auth.iter().all(|e| e["method"] == "keyboard-interactive"));
}

#[test]
fn interactive_aborts_when_profile_or_pin_changes_while_waiting() {
    for change_pin in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let mut server = peer::Peer::new(None);
        let app = App::new(tmp.path());
        app.snapshot();
        let target = save(&app, Protocol::Ssh, server.port);
        open(&app, 1, &target);
        trust(&app, 1, &server, true);
        let first = prompt(&app, 1, "First factor:");
        let conn = server.status()["auth"][0]["connection"].as_u64().unwrap();
        if change_pin {
            // Corrupt only the fixture's temporary store; this must fail closed.
            std::fs::remove_file(tmp.path().join("ssh-pins-v1.json")).unwrap();
        } else {
            app.send(Command::DeleteProfile(target));
            assert!(app.snapshot().profiles.is_empty());
        }
        app.send(command(1, first, &["dummy-first"]));
        stage(&app, 1, Stage::Failed);
        let report = wait_closed(&mut server, conn);
        assert_eq!(count(&report, conn, "interactive-answer"), 0);
        let auth = report["auth"].as_array().unwrap();
        assert_eq!(auth.len(), 1);
        assert_eq!(auth[0]["method"], "keyboard-interactive");
    }
}

#[test]
fn interactive_wrong_secret_is_rejected_without_retry_or_fallback() {
    let tmp = tempfile::tempdir().unwrap();
    let mut server = peer::Peer::new(None);
    let app = App::new(tmp.path());
    app.snapshot();
    let target = save(&app, Protocol::Ssh, server.port);
    open(&app, 1, &target);
    trust(&app, 1, &server, true);
    let first = prompt(&app, 1, "First factor:");
    app.send(command(1, first, &["dummy-first"]));
    let second = prompt(&app, 1, "Second factor:");
    app.send(command(1, second, &["wrong-fixture-factor"]));
    stage(&app, 1, Stage::Failed);
    let conn = server.status()["auth"][0]["connection"].as_u64().unwrap();
    let report = wait_closed(&mut server, conn);
    let auth = report["auth"].as_array().unwrap();
    assert_eq!(auth.len(), 1);
    assert_eq!(auth[0]["method"], "keyboard-interactive");
    assert_eq!(count(&report, conn, "interactive-answer"), 2);
    assert_eq!(count(&report, conn, "interactive-accepted"), 0);
    assert_eq!(count(&report, conn, "shell"), 0);
}

#[test]
fn a_lost_link_reconnects_through_the_whole_login_and_never_reuses_a_stale_pin() {
    let tmp = tempfile::tempdir().unwrap();
    // The peer drops the shell of the first accepted connection without an
    // exit status: a lost link, not a finished shell.
    let mut server = peer::Peer::new_flags(None, &["--drop-session", "1"]);
    let app = App::new(tmp.path());
    app.snapshot();
    let target = save(&app, Protocol::Ssh, server.port);
    open(&app, 1, &target);
    trust(&app, 1, &server, true);
    let first = prompt(&app, 1, "First factor:");
    app.send(command(1, first, &["dummy-first"]));
    let second = prompt(&app, 1, "Second factor:");
    app.send(command(1, second, &["dummy-second"]));
    no_question_connected(&app, 1);
    term_contains(&app, 1, b"fixture-pty-ready");
    let pins = std::fs::read(tmp.path().join("ssh-pins-v1.json")).expect("pin written once");
    let first_conn = server.status()["auth"][0]["connection"].as_u64().unwrap();

    // The link is lost: the pane says so, then asks for the credentials again
    // instead of reusing anything from the dropped session.
    let notice = app.until(|e| {
        matches!(
            e,
            Event::State {
                pane: 1,
                stage: Stage::Connecting,
                message,
            } if message.contains("Переподключение") || message.contains("Reconnecting")
        )
    });
    let Event::State { message, .. } = notice else {
        unreachable!()
    };
    assert!(message.contains("1/3"), "{message}");
    let again = prompt(&app, 1, "First factor:");
    assert_ne!(again, first, "the new login needs a new interactive round");
    app.send(command(1, again, &["dummy-first"]));
    let again_second = prompt(&app, 1, "Second factor:");
    app.send(command(1, again_second, &["dummy-second"]));
    no_question_connected(&app, 1);
    term_contains(&app, 1, b"fixture-pty-ready");

    let report = server.status();
    assert_eq!(count(&report, first_conn, "drop"), 1);
    assert_eq!(count(&report, first_conn, "shell"), 1);
    let auth = report["auth"].as_array().unwrap();
    assert_eq!(auth.len(), 2, "the reconnect logs in again: {auth:?}");
    assert!(auth.iter().all(|e| e["method"] == "keyboard-interactive"));
    assert_ne!(
        auth[0]["connection"], auth[1]["connection"],
        "the second login uses a new connection"
    );
    assert_eq!(count(&report, first_conn, "interactive-accepted"), 1);
    // Exactly one pin for the endpoint and it is byte-identical: a reconnect
    // never re-pins a host on its own.
    assert_eq!(
        std::fs::read(tmp.path().join("ssh-pins-v1.json")).unwrap(),
        pins
    );
}

#[test]
fn reconnect_opens_the_new_pty_at_the_last_size_without_another_resize() {
    let tmp = tempfile::tempdir().unwrap();
    let mut server = peer::Peer::new_flags(None, &["--drop-after-sftp"]);
    let app = App::new(tmp.path());
    app.snapshot();
    let target = save(&app, Protocol::Ssh, server.port);
    open(&app, 1, &target);
    trust(&app, 1, &server, true);
    for login in 0..2 {
        let first = prompt(&app, 1, "First factor:");
        app.send(command(1, first, &["dummy-first"]));
        let second = prompt(&app, 1, "Second factor:");
        app.send(command(1, second, &["dummy-second"]));
        no_question_connected(&app, 1);
        term_contains(&app, 1, b"fixture-pty-ready");
        let report = server.status();
        let ptys: Vec<_> = report["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["kind"] == "pty")
            .collect();
        assert_eq!(ptys.len(), login + 1);
        assert_eq!(ptys[0]["cols"], 80);
        assert_eq!(ptys[0]["rows"], 24);
        if login == 0 {
            for (cols, rows) in [(96, 32), (132, 38)] {
                app.send(Command::Resize {
                    pane: 1,
                    cols,
                    rows,
                });
            }
        } else {
            assert_ne!(ptys[0]["connection"], ptys[1]["connection"]);
            assert_eq!(ptys[1]["cols"], 132);
            assert_eq!(ptys[1]["rows"], 38);
        }
        app.send(Command::Input {
            pane: 1,
            bytes: b"wait-resize\r".to_vec(),
        });
        term_contains(&app, 1, b"fixture-size:132x38");
        if login == 0 {
            // Trigger the peer's disconnect only after the terminal acknowledged the size.
            app.send(Command::ListDir {
                pane: 1,
                request: 5,
                path: "/nested".into(),
            });
            app.until(|e| matches!(e, Event::TransferChannelClosed(1)));
        }
    }
}

#[test]
fn a_link_lost_while_the_file_channel_is_open_reconnects_without_a_stall() {
    let tmp = tempfile::tempdir().unwrap();
    // The peer drops the shell as soon as the file channel is used: the loss
    // happens with an open SFTP channel, which is the ordinary user path.
    let mut server = peer::Peer::new_flags(None, &["--drop-after-sftp"]);
    let app = App::new(tmp.path());
    app.snapshot();
    let target = save(&app, Protocol::Ssh, server.port);
    open(&app, 1, &target);
    trust(&app, 1, &server, true);
    let first = prompt(&app, 1, "First factor:");
    app.send(command(1, first, &["dummy-first"]));
    let second = prompt(&app, 1, "Second factor:");
    app.send(command(1, second, &["dummy-second"]));
    no_question_connected(&app, 1);
    term_contains(&app, 1, b"fixture-pty-ready");
    app.send(Command::ListDir {
        pane: 1,
        request: 5,
        path: "/nested".into(),
    });
    let _ = app.until(|e| {
        matches!(
            e,
            Event::Directory {
                pane: 1,
                request: 5,
                ..
            }
        )
    });
    assert_eq!(
        server.status()["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["kind"] == "sftp")
            .count(),
        1
    );

    // Closing a channel on a dead connection must not keep the pane silent:
    // the first reconnect notice has to arrive while the attempt budget is
    // still meaningful, not after a transport timeout.
    let started = Instant::now();
    let notice = app.until_within(Duration::from_secs(5), |e| {
        matches!(
            e,
            Event::State {
                pane: 1,
                stage: Stage::Connecting,
                message,
            } if message.contains("Переподключение") || message.contains("Reconnecting")
        )
    });
    let Event::State { message, .. } = notice else {
        unreachable!()
    };
    assert!(message.contains("1/3"), "{message}");
    assert!(started.elapsed() < Duration::from_secs(5));
    // The login may arrive on a later accepted connection (a host-key probe or
    // a trust step can take the first one), so ask the peer which connection
    // carried the session instead of assuming number 1.
    let report = server.status();
    let conn = report["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"] == "sftp")
        .and_then(|e| e["connection"].as_u64())
        .expect("the session connection");
    assert_eq!(count(&report, conn, "drop"), 1);

    // The reconnect is a whole new login, not a resumed channel.
    let again = prompt(&app, 1, "First factor:");
    assert_ne!(again, first);
}

#[test]
fn a_request_in_flight_when_the_link_dies_does_not_silence_the_pane() {
    let tmp = tempfile::tempdir().unwrap();
    // The peer never answers the second listing and closes the shell right
    // after, so the file worker waits for a reply that cannot arrive while the
    // link is already gone. The reconnect notice must not wait for that reply:
    // a dead request is not user work in progress.
    let mut server = peer::Peer::new_flags(None, &["--stall-after-sftp"]);
    let app = App::new(tmp.path());
    app.snapshot();
    let target = save(&app, Protocol::Ssh, server.port);
    open(&app, 1, &target);
    trust(&app, 1, &server, true);
    let first = prompt(&app, 1, "First factor:");
    app.send(command(1, first, &["dummy-first"]));
    let second = prompt(&app, 1, "Second factor:");
    app.send(command(1, second, &["dummy-second"]));
    no_question_connected(&app, 1);
    term_contains(&app, 1, b"fixture-pty-ready");
    app.send(Command::ListDir {
        pane: 1,
        request: 5,
        path: "/nested".into(),
    });
    let _ = app.until(|e| {
        matches!(
            e,
            Event::Directory {
                pane: 1,
                request: 5,
                ..
            }
        )
    });
    app.send(Command::ListDir {
        pane: 1,
        request: 6,
        path: "/".into(),
    });
    let started = Instant::now();
    let notice = app.until_within(Duration::from_secs(5), |e| {
        matches!(
            e,
            Event::State {
                pane: 1,
                stage: Stage::Connecting,
                message,
            } if message.contains("Переподключение") || message.contains("Reconnecting")
        )
    });
    assert!(started.elapsed() < Duration::from_secs(5));
    let Event::State { message, .. } = notice else {
        unreachable!()
    };
    assert!(message.contains("1/3"), "{message}");
    // The peer did lose the link with the request outstanding.
    let report = server.status();
    let conn = report["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"] == "stall")
        .and_then(|e| e["connection"].as_u64())
        .expect("the stalled request");
    assert_eq!(count(&report, conn, "stall"), 1);
    assert_eq!(count(&report, conn, "drop"), 1);
}

#[test]
fn interactive_refuses_non_ssh_and_stale_destination_before_dialing() {
    let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let app = App::new(tmp.path());
    app.snapshot();
    let target = save(
        &app,
        Protocol::Telnet,
        listener.local_addr().unwrap().port(),
    );
    open(&app, 1, &target);
    // Fail without visiting Connecting or dialing the saved Telnet endpoint.
    assert!(matches!(
        app.event(),
        Event::State {
            pane: 1,
            stage: Stage::Failed,
            ..
        }
    ));
    app.send(Command::DeleteProfile(target));
    assert!(app.snapshot().profiles.is_empty());
    let target = save(&app, Protocol::Ssh, listener.local_addr().unwrap().port());
    let mut stale = target;
    stale.username.push_str("-stale");
    open(&app, 2, &stale);
    assert!(matches!(
        app.event(),
        Event::State {
            pane: 2,
            stage: Stage::Failed,
            ..
        }
    ));
    assert!(matches!(listener.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock));
}
