use portico_app::{Backend, start};
use portico_model::{
    Command, EditorReply, Event, Language, PasswordChange, ProfileDraft, Protocol, SecretText,
    Settings, Stage, Theme, command_queue::CommandSender,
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
        self.rx
            .as_ref()
            .unwrap()
            .recv_timeout(Duration::from_secs(8))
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
    #[track_caller]
    fn snapshot(&self) -> portico_model::Snapshot {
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
    // Deleting the parent removes the whole subtree in one transaction.
    app.send(Command::DeleteFolder {
        path: "Работа".into(),
    });
    assert!(app.snapshot().folders.is_empty());
    // Deleting a folder that no longer exists is refused without a new write.
    app.send(Command::DeleteFolder {
        path: "Работа".into(),
    });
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
    use portico_model::command_queue::SubmitError;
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
    }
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
            password: PasswordChange::FromAccount(account.clone()),
        });
        let s = app.snapshot();
        assert!(s.profiles[0].has_password);
        app.send(Command::DeleteAccount(account));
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
        portico_model::terminal_replies::TerminalReplies::default(),
    );
    let mut sent = false;
    let mut passed = false;
    let mut connected = false;
    let mut received = 0;
    let mut answered = 0;
    let marker = format!("PorticoAppProof{}", 21 * 11);
    // Keep serving terminal queries until the child actually exits (including
    // after a resize). A cold PowerShell on a hosted runner can be slow to start.
    let deadline = Instant::now() + Duration::from_secs(45);
    loop {
        let event = app.rx.as_ref().unwrap().recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap_or_else(|e| panic!("local terminal: {e}; connected={connected} sent={sent} marker={passed} received={received} answered={answered}"));
        assert!(
            Instant::now() < deadline,
            "local shell did not exit in time"
        );
        match event {
            Event::Bytes { pane: 1, bytes } => {
                received += bytes.len();
                parser.process(&bytes);
                let reply = parser.callbacks_mut().take();
                if !reply.is_empty() {
                    answered += reply.len();
                    app.send(Command::Input { pane, bytes: reply });
                }
                let drawn = parser.screen().contents();
                if !sent && drawn.contains('>') {
                    parser.set_size(31.try_into().unwrap(), 102.try_into().unwrap());
                    app.send(Command::Resize {
                        pane,
                        cols: 102,
                        rows: 31,
                    });
                    app.send(Command::Input {
                        pane,
                        bytes: b"Write-Output ('PorticoAppProof' + (21*11))\r".to_vec(),
                    });
                    sent = true;
                }
                if sent && !passed && drawn.contains(&marker) {
                    passed = true;
                    app.send(Command::Input {
                        pane,
                        bytes: b"exit 9\r".to_vec(),
                    });
                }
            }
            Event::State {
                stage: Stage::Connected,
                ..
            } => connected = true,
            Event::State {
                pane: 1,
                stage: Stage::Closed,
                message,
            } => {
                assert!(
                    connected && sent && passed,
                    "shell closed before the computed marker"
                );
                assert!(message.contains('9'));
                break;
            }
            Event::State {
                stage: Stage::Failed,
                ..
            } => panic!("local failed"),
            _ => (),
        }
    }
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
    let until = Instant::now() + Duration::from_secs(8);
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
    let until = Instant::now() + Duration::from_secs(7);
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
        reply: EditorReply::Opened(text),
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
    let kept = leaks(&vault, "конфликт-не-записан".as_bytes());
    assert_eq!(
        kept.len(),
        1,
        "the refused draft stays as one recovery copy"
    );
    // 4. A save for a document that is not open cannot reach the server.
    app.send(Command::SaveText {
        pane: 1,
        doc: 99,
        text: SecretText::new("чужой-документ\n".into()),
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
    use portico_model::MetricsState;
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
    let name = b"echo.portico.invalid";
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
        report.to_string().contains("echo.portico.invalid"),
        "the unresolved name never reached the peer: {report}"
    );
    assert_eq!(
        report.to_string().matches("socks-forward").count(),
        1,
        "{report}"
    );
}
