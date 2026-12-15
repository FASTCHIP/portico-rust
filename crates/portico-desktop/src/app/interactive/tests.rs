use super::*;
use crate::app::tests::{click_at, fixture, frame, has_text, label};
use egui::{FullOutput, accesskit};

#[test]
fn closing_an_authentication_tab_drops_queued_text_before_focusing_a_live_terminal() {
    let (mut app, tx, cmd) = fixture();
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    frame(&mut app, &ctx, 0., vec![]);
    app.ws.local();
    let Command::OpenLocal { pane: live, .. } = cmd.try_recv().unwrap() else {
        panic!("expected a local pane")
    };
    tx.send(Event::State {
        pane: live,
        stage: Stage::Connected,
        message: String::new(),
    })
    .unwrap();
    frame(&mut app, &ctx, 0.1, vec![]);
    assert!(matches!(cmd.try_recv().unwrap(), Command::Resize { pane, .. } if pane == live));
    app.ws.snapshot.settings.language = Language::En;
    app.ws.pick("ssh-1");
    app.ws.connect_interactive();
    let Command::ConnectInteractive { pane: auth, .. } = cmd.try_recv().unwrap() else {
        panic!("expected the authentication pane")
    };
    round(&tx, auth, 1, &["Code"]);
    frame(&mut app, &ctx, 0.2, vec![]);
    let prompt = frame(
        &mut app,
        &ctx,
        0.3,
        vec![egui::Event::Text("discard-draft".into())],
    );
    assert!(has_text(&prompt, "•"));
    let close = prompt
        .platform_output
        .accesskit_update
        .as_ref()
        .unwrap()
        .nodes
        .iter()
        .filter(|(_, n)| n.label() == Some("×"))
        .max_by(|(_, a), (_, b)| a.bounds().unwrap().x0.total_cmp(&b.bounds().unwrap().x0))
        .map(|(id, _)| *id)
        .unwrap();
    let closed = frame(
        &mut app,
        &ctx,
        0.4,
        vec![
            request(close, accesskit::Action::Click),
            egui::Event::Text("discard-queued-text".into()),
        ],
    );
    assert!(matches!(cmd.try_recv().unwrap(), Command::Close(pane) if pane == auth));
    assert_eq!(app.ws.active, Some(live));
    assert!(cmd.try_recv().is_err());
    assert!(!has_text(&closed, "discard-queued-text"));
    round(&tx, auth, 2, &["Stale pane"]);
    let terminal = frame(&mut app, &ctx, 0.5, vec![]);
    assert!(!has_text(&terminal, "Stale pane"));
    frame(
        &mut app,
        &ctx,
        0.6,
        vec![egui::Event::Text("intentional-input".into())],
    );
    assert!(
        matches!(cmd.try_recv().unwrap(), Command::Input { pane, bytes }
        if pane == live && bytes == b"intentional-input")
    );
    assert!(cmd.try_recv().is_err());
}

fn button(output: &FullOutput, name: &str) -> accesskit::NodeId {
    let (id, node) = output
        .platform_output
        .accesskit_update
        .as_ref()
        .unwrap()
        .nodes
        .iter()
        .find(|(_, n)| n.label() == Some(name))
        .unwrap_or_else(|| panic!("missing button {name}"));
    assert_eq!(node.role(), accesskit::Role::Button);
    assert!(node.supports_action(accesskit::Action::Click));
    *id
}

fn fields(output: &FullOutput) -> Vec<accesskit::NodeId> {
    let mut fields: Vec<_> = output
        .platform_output
        .accesskit_update
        .as_ref()
        .unwrap()
        .nodes
        .iter()
        .filter(|(_, n)| n.role() == accesskit::Role::PasswordInput)
        .map(|(id, n)| {
            assert_eq!(n.label(), Some("Manual password entry"));
            assert!(n.supports_action(accesskit::Action::Focus));
            assert!(n.value().is_none());
            assert!(!n.supports_action(accesskit::Action::SetValue));
            (*id, n.bounds().unwrap().y0)
        })
        .collect();
    fields.sort_by(|a, b| a.1.total_cmp(&b.1));
    fields.into_iter().map(|(id, _)| id).collect()
}

fn request(node: accesskit::NodeId, action: accesskit::Action) -> egui::Event {
    egui::Event::AccessKitActionRequest(accesskit::ActionRequest {
        action,
        target_tree: accesskit::TreeId::ROOT,
        target_node: node,
        data: (action == accesskit::Action::SetValue)
            .then(|| accesskit::ActionData::Value("not-accepted".into())),
    })
}

fn round(tx: &Sender<Event>, pane: PaneId, round: u64, labels: &[&str]) {
    tx.send(Event::Interactive {
        pane,
        round,
        title: "Remote title".into(),
        instructions: "Untrusted instructions".into(),
        fields: labels.iter().map(|s| (*s).into()).collect(),
    })
    .unwrap();
}

#[test]
fn explicit_agent_button_sends_only_the_selected_target() {
    let (mut app, _tx, cmd) = fixture();
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    assert!(has_text(&frame(&mut app, &ctx, 0., vec![]), "SSH: агент"));
    app.ws.snapshot.settings.language = Language::En;
    let tree = frame(&mut app, &ctx, 0.1, vec![]);
    click_at(&mut app, &ctx, 0.2, label(&tree, "QA target"));
    assert!(cmd.try_recv().is_err());
    let toolbar = frame(&mut app, &ctx, 0.3, vec![]);
    let login = button(&toolbar, "SSH: agent");
    frame(
        &mut app,
        &ctx,
        0.4,
        vec![request(login, accesskit::Action::Click)],
    );
    let Command::ConnectAgent { pane, target, .. } = cmd.try_recv().unwrap() else {
        panic!("expected agent only");
    };
    assert_eq!(target.username, "qa");
    assert_eq!(target.host, "fixture.invalid");
    assert_eq!(app.ws.active, Some(pane));
    app.ws
        .change_layout(pane, crate::state::Split::Columns, true);
    assert!(
        matches!(cmd.try_recv().unwrap(), Command::ConnectAgent { pane: other, target: again, .. } if other != pane && again.same_destination(&target))
    );
    app.ws.offline = true;
    app.ws.connect_agent();
    assert!(cmd.try_recv().is_err());
}

#[test]
fn accesskit_round_keys_mask_and_route_ordered_manual_answers() {
    use accesskit::Action::{Click, Focus, SetValue};
    let (mut app, tx, cmd) = fixture();
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    assert!(has_text(
        &frame(&mut app, &ctx, 0., vec![]),
        "SSH: интерактивный вход"
    ));
    app.ws.snapshot.settings.language = Language::En;
    let tree = frame(&mut app, &ctx, 0.1, vec![]);
    click_at(&mut app, &ctx, 0.2, label(&tree, "QA target"));
    assert!(cmd.try_recv().is_err()); // Single click only selects.
    let toolbar = frame(&mut app, &ctx, 0.3, vec![]);
    let login = button(&toolbar, "SSH: interactive login");
    frame(&mut app, &ctx, 0.4, vec![request(login, Click)]);
    let Command::ConnectInteractive {
        pane: a, target, ..
    } = cmd.try_recv().unwrap()
    else {
        panic!("expected interactive connect")
    };
    assert_eq!(target.username, "qa");
    round(&tx, a, 1, &["First code", "Second code"]);
    let first = frame(&mut app, &ctx, 0.5, vec![]);
    let heading = label(&first, "Interactive SSH authentication");
    let address = label(&first, "Address: fixture.invalid:22");
    let username = label(&first, "Login: qa");
    let unverified = label(&first, "Unverified server text");
    assert!(heading.y < address.y && address.y < username.y && username.y < unverified.y);
    assert!(has_text(&first, "Remote title"));
    assert!(has_text(&first, "Untrusted instructions"));
    let f = fields(&first);
    assert_eq!(f.len(), 2);
    assert_ne!(f[0], f[1]);
    let old_send = button(&first, "Send answers");
    let old_cancel = button(&first, "Cancel");
    let typed = frame(
        &mut app,
        &ctx,
        0.6,
        vec![request(f[0], SetValue), egui::Event::Text("a-first".into())],
    );
    assert!(has_text(&typed, "•"));
    assert!(!has_text(&typed, "a-first"));
    assert_eq!(fields(&typed), f);
    frame(&mut app, &ctx, 0.7, vec![request(f[1], Focus)]);
    frame(
        &mut app,
        &ctx,
        0.8,
        vec![egui::Event::Text("a-second".into())],
    );
    assert!(cmd.try_recv().is_err());

    let mut other = target.clone();
    other.id = "another".into();
    other.name = "Other fixture".into();
    app.ws.snapshot.profiles.push(other);
    app.ws.pick("another");
    let connecting = frame(&mut app, &ctx, 0.9, vec![]);
    frame(
        &mut app,
        &ctx,
        1.0,
        vec![request(
            button(&connecting, "SSH: interactive login"),
            Click,
        )],
    );
    let Command::ConnectInteractive { pane: b, .. } = cmd.try_recv().unwrap() else {
        panic!("expected second interactive connect")
    };
    // Same round number, different pane: old actions must not target B.
    round(&tx, b, 1, &["B code"]);
    let b_prompt = frame(
        &mut app,
        &ctx,
        1.1,
        vec![request(old_send, Click), request(f[1], Focus)],
    );
    let b_field = fields(&b_prompt)[0];
    assert!(!f.contains(&b_field));
    assert!(cmd.try_recv().is_err());
    frame(
        &mut app,
        &ctx,
        1.2,
        vec![egui::Event::Text("b-only".into())],
    );
    // The tree and the workspace tab now share a plain accessible label.
    let tab = crate::app::tests::inspect(&b_prompt)
        .0
        .into_iter()
        .find(|(s, pos)| {
            s == "QA target" && pos.x > f32::from(app.ws.snapshot.settings.sidebar_width)
        })
        .unwrap()
        .1;
    click_at(&mut app, &ctx, 1.3, tab);
    let a_again = frame(&mut app, &ctx, 1.4, vec![]);
    assert_eq!(fields(&a_again), f);
    frame(
        &mut app,
        &ctx,
        1.5,
        vec![request(button(&a_again, "Send answers"), Click)],
    );
    let Command::AnswerInteractive {
        pane,
        round: 1,
        answers,
    } = cmd.try_recv().unwrap()
    else {
        panic!("expected the first answers")
    };
    assert_eq!(pane, a);
    assert_eq!(
        answers.iter().map(|s| s.expose()).collect::<Vec<_>>(),
        ["a-first", "a-second"]
    );
    assert!(cmd.try_recv().is_err());

    round(&tx, a, 2, &["New code"]);
    round(&tx, a, 1, &["Stale server question"]);
    let next = frame(
        &mut app,
        &ctx,
        1.6,
        vec![
            request(old_send, Click),
            request(old_cancel, Click),
            request(f[0], Focus),
            egui::Event::Text("discard-this".into()),
        ],
    );
    assert!(has_text(&next, "New code"));
    assert!(!has_text(&next, "Stale server question"));
    assert!(!has_text(&next, "•"));
    assert!(!f.contains(&fields(&next)[0]));
    assert!(cmd.try_recv().is_err());
    frame(
        &mut app,
        &ctx,
        1.7,
        vec![request(button(&next, "Cancel"), Click)],
    );
    assert!(matches!(cmd.try_recv().unwrap(), Command::Close(p) if p == a));
    assert!(cmd.try_recv().is_err());
    let b_again = frame(&mut app, &ctx, 1.8, vec![]);
    assert_eq!(fields(&b_again), [b_field]);
    assert!(has_text(&b_again, "•"));
    frame(
        &mut app,
        &ctx,
        1.9,
        vec![request(button(&b_again, "Send answers"), Click)],
    );
    assert!(
        matches!(cmd.try_recv().unwrap(), Command::AnswerInteractive { pane, round: 1, answers }
        if pane == b && answers.len() == 1 && answers[0].expose() == "b-only")
    );
    assert!(cmd.try_recv().is_err());

    round(&tx, b, 2, &[]);
    let zero = frame(&mut app, &ctx, 2.0, vec![]);
    assert!(fields(&zero).is_empty());
    frame(
        &mut app,
        &ctx,
        2.1,
        vec![request(button(&zero, "Send answers"), Click)],
    );
    assert!(
        matches!(cmd.try_recv().unwrap(), Command::AnswerInteractive { pane, round: 2, answers }
        if pane == b && answers.is_empty())
    );
    assert!(cmd.try_recv().is_err());
}

#[test]
fn eight_fields_leave_footer_visible_and_a_stale_mouse_release_cannot_answer() {
    let (mut app, tx, cmd) = fixture();
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    frame(&mut app, &ctx, 0., vec![]);
    app.ws.snapshot.settings.language = Language::En;
    app.ws.pick("ssh-1");
    app.ws.connect_interactive();
    let pane = app.ws.active.unwrap();
    assert!(matches!(
        cmd.try_recv().unwrap(),
        Command::ConnectInteractive { .. }
    ));
    let small = |app: &mut PorticoApp, time, events| {
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    Vec2::new(650., 420.),
                )),
                time: Some(time),
                events,
                ..Default::default()
            },
            |ui| app.show(ui),
        )
    };
    round(&tx, pane, 1, &["A", "B", "C", "D", "E", "F", "G", "H"]);
    small(&mut app, 0.1, vec![]);
    let first = small(&mut app, 0.2, vec![egui::Event::Text("old-draft".into())]);
    assert_eq!(fields(&first).len(), 8);
    assert!(has_text(&first, "•"));
    let send = label(&first, "Send answers");
    assert!(send.y < 395. && send.x < 650.);
    assert!(label(&first, "Cancel").y < 395.);
    small(&mut app, 0.3, vec![egui::Event::PointerMoved(send)]);
    let pointer = |pressed| egui::Event::PointerButton {
        pos: send,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    small(&mut app, 0.4, vec![pointer(true)]);
    round(&tx, pane, 2, &["A", "B", "C", "D", "E", "F", "G", "H"]);
    let replaced = small(
        &mut app,
        0.5,
        vec![pointer(false), egui::Event::Text("stale".into())],
    );
    assert!(cmd.try_recv().is_err());
    assert_ne!(fields(&first), fields(&replaced));
    assert!(!has_text(&replaced, "•"));
    small(
        &mut app,
        0.6,
        vec![request(
            button(&replaced, "Send answers"),
            accesskit::Action::Click,
        )],
    );
    assert!(
        matches!(cmd.try_recv().unwrap(), Command::AnswerInteractive { pane: p, round: 2, answers }
        if p == pane && answers.len() == 8 && answers.iter().all(|answer| answer.expose().is_empty()))
    );
    assert!(cmd.try_recv().is_err());
}
