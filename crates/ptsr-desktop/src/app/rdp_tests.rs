use super::{
    tests::{click_at, fixture, frame, has_text, inspect, label, text_colors},
    *,
};
use egui::{Color32, FullOutput, Modifiers, PointerButton, Pos2, Rect, accesskit};
use ptsr_model::rdp::{Button as RdpButton, Input, Screen};

fn fixture_rdp() -> (PtsrApp, egui::Context, Sender<Event>, Receiver<Command>) {
    let (mut app, event, cmd) = fixture();
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    frame(&mut app, &ctx, 0.0, vec![]);
    let mut profile = app.ws.snapshot.profiles[0].clone();
    profile.id = "rdp".into();
    profile.name = "Remote fixture".into();
    profile.protocol = Protocol::Rdp;
    profile.port = Protocol::Rdp.default_port();
    profile.has_password = false;
    app.ws.snapshot.profiles.push(profile);
    (app, ctx, event, cmd)
}

fn key(key: Key, physical_key: Key, pressed: bool, modifiers: Modifiers) -> egui::Event {
    egui::Event::Key {
        key,
        physical_key: Some(physical_key),
        pressed,
        modifiers,
        repeat: false,
    }
}
fn mouse(pos: Pos2, button: PointerButton, pressed: bool) -> egui::Event {
    egui::Event::PointerButton {
        pos,
        button,
        pressed,
        modifiers: Modifiers::NONE,
    }
}
fn node<'a>(
    output: &'a FullOutput,
    name: &str,
) -> Option<(accesskit::NodeId, &'a accesskit::Node)> {
    output
        .platform_output
        .accesskit_update
        .as_ref()?
        .nodes
        .iter()
        .find(|(_, n)| n.label() == Some(name))
        .map(|(id, n)| (*id, n))
}
fn image_rect(output: &FullOutput) -> Rect {
    let (_, img) = node(output, "Удалённый рабочий стол").expect("first-frame Image");
    assert_eq!(img.role(), accesskit::Role::Image);
    let rect = img.bounds().expect("Image bounds");
    Rect::from_min_max(
        Pos2::new(rect.x0 as f32, rect.y0 as f32),
        Pos2::new(rect.x1 as f32, rect.y1 as f32),
    )
}
fn drain_input(cmd: &Receiver<Command>, expected: PaneId) -> Vec<Input> {
    cmd.try_iter()
        .flat_map(|c| match c {
            Command::RdpInput { pane, events } => {
                assert_eq!(pane, expected);
                events
            }
            // A settled viewport may ask for a new desktop size; it is not input
            // and must be addressed to the same pane.
            Command::RdpResize { pane, .. } => {
                assert_eq!(pane, expected);
                Vec::new()
            }
            other => panic!("expected only graphical input, got {other:?}"),
        })
        .collect()
}

/// No graphical input was forwarded. A resize request is not input: it is the
/// pane asking its own session for a size and never reaches the peer's keyboard.
fn assert_no_input(cmd: &Receiver<Command>, expected: PaneId) {
    for c in cmd.try_iter() {
        match c {
            Command::RdpResize { pane, .. } => assert_eq!(pane, expected),
            other => panic!("expected no graphical input, got {other:?}"),
        }
    }
}

#[test]
fn rdp_sound_once_never_follows_a_changed_target_or_cancel() {
    use super::tests::click_text;
    let (mut app, ctx, _tx, cmd) = fixture_rdp();
    app.ws.snapshot.settings.language = Language::En;
    app.ws.pick("rdp");
    for (time, cancel) in [(0.4, true), (1.5, false)] {
        let first = frame(&mut app, &ctx, time - 0.2, vec![]);
        assert!(has_text(&first, "RDP: check sound"));
        click_text(&mut app, &ctx, time, "RDP: check sound");
        frame(&mut app, &ctx, time + 0.1, vec![]);
        let shown = frame(&mut app, &ctx, time + 0.2, vec![]);
        assert!(has_text(&shown, "qa@fixture.invalid:3389"));
        assert!(has_text(&shown, "No playback"));
        if !cancel {
            app.ws.snapshot.profiles[1].port += 1;
        }
        let action = if cancel {
            "Cancel"
        } else {
            "Allow for this login"
        };
        click_text(&mut app, &ctx, time + 0.5, action);
        assert!(app.dialog.is_none() && app.ws.tabs.is_empty());
        assert!(cmd.try_recv().is_err());
    }
    click_text(&mut app, &ctx, 2.5, "▷ Connect");
    assert!(
        matches!(cmd.try_recv(), Ok(Command::ConnectChecked { target, .. }) if target.port == 3390)
    );
}

#[test]
fn rdp_sound_once_is_bound_to_the_pane_and_not_its_retry() {
    use super::tests::click_text;
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    app.ws.snapshot.settings.language = Language::En;
    app.ws.pick("rdp");
    click_text(&mut app, &ctx, 0.4, "RDP: check sound");
    frame(&mut app, &ctx, 0.5, vec![]);
    click_text(&mut app, &ctx, 0.9, "Allow for this login");
    let Command::ConnectSoundOnce { pane, mut feed, .. } = cmd.try_recv().unwrap() else {
        panic!()
    };
    let stage = |stage| {
        tx.send(Event::State {
            pane,
            stage,
            message: String::new(),
        })
        .unwrap()
    };
    stage(Stage::Connecting);
    stage(Stage::Connected);
    assert!(has_text(
        &frame(&mut app, &ctx, 1.0, vec![]),
        "Sound: waiting for PCM"
    ));
    assert!(feed.add(2, 32768, 400));
    app.ws.connect();
    assert_ne!(app.ws.active, Some(pane));
    assert!(!has_text(&frame(&mut app, &ctx, 1.1, vec![]), "Sound:"));
    app.ws.set_active(Some(pane));
    assert!(has_text(
        &frame(&mut app, &ctx, 1.2, vec![]),
        "peaks L/R: 32768/400"
    ));
    stage(Stage::Connecting);
    stage(Stage::Connected);
    assert!(feed.add(1, 0, 2000));
    assert!(!has_text(&frame(&mut app, &ctx, 1.3, vec![]), "Sound:"));
}

#[test]
fn rdp_print_once_requires_fresh_consent_for_the_displayed_destination() {
    use super::tests::click_text;
    let (mut app, ctx, _tx, cmd) = fixture_rdp();
    app.ws.snapshot.settings.language = Language::En;
    app.ws.pick("rdp");
    let first = frame(&mut app, &ctx, 0.1, vec![]);
    assert!(has_text(&first, "RDP: receive print job"));
    click_text(&mut app, &ctx, 0.5, "RDP: receive print job");
    frame(&mut app, &ctx, 0.6, vec![]);
    let shown = frame(&mut app, &ctx, 0.7, vec![]);
    assert!(has_text(&shown, "qa@fixture.invalid:3389"));
    assert!(has_text(&shown, "1 MiB"));
    click_text(&mut app, &ctx, 1.0, "Cancel");
    assert!(app.dialog.is_none());
    click_text(&mut app, &ctx, 1.4, "RDP: receive print job");
    frame(&mut app, &ctx, 1.5, vec![]);
    app.ws.snapshot.profiles[1].port += 1;
    click_text(&mut app, &ctx, 1.9, "Allow for this login");
    assert!(app.ws.tabs.is_empty());
    assert!(cmd.try_recv().is_err());
    click_text(&mut app, &ctx, 2.4, "▷ Connect");
    assert!(
        matches!(cmd.try_recv(), Ok(Command::ConnectChecked { target, .. }) if target.port == 3390)
    );
}

#[test]
fn rdp_print_once_discard_is_local_to_the_approved_pane() {
    use super::tests::click_text;
    let (mut app, ctx, _tx, cmd) = fixture_rdp();
    app.ws.snapshot.settings.language = Language::En;
    app.ws.pick("rdp");
    click_text(&mut app, &ctx, 0.4, "RDP: receive print job");
    frame(&mut app, &ctx, 0.5, vec![]);
    click_text(&mut app, &ctx, 0.9, "Allow for this login");
    let Command::ConnectPrintOnce { pane, job, .. } = cmd.try_recv().unwrap() else {
        panic!()
    };
    app.ws.connect();
    assert_ne!(app.ws.active, Some(pane));
    job.try_send(vec![1, 0, 2]).unwrap();
    assert!(!has_text(&frame(&mut app, &ctx, 1.0, vec![]), "Print job:"));
    app.ws.set_active(Some(pane));
    assert!(has_text(
        &frame(&mut app, &ctx, 1.1, vec![]),
        "Print job: 3 bytes"
    ));
    click_text(&mut app, &ctx, 1.5, "Discard job");
    assert!(!has_text(&frame(&mut app, &ctx, 1.6, vec![]), "Print job:"));
    assert!(job.try_send(vec![4]).is_err());
    assert!(app.dialog.is_none());
}

#[test]
fn rdp_retry_prompt_survives_transport_loss_but_not_cancel() {
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    app.pick_profile("rdp", true);
    let pane = app.ws.active.unwrap();
    cmd.try_recv().unwrap();
    let state = |stage, text: &str| {
        tx.send(Event::State {
            pane,
            stage,
            message: text.into(),
        })
        .unwrap();
    };
    let question = || {
        tx.send(Event::Password {
            pane,
            label: "QA retry".into(),
        })
        .unwrap();
    };
    state(Stage::Connected, "QA attached");
    state(Stage::Authenticating, "unexpected");
    question();
    let live = frame(&mut app, &ctx, 0.1, vec![]);
    assert!(has_text(&live, "QA attached"));
    assert!(app.ws.challenges.is_empty());

    state(Stage::Connecting, "QA reconnect");
    let pause = frame(&mut app, &ctx, 0.2, vec![]);
    assert!(has_text(&pause, "QA reconnect"));
    assert!(!has_text(&pause, "QA attached"));
    state(Stage::Authenticating, "");
    question();
    question();
    frame(&mut app, &ctx, 0.3, vec![]);
    let prompt = frame(&mut app, &ctx, 0.4, vec![]);
    assert_eq!(app.ws.challenges.len(), 1);
    assert!(has_text(&prompt, "QA retry"));
    click_at(&mut app, &ctx, 0.6, label(&prompt, "Отмена"));
    assert!(matches!(cmd.try_recv(), Ok(Command::Close(id)) if id == pane));
    state(Stage::Connecting, "late");
    state(Stage::Authenticating, "late");
    question();
    state(Stage::Connected, "late");
    let closed = frame(&mut app, &ctx, 0.7, vec![]);
    assert_eq!(app.ws.tab(pane).unwrap().stage, Stage::Closed);
    assert!(app.ws.challenges.is_empty());
    assert!(!has_text(&closed, "QA retry"));
    assert!(cmd.try_recv().is_err());
}

#[test]
fn rdp_home_trust_and_one_time_password_have_separate_safe_actions() {
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    let home = frame(&mut app, &ctx, 0.1, vec![]);
    click_at(
        &mut app,
        &ctx,
        0.2,
        label(&home, "Remote fixture    qa@fixture.invalid:3389"),
    );
    let Command::ConnectChecked { pane, target, .. } = cmd.try_recv().unwrap() else {
        panic!("expected connect")
    };
    assert_eq!(target.protocol, Protocol::Rdp);
    tx.send(Event::Trust {
        name_mismatch: true,
        pane,
        host: "127.0.0.1".into(),
        port: target.port,
        fingerprint: "00:11:22".into(),
    })
    .unwrap();
    frame(&mut app, &ctx, 0.3, vec![]);
    let trust = frame(&mut app, &ctx, 0.4, vec![]);
    assert!(has_text(&trust, "Проверка сертификата RDP"));
    assert!(has_text(&trust, "00:11:22"));
    assert!(has_text(&trust, "IP не указан в сертификате"));
    assert!(!has_text(&trust, "Одноразовый запрос пароля"));
    click_at(&mut app, &ctx, 0.5, label(&trust, "Доверять"));
    assert!(
        matches!(cmd.try_recv().unwrap(), Command::AnswerTrust { pane: p, fingerprint, accept: true } if p == pane && fingerprint == "00:11:22")
    );
    tx.send(Event::Password {
        pane,
        label: "QA one-time".into(),
    })
    .unwrap();
    frame(&mut app, &ctx, 0.6, vec![]);
    let password = frame(&mut app, &ctx, 0.7, vec![]);
    assert!(has_text(&password, "Одноразовый запрос пароля"));
    assert!(!has_text(&password, "Использовать файл ключа SSH"));
    let (id, password_node) = node(&password, "Ручной ввод пароля").expect("masked keyboard field");
    assert_eq!(password_node.role(), accesskit::Role::PasswordInput);
    assert!(!password_node.supports_action(accesskit::Action::SetValue));
    assert!(password_node.value().is_none());
    click_at(&mut app, &ctx, 0.8, label(&password, "Введите пароль"));
    frame(
        &mut app,
        &ctx,
        0.9,
        vec![egui::Event::AccessKitActionRequest(
            accesskit::ActionRequest {
                action: accesskit::Action::SetValue,
                target_tree: accesskit::TreeId::ROOT,
                target_node: id,
                data: Some(accesskit::ActionData::Value("not-accepted".into())),
            },
        )],
    );
    assert!(app.challenge_secret.empty());
    let masked = frame(
        &mut app,
        &ctx,
        1.0,
        vec![egui::Event::Text("fixture-password".into())],
    );
    assert!(!has_text(&masked, "fixture-password"));
    let (_, password_node) = node(&masked, "Ручной ввод пароля").expect("masked keyboard field");
    assert!(password_node.value().is_none());
    click_at(&mut app, &ctx, 1.1, label(&masked, "Отправить"));
    let answer = cmd.try_recv().unwrap();
    assert_eq!(format!("{answer:?}"), "AnswerPassword");
    assert!(
        matches!(answer, Command::AnswerPassword { pane: p, answer } if p == pane && answer.expose() == "fixture-password")
    );
    assert!(cmd.try_recv().is_err());
}

#[test]
fn rdp_challenge_ignores_background_click_and_honors_escape_without_trust() {
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    app.pick_profile("rdp", true);
    let pane = app.ws.active.unwrap();
    let _ = cmd.try_recv().unwrap();
    tx.send(Event::Trust {
        name_mismatch: false,
        pane,
        host: "fixture.invalid".into(),
        port: 3389,
        fingerprint: "qa leaf".into(),
    })
    .unwrap();
    frame(&mut app, &ctx, 0.1, vec![]);
    frame(&mut app, &ctx, 0.2, vec![]);
    click_at(&mut app, &ctx, 0.3, Pos2::new(4.0, 4.0));
    assert!(cmd.try_recv().is_err());
    let still = frame(&mut app, &ctx, 0.4, vec![]);
    assert!(has_text(&still, "Проверка сертификата RDP"));
    frame(
        &mut app,
        &ctx,
        0.5,
        vec![key(Key::Escape, Key::Escape, true, Modifiers::NONE)],
    );
    assert!(
        matches!(cmd.try_recv().unwrap(),Command::AnswerTrust{pane:p,accept:false,..} if p==pane)
    );
    assert!(cmd.try_recv().is_err());
}

#[test]
fn rdp_texture_is_latest_and_input_uses_image_bounds_and_scancodes() {
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    app.pick_profile("rdp", true);
    let pane = app.ws.active.unwrap();
    cmd.try_recv().unwrap();
    tx.send(Event::State {
        pane,
        stage: Stage::Connected,
        message: String::new(),
    })
    .unwrap();
    let screen = Screen::default();
    for value in [4, 137] {
        assert!(screen.update(80, 60, &[value, 1, 21, 255].repeat(80 * 60)));
    }
    tx.send(Event::RdpScreen {
        pane,
        screen: screen.clone(),
    })
    .unwrap();
    let rendered = frame(&mut app, &ctx, 0.1, vec![]);
    let rect = image_rect(&rendered);
    assert!((rect.width() / rect.height() - (80.0 / 60.0)).abs() < 0.001);
    let texture = rendered
        .textures_delta
        .set
        .iter()
        .find_map(|(id, delta)| {
            let egui::ImageData::Color(img) = &delta.image;
            (img.size == [80, 60] && img.pixels.first() == Some(&Color32::from_rgb(137, 1, 21)))
                .then_some(*id)
        })
        .expect("newest RGBA pixels uploaded");
    assert!(screen.take().is_none());
    assert!(rendered.shapes.iter().any(|clip| matches!(&clip.shape, egui::Shape::Mesh(mesh) if mesh.texture_id == texture && mesh.calc_bounds() == rect)));
    for unavailable in ["SFTP", "Макросы", "Найти", "Раскладка:", "Строка…"]
    {
        assert!(!has_text(&rendered, unavailable));
    }
    let middle = rect.center() + Vec2::new(0.1, 0.1);
    let pos = rect.min + rect.size() * 0.251;
    frame(
        &mut app,
        &ctx,
        0.2,
        vec![
            key(Key::A, Key::A, true, Modifiers::NONE),
            key(Key::A, Key::A, false, Modifiers::NONE),
        ],
    );
    assert_no_input(&cmd, pane);
    click_at(&mut app, &ctx, 0.3, middle);
    let click = drain_input(&cmd, pane);
    assert!(click.contains(&Input::Button {
        which: RdpButton::Left,
        down: true,
        x: 40,
        y: 30
    }));
    assert!(click.contains(&Input::Button {
        which: RdpButton::Left,
        down: false,
        x: 40,
        y: 30
    }));
    frame(
        &mut app,
        &ctx,
        0.4,
        vec![
            egui::Event::PointerMoved(pos),
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: Vec2::new(1.0, -1.0),
                phase: egui::TouchPhase::Move,
                modifiers: Modifiers::NONE,
            },
            key(Key::Q, Key::A, true, Modifiers::CTRL | Modifiers::SHIFT),
            egui::Event::Text("must-not-be-sent".into()),
            egui::Event::Paste("never-use-local-clipboard".into()),
            key(Key::Q, Key::A, false, Modifiers::CTRL | Modifiers::SHIFT),
            key(Key::ArrowLeft, Key::ArrowLeft, true, Modifiers::NONE),
            key(Key::ArrowLeft, Key::ArrowLeft, false, Modifiers::NONE),
            key(Key::Tab, Key::Tab, true, Modifiers::NONE),
            key(Key::Tab, Key::Tab, false, Modifiers::NONE),
        ],
    );
    let actual = drain_input(&cmd, pane);
    assert!(
        actual
            == [
                Input::Move { x: 20, y: 15 },
                Input::Wheel {
                    horizontal: false,
                    delta: -120,
                    x: 20,
                    y: 15
                },
                Input::Wheel {
                    horizontal: true,
                    delta: -120,
                    x: 20,
                    y: 15
                },
                Input::Key {
                    code: 29,
                    extended: false,
                    down: true
                },
                Input::Key {
                    code: 42,
                    extended: false,
                    down: true
                },
                Input::Key {
                    code: 30,
                    extended: false,
                    down: true
                },
                Input::Key {
                    code: 30,
                    extended: false,
                    down: false
                },
                Input::Key {
                    code: 29,
                    extended: false,
                    down: false
                },
                Input::Key {
                    code: 42,
                    extended: false,
                    down: false
                },
                Input::Key {
                    code: 75,
                    extended: true,
                    down: true
                },
                Input::Key {
                    code: 75,
                    extended: true,
                    down: false
                },
                Input::Key {
                    code: 15,
                    extended: false,
                    down: true
                },
                Input::Key {
                    code: 15,
                    extended: false,
                    down: false
                },
            ],
        "received {} graphical events",
        actual.len()
    );
    // Letterbox press is not remotely clamped; it drops focus instead.
    let left = Pos2::new(rect.left() - 3.0, middle.y);
    frame(
        &mut app,
        &ctx,
        0.5,
        vec![
            mouse(left, PointerButton::Primary, true),
            mouse(left, PointerButton::Primary, false),
            key(Key::A, Key::A, true, Modifiers::NONE),
        ],
    );
    assert_no_input(&cmd, pane);
    let before_scale = frame(&mut app, &ctx, 0.6, vec![]);
    click_at(&mut app, &ctx, 0.7, label(&before_scale, "Без увеличения"));
    let scaled = image_rect(&frame(&mut app, &ctx, 0.8, vec![]));
    assert_eq!(scaled.size(), Vec2::new(80.0, 60.0));
}

#[test]
fn a_connected_pane_asks_its_session_for_the_settled_viewport_once() {
    fn resizes(cmd: &Receiver<Command>, expected: PaneId) -> Vec<(u16, u16)> {
        cmd.try_iter()
            .filter_map(|c| match c {
                Command::RdpResize {
                    pane,
                    width,
                    height,
                } => {
                    assert_eq!(pane, expected);
                    Some((width, height))
                }
                Command::RdpInput { .. } => None,
                other => panic!("unexpected command {other:?}"),
            })
            .collect()
    }
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    app.pick_profile("rdp", true);
    let pane = app.ws.active.unwrap();
    assert!(matches!(
        cmd.try_recv().unwrap(),
        Command::ConnectChecked { .. }
    ));
    // Not connected: a settled viewport still has nobody to ask.
    for t in [0.1, 0.6, 1.2] {
        frame(&mut app, &ctx, t, vec![]);
    }
    assert!(resizes(&cmd, pane).is_empty());
    tx.send(Event::State {
        pane,
        stage: Stage::Connected,
        message: String::new(),
    })
    .unwrap();
    let screen = Screen::default();
    assert!(screen.update(80, 60, &[4, 1, 21, 255].repeat(80 * 60)));
    tx.send(Event::RdpScreen { pane, screen }).unwrap();
    // The first drawn frame only starts the settle timer.
    frame(&mut app, &ctx, 1.3, vec![]);
    assert!(resizes(&cmd, pane).is_empty());
    frame(&mut app, &ctx, 1.75, vec![]);
    let asked = resizes(&cmd, pane);
    // The pane viewport is 810x580 points in the 1100x720 fixture window at
    // 100 % scale, so the request is exactly the pane, not the session's size.
    assert_eq!(asked, [(810, 580)], "one request for the settled viewport");
    let (width, height) = asked[0];
    assert_eq!(width % 2, 0, "MS-RDPEDISP requires an even width");
    assert!(
        (200..=2048).contains(&width),
        "width {width} outside the channel"
    );
    assert!(
        (200..=1536).contains(&height),
        "height {height} outside the channel"
    );
    // A pane that is already at its viewport size asks for nothing: here the
    // session presents 1024x768 while the pane is much smaller.
    assert_ne!((width, height), (1024, 768));
    // The same viewport never asks twice, however long the session lives.
    for t in [2.0, 3.0, 60.0] {
        frame(&mut app, &ctx, t, vec![]);
        assert!(resizes(&cmd, pane).is_empty());
    }
}

#[test]
fn the_resize_request_follows_the_display_scale_in_physical_pixels() {
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    // 150 % display scale is the app's own appearance setting: it is what the
    // real window reports through pixels_per_point.
    app.ws.snapshot.settings.ui_scale_percent = 150;
    app.pick_profile("rdp", true);
    let pane = app.ws.active.unwrap();
    cmd.try_recv().unwrap();
    tx.send(Event::State {
        pane,
        stage: Stage::Connected,
        message: String::new(),
    })
    .unwrap();
    let screen = Screen::default();
    assert!(screen.update(80, 60, &[4, 1, 21, 255].repeat(80 * 60)));
    tx.send(Event::RdpScreen { pane, screen }).unwrap();
    let mut asked = Vec::new();
    for t in [0.1, 0.6, 1.0, 1.5, 2.0] {
        frame(&mut app, &ctx, t, vec![]);
        asked.extend(cmd.try_iter().filter_map(|c| match c {
            Command::RdpResize {
                pane: p,
                width,
                height,
            } => {
                assert_eq!(p, pane);
                Some((width, height))
            }
            Command::RdpInput { .. } => None,
            other => panic!("unexpected command {other:?}"),
        }));
    }
    // The pane is about 810.7x580 points; at 150 % that is 1216x870 physical
    // pixels, so the pane asks for 1.5x the desktop instead of a soft image.
    assert_eq!(asked, [(1216, 870)]);
}

#[test]
fn rdp_dialog_anchors_do_not_move_on_hover_or_page_change() {
    use super::tests::{click_at_size, frame_at};
    for size in [egui::vec2(1280., 720.), egui::vec2(650., 420.)] {
        let (mut app, ctx, _tx, cmd) = fixture_rdp();
        let p = app.ws.snapshot.profiles.last().unwrap().clone();
        app.dialog = Some(Dialog::Profile(ProfileForm::new(Some(p), String::new())));
        let mut time = 0.1;
        let mut shot = frame_at(&mut app, &ctx, time, vec![], size);
        for _ in 0..8 {
            time += 0.1;
            shot = frame_at(&mut app, &ctx, time, vec![], size);
        }
        let anchors = |pic: &FullOutput| {
            [
                label(pic, "Параметры сессии"),
                label(pic, "Взаимодействие"),
                label(pic, "Ресурсы (.rdp)"),
                label(pic, "Отмена"),
            ]
        };
        let base = anchors(&shot);
        assert!(
            base.iter()
                .all(|p| Rect::from_min_size(Pos2::ZERO, size).contains(*p))
        );
        for name in [
            "Ресурсы (.rdp)",
            "Взаимодействие",
            "Безопасность",
            "Экран",
            "Общие",
        ] {
            time += 0.1;
            click_at_size(&mut app, &ctx, time, label(&shot, name), size);
            for i in 0..18 {
                time += 0.04;
                let p = base[1].lerp(base[2], i as f32 / 17.);
                shot = frame_at(
                    &mut app,
                    &ctx,
                    time,
                    vec![egui::Event::PointerMoved(p)],
                    size,
                );
                assert_eq!(anchors(&shot), base, "unstable {name}, frame {i}");
            }
        }
        assert!(cmd.try_recv().is_err());
    }
}

#[test]
fn rdp_profile_form_selects_default_port_and_saves_book_credentials_without_connecting() {
    let (mut app, ctx, _tx, cmd) = fixture_rdp();
    app.ws.snapshot.settings.language = Language::En;
    app.ws.snapshot.accounts.push(ptsr_model::AccountMeta {
        id: "rdp-book".into(),
        name: "Fixture book entry".into(),
        username: "qa-book".into(),
    });
    app.new_profile();
    frame(&mut app, &ctx, 0.1, vec![]);
    let profile = frame(&mut app, &ctx, 0.2, vec![]);
    click_at(&mut app, &ctx, 0.3, label(&profile, "SSH"));
    let protocols = frame(&mut app, &ctx, 0.4, vec![]);
    click_at(&mut app, &ctx, 0.5, label(&protocols, "RDP"));
    let rdp = frame(&mut app, &ctx, 0.6, vec![]);
    assert!(has_text(&rdp, "A one-time password will be requested"));
    let access = &rdp.platform_output.accesskit_update.as_ref().unwrap().nodes;
    let set = |name, value: &str| {
        let label = access
            .iter()
            .find(|(_, n)| n.role() == accesskit::Role::Label && n.value() == Some(name))
            .unwrap()
            .0;
        let field = access
            .iter()
            .find(|(_, n)| {
                n.role() == accesskit::Role::TextInput && n.labelled_by().contains(&label)
            })
            .unwrap();
        assert!(field.1.supports_action(accesskit::Action::SetValue));
        egui::Event::AccessKitActionRequest(accesskit::ActionRequest {
            action: accesskit::Action::SetValue,
            target_tree: accesskit::TreeId::ROOT,
            target_node: field.0,
            data: Some(accesskit::ActionData::Value(value.into())),
        })
    };
    let edited = frame(
        &mut app,
        &ctx,
        0.7,
        vec![
            set("Connection display name", "New RDP fixture"),
            set("Remote host *", "fixture.invalid"),
        ],
    );
    click_at(&mut app, &ctx, 0.8, label(&edited, "One-time password"));
    let modes = frame(&mut app, &ctx, 0.9, vec![]);
    assert!(has_text(&modes, "Enter manually"));
    click_at(&mut app, &ctx, 1.0, label(&modes, "From account book"));
    let account = frame(&mut app, &ctx, 1.1, vec![]);
    click_at(&mut app, &ctx, 1.2, label(&account, "Select an account"));
    let accounts = frame(&mut app, &ctx, 1.3, vec![]);
    click_at(
        &mut app,
        &ctx,
        1.4,
        label(&accounts, "Fixture book entry · qa-book"),
    );
    let selected = frame(&mut app, &ctx, 1.5, vec![]);
    click_at(&mut app, &ctx, 1.6, label(&selected, "Security"));
    let sec = frame(&mut app, &ctx, 1.7, vec![]);
    assert!(has_text(&sec, "NLA / NTLM"));
    assert!(has_text(&sec, "RSA certificate"));
    click_at(&mut app, &ctx, 1.8, label(&sec, "Display"));
    let disp = frame(&mut app, &ctx, 1.9, vec![]);
    click_at(&mut app, &ctx, 2.0, label(&disp, "1024 × 768"));
    let menu = frame(&mut app, &ctx, 2.1, vec![]);
    click_at(&mut app, &ctx, 2.2, label(&menu, "1920 × 1080"));
    let out = frame(&mut app, &ctx, 2.3, vec![]);
    click_at(
        &mut app,
        &ctx,
        2.4,
        label(&out, "Request two virtual monitors side by side"),
    );
    let out = frame(&mut app, &ctx, 2.5, vec![]);
    assert!(has_text(
        &out,
        "Request: 2 × (1024 × 768), fixed desktop 2048 × 768"
    ));
    click_at(&mut app, &ctx, 2.6, label(&out, "Save"));
    assert!(
        matches!(cmd.try_recv().unwrap(), Command::SaveProfile { draft, password: ptsr_model::PasswordChange::FromAccount(id) }
        if draft.rdp_options.dual_monitor && draft.resolution.size()==(1920,1080) && id == "rdp-book" && draft.protocol == Protocol::Rdp && draft.port == 3389
        && draft.host == "fixture.invalid" && draft.username == "qa-book" && draft.name == "New RDP fixture")
    );
    assert!(cmd.try_recv().is_err());
}

#[test]
fn rdp_link_presets_preview_all_effects_without_overwriting_manual_choices() {
    use super::tests::click_text;
    let (mut app, ctx, _events, cmd) = fixture_rdp();
    let p = app.ws.snapshot.profiles.last().unwrap().clone();
    let old = p.rdp_options;
    app.dialog = Some(Dialog::Profile(ProfileForm::new(Some(p), String::new())));
    frame(&mut app, &ctx, 0.1, vec![]);
    click_text(&mut app, &ctx, 0.5, "Взаимодействие");
    let manual = [true, false, false, true, true, false];
    let mut time = 0.6;
    for (mode, expected) in [
        ("Экономный", [false; 6]),
        ("Локальная сеть", [true; 6]),
        ("Вручную", manual),
    ] {
        time += 0.4;
        click_text(&mut app, &ctx, time, mode);
        let out = frame(&mut app, &ctx, time + 0.05, vec![]);
        for (name, value) in [
            "Фон рабочего стола",
            "Содержимое окна при перетаскивании",
            "Анимация меню",
            "Визуальные стили",
            "Сглаживание шрифтов",
            "Композиция рабочего стола",
        ]
        .into_iter()
        .zip(expected)
        {
            let flag = node(&out, name).unwrap().1;
            assert_eq!(flag.toggled(), Some(value.into()), "{mode}: {name}");
            assert_eq!(flag.is_disabled(), mode != "Вручную");
        }
    }
    click_text(&mut app, &ctx, time + 0.4, "Сохранить");
    assert!(
        matches!(cmd.try_recv(), Ok(Command::SaveProfile {draft, ..}) if draft.rdp_options == old)
    );
    assert!(cmd.try_recv().is_err());
}

#[test]
fn rdp_release_uses_previous_owner_for_modal_tab_or_native_focus_loss_and_reconnect_ignores_stale()
{
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    app.pick_profile("rdp", true);
    let old = app.ws.active.unwrap();
    cmd.try_recv().unwrap();
    let screen = Screen::default();
    assert!(screen.update(1, 1, &[19, 20, 1, 255]));
    for event in [
        Event::State {
            pane: old,
            stage: Stage::Connected,
            message: String::new(),
        },
        Event::RdpScreen {
            pane: old,
            screen: screen.clone(),
        },
        Event::Bytes {
            pane: old,
            bytes: b"\x1b[5n".to_vec(),
        },
    ] {
        tx.send(event).unwrap();
    }
    let painted = frame(&mut app, &ctx, 0.1, vec![]);
    let middle = image_rect(&painted).center();
    assert!(cmd.try_recv().is_err());
    app.ws.change_layout(old, crate::state::Split::Grid, true);
    assert_eq!(app.ws.group(old).unwrap().panes, vec![old]);
    let press = || {
        vec![
            mouse(middle, PointerButton::Secondary, true),
            key(Key::A, Key::A, true, Modifiers::NONE),
        ]
    };
    let released = |cmd: &Receiver<Command>| {
        assert!(
            drain_input(cmd, old)
                == [
                    Input::Key {
                        code: 30,
                        extended: false,
                        down: false
                    },
                    Input::Button {
                        which: RdpButton::Right,
                        down: false,
                        x: 0,
                        y: 0
                    }
                ]
        );
    };
    frame(&mut app, &ctx, 0.2, press());
    assert!(drain_input(&cmd, old).contains(&Input::Key {
        code: 30,
        extended: false,
        down: true
    }));
    app.dialog = Some(Dialog::About);
    frame(
        &mut app,
        &ctx,
        0.3,
        vec![key(Key::B, Key::B, true, Modifiers::NONE)],
    );
    released(&cmd);
    app.dialog = None;
    frame(
        &mut app,
        &ctx,
        0.4,
        vec![
            mouse(middle, PointerButton::Secondary, false),
            key(Key::A, Key::A, false, Modifiers::NONE),
        ],
    );
    frame(&mut app, &ctx, 0.5, press());
    assert!(!drain_input(&cmd, old).is_empty());
    frame(&mut app, &ctx, 0.6, vec![egui::Event::WindowFocused(false)]);
    released(&cmd);
    frame(
        &mut app,
        &ctx,
        0.7,
        vec![
            egui::Event::WindowFocused(true),
            mouse(middle, PointerButton::Secondary, false),
            key(Key::A, Key::A, false, Modifiers::NONE),
        ],
    );
    frame(&mut app, &ctx, 0.8, press());
    assert!(!drain_input(&cmd, old).is_empty());
    app.ws.set_active(None);
    released(&cmd);
    app.ws.focus(old);
    tx.send(Event::State {
        pane: old,
        stage: Stage::Failed,
        message: "fixture connection failed".into(),
    })
    .unwrap();
    assert!(screen.update(1, 1, &[219, 220, 201, 255]));
    tx.send(Event::RdpScreen {
        pane: old,
        screen: screen.clone(),
    })
    .unwrap();
    let failed = frame(&mut app, &ctx, 0.9, vec![]);
    assert!(has_text(&failed, "fixture connection failed"));
    assert!(node(&failed, "Удалённый рабочий стол").is_none());
    assert!(screen.take().is_some());
    click_at(&mut app, &ctx, 1.0, label(&failed, "Подключиться снова"));
    let Command::ConnectChecked { pane: fresh, .. } = cmd.try_recv().unwrap() else {
        panic!("expected reconnect")
    };
    assert_ne!(fresh, old);
    assert!(app.ws.tab(old).is_none());
    tx.send(Event::State {
        pane: fresh,
        stage: Stage::Connected,
        message: String::new(),
    })
    .unwrap();
    assert!(screen.update(1, 1, &[100, 1, 1, 255]));
    tx.send(Event::RdpScreen {
        pane: old,
        screen: screen.clone(),
    })
    .unwrap();
    let waiting = frame(&mut app, &ctx, 1.1, vec![]);
    assert!(node(&waiting, "Удалённый рабочий стол").is_none());
    assert!(screen.take().is_some());
    assert!(cmd.try_recv().is_err());
}

#[test]
fn rdp_waiting_caption_stays_legible_and_remote_pixels_keep_their_colors() {
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    app.ws.snapshot.settings.theme = Theme::BlackGreen;
    app.ws.snapshot.settings.ui_scale_percent = 150;
    app.pick_profile("rdp", true);
    let pane = app.ws.active.unwrap();
    cmd.try_recv().unwrap();
    tx.send(Event::State {
        pane,
        stage: Stage::Connected,
        message: String::new(),
    })
    .unwrap();
    frame(&mut app, &ctx, 0.1, vec![]);
    let waiting = frame(&mut app, &ctx, 0.2, vec![]);
    assert!(has_text(&waiting, "Ожидание изображения…"));
    assert!(
        text_colors(&waiting)
            .iter()
            .any(|(text, color)| text.starts_with("Ожидание изображения")
                && *color == Color32::WHITE),
        "the RDP waiting caption keeps its own contrast, not the green UI text"
    );
    assert!(inspect(&waiting).1.contains(&rgb(0x000000)));

    let screen = Screen::default();
    assert!(screen.update(2, 1, &[10, 20, 30, 255, 40, 50, 60, 255]));
    tx.send(Event::RdpScreen {
        pane,
        screen: screen.clone(),
    })
    .unwrap();
    let shown = frame(&mut app, &ctx, 0.3, vec![]);
    let texture = shown
        .textures_delta
        .set
        .iter()
        .find_map(|(id, delta)| {
            let egui::ImageData::Color(image) = &delta.image;
            (image.size == [2, 1]
                && image.pixels == [Color32::from_rgb(10, 20, 30), Color32::from_rgb(40, 50, 60)])
            .then_some(*id)
        })
        .expect("remote pixels are uploaded unchanged");
    assert!(
        shown
            .shapes
            .iter()
            .any(|clip| matches!(&clip.shape, egui::Shape::Mesh(mesh)
            if mesh.texture_id == texture
                && mesh.vertices.iter().all(|vertex| vertex.color == Color32::WHITE))),
        "the theme never tints the remote framebuffer"
    );

    app.ws.snapshot.settings.theme = Theme::Light;
    let light = frame(&mut app, &ctx, 0.4, vec![]);
    assert!(
        inspect(&light)
            .1
            .contains(&rgb(Theme::Light.palette().panel))
    );
    assert!(screen.take().is_none());
}

#[test]
fn the_caption_never_turns_an_unmeasured_value_into_zero() {
    use ptsr_model::rdp::metrics::Reading;
    assert_eq!(
        crate::rdp_view::caption(None, Language::Ru),
        "Задержка и кадры: не измерено"
    );
    assert_eq!(
        crate::rdp_view::caption(None, Language::En),
        "Latency and frames: not measured"
    );
    let rate_only = crate::rdp_view::caption(
        Some(Reading {
            fps: Some(12.5),
            latency_ms: None,
            frames: 40,
        }),
        Language::Ru,
    );
    assert!(rate_only.contains("12.5 кадра/с"), "{rate_only}");
    assert!(rate_only.contains("задержка не измерена"), "{rate_only}");
    assert!(!rate_only.contains("0 мс"), "{rate_only}");
    let latency_only = crate::rdp_view::caption(
        Some(Reading {
            fps: None,
            latency_ms: Some(41),
            frames: 3,
        }),
        Language::En,
    );
    assert!(latency_only.contains("rate not measured"), "{latency_only}");
    assert!(
        latency_only.contains("input → frame 41 ms"),
        "{latency_only}"
    );
    assert!(!latency_only.contains("0.0 fps"), "{latency_only}");
    let too_early = crate::rdp_view::caption(
        Some(Reading {
            fps: None,
            latency_ms: None,
            frames: 3,
        }),
        Language::Ru,
    );
    assert_eq!(too_early, "Измерено кадров: 3 — мало для оценки");
    let caption = |frames, lang| {
        crate::rdp_view::caption(
            Some(Reading {
                frames,
                ..Reading::default()
            }),
            lang,
        )
    };
    assert_eq!(
        caption(3, Language::En),
        "Frames seen: 3 — too few to measure"
    );
    for frames in [4, 120] {
        assert_eq!(
            caption(frames, Language::Ru),
            format!("Всего кадров: {frames} — FPS и задержка не измерены")
        );
        assert_eq!(
            caption(frames, Language::En),
            format!("Total frames: {frames} — FPS and latency not measured")
        );
    }
}

#[test]
fn rdp_retry_drops_old_picture_and_reading_before_new_screen() {
    use ptsr_model::rdp::metrics::Reading;
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    app.pick_profile("rdp", true);
    let pane = app.ws.active.unwrap();
    cmd.try_recv().unwrap();
    let state = |stage| {
        tx.send(Event::State {
            pane,
            stage,
            message: String::new(),
        })
        .unwrap();
    };
    let publish = |red| {
        let screen = Screen::default();
        assert!(screen.update(640, 360, &[red, 8, 7, 255].repeat(640 * 360)));
        tx.send(Event::RdpScreen { pane, screen }).unwrap();
    };
    state(Stage::Connected);
    publish(9);
    tx.send(Event::RdpMetrics {
        pane,
        reading: Reading {
            fps: Some(5.0),
            latency_ms: Some(334),
            frames: 23,
        },
    })
    .unwrap();
    let old = frame(&mut app, &ctx, 0.1, vec![]);
    assert!(has_text(&old, "5.0 кадра/с · ввод → кадр 334 мс"));

    // Connected and RdpScreen are separate events. A paint may split them.
    state(Stage::Connecting);
    state(Stage::Connected);
    let gap = frame(&mut app, &ctx, 0.2, vec![]);
    assert!(!has_text(&gap, "334 мс"));
    assert!(!has_text(&gap, "5.0 кадра/с"));
    assert!(has_text(&gap, "Ожидание изображения…"));
    publish(20);
    let fresh = frame(&mut app, &ctx, 0.3, vec![]);
    assert!(has_text(&fresh, "Задержка и кадры: не измерено"));
}

#[test]
fn stop_rdp_drive_waits_for_the_worker_and_targets_one_pane() {
    use ptsr_model::rdp::DriveAccess::{ReadOnlyFolder, SingleFile, WritableFolder};
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    let mut ids = Vec::new();
    for access in [ReadOnlyFolder, SingleFile, WritableFolder] {
        app.pick_profile("rdp", true);
        let pane = app.ws.active.unwrap();
        ids.push(pane);
        tx.send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
        tx.send(Event::RdpScreen {
            pane,
            screen: Screen::default(),
        })
        .unwrap();
        tx.send(Event::RdpDriveAccess {
            pane,
            access: Some(access),
        })
        .unwrap();
    }
    let stop = "Отключить P:";
    for (i, &pane) in ids.iter().enumerate().rev() {
        app.ws.focus(pane);
        let t = (ids.len() - i) as f64;
        let pos = label(&frame(&mut app, &ctx, t, vec![]), stop);
        cmd.try_iter().for_each(drop);
        click_at(&mut app, &ctx, t + 0.3, pos);
        let sent: Vec<_> = cmd.try_iter().collect();
        assert!(matches!(sent.as_slice(), [Command::StopRdpDrive { pane: id }] if *id == pane));
        assert!(has_text(&frame(&mut app, &ctx, t + 0.5, vec![]), stop));
        tx.send(Event::RdpDriveAccess { pane, access: None })
            .unwrap();
        assert!(!has_text(&frame(&mut app, &ctx, t + 0.7, vec![]), stop));
    }
}

#[test]
fn stop_rdp_text_waits_for_the_worker_and_targets_one_pane() {
    use ptsr_model::rdp::clipboard::Policy;
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    let both = Policy {
        to_remote: true,
        to_local: true,
    };
    let mut ids = Vec::new();
    for _ in 0..2 {
        app.pick_profile("rdp", true);
        let pane = app.ws.active.unwrap();
        ids.push(pane);
        tx.send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
        tx.send(Event::RdpScreen {
            pane,
            screen: Screen::default(),
        })
        .unwrap();
        tx.send(Event::RdpTextAccess {
            pane,
            policy: both,
            ready: true,
        })
        .unwrap();
    }
    let out = frame(&mut app, &ctx, 0.1, vec![]);
    assert!(has_text(&out, "Буфер сейчас: оба направления"));
    let stop = "Остановить обмен текстом";
    let pos = label(&out, stop);
    cmd.try_iter().for_each(drop);
    click_at(&mut app, &ctx, 0.4, pos);
    let stops: Vec<_> = cmd
        .try_iter()
        .filter_map(|cmd| match cmd {
            Command::StopRdpText { pane } => Some(pane),
            _ => None,
        })
        .collect();
    assert_eq!(stops, [ids[1]]);
    assert!(has_text(
        &frame(&mut app, &ctx, 0.6, vec![]),
        "Буфер сейчас: оба направления"
    ));
    tx.send(Event::RdpTextAccess {
        pane: ids[1],
        policy: Policy::default(),
        ready: false,
    })
    .unwrap();
    let off = frame(&mut app, &ctx, 0.8, vec![]);
    assert!(has_text(&off, "Буфер сейчас: выключен") && !has_text(&off, stop));
    app.ws.focus(ids[0]);
    let other = frame(&mut app, &ctx, 1.0, vec![]);
    assert!(has_text(&other, "Буфер сейчас: оба направления") && has_text(&other, stop));
}

#[test]
fn stop_rdp_text_busy_leaves_the_live_status_and_button() {
    use ptsr_model::command_queue;
    let (source, ctx, _events, _cmd) = fixture_rdp();
    let (tx, queue) = command_queue::channel(1);
    let (_events, rx) = std::sync::mpsc::channel();
    let mut app = PtsrApp::new(tx, rx);
    app.ws.event(Event::Snapshot(source.ws.snapshot.clone()));
    app.pick_profile("rdp", true);
    let pane = app.ws.active.unwrap();
    let _ = queue.recv();
    app.ws.event(Event::State {
        pane,
        stage: Stage::Connected,
        message: String::new(),
    });
    app.ws.event(Event::RdpScreen {
        pane,
        screen: Screen::default(),
    });
    app.ws.event(Event::RdpTextAccess {
        pane,
        policy: ptsr_model::rdp::clipboard::Policy {
            to_local: true,
            to_remote: false,
        },
        ready: false,
    });
    let stop = "Остановить обмен текстом";
    let pos = label(&frame(&mut app, &ctx, 0.1, vec![]), stop);
    let _ = app.ws.send(Command::AddFolder("busy".into()));
    app.ws.notice.clear();
    click_at(&mut app, &ctx, 0.4, pos);
    assert!(app.ws.notice.contains("Служба занята"));
    let out = frame(&mut app, &ctx, 0.6, vec![]);
    assert!(has_text(&out, stop) && has_text(&out, "Буфер сейчас: ожидание канала"));
    app.ws.event(Event::RdpDriveAccess {
        pane,
        access: Some(ptsr_model::rdp::DriveAccess::SingleFile),
    });
    let stop = "Отключить P:";
    let pos = label(&frame(&mut app, &ctx, 0.9, vec![]), stop);
    app.ws.notice.clear();
    click_at(&mut app, &ctx, 1.2, pos);
    assert!(app.ws.notice.contains("Служба занята"));
    let out = frame(&mut app, &ctx, 1.4, vec![]);
    assert!(has_text(&out, stop) && has_text(&out, "Сейчас P: один файл, только чтение"));
}

#[test]
fn live_text_access_follows_each_screen_not_the_saved_profile() {
    use ptsr_model::rdp::clipboard::Policy;
    let (mut app, ctx, tx, _cmd) = fixture_rdp();
    let state = |pane, stage| {
        tx.send(Event::State {
            pane,
            stage,
            message: String::new(),
        })
        .unwrap()
    };
    let screen = |pane| {
        tx.send(Event::RdpScreen {
            pane,
            screen: Screen::default(),
        })
        .unwrap()
    };
    let access = |pane, policy, ready| {
        tx.send(Event::RdpTextAccess {
            pane,
            policy,
            ready,
        })
        .unwrap()
    };
    let both = Policy {
        to_remote: true,
        to_local: true,
    };
    let one = Policy {
        to_remote: false,
        to_local: true,
    };
    let check = |app: &mut PtsrApp, time, expected: &[&str]| {
        let out = frame(app, &ctx, time, vec![]);
        let text = inspect(&out).0;
        let labels: Vec<_> = text
            .iter()
            .map(|(s, _)| s.as_str())
            .filter(|s| s.starts_with("Буфер сейчас:"))
            .collect();
        assert_eq!(labels, expected);
    };
    app.ws
        .snapshot
        .profiles
        .last_mut()
        .unwrap()
        .rdp_options
        .clipboard = both;
    app.pick_profile("rdp", true);
    let a = app.ws.active.unwrap();
    state(a, Stage::Connected);
    screen(a);
    access(a, both, true);
    let mut snapshot = app.ws.snapshot.clone();
    snapshot.profiles.last_mut().unwrap().rdp_options.clipboard = one;
    tx.send(Event::Snapshot(snapshot)).unwrap();
    check(&mut app, 0.1, &["Буфер сейчас: оба направления"]);
    app.pick_profile("rdp", true);
    let b = app.ws.active.unwrap();
    assert_ne!(a, b);
    state(b, Stage::Connected);
    screen(b);
    access(b, one, false);
    check(&mut app, 0.2, &["Буфер сейчас: ожидание канала"]);
    access(b, one, true);
    check(&mut app, 0.3, &["Буфер сейчас: только из сеанса"]);
    app.ws.focus(a);
    check(&mut app, 0.4, &["Буфер сейчас: оба направления"]);
    state(a, Stage::Connecting);
    state(a, Stage::Connected);
    access(a, both, true);
    check(&mut app, 0.5, &[]);
    screen(a);
    access(a, Policy::default(), false);
    check(&mut app, 0.6, &["Буфер сейчас: выключен"]);
    app.ws.focus(b);
    check(&mut app, 0.7, &["Буфер сейчас: только из сеанса"]);
}

#[test]
fn center_stop_drives_freezes_panes_and_modes_and_counts_only_acks() {
    use super::tests::click_text;
    use ptsr_model::rdp::DriveAccess::{ReadOnlyFolder, SingleFile, WritableFolder};
    let (mut app, ctx, tx, commands) = fixture_rdp();
    let drive = |pane, access| tx.send(Event::RdpDriveAccess { pane, access }).unwrap();
    let [a, b, c] = [Some(WritableFolder), Some(ReadOnlyFolder), None].map(|access| {
        app.pick_profile("rdp", true);
        let pane = app.ws.active.unwrap();
        tx.send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
        tx.send(Event::RdpScreen {
            pane,
            screen: Screen::default(),
        })
        .unwrap();
        drive(pane, access);
        pane
    });
    open_empty_security_overview(&mut app, &ctx, &tx, &commands);
    let stop = "Отключить P: во всех панелях…";
    let confirm = "Подтвердить отключение P:";
    let counts = "Папка с записью: 1 · Только чтение: 1 · Один файл: 0";
    click_text(&mut app, &ctx, 1., stop);
    let preview = frame(&mut app, &ctx, 1.1, vec![]);
    label(&preview, "Панелей для отключения: 2");
    label(&preview, counts);
    click_text(&mut app, &ctx, 1.4, "Отмена");
    assert_no_overview_requests(&commands);
    for (i, mode) in [ReadOnlyFolder, WritableFolder].into_iter().enumerate() {
        let t = 2. + i as f64;
        click_text(&mut app, &ctx, t, stop);
        let pos = label(&frame(&mut app, &ctx, t + 0.1, vec![]), confirm);
        if i == 0 {
            drive(b, None);
            drive(c, Some(mode));
        } else {
            drive(a, Some(ReadOnlyFolder));
            drive(c, Some(mode));
        }
        click_at(&mut app, &ctx, t + 0.4, pos);
        let changed = frame(&mut app, &ctx, t + 0.5, vec![]);
        label(&changed, counts);
        label(
            &changed,
            "Панели или права изменились. Проверьте список заново.",
        );
        assert_no_overview_requests(&commands);
        click_text(&mut app, &ctx, t + 0.8, "Отмена");
    }
    drive(c, Some(SingleFile));
    click_text(&mut app, &ctx, 4.2, stop);
    app.ws.tabs.swap(0, 2);
    click_text(&mut app, &ctx, 4.6, confirm);
    let sent: Vec<_> = commands.try_iter().collect();
    assert!(
        matches!(&sent[..],[Command::StopRdpDrive{pane:x},Command::StopRdpDrive{pane:y}] if (*x,*y)==(a,c))
    );
    label(
        &frame(&mut app, &ctx, 4.9, vec![]),
        "Папка с записью: 0 · Только чтение: 1 · Один файл: 1",
    );
    drive(c, None);
    label(
        &frame(&mut app, &ctx, 5.2, vec![]),
        "Папка с записью: 0 · Только чтение: 1 · Один файл: 0",
    );
    drive(a, None);
    let done = frame(&mut app, &ctx, 5.5, vec![]);
    label(
        &done,
        "Папка с записью: 0 · Только чтение: 0 · Один файл: 0",
    );
    assert!(!has_text(&done, stop));
    assert_no_overview_requests(&commands);
}

#[test]
fn center_stop_drives_partial_queue_does_not_clear_access() {
    use super::tests::click_text;
    use ptsr_model::command_queue::{Delivery, channel};
    let (source, ctx, _events, _cmd) = fixture_rdp();
    let (tx, queue) = channel(1);
    let (_events, rx) = std::sync::mpsc::channel();
    let mut app = PtsrApp::new(tx, rx);
    app.ws.event(Event::Snapshot(source.ws.snapshot.clone()));
    let [a, _b] = std::array::from_fn(|_| {
        app.pick_profile("rdp", true);
        let pane = app.ws.active.unwrap();
        assert!(matches!(
            queue.recv(),
            Delivery::Command(Command::ConnectChecked { .. })
        ));
        app.ws.event(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        });
        app.ws.event(Event::RdpScreen {
            pane,
            screen: Screen::default(),
        });
        app.ws.event(Event::RdpDriveAccess {
            pane,
            access: Some(ptsr_model::rdp::DriveAccess::WritableFolder),
        });
        pane
    });
    frame(&mut app, &ctx, 0.1, vec![]);
    click_text(&mut app, &ctx, 0.5, "Безопасность…");
    for i in 0..2 {
        let t = 1. + i as f64;
        click_text(&mut app, &ctx, t, "Отключить P: во всех панелях…");
        click_text(&mut app, &ctx, t + 0.4, "Подтвердить отключение P:");
        let out = frame(&mut app, &ctx, t + 0.6, vec![]);
        label(&out, "Папка с записью: 2 · Только чтение: 0 · Один файл: 0");
        label(
            &out,
            &format!("Не отправлено: {}. Проверьте доступ и повторите.", 2 - i),
        );
        if i == 0 {
            assert!(matches!(
                queue.recv(),
                Delivery::Command(Command::ReadSecurityOverview { .. })
            ));
        } else {
            assert!(
                matches!(queue.recv(),Delivery::Command(Command::StopRdpDrive{pane}) if pane==a)
            );
        }
    }
    app.ws.event(Event::RdpDriveAccess {
        pane: a,
        access: None,
    });
    label(
        &frame(&mut app, &ctx, 3., vec![]),
        "Папка с записью: 1 · Только чтение: 0 · Один файл: 0",
    );
}

#[test]
fn security_counts_live_panes_even_when_the_saved_profile_is_the_same() {
    use ptsr_model::rdp::DriveAccess::{ReadOnlyFolder, SingleFile, WritableFolder};
    let (mut app, ctx, tx, commands) = fixture_rdp();
    let drive = |pane, access| tx.send(Event::RdpDriveAccess { pane, access }).unwrap();
    let screen = |pane| {
        tx.send(Event::RdpScreen {
            pane,
            screen: Screen::default(),
        })
        .unwrap()
    };
    let state = |pane, stage| {
        tx.send(Event::State {
            pane,
            stage,
            message: String::new(),
        })
        .unwrap()
    };
    let [a, b, c] = [WritableFolder, ReadOnlyFolder, SingleFile].map(|mode| {
        app.pick_profile("rdp", true);
        let id = app.ws.active.unwrap();
        state(id, Stage::Connected);
        drive(id, Some(mode)); // No screen yet: this must not be latched.
        id
    });
    assert!(a != b && b != c && c != a);
    app.ws.focus(a);
    open_empty_security_overview(&mut app, &ctx, &tx, &commands);
    let mut time = 0.7;
    let mut check = |app: &mut PtsrApp, w, ro, f| {
        time += 0.1;
        let out = frame(app, &ctx, time, vec![]);
        label(&out, "Папки с записью: 0");
        label(
            &out,
            &format!("Папка с записью: {w} · Только чтение: {ro} · Один файл: {f}"),
        );
        assert_no_overview_requests(&commands);
    };
    check(&mut app, 0, 0, 0);
    screen(a);
    check(&mut app, 0, 0, 0);
    drive(a, Some(WritableFolder));
    check(&mut app, 1, 0, 0);
    screen(b);
    drive(b, Some(ReadOnlyFolder));
    check(&mut app, 1, 1, 0);
    screen(c);
    drive(c, Some(SingleFile));
    check(&mut app, 1, 1, 1);
    drive(c, Some(SingleFile));
    app.ws.focus(b);
    check(&mut app, 1, 1, 1);
    drive(a, None);
    check(&mut app, 0, 1, 1);
    app.ws.close(b);
    check(&mut app, 0, 0, 1);
    drive(a, Some(SingleFile));
    check(&mut app, 0, 0, 2);
    state(c, Stage::Closed);
    check(&mut app, 0, 0, 1);
    app.ws.close(a);
    check(&mut app, 0, 0, 0);
}

fn open_empty_security_overview(
    app: &mut PtsrApp,
    ctx: &egui::Context,
    tx: &Sender<Event>,
    commands: &Receiver<Command>,
) {
    frame(app, ctx, 0.1, vec![]);
    super::tests::click_text(app, ctx, 0.5, "Безопасность…");
    let requests: Vec<_> = commands
        .try_iter()
        .filter_map(|cmd| match cmd {
            Command::ReadSecurityOverview { request } => Some(request),
            _ => None,
        })
        .collect();
    let [request] = requests[..] else {
        panic!("expected one overview")
    };
    tx.send(Event::SecurityOverview {
        request,
        overview: Some(ptsr_model::SecurityOverview {
            ssh_pins: 0,
            rdp_pins: 0,
            drives: Default::default(),
            to_remote: 0,
            to_local: 0,
            drafts_used: Some(0),
        }),
    })
    .unwrap();
    frame(app, ctx, 0.6, vec![]);
}

fn assert_no_overview_requests(commands: &Receiver<Command>) {
    assert!(commands.try_iter().all(|cmd| matches!(
        cmd,
        Command::Close(_) | Command::SaveLayout { .. } | Command::RdpResize { .. }
    )));
}

#[test]
fn security_counts_text_directions_and_waiting_per_connected_pane() {
    use ptsr_model::rdp::clipboard::Policy;
    let (mut app, ctx, tx, commands) = fixture_rdp();
    let text = |pane, to_remote, to_local, ready| {
        tx.send(Event::RdpTextAccess {
            pane,
            policy: Policy {
                to_remote,
                to_local,
            },
            ready,
        })
        .unwrap();
    };
    let [a, b, c] = std::array::from_fn(|_| {
        app.pick_profile("rdp", true);
        let pane = app.ws.active.unwrap();
        tx.send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
        text(pane, true, true, true); // No screen yet.
        tx.send(Event::RdpScreen {
            pane,
            screen: Screen::default(),
        })
        .unwrap();
        pane
    });
    app.ws.focus(a);
    open_empty_security_overview(&mut app, &ctx, &tx, &commands);
    let mut time = 0.7;
    let mut check = |app: &mut PtsrApp, send, receive, waiting| {
        time += 0.1;
        let out = frame(app, &ctx, time, vec![]);
        label(&out, "На сервер: 0");
        label(&out, "С сервера: 0");
        label(
            &out,
            &format!("На сервер: {send} · С сервера: {receive} · Ожидают канала: {waiting}"),
        );
        assert_no_overview_requests(&commands);
    };
    check(&mut app, 0, 0, 0);
    text(a, true, true, true);
    text(b, true, false, true);
    text(c, false, true, false);
    check(&mut app, 2, 1, 1);
    text(a, true, true, true);
    check(&mut app, 2, 1, 1);
    app.ws.focus(b);
    check(&mut app, 2, 1, 1);
    text(a, true, true, false);
    check(&mut app, 1, 0, 2);
    text(a, false, false, false);
    check(&mut app, 1, 0, 1);
    text(c, false, true, true);
    check(&mut app, 1, 1, 0);
    app.ws.close(b);
    check(&mut app, 0, 1, 0);
    tx.send(Event::State {
        pane: c,
        stage: Stage::Closed,
        message: String::new(),
    })
    .unwrap();
    check(&mut app, 0, 0, 0);
}

#[test]
fn live_drive_access_belongs_to_one_desktop_not_its_profile_or_message() {
    use ptsr_model::rdp::DriveAccess::{ReadOnlyFolder, SingleFile, WritableFolder};
    let (mut app, ctx, tx, _cmd) = fixture_rdp();
    let state = |pane, stage| {
        tx.send(Event::State {
            pane,
            stage,
            message: String::new(),
        })
        .unwrap()
    };
    let screen = |pane| {
        tx.send(Event::RdpScreen {
            pane,
            screen: Screen::default(),
        })
        .unwrap()
    };
    let drive = |pane, access| tx.send(Event::RdpDriveAccess { pane, access }).unwrap();
    app.pick_profile("rdp", true);
    let a = app.ws.active.unwrap();
    state(a, Stage::Connected);
    screen(a);
    drive(a, Some(WritableFolder));
    tx.send(Event::RdpMessage {
        pane: a,
        message: "Display Control".into(),
    })
    .unwrap();
    let rw = "Сейчас P: папка, чтение и запись";
    let ro = "Сейчас P: папка, только чтение";
    let file = "Сейчас P: один файл, только чтение";
    let first = frame(&mut app, &ctx, 0.1, vec![]);
    assert!(has_text(&first, rw) && has_text(&first, "Display Control"));
    app.pick_profile("rdp", true);
    let b = app.ws.active.unwrap();
    assert_ne!(a, b);
    state(b, Stage::Connected);
    screen(b);
    drive(b, Some(SingleFile));
    let second = frame(&mut app, &ctx, 0.2, vec![]);
    assert!(has_text(&second, file) && !has_text(&second, rw));
    app.ws.focus(a);
    let back = frame(&mut app, &ctx, 0.3, vec![]);
    assert!(has_text(&back, rw) && !has_text(&back, file));
    drive(a, None);
    assert!(!has_text(&frame(&mut app, &ctx, 0.4, vec![]), "Сейчас P:"));
    drive(a, Some(ReadOnlyFolder));
    assert!(has_text(&frame(&mut app, &ctx, 0.5, vec![]), ro));
    state(a, Stage::Connecting);
    drive(a, Some(WritableFolder));
    state(a, Stage::Connected);
    drive(a, Some(WritableFolder));
    assert!(!has_text(&frame(&mut app, &ctx, 0.6, vec![]), "Сейчас P:"));
    screen(a);
    assert!(!has_text(&frame(&mut app, &ctx, 0.7, vec![]), "Сейчас P:"));
    app.ws.focus(b);
    assert!(has_text(&frame(&mut app, &ctx, 0.8, vec![]), file));
}

#[test]
fn the_pane_shows_measured_rate_and_latency_after_they_are_measured() {
    use ptsr_model::rdp::metrics::Reading;
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    app.pick_profile("rdp", true);
    let pane = app.ws.active.unwrap();
    cmd.try_recv().unwrap();
    tx.send(Event::State {
        pane,
        stage: Stage::Connected,
        message: String::new(),
    })
    .unwrap();
    let screen = Screen::default();
    assert!(screen.update(80, 60, &[9, 8, 7, 255].repeat(80 * 60)));
    tx.send(Event::RdpScreen { pane, screen }).unwrap();
    let before = frame(&mut app, &ctx, 0.1, vec![]);
    assert!(
        has_text(&before, "Задержка и кадры: не измерено"),
        "no number is shown before anything was measured"
    );
    tx.send(Event::RdpMetrics {
        pane,
        reading: Reading {
            fps: Some(24.0),
            latency_ms: Some(41),
            frames: 120,
        },
    })
    .unwrap();
    let after = frame(&mut app, &ctx, 1.2, vec![]);
    assert!(has_text(&after, "24.0 кадра/с"), "measured rate is shown");
    assert!(
        has_text(&after, "ввод → кадр 41 мс"),
        "measured latency is shown"
    );
    assert!(
        !has_text(&after, "Задержка и кадры: не измерено"),
        "the placeholder does not stay once numbers exist"
    );
    // A frame-only update must not invent a fresh latency: only a frame that
    // follows an input can be measured as one.
    tx.send(Event::RdpMetrics {
        pane,
        reading: Reading {
            fps: Some(24.0),
            latency_ms: Some(41),
            frames: 121,
        },
    })
    .unwrap();
    let later = frame(&mut app, &ctx, 2.2, vec![]);
    assert!(has_text(&later, "ввод → кадр 41 мс"));
    tx.send(Event::RdpMetrics {
        pane,
        reading: Reading {
            fps: None,
            latency_ms: Some(41),
            frames: 121,
        },
    })
    .unwrap();
    let idle = frame(&mut app, &ctx, 5.2, vec![]);
    assert!(has_text(&idle, "кадров/с не измерено"));
    assert!(has_text(&idle, "ввод → кадр 41 мс"));
    assert!(!has_text(&idle, "24.0 кадра/с"));
    tx.send(Event::RdpMetrics {
        pane,
        reading: Reading {
            frames: 122,
            ..Reading::default()
        },
    })
    .unwrap();
    let unmeasured = frame(&mut app, &ctx, 6.2, vec![]);
    assert!(has_text(&unmeasured, "Всего кадров: 122"));
    assert!(!has_text(&unmeasured, "мало для оценки"));
    assert!(!has_text(&unmeasured, "ввод → кадр 41 мс"));
}

#[test]
fn grant_busy_queue_requires_explicit_retry_and_never_replays_a_revoke() {
    use ptsr_model::command_queue::{self, Delivery};
    let (fixture, ctx, _events, _cmd) = fixture_rdp();
    let (tx, commands) = command_queue::channel(1);
    let (_events, rx) = std::sync::mpsc::channel();
    let mut app = PtsrApp::new(tx, rx);
    app.ws.event(Event::Snapshot(fixture.ws.snapshot.clone()));
    let p = app.ws.snapshot.profiles.last().unwrap().clone();
    app.dialog = Some(Dialog::Profile(ProfileForm::new(Some(p), String::new())));
    let fill = |app: &mut PtsrApp| assert!(app.ws.send(Command::AddFolder("busy".into())));
    let drain = || {
        assert!(matches!(
            commands.recv(),
            Delivery::Command(Command::AddFolder(_))
        ))
    };
    fill(&mut app);
    frame(&mut app, &ctx, 0.1, vec![]);
    super::tests::click_text(&mut app, &ctx, 0.3, "Локальная папка");
    let shot = frame(&mut app, &ctx, 0.4, vec![]);
    assert!(has_text(&shot, "Запрос папки не отправлен"));
    assert!(!has_text(&shot, "Чтение согласия"));
    assert!(!has_text(&shot, "Диск не передаётся"));
    drain();
    for t in [0.5, 0.6, 0.7] {
        let shot = frame(&mut app, &ctx, t, vec![]);
        assert!(has_text(&shot, "Запрос папки не отправлен"));
        assert!(app.ws.share.pending_id().is_none());
    }
    fill(&mut app);
    drain();
    super::tests::click_text(&mut app, &ctx, 0.9, "Обновить");
    frame(&mut app, &ctx, 1.0, vec![]);
    let request = app.ws.share.pending_id().expect("explicit read");
    assert!(
        matches!(commands.recv(), Delivery::Command(Command::RdpShareStatus { request: r, .. }) if r == request)
    );
    app.ws.event(Event::RdpShare {
        request,
        profile: "rdp".into(),
        root: Some("known-folder".into()),
        error: None,
    });
    let confirmed = frame(&mut app, &ctx, 1.1, vec![]);
    assert!(!has_text(&confirmed, "Запрос папки не отправлен"));
    assert!(has_text(&confirmed, "known-folder"));
    fill(&mut app);
    super::tests::click_text(&mut app, &ctx, 1.3, "Отозвать");
    drain();
    for t in [1.4, 1.5, 1.6] {
        let shot = frame(&mut app, &ctx, t, vec![]);
        assert!(has_text(&shot, "Изменение не отправлено"));
        assert!(has_text(&shot, "known-folder"));
        assert!(app.ws.share.pending_id().is_none());
    }
    fill(&mut app);
    drain();
}

#[test]
fn grant_timeout_shows_unknown_and_refresh_recovers_without_claiming_a_revoke() {
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    let p = app.ws.snapshot.profiles.last().unwrap().clone();
    app.dialog = Some(Dialog::Profile(ProfileForm::new(Some(p), String::new())));
    frame(&mut app, &ctx, 0.1, vec![]);
    super::tests::click_text(&mut app, &ctx, 0.3, "Локальная папка");
    cmd.try_iter().for_each(drop);
    let late = || std::time::Instant::now() + std::time::Duration::from_secs(60);
    assert!(app.ws.expire_share(late()));
    let shot = frame(&mut app, &ctx, 0.4, vec![]);
    assert!(!has_text(&shot, "Диск не передаётся"));
    assert!(has_text(&shot, "Статус папки неизвестен"));
    super::tests::click_text(&mut app, &ctx, 0.6, "Обновить");
    frame(&mut app, &ctx, 0.7, vec![]);
    tx.send(Event::RdpShare {
        request: app.ws.share.pending_id().unwrap(),
        profile: "rdp".into(),
        root: Some("last-fixture".into()),
        error: None,
    })
    .unwrap();
    let shot = frame(&mut app, &ctx, 0.8, vec![]);
    assert!(has_text(&shot, "Диск P:"));
    assert!(!has_text(&shot, "в другом окне"));
    super::tests::click_text(&mut app, &ctx, 1.0, "Отозвать");
    assert!(app.ws.expire_share(late()));
    let shot = frame(&mut app, &ctx, 1.1, vec![]);
    assert!(has_text(&shot, "Последняя известная папка"));
    assert!(has_text(&shot, "last-fixture"));
    assert!(!has_text(&shot, "Диск P:"));
    assert!(!has_text(&shot, "Состояние канала появится"));
}

#[test]
fn read_only_folder_grant_requires_confirmation_before_replacing_access() {
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    let p = app.ws.snapshot.profiles.last().unwrap().clone();
    app.dialog = Some(Dialog::Profile(ProfileForm::new(Some(p), String::new())));
    frame(&mut app, &ctx, 0.1, vec![]);
    super::tests::click_text(&mut app, &ctx, 0.3, "Локальная папка");
    cmd.try_iter().for_each(drop);
    tx.send(Event::RdpShare {
        request: app.ws.share.pending_id().unwrap(),
        profile: "rdp".into(),
        root: Some("previous-folder".into()),
        error: None,
    })
    .unwrap();
    let shot = frame(&mut app, &ctx, 0.4, vec![]);
    assert!(has_text(&shot, "Папка (только чтение)"));
    super::tests::click_text(&mut app, &ctx, 0.6, "Папка (только чтение)");
    let shot = frame(&mut app, &ctx, 0.7, vec![]);
    assert!(has_text(&shot, "Разрешить только чтение"));
    super::tests::click_text(&mut app, &ctx, 0.9, "Отменить выбор папки");
    let shot = frame(&mut app, &ctx, 1.0, vec![]);
    assert!(has_text(&shot, "previous-folder"));
    assert!(!has_text(&shot, "Разрешить только чтение"));
    assert!(cmd.try_iter().next().is_none());
}

#[test]
fn single_file_grant_is_explicit_and_cancel_preserves_the_folder() {
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    let p = app.ws.snapshot.profiles.last().unwrap().clone();
    app.dialog = Some(Dialog::Profile(ProfileForm::new(Some(p), String::new())));
    frame(&mut app, &ctx, 0.1, vec![]);
    super::tests::click_text(&mut app, &ctx, 0.3, "Локальная папка");
    cmd.try_iter().for_each(drop);
    tx.send(Event::RdpShare {
        request: app.ws.share.pending_id().unwrap(),
        profile: "rdp".into(),
        root: Some("previous-folder".into()),
        error: None,
    })
    .unwrap();
    let shot = frame(&mut app, &ctx, 0.4, vec![]);
    assert!(has_text(&shot, "Один файл (только чтение)"));
    super::tests::click_text(&mut app, &ctx, 0.6, "Один файл (только чтение)");
    let shot = frame(&mut app, &ctx, 0.7, vec![]);
    assert!(has_text(&shot, "Разрешить чтение"));
    super::tests::click_text(&mut app, &ctx, 0.9, "Отменить выбор файла");
    let shot = frame(&mut app, &ctx, 1.0, vec![]);
    assert!(has_text(&shot, "previous-folder"));
    assert!(!has_text(&shot, "Разрешить чтение"));
    assert!(cmd.try_iter().next().is_none());
}

#[test]
fn the_grant_page_shows_the_measured_channel_instead_of_the_folder_setting() {
    let (mut app, ctx, tx, _cmd) = fixture_rdp();
    let p = app.ws.snapshot.profiles.last().unwrap().clone();
    app.dialog = Some(Dialog::Profile(ProfileForm::new(Some(p), String::new())));
    let mut time = 0.1;
    frame(&mut app, &ctx, time, vec![]);
    time += 0.2;
    let shot = super::tests::click_text(&mut app, &ctx, time, "Локальная папка");
    assert!(
        has_text(&shot, "Чтение согласия"),
        "the page asks the store before claiming anything"
    );
    tx.send(Event::RdpShare {
        request: app.ws.share.pending_id().unwrap(),
        profile: "rdp".into(),
        root: Some(std::path::PathBuf::from("share-fixture")),
        error: None,
    })
    .unwrap();
    time += 0.1;
    let shot = frame(&mut app, &ctx, time, vec![]);
    assert!(has_text(&shot, "share-fixture"));
    assert!(
        has_text(&shot, "Состояние канала появится"),
        "a chosen folder is not a confirmed channel"
    );
    tx.send(Event::RdpDrive {
        profile: "rdp".into(),
        folder: std::path::PathBuf::from("share-fixture"),
        state: Some("wait-capabilities".into()),
    })
    .unwrap();
    time += 0.1;
    let shot = frame(&mut app, &ctx, time, vec![]);
    assert!(has_text(&shot, "не подтвердил канал диска"));
    assert!(has_text(&shot, "wait-capabilities"));
    tx.send(Event::RdpDrive {
        profile: "rdp".into(),
        folder: std::path::PathBuf::from("share-fixture"),
        state: None,
    })
    .unwrap();
    time += 0.1;
    let shot = frame(&mut app, &ctx, time, vec![]);
    assert!(has_text(&shot, "подтвердил канал диска"));
    assert!(has_text(&shot, "Диск P:"));
    assert!(has_text(&shot, "как диск P:"));
    assert!(
        !has_text(&shot, "wait-capabilities"),
        "an older refusal must not survive the next session"
    );
    // Another profile's verdict belongs to its own page, not this one.
    tx.send(Event::RdpDrive {
        profile: "other".into(),
        folder: std::path::PathBuf::from("share-fixture"),
        state: Some("wait-announce".into()),
    })
    .unwrap();
    time += 0.1;
    let shot = frame(&mut app, &ctx, time, vec![]);
    assert!(has_text(&shot, "подтвердил канал диска"));
    assert!(!has_text(&shot, "wait-announce"));
    // A verdict measured with another folder cannot describe this grant, even
    // for the same profile: the page falls back to "not measured yet".
    tx.send(Event::RdpDrive {
        profile: "rdp".into(),
        folder: std::path::PathBuf::from("some-other-folder"),
        state: Some("wait-announce".into()),
    })
    .unwrap();
    time += 0.1;
    let shot = frame(&mut app, &ctx, time, vec![]);
    assert!(
        has_text(&shot, "Состояние канала появится"),
        "a folder this page does not show was never measured here"
    );
    assert!(!has_text(&shot, "wait-announce"));
}

/// The revoke on the "Local folder" page, as the user meets it: one click sends
/// one command for the folder that is on screen, the page waits for the store,
/// a refusal keeps the folder with its reason, and a taken revoke leaves no
/// folder and no promise of a channel.
#[test]
fn the_revoke_button_sends_one_command_for_the_folder_and_a_refusal_keeps_it() {
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    let p = app.ws.snapshot.profiles.last().unwrap().clone();
    app.dialog = Some(Dialog::Profile(ProfileForm::new(Some(p), String::new())));
    let mut time = 0.1;
    frame(&mut app, &ctx, time, vec![]);
    time += 0.2;
    super::tests::click_text(&mut app, &ctx, time, "Локальная папка");
    cmd.try_iter().for_each(drop); // the store read the page itself asks for
    tx.send(Event::RdpShare {
        request: app.ws.share.pending_id().unwrap(),
        profile: "rdp".into(),
        root: Some(std::path::PathBuf::from("share-fixture")),
        error: None,
    })
    .unwrap();
    time += 0.1;
    let shot = frame(&mut app, &ctx, time, vec![]);
    assert!(has_text(&shot, "share-fixture"));
    time += 0.2;
    super::tests::click_text(&mut app, &ctx, time, "Отозвать");
    let sent: Vec<Command> = cmd.try_iter().collect();
    assert_eq!(sent.len(), 1, "one click, one command");
    match &sent[0] {
        Command::ClearRdpShare { profile, request } => {
            assert_eq!(profile, "rdp");
            assert_eq!(Some(*request), app.ws.share.pending_id());
        }
        _ => panic!("the page sent another command instead of a revoke"),
    }
    time += 0.1;
    let shot = frame(&mut app, &ctx, time, vec![]);
    assert!(
        has_text(&shot, "Чтение согласия"),
        "the page waits for the store instead of clearing itself"
    );
    tx.send(Event::RdpShare {
        request: app.ws.share.pending_id().unwrap(),
        profile: "rdp".into(),
        root: Some(std::path::PathBuf::from("share-fixture")),
        error: Some("store is read-only".into()),
    })
    .unwrap();
    time += 0.1;
    let shot = frame(&mut app, &ctx, time, vec![]);
    assert!(
        has_text(&shot, "share-fixture"),
        "a refusal keeps the folder"
    );
    assert!(has_text(&shot, "store is read-only"));
    assert!(has_text(&shot, "Без изменений."));
    assert!(has_text(&shot, "Диск P:"));
    assert!(!has_text(&shot, "Статус папки неизвестен"));
    // The same button works again, and this time the store takes the revoke.
    time += 0.2;
    super::tests::click_text(&mut app, &ctx, time, "Отозвать");
    tx.send(Event::RdpShare {
        request: app.ws.share.pending_id().unwrap(),
        profile: "rdp".into(),
        root: None,
        error: None,
    })
    .unwrap();
    time += 0.1;
    let shot = frame(&mut app, &ctx, time, vec![]);
    assert!(has_text(&shot, "Диск не передаётся"));
    assert!(
        !has_text(&shot, "Состояние канала появится"),
        "no folder means no channel to promise"
    );
}

/// A grant can change under an open page. A read that comes back with another
/// folder names the change instead of quietly swapping what is on screen, and a
/// revoke this very page sent is not blamed on another window.
#[test]
fn a_grant_changed_in_another_window_is_named_and_an_own_revoke_is_not() {
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    let p = app.ws.snapshot.profiles.last().unwrap().clone();
    app.dialog = Some(Dialog::Profile(ProfileForm::new(Some(p), String::new())));
    let mut time = 0.1;
    frame(&mut app, &ctx, time, vec![]);
    time += 0.2;
    super::tests::click_text(&mut app, &ctx, time, "Локальная папка");
    cmd.try_iter().for_each(drop);
    tx.send(Event::RdpShare {
        request: app.ws.share.pending_id().unwrap(),
        profile: "rdp".into(),
        root: Some(std::path::PathBuf::from("share-fixture")),
        error: None,
    })
    .unwrap();
    time += 0.1;
    let shot = frame(&mut app, &ctx, time, vec![]);
    assert!(has_text(&shot, "share-fixture"));
    assert!(
        !has_text(&shot, "в другом окне"),
        "a page that saw no change has nothing to explain"
    );
    // Another window revokes the grant; this page only asks again.
    time += 0.2;
    super::tests::click_text(&mut app, &ctx, time, "Обновить");
    time += 0.1;
    frame(&mut app, &ctx, time, vec![]);
    let asked: Vec<Command> = cmd.try_iter().collect();
    assert_eq!(asked.len(), 1, "one refresh, one read");
    tx.send(Event::RdpShare {
        request: app.ws.share.pending_id().unwrap(),
        profile: "rdp".into(),
        root: None,
        error: None,
    })
    .unwrap();
    time += 0.1;
    let shot = frame(&mut app, &ctx, time, vec![]);
    assert!(
        has_text(&shot, "отозвано в другом окне"),
        "a folder that vanished while the page was open is named"
    );
    assert!(has_text(&shot, "Диск не передаётся"));
    // Another window grants a different folder.
    time += 0.2;
    super::tests::click_text(&mut app, &ctx, time, "Обновить");
    time += 0.1;
    frame(&mut app, &ctx, time, vec![]);
    cmd.try_iter().for_each(drop);
    tx.send(Event::RdpShare {
        request: app.ws.share.pending_id().unwrap(),
        profile: "rdp".into(),
        root: Some(std::path::PathBuf::from("other-fixture")),
        error: None,
    })
    .unwrap();
    time += 0.1;
    let shot = frame(&mut app, &ctx, time, vec![]);
    assert!(has_text(&shot, "other-fixture"));
    assert!(
        has_text(&shot, "выдана в другом окне"),
        "a new folder from elsewhere is named too"
    );
    // This page's own revoke is not somebody else's change.
    time += 0.2;
    super::tests::click_text(&mut app, &ctx, time, "Отозвать");
    time += 0.1;
    frame(&mut app, &ctx, time, vec![]);
    let sent: Vec<Command> = cmd.try_iter().collect();
    assert_eq!(sent.len(), 1, "one click, one revoke");
    tx.send(Event::RdpShare {
        request: app.ws.share.pending_id().unwrap(),
        profile: "rdp".into(),
        root: None,
        error: None,
    })
    .unwrap();
    time += 0.1;
    let shot = frame(&mut app, &ctx, time, vec![]);
    assert!(has_text(&shot, "Диск не передаётся"));
    assert!(
        !has_text(&shot, "в другом окне"),
        "a revoke this page sent is not blamed on another window"
    );
}

/// A revoke is not an option while this page's system dialog is still running:
/// the late answer would put the folder back as a fresh write without a new
/// confirmation, so the click produces no command and the page says why.
#[test]
fn the_revoke_is_not_offered_while_the_folder_dialog_is_running() {
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    let p = app.ws.snapshot.profiles.last().unwrap().clone();
    app.dialog = Some(Dialog::Profile(ProfileForm::new(Some(p), String::new())));
    let mut time = 0.1;
    frame(&mut app, &ctx, time, vec![]);
    time += 0.2;
    super::tests::click_text(&mut app, &ctx, time, "Локальная папка");
    cmd.try_iter().for_each(drop);
    tx.send(Event::RdpShare {
        request: app.ws.share.pending_id().unwrap(),
        profile: "rdp".into(),
        root: Some(std::path::PathBuf::from("share-fixture")),
        error: None,
    })
    .unwrap();
    time += 0.1;
    let shot = frame(&mut app, &ctx, time, vec![]);
    assert!(has_text(&shot, "share-fixture"));
    // The dialog counts as running; no window is opened inside the harness.
    match app.dialog.as_mut() {
        Some(Dialog::Profile(form)) => form.pretend_dialog(),
        _ => panic!("the profile dialog must be open"),
    }
    time += 0.2;
    super::tests::click_text(&mut app, &ctx, time, "Отозвать");
    let sent: Vec<Command> = cmd.try_iter().collect();
    assert!(
        sent.is_empty(),
        "a revoke must never race the answer of the folder dialog"
    );
    let shot = frame(&mut app, &ctx, time, vec![]);
    assert!(
        has_text(&shot, "отзыв недоступен"),
        "a grey button is explained instead of staying silent"
    );
    assert!(
        has_text(&shot, "share-fixture"),
        "the folder stays until a real revoke"
    );
}

/// "Refresh" is the only control on the grant page that asks the store again,
/// and that read marks the answer pending: the page drops back to "reading" and
/// the folder picker is disabled. While this page's own system dialog is
/// running, that would hide the very choice being made and make it wait for a
/// second answer — so the click sends no read and the page says why. With no
/// dialog, the same button must still ask exactly once.
#[test]
fn the_refresh_is_not_offered_while_the_folder_dialog_is_running() {
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    let p = app.ws.snapshot.profiles.last().unwrap().clone();
    app.dialog = Some(Dialog::Profile(ProfileForm::new(Some(p), String::new())));
    let mut time = 0.1;
    frame(&mut app, &ctx, time, vec![]);
    time += 0.2;
    super::tests::click_text(&mut app, &ctx, time, "Локальная папка");
    cmd.try_iter().for_each(drop);
    tx.send(Event::RdpShare {
        request: app.ws.share.pending_id().unwrap(),
        profile: "rdp".into(),
        root: Some(std::path::PathBuf::from("share-fixture")),
        error: None,
    })
    .unwrap();
    time += 0.1;
    let shot = frame(&mut app, &ctx, time, vec![]);
    assert!(has_text(&shot, "share-fixture"));
    // The plain case: one click, one read.
    time += 0.2;
    super::tests::click_text(&mut app, &ctx, time, "Обновить");
    time += 0.1;
    frame(&mut app, &ctx, time, vec![]);
    let asked: Vec<Command> = cmd.try_iter().collect();
    assert_eq!(asked.len(), 1, "a refresh must ask the store again");
    match &asked[0] {
        Command::RdpShareStatus { profile, request } => {
            assert_eq!(profile, "rdp");
            assert_eq!(Some(*request), app.ws.share.pending_id());
        }
        _ => panic!("the page sent another command instead of a read"),
    }
    tx.send(Event::RdpShare {
        request: app.ws.share.pending_id().unwrap(),
        profile: "rdp".into(),
        root: Some(std::path::PathBuf::from("share-fixture")),
        error: None,
    })
    .unwrap();
    time += 0.1;
    let shot = frame(&mut app, &ctx, time, vec![]);
    assert!(has_text(&shot, "share-fixture"), "the answer came back");
    // The dialog counts as running; no window is opened inside the harness.
    match app.dialog.as_mut() {
        Some(Dialog::Profile(form)) => form.pretend_dialog(),
        _ => panic!("the profile dialog must be open"),
    }
    time += 0.2;
    super::tests::click_text(&mut app, &ctx, time, "Обновить");
    time += 0.1;
    let shot = frame(&mut app, &ctx, time, vec![]);
    let sent: Vec<Command> = cmd.try_iter().collect();
    assert!(
        sent.is_empty(),
        "a read must never race the answer of the folder dialog"
    );
    assert!(
        has_text(&shot, "«Обновить» недоступно"),
        "a grey button is explained instead of staying silent"
    );
    assert!(
        has_text(&shot, "share-fixture"),
        "the folder on screen is not dropped by a refused refresh"
    );
}
