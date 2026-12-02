use super::*;
use portico_model::{ProfileMeta, command_queue::SubmitError};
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
            app.send(Command::DeleteProfile(target.id));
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
    app.send(Command::DeleteProfile(target.id));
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
