use super::*;
use portico_model::command_queue::{self, Delivery, MAX_TERMINAL_INPUT};
use std::sync::mpsc::channel;

fn fixture() -> (Workspace, Receiver<Command>) {
    let (tx, commands) = channel();
    let (_, events) = channel();
    (workspace(tx, events), commands)
}

fn workspace(tx: impl Into<CommandSink>, events: Receiver<Event>) -> Workspace {
    let mut ws = Workspace::new(tx, events);
    ws.snapshot.profiles.push(ProfileMeta {
        icon: None,
        resolution: Default::default(),
        rdp_options: Default::default(),
        gateway: None,
        id: "test".into(),
        name: "Fixture".into(),
        folder: String::new(),
        protocol: Protocol::Ssh,
        host: "127.0.0.1".into(),
        port: 2222,
        username: "local-metadata".into(),
        has_password: true,
        tags: Vec::new(),
    });
    ws.pick("test");
    ws
}

fn round(ws: &mut Workspace, pane: PaneId, round: u64, count: usize) {
    ws.event(Event::Interactive {
        pane,
        round,
        title: format!("Round {round}"),
        instructions: String::new(),
        fields: (0..count).map(|i| format!("Prompt {i}")).collect(),
    });
}

#[test]
fn rejects_old_wrong_pane_wrong_mode_and_unusable_rounds() {
    let (mut ws, commands) = fixture();
    ws.connect();
    let ordinary = ws.active.unwrap();
    assert!(
        matches!(commands.try_recv().unwrap(), Command::ConnectChecked { pane, .. } if pane == ordinary)
    );
    round(&mut ws, ordinary, 1, 1);
    assert_eq!(ws.active_interactive(), None);

    ws.connect_interactive();
    let a = ws.active.unwrap();
    assert!(
        matches!(commands.try_recv().unwrap(), Command::ConnectInteractive { pane, target, .. }
        if pane == a && target.username == "local-metadata" && target.has_password)
    );
    ws.event(Event::Trust {
        name_mismatch: false,
        pane: a,
        host: "127.0.0.1".into(),
        port: 2222,
        fingerprint: "fingerprint".into(),
    });
    round(&mut ws, a, 9, 1);
    assert_eq!(ws.active_interactive(), None);
    ws.challenges.clear();
    ws.event(Event::Password {
        pane: a,
        label: "Not a fallback".into(),
    });
    assert!(ws.challenges.is_empty());

    ws.connect_interactive();
    let b = ws.active.unwrap();
    assert!(
        matches!(commands.try_recv().unwrap(), Command::ConnectInteractive { pane, .. } if pane == b)
    );
    round(&mut ws, b, 5, 1);
    round(&mut ws, a, 2, 0);
    round(&mut ws, a, 3, 9); // invalid count leaves the previous request valid
    round(&mut ws, a, 1, 1);
    ws.answer_interactive(a, 2);
    ws.cancel_interactive(a, 2);
    assert!(commands.try_recv().is_err());

    ws.focus(a);
    assert_eq!(ws.active_interactive(), Some((a, 2)));
    ws.answer_interactive(a, 2);
    assert!(
        matches!(commands.try_recv().unwrap(), Command::AnswerInteractive { pane, round: 2, answers }
        if pane == a && answers.is_empty())
    );
    round(&mut ws, a, 2, 1);
    assert_eq!(ws.active_interactive(), None);
    round(&mut ws, a, 3, 8);
    ws.answer_interactive(a, 2);
    ws.cancel_interactive(a, 2);
    assert!(commands.try_recv().is_err());
    assert_eq!(ws.interactive_prompt(a, 3).unwrap().fields.len(), 8);
    ws.event(Event::Bytes {
        pane: a,
        bytes: b"\x1b[5n".to_vec(),
    });
    assert!(commands.try_recv().is_err());
    ws.cancel_interactive(a, 3);
    assert!(matches!(commands.try_recv().unwrap(), Command::Close(pane) if pane == a));
    round(&mut ws, a, 4, 1);
    assert!(ws.tab(a).is_none());
    assert!(commands.try_recv().is_err());

    ws.focus(b);
    assert_eq!(ws.active_interactive(), Some((b, 5)));
    ws.event(Event::State {
        pane: b,
        stage: Stage::Connected,
        message: String::new(),
    });
    round(&mut ws, b, 10, 1);
    assert!(
        ws.tab(b)
            .unwrap()
            .interactive
            .as_ref()
            .unwrap()
            .prompt
            .is_none()
    );
    assert_eq!(ws.active_interactive(), None);
    ws.answer_interactive(b, 5);
    assert!(commands.try_recv().is_err());
    ws.event(Event::Bytes {
        pane: b,
        bytes: b"\x1b[5n".to_vec(),
    });
    assert!(matches!(commands.try_recv().unwrap(), Command::Input { pane, .. } if pane == b));
}

#[test]
fn transport_failure_drops_the_prompt_before_a_stale_action_can_run() {
    let (mut ws, commands) = fixture();
    ws.connect_interactive();
    let pane = ws.active.unwrap();
    commands.try_recv().unwrap();
    round(&mut ws, pane, 1, 1);
    ws.event(Event::State {
        pane,
        stage: Stage::Failed,
        message: String::new(),
    });
    assert!(
        ws.tab(pane)
            .unwrap()
            .interactive
            .as_ref()
            .unwrap()
            .prompt
            .is_none()
    );
    ws.answer_interactive(pane, 1);
    ws.cancel_interactive(pane, 1);
    round(&mut ws, pane, 2, 0);
    assert_eq!(ws.active_interactive(), None);
    assert!(commands.try_recv().is_err());
}

#[test]
fn invalid_interactive_answer_cancels_only_its_login_and_allows_manual_retry() {
    let (tx, commands) = command_queue::channel(1);
    let (_events, rx) = channel();
    let mut ws = workspace(tx, rx);
    ws.snapshot.settings.language = Language::En;

    ws.connect();
    let neighbor = ws.active.unwrap();
    assert!(matches!(
        commands.recv(),
        Delivery::Command(Command::ConnectChecked { pane, .. }) if pane == neighbor
    ));
    ws.event(Event::State {
        pane: neighbor,
        stage: Stage::Connected,
        message: String::new(),
    });
    ws.connect_interactive();
    let login = ws.active.unwrap();
    assert!(matches!(
        commands.recv(),
        Delivery::Command(Command::ConnectInteractive { pane, .. }) if pane == login
    ));
    round(&mut ws, login, 1, 1);

    // Keep the FIFO full: invalid payloads are validated before the Busy check,
    // and cancellation must use the reserved close slot rather than the FIFO.
    assert!(ws.send(Command::Input {
        pane: neighbor,
        bytes: b"neighbor input".to_vec(),
    }));
    assert!(!ws.send(Command::Input {
        pane: neighbor,
        bytes: vec![b'x'; MAX_TERMINAL_INPUT + 1],
    }));
    assert_eq!(ws.notice, "Input too large.");
    assert_eq!(ws.tab(neighbor).unwrap().stage, Stage::Connected);
    assert_eq!(ws.active_interactive(), Some((login, 1)));

    // Inject only the draft; submit through Workspace and the real bounded mailbox.
    ws.interactive_prompt(login, 1).unwrap().fields[0].1 =
        Secret::from_test_input("invalid\nanswer".into());
    ws.answer_interactive(login, 1);
    assert_eq!(ws.tab(login).unwrap().stage, Stage::Closed);
    assert!(ws.notice.contains("SSH answer rejected"));
    assert!(ws.notice.contains("SSH: interactive login"));
    assert_eq!(ws.tab(login).unwrap().message, ws.notice);
    assert!(!ws.offline);
    assert_eq!(ws.tab(neighbor).unwrap().stage, Stage::Connected);
    assert!(matches!(
        commands.recv(),
        Delivery::Close { pane, input_rejected: false } if pane == login
    ));
    commands.retire(login);
    assert!(matches!(
        commands.recv(),
        Delivery::Command(Command::Input { pane, bytes })
            if pane == neighbor && bytes == b"neighbor input"
    ));

    round(&mut ws, login, 2, 1);
    assert_eq!(ws.active_interactive(), None);
    ws.answer_interactive(login, 2);
    ws.connect_interactive();
    let retry = ws.active.unwrap();
    assert_ne!(retry, login);
    assert_ne!(retry, neighbor);
    assert!(matches!(
        commands.recv(),
        Delivery::Command(Command::ConnectInteractive { pane, .. }) if pane == retry
    ));
    round(&mut ws, retry, 1, 1);
    let draft = &mut ws.interactive_prompt(retry, 1).unwrap().fields[0].1;
    assert!(draft.empty());
    *draft = Secret::from_test_input("fresh answer".into());
    ws.answer_interactive(login, 1);
    ws.answer_interactive(retry, 1);
    assert!(matches!(
        commands.recv(),
        Delivery::Command(Command::AnswerInteractive { pane, round: 1, answers })
            if pane == retry && answers.len() == 1 && answers[0].expose() == "fresh answer"
    ));
    assert_eq!(ws.tab(neighbor).unwrap().stage, Stage::Connected);
}
