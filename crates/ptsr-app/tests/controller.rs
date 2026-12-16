use ptsr_app::{Backend, start};
use ptsr_model::{
    Command, EditorEncoding, EditorReply, Event, Language, PasswordChange, ProfileDraft, Protocol,
    SecretText, Settings, Stage, Theme, TransferState, command_queue::CommandSender,
};
use std::{
    path::Path,
    sync::mpsc::Receiver,
    time::{Duration, Instant},
};
struct App {
    tx: Option<CommandSender>,
    rx: Option<Receiver<Event>>,
    handle: Option<Backend>,
}
impl App {
    fn new(path: &Path) -> Self {
        let (tx, rx, handle) = start(path).unwrap();
        Self {
            tx: Some(tx),
            rx: Some(rx),
            handle: Some(handle),
        }
    }
    fn send(&self, c: Command) {
        self.tx.as_ref().unwrap().send(c).unwrap();
    }
    fn event(&self) -> Event {
        // Every wait here is a wall-clock deadline. The transport answers a
        // channel or PTY request within its own 20-second control timeout, so
        // the per-event budget sits just above it: a peer that never answers
        // still shows up as a `Failed` state instead of a silent hang, and a
        // loaded workstation does not turn a slow handshake into a red gate.
        self.rx
            .as_ref()
            .unwrap()
            .recv_timeout(Duration::from_secs(25))
            .expect("expected controller event")
    }
    #[track_caller]
    fn until(&self, cond: impl Fn(&Event) -> bool) -> Event {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let e = self
                .rx
                .as_ref()
                .unwrap()
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap();
            if cond(&e) {
                return e;
            }
        }
    }
    /// The same loop with a shorter budget: a state the user has to see right
    /// away must not wait for the general deadline.
    #[track_caller]
    fn until_within(&self, budget: Duration, cond: impl Fn(&Event) -> bool) -> Event {
        let deadline = Instant::now() + budget;
        loop {
            let e = self
                .rx
                .as_ref()
                .unwrap()
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("expected controller event within the budget");
            if cond(&e) {
                return e;
            }
        }
    }
    #[track_caller]
    fn snapshot(&self) -> ptsr_model::Snapshot {
        let Event::Snapshot(s) = self.until(|e| matches!(e, Event::Snapshot(_))) else {
            unreachable!()
        };
        s
    }
    fn close(&mut self) {
        drop(self.tx.take());
        drop(self.rx.take());
        if let Some(h) = self.handle.take() {
            h.join().unwrap();
        }
    }
}
impl Drop for App {
    fn drop(&mut self) {
        self.close();
    }
}

#[test]
fn key_catalog_acknowledges_only_durable_edits_and_reloads_after_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path());
    let read = |app: &App| match app.until(|ev| matches!(ev, Event::Keys(_))) {
        Event::Keys(record) => record,
        _ => unreachable!(),
    };
    assert_eq!(read(&app).as_deref(), Some(""));
    let text = format!(
        "ptsr-keys;1\nE\t1\ted25519\t{}\tОфис\tкомментарий\tC:/Тест/ключ\nD\t1\n",
        "A".repeat(43)
    );
    app.send(Command::SaveKeys(text.clone()));
    assert_eq!(read(&app).as_ref(), Some(&text));
    app.close();
    let app = App::new(tmp.path());
    assert_eq!(read(&app).as_ref(), Some(&text));
    app.send(Command::SaveKeys("bad data".to_owned()));
    app.until(|ev| matches!(ev, Event::Notice(_)));
    assert_eq!(read(&app).as_ref(), Some(&text));
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("keys-v1.txt")).unwrap(),
        text
    );
}

#[test]
fn folder_rename_and_delete_reach_the_store_and_a_refusal_changes_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path());
    app.snapshot();
    app.send(Command::AddFolder("Работа/Серверы".into()));
    assert!(app.snapshot().folders.iter().any(|f| f == "Работа/Серверы"));
    app.send(Command::AddFolder("Работа/Архив".into()));
    let _ = app.snapshot();
    // Renaming touches only the last segment; children follow the folder.
    app.send(Command::RenameFolder {
        path: "Работа/Серверы".into(),
        name: "Узлы".into(),
    });
    let s = app.snapshot();
    assert!(
        s.folders.iter().any(|f| f == "Работа/Узлы"),
        "{:?}",
        s.folders
    );
    assert!(!s.folders.iter().any(|f| f == "Работа/Серверы"));
    // A name already taken by a sibling is refused: the store is not rewritten.
    app.send(Command::RenameFolder {
        path: "Работа/Узлы".into(),
        name: "Архив".into(),
    });
    app.until(|e| matches!(e, Event::Notice(_)));
    let s = app.snapshot();
    assert!(s.folders.iter().any(|f| f == "Работа/Узлы"));
    assert!(s.folders.iter().any(|f| f == "Работа/Архив"));
    // A changed label on an empty child invalidates the parent's confirmation.
    let target = |book| ptsr_model::FolderDeletion::capture(book, "Работа");
    let held = target(&s);
    app.send(Command::SetFolderTags {
        path: "Работа/Архив".into(),
        tags: vec!["keep".into()],
    });
    let changed = app.snapshot();
    assert_eq!(changed.folder_tags["Работа/Архив"], ["keep"]);
    app.send(Command::DeleteFolder { expected: held });
    assert!(
        matches!(app.event(), Event::Notice(msg) if msg == changed.settings.language.deletion_refused())
    );
    assert_eq!(app.snapshot(), changed);
    // Deleting the parent removes the whole subtree in one transaction.
    let expected = target(&changed);
    app.send(Command::DeleteFolder {
        expected: expected.clone(),
    });
    assert!(app.snapshot().folders.is_empty());
    // Deleting a folder that no longer exists is refused without a new write.
    app.send(Command::DeleteFolder { expected });
    app.until(|e| matches!(e, Event::Notice(_)));
    assert!(app.snapshot().folders.is_empty());
    app.close();
    let reopened = App::new(tmp.path());
    assert!(reopened.snapshot().folders.is_empty());
}

#[test]
fn profile_move_keeps_identity_and_refuses_an_unknown_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path());
    app.snapshot();
    app.send(Command::SaveProfile {
        draft: ProfileDraft {
            icon: None,
            resolution: Default::default(),
            rdp_options: Default::default(),
            gateway: None,
            id: None,
            name: "Узел".into(),
            folder: "Работа".into(),
            protocol: Protocol::Ssh,
            host: "fixture.invalid".into(),
            port: 22,
            username: "qa".into(),
            tags: Vec::new(),
        },
        password: PasswordChange::Clear,
    });
    let saved = app.snapshot().profiles[0].clone();
    app.send(Command::AddFolder("Архив".into()));
    let _ = app.snapshot();
    app.send(Command::MoveProfile {
        id: saved.id.clone(),
        folder: "Архив".into(),
    });
    let moved = app.snapshot();
    assert_eq!(moved.profiles[0].folder, "Архив");
    assert_eq!(moved.profiles[0].id, saved.id);
    assert_eq!(moved.profiles[0].host, saved.host);
    // Moving to a folder that does not exist is refused without a rewrite.
    app.send(Command::MoveProfile {
        id: saved.id.clone(),
        folder: "Нет/Такой".into(),
    });
    app.until(|e| matches!(e, Event::Notice(_)));
    assert_eq!(app.snapshot().profiles[0].folder, "Архив");
    app.close();
    let reopened = App::new(tmp.path());
    assert_eq!(reopened.snapshot().profiles[0].folder, "Архив");
}

#[test]
fn duplicate_commands_reach_the_store_and_leave_the_source_row_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path());
    app.snapshot();
    app.send(Command::AddFolder("Работа".into()));
    let _ = app.snapshot();
    app.send(Command::SaveProfile {
        draft: ProfileDraft {
            icon: None,
            resolution: Default::default(),
            rdp_options: Default::default(),
            gateway: None,
            id: None,
            name: "Узел".into(),
            folder: "Работа".into(),
            protocol: Protocol::Ssh,
            host: "fixture.invalid".into(),
            port: 22,
            username: "qa".into(),
            tags: Vec::new(),
        },
        password: PasswordChange::Clear,
    });
    let saved = app.snapshot().profiles[0].clone();
    app.send(Command::DuplicateProfile(saved.id.clone()));
    let copied = app.snapshot();
    assert_eq!(copied.profiles.len(), 2);
    let copy = copied
        .profiles
        .iter()
        .find(|p| p.id != saved.id)
        .expect("copy row");
    assert_eq!(copy.name, "Узел (copy)");
    assert_eq!(copy.folder, "Работа");
    assert_eq!(copy.host, saved.host);
    assert_eq!(
        copied
            .profiles
            .iter()
            .find(|p| p.id == saved.id)
            .expect("source row"),
        &saved
    );
    // Duplicating a folder copies the subtree in one snapshot; the source keeps
    // its rows and the copy arrives under a free name.
    app.send(Command::DuplicateFolder("Работа".into()));
    let after = app.snapshot();
    assert_eq!(after.profiles.len(), 4);
    assert!(after.folders.iter().any(|f| f == "Работа (copy)"));
    assert_eq!(
        after
            .profiles
            .iter()
            .filter(|p| p.folder == "Работа (copy)")
            .count(),
        2
    );
    // A command for a folder that no longer exists is a notice, not a write.
    app.send(Command::DuplicateFolder("Нет/Такой".into()));
    app.until(|e| matches!(e, Event::Notice(_)));
    assert_eq!(app.snapshot().profiles.len(), 4);
    app.send(Command::DuplicateProfile("missing".into()));
    app.until(|e| matches!(e, Event::Notice(_)));
    assert_eq!(app.snapshot().profiles.len(), 4);
    app.close();
    let reopened = App::new(tmp.path());
    assert_eq!(reopened.snapshot().profiles.len(), 4);
}

#[test]
fn folder_move_command_relocates_the_subtree_and_refuses_self_nesting() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path());
    app.snapshot();
    app.send(Command::AddFolder("Работа/Узлы".into()));
    let _ = app.snapshot();
    app.send(Command::AddFolder("Архив".into()));
    let _ = app.snapshot();
    app.send(Command::MoveFolder {
        path: "Работа/Узлы".into(),
        parent: "Архив".into(),
    });
    let moved = app.snapshot();
    assert!(moved.folders.iter().any(|f| f == "Архив/Узлы"), "{moved:?}");
    assert!(!moved.folders.iter().any(|f| f == "Работа/Узлы"));
    // Moving a folder inside its own subtree is refused before any write.
    app.send(Command::MoveFolder {
        path: "Архив/Узлы".into(),
        parent: "Архив/Узлы/Внутри".into(),
    });
    app.until(|e| matches!(e, Event::Notice(_)));
    assert!(app.snapshot().folders.iter().any(|f| f == "Архив/Узлы"));
    // Dropping a folder on its current parent leaves one row, not a second copy.
    app.send(Command::MoveFolder {
        path: "Архив/Узлы".into(),
        parent: "Архив".into(),
    });
    let same = app.snapshot();
    assert!(same.folders.iter().any(|f| f == "Архив/Узлы"), "{same:?}");
    assert!(!same.folders.iter().any(|f| f == "Архив/Узлы/Узлы"));
    // So is a destination path that another folder already occupies: the
    // refusal reaches the window as a notice and neither subtree is rewritten.
    app.send(Command::AddFolder("Работа/Узлы".into()));
    let _ = app.snapshot();
    app.send(Command::MoveFolder {
        path: "Работа/Узлы".into(),
        parent: "Архив".into(),
    });
    app.until(|e| matches!(e, Event::Notice(_)));
    let kept = app.snapshot();
    assert!(kept.folders.iter().any(|f| f == "Архив/Узлы"), "{kept:?}");
    assert!(kept.folders.iter().any(|f| f == "Работа/Узлы"), "{kept:?}");
    app.close();
    let reopened = App::new(tmp.path());
    let after = reopened.snapshot();
    assert!(after.folders.iter().any(|f| f == "Архив/Узлы"), "{after:?}");
    assert!(
        after.folders.iter().any(|f| f == "Работа/Узлы"),
        "{after:?}"
    );
}

#[test]
fn priority_shutdown_joins_controller_without_a_window_or_network() {
    use ptsr_model::command_queue::SubmitError;
    let tmp = tempfile::tempdir().unwrap();
    let (tx, rx, app) = start(tmp.path()).unwrap();
    assert!(matches!(
        rx.recv_timeout(Duration::from_secs(2)),
        Ok(Event::Snapshot(_))
    ));
    tx.shutdown();
    assert_eq!(
        tx.send(Command::AddFolder("not submitted".into())),
        Err(SubmitError::Disconnected)
    );
    drop(rx);
    let (done, completion) = std::sync::mpsc::channel();
    std::thread::spawn(move || done.send(app.join()).unwrap());
    completion
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap();
}

fn draft(proto: Protocol, port: u16) -> ProfileDraft {
    ProfileDraft {
        icon: None,
        resolution: Default::default(),
        rdp_options: Default::default(),
        gateway: None,
        id: None,
        name: "Проверка – QA".into(),
        folder: "Тест/Локальный".into(),
        protocol: proto,
        host: "127.0.0.1".into(),
        port,
        username: "synthetic".into(),
        tags: Vec::new(),
    }
}
#[test]
fn deletion_confirmation_does_not_follow_a_changed_profile_id() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path());
    app.snapshot();
    let mut row = draft(Protocol::Rdp, 3389);
    app.send(Command::SaveProfile {
        draft: row.clone(),
        password: PasswordChange::Clear,
    });
    let shown = app.snapshot().profiles.remove(0);
    row.id = Some(shown.id.clone());
    row.port = 3390;
    app.send(Command::SaveProfile {
        draft: row,
        password: PasswordChange::Clear,
    });
    let current = app.snapshot();
    assert_eq!(current.profiles[0].id, shown.id);
    assert_eq!(current.profiles[0].port, 3390);
    app.send(Command::DeleteProfile(shown));
    assert!(matches!(app.event(), Event::Notice(_)));
    assert_eq!(app.snapshot(), current);
    app.send(Command::DeleteProfile(current.profiles[0].clone()));
    assert!(app.snapshot().profiles.is_empty());
    app.close();
}

#[test]
fn preferences_folders_and_book_survive_restart_and_errors_do_not_mutate() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path());
    assert_eq!(app.snapshot().settings, Settings::default());
    let new = Settings {
        theme: Theme::Dark,
        language: Language::En,
        ..Settings::default()
    };
    app.send(Command::SaveSettings(new.clone()));
    assert_eq!(app.snapshot().settings, new);
    app.send(Command::AddFolder("Тест/Локальный".into()));
    assert!(app.snapshot().folders.iter().any(|f| f == "Тест/Локальный"));
    #[cfg(windows)]
    {
        app.send(Command::CreateAccount {
            name: "Лаборатория".into(),
            username: "synthetic".into(),
            password: SecretText::new("qa-only-reset".into()),
        });
        let s = app.snapshot();
        let account = s.accounts[0].id.clone();
        assert!(!format!("{s:?}").contains("qa-only-reset"));
        app.send(Command::SaveProfile {
            draft: draft(Protocol::Ssh, 22),
            password: PasswordChange::FromAccount(account),
        });
        let s = app.snapshot();
        assert!(s.profiles[0].has_password);
        app.send(Command::DeleteAccount(s.accounts[0].clone()));
        let s = app.snapshot();
        assert!(s.accounts.is_empty() && s.profiles[0].has_password);
        app.send(Command::SaveSettings(Settings {
            font_size: 255,
            ..new.clone()
        }));
        let _ = app.until(|e| matches!(e, Event::Notice(_)));
    }
    app.close();
    let reopened = App::new(tmp.path());
    let s = reopened.snapshot();
    assert_eq!(s.settings, new);
    #[cfg(windows)]
    assert!(s.profiles[0].has_password);
}
#[cfg(windows)]
#[test]
fn exact_controller_path_to_real_local_shell_and_exit() {
    let tmp = tempfile::tempdir().unwrap();
    let app = App::new(tmp.path());
    app.snapshot();
    let pane = 1;
    app.send(Command::OpenLocal {
        pane,
        cols: 80,
        rows: 24,
    });
    let mut parser = vt100::Parser::new_with_callbacks(
        vt100::Parser::DEFAULT_ROWS,
        vt100::Parser::DEFAULT_COLS,
        0,
        ptsr_model::terminal_replies::TerminalReplies::default(),
    );
    let mut sent = false;
    let mut passed = false;
    let mut connected = false;
    let deadline = Instant::now() + Duration::from_secs(15);
    while !passed {
        assert!(Instant::now() < deadline);
        match app.event() {
            Event::Bytes { pane: 1, bytes } => {
                parser.process(&bytes);
                let reply = parser.callbacks_mut().take();
                if !reply.is_empty() {
                    app.send(Command::Input { pane, bytes: reply });
                }
                let drawn = parser.screen().contents();
                if !sent && drawn.contains('>') {
                    app.send(Command::Resize {
                        pane,
                        cols: 102,
                        rows: 31,
                    });
                    app.send(Command::Input {
                        pane,
                        bytes: b"Write-Output ('PTSRAppProof' + (21*11))\r".to_vec(),
                    });
                    sent = true;
                }
                if sent && drawn.contains(&format!("PTSRAppProof{}", 21 * 11)) {
                    passed = true;
                }
            }
            Event::State {
                stage: Stage::Connected,
                ..
            } => connected = true,
            Event::State {
                stage: Stage::Failed,
                ..
            } => panic!("local failed"),
            _ => (),
        }
    }
    assert!(connected && sent);
    app.send(Command::Input {
        pane,
        bytes: b"exit 9\r".to_vec(),
    });
    let Event::State { stage, message, .. } = app.until(|e| {
        matches!(
            e,
            Event::State {
                pane: 1,
                stage: Stage::Closed | Stage::Failed,
                ..
            }
        )
    }) else {
        unreachable!()
    };
    assert_eq!(stage, Stage::Closed);
    assert!(message.contains('9'));
}
#[test]
fn confirmed_network_destination_cannot_follow_a_queued_profile_edit() {
    use std::net::TcpListener;
    let bind = || TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let first = bind();
    let replacement = bind();
    first.set_nonblocking(true).unwrap();
    replacement.set_nonblocking(true).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let app = App::new(tmp.path());
    app.snapshot();
    let mut profile = draft(Protocol::Telnet, first.local_addr().unwrap().port());
    app.send(Command::SaveProfile {
        draft: profile.clone(),
        password: PasswordChange::Clear,
    });
    let target = app.snapshot().profiles.remove(0);
    profile.id = Some(target.id.clone());
    profile.port = replacement.local_addr().unwrap().port();
    app.send(Command::SaveProfile {
        draft: profile,
        password: PasswordChange::Clear,
    });
    app.send(Command::ConnectChecked {
        pane: 1,
        target,
        cols: 80,
        rows: 24,
    });
    let Event::State { message, .. } = app.until(|e| {
        matches!(
            e,
            Event::State {
                pane: 1,
                stage: Stage::Failed,
                ..
            }
        )
    }) else {
        unreachable!()
    };
    assert!(message.contains("destination changed"));
    for peer in [first, replacement] {
        assert_eq!(
            peer.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}
#[cfg(windows)]
#[test]
fn closed_pane_rejects_replay_before_reading_macro_storage() {
    let tmp = tempfile::tempdir().unwrap();
    let a = App::new(tmp.path());
    a.snapshot();
    let command = Command::SaveMacro {
        name: "manual".into(),
        body: SecretText::new("echo qa-hidden-step".into()),
    };
    assert_eq!(format!("{command:?}"), "SaveMacro");
    a.send(command);
    let m = a.snapshot().macros.remove(0);
    a.send(Command::OpenLocal {
        pane: 1,
        cols: 80,
        rows: 24,
    });
    a.until(|e| {
        matches!(
            e,
            Event::State {
                pane: 1,
                stage: Stage::Connected,
                ..
            }
        )
    });
    a.send(Command::Close(1));
    a.until(|e| {
        matches!(
            e,
            Event::State {
                pane: 1,
                stage: Stage::Closed,
                ..
            }
        )
    });
    let file = tmp.path().join("macros-v1.json");
    std::fs::write(&file, b"changed fixture").unwrap();
    a.send(Command::PlayMacro { pane: 1, id: m.id });
    let Event::Notice(note) = a.until(|e| matches!(e, Event::Notice(_))) else {
        unreachable!()
    };
    assert!(note.contains("Tab closed"), "unexpected failure category");
    assert_eq!(std::fs::read(&file).unwrap(), b"changed fixture");
}

#[test]
fn stale_reply_and_tls_only_rdp_never_prompt_or_fall_back() {
    use std::{
        io::{Read, Write},
        net::TcpListener,
    };
    // Never use 3389 on a developer machine. This test owns its listener on an assigned port.
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let (mut socket, addr) = listener.accept().unwrap();
        assert!(addr.ip().is_loopback());
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut req = [0; 19];
        socket.read_exact(&mut req).unwrap();
        assert_eq!(req[15..19], [3, 0, 0, 0]);
        socket
            .write_all(&[3, 0, 0, 19, 14, 0xd0, 0, 0, 0, 0, 0, 2, 0, 8, 0, 1, 0, 0, 0])
            .unwrap();
        assert_eq!(socket.read(&mut req).unwrap(), 0);
    });
    let tmp = tempfile::tempdir().unwrap();
    let app = App::new(tmp.path());
    app.snapshot();
    app.send(Command::SaveProfile {
        draft: draft(Protocol::Rdp, port),
        password: PasswordChange::Clear,
    });
    let s = app.snapshot();
    app.send(Command::Connect {
        pane: 1,
        profile: s.profiles[0].id.clone(),
        cols: 80,
        rows: 24,
    });
    loop {
        match app.event() {
            Event::State {
                pane: 1,
                stage: Stage::Failed,
                ..
            } => break,
            Event::State {
                pane: 1,
                stage: Stage::Connecting,
                ..
            } => (),
            _ => panic!("unexpected credential prompt or downgrade"),
        }
    }
    server.join().unwrap();
    assert!(!tmp.path().join("rdp-leaves-v1.json").exists());
    app.send(Command::AnswerPassword {
        pane: 1,
        answer: SecretText::new("qa-dont-use".into()),
    });
    let Event::Notice(m) = app.event() else {
        panic!("unexpected password use")
    };
    assert!(!m.contains("qa-dont-use"));
}

#[test]
fn closing_an_rdp_tab_interrupts_its_own_stalled_handshake() {
    use std::{
        io::{ErrorKind, Read},
        net::{Ipv4Addr, TcpListener},
        sync::mpsc,
    };
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let (observed, first) = mpsc::channel();
    let (done, ended) = mpsc::channel();
    let peer = std::thread::spawn(move || {
        let (mut s, addr) = listener.accept().unwrap();
        assert!(addr.ip().is_loopback());
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut b = [0; 19];
        s.read_exact(&mut b).unwrap();
        assert_eq!(b[15..], [3, 0, 0, 0]);
        observed.send(()).unwrap();
        let closed = match s.read(&mut b) {
            Ok(0) => true,
            Err(e) => matches!(
                e.kind(),
                ErrorKind::ConnectionAborted | ErrorKind::ConnectionReset
            ),
            _ => false,
        };
        done.send(closed).unwrap();
    });
    let home = tempfile::tempdir().unwrap();
    let app = App::new(home.path());
    app.snapshot();
    app.send(Command::SaveProfile {
        draft: draft(Protocol::Rdp, port),
        password: PasswordChange::Clear,
    });
    let snap = app.snapshot();
    app.send(Command::ConnectChecked {
        pane: 9,
        target: snap.profiles[0].clone(),
        cols: 80,
        rows: 24,
    });
    first.recv_timeout(Duration::from_secs(4)).unwrap();
    app.send(Command::Close(9));
    assert!(ended.recv_timeout(Duration::from_secs(3)).unwrap());
    loop {
        match app.event() {
            Event::State {
                pane: 9,
                stage: Stage::Closed,
                ..
            } => break,
            Event::State {
                pane: 9,
                stage: Stage::Connecting,
                ..
            } => (),
            _ => panic!("credential, reconnect, or desktop event during cancellation"),
        }
    }
    assert!(!home.path().join("rdp-leaves-v1.json").exists());
    peer.join().unwrap();
}

#[path = "support/interactive.rs"]
mod interactive;
#[path = "support/peer.rs"]
mod peer;
fn open_ssh(a: &App, pane: u64, profile: &str) {
    a.send(Command::Connect {
        pane,
        profile: profile.into(),
        cols: 80,
        rows: 24,
    });
}
fn no_question_connected(a: &App, id: u64) {
    let until = Instant::now() + Duration::from_secs(25);
    while Instant::now() < until {
        match a.event() {
            Event::State {
                pane,
                stage: Stage::Connected,
                ..
            } if pane == id => return,
            Event::Trust { .. } | Event::Password { .. } | Event::Interactive { .. } => {
                panic!("credential or trust unexpectedly requested")
            }
            Event::State {
                pane,
                stage: Stage::Failed,
                message,
            } if pane == id => panic!("unexpected connection failure: {message}"),
            _ => (),
        }
    }
    panic!("SSH not connected")
}
fn term_contains(a: &App, pane_id: u64, marker: &[u8]) {
    let mut seen = Vec::new();
    let until = Instant::now() + Duration::from_secs(25);
    while !seen.windows(marker.len()).any(|x| x == marker) {
        assert!(Instant::now() < until);
        match a.event() {
            Event::Bytes { pane, bytes } if pane == pane_id => seen.extend(bytes),
            Event::State {
                stage: Stage::Failed,
                ..
            } => panic!("Unexpected terminal failure"),
            _ => (),
        }
    }
}
#[cfg(windows)]
#[test]
fn declining_a_jump_during_recovery_stops_before_another_attempt() {
    use ptsr_model::{GatewayRef, JumpStep};
    let tmp = tempfile::tempdir().unwrap();
    let mut target = peer::Peer::new_flags(None, &["--drop-session", "1"]);
    let mut gateway = peer::Peer::new_flags(None, &["--jump-only", &target.port.to_string()]);
    let mut store = ptsr_profiles::Store::open(tmp.path()).unwrap();
    let mut first = draft(Protocol::Ssh, gateway.port);
    first.name = "Gateway".into();
    first.folder.clear();
    first.username = "jump-user".into();
    store
        .pin_ssh_key(&first.host, first.port, &gateway.fp)
        .unwrap();
    let first = store
        .save_profile(
            first,
            PasswordChange::New(SecretText::new("local-jump-only".into())),
        )
        .unwrap();
    let mut dest = draft(Protocol::Ssh, target.port);
    dest.folder.clear();
    dest.host = "target.ptsr.invalid".into();
    dest.gateway = Some(GatewayRef::from_profile(&first));
    store
        .pin_ssh_key(&dest.host, dest.port, &target.fp)
        .unwrap();
    let dest = store
        .save_profile(
            dest,
            PasswordChange::New(SecretText::new("fixture-only".into())),
        )
        .unwrap();
    drop(store);
    let app = App::new(tmp.path());
    app.snapshot();
    open_ssh(&app, 1, &dest.id);
    let answer = |accept| {
        app.until(|e| {
            assert!(!matches!(
                e,
                Event::State {
                    stage: Stage::Failed,
                    ..
                }
            ));
            matches!(
                e,
                Event::Jump {
                    pane: 1,
                    step: JumpStep::Continue,
                    fingerprint: None,
                    ..
                }
            )
        });
        app.send(Command::AnswerJump {
            pane: 1,
            step: JumpStep::Continue,
            fingerprint: None,
            accept,
        });
    };
    answer(true);
    no_question_connected(&app, 1);
    term_contains(&app, 1, b"fixture-pty-ready");
    app.until(|e| matches!(e, Event::State { pane: 1, stage: Stage::Connecting, message } if message.contains("1/3")));
    answer(false);
    app.until(|e| match e {
        Event::State {
            pane: 1,
            stage: Stage::Closed,
            ..
        } => true,
        Event::State { stage, message, .. } => {
            panic!("recovery did not stop on refusal: {stage:?} {message}")
        }
        Event::Jump { .. } | Event::Password { .. } | Event::Trust { .. } => {
            panic!("unexpected prompt after refusal: {e:?}")
        }
        _ => false,
    });
    assert_eq!(gateway.status()["connections"], 4);
    assert_eq!(target.status()["connections"], 2);
}

#[cfg(windows)]
#[test]
fn sftp_editor_save_is_atomic_and_a_conflict_never_touches_the_source() {
    let temp = tempfile::tempdir().unwrap();
    let vault = temp.path().join("vault");
    let mut server = peer::Peer::new_flags(None, &["--text-editor"]);
    let port = server.port;
    let app = App::new(&vault);
    app.snapshot();
    app.send(Command::CreateAccount {
        name: "qa editor".into(),
        username: "synthetic".into(),
        password: SecretText::new("fixture-only".into()),
    });
    let acc = app.snapshot().accounts.remove(0).id;
    app.send(Command::SaveProfile {
        draft: draft(Protocol::Ssh, port),
        password: PasswordChange::FromAccount(acc),
    });
    let id = app.snapshot().profiles.remove(0).id;
    open_ssh(&app, 1, &id);
    let Event::Trust { fingerprint, .. } = app.until(|e| matches!(e, Event::Trust { pane: 1, .. }))
    else {
        unreachable!()
    };
    app.send(Command::AnswerTrust {
        pane: 1,
        fingerprint,
        accept: true,
    });
    no_question_connected(&app, 1);
    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }
    fn leaks(dir: &std::path::Path, needle: &[u8]) -> Vec<std::path::PathBuf> {
        let mut found = Vec::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(d) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&d) else {
                continue;
            };
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if let Ok(b) = std::fs::read(&p)
                    && b.windows(needle.len()).any(|w| w == needle)
                {
                    found.push(p);
                }
            }
        }
        found
    }
    // 1. Open over the real SFTP channel; the snapshot keeps BOM and CRLF.
    app.send(Command::OpenText {
        pane: 1,
        doc: 7,
        path: "/edit.conf".into(),
    });
    let Event::Editor {
        reply: EditorReply::Opened { text, .. },
        ..
    } = app.until(|e| matches!(e, Event::Editor { doc: 7, .. }))
    else {
        panic!("editor did not open")
    };
    assert_eq!(text.expose(), "\u{feff}имя=A\r\n");
    // 2. Ctrl+S path: the controller publishes exactly these bytes, keeps mode/owner.
    let marker = "МАРКЕР-7f3a";
    let edited = format!("\u{feff}имя=C\n\n{marker}\n");
    app.send(Command::SaveText {
        pane: 1,
        doc: 7,
        text: SecretText::new(edited.clone()),
        encoding: EditorEncoding::Utf8,
    });
    let Event::Editor {
        reply: EditorReply::Saved { bytes, retained },
        ..
    } = app.until(|e| {
        matches!(
            e,
            Event::Editor {
                doc: 7,
                reply: EditorReply::Saved { .. },
                ..
            }
        )
    })
    else {
        panic!("no confirmed save")
    };
    assert_eq!(bytes, edited.len() as u64);
    assert!(
        !retained,
        "recovery copy must go only after a confirmed write"
    );
    assert_eq!(server.line("edit-hex"), hex(edited.as_bytes()));
    let info: Vec<String> = server
        .line("edit-info")
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    assert_eq!(
        (info[0].as_str(), info[1].as_str(), info[2].as_str()),
        ("640", "1000", "1000"),
        "mode/uid/gid must survive the replace"
    );
    assert_eq!(info[3], edited.len().to_string());
    assert_eq!(
        server.line("stage-list"),
        "0",
        "no staging file may survive"
    );
    assert!(
        leaks(&vault, marker.as_bytes()).is_empty(),
        "the confirmed draft leaked into the profile"
    );
    // 3. A third-party change between open and save must not be overwritten.
    server.request("edit-content");
    assert_eq!(server.line("edit-hex"), hex("\u{feff}имя=B\r\n".as_bytes()));
    app.send(Command::SaveText {
        pane: 1,
        doc: 7,
        text: SecretText::new("конфликт-не-записан\n".into()),
        encoding: EditorEncoding::Utf8,
    });
    let Event::Editor {
        reply: EditorReply::Failed(m),
        ..
    } = app.until(|e| {
        matches!(
            e,
            Event::Editor {
                doc: 7,
                reply: EditorReply::Failed(_),
                ..
            }
        )
    })
    else {
        panic!("conflicting save was not reported")
    };
    assert!(m.contains("Конфликт"), "{m}");
    assert_eq!(
        server.line("edit-hex"),
        hex("\u{feff}имя=B\r\n".as_bytes()),
        "the original must stay untouched"
    );
    assert_eq!(server.line("stage-list"), "0");
    let stats: Vec<u32> = server
        .line("save-stats")
        .split_whitespace()
        .map(|n| n.parse().unwrap())
        .collect();
    assert_eq!(stats[0], 1, "a refused save may not publish a rename");
    assert!(leaks(&vault, "конфликт-не-записан".as_bytes()).is_empty());
    let copies = ptsr_profiles::Store::list_editor_copies(&vault).unwrap();
    assert_eq!(copies.len(), 1);
    let out = temp.path().join("explicit-recovery.txt");
    ptsr_profiles::Store::recover_editor_copy(&copies[0], &out).unwrap();
    assert_eq!(
        std::fs::read_to_string(out).unwrap(),
        "конфликт-не-записан\n"
    );
    // 4. A save for a document that is not open cannot reach the server.
    app.send(Command::SaveText {
        pane: 1,
        doc: 99,
        text: SecretText::new("чужой-документ\n".into()),
        encoding: EditorEncoding::Utf8,
    });
    let Event::Editor {
        doc: 99,
        reply: EditorReply::Failed(m),
        ..
    } = app.until(|e| {
        matches!(
            e,
            Event::Editor {
                doc: 99,
                reply: EditorReply::Failed(_),
                ..
            }
        )
    })
    else {
        panic!("unknown document was not refused")
    };
    assert!(!m.contains("чужой-документ"));
    assert_eq!(server.line("edit-hex"), hex("\u{feff}имя=B\r\n".as_bytes()));
    app.send(Command::Close(1));
    app.until(|e| {
        matches!(
            e,
            Event::State {
                pane: 1,
                stage: Stage::Closed,
                ..
            }
        )
    });
}
#[cfg(windows)]
#[test]
fn saved_book_one_login_pty_sftp_rotation_and_no_secret_fallback() {
    let temp = tempfile::tempdir().unwrap();
    let vault = temp.path().join("vault");
    let mut server = peer::Peer::new(None);
    let port = server.port;
    let mut app = App::new(&vault);
    app.snapshot();
    app.send(Command::CreateAccount {
        name: "qa book".into(),
        username: "synthetic".into(),
        password: SecretText::new("fixture-only".into()),
    });
    let acc = app.snapshot().accounts.remove(0).id;
    app.send(Command::SaveProfile {
        draft: draft(Protocol::Ssh, port),
        password: PasswordChange::FromAccount(acc),
    });
    let id = app.snapshot().profiles.remove(0).id;
    open_ssh(&app, 1, &id);
    let Event::Trust {
        host,
        port: p,
        fingerprint,
        ..
    } = app.until(|e| matches!(e, Event::Trust { pane: 1, .. }))
    else {
        unreachable!()
    };
    assert_eq!((host.as_str(), p), ("127.0.0.1", port));
    assert_eq!(fingerprint, server.fp);
    app.send(Command::AnswerPassword {
        pane: 1,
        answer: SecretText::new("not-requested".into()),
    });
    assert!(matches!(app.event(), Event::Notice(_)));
    app.send(Command::AnswerTrust {
        pane: 2,
        fingerprint: fingerprint.clone(),
        accept: true,
    });
    assert!(matches!(app.event(), Event::Notice(_)));
    app.send(Command::AnswerTrust {
        pane: 1,
        fingerprint: "wrong reply".into(),
        accept: true,
    });
    assert!(matches!(app.event(), Event::Notice(_)));
    app.send(Command::AnswerTrust {
        pane: 1,
        fingerprint: fingerprint.clone(),
        accept: false,
    });
    app.until(|e| {
        matches!(
            e,
            Event::State {
                pane: 1,
                stage: Stage::Failed,
                ..
            }
        )
    });
    assert_eq!(server.status()["auth"].as_array().unwrap().len(), 0);
    assert!(!vault.join("ssh-pins-v1.json").exists());
    let pane = 2;
    open_ssh(&app, pane, &id);
    app.until(|e| matches!(e, Event::Trust { pane: 2, .. }));
    app.send(Command::AnswerTrust {
        pane,
        fingerprint: fingerprint.clone(),
        accept: true,
    });
    no_question_connected(&app, pane);
    term_contains(&app, pane, b"fixture-pty-ready");
    app.send(Command::Resize {
        pane,
        cols: 132,
        rows: 38,
    });
    app.send(Command::Input {
        pane,
        bytes: b"wait-resize\r".to_vec(),
    });
    term_contains(&app, pane, b"fixture-size:132x38");
    app.send(Command::ListDir {
        pane,
        request: 4,
        path: "/nested".into(),
    });
    let Event::Directory { entries, path, .. } =
        app.until(|e| matches!(e, Event::Directory { request: 4, .. }))
    else {
        unreachable!()
    };
    assert_eq!(path, "/nested");
    assert!(
        entries
            .iter()
            .any(|e| e.name == "seed.bin" && e.size == Some(3))
    );
    app.send(Command::ListDir {
        pane,
        request: 5,
        path: "/not-there".into(),
    });
    assert!(matches!(
        app.until(|e| matches!(e, Event::DirectoryError { request: 5, .. })),
        Event::DirectoryError { pane: 2, .. }
    ));
    let bytes = (0..100_003).map(|i| (i * 41) as u8).collect::<Vec<_>>();
    let source = temp.path().join("interactive.bin");
    std::fs::write(&source, &bytes).unwrap();
    app.send(Command::Upload {
        pane,
        dir: "/nested".into(),
        local: source.clone(),
    });
    let Event::Transfer { message, .. } = app.until(|e| matches!(e, Event::Transfer { .. })) else {
        unreachable!()
    };
    assert!(message.contains(&bytes.len().to_string()));
    let dest = temp.path().join("chosen-output.bin");
    app.send(Command::Download {
        pane,
        dir: "/nested".into(),
        name: "interactive.bin".into(),
        local: dest.clone(),
    });
    let Event::Transfer { message, .. } = app.until(|e| matches!(e, Event::Transfer { .. })) else {
        unreachable!()
    };
    assert!(message.contains(&bytes.len().to_string()));
    assert_eq!(std::fs::read(&dest).unwrap(), bytes);
    std::fs::write(&dest, b"existing local content").unwrap();
    app.send(Command::Download {
        pane,
        dir: "/nested".into(),
        name: "interactive.bin".into(),
        local: dest.clone(),
    });
    app.until(|e| matches!(e, Event::Transfer { .. }));
    assert_eq!(std::fs::read(&dest).unwrap(), b"existing local content");
    // The fixture holds the first write. A short file has exactly one write;
    // this case exercises interactivity during I/O, not cancellation of a multi-chunk upload.
    let held = temp.path().join("single-write.bin");
    std::fs::write(&held, b"controller interactivity").unwrap();
    app.send(Command::Upload {
        pane,
        dir: "/cancel".into(),
        local: held,
    });
    let until = Instant::now() + Duration::from_secs(4);
    while server.status()["writePending"] != true {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(10));
    }
    app.send(Command::Input {
        pane,
        bytes: b"unblocked\r".to_vec(),
    });
    term_contains(&app, pane, b"fixture-echo:unblocked");
    server.request("release");
    app.until(|e| matches!(e, Event::Transfer { .. }));
    let report = server.status();
    let auth = report["auth"].as_array().unwrap();
    assert_eq!(auth.len(), 1);
    let conn = &auth[0]["connection"];
    for tag in ["shell", "sftp", "resize"] {
        assert!(
            report["events"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["kind"] == tag && &v["connection"] == conn)
        );
    }
    assert!(
        report["files"]
            .as_array()
            .unwrap()
            .iter()
            .all(|f| !f.as_str().unwrap().ends_with(".part"))
    );
    app.send(Command::Close(pane));
    app.close();
    let before = std::fs::read(vault.join("ssh-pins-v1.json")).unwrap();
    drop(server);
    let mut replacement = peer::Peer::new(Some(port));
    assert_ne!(replacement.fp, fingerprint);
    let fresh = App::new(&vault);
    fresh.snapshot();
    open_ssh(&fresh, 1, &id);
    loop {
        match fresh.event() {
            Event::State {
                stage: Stage::Failed,
                message,
                ..
            } => {
                assert!(message.contains("Ключ"));
                break;
            }
            Event::Trust { .. }
            | Event::Password { .. }
            | Event::Interactive { .. }
            | Event::State {
                stage: Stage::Connected | Stage::Authenticating,
                ..
            } => panic!("replacement got past trust gate"),
            _ => (),
        }
    }
    assert_eq!(replacement.status()["auth"].as_array().unwrap().len(), 0);
    assert_eq!(
        std::fs::read(vault.join("ssh-pins-v1.json")).unwrap(),
        before
    );
}
#[test]
fn saved_key_choice_requires_confirmation_even_for_a_valid_default_or_single_file() {
    let tmp = tempfile::tempdir().unwrap();
    let app = App::new(&tmp.path().join("profile"));
    let mut peer = peer::Peer::new(None);
    let path = tmp.path().join("identity");
    peer.save_test_identity(&path);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let ptsr_ssh::KeyFileProbe::Usable(fp) = runtime.block_on(ptsr_ssh::probe_key_file(&path))
    else {
        panic!("expected a usable test identity");
    };
    app.until(|e| matches!(e, Event::Keys(_)));
    app.send(Command::SaveProfile {
        draft: draft(Protocol::Ssh, peer.port),
        password: PasswordChange::Clear,
    });
    let id = app.snapshot().profiles.remove(0).id;
    for (pane, default) in [(1, "D\t1\n"), (2, "")] {
        let text = format!(
            "ptsr-keys;1\nE\t1\ted25519\t{fp}\tTest\t\t{}\n{default}",
            path.display()
        );
        app.send(Command::SaveKeys(text.clone()));
        app.until(|e| matches!(e, Event::Keys(Some(s)) if s == &text));
        open_ssh(&app, pane, &id);
        if pane == 1 {
            app.until(|e| matches!(e, Event::Trust { pane: 1, .. }));
            app.send(Command::AnswerTrust {
                pane,
                accept: true,
                fingerprint: peer.fp.clone(),
            });
        }
        let event = app.until(|e| {
            matches!(
                e,
                Event::Password { .. }
                    | Event::State {
                        stage: Stage::Connected | Stage::Failed,
                        ..
                    }
            )
        });
        assert_eq!(
            peer.status()["auth"].as_array().unwrap().len(),
            0,
            "unexpected sign-in before explicit choice"
        );
        assert!(matches!(event, Event::Password { pane: p, .. } if p == pane));
        app.send(Command::Close(pane));
        app.until(
            |e| matches!(e, Event::State { pane: p, stage: Stage::Closed, .. } if *p == pane),
        );
    }
    assert!(peer.status()["auth"].as_array().unwrap().is_empty());
}

#[test]
fn manual_key_and_password_prompts_are_one_use_and_pane_bound() {
    let tmp = tempfile::tempdir().unwrap();
    let app = App::new(&tmp.path().join("profile"));
    let mut peer = peer::Peer::new(None);
    app.snapshot();
    app.send(Command::SaveProfile {
        draft: draft(Protocol::Ssh, peer.port),
        password: PasswordChange::Clear,
    });
    let id = app.snapshot().profiles.remove(0).id;
    open_ssh(&app, 1, &id);
    app.until(|e| matches!(e, Event::Trust { pane: 1, .. }));
    app.send(Command::AnswerTrust {
        pane: 1,
        accept: true,
        fingerprint: peer.fp.clone(),
    });
    app.until(|e| matches!(e, Event::Password { pane: 1, .. }));
    app.send(Command::Close(1));
    app.until(|e| {
        matches!(
            e,
            Event::State {
                pane: 1,
                stage: Stage::Closed,
                ..
            }
        )
    });
    app.send(Command::AnswerPassword {
        pane: 1,
        answer: SecretText::new("stale".into()),
    });
    assert!(matches!(app.event(), Event::Notice(_)));
    assert_eq!(peer.status()["auth"].as_array().unwrap().len(), 0);
    open_ssh(&app, 2, &id);
    loop {
        match app.event() {
            Event::Trust { .. } => panic!("second prompt for trusted key"),
            Event::Password { pane: 2, .. } => break,
            _ => (),
        }
    }
    let path = tmp.path().join("user-picked-identity");
    peer.save_test_identity(&path);
    app.send(Command::AnswerKeyFile {
        pane: 2,
        path,
        saved: None,
        passphrase: None,
    });
    no_question_connected(&app, 2);
    app.send(Command::Close(2));
    open_ssh(&app, 3, &id);
    app.until(|e| matches!(e, Event::Password { pane: 3, .. }));
    app.send(Command::AnswerPassword {
        pane: 3,
        answer: SecretText::new("fixture-only".into()),
    });
    no_question_connected(&app, 3);
    let entries = peer.status()["auth"].as_array().unwrap().clone();
    assert!(entries.iter().any(|v| v["method"] == "publickey"));
    assert_eq!(
        entries.iter().filter(|v| v["method"] == "password").count(),
        1
    );
}
#[test]
fn recent_duration_survives_close_and_a_refused_connection() {
    use std::net::{Ipv4Addr, TcpListener};
    let tmp = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let app = App::new(tmp.path());
    app.snapshot();
    app.send(Command::SaveProfile {
        draft: draft(Protocol::Telnet, listener.local_addr().unwrap().port()),
        password: PasswordChange::Clear,
    });
    let id = app.snapshot().profiles.remove(0).id;
    open_ssh(&app, 1, &id);
    no_question_connected(&app, 1);
    let (peer, addr) = listener.accept().unwrap();
    assert!(addr.ip().is_loopback());
    drop(listener);
    std::thread::sleep(Duration::from_millis(80));
    app.send(Command::Close(1));
    app.until(|e| {
        matches!(
            e,
            Event::State {
                pane: 1,
                stage: Stage::Closed,
                ..
            }
        )
    });
    drop(app);
    drop(peer);
    let path = tmp.path().join("profiles-v1.json");
    let saved = std::fs::read(&path).unwrap();
    let book: serde_json::Value = serde_json::from_slice(&saved).unwrap();
    let ms = book["recent"][0][1].as_u64().expect("missing duration");
    assert!(ms >= 75);
    assert_eq!(book["recent"], serde_json::json!([[id, ms]]));
    let app = App::new(tmp.path());
    let mut target = app.snapshot().profiles.remove(0);
    target.port = target.port.wrapping_add(1).max(1);
    app.send(Command::ConnectChecked {
        pane: 1,
        target,
        cols: 80,
        rows: 24,
    });
    app.until(|e| {
        matches!(
            e,
            Event::State {
                pane: 1,
                stage: Stage::Failed,
                ..
            }
        )
    });
    drop(app);
    assert_eq!(std::fs::read(path).unwrap(), saved);
}

#[test]
fn telnet_prompts_do_not_open_the_vault_or_send_a_saved_secret() {
    use std::io::{Read, Write};
    use std::net::{Ipv4Addr, TcpListener};
    let peer = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = peer.local_addr().unwrap().port();
    let tmp = tempfile::tempdir().unwrap();
    let app = App::new(tmp.path());
    app.snapshot();
    #[cfg(windows)]
    let secret = PasswordChange::New(SecretText::new("qa-never-send-over-telnet".into()));
    #[cfg(not(windows))]
    let secret = PasswordChange::Clear;
    app.send(Command::SaveProfile {
        draft: draft(Protocol::Telnet, port),
        password: secret,
    });
    let id = app.snapshot().profiles.remove(0).id;
    let (ready, go) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        let (mut s, a) = peer.accept().unwrap();
        assert!(a.ip().is_loopback());
        let mut opts = [0; 9];
        s.read_exact(&mut opts).unwrap();
        s.write_all(b"Password: ").unwrap();
        s.set_read_timeout(Some(Duration::from_millis(170)))
            .unwrap();
        let mut b = [0];
        let e = s.read(&mut b).unwrap_err();
        assert!(matches!(
            e.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
        ));
        ready.send(()).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
        let mut manual = [0; 5];
        s.read_exact(&mut manual).unwrap();
        assert_eq!(&manual, b"hey\r\n");
        s.write_all(b"manual-ok").unwrap();
    });
    open_ssh(&app, 1, &id);
    no_question_connected(&app, 1);
    go.recv_timeout(Duration::from_secs(4)).unwrap();
    app.send(Command::Input {
        pane: 1,
        bytes: b"hey\r".to_vec(),
    });
    term_contains(&app, 1, b"manual-ok");
    server.join().unwrap();
}

#[cfg(windows)]
#[test]
fn sftp_delete_removes_one_confirmed_entry_and_refuses_a_changed_type() {
    let temp = tempfile::tempdir().unwrap();
    let mut server = peer::Peer::new_flags(None, &["--delete-fixture"]);
    let port = server.port;
    let app = App::new(&temp.path().join("vault"));
    app.snapshot();
    app.send(Command::CreateAccount {
        name: "qa delete".into(),
        username: "synthetic".into(),
        password: SecretText::new("fixture-only".into()),
    });
    let acc = app.snapshot().accounts.remove(0).id;
    app.send(Command::SaveProfile {
        draft: draft(Protocol::Ssh, port),
        password: PasswordChange::FromAccount(acc),
    });
    let id = app.snapshot().profiles.remove(0).id;
    open_ssh(&app, 1, &id);
    let Event::Trust { fingerprint, .. } = app.until(|e| matches!(e, Event::Trust { pane: 1, .. }))
    else {
        unreachable!()
    };
    app.send(Command::AnswerTrust {
        pane: 1,
        fingerprint,
        accept: true,
    });
    no_question_connected(&app, 1);
    app.send(Command::ListDir {
        pane: 1,
        request: 1,
        path: "/trash".into(),
    });
    let Event::Directory { entries, .. } =
        app.until(|e| matches!(e, Event::Directory { request: 1, .. }))
    else {
        unreachable!()
    };
    assert!(
        entries
            .iter()
            .any(|e| e.name == "file.txt" && !e.is_dir && e.size == Some(9))
    );
    assert!(entries.iter().any(|e| e.name == "empty" && e.is_dir));

    // Neither a row the user saw as a file nor as a folder may be deleted as
    // the other type: the refusal happens before any REMOVE reaches the peer.
    for (name, is_dir) in [("empty", false), ("file.txt", true)] {
        app.send(Command::Delete {
            pane: 1,
            dir: "/trash".into(),
            name: name.into(),
            is_dir,
        });
        let Event::Transfer { pane: 1, message } =
            app.until(|e| matches!(e, Event::Transfer { pane: 1, .. }))
        else {
            unreachable!()
        };
        assert!(
            message.contains("изменился") || message.contains("changed"),
            "{name}: {message}"
        );
        assert_eq!(server.status()["removeRequests"], 0, "{name}");
    }
    // A non-empty folder is refused by the server and keeps its only child.
    app.send(Command::Delete {
        pane: 1,
        dir: "/trash".into(),
        name: "full".into(),
        is_dir: true,
    });
    let Event::Transfer { pane: 1, message } =
        app.until(|e| matches!(e, Event::Transfer { pane: 1, .. }))
    else {
        unreachable!()
    };
    assert!(!message.is_empty());

    app.send(Command::Delete {
        pane: 1,
        dir: "/trash".into(),
        name: "file.txt".into(),
        is_dir: false,
    });
    let Event::Deleted { pane, dir, name } = app.until(|e| matches!(e, Event::Deleted { .. }))
    else {
        unreachable!()
    };
    assert_eq!(
        (pane, dir.as_str(), name.as_str()),
        (1, "/trash", "file.txt")
    );
    app.send(Command::Delete {
        pane: 1,
        dir: "/trash".into(),
        name: "empty".into(),
        is_dir: true,
    });
    let Event::Deleted { pane, name, .. } = app.until(|e| matches!(e, Event::Deleted { .. }))
    else {
        unreachable!()
    };
    assert_eq!((pane, name.as_str()), (1, "empty"));
    let report = server.status();
    assert_eq!(report["removeRequests"], 3, "{report}");
    assert_eq!(report["deletes"], 2, "{report}");

    app.send(Command::ListDir {
        pane: 1,
        request: 2,
        path: "/trash/full".into(),
    });
    let Event::Directory { entries, .. } =
        app.until(|e| matches!(e, Event::Directory { request: 2, .. }))
    else {
        unreachable!()
    };
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "child.txt");
    app.send(Command::ListDir {
        pane: 1,
        request: 3,
        path: "/trash".into(),
    });
    let Event::Directory { entries, .. } =
        app.until(|e| matches!(e, Event::Directory { request: 3, .. }))
    else {
        unreachable!()
    };
    assert!(
        !entries
            .iter()
            .any(|e| e.name == "file.txt" || e.name == "empty")
    );
}

/// Plan item 6.3 (permissions, controller level): one confirmed change reaches
/// the pane, and every refusal — a row that moved, a setuid bit, a server that
/// answers OK without changing anything — is reported instead of being shown
/// as a new mode.
#[cfg(windows)]
#[test]
fn sftp_chmod_applies_the_mode_and_refuses_a_stale_row_or_a_lossy_change() {
    let temp = tempfile::tempdir().unwrap();
    let mut server = peer::Peer::new_flags(None, &["--mode-fixture"]);
    let port = server.port;
    let app = App::new(&temp.path().join("vault"));
    app.snapshot();
    app.send(Command::CreateAccount {
        name: "qa mode".into(),
        username: "synthetic".into(),
        password: SecretText::new("fixture-only".into()),
    });
    let acc = app.snapshot().accounts.remove(0).id;
    app.send(Command::SaveProfile {
        draft: draft(Protocol::Ssh, port),
        password: PasswordChange::FromAccount(acc),
    });
    let id = app.snapshot().profiles.remove(0).id;
    open_ssh(&app, 1, &id);
    let Event::Trust { fingerprint, .. } = app.until(|e| matches!(e, Event::Trust { pane: 1, .. }))
    else {
        unreachable!()
    };
    app.send(Command::AnswerTrust {
        pane: 1,
        fingerprint,
        accept: true,
    });
    no_question_connected(&app, 1);
    app.send(Command::ListDir {
        pane: 1,
        request: 1,
        path: "/mode".into(),
    });
    let Event::Directory { entries, .. } =
        app.until(|e| matches!(e, Event::Directory { request: 1, .. }))
    else {
        unreachable!()
    };
    let mode_of = |list: &[ptsr_model::Entry], name: &str| {
        list.iter()
            .find(|e| e.name == name)
            .and_then(|e| e.mode)
            .unwrap_or_else(|| panic!("{name} carried no mode"))
    };
    let report = mode_of(&entries, "report.txt");
    let script = mode_of(&entries, "script.sh");
    let keep = mode_of(&entries, "keep.txt");
    assert_eq!(
        (report, script, keep),
        (0o100644, 0o100755, 0o104755),
        "the listing's own modes"
    );

    // The request carries the entry's kind and is confirmed by a readback.
    app.send(Command::Chmod {
        pane: 1,
        dir: "/mode".into(),
        name: "report.txt".into(),
        shown: report,
        requested: 0o640,
    });
    let Event::ModeChanged {
        pane,
        dir,
        name,
        mode,
    } = app.until(|e| matches!(e, Event::ModeChanged { .. }))
    else {
        unreachable!()
    };
    assert_eq!(
        (pane, dir.as_str(), name.as_str(), mode),
        (1, "/mode", "report.txt", 0o100640)
    );
    // The pane refetches after the event; at the backend level that is one more
    // listing of the same folder, so the row must show the stored value.
    app.send(Command::ListDir {
        pane: 1,
        request: 2,
        path: "/mode".into(),
    });
    let Event::Directory { entries, .. } =
        app.until(|e| matches!(e, Event::Directory { request: 2, .. }))
    else {
        unreachable!()
    };
    assert_eq!(
        mode_of(&entries, "report.txt"),
        0o100640,
        "the pane refetched the row"
    );

    // A row drawn before the server moved on is refused, not applied.
    app.send(Command::Chmod {
        pane: 1,
        dir: "/mode".into(),
        name: "report.txt".into(),
        shown: report,
        requested: 0o600,
    });
    let Event::Transfer { pane: 1, message } =
        app.until(|e| matches!(e, Event::Transfer { pane: 1, .. }))
    else {
        unreachable!()
    };
    assert!(
        message.contains("изменился") || message.contains("changed"),
        "{message}"
    );
    // A setuid bit is never cleared behind the person's back.
    app.send(Command::Chmod {
        pane: 1,
        dir: "/mode".into(),
        name: "keep.txt".into(),
        shown: keep,
        requested: 0o600,
    });
    let Event::Transfer { pane: 1, message } =
        app.until(|e| matches!(e, Event::Transfer { pane: 1, .. }))
    else {
        unreachable!()
    };
    assert!(
        message.contains("режим")
            || message.contains("права")
            || message.contains("mode")
            || message.contains("permission"),
        "{message}"
    );
    let stats = server.line("mode-stats");
    assert!(
        stats.contains(r#""requests":1"#),
        "neither refusal may reach the peer: {stats}"
    );

    // OK without the change is not a success.
    assert_eq!(server.line("mode-silent"), "ok");
    app.send(Command::Chmod {
        pane: 1,
        dir: "/mode".into(),
        name: "lying.txt".into(),
        shown: 0o100640,
        requested: 0o600,
    });
    let Event::Transfer { pane: 1, message } =
        app.until(|e| matches!(e, Event::Transfer { pane: 1, .. }))
    else {
        unreachable!()
    };
    assert!(!message.is_empty());
    assert_eq!(server.line("mode-allow"), "ok");

    // A refusal from the server is an error, and it changes nothing.
    assert_eq!(server.line("mode-refuse"), "ok");
    app.send(Command::Chmod {
        pane: 1,
        dir: "/mode".into(),
        name: "script.sh".into(),
        shown: script,
        requested: 0o700,
    });
    let Event::Transfer { pane: 1, message } =
        app.until(|e| matches!(e, Event::Transfer { pane: 1, .. }))
    else {
        unreachable!()
    };
    assert!(!message.is_empty());
    assert_eq!(server.line("mode-allow"), "ok");
    let stats = server.line("mode-stats");
    assert!(stats.contains(r#""requests":3"#), "{stats}");

    app.send(Command::ListDir {
        pane: 1,
        request: 9,
        path: "/mode".into(),
    });
    let Event::Directory { entries, .. } =
        app.until(|e| matches!(e, Event::Directory { request: 9, .. }))
    else {
        unreachable!()
    };
    assert_eq!(mode_of(&entries, "script.sh"), 0o100755);
    assert_eq!(mode_of(&entries, "keep.txt"), 0o104755);
    assert_eq!(mode_of(&entries, "lying.txt"), 0o100640);
    assert_eq!(mode_of(&entries, "report.txt"), 0o100640);
}

#[cfg(windows)]
fn comparison_session(root: &Path) -> (peer::Peer, App) {
    let server = peer::Peer::new_flags(None, &["--mode-fixture", "--text-editor"]);
    let port = server.port;
    let app = App::new(&root.join("vault"));
    app.snapshot();
    app.send(Command::CreateAccount {
        name: "qa compare".into(),
        username: "synthetic".into(),
        password: SecretText::new("fixture-only".into()),
    });
    let acc = app.snapshot().accounts.remove(0).id;
    app.send(Command::SaveProfile {
        draft: draft(Protocol::Ssh, port),
        password: PasswordChange::FromAccount(acc),
    });
    let id = app.snapshot().profiles.remove(0).id;
    open_ssh(&app, 1, &id);
    let Event::Trust { fingerprint, .. } = app.until(|e| matches!(e, Event::Trust { pane: 1, .. }))
    else {
        unreachable!()
    };
    app.send(Command::AnswerTrust {
        pane: 1,
        fingerprint,
        accept: true,
    });
    no_question_connected(&app, 1);
    (server, app)
}

#[cfg(windows)]
#[test]
fn explorer_queue_binds_the_exact_download_and_cancels_before_publication() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut server, app) = comparison_session(tmp.path());
    let name = "copy.bin";
    let source = tmp.path().join(name);
    let bytes = b"\x00\xffSFTP\r\n";
    std::fs::write(&source, bytes).unwrap();
    for dir in ["/nested", "/cancel"] {
        app.send(Command::Upload {
            pane: 1,
            dir: dir.into(),
            local: source.clone(),
        });
        if dir == "/nested" {
            transfer_row(&app, 1, name, TransferState::Done);
        } else {
            transfer_row(&app, 1, name, TransferState::Running);
            peer_holds_a_write(&mut server);
        }
    }
    let queue = |folder: &str| {
        let target = tmp.path().join(folder);
        std::fs::create_dir(&target).unwrap();
        let local = target.join(name);
        app.send(Command::Download {
            pane: 1,
            dir: "/nested".into(),
            name: name.into(),
            local: local.clone(),
        });
        let id = transfer_row(&app, 1, name, TransferState::Queued);
        assert!(
            matches!(app.until(|e| matches!(e, Event::DownloadTarget { .. })),
            Event::DownloadTarget { pane: 1, transfer, local: p } if transfer == id && p == local)
        );
        (id, local)
    };
    let (cancel, first) = queue("cancelled");
    let (keep, second) = queue("получено");
    assert_ne!(cancel, keep);
    app.send(Command::CancelTransfer {
        pane: 1,
        transfer: cancel,
    });
    assert_eq!(
        transfer_row(&app, 1, name, TransferState::Cancelled),
        cancel
    );
    server.request("release");
    app.until(|e| matches!(e, Event::TransferUpdate { transfer, state: TransferState::Done, .. } if *transfer == keep));
    assert_eq!(
        std::fs::read_dir(first.parent().unwrap()).unwrap().count(),
        0
    );
    assert_eq!(
        std::fs::read_dir(second.parent().unwrap()).unwrap().count(),
        1
    );
    assert_eq!(std::fs::read(second).unwrap(), bytes);
    assert_eq!(std::fs::read(source).unwrap(), bytes);
    app.send(Command::Close(1));
}

#[cfg(windows)]
#[test]
fn dual_case_sync_never_opens_a_stage_for_an_occupied_alias() {
    use ptsr_model::sync::Refusal;
    let tmp = tempfile::tempdir().unwrap();
    let (mut server, app) = comparison_session(tmp.path());
    let local = tmp.path().join("selected");
    std::fs::create_dir(&local).unwrap();
    let names = ["lınk", "ſcript.sh"].map(String::from);
    for name in &names {
        std::fs::write(local.join(name), b"new").unwrap();
    }
    let before = server.status();
    app.send(Command::SyncLocal {
        pane: 1,
        request: 1,
        path: "/mode".into(),
        local,
        names: names.to_vec(),
    });
    let Event::Synced {
        request: 1,
        report,
        refused,
        ..
    } = app.until(|e| matches!(e, Event::Synced { .. } | Event::SyncFailed { .. }))
    else {
        panic!("expected a refusal for each alias")
    };
    assert_eq!(server.line("save-stats"), "0 0 0 0 0 0");
    assert_eq!(server.status()["files"], before["files"]);
    assert_eq!((report.files, report.bytes, report.refused), (0, 0, 2));
    assert_eq!(refused, names.map(|n| (n, Refusal::AppearedRemotely)));
}

#[cfg(windows)]
#[test]
fn sftp_sync_invalid_child_leaves_no_remote_root_and_allows_retry() {
    use ptsr_model::sync::Report;
    use std::fs;

    let tmp = tempfile::tempdir().unwrap();
    let (mut server, app) = comparison_session(tmp.path());
    let local = tmp.path().join("selected");
    let uploaded = local.join("uploaded");
    fs::create_dir_all(&uploaded).unwrap();
    fs::write(uploaded.join("leaf.txt"), b"defg").unwrap();
    // Valid on NTFS, but exceeds the portable UTF-8 component limit.
    let long = uploaded.join("界".repeat(86));
    fs::write(&long, b"x").unwrap();
    let sync = |request| {
        app.send(Command::SyncLocal {
            pane: 1,
            request,
            path: "/".into(),
            local: local.clone(),
            names: vec!["uploaded".into()],
        });
        app.until(|e| matches!(e, Event::Synced { .. } | Event::SyncFailed { .. }))
    };
    assert!(matches!(sync(1), Event::SyncFailed { request: 1, .. }));
    assert_eq!(server.line("tree-dump"), "[]");
    assert_eq!(server.line("save-stats"), "0 0 0 0 0 0");
    assert_eq!(server.line("tree-stats"), "0 0");

    fs::remove_file(long).unwrap();
    let Event::Synced {
        request: 2,
        report,
        path,
        ..
    } = sync(2)
    else {
        panic!("retry on the same connection failed");
    };
    assert_eq!(path, "/");
    assert_eq!(
        report,
        Report {
            files: 1,
            dirs: 1,
            bytes: 4,
            refused: 0
        }
    );
    assert_eq!(server.line("tree-stats"), "1 0");
    assert_eq!(
        server.line("tree-dump"),
        r#"[{"path":"/uploaded/leaf.txt","hex":"64656667"}]"#
    );
    assert_eq!(server.line("stage-list"), "0");
}

#[cfg(windows)]
#[test]
fn sftp_sync_remote_root_preserves_the_compared_path_and_both_file_levels() {
    use ptsr_model::{compare::Verdict, sync::Report};
    use std::fs;
    let tmp = tempfile::tempdir().unwrap();
    let (mut server, app) = comparison_session(tmp.path());
    let local = tmp.path().join("selected");
    fs::create_dir_all(local.join("uploaded")).unwrap();
    fs::write(local.join("first.txt"), b"abc").unwrap();
    fs::write(local.join("uploaded/leaf.txt"), b"defg").unwrap();
    app.send(Command::CompareDirs {
        pane: 1,
        request: 1,
        path: ".".into(),
        local: local.clone(),
    });
    let Event::Compared { path, lines, .. } =
        app.until(|e| matches!(e, Event::Compared { .. } | Event::CompareFailed { .. }))
    else {
        panic!("comparison at home failed");
    };
    assert_eq!(path, "/");
    let names = vec![String::from("first.txt"), String::from("uploaded")];
    for name in &names {
        assert!(
            lines
                .iter()
                .any(|row| row.name == *name && row.verdict == Verdict::OnlyLocal)
        );
    }
    for request in [2, 3] {
        app.send(Command::SyncLocal {
            pane: 1,
            request,
            path: path.clone(),
            local: local.clone(),
            names: names.clone(),
        });
        let Event::Synced {
            request: answered,
            path: synced,
            report,
            ..
        } = app.until(|e| matches!(e, Event::Synced { .. } | Event::SyncFailed { .. }))
        else {
            panic!("confirmed root sync failed");
        };
        assert_eq!(answered, request);
        assert_eq!(
            synced, path,
            "the pane uses this path to refresh its listing"
        );
        if request == 2 {
            assert_eq!(
                report,
                Report {
                    files: 2,
                    dirs: 1,
                    bytes: 7,
                    refused: 0
                }
            );
            fs::write(local.join("first.txt"), b"XYZ").unwrap();
        } else {
            assert_eq!(
                report,
                Report {
                    refused: 2,
                    ..Default::default()
                }
            );
        }
    }
    assert_eq!(
        server.line("tree-dump"),
        r#"[{"path":"/uploaded/leaf.txt","hex":"64656667"}]"#
    );
    assert_eq!(server.line("stage-list"), "0");
    app.send(Command::OpenText {
        pane: 1,
        doc: 1,
        path: "/first.txt".into(),
    });
    assert!(
        matches!(app.until(|e| matches!(e, Event::Editor { doc: 1, .. })), Event::Editor { reply: EditorReply::Opened { text, .. }, .. } if text.expose() == "abc")
    );
}

#[cfg(windows)]
#[test]
fn sync_root_replaced_after_comparison_never_writes_or_lists_the_other_folder() {
    use std::fs;
    let tmp = tempfile::tempdir().unwrap();
    let (mut server, app) = comparison_session(tmp.path());
    let local = tmp.path().join("listed");
    let other = tmp.path().join("other");
    for (dir, data) in [(&local, b"first"), (&other, b"other")] {
        fs::create_dir(dir).unwrap();
        fs::write(dir.join("extra.txt"), data).unwrap();
    }
    let compare = |request| {
        app.send(Command::CompareDirs {
            pane: 1,
            request,
            path: "/mode".into(),
            local: local.join(""),
        });
        app.until(|e| matches!(e, Event::Compared { .. } | Event::CompareFailed { .. }))
    };
    assert!(
        matches!(compare(1), Event::Compared { request: 1, lines, .. } if lines.iter().any(|row| row.name == "extra.txt" && row.verdict == ptsr_model::compare::Verdict::OnlyLocal))
    );
    fs::rename(&local, tmp.path().join("original")).unwrap();
    assert!(
        std::process::Command::new("cmd.exe")
            .current_dir(tmp.path())
            .args(["/d", "/c", "mklink", "/j", "listed", "other"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(fs::read(local.join("extra.txt")).unwrap(), b"other");
    let before = server.status();
    app.send(Command::SyncLocal {
        pane: 1,
        request: 2,
        path: "/mode".into(),
        local: local.join(""),
        names: vec!["extra.txt".into()],
    });
    let reply = app.until(|e| matches!(e, Event::Synced { .. } | Event::SyncFailed { .. }));
    let repeated = compare(3);
    assert_eq!(server.line("save-stats"), "0 0 0 0 0 0");
    assert_eq!(server.status()["files"], before["files"]);
    assert!(matches!(
        reply,
        Event::SyncFailed {
            pane: 1,
            request: 2,
            ..
        }
    ));
    assert!(matches!(
        repeated,
        Event::CompareFailed {
            pane: 1,
            request: 3,
            ..
        }
    ));
}

/// Plan item 6.3 (comparison, controller level): one read-only comparison
/// reaches the pane with the verdict each name deserves, and the peer sees no
/// write at all — no staging file, no rename, no setstat, no removal.
#[cfg(windows)]
#[test]
fn sftp_compare_reports_each_verdict_and_never_writes() {
    use ptsr_model::compare::Verdict;
    let temp = tempfile::tempdir().unwrap();
    let (mut server, app) = comparison_session(temp.path());

    // A synthetic local folder whose names meet the fixture's `/mode` listing
    // in exactly the ways the comparison has to tell apart.
    let local = temp.path().join("local");
    std::fs::create_dir_all(local.join("keep.txt")).unwrap();
    std::fs::write(local.join("report.txt"), b"nine-byte").unwrap();
    std::fs::write(local.join("sub"), b"x").unwrap();
    std::fs::write(local.join("SCRIPT.SH"), b"eightbyt").unwrap();
    std::fs::write(local.join("extra.txt"), b"new").unwrap();

    let before = server.status();
    app.send(Command::CompareDirs {
        pane: 1,
        request: 1,
        path: "/mode".into(),
        local: local.clone(),
    });
    let Event::Compared {
        pane,
        request,
        path,
        local: shown_local,
        lines,
        skipped,
    } = app.until(|e| matches!(e, Event::Compared { .. } | Event::CompareFailed { .. }))
    else {
        unreachable!()
    };
    assert_eq!((pane, request, path.as_str()), (1, 1, "/mode"));
    assert_eq!(
        shown_local,
        local.to_string_lossy(),
        "the pane is told which local folder was read"
    );
    let verdict = |name: &str| {
        lines
            .iter()
            .find(|l| l.name == name)
            .map(|l| l.verdict)
            .unwrap_or_else(|| panic!("{name} missing from {lines:?}"))
    };
    assert_eq!(verdict("extra.txt"), Verdict::OnlyLocal);
    assert_eq!(verdict("report.txt"), Verdict::SizeDiffers);
    assert_eq!(verdict("keep.txt"), Verdict::KindDiffers);
    assert_eq!(verdict("sub"), Verdict::KindDiffers);
    assert_eq!(verdict("SCRIPT.SH"), Verdict::CaseAlias);
    assert_eq!(verdict("lying.txt"), Verdict::OnlyRemote);
    assert_eq!(verdict("unknown"), Verdict::OnlyRemote);
    assert!(
        !lines.iter().any(|l| l.name == "link"),
        "a symlink is counted, never compared: {lines:?}"
    );
    assert_eq!(skipped, 1, "only the remote symlink is skipped");
    // report.txt, keep.txt, sub and SCRIPT.SH: the rows a sync must refuse.
    assert_eq!(lines.iter().filter(|l| l.verdict.is_conflict()).count(), 4);
    // The lane answers in folded-name order, independent of the order the file
    // systems returned; the window re-sorts by verdict rank on receipt.
    let keys: Vec<String> = lines.iter().map(|l| l.name.to_lowercase()).collect();
    let mut sorted = keys.clone();
    sorted.sort();
    assert_eq!(keys, sorted, "rows are not in name order: {keys:?}");

    // Skipping a remote link must not make its name free for an upload.
    for (request, name) in [(3, "link"), (4, "LINK"), (5, "lınk")] {
        let folder = temp.path().join(format!("collision-{request}"));
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join(name), b"new").unwrap();
        std::fs::write(folder.join("free"), b"ok").unwrap();
        app.send(Command::CompareDirs {
            pane: 1,
            request,
            path: "/mode".into(),
            local: folder,
        });
        let Event::Compared {
            request: reply,
            lines,
            skipped,
            ..
        } = app.until(|e| matches!(e, Event::Compared { .. } | Event::CompareFailed { .. }))
        else {
            panic!("a skipped link should not prevent comparison")
        };
        assert_eq!((reply, skipped), (request, 1));
        let row = lines.iter().find(|line| line.name == name).unwrap();
        assert_eq!(row.verdict, Verdict::Unverifiable, "{name}");
        assert_eq!((row.local_size, row.remote_size), (Some(3), None));
        let offered: Vec<_> = lines
            .iter()
            .filter(|line| line.verdict == Verdict::OnlyLocal)
            .map(|line| line.name.as_str())
            .collect();
        assert_eq!(offered, ["free"]);
    }

    // Read-only on both sides: the peer saw no write-open, no staging file, no
    // rename, no setstat and no removal, and the remote listing is unchanged.
    assert_eq!(
        server.line("save-stats"),
        "0 0 0 0 0 0",
        "no write happened"
    );
    let after = server.status();
    assert_eq!(before["files"], after["files"], "remote names changed");
    assert_eq!(before["removeRequests"], after["removeRequests"]);
    assert_eq!(before["deletes"], after["deletes"]);
    assert_eq!(
        std::fs::read(local.join("report.txt")).unwrap(),
        b"nine-byte",
        "the local folder is untouched too"
    );

    // A path that is not a folder is refused instead of being read as a list.
    app.send(Command::CompareDirs {
        pane: 1,
        request: 2,
        path: "/mode".into(),
        local: local.join("report.txt"),
    });
    let Event::CompareFailed { pane, request, .. } =
        app.until(|e| matches!(e, Event::CompareFailed { .. }))
    else {
        unreachable!()
    };
    assert_eq!((pane, request), (1, 2));
    assert_eq!(server.line("save-stats"), "0 0 0 0 0 0");
}

/// Plan item 6.3 (synchronisation, controller level): the confirmed names are
/// the only thing that may be written. The server folder is listed again right
/// before the first byte, so a name it gained after the comparison is refused
/// instead of replaced; a name that is not one portable name, a name that is
/// gone locally and a repeated name are refused with their own reason; the
/// bytes that do arrive are the local bytes, and nothing on the server is
/// deleted, replaced or left half-published.
#[cfg(windows)]
#[test]
fn sftp_sync_sends_only_confirmed_names_and_names_every_refusal() {
    use ptsr_model::sync::{Refusal, Report};
    let temp = tempfile::tempdir().unwrap();
    let mut server = peer::Peer::new_flags(None, &["--mode-fixture", "--text-editor"]);
    let port = server.port;
    let app = App::new(&temp.path().join("vault"));
    app.snapshot();
    app.send(Command::CreateAccount {
        name: "qa sync".into(),
        username: "synthetic".into(),
        password: SecretText::new("fixture-only".into()),
    });
    let acc = app.snapshot().accounts.remove(0).id;
    app.send(Command::SaveProfile {
        draft: draft(Protocol::Ssh, port),
        password: PasswordChange::FromAccount(acc),
    });
    let id = app.snapshot().profiles.remove(0).id;
    open_ssh(&app, 1, &id);
    let Event::Trust { fingerprint, .. } = app.until(|e| matches!(e, Event::Trust { pane: 1, .. }))
    else {
        unreachable!()
    };
    app.send(Command::AnswerTrust {
        pane: 1,
        fingerprint,
        accept: true,
    });
    no_question_connected(&app, 1);

    // A synthetic local folder whose names meet the fixture's `/mode` listing in
    // exactly the ways a confirmation has to tell apart: one new file, one new
    // folder, one name the server already has, one name that is a path, one
    // name that is gone, one name confirmed twice.
    let local = temp.path().join("local");
    std::fs::create_dir_all(local.join("tree")).unwrap();
    std::fs::write(local.join("note.txt"), b"sync-bytes").unwrap();
    std::fs::write(local.join("tree").join("inner.txt"), b"inner\n").unwrap();

    let before = server.status();
    app.send(Command::SyncLocal {
        pane: 1,
        request: 7,
        path: "/mode".into(),
        local: local.clone(),
        names: vec![
            "note.txt".into(),
            "tree".into(),
            "keep.txt".into(),
            "../escape".into(),
            "absent.txt".into(),
            "note.txt".into(),
        ],
    });
    let answer = app.until(|e| matches!(e, Event::Synced { .. } | Event::SyncFailed { .. }));
    if let Event::SyncFailed { message, .. } = &answer {
        panic!("the confirmed sync failed: {message}")
    }
    let Event::Synced {
        pane,
        request,
        path,
        report,
        refused,
    } = answer
    else {
        unreachable!()
    };
    assert_eq!((pane, request, path.as_str()), (1, 7, "/mode"));
    assert_eq!(
        report,
        Report {
            files: 2,
            dirs: 1,
            bytes: 16,
            refused: 4
        },
        "only what the server confirmed may be counted"
    );
    assert_eq!(refused.len(), 4, "{refused:?}");
    for want in [
        ("keep.txt".to_string(), Refusal::AppearedRemotely),
        ("../escape".to_string(), Refusal::UnsafeName),
        ("absent.txt".to_string(), Refusal::MissingLocal),
        ("note.txt".to_string(), Refusal::Duplicate),
    ] {
        assert!(
            refused.contains(&want),
            "{want:?} is missing from {refused:?}"
        );
    }

    // The bytes that arrived are the local bytes, read back over the same
    // channel: a name in a listing is not a copy.
    app.send(Command::OpenText {
        pane: 1,
        doc: 21,
        path: "/mode/note.txt".into(),
    });
    let Event::Editor {
        reply: EditorReply::Opened { text, .. },
        ..
    } = app.until(|e| matches!(e, Event::Editor { doc: 21, .. }))
    else {
        panic!("the uploaded file did not open")
    };
    assert_eq!(text.expose(), "sync-bytes");
    app.send(Command::OpenText {
        pane: 1,
        doc: 22,
        path: "/mode/tree/inner.txt".into(),
    });
    let Event::Editor {
        reply: EditorReply::Opened { text, .. },
        ..
    } = app.until(|e| matches!(e, Event::Editor { doc: 22, .. }))
    else {
        panic!("the uploaded folder did not carry its file")
    };
    assert_eq!(text.expose(), "inner\n");

    // The entry the server already had is untouched and nothing was deleted.
    app.send(Command::OpenText {
        pane: 1,
        doc: 23,
        path: "/mode/report.txt".into(),
    });
    let Event::Editor {
        reply: EditorReply::Opened { text, .. },
        ..
    } = app.until(|e| matches!(e, Event::Editor { doc: 23, .. }))
    else {
        panic!("the neighbour file did not open")
    };
    assert_eq!(text.expose(), "report\n", "a refused name was overwritten");
    let after = server.status();
    assert_eq!(before["deletes"], after["deletes"], "a sync deleted a file");
    assert_eq!(
        before["removeRequests"], after["removeRequests"],
        "a sync asked the server to remove something"
    );

    // Confirming the same name again is refused: the non-clobber rule holds on
    // the second run as well, not only in the planner.
    app.send(Command::SyncLocal {
        pane: 1,
        request: 8,
        path: "/mode".into(),
        local: local.clone(),
        names: vec!["note.txt".into()],
    });
    let Event::Synced {
        report: again,
        refused: again_refused,
        ..
    } = app.until(|e| matches!(e, Event::Synced { .. } | Event::SyncFailed { .. }))
    else {
        unreachable!()
    };
    assert_eq!(again.files, 0, "an existing entry was published over");
    assert_eq!(
        again_refused,
        vec![("note.txt".to_string(), Refusal::AppearedRemotely)]
    );

    // The peer is case-sensitive. Even when both spellings are confirmed in
    // one request it must not receive a second publication under an alias.
    std::fs::write(local.join("Pair.txt"), b"one").unwrap();
    if !local.join("pair.txt").exists() {
        std::fs::write(local.join("pair.txt"), b"two").unwrap();
    }
    app.send(Command::SyncLocal {
        pane: 1,
        request: 10,
        path: "/mode".into(),
        local: local.clone(),
        names: vec!["pair.txt".into(), "Pair.txt".into()],
    });
    let Event::Synced {
        request: 10,
        report,
        refused,
        ..
    } = app.until(|e| matches!(e, Event::Synced { .. } | Event::SyncFailed { .. }))
    else {
        panic!("case alias interrupted the entire sync")
    };
    let status = server.status();
    let files = status["files"].as_array().unwrap();
    assert!(files.iter().any(|f| f == "/mode/Pair.txt"));
    assert!(!files.iter().any(|f| f == "/mode/pair.txt"));
    assert_eq!((report.files, report.bytes, report.refused), (1, 3, 1));
    assert_eq!(refused, [("pair.txt".into(), Refusal::Duplicate)]);

    // Between preview and confirmation another writer adds a Cyrillic alias.
    // The fresh listing must block only that destination, even on this peer.
    let preview = temp.path().join("preview");
    std::fs::create_dir(&preview).unwrap();
    std::fs::write(preview.join("Тест.txt"), b"blocked").unwrap();
    std::fs::write(preview.join("other.txt"), b"ok").unwrap();
    app.send(Command::CompareDirs {
        pane: 1,
        request: 11,
        path: "/mode".into(),
        local: preview.clone(),
    });
    let Event::Compared { lines, .. } =
        app.until(|e| matches!(e, Event::Compared { .. } | Event::CompareFailed { .. }))
    else {
        panic!("initial preview failed")
    };
    let names: Vec<_> = lines
        .into_iter()
        .filter(|l| l.verdict == ptsr_model::compare::Verdict::OnlyLocal)
        .map(|l| l.name)
        .collect();
    assert_eq!(names, ["other.txt", "Тест.txt"]);
    std::fs::write(local.join("тест.txt"), b"existing").unwrap();
    app.send(Command::SyncLocal {
        pane: 1,
        request: 12,
        path: "/mode".into(),
        local: local.clone(),
        names: vec!["тест.txt".into()],
    });
    let Event::Synced { report, .. } =
        app.until(|e| matches!(e, Event::Synced { .. } | Event::SyncFailed { .. }))
    else {
        panic!("could not stage the new remote entry")
    };
    assert_eq!((report.files, report.bytes), (1, 8));
    app.send(Command::SyncLocal {
        pane: 1,
        request: 13,
        path: "/mode".into(),
        local: preview,
        names,
    });
    let Event::Synced {
        request: 13,
        report,
        refused,
        ..
    } = app.until(|e| matches!(e, Event::Synced { .. } | Event::SyncFailed { .. }))
    else {
        panic!("refresh interrupted the entire sync")
    };
    let status = server.status();
    let files = status["files"].as_array().unwrap();
    assert!(files.iter().any(|f| f == "/mode/тест.txt"));
    assert!(files.iter().any(|f| f == "/mode/other.txt"));
    assert!(!files.iter().any(|f| f == "/mode/Тест.txt"));
    assert_eq!((report.files, report.bytes, report.refused), (1, 2, 1));
    assert_eq!(refused, [("Тест.txt".into(), Refusal::AppearedRemotely)]);

    // A destination that is not a folder fails as a whole and writes nothing.
    app.send(Command::SyncLocal {
        pane: 1,
        request: 9,
        path: "/mode/report.txt".into(),
        local,
        names: vec!["note.txt".into()],
    });
    let Event::SyncFailed { request, .. } = app.until(|e| matches!(e, Event::SyncFailed { .. }))
    else {
        unreachable!()
    };
    assert_eq!(request, 9);
}

/// Starts a loopback word service: it answers with bytes the client never sent.
fn socks_word_service() -> (u16, String) {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .subsec_nanos();
    let answer = format!(
        "controller-answer:{:08x}{:08x}\n",
        std::process::id(),
        nanos
    );
    let reply = answer.clone();
    std::thread::spawn(move || {
        for mut socket in listener.incoming().flatten() {
            let _ = std::io::Write::write_all(&mut socket, reply.as_bytes());
        }
    });
    (port, answer)
}

#[test]
fn metrics_live_unavailable_retry_and_timeout_on_one_channel() {
    use ptsr_model::MetricsState;
    let mut server = peer::Peer::new_flags(None, &["--metrics"]);
    let port = server.port;
    let temp = tempfile::tempdir().unwrap();
    let app = App::new(&temp.path().join("vault"));
    app.snapshot();
    app.send(Command::CreateAccount {
        name: "qa socks".into(),
        username: "synthetic".into(),
        password: SecretText::new("fixture-only".into()),
    });
    let acc = app.snapshot().accounts.remove(0).id;
    app.send(Command::SaveProfile {
        draft: draft(Protocol::Ssh, port),
        password: PasswordChange::FromAccount(acc),
    });
    let id = app.snapshot().profiles.remove(0).id;
    open_ssh(&app, 1, &id);
    let Event::Trust { fingerprint, .. } = app.until(|e| matches!(e, Event::Trust { pane: 1, .. }))
    else {
        unreachable!()
    };
    app.send(Command::AnswerTrust {
        pane: 1,
        fingerprint,
        accept: true,
    });
    no_question_connected(&app, 1);

    let watch = || {
        app.send(Command::WatchMetrics {
            pane: 1,
            enable: true,
        })
    };
    let _ = server.line("metric-missing");
    watch();
    app.until(|e| {
        matches!(
            e,
            Event::Metrics {
                pane: 1,
                state: MetricsState::Unavailable
            }
        )
    });
    let _ = server.line("metric-live");
    watch();
    let Event::Metrics {
        state: MetricsState::Live(sample),
        ..
    } = app.until(
        |e| matches!(e,Event::Metrics{pane:1,state:MetricsState::Live(s)} if s.cpu==Some(25)),
    )
    else {
        unreachable!()
    };
    assert_eq!(sample.disk.unwrap().pct, 67);
    assert_eq!(sample.uptime, Some(93784));
    assert_eq!(sample.info.cpus, Some(4));
    app.send(Command::WatchMetrics {
        pane: 1,
        enable: false,
    });
    app.send(Command::ListDir {
        pane: 1,
        request: 501,
        path: "/".into(),
    });
    app.until(|e| matches!(e, Event::Directory { request: 501, .. }));
    let _ = server.line("metric-delay");
    watch();
    app.until(|e| {
        matches!(
            e,
            Event::Metrics {
                pane: 1,
                state: MetricsState::Timeout
            }
        )
    });
    app.send(Command::ListDir {
        pane: 1,
        request: 502,
        path: "/".into(),
    });
    app.until(|e| matches!(e, Event::Directory { request: 502, .. }));
    let st = server.status();
    assert_eq!(st["auth"].as_array().unwrap().len(), 1);
    assert_eq!(
        st["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["kind"] == "sftp")
            .count(),
        1
    );
}
#[test]
fn socks5_proxy_binds_to_the_pane_session_and_stops_with_it() {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    let (service, expected) = socks_word_service();
    let mut server = peer::Peer::new_flags(None, &["--socks", &service.to_string()]);
    let port = server.port;
    let temp = tempfile::tempdir().unwrap();
    let app = App::new(&temp.path().join("vault"));
    app.snapshot();
    app.send(Command::CreateAccount {
        name: "qa socks".into(),
        username: "synthetic".into(),
        password: SecretText::new("fixture-only".into()),
    });
    let acc = app.snapshot().accounts.remove(0).id;
    app.send(Command::SaveProfile {
        draft: draft(Protocol::Ssh, port),
        password: PasswordChange::FromAccount(acc),
    });
    let id = app.snapshot().profiles.remove(0).id;
    open_ssh(&app, 1, &id);
    let Event::Trust { fingerprint, .. } = app.until(|e| matches!(e, Event::Trust { pane: 1, .. }))
    else {
        unreachable!()
    };
    app.send(Command::AnswerTrust {
        pane: 1,
        fingerprint,
        accept: true,
    });
    no_question_connected(&app, 1);

    // The proxy exists only once asked for, on the pane's own session.
    app.send(Command::SocksTunnel {
        pane: 1,
        enable: true,
    });
    let Event::SocksStatus {
        pane,
        port: Some(proxy),
    } = app.until(|e| {
        matches!(
            e,
            Event::SocksStatus {
                pane: 1,
                port: Some(_)
            }
        )
    })
    else {
        unreachable!()
    };
    assert_eq!(pane, 1);

    // CONNECT by name: the name reaches the peer unresolved and the answer is
    // returned byte for byte through the proxy.
    let mut client = TcpStream::connect(("127.0.0.1", proxy)).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(6)))
        .unwrap();
    client.write_all(&[5, 1, 0]).unwrap();
    let mut method = [0u8; 2];
    client.read_exact(&mut method).unwrap();
    assert_eq!(method, [5, 0]);
    let name = b"echo.ptsr.invalid";
    let mut frame = vec![5u8, 1, 0, 3, name.len() as u8];
    frame.extend_from_slice(name);
    frame.extend_from_slice(&service.to_be_bytes());
    client.write_all(&frame).unwrap();
    let mut reply = [0u8; 10];
    client.read_exact(&mut reply).unwrap();
    assert_eq!(
        (reply[0], reply[1]),
        (5, 0),
        "CONNECT was refused: {reply:02x?}"
    );
    let mut got = Vec::new();
    client.read_to_end(&mut got).unwrap();
    assert_eq!(String::from_utf8(got).unwrap(), expected);
    drop(client);

    // Asking twice does not open a second listener.
    app.send(Command::SocksTunnel {
        pane: 1,
        enable: true,
    });
    let Event::Transfer { pane: 1, message } =
        app.until(|e| matches!(e, Event::Transfer { pane: 1, .. }))
    else {
        unreachable!()
    };
    assert!(
        message.contains("уже") || message.contains("already"),
        "{message}"
    );

    // Stop closes the listener; a new local connection is refused.
    app.send(Command::SocksTunnel {
        pane: 1,
        enable: false,
    });
    assert!(matches!(
        app.until(|e| matches!(
            e,
            Event::SocksStatus {
                pane: 1,
                port: None
            }
        )),
        Event::SocksStatus { port: None, .. }
    ));
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        match TcpStream::connect(("127.0.0.1", proxy)) {
            Err(_) => break,
            Ok(s) => drop(s),
        }
        assert!(
            Instant::now() < deadline,
            "proxy port {proxy} still listens"
        );
        std::thread::sleep(Duration::from_millis(40));
    }

    // A proxy started again dies with its own pane, without touching the peer.
    app.send(Command::SocksTunnel {
        pane: 1,
        enable: true,
    });
    let Event::SocksStatus {
        port: Some(second), ..
    } = app.until(|e| {
        matches!(
            e,
            Event::SocksStatus {
                pane: 1,
                port: Some(_)
            }
        )
    })
    else {
        unreachable!()
    };
    assert_ne!(second, 0);
    app.send(Command::Close(1));
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        match TcpStream::connect(("127.0.0.1", second)) {
            Err(_) => break,
            Ok(s) => drop(s),
        }
        assert!(
            Instant::now() < deadline,
            "proxy port {second} outlived its pane"
        );
        std::thread::sleep(Duration::from_millis(40));
    }
    let report = server.status();
    assert!(
        report.to_string().contains("echo.ptsr.invalid"),
        "the unresolved name never reached the peer: {report}"
    );
    assert_eq!(
        report.to_string().matches("socks-forward").count(),
        1,
        "{report}"
    );
}

/// Awaits one transfer row in a given state and returns its id. Only
/// `TransferUpdate` puts a row on a pane, so the queue tests never guess ids.
#[cfg(windows)]
#[test]
fn sftp_meter_pauses_in_flight_and_reports_final_bytes_before_done() {
    let temp = tempfile::tempdir().unwrap();
    let vault = temp.path().join("vault");
    let mut server = peer::Peer::new(None);
    let port = server.port;
    let app = App::new(&vault);
    app.snapshot();
    app.send(Command::CreateAccount {
        name: "qa byte counts".into(),
        username: "synthetic".into(),
        password: SecretText::new("fixture-only".into()),
    });
    let account = app.snapshot().accounts.remove(0).id;
    app.send(Command::SaveProfile {
        draft: draft(Protocol::Ssh, port),
        password: PasswordChange::FromAccount(account),
    });
    let profile = app.snapshot().profiles.remove(0).id;
    open_ssh(&app, 1, &profile);
    let Event::Trust { fingerprint, .. } = app.until(|e| matches!(e, Event::Trust { pane: 1, .. }))
    else {
        unreachable!()
    };
    app.send(Command::AnswerTrust {
        pane: 1,
        fingerprint,
        accept: true,
    });
    no_question_connected(&app, 1);
    const TOTAL: u64 = 1_048_593;
    assert_eq!(server.line("meter-start"), "ready");
    let target = temp.path().join("received.bin");
    app.send(Command::Download {
        pane: 1,
        dir: "/nested".into(),
        name: "meter.bin".into(),
        local: target.clone(),
    });
    let id = transfer_row(&app, 1, "meter.bin", TransferState::Running);
    let mut previous = None;
    let mut saw_speed = false;
    let mut samples = 0;
    let mut final_samples = 0;
    let mut check = |ev: &Event| {
        if let Event::TransferProgress {
            pane,
            transfer,
            done,
            total,
            per_second,
            eta_secs,
        } = ev
        {
            assert_eq!((*pane, *transfer, *total), (1, id, TOTAL));
            assert!(*done <= TOTAL && previous.is_none_or(|old| *done >= old));
            if *per_second > 0 && *done < TOTAL && eta_secs.is_some_and(|s| s > 0) {
                saw_speed = true;
            }
            if *done == TOTAL {
                assert_eq!(*eta_secs, None);
                final_samples += 1;
            }
            previous = Some(*done);
            samples += 1;
        }
    };
    for (round, expected) in [(0, "2 true"), (1, "33 true")] {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let state = server.line("meter-state");
            if state == expected {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "expected held read {expected}, got {state}"
            );
            std::thread::sleep(Duration::from_millis(8));
        }
        app.send(Command::PauseTransfer {
            pane: 1,
            transfer: id,
            paused: true,
        });
        loop {
            let ev = app.event();
            check(&ev);
            if let Event::TransferUpdate {
                transfer, state, ..
            } = ev
            {
                assert_eq!((transfer, state), (id, TransferState::Paused));
                break;
            }
        }
        assert_eq!(server.line("meter-release"), "released");
        // The outstanding chunk may complete, but there must be no new
        // READ request, not even for EOF, while the gate is paused.
        std::thread::sleep(Duration::from_millis(260));
        assert_eq!(
            server.line("meter-state"),
            if round == 0 { "2 false" } else { "33 false" }
        );
        assert!(!target.exists());
        app.send(Command::PauseTransfer {
            pane: 1,
            transfer: id,
            paused: false,
        });
        loop {
            let ev = app.event();
            assert!(
                !matches!(ev, Event::TransferProgress { .. }),
                "sample while paused"
            );
            if let Event::TransferUpdate {
                transfer, state, ..
            } = ev
            {
                assert_eq!((transfer, state), (id, TransferState::Running));
                break;
            }
        }
    }
    loop {
        let ev = app.event();
        check(&ev);
        if let Event::TransferUpdate {
            transfer, state, ..
        } = ev
        {
            assert_eq!((transfer, state), (id, TransferState::Done));
            break;
        }
    }
    assert_eq!(previous, Some(TOTAL), "last observation lost before Done");
    assert_eq!(final_samples, 1, "final sample must be unique");
    assert!(saw_speed && samples >= 3, "no usable rate and ETA");
    let data = std::fs::read(&target).unwrap();
    assert_eq!(data.len() as u64, TOTAL);
    assert!(
        data.iter()
            .enumerate()
            .all(|(i, b)| *b == ((i * 37 + 11) % 251) as u8)
    );
    let empty = temp.path().join("empty-result");
    app.send(Command::Download {
        pane: 1,
        dir: "/nested".into(),
        name: "meter-zero.bin".into(),
        local: empty.clone(),
    });
    let mut zero = false;
    loop {
        match app.event() {
            Event::TransferProgress {
                transfer,
                done,
                total,
                eta_secs,
                ..
            } => {
                assert_ne!(transfer, id, "late event after Done");
                assert_eq!((done, total, eta_secs), (0, 0, None));
                zero = true;
            }
            Event::TransferUpdate {
                state: TransferState::Done,
                ..
            } => break,
            _ => {}
        }
    }
    assert!(
        zero,
        "a real zero-byte file should still get a final byte count"
    );
    assert_eq!(std::fs::metadata(empty).unwrap().len(), 0);
    println!(
        "meter: bytes={TOTAL} samples={samples}, final={final_samples}, speed_eta={saw_speed}, two pauses, empty={zero}"
    );
    app.send(Command::Close(1));
}

#[cfg(windows)]
fn transfer_row(a: &App, pane: u64, name: &str, want: TransferState) -> u64 {
    match a.until(|e| {
        matches!(
            e,
            Event::TransferUpdate { pane: p, name: n, state, .. }
                if *p == pane && n == name && *state == want
        )
    }) {
        Event::TransferUpdate { transfer, .. } => transfer,
        _ => unreachable!(),
    }
}
/// An accepted transfer or a loud failure: a refused slot must not look like a
/// slow test.
#[cfg(windows)]
fn accepted_row(a: &App, pane: u64, name: &str) -> u64 {
    match a.until(|e| {
        matches!(
            e,
            Event::TransferUpdate { pane: p, name: n, state: TransferState::Queued, .. }
                if *p == pane && n == name
        ) || matches!(e, Event::Transfer { pane: p, .. } if *p == pane)
    }) {
        Event::TransferUpdate { transfer, .. } => transfer,
        Event::Transfer { message, .. } => panic!("the pane refused a free slot: {message}"),
        _ => unreachable!(),
    }
}
/// Waits until the peer holds a write, i.e. a transfer is really in flight.
#[cfg(windows)]
fn peer_holds_a_write(server: &mut peer::Peer) {
    let until = Instant::now() + Duration::from_secs(6);
    while server.status()["writePending"] != true {
        assert!(Instant::now() < until, "the peer never held a write");
        std::thread::sleep(Duration::from_millis(10));
    }
}
/// The queue belongs to the user: a cancel of a waiting transfer must reach the
/// queue without a network call and give its slot back, a cancel of the running
/// one must not publish a destination, and a cancel addressed to another pane
/// must not touch this one.
#[cfg(windows)]
#[test]
fn sftp_transfer_cancel_frees_the_slot_and_leaves_the_pane_alive() {
    let temp = tempfile::tempdir().unwrap();
    let vault = temp.path().join("vault");
    let mut server = peer::Peer::new(None);
    let port = server.port;
    let app = App::new(&vault);
    app.snapshot();
    app.send(Command::CreateAccount {
        name: "qa cancel".into(),
        username: "synthetic".into(),
        password: SecretText::new("fixture-only".into()),
    });
    let account = app.snapshot().accounts.remove(0).id;
    app.send(Command::SaveProfile {
        draft: draft(Protocol::Ssh, port),
        password: PasswordChange::FromAccount(account),
    });
    let profile = app.snapshot().profiles.remove(0).id;
    open_ssh(&app, 1, &profile);
    let Event::Trust { fingerprint, .. } = app.until(|e| matches!(e, Event::Trust { pane: 1, .. }))
    else {
        unreachable!()
    };
    app.send(Command::AnswerTrust {
        pane: 1,
        fingerprint,
        accept: true,
    });
    no_question_connected(&app, 1);
    let upload = |name: &str, dir: &str| {
        let path = temp.path().join(name);
        std::fs::write(&path, b"controller cancel").unwrap();
        app.send(Command::Upload {
            pane: 1,
            dir: dir.into(),
            local: path,
        });
    };

    // A) Seven transfers wait behind one the peer holds. Cancelling them must
    // free all seven slots: the limit counts accepted transfers, not queue
    // length, and a queued cancel is not allowed to touch the peer at all.
    upload("held.bin", "/cancel");
    let held = transfer_row(&app, 1, "held.bin", TransferState::Running);
    peer_holds_a_write(&mut server);
    let mut queued = Vec::new();
    for i in 0..7 {
        let name = format!("queued-{i}.bin");
        upload(&name, "/nested");
        let id = accepted_row(&app, 1, &name);
        queued.push((name, id));
    }
    upload("over-limit.bin", "/nested");
    let rejection = app.until(|ev| {
        matches!(ev, Event::Transfer { pane: 1, .. })
            || matches!(ev,Event::TransferUpdate{pane:1,name,..} if name=="over-limit.bin")
    });
    assert!(
        matches!(rejection,Event::Transfer{message,..} if message.contains("заполнена")),
        "a ninth transfer must be rejected before it gets a row"
    );
    let untouched = server.status()["files"].to_string();
    for (name, id) in &queued {
        app.send(Command::CancelTransfer {
            pane: 1,
            transfer: *id,
        });
        assert_eq!(
            transfer_row(&app, 1, name, TransferState::Cancelled),
            *id,
            "{name}"
        );
        let Event::Transfer { pane: 1, message } =
            app.until(|e| matches!(e, Event::Transfer { pane: 1, .. }))
        else {
            unreachable!()
        };
        assert!(message.contains("Отменено до начала"), "{message}");
        assert!(message.contains(name.as_str()), "{message}");
    }
    assert_eq!(
        server.status()["files"].to_string(),
        untouched,
        "a queued cancel touched the peer"
    );
    upload("reuse-1.bin", "/nested");
    let first_free = accepted_row(&app, 1, "reuse-1.bin");
    upload("reuse-2.bin", "/nested");
    let second_free = accepted_row(&app, 1, "reuse-2.bin");
    assert_ne!(first_free, second_free);
    server.request("release");
    app.until(|e| {
        matches!(
            e,
            Event::TransferUpdate { pane: 1, transfer, state: TransferState::Done, .. }
                if *transfer == held
        )
    });

    // B) A cancel of the running transfer aborts it before publication and the
    // pane keeps working while the peer still holds the abandoned write.
    upload("running.bin", "/cancel");
    let running = transfer_row(&app, 1, "running.bin", TransferState::Running);
    peer_holds_a_write(&mut server);
    app.send(Command::CancelTransfer {
        pane: 1,
        transfer: running,
    });
    assert_eq!(
        transfer_row(&app, 1, "running.bin", TransferState::Cancelled),
        running
    );
    let Event::Transfer { pane: 1, message } =
        app.until(|e| matches!(e, Event::Transfer { pane: 1, .. }))
    else {
        unreachable!()
    };
    assert!(message.contains("Отменено"), "{message}");
    let published = server.status()["files"].to_string();
    assert!(
        !published.contains("\"/cancel/running.bin\""),
        "a cancelled transfer was published: {published}"
    );
    // The peer answers the abandoned write: the engine drops that request and
    // its private stage, and the pane keeps serving the next transfer.
    server.request("release");
    upload("after-cancel.bin", "/nested");
    let after = transfer_row(&app, 1, "after-cancel.bin", TransferState::Running);
    app.until(|e| {
        matches!(
            e,
            Event::TransferUpdate { pane: 1, transfer, state: TransferState::Done, .. }
                if *transfer == after
        )
    });
    let leftovers = server.status()["files"].to_string();
    assert!(
        !leftovers.contains("/cancel/.ptsr-"),
        "a cancelled upload left its stage behind: {leftovers}"
    );
    // A cancelled transfer must never finish later: the abandoned request is
    // dropped and the destination stays absent even after the peer answered.
    assert!(
        !leftovers.contains("/cancel/running.bin"),
        "a cancelled transfer finished afterwards: {leftovers}"
    );

    // C) A cancel addressed to pane 2 must not reach pane 1's transfer, even
    // when the id matches: the cancel travels in the pane's own channel.
    open_ssh(&app, 2, &profile);
    no_question_connected(&app, 2);
    upload("foreign.bin", "/cancel");
    let foreign = transfer_row(&app, 1, "foreign.bin", TransferState::Running);
    peer_holds_a_write(&mut server);
    app.send(Command::CancelTransfer {
        pane: 2,
        transfer: foreign,
    });
    std::thread::sleep(Duration::from_millis(150));
    server.request("release");
    app.until(|e| {
        matches!(
            e,
            Event::TransferUpdate { pane: 1, transfer, state: TransferState::Done, .. }
                if *transfer == foreign
        )
    });
    let report = server.status();
    assert!(
        report["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f.as_str() == Some("/cancel/foreign.bin")),
        "the foreign cancel stopped the transfer: {report}"
    );
    // Pause before a held WRITE reply. The peer signals CLOSE on the staging
    // handle, so the checks below happen after the original write, not after
    // an arbitrary sleep. Exercise both ways of leaving Paused.
    for (name, resume) in [("paused-ok.bin", true), ("paused-stop.bin", false)] {
        let count = server.status()["cancelStageCloses"].as_u64().unwrap();
        upload(name, "/cancel");
        let id = transfer_row(&app, 1, name, TransferState::Running);
        peer_holds_a_write(&mut server);
        app.send(Command::PauseTransfer {
            pane: 1,
            transfer: id,
            paused: true,
        });
        assert_eq!(transfer_row(&app, 1, name, TransferState::Paused), id);
        server.request("release");
        let deadline = Instant::now() + Duration::from_secs(5);
        while server.status()["cancelStageCloses"].as_u64().unwrap() == count {
            assert!(
                Instant::now() < deadline,
                "expected the stage handle to be closed"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let full_name = format!("/cancel/{name}");
        assert!(!server.status()["files"].to_string().contains(&full_name));
        if resume {
            app.send(Command::PauseTransfer {
                pane: 1,
                transfer: id,
                paused: false,
            });
            assert_eq!(transfer_row(&app, 1, name, TransferState::Running), id);
            assert_eq!(transfer_row(&app, 1, name, TransferState::Done), id);
        } else {
            app.send(Command::CancelTransfer {
                pane: 1,
                transfer: id,
            });
            assert_eq!(transfer_row(&app, 1, name, TransferState::Cancelled), id);
        }
        assert_eq!(
            server.status()["files"].to_string().contains(&full_name),
            resume
        );
    }
    // D) The peer has already published the file but deliberately withholds
    // its RENAME reply. A late cancel cannot misreport it as cancelled.
    upload("held-rename.bin", "/nested");
    let publishing = transfer_row(&app, 1, "held-rename.bin", TransferState::Running);
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        let current = server.status();
        if current["renamePending"] == true {
            assert!(
                current["files"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|f| f.as_str() == Some("/nested/held-rename.bin"))
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "expected the peer to hold the RENAME reply"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    app.send(Command::CancelTransfer {
        pane: 1,
        transfer: publishing,
    });
    // A queued request and its cancellation form an ordered barrier, not a sleep.
    upload("barrier.bin", "/nested");
    let barrier=match app.until(|ev|{
        assert!(!matches!(ev,Event::TransferUpdate{pane:1,transfer,state,..} if *transfer==publishing && !state.active()),"publication was reported as cancelled while the server held its acknowledgement");
        matches!(ev,Event::TransferUpdate{pane:1,name,state:TransferState::Queued,..}if name=="barrier.bin")
    }){Event::TransferUpdate{transfer,..}=>transfer,_=>unreachable!()};
    app.send(Command::CancelTransfer {
        pane: 1,
        transfer: barrier,
    });
    app.until(|ev|{
        assert!(!matches!(ev,Event::TransferUpdate{pane:1,transfer,state,..} if *transfer==publishing && !state.active()),"cancel won after publication");
        matches!(ev,Event::TransferUpdate{pane:1,transfer,state:TransferState::Cancelled,..} if *transfer==barrier)
    });
    server.request("release-rename");
    let terminal=app.until(|ev|matches!(ev,Event::TransferUpdate{pane:1,transfer,state,..}if *transfer==publishing&&!state.active()));
    assert!(matches!(
        terminal,
        Event::TransferUpdate {
            state: TransferState::Done,
            ..
        }
    ));
    assert!(!server.status()["files"].to_string().contains("barrier.bin"));
    // Downloads use the same pane queue. A conflict is a final Failed event,
    // not a successful overwrite or a reason to block the next job.
    let dest = temp.path().join("received.bin");
    let download = || {
        app.send(Command::Download {
            pane: 1,
            dir: "/nested".into(),
            name: "seed.bin".into(),
            local: dest.clone(),
        })
    };
    download();
    let first = transfer_row(&app, 1, "seed.bin", TransferState::Queued);
    assert_eq!(
        transfer_row(&app, 1, "seed.bin", TransferState::Running),
        first
    );
    assert_eq!(
        transfer_row(&app, 1, "seed.bin", TransferState::Done),
        first
    );
    assert_eq!(std::fs::read(&dest).unwrap(), [0, 255, 1]);
    std::fs::write(&dest, b"existing").unwrap();
    download();
    let conflict = transfer_row(&app, 1, "seed.bin", TransferState::Failed);
    assert_ne!(conflict, first);
    assert_eq!(std::fs::read(&dest).unwrap(), b"existing");
    app.send(Command::CancelTransfer {
        pane: 1,
        transfer: first,
    });
    std::fs::remove_file(&dest).unwrap();
    download();
    assert_ne!(
        transfer_row(&app, 1, "seed.bin", TransferState::Done),
        conflict
    );
    assert_eq!(std::fs::read(&dest).unwrap(), [0, 255, 1]);
    app.send(Command::Close(2));
    app.send(Command::Close(1));
}

/// The pane is fed real bytes while a file is still arriving: the samples come
/// from the transport in order, never above the announced size, carry a rate,
/// and stop once the row is final. The peer delays every read, so the download
/// lasts long enough for the throttled samples to be observable.
#[cfg(windows)]
#[test]
fn sftp_transfer_reports_monotonic_progress_from_the_transport() {
    const SIZE: u64 = 512 * 1024;
    let temp = tempfile::tempdir().unwrap();
    let vault = temp.path().join("vault");
    let mut server = peer::Peer::new_flags(None, &["--slow-download", "60"]);
    let port = server.port;
    let app = App::new(&vault);
    app.snapshot();
    app.send(Command::CreateAccount {
        name: "qa progress".into(),
        username: "synthetic".into(),
        password: SecretText::new("fixture-only".into()),
    });
    let account = app.snapshot().accounts.remove(0).id;
    app.send(Command::SaveProfile {
        draft: draft(Protocol::Ssh, port),
        password: PasswordChange::FromAccount(account),
    });
    let profile = app.snapshot().profiles.remove(0).id;
    open_ssh(&app, 1, &profile);
    let Event::Trust { fingerprint, .. } = app.until(|e| matches!(e, Event::Trust { pane: 1, .. }))
    else {
        unreachable!()
    };
    app.send(Command::AnswerTrust {
        pane: 1,
        fingerprint,
        accept: true,
    });
    no_question_connected(&app, 1);

    // Seed the peer with a file that needs many chunks.
    let source = temp.path().join("big-source.bin");
    let payload: Vec<u8> = (0..SIZE).map(|i| (i % 251) as u8).collect();
    std::fs::write(&source, &payload).unwrap();
    app.send(Command::Upload {
        pane: 1,
        dir: "/nested".into(),
        local: source,
    });
    let upload_done = transfer_row(&app, 1, "big-source.bin", TransferState::Done);
    assert_eq!(
        server.status()["files"]
            .to_string()
            .matches("/nested/big-source.bin")
            .count(),
        1
    );

    // The download is the slow one: every read is answered after 60 ms.
    let dest = temp.path().join("big-dest.bin");
    app.send(Command::Download {
        pane: 1,
        dir: "/nested".into(),
        name: "big-source.bin".into(),
        local: dest.clone(),
    });
    let download = transfer_row(&app, 1, "big-source.bin", TransferState::Queued);
    assert_ne!(download, upload_done);
    let mut samples: Vec<(u64, u64, u64, Option<u64>)> = Vec::new();
    let mut done_state = None;
    while done_state.is_none() {
        match app.event() {
            Event::TransferProgress {
                pane,
                transfer,
                done,
                total,
                per_second,
                eta_secs,
            } => {
                assert_eq!((pane, transfer), (1, download), "another transfer's sample");
                assert!(done <= total, "{done} of {total}");
                assert_eq!(total, SIZE, "the announced size must be the file size");
                samples.push((done, total, per_second, eta_secs));
            }
            Event::TransferUpdate {
                pane: 1,
                transfer,
                state: TransferState::Done,
                ..
            } if transfer == download => done_state = Some(transfer),
            _ => {}
        }
    }
    assert!(
        samples.len() >= 3,
        "a slow download must report several samples: {samples:?}"
    );
    for pair in samples.windows(2) {
        assert!(
            pair[0].0 < pair[1].0,
            "progress must grow: {pair:?} in {samples:?}"
        );
    }
    // Real intermediate positions, not just the first and the last byte.
    assert!(
        samples.iter().any(|s| s.0 > SIZE / 4 && s.0 < SIZE * 3 / 4),
        "no sample in the middle of the file: {samples:?}"
    );
    assert!(samples[0].0 < SIZE, "the first sample cannot be complete");
    // A rate appears once there are two measurements, and then a time left.
    let rated: Vec<_> = samples.iter().filter(|s| s.2 > 0).collect();
    assert!(!rated.is_empty(), "no sample carried a rate: {samples:?}");
    assert!(
        rated.iter().all(|s| s.0 < s.1 || s.3.is_none()),
        "a complete sample has nothing left to estimate: {samples:?}"
    );
    assert!(
        rated.iter().any(|s| s.0 < s.1 && s.3.is_some()),
        "a known rate with bytes left must carry a time left: {samples:?}"
    );
    // Drain the coalesced watch value before publishing the terminal state.
    assert!(
        samples.last().is_some_and(|s| s.0 == SIZE),
        "the pane stopped updating too early: {samples:?}"
    );
    assert!(
        samples
            .iter()
            .all(|s| s.0 < SIZE || s == samples.last().unwrap()),
        "a complete count may only be the last sample: {samples:?}"
    );
    // Nothing is published after the row became final.
    let quiet = Instant::now() + Duration::from_millis(300);
    while Instant::now() < quiet {
        let left = quiet.saturating_duration_since(Instant::now());
        match app.rx.as_ref().unwrap().recv_timeout(left) {
            Ok(Event::TransferProgress { transfer, .. }) if transfer == download => {
                panic!("progress arrived after the row was final")
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    assert_eq!(std::fs::read(&dest).unwrap(), payload);
    app.send(Command::Close(1));
}

#[cfg(windows)]
#[test]
fn sftp_editor_transcodes_on_save_and_refuses_text_or_size_it_cannot_write() {
    let temp = tempfile::tempdir().unwrap();
    let vault = temp.path().join("vault");
    let mut server = peer::Peer::new_flags(None, &["--text-editor"]);
    let port = server.port;
    let app = App::new(&vault);
    app.snapshot();
    app.send(Command::CreateAccount {
        name: "qa transcode".into(),
        username: "synthetic".into(),
        password: SecretText::new("fixture-only".into()),
    });
    let acc = app.snapshot().accounts.remove(0).id;
    app.send(Command::SaveProfile {
        draft: draft(Protocol::Ssh, port),
        password: PasswordChange::FromAccount(acc),
    });
    let id = app.snapshot().profiles.remove(0).id;
    open_ssh(&app, 1, &id);
    let Event::Trust { fingerprint, .. } = app.until(|e| matches!(e, Event::Trust { pane: 1, .. }))
    else {
        unreachable!()
    };
    app.send(Command::AnswerTrust {
        pane: 1,
        fingerprint,
        accept: true,
    });
    no_question_connected(&app, 1);
    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }
    fn stats(server: &mut peer::Peer) -> Vec<u32> {
        server
            .line("save-stats")
            .split_whitespace()
            .map(|n| n.parse().unwrap())
            .collect()
    }
    // Bytes that are not valid UTF-8 open as windows-1251 text, byte for byte.
    server.request("edit-cp1251");
    app.send(Command::OpenText {
        pane: 1,
        doc: 8,
        path: "/edit.conf".into(),
    });
    let Event::Editor {
        reply: EditorReply::Opened { text, encoding },
        ..
    } = app.until(|e| matches!(e, Event::Editor { doc: 8, .. }))
    else {
        panic!("editor did not open the cp1251 file")
    };
    assert_eq!(text.expose(), "имя=Ж\r\n");
    assert_eq!(encoding, EditorEncoding::Cp1251);
    // Saving with an explicit UTF-8 target publishes exactly the UTF-8 bytes.
    let edited = "имя=Ж\nновое\n";
    app.send(Command::SaveText {
        pane: 1,
        doc: 8,
        text: SecretText::new(edited.into()),
        encoding: EditorEncoding::Utf8,
    });
    let Event::Editor {
        reply: EditorReply::Saved { bytes, .. },
        ..
    } = app.until(|e| {
        matches!(
            e,
            Event::Editor {
                doc: 8,
                reply: EditorReply::Saved { .. },
                ..
            }
        )
    })
    else {
        panic!("no confirmed transcode save")
    };
    assert_eq!(bytes, edited.len() as u64);
    assert_eq!(server.line("edit-hex"), hex(edited.as_bytes()));
    assert_eq!(server.line("stage-list"), "0");
    let info: Vec<String> = server
        .line("edit-info")
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    assert_eq!(info[0], "640", "mode must survive a transcoding save");
    let before = stats(&mut server);
    assert_eq!(before[0], 1, "one rename, no retry");
    // The same text cannot be stored as windows-1251: refuse, keep the file.
    app.send(Command::SaveText {
        pane: 1,
        doc: 8,
        text: SecretText::new("имя=Ж\n😀\n".into()),
        encoding: EditorEncoding::Cp1251,
    });
    let Event::Editor {
        reply: EditorReply::Failed(m),
        ..
    } = app.until(|e| {
        matches!(
            e,
            Event::Editor {
                doc: 8,
                reply: EditorReply::Failed(_),
                ..
            }
        )
    })
    else {
        panic!("an unencodable character was not reported")
    };
    assert!(m.contains("Windows-1251"), "{m}");
    assert!(!m.contains('😀'), "the refusal must not echo the character");
    assert_eq!(server.line("edit-hex"), hex(edited.as_bytes()));
    assert_eq!(
        stats(&mut server),
        before,
        "a refused transcode may not stage or rename anything"
    );
    // Text over the editor limit is refused before any byte reaches the server.
    let big = "я".repeat(300 * 1024);
    app.send(Command::SaveText {
        pane: 1,
        doc: 8,
        text: SecretText::new(big),
        encoding: EditorEncoding::Cp1251,
    });
    let Event::Editor {
        reply: EditorReply::Failed(m),
        ..
    } = app.until(|e| {
        matches!(
            e,
            Event::Editor {
                doc: 8,
                reply: EditorReply::Failed(_),
                ..
            }
        )
    })
    else {
        panic!("an oversized save was not refused")
    };
    assert!(m.contains("лимита редактора"), "{m}");
    assert_eq!(server.line("edit-hex"), hex(edited.as_bytes()));
    assert_eq!(stats(&mut server), before);
    assert_eq!(server.line("stage-list"), "0");
    app.send(Command::Close(1));
}

#[cfg(windows)]
#[test]
fn sftp_editor_refuses_an_oversized_file_before_reading_any_byte() {
    let temp = tempfile::tempdir().unwrap();
    let vault = temp.path().join("vault");
    let mut server = peer::Peer::new_flags(None, &["--text-editor"]);
    let port = server.port;
    let app = App::new(&vault);
    app.snapshot();
    app.send(Command::CreateAccount {
        name: "qa editor limit".into(),
        username: "synthetic".into(),
        password: SecretText::new("fixture-only".into()),
    });
    let acc = app.snapshot().accounts.remove(0).id;
    app.send(Command::SaveProfile {
        draft: draft(Protocol::Ssh, port),
        password: PasswordChange::FromAccount(acc),
    });
    let id = app.snapshot().profiles.remove(0).id;
    open_ssh(&app, 1, &id);
    let Event::Trust { fingerprint, .. } = app.until(|e| matches!(e, Event::Trust { pane: 1, .. }))
    else {
        unreachable!()
    };
    app.send(Command::AnswerTrust {
        pane: 1,
        fingerprint,
        accept: true,
    });
    no_question_connected(&app, 1);
    // 262145 bytes: one byte over the 256 KiB editor limit, and not valid UTF-8
    // either, so only the size can explain the refusal.
    server.request("edit-huge");
    assert_eq!(server.line("huge-len").trim(), "262145");
    app.send(Command::OpenText {
        pane: 1,
        doc: 9,
        path: "/huge.txt".into(),
    });
    let Event::Editor {
        reply: EditorReply::Failed(m),
        ..
    } = app.until(|e| matches!(e, Event::Editor { doc: 9, .. }))
    else {
        panic!("an oversized open was not refused")
    };
    assert!(m.contains("лимита редактора"), "{m}");
    assert!(m.contains("Чтение не начато"), "{m}");
    // No OPEN, no CLOSE, no WRITE was sent: the size came from `stat` only.
    assert_eq!(
        server.line("edit-stats").trim(),
        "0 0 0",
        "a refused open must not reach the server with a file handle"
    );
    assert_eq!(server.line("stage-list"), "0");
    assert_eq!(
        server.line("huge-len").trim(),
        "262145",
        "the server file must be untouched"
    );
    // The same channel still works: the refusal did not wedge the pane.
    app.send(Command::OpenText {
        pane: 1,
        doc: 10,
        path: "/edit.conf".into(),
    });
    let Event::Editor {
        reply: EditorReply::Opened { text, .. },
        ..
    } = app.until(|e| matches!(e, Event::Editor { doc: 10, .. }))
    else {
        panic!("the pane was wedged after a refused open")
    };
    assert_eq!(text.expose(), "\u{feff}имя=A\r\n");
    // A file of exactly 262144 bytes is still within the limit and must open:
    // the refusal above is a size threshold, not a blanket ban on large files.
    server.request("edit-exact");
    assert_eq!(server.line("exact-len").trim(), "262144");
    app.send(Command::OpenText {
        pane: 1,
        doc: 11,
        path: "/exact.txt".into(),
    });
    let Event::Editor {
        reply: EditorReply::Opened { text, .. },
        ..
    } = app.until(|e| matches!(e, Event::Editor { doc: 11, .. }))
    else {
        panic!("a file exactly at the editor limit was not opened")
    };
    assert_eq!(text.expose().len(), 262_144, "the whole file must arrive");
    assert_eq!(text.expose().lines().count(), 4096);
    assert_eq!(
        text.expose().lines().next(),
        Some("портxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx")
    );
    // The open reached the server with a handle, unlike the refused one.
    let stats = server.line("edit-stats");
    let mut opened = stats.split(' ');
    assert!(
        opened
            .next()
            .and_then(|n| n.parse::<u32>().ok())
            .is_some_and(|n| n >= 1),
        "a file at the limit is opened on the server: {stats}"
    );
    app.send(Command::Close(1));
}

#[test]
fn pin_limit_never_returns_a_plausible_prefix_on_list_or_refused_revoke() {
    let tmp = tempfile::tempdir().unwrap();
    let fp = format!("SHA256:{}", "a".repeat(64));
    let entries = (0..1000)
        .map(|n| format!(r#"{{"host":"h{n}","port":3389,"fingerprint":"{fp}"}}"#))
        .collect::<Vec<_>>()
        .join(",");
    let raw = format!(r#"{{"version":1,"entries":[{entries}]}}"#);
    let file = tmp.path().join("rdp-leaves-v1.json");
    std::fs::write(&file, &raw).unwrap();
    let app = App::new(tmp.path());
    app.until(|ev| matches!(ev, Event::Keys(_)));
    app.send(Command::ListRdpPins);
    assert!(matches!(app.event(), Event::RdpPinsTooLarge));
    app.send(Command::ForgetRdpPin {
        host: "absent".into(),
        port: 3389,
        fingerprint: fp,
    });
    assert!(matches!(app.event(), Event::Notice(_)));
    assert!(matches!(app.event(), Event::RdpPinsTooLarge));
    assert_eq!(std::fs::read_to_string(file).unwrap(), raw);
}

#[test]
fn forward_disk_external_change_blocks_even_a_second_save_until_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("forwards-v1.txt");
    let original = "ptsr-forward;1\nrule-a socks proxy 0 1080 0\n";
    let changed = "ptsr-forward;1\nrule-a socks proxy 1 1080 0\n";
    std::fs::write(&file, original).unwrap();
    let mut app = App::new(tmp.path());
    assert!(
        matches!(app.until(|ev| matches!(ev, Event::Forwards(_) | Event::Keys(_))), Event::Forwards(text) if text == original)
    );
    assert!(matches!(app.event(), Event::Keys(_)));
    std::fs::write(&file, changed).unwrap();
    for _ in 0..2 {
        app.send(Command::SaveForwards("ptsr-forward;1\n".into()));
        app.send(Command::ListRdpPins);
        assert!(matches!(app.event(), Event::Notice(_)));
        assert!(matches!(app.event(), Event::ForwardsUnavailable));
        assert!(matches!(app.event(), Event::RdpPins(_)));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), changed);
    }
    app.close();
    let mut restarted = App::new(tmp.path());
    assert!(
        matches!(restarted.until(|ev| matches!(ev, Event::Forwards(_) | Event::Keys(_))), Event::Forwards(text) if text == changed)
    );
    restarted.close();
}

#[test]
fn forward_disk_unreadable_is_not_an_empty_editable_list() {
    for bytes in [b"".as_slice(), b"\xff", b"foreign", &[b'x'; 8193]] {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("forwards-v1.txt");
        std::fs::write(&file, bytes).unwrap();
        let mut app = App::new(tmp.path());
        assert!(matches!(
            app.until(|ev| matches!(ev, Event::ForwardsUnavailable | Event::Keys(_))),
            Event::ForwardsUnavailable
        ));
        assert!(matches!(app.event(), Event::Keys(_)));
        app.send(Command::SaveForwards("ptsr-forward;1\n".into()));
        app.send(Command::ListRdpPins);
        assert!(matches!(app.event(), Event::Notice(_)));
        assert!(matches!(app.event(), Event::ForwardsUnavailable));
        assert!(matches!(app.event(), Event::RdpPins(_)));
        assert!(std::fs::read(&file).unwrap() == bytes);
        app.close();
    }
}

#[test]
fn layout_disk_edit_or_deletion_is_not_consent_to_overwrite() {
    let record = "ptsr-layout;1;0";
    let other = "ptsr-layout;1;0\n1;0;0;";
    for initial in [None, Some(record)] {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("layout-v1.txt");
        if let Some(data) = initial {
            std::fs::write(&file, data).unwrap();
        }
        let mut app = App::new(tmp.path());
        assert!(
            matches!(app.until(|e| matches!(e, Event::Layout(_) | Event::Keys(_))), Event::Layout(s) if s == initial.unwrap_or_default())
        );
        app.until(|e| matches!(e, Event::Keys(_)));
        if initial.is_some() {
            std::fs::remove_file(&file).unwrap();
        } else {
            std::fs::write(&file, record).unwrap();
        }
        for _ in 0..2 {
            app.send(Command::SaveLayout(other.into()));
            app.send(Command::ListRdpPins);
            assert!(matches!(app.event(), Event::Notice(_)));
            assert!(matches!(app.event(), Event::LayoutSaved(false)));
            assert!(matches!(app.event(), Event::RdpPins(_)));
            assert_eq!(
                std::fs::read_to_string(&file).ok().as_deref(),
                initial.is_none().then_some(record)
            );
        }
        app.close();
    }
}

#[test]
fn layout_disk_only_confirmed_writes_advance_the_expected_bytes() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("layout-v1.txt");
    let mut app = App::new(tmp.path());
    app.until(|e| matches!(e, Event::Keys(_)));
    let record = "ptsr-layout;1;0";
    for input in [record, "ptsr-layout;1;0\n1;0;0;"] {
        app.send(Command::SaveLayout(input.into()));
        assert!(matches!(app.event(), Event::LayoutSaved(true)));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), input);
    }
    let edited = "ptsr-layout;1;0\n1;0;0;\n";
    std::fs::write(&file, edited).unwrap();
    app.send(Command::SaveLayout(record.into()));
    assert!(matches!(app.event(), Event::Notice(_)));
    assert!(matches!(app.event(), Event::LayoutSaved(false)));
    assert_eq!(std::fs::read_to_string(file).unwrap(), edited);
    app.close();
}

#[test]
fn layout_disk_unknown_at_start_never_arms_autosave() {
    for bytes in [b"".as_slice(), b"\xff", b"bad\0data", &[b'x'; 4097]] {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("layout-v1.txt");
        std::fs::write(&file, bytes).unwrap();
        let mut app = App::new(tmp.path());
        assert!(matches!(app.event(), Event::Snapshot(_)));
        assert!(matches!(app.event(), Event::Notice(_)));
        assert!(matches!(app.event(), Event::Forwards(_)));
        assert!(matches!(app.event(), Event::Keys(_)));
        app.send(Command::SaveLayout("ptsr-layout;1;0".into()));
        assert!(matches!(app.event(), Event::Notice(_)));
        assert!(matches!(app.event(), Event::LayoutSaved(false)));
        assert_eq!(std::fs::read(file).unwrap(), bytes);
        app.close();
    }
}

#[test]
fn layout_ack_follows_disk_result_and_does_not_restore_tabs_again() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path());
    let record = "ptsr-layout;1;0\n1;0;0;";
    app.until(|e| matches!(e, Event::Layout(s) if s.is_empty()));
    for (input, saved) in [(record, true), ("bad\tinput", false)] {
        app.send(Command::SaveLayout(input.into()));
        app.send(Command::ListRdpPins);
        let next = || {
            app.until(|e| {
                matches!(
                    e,
                    Event::Layout(_) | Event::LayoutSaved(_) | Event::Notice(_) | Event::RdpPins(_)
                )
            })
        };
        if !saved {
            assert!(matches!(next(), Event::Notice(_)));
        }
        assert!(matches!(next(), Event::LayoutSaved(ok) if ok == saved));
        assert!(matches!(next(), Event::RdpPins(_)));
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("layout-v1.txt")).unwrap(),
            record
        );
    }
    app.close();
    let app = App::new(tmp.path());
    assert!(
        matches!(app.until(|e| matches!(e, Event::Layout(_))), Event::Layout(s) if s == record)
    );
}

#[test]
fn forward_ack_reports_the_persisted_list_after_success_and_refusal() {
    let tmp = tempfile::tempdir().unwrap();
    let record = "ptsr-forward;1\nrule-a socks proxy 0 1080 0\n";
    let mut app = App::new(tmp.path());
    let read =
        |app: &App| match app.until(|ev| matches!(ev, Event::Forwards(_) | Event::RdpPins(_))) {
            Event::Forwards(text) => text,
            _ => panic!("the next command completed before the saved-list reply"),
        };
    assert_eq!(read(&app), "");
    for (input, refused) in [(record, false), ("bad\tinput", true)] {
        app.send(Command::SaveForwards(input.into()));
        app.send(Command::ListRdpPins);
        if refused {
            app.until(|ev| matches!(ev, Event::Notice(_)));
        }
        assert_eq!(read(&app), record);
        app.until(|ev| matches!(ev, Event::RdpPins(_)));
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("forwards-v1.txt")).unwrap(),
            record
        );
    }
    app.close();
    assert_eq!(read(&App::new(tmp.path())), record);
}

/// The window can only propose a revoke; the store decides. This walks the
/// whole path: a list that arrives sorted, a stale fingerprint that changes
/// nothing but produces a fresh list, an exact revoke, and both states after a
/// restart.
#[test]
fn rdp_pins_are_listed_and_revoked_only_on_an_exact_row() {
    let temp = tempfile::tempdir().unwrap();
    let vault = temp.path().join("vault");
    let fp_a = format!("SHA256:{}", "a".repeat(64));
    let fp_b = format!("SHA256:{}", "b".repeat(64));
    // Two pins written directly: the controller only ever reads them.
    {
        let mut store = ptsr_profiles::Store::open(&vault).unwrap();
        store.pin_rdp_leaf("b.example", 3390, &fp_b).unwrap();
        store.pin_rdp_leaf("a.example", 3389, &fp_a).unwrap();
    }
    let read = |app: &App| match app.until(|ev| matches!(ev, Event::RdpPins(_))) {
        Event::RdpPins(record) => record,
        _ => unreachable!(),
    };
    let mut app = App::new(&vault);
    app.send(Command::ListRdpPins);
    assert_eq!(
        read(&app).as_deref(),
        Some(format!("a.example\t3389\t{fp_a}\nb.example\t3390\t{fp_b}\n").as_str())
    );

    // The fingerprint that was on screen is no longer the stored one: refused,
    // nothing revoked, and the answer is the list the store holds now.
    app.send(Command::ForgetRdpPin {
        host: "a.example".into(),
        port: 3389,
        fingerprint: fp_b.clone(),
    });
    let notice = match app.until(|ev| matches!(ev, Event::Notice(_))) {
        Event::Notice(text) => text,
        _ => unreachable!(),
    };
    assert!(!notice.is_empty());
    assert_eq!(
        read(&app).as_deref(),
        Some(format!("a.example\t3389\t{fp_a}\nb.example\t3390\t{fp_b}\n").as_str())
    );

    // A missing row is refused the same way; nothing is invented.
    app.send(Command::ForgetRdpPin {
        host: "gone.example".into(),
        port: 3389,
        fingerprint: fp_a.clone(),
    });
    app.until(|ev| matches!(ev, Event::Notice(_)));
    assert_eq!(read(&app).map(|r| r.lines().count()), Some(2));

    // The exact row goes, and only that one.
    app.send(Command::ForgetRdpPin {
        host: "a.example".into(),
        port: 3389,
        fingerprint: fp_a.clone(),
    });
    assert_eq!(
        read(&app).as_deref(),
        Some(format!("b.example\t3390\t{fp_b}\n").as_str())
    );
    app.close();

    // The revoke survived the restart, and the remaining pin still lists.
    let mut app = App::new(&vault);
    app.send(Command::ListRdpPins);
    assert_eq!(
        read(&app).as_deref(),
        Some(format!("b.example\t3390\t{fp_b}\n").as_str())
    );
    app.send(Command::ForgetRdpPin {
        host: "b.example".into(),
        port: 3390,
        fingerprint: fp_b.clone(),
    });
    // The last row is gone but the record is still an answer, not an error:
    // an empty list and a store that cannot be read must not look the same.
    assert_eq!(read(&app).as_deref(), Some(""));
    // Closing before the next open matters: the store lock is released on drop,
    // and shadowing alone would keep the previous instance alive.
    app.close();

    let app = App::new(&vault);
    app.send(Command::ListRdpPins);
    assert_eq!(read(&app).as_deref(), Some(""));
}

/// The details window's "Local folder" page (plan item 7.2). This walks the
/// whole path the window uses: the grant is read from the store, a proposed
/// folder is accepted only when the store can canonicalize it for an RDP
/// profile, and a revoke outlives a restart. The login path reads the same row,
/// so what this shows is what a session would redirect.
#[test]
fn rdp_share_grant_is_read_written_and_revoked_through_the_store() {
    let temp = tempfile::tempdir().unwrap();
    let vault = temp.path().join("vault");
    let shared = temp.path().join("shared");
    std::fs::create_dir(&shared).unwrap();
    let plain = temp.path().join("plain.txt");
    std::fs::write(&plain, b"x").unwrap();
    let canonical = std::fs::canonicalize(&shared).unwrap();

    let read = |app: &App, expected| match app.until(|ev| matches!(ev, Event::RdpShare { .. })) {
        Event::RdpShare {
            request,
            profile,
            root,
            error,
        } => {
            assert_eq!(request, expected);
            (profile, root, error)
        }
        _ => unreachable!(),
    };

    let mut app = App::new(&vault);
    // The book that arrives at startup is empty; wait for the saved row itself.
    let saved = |app: &App| match app
        .until(|e| matches!(e, Event::Snapshot(s) if !s.profiles.is_empty()))
    {
        Event::Snapshot(s) => s,
        _ => unreachable!(),
    };
    app.send(Command::SaveProfile {
        draft: draft(Protocol::Ssh, 22),
        password: PasswordChange::Clear,
    });
    let ssh = saved(&app).profiles[0].id.clone();
    app.send(Command::SaveProfile {
        draft: draft(Protocol::Rdp, 3389),
        password: PasswordChange::Clear,
    });
    let book = app.until(|e| matches!(e, Event::Snapshot(s) if s.profiles.iter().any(|p| p.protocol == Protocol::Rdp)));
    let Event::Snapshot(book) = book else {
        unreachable!()
    };
    let rdp = book
        .profiles
        .iter()
        .find(|p| p.protocol == Protocol::Rdp)
        .expect("rdp profile")
        .id
        .clone();

    // Nothing is granted by default: consent is never assumed.
    app.send(Command::RdpShareStatus {
        request: 10,
        profile: rdp.clone(),
    });
    let (profile, root, error) = read(&app, 10);
    assert_eq!(profile, rdp);
    assert_eq!(root, None, "no folder is granted until one is chosen");
    assert_eq!(error, None);

    // A relative path and a plain file are refused, and the profile keeps its
    // empty grant instead of a folder the next login could not use.
    for (request, target) in [(11, Path::new("relative/dir").to_path_buf()), (12, plain)] {
        app.send(Command::SetRdpShare {
            request,
            profile: rdp.clone(),
            root: target,
        });
        let (_, root, error) = read(&app, request);
        assert_eq!(root, None);
        assert!(
            error.is_some(),
            "the store refuses what the window proposed"
        );
    }
    // An SSH profile has no RDP drive at all.
    app.send(Command::SetRdpShare {
        request: 13,
        profile: ssh.clone(),
        root: shared.clone(),
    });
    let (_, root, error) = read(&app, 13);
    assert_eq!(root, None);
    assert!(error.is_some(), "an SSH profile cannot grant an RDP folder");
    app.send(Command::RdpShareStatus {
        request: 14,
        profile: ssh.clone(),
    });
    assert_eq!(read(&app, 14).1, None);

    // The folder the person actually picked is canonicalized and recorded.
    app.send(Command::SetRdpShare {
        request: 15,
        profile: rdp.clone(),
        root: shared.clone(),
    });
    let (_, root, error) = read(&app, 15);
    assert_eq!(root, Some(canonical.clone()));
    assert_eq!(error, None);
    app.close();

    // It is on disk: a fresh controller reads the same grant.
    let mut app = App::new(&vault);
    app.send(Command::RdpShareStatus {
        request: 16,
        profile: rdp.clone(),
    });
    assert_eq!(read(&app, 16).1, Some(canonical.clone()));
    // The revoke is what removes the disk from the next login.
    app.send(Command::ClearRdpShare {
        request: 17,
        profile: rdp.clone(),
    });
    let (_, root, error) = read(&app, 17);
    assert_eq!(root, None);
    assert_eq!(error, None);
    app.close();

    let mut app = App::new(&vault);
    app.send(Command::RdpShareStatus {
        request: 18,
        profile: rdp.clone(),
    });
    assert_eq!(read(&app, 18).1, None);

    // An external change prevents readback. Neither a read nor a write can
    // report the cached empty value as a confirmed revoke.
    std::fs::write(vault.join("rdp-shares-v1.json"), b"changed").unwrap();
    app.send(Command::RdpShareStatus {
        request: 19,
        profile: rdp.clone(),
    });
    app.send(Command::ClearRdpShare {
        request: 20,
        profile: rdp.clone(),
    });
    for expected in [19, 20] {
        let Event::RdpShareUnavailable {
            request,
            profile,
            error,
        } = app.until(|e| {
            matches!(
                e,
                Event::RdpShareUnavailable { .. } | Event::RdpShare { .. }
            )
        })
        else {
            panic!("a failed readback was reported as a verified grant")
        };
        assert_eq!(request, expected);
        assert_eq!(profile, rdp);
        assert!(!error.is_empty());
    }
    app.close();
}

/// A recorded grant whose folder has been removed refuses the login before the
/// first byte leaves: no TCP connection, no certificate question, no password
/// question. The refusal must not depend on the server at all, because the store
/// alone already makes the login impossible, and it must not silently clear the
/// row — the page has to keep showing the folder and the reason.
#[test]
fn a_missing_share_folder_refuses_the_login_before_any_byte() {
    use std::net::{Ipv4Addr, TcpListener};
    let temp = tempfile::tempdir().unwrap();
    let vault = temp.path().join("vault");
    let shared = temp.path().join("shared");
    std::fs::create_dir(&shared).unwrap();
    let canonical = std::fs::canonicalize(&shared).unwrap();
    // The listener is never meant to accept: a client that connects before
    // checking the grant is exactly the defect this test is about.
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();

    let mut app = App::new(&vault);
    app.snapshot();
    app.send(Command::SaveProfile {
        draft: draft(Protocol::Rdp, port),
        password: PasswordChange::Clear,
    });
    let Event::Snapshot(book) =
        app.until(|e| matches!(e, Event::Snapshot(s) if s.profiles.iter().any(|p| p.protocol == Protocol::Rdp)))
    else {
        unreachable!()
    };
    let id = book
        .profiles
        .iter()
        .find(|p| p.protocol == Protocol::Rdp)
        .unwrap()
        .id
        .clone();
    app.send(Command::SetRdpShare {
        request: 1,
        profile: id.clone(),
        root: shared.clone(),
    });
    let Event::RdpShare {
        root: Some(kept),
        error: None,
        ..
    } = app.until(|e| matches!(e, Event::RdpShare { .. }))
    else {
        panic!("the grant was not recorded")
    };
    assert_eq!(std::fs::canonicalize(&kept).unwrap(), canonical);
    std::fs::remove_dir(&shared).unwrap();

    app.send(Command::Connect {
        pane: 1,
        profile: id.clone(),
        cols: 80,
        rows: 24,
    });
    let refused = loop {
        match app.event() {
            Event::State {
                pane: 1,
                stage: Stage::Failed,
                message,
            } => break message,
            Event::Trust { .. } | Event::Password { .. } => {
                panic!("a login the store already forbids asked for a secret")
            }
            _ => (),
        }
    };
    assert!(
        refused.contains("недоступен") || refused.contains("unavailable"),
        "unexpected refusal text: {refused}"
    );
    assert!(
        listener.accept().is_err(),
        "the client reached the network before checking the grant"
    );

    // The row is still there: the person revokes or repicks it, the login path
    // never edits the grant behind their back.
    app.send(Command::RdpShareStatus {
        request: 2,
        profile: id,
    });
    let Event::RdpShare { root, error, .. } = app.until(|e| matches!(e, Event::RdpShare { .. }))
    else {
        unreachable!()
    };
    assert_eq!(
        root.as_deref(),
        Some(kept.as_path()),
        "the grant was erased"
    );
    assert_eq!(error, None);
    app.close();
}

/// Choosing the folder that is already recorded (plan item 7.2) is not a new
/// decision. The page must not turn a store that cannot be written at this
/// moment — a read-only volume, a file held by a backup — into a refused grant:
/// the folder is still exactly the one the next login redirects, so the answer
/// has to keep it and say nothing failed. A different folder is still a real
/// write, and its refusal is reported rather than swallowed.
#[test]
fn choosing_the_folder_already_in_effect_needs_no_write() {
    let temp = tempfile::tempdir().unwrap();
    let vault = temp.path().join("vault");
    let first = temp.path().join("first");
    let second = temp.path().join("second");
    std::fs::create_dir(&first).unwrap();
    std::fs::create_dir(&second).unwrap();
    let kept = std::fs::canonicalize(&first).unwrap();
    let other = std::fs::canonicalize(&second).unwrap();

    let mut app = App::new(&vault);
    app.snapshot();
    app.send(Command::SaveProfile {
        draft: draft(Protocol::Rdp, 3389),
        password: PasswordChange::Clear,
    });
    let Event::Snapshot(book) =
        app.until(|e| matches!(e, Event::Snapshot(s) if s.profiles.iter().any(|p| p.protocol == Protocol::Rdp)))
    else {
        unreachable!()
    };
    let id = book
        .profiles
        .iter()
        .find(|p| p.protocol == Protocol::Rdp)
        .unwrap()
        .id
        .clone();
    app.send(Command::SetRdpShare {
        request: 1,
        profile: id.clone(),
        root: first.clone(),
    });
    let Event::RdpShare {
        root: Some(stored),
        error: None,
        ..
    } = app.until(|e| matches!(e, Event::RdpShare { .. }))
    else {
        panic!("the first choice was not recorded")
    };
    assert_eq!(stored, kept);

    // The record is on disk and can no longer be replaced, so any write the
    // controller attempts now fails. Choosing the same folder must not attempt
    // one at all.
    let record = vault.join("rdp-shares-v1.json");
    assert!(record.is_file(), "the grant record was not written");
    let mut permissions = std::fs::metadata(&record).unwrap().permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(&record, permissions).unwrap();

    app.send(Command::SetRdpShare {
        request: 2,
        profile: id.clone(),
        root: first.clone(),
    });
    let Event::RdpShare {
        request: 2,
        profile: answered_for,
        root,
        error,
    } = app.until(|e| matches!(e, Event::RdpShare { .. }))
    else {
        unreachable!()
    };
    assert_eq!(answered_for, id);
    assert_eq!(error, None, "a folder that is still in effect was refused");
    assert_eq!(root.as_deref(), Some(kept.as_path()));

    // The same store still refuses a different folder: the read-only record is
    // a real obstacle, and the answer says so instead of hiding it.
    app.send(Command::SetRdpShare {
        request: 3,
        profile: id.clone(),
        root: second.clone(),
    });
    let Event::RdpShare { root, error, .. } = app.until(|e| matches!(e, Event::RdpShare { .. }))
    else {
        unreachable!()
    };
    assert!(
        error.is_some(),
        "a different folder was reported as if it were recorded"
    );
    assert_eq!(
        root.as_deref(),
        Some(kept.as_path()),
        "a refused write must leave the folder in effect on screen"
    );

    // Once the record is writable again the different folder is taken, so the
    // skip above is about an identical choice only. Clearing the read-only
    // attribute is the only way back on Windows, which is the only target this
    // test runs on; the lint fires for the Unix meaning of the same call.
    let mut permissions = std::fs::metadata(&record).unwrap().permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(false);
    std::fs::set_permissions(&record, permissions).unwrap();
    app.send(Command::SetRdpShare {
        request: 4,
        profile: id.clone(),
        root: second.clone(),
    });
    let Event::RdpShare { root, error, .. } = app.until(|e| matches!(e, Event::RdpShare { .. }))
    else {
        unreachable!()
    };
    assert_eq!(error, None);
    assert_eq!(root, Some(other));
    app.close();
}
