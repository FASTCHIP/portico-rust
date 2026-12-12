use super::*;
use crate::tools::Tool;
use eframe::egui::{Color32, FullOutput, Pos2, RawInput, Rect, Shape};
use portico_model::{Entry, Snapshot};
use std::sync::mpsc::{Receiver, Sender, channel};

pub(super) fn fixture() -> (PorticoApp, Sender<Event>, Receiver<Command>) {
    let (tx, command_rx) = channel();
    let (event_tx, rx) = channel();
    let ssh = ProfileMeta {
        icon: None,
        resolution: Default::default(),
        rdp_options: Default::default(),
        gateway: None,
        id: "ssh-1".into(),
        name: "QA target".into(),
        folder: "Ops/Unix".into(),
        protocol: Protocol::Ssh,
        host: "fixture.invalid".into(),
        port: 22,
        username: "qa".into(),
        has_password: true,
        tags: Vec::new(),
    };
    let snapshot = Snapshot {
        profiles: vec![ssh],
        // Unrelated UI fixtures expect no background monitor commands.
        settings: Settings {
            ssh_metrics: false,
            ..Default::default()
        },
        ..Default::default()
    };
    event_tx.send(Event::Snapshot(snapshot)).unwrap();
    (PorticoApp::new(tx, rx), event_tx, command_rx)
}

#[test]
fn monitoring_follows_only_the_active_connected_ssh_pane() {
    let (mut app, tx, rx) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    app.ws.snapshot.settings.ssh_metrics = true;
    let mut panes = Vec::new();
    for i in 1..=2 {
        app.pick_profile("ssh-1", true);
        let pane = app.ws.active.unwrap();
        tx.send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
        frame(&mut app, &ctx, i as f64, vec![]);
        let watches = rx
            .try_iter()
            .filter_map(|c| {
                if let Command::WatchMetrics { pane, enable } = c {
                    Some((pane, enable))
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();
        if let Some(old) = panes.last() {
            assert_eq!(watches, vec![(*old, false), (pane, true)]);
        } else {
            assert_eq!(watches, vec![(pane, true)]);
        }
        panes.push(pane);
    }
    tx.send(Event::Metrics {
        pane: panes[0],
        state: portico_model::MetricsState::Timeout,
    })
    .unwrap();
    let picture = frame(&mut app, &ctx, 3., vec![]);
    assert!(!has_text(&picture, "Сервер не ответил"));
    assert!(app.ws.tab(panes[0]).unwrap().metrics.is_none());
    tx.send(Event::Metrics {
        pane: panes[1],
        state: portico_model::MetricsState::Unavailable,
    })
    .unwrap();
    let picture = frame(&mut app, &ctx, 4., vec![]);
    assert!(has_text(&picture, "Счётчики Linux недоступны"));
    click_at(&mut app, &ctx, 4.2, label(&picture, "Повторить опрос"));
    assert!(
        rx.try_iter()
            .any(|c| matches!(c,Command::WatchMetrics{pane,enable:true} if pane==panes[1]))
    );
}
#[test]
fn bounded_ui_key_release_cancels_only_its_rdp_pane_and_window_drop_shuts_down() {
    use portico_model::{
        command_queue::{self, Delivery},
        rdp::Input,
    };
    let (tx, commands) = command_queue::channel(1);
    let (_events, rx) = channel();
    let mut app = PorticoApp::new(tx, rx);
    let ws = &mut app.ws;
    ws.local();
    let local = ws.active.unwrap();
    assert!(
        matches!(commands.recv(), Delivery::Command(Command::OpenLocal { pane, .. }) if pane == local)
    );
    ws.event(Event::Snapshot(Snapshot {
        profiles: vec![ProfileMeta {
            icon: None,
            resolution: Default::default(),
            rdp_options: Default::default(),
            gateway: None,
            id: "rdp".into(),
            name: "Fixture".into(),
            folder: String::new(),
            protocol: Protocol::Rdp,
            host: "fixture.invalid".into(),
            port: 3389,
            username: "qa".into(),
            has_password: false,
            tags: Vec::new(),
        }],
        ..Default::default()
    }));
    ws.pick("rdp");
    ws.connect();
    let rdp = ws.active.unwrap();
    assert!(
        matches!(commands.recv(), Delivery::Command(Command::ConnectChecked { pane, .. }) if pane == rdp)
    );
    for pane in [local, rdp] {
        ws.event(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        });
    }
    for down in [true, false] {
        ws.send_rdp(
            rdp,
            vec![Input::Key {
                code: 0x1e,
                extended: false,
                down,
            }],
        );
    }
    assert_eq!(ws.tab(rdp).unwrap().stage, Stage::Failed);
    assert_eq!(ws.tab(local).unwrap().stage, Stage::Connected);
    assert!(!ws.offline);
    assert_eq!(ws.active, Some(rdp));
    assert!(
        matches!(commands.recv(), Delivery::Close { pane, input_rejected: true } if pane == rdp)
    );
    ws.event(Event::State {
        pane: rdp,
        stage: Stage::Connected,
        message: String::new(),
    });
    assert_eq!(ws.tab(rdp).unwrap().stage, Stage::Failed);

    assert!(ws.send(Command::Resize {
        pane: local,
        cols: 81,
        rows: 24
    }));
    ws.local(); // full: an unrelated Click must not take the backend offline
    assert!(!ws.offline);
    assert_eq!(ws.tabs.len(), 2);
    ws.close(local); // full: close must still arrive ahead of normal commands
    assert!(
        matches!(commands.recv(), Delivery::Close { pane, input_rejected: false } if pane == local)
    );
    assert!(ws.send(Command::AddFolder("not dispatched at shutdown".into())));
    drop(app);
    assert!(matches!(commands.recv(), Delivery::Shutdown));
}
pub(super) fn frame(
    app: &mut PorticoApp,
    ctx: &egui::Context,
    time: f64,
    events: Vec<egui::Event>,
) -> FullOutput {
    frame_at(app, ctx, time, events, Vec2::new(1100.0, 720.0))
}
pub(super) fn frame_at(
    app: &mut PorticoApp,
    ctx: &egui::Context,
    time: f64,
    events: Vec<egui::Event>,
    size: Vec2,
) -> FullOutput {
    ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
            time: Some(time),
            events,
            ..Default::default()
        },
        |ui| app.show(ui),
    )
}
fn collect(shape: &Shape, text: &mut Vec<(String, Pos2)>, colors: &mut Vec<Color32>) {
    match shape {
        Shape::Vec(items) => {
            for s in items {
                collect(s, text, colors);
            }
        }
        Shape::Text(s) => text.push((
            s.galley.job.text.clone(),
            s.pos + s.galley.rect.center().to_vec2(),
        )),
        Shape::Rect(s) => colors.push(s.fill),
        _ => {}
    }
}
pub(super) fn inspect(output: &FullOutput) -> (Vec<(String, Pos2)>, Vec<Color32>) {
    let mut text = vec![];
    let mut colors = vec![];
    for s in &output.shapes {
        collect(&s.shape, &mut text, &mut colors);
    }
    (text, colors)
}
fn click(pos: Pos2) -> Vec<egui::Event> {
    vec![
        egui::Event::PointerMoved(pos),
        egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        },
        egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        },
    ]
}
pub(super) fn click_at(app: &mut PorticoApp, ctx: &egui::Context, time: f64, pos: Pos2) {
    frame(app, ctx, time - 0.01, vec![egui::Event::PointerMoved(pos)]);
    frame(app, ctx, time, click(pos));
}
pub(super) fn click_at_size(
    app: &mut PorticoApp,
    ctx: &egui::Context,
    time: f64,
    pos: Pos2,
    size: Vec2,
) {
    frame_at(
        app,
        ctx,
        time - 0.01,
        vec![egui::Event::PointerMoved(pos)],
        size,
    );
    frame_at(app, ctx, time, click(pos), size);
}
pub(super) fn text_fonts(output: &FullOutput) -> Vec<(String, egui::FontId)> {
    fn walk(shape: &Shape, out: &mut Vec<(String, egui::FontId)>) {
        match shape {
            Shape::Vec(items) => {
                for item in items {
                    walk(item, out);
                }
            }
            Shape::Text(text) => {
                if let Some(section) = text.galley.job.sections.first() {
                    out.push((text.galley.job.text.clone(), section.format.font_id.clone()));
                }
            }
            _ => {}
        }
    }
    let mut out = vec![];
    for shape in &output.shapes {
        walk(&shape.shape, &mut out);
    }
    out
}
pub(super) fn text_colors(output: &FullOutput) -> Vec<(String, Color32)> {
    fn walk(shape: &Shape, out: &mut Vec<(String, Color32)>) {
        match shape {
            Shape::Vec(items) => {
                for item in items {
                    walk(item, out);
                }
            }
            Shape::Text(text) => {
                let color = text
                    .override_text_color
                    .or_else(|| {
                        text.galley
                            .job
                            .sections
                            .first()
                            .map(|section| section.format.color)
                    })
                    .unwrap_or(text.fallback_color);
                out.push((text.galley.job.text.clone(), color));
            }
            _ => {}
        }
    }
    let mut out = vec![];
    for shape in &output.shapes {
        walk(&shape.shape, &mut out);
    }
    out
}
pub(super) fn label(output: &FullOutput, name: &str) -> Pos2 {
    inspect(output)
        .0
        .into_iter()
        .find(|(s, _)| s == name)
        .unwrap_or_else(|| panic!("missing render label {name}"))
        .1
}
pub(super) fn has_text(output: &FullOutput, text: &str) -> bool {
    inspect(output).0.iter().any(|(s, _)| s.contains(text))
}

#[test]
fn find_shortcuts_and_dismissal_do_not_forward_input_into_a_live_pty() {
    let (mut app, event, cmd) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    app.ws.local();
    let id = app.ws.active.unwrap();
    let _ = cmd.recv().unwrap();
    event
        .send(Event::State {
            pane: id,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
    app.focus_terminal = true;
    frame(&mut app, &ctx, 0.1, vec![]);
    event
        .send(Event::Bytes {
            pane: id,
            bytes: b"proof\r\nproof".to_vec(),
        })
        .unwrap();
    frame(&mut app, &ctx, 0.2, vec![]);
    cmd.try_iter().for_each(drop);
    let key = |key, modifiers| egui::Event::Key {
        key,
        modifiers,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
    };
    frame(
        &mut app,
        &ctx,
        0.3,
        vec![key(Key::F, egui::Modifiers::CTRL | egui::Modifiers::SHIFT)],
    );
    assert!(
        app.ws
            .tab_mut(id)
            .unwrap()
            .term_mut()
            .unwrap()
            .find
            .is_some()
    );
    frame(&mut app, &ctx, 0.4, vec![egui::Event::Text("proof".into())]);
    let query = &app
        .ws
        .tab_mut(id)
        .unwrap()
        .term_mut()
        .unwrap()
        .find
        .as_ref()
        .unwrap()
        .query;
    assert_eq!(query, "proof");
    frame(
        &mut app,
        &ctx,
        0.5,
        vec![key(Key::Enter, egui::Modifiers::NONE)],
    );
    frame(&mut app, &ctx, 0.6, vec![]);
    assert_eq!(
        app.ws
            .tab_mut(id)
            .unwrap()
            .term_mut()
            .unwrap()
            .find
            .as_ref()
            .unwrap()
            .hits
            .len(),
        2
    );
    frame(
        &mut app,
        &ctx,
        0.7,
        vec![key(Key::Enter, egui::Modifiers::SHIFT)],
    );
    assert_eq!(
        app.ws
            .tab_mut(id)
            .unwrap()
            .term_mut()
            .unwrap()
            .find
            .as_ref()
            .unwrap()
            .index,
        1
    );
    frame(
        &mut app,
        &ctx,
        0.8,
        vec![
            key(Key::Escape, egui::Modifiers::NONE),
            egui::Event::Text("search-tail".into()),
        ],
    );
    assert!(
        app.ws
            .tab_mut(id)
            .unwrap()
            .term_mut()
            .unwrap()
            .find
            .is_none()
    );
    assert!(
        !cmd.try_iter().any(|c| matches!(c, Command::Input { .. })),
        "a find event leaked into the PTY"
    );
    frame(&mut app, &ctx, 0.9, vec![]);
    frame(
        &mut app,
        &ctx,
        1.0,
        vec![egui::Event::Text("direct".into())],
    );
    assert_eq!(
        cmd.try_iter()
            .filter(|c| matches!(c,Command::Input{pane,bytes}if *pane==id&&bytes==b"direct"))
            .count(),
        1
    );
}

#[test]
fn quick_theme_cycles_without_touching_other_settings() {
    let (mut app, _, commands) = fixture();
    let original = Settings {
        ui_scale_percent: 125,
        ui_font_weight: portico_model::UiFontWeight::Bold,
        font_size: 19,
        ..Settings::default()
    };
    app.ws.snapshot.settings = original.clone();
    for theme in [Theme::Dark, Theme::BlackGreen, Theme::Light] {
        app.set_theme();
        let expected = Settings {
            theme,
            ..original.clone()
        };
        assert_eq!(app.ws.snapshot.settings, expected);
        assert!(matches!(commands.try_recv().unwrap(),Command::SaveSettings(s) if s==expected));
    }
}
#[test]
fn frames_render_both_palettes_languages_and_click_tree_once() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    let light = frame(&mut app, &ctx, 0.05, vec![]);
    assert!(has_text(&light, "Сессии пользователя"));
    assert!(
        inspect(&light)
            .1
            .contains(&rgb(Theme::Light.palette().toolbar_bg))
    );
    assert!(
        !ctx.tessellate(light.shapes.clone(), light.pixels_per_point)
            .is_empty()
    );
    click_at(&mut app, &ctx, 0.1, label(&light, "Тема"));
    assert!(
        matches!(commands.try_recv().unwrap(),Command::SaveSettings(s) if s.theme==Theme::Dark)
    );
    let dark = frame(&mut app, &ctx, 0.15, vec![]);
    assert!(
        inspect(&dark)
            .1
            .contains(&rgb(Theme::Dark.palette().toolbar_bg))
    );
    click_at(&mut app, &ctx, 0.45, label(&dark, "Язык: Русский"));
    assert!(
        matches!(commands.try_recv().unwrap(),Command::SaveSettings(s) if s.language==Language::En && s.theme==Theme::Dark)
    );
    let english = frame(&mut app, &ctx, 0.5, vec![]);
    assert!(has_text(&english, "User sessions"));
    let row = label(&english, "QA target");
    click_at(&mut app, &ctx, 1.2, row);
    assert_eq!(app.ws.selected.as_deref(), Some("ssh-1"));
    assert!(commands.try_recv().is_err());
    click_at(&mut app, &ctx, 1.3, row);
    assert!(
        matches!(commands.try_recv().unwrap(),Command::ConnectChecked{target,..} if target.id=="ssh-1")
    );
    assert!(commands.try_recv().is_err());
}

#[test]
fn challenge_default_cancel_and_failed_connection_remain_separate() {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("not a connect")
    };
    events
        .send(Event::Trust {
            name_mismatch: false,
            pane,
            host: "fixture.invalid".into(),
            port: 22,
            fingerprint: "SHA256:fixture".into(),
        })
        .unwrap();
    frame(&mut app, &ctx, 0.1, vec![]);
    let trust = frame(&mut app, &ctx, 0.2, vec![]);
    assert!(has_text(&trust, "SHA256:fixture"));
    events
        .send(Event::Password {
            pane,
            label: "premature QA password".into(),
        })
        .unwrap();
    let still_trust = frame(&mut app, &ctx, 0.25, vec![]);
    assert!(!has_text(&still_trust, "Использовать файл ключа SSH"));
    assert_eq!(app.ws.challenges.len(), 1);
    let enter = egui::Event::Key {
        key: Key::Enter,
        physical_key: Some(Key::Enter),
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    frame(&mut app, &ctx, 0.3, vec![enter]);
    assert!(
        matches!(commands.try_recv().unwrap(),Command::AnswerTrust{pane:p,accept:false,..} if pane==p)
    );
    assert_ne!(app.ws.tab(pane).unwrap().stage, Stage::Connected);
    events
        .send(Event::State {
            pane,
            stage: Stage::Failed,
            message: "QA backend refused trust".into(),
        })
        .unwrap();
    let failed = frame(&mut app, &ctx, 0.4, vec![]);
    assert!(has_text(&failed, "QA backend refused trust"));
    assert!(commands.try_recv().is_err());
}

#[test]
fn sftp_correlates_pane_and_request_and_vt_replies_only_to_owner() {
    let (mut app, _events, commands) = fixture();
    app.ws.poll();
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("not a connect")
    };
    app.ws.list(pane, ".".into());
    assert!(commands.try_recv().is_err());
    app.ws.event(Event::State {
        pane,
        stage: Stage::Connected,
        message: String::new(),
    });
    app.ws.list(pane, "/one".into());
    app.ws.list(pane, "/two".into());
    let Command::ListDir { request: stale, .. } = commands.try_recv().unwrap() else {
        panic!("not a list")
    };
    let Command::ListDir { request, .. } = commands.try_recv().unwrap() else {
        panic!("not a list")
    };
    let entries = vec![Entry {
        name: "log.txt".into(),
        is_dir: false,
        size: Some(12),
    }];
    app.ws.event(Event::Directory {
        pane,
        request: stale,
        path: "/one".into(),
        entries: vec![],
    });
    app.ws.event(Event::Directory {
        pane: pane + 999,
        request,
        path: "/wrong".into(),
        entries: vec![],
    });
    assert_eq!(app.ws.tab(pane).unwrap().sftp.pending, Some(request));
    app.ws.event(Event::Directory {
        pane,
        request,
        path: "/two".into(),
        entries: entries.clone(),
    });
    assert_eq!(app.ws.tab(pane).unwrap().sftp.entries, entries);
    app.ws.event(Event::Bytes {
        pane,
        bytes: b"\x1b[3;9H\x1b[6".to_vec(),
    });
    assert!(commands.try_recv().is_err());
    app.ws.event(Event::Bytes {
        pane,
        bytes: b"n".to_vec(),
    });
    assert!(
        matches!(commands.try_recv().unwrap(),Command::Input{pane:p,bytes} if pane==p && bytes==b"\x1b[3;9R")
    );
    app.ws.close(pane);
    assert!(matches!(commands.try_recv().unwrap(),Command::Close(p) if pane==p));
    app.ws.event(Event::Bytes {
        pane,
        bytes: b"\x1b[6n".to_vec(),
    });
    assert!(commands.try_recv().is_err());
}

#[test]
fn password_is_masked_in_render_and_never_appears_in_command_debug() {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("not a connect")
    };
    events
        .send(Event::Password {
            pane,
            label: "QA prompt".into(),
        })
        .unwrap();
    frame(&mut app, &ctx, 0.1, vec![]);
    let prompt = frame(&mut app, &ctx, 0.2, vec![]);
    assert!(has_text(&prompt, "Одноразовый запрос пароля"));
    // The prompt must accept typing without a preparatory click.
    let masked = frame(
        &mut app,
        &ctx,
        0.4,
        vec![egui::Event::Text("qa-secret-unique".into())],
    );
    assert!(!has_text(&masked, "qa-secret-unique"));
    assert!(has_text(&masked, "•"));
    click_at(&mut app, &ctx, 0.8, label(&masked, "Отправить"));
    let command = commands.try_recv().unwrap();
    assert!(!format!("{command:?}").contains("qa-secret-unique"));
    assert!(
        matches!(command,Command::AnswerPassword{pane:p,answer} if pane==p && answer.expose()=="qa-secret-unique")
    );
    assert_ne!(app.ws.tab(pane).unwrap().stage, Stage::Connected);
    assert!(app.challenge_secret.empty());
}

#[test]
fn password_focus_paints_caret_and_full_border_and_does_not_trap_tab() {
    for theme in [Theme::Light, Theme::Dark, Theme::BlackGreen] {
        let (mut app, events, commands) = fixture();
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        frame(&mut app, &ctx, 0., vec![]);
        app.ws.snapshot.settings.theme = theme;
        app.pick_profile("ssh-1", true);
        let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
            panic!()
        };
        events
            .send(Event::Password {
                pane,
                label: "fixture".into(),
            })
            .unwrap();
        frame(&mut app, &ctx, 0.1, vec![]);
        frame(&mut app, &ctx, 0.2, vec![]);
        let shown = frame(&mut app, &ctx, 0.29, vec![]);
        let u = shown.platform_output.accesskit_update.as_ref().unwrap();
        let (id, n) = u
            .nodes
            .iter()
            .find(|(_, n)| n.role() == egui::accesskit::Role::PasswordInput)
            .unwrap();
        assert_eq!(u.focus, *id);
        assert!(n.value().is_none());
        let edge = shown
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                Shape::Rect(r)
                    if r.rect.size() == Vec2::new(222., 24.)
                        && r.stroke.width == 2.
                        && r.stroke.color == rgb(theme.palette().accent) =>
                {
                    assert!(s.clip_rect.contains_rect(r.rect));
                    Some(r.rect)
                }
                _ => None,
            })
            .expect("whole focused field border");
        let caret = |out: &FullOutput| {
            out.shapes.iter().find_map(|s| match &s.shape {
                Shape::LineSegment { points, stroke }
                    if points[0].x == points[1].x
                        && edge.contains(points[0])
                        && edge.contains(points[1])
                        && stroke.width == 2. =>
                {
                    Some(points[0].x)
                }
                _ => None,
            })
        };
        let x = caret(&shown).expect("empty field caret");
        let typed = frame(&mut app, &ctx, 0.3, vec![egui::Event::Text("xyz".into())]);
        assert!(caret(&typed).unwrap() > x + 10.);
        assert!(!has_text(&typed, "xyz"));
        frame(&mut app, &ctx, 0.4, plain_key(Key::Tab));
        let blurred = frame(
            &mut app,
            &ctx,
            0.5,
            vec![egui::Event::Text("ignore".into())],
        );
        assert!(caret(&blurred).is_none());
        assert_eq!(app.challenge_secret.take().expose(), "xyz");
        assert!(commands.try_recv().is_err());
    }
}

#[test]
fn session_form_focus_starts_at_name_then_moves_to_manual_password() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    let p = app.ws.snapshot.profiles[0].clone();
    app.dialog = Some(Dialog::Profile(ProfileForm::new(Some(p), String::new())));
    frame(&mut app, &ctx, 0.1, vec![]);
    frame(&mut app, &ctx, 0.2, vec![]);
    let initial = frame(
        &mut app,
        &ctx,
        0.3,
        vec![egui::Event::Text("-edited".into())],
    );
    click_at(&mut app, &ctx, 0.4, label(&initial, "Не менять"));
    frame(&mut app, &ctx, 0.5, vec![]);
    let menu = frame(&mut app, &ctx, 0.6, vec![]);
    click_at(&mut app, &ctx, 0.7, label(&menu, "Ввести вручную"));
    frame(&mut app, &ctx, 0.8, vec![]);
    let typed = frame(
        &mut app,
        &ctx,
        0.9,
        vec![egui::Event::Text("qa-mask".into())],
    );
    assert!(has_text(&typed, "•"));
    assert!(!has_text(&typed, "qa-mask"));
    click_at(&mut app, &ctx, 1.0, label(&typed, "Сохранить"));
    assert!(
        matches!(commands.try_recv(),Ok(Command::SaveProfile{draft,password:portico_model::PasswordChange::New(s)}) if draft.name.contains("-edited") && s.expose()=="qa-mask")
    );
}

#[test]
fn telnet_needs_explicit_confirmation_and_never_uses_ssh_prompts_or_files() {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    let mut profile = app.ws.snapshot.profiles[0].clone();
    profile.id = "telnet".into();
    profile.protocol = Protocol::Telnet;
    profile.name = "Manual Telnet".into();
    profile.port = 23;
    app.ws.snapshot.profiles.push(profile);
    app.pick_profile("telnet", true);
    frame(&mut app, &ctx, 0.1, vec![]);
    let warning = frame(&mut app, &ctx, 0.2, vec![]);
    assert!(has_text(&warning, "открытым текстом"));
    assert!(commands.try_recv().is_err());
    click_at(
        &mut app,
        &ctx,
        0.4,
        label(&warning, "Подключиться без шифрования"),
    );
    let Command::ConnectChecked { pane, target, .. } = commands.try_recv().unwrap() else {
        panic!("expected a connection")
    };
    assert_eq!(target.id, "telnet");
    assert!(commands.try_recv().is_err());
    events
        .send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
    events
        .send(Event::Password {
            pane,
            label: "not SSH".into(),
        })
        .unwrap();
    let connected = frame(&mut app, &ctx, 0.5, vec![]);
    assert!(!has_text(&connected, "Одноразовый запрос пароля"));
    assert!(!has_text(&connected, "SFTP"));
    assert!(
        commands
            .try_iter()
            .all(|c| matches!(c, Command::Resize { pane: p, .. } if p == pane))
    );
    frame(
        &mut app,
        &ctx,
        0.6,
        vec![egui::Event::Text("manual".into())],
    );
    assert!(
        matches!(commands.try_recv().unwrap(), Command::Input { pane: p, bytes } if p == pane && bytes == b"manual")
    );
}

#[test]
fn ssh_automatically_lists_once_and_failed_list_can_be_retried() {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("expected SSH")
    };
    frame(&mut app, &ctx, 0.1, vec![]);
    assert!(commands.try_recv().is_err());
    events
        .send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
    let waiting = frame(&mut app, &ctx, 0.2, vec![]);
    assert!(has_text(&waiting, "Запрос каталога"));
    let Command::ListDir {
        pane: p,
        request,
        path,
    } = commands.try_recv().unwrap()
    else {
        panic!("expected automatic list")
    };
    assert_eq!((p, path.as_str()), (pane, "."));
    assert!(
        commands
            .try_iter()
            .all(|c| matches!(c, Command::Resize { .. }))
    );
    events
        .send(Event::DirectoryError {
            pane,
            request: request + 999,
            message: "stale error".into(),
        })
        .unwrap();
    events
        .send(Event::DirectoryError {
            pane: pane + 999,
            request,
            message: "foreign error".into(),
        })
        .unwrap();
    let waiting = frame(&mut app, &ctx, 0.3, vec![]);
    assert!(has_text(&waiting, "Запрос каталога"));
    assert!(!has_text(&waiting, "error"));
    events
        .send(Event::DirectoryError {
            pane,
            request,
            message: "fixture permission denied".into(),
        })
        .unwrap();
    let refused = frame(&mut app, &ctx, 0.4, vec![]);
    assert!(has_text(&refused, "fixture permission denied"));
    assert!(!has_text(&refused, "Запрос каталога"));
    assert!(commands.try_recv().is_err());
    click_at(&mut app, &ctx, 0.55, label(&refused, "↻"));
    let Command::ListDir {
        pane: p,
        request: new,
        path,
    } = commands.try_recv().unwrap()
    else {
        panic!("expected retry")
    };
    assert_eq!((p, path.as_str()), (pane, "."));
    assert_ne!(request, new);
    events
        .send(Event::Directory {
            pane,
            request: new,
            path: "/fixture".into(),
            entries: vec![Entry {
                name: "unknown.txt".into(),
                size: None,
                is_dir: false,
            }],
        })
        .unwrap();
    let listed = frame(&mut app, &ctx, 0.6, vec![]);
    assert!(has_text(&listed, "unknown.txt  ·  —"));
    assert!(!has_text(&listed, "SFTP error"));
    app.ws.local();
    let no_files = frame(&mut app, &ctx, 0.7, vec![]);
    assert!(!has_text(&no_files, "SFTP"));
    assert!(
        commands
            .try_iter()
            .all(|c| matches!(c, Command::OpenLocal { .. }))
    );
}

#[test]
fn ssh_key_option_only_during_password_event_and_is_bound_to_its_pane() {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("expected SSH")
    };
    app.ws.local();
    assert!(matches!(
        commands.try_recv().unwrap(),
        Command::OpenLocal { .. }
    ));
    let before = frame(&mut app, &ctx, 0.1, vec![]);
    assert!(!has_text(&before, "Использовать файл ключа SSH"));
    events
        .send(Event::Password {
            pane,
            label: "post-pin QA".into(),
        })
        .unwrap();
    frame(&mut app, &ctx, 0.2, vec![]);
    let prompt = frame(&mut app, &ctx, 0.3, vec![]);
    click_at(
        &mut app,
        &ctx,
        0.4,
        label(&prompt, "Использовать файл ключа SSH"),
    );
    let form = frame(&mut app, &ctx, 0.5, vec![]);
    assert!(has_text(&form, "Парольная фраза (необязательно)"));
    let ctx2 = &ctx;
    let path_label = label(&form, "Абсолютный локальный путь");
    click_at(&mut app, ctx2, 0.6, path_label + Vec2::new(155.0, 0.0));
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    frame(
        &mut app,
        ctx2,
        0.7,
        vec![egui::Event::Text(path.to_string_lossy().into_owned())],
    );
    click_at(&mut app, ctx2, 0.9, label(&form, "Введите пароль"));
    let masked = frame(
        &mut app,
        ctx2,
        1.0,
        vec![egui::Event::Text("optional-fixture-secret".into())],
    );
    assert!(!has_text(&masked, "optional-fixture-secret"));
    assert!(has_text(&masked, "•"));
    click_at(&mut app, ctx2, 1.2, label(&masked, "Отправить"));
    let command = commands.try_recv().unwrap();
    assert_eq!(format!("{command:?}"), "AnswerKeyFile");
    assert!(
        matches!(command, Command::AnswerKeyFile { pane: p, path: f, passphrase: Some(s) } if p == pane && f == path && s.expose() == "optional-fixture-secret")
    );
    assert!(app.challenge_key.is_none() && app.challenge_secret.empty());
}

#[test]
fn appearance_settings_apply_black_green_scale_and_weight_then_reset_on_minimal_window() {
    use portico_model::UiFontWeight;
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.ws.local();
    let pane = app.ws.active.unwrap();
    assert!(
        matches!(commands.try_recv().unwrap(), Command::OpenLocal { pane: p, .. } if p == pane)
    );
    events
        .send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
    let home = frame(&mut app, &ctx, 0.05, vec![]);
    click_at(&mut app, &ctx, 0.1, label(&home, "Настройки"));
    let dialog = frame(&mut app, &ctx, 0.2, vec![]);
    assert!(has_text(&dialog, "Масштаб интерфейса"));
    assert!(has_text(&dialog, "Толщина шрифта"));
    click_at(&mut app, &ctx, 0.3, label(&dialog, "Светлая"));
    let themes = frame(&mut app, &ctx, 0.4, vec![]);
    assert!(has_text(&themes, "Чёрно-зелёная"));
    click_at(&mut app, &ctx, 0.5, label(&themes, "Чёрно-зелёная"));
    let chosen_theme = frame(&mut app, &ctx, 0.6, vec![]);
    click_at(&mut app, &ctx, 0.7, label(&chosen_theme, "100%"));
    let scales = frame(&mut app, &ctx, 0.8, vec![]);
    assert!(has_text(&scales, "150%"));
    click_at(&mut app, &ctx, 0.9, label(&scales, "150%"));
    let chosen_scale = frame(&mut app, &ctx, 1.0, vec![]);
    click_at(&mut app, &ctx, 1.1, label(&chosen_scale, "Обычный"));
    let weights = frame(&mut app, &ctx, 1.2, vec![]);
    assert!(has_text(&weights, "Жирный"));
    click_at(&mut app, &ctx, 1.3, label(&weights, "Жирный"));
    let chosen_weight = frame(&mut app, &ctx, 1.4, vec![]);
    click_at(&mut app, &ctx, 1.5, label(&chosen_weight, "Сохранить"));
    let saved = commands
        .try_iter()
        .find_map(|command| match command {
            Command::SaveSettings(settings) => Some(settings),
            Command::Resize { .. } => None,
            other => panic!("unexpected command {other:?}"),
        })
        .expect("saved appearance settings");
    assert_eq!(saved.theme, Theme::BlackGreen);
    assert_eq!(saved.ui_scale_percent, 150);
    assert_eq!(saved.ui_font_weight, UiFontWeight::Bold);
    assert_eq!(saved.font_size, 14);
    assert_eq!(saved.copy_on_select, Settings::default().copy_on_select);
    assert_eq!(app.ws.tabs.len(), 1, "the terminal tab survived settings");
    assert_eq!(app.ws.tab(pane).unwrap().stage, Stage::Connected);

    frame(&mut app, &ctx, 1.6, vec![]);
    frame(&mut app, &ctx, 1.7, vec![]);
    assert_eq!(ctx.zoom_factor(), 1.5);
    assert!((ctx.pixels_per_point() - 1.5).abs() < 0.001);
    let dark_green = Theme::BlackGreen.palette();
    let applied_style = ctx.style_of(egui::Theme::Dark);
    assert_eq!(
        applied_style.visuals.override_text_color,
        Some(rgb(dark_green.text))
    );
    assert_eq!(applied_style.visuals.panel_fill, rgb(dark_green.panel));

    // 150% of the 650x420 minimum window leaves ~433x280 logical points.
    let small = Vec2::new(650.0 / 1.5, 420.0 / 1.5);
    frame_at(&mut app, &ctx, 2.0, vec![], small);
    let small_frame = frame_at(&mut app, &ctx, 2.1, vec![], small);
    assert!(has_text(&small_frame, "Настройки"));
    click_at_size(&mut app, &ctx, 2.2, label(&small_frame, "Настройки"), small);
    let dialog = frame_at(&mut app, &ctx, 2.3, vec![], small);
    assert!(has_text(&dialog, "Сбросить оформление"));
    assert!(has_text(&dialog, "Сохранить"));
    click_at_size(
        &mut app,
        &ctx,
        2.4,
        label(&dialog, "Сбросить оформление"),
        small,
    );
    let reset = frame_at(&mut app, &ctx, 2.5, vec![], small);
    click_at_size(&mut app, &ctx, 2.6, label(&reset, "Сохранить"), small);
    let saved = commands
        .try_iter()
        .find_map(|command| match command {
            Command::SaveSettings(settings) => Some(settings),
            Command::Resize { .. } => None,
            other => panic!("unexpected command {other:?}"),
        })
        .expect("reset appearance settings");
    assert_eq!(saved.ui_scale_percent, 100);
    assert_eq!(saved.ui_font_weight, UiFontWeight::Regular);
    assert_eq!(saved.theme, Theme::BlackGreen);
    assert_eq!(saved.font_size, 14);
    frame_at(&mut app, &ctx, 2.7, vec![], small);
    frame_at(&mut app, &ctx, 2.8, vec![], small);
    assert_eq!(ctx.zoom_factor(), 1.0);
}

#[test]
fn appearance_scale_applies_once_without_reconnect_and_keeps_terminal_font_and_ansi_palette() {
    use portico_model::UiFontWeight;
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.ws.local();
    let pane = app.ws.active.unwrap();
    assert!(
        matches!(commands.try_recv().unwrap(), Command::OpenLocal { pane: p, .. } if p == pane)
    );
    events
        .send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
    events
        .send(Event::Bytes {
            pane,
            bytes: b"\x1b[31mR\x1b[0m".to_vec(),
        })
        .unwrap();
    frame(&mut app, &ctx, 0.1, vec![]);
    commands.try_iter().for_each(drop);
    let mut settings = app.ws.snapshot.settings.clone();
    settings.theme = Theme::BlackGreen;
    settings.ui_scale_percent = 150;
    settings.ui_font_weight = UiFontWeight::Bold;
    app.ws.settings(settings.clone());
    assert!(
        matches!(commands.try_recv().unwrap(), Command::SaveSettings(saved)
            if saved.ui_scale_percent == 150 && saved.theme == Theme::BlackGreen)
    );
    for step in 0..4 {
        let output = frame(&mut app, &ctx, 0.2 + step as f64 * 0.1, vec![]);
        if step == 3 {
            assert!(has_text(&output, "R"));
            let (_, font) = text_fonts(&output)
                .into_iter()
                .find(|(text, _)| text == "R")
                .expect("terminal glyph");
            assert_eq!(font.size, 14.0);
            assert_eq!(font.family, egui::FontFamily::Monospace);
            assert!(
                text_colors(&output)
                    .iter()
                    .any(|(text, color)| text == "R" && *color == rgb(0xcd3131)),
                "ANSI red survives the theme change"
            );
            assert!(
                inspect(&output).1.contains(&rgb(0x000000)),
                "black-green panel is painted"
            );
        }
    }
    assert_eq!(ctx.zoom_factor(), 1.5, "zoom is absolute, not compounded");
    assert!(
        !commands.try_iter().any(|command| matches!(
            command,
            Command::ConnectChecked { .. } | Command::ConnectInteractive { .. }
        )),
        "appearance changes never reconnect a session"
    );
    assert_eq!(app.ws.snapshot.settings.font_size, 14);
    assert_eq!(app.ws.tabs.len(), 1);
    assert_eq!(app.ws.active, Some(pane));

    settings.ui_scale_percent = 80;
    app.ws.settings(settings);
    assert!(
        matches!(commands.try_recv().unwrap(), Command::SaveSettings(saved) if saved.ui_scale_percent == 80)
    );
    frame(&mut app, &ctx, 0.7, vec![]);
    frame(&mut app, &ctx, 0.8, vec![]);
    assert!((ctx.zoom_factor() - 0.8).abs() < 0.001);
    assert!((ctx.pixels_per_point() - 0.8).abs() < 0.001);
    assert_eq!(app.ws.snapshot.settings.font_size, 14);
}

#[test]
fn black_green_visuals_distinguish_text_selection_focus_and_inactive_widgets() {
    let palette = Theme::BlackGreen.palette();
    assert_eq!((palette.panel, palette.text), (0x000000, 0x32965a));
    let style = visual(Theme::BlackGreen, palette);
    assert!(style.visuals.dark_mode);
    assert_eq!(style.visuals.override_text_color, Some(rgb(0x32965a)));
    assert_eq!(style.visuals.panel_fill, rgb(0x000000));
    assert_eq!(style.visuals.window_fill, rgb(0x000000));
    assert_ne!(style.visuals.selection.bg_fill, rgb(0x32965a));
    assert_ne!(style.visuals.selection.stroke.color, rgb(0x32965a));
    assert_ne!(
        style.visuals.widgets.hovered.bg_fill,
        style.visuals.widgets.inactive.bg_fill
    );
    assert_ne!(
        style.visuals.widgets.active.bg_fill,
        style.visuals.widgets.inactive.bg_fill
    );
    assert_ne!(
        style.visuals.widgets.noninteractive.bg_stroke.color,
        rgb(0x32965a)
    );

    let (mut app, _events, _commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.ws.snapshot.settings.theme = Theme::BlackGreen;
    frame(&mut app, &ctx, 0.05, vec![]);
    let rendered = frame(&mut app, &ctx, 0.1, vec![]);
    assert!(has_text(&rendered, "Сессии пользователя"));
    assert!(inspect(&rendered).1.contains(&rgb(0x000000)));
    assert!(
        text_colors(&rendered)
            .iter()
            .any(|(_, color)| *color == rgb(0x32965a))
    );
}

#[test]
fn black_green_keeps_hardcoded_warning_text_readable_on_black() {
    fn luminance(color: Color32) -> f32 {
        let channel = |value: u8| {
            let value = f32::from(value) / 255.0;
            if value <= 0.03928 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(color.r()) + 0.7152 * channel(color.g()) + 0.0722 * channel(color.b())
    }
    fn contrast(a: Color32, b: Color32) -> f32 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }
    let (mut app, _events, _commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.ws.snapshot.settings.theme = Theme::BlackGreen;
    let mut telnet = app.ws.snapshot.profiles[0].clone();
    telnet.protocol = Protocol::Telnet;
    telnet.port = 23;
    app.dialog = Some(Dialog::Telnet(telnet));
    frame(&mut app, &ctx, 0.05, vec![]);
    let dialog = frame(&mut app, &ctx, 0.1, vec![]);
    let (_, warning) = text_colors(&dialog)
        .into_iter()
        .find(|(text, _)| text.starts_with("Telnet не шифрует трафик"))
        .expect("plaintext warning");
    assert_eq!(warning, Color32::LIGHT_RED);
    assert!(
        contrast(warning, rgb(0x000000)) >= 4.5,
        "hardcoded warning stays readable on the black-green panel"
    );
    assert!(contrast(Color32::WHITE, Color32::BLACK) >= 4.5);
}

#[test]
fn explorer_drop_targets_the_folder_row_under_the_pointer() {
    use crate::app::sidebar::drop_dir;
    let row = |top: f32, dir: &str| {
        (
            Rect::from_min_size(Pos2::new(10.0, top), egui::vec2(180.0, 20.0)),
            dir.to_string(),
        )
    };
    let targets = vec![row(0.0, "/a"), row(20.0, "/a/b"), row(40.0, "/c")];
    let listed = "/";
    // Innermost row under the cursor wins even though the outer row was
    // registered first and shares the same x-range.
    assert_eq!(
        drop_dir(&targets, Some(Pos2::new(20.0, 25.0)), listed),
        "/a/b"
    );
    // Later-drawn rows win on overlap, matching the paint order.
    let overlap = vec![
        (
            Rect::from_min_size(Pos2::new(0.0, 0.0), egui::vec2(100.0, 40.0)),
            "/outer".to_string(),
        ),
        (
            Rect::from_min_size(Pos2::new(0.0, 0.0), egui::vec2(100.0, 20.0)),
            "/inner".to_string(),
        ),
    ];
    assert_eq!(
        drop_dir(&overlap, Some(Pos2::new(50.0, 10.0)), listed),
        "/inner"
    );
    assert_eq!(
        drop_dir(&overlap, Some(Pos2::new(50.0, 30.0)), listed),
        "/outer"
    );
    // A pointer outside every row, or no pointer at all, keeps the listed
    // directory instead of falling back to the remote root.
    assert_eq!(
        drop_dir(&targets, Some(Pos2::new(500.0, 500.0)), listed),
        "/"
    );
    assert_eq!(drop_dir(&targets, None, "/srv/logs"), "/srv/logs");
}

#[test]
fn explorer_drop_uploads_into_the_hovered_folder_and_skips_non_files() {
    use std::path::PathBuf;
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("expected SSH connect")
    };
    frame(&mut app, &ctx, 0.1, vec![]);
    events
        .send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
    frame(&mut app, &ctx, 0.2, vec![]);
    let Command::ListDir { request, .. } = commands.try_recv().unwrap() else {
        panic!("expected automatic list")
    };
    events
        .send(Event::Directory {
            pane,
            request,
            path: "/srv".into(),
            entries: vec![
                Entry {
                    name: "logs".into(),
                    size: None,
                    is_dir: true,
                },
                Entry {
                    name: "readme.txt".into(),
                    size: Some(3),
                    is_dir: false,
                },
            ],
        })
        .unwrap();
    let listed = frame(&mut app, &ctx, 0.3, vec![]);
    let folder = label(&listed, "▱ logs");

    // Synthetic local files: one regular file and one directory that must be
    // ignored instead of being queued as an upload.
    let sandbox = std::env::temp_dir().join(format!("portico-drop-{}", std::process::id()));
    std::fs::create_dir_all(&sandbox).unwrap();
    let local = sandbox.join("payload.txt");
    std::fs::write(&local, b"drop").unwrap();
    let nested = sandbox.join("nested");
    std::fs::create_dir_all(&nested).unwrap();
    let drain_uploads = |commands: &Receiver<Command>| {
        let mut uploads = vec![];
        while let Ok(command) = commands.try_recv() {
            match command {
                Command::Upload { pane, dir, local } => uploads.push((pane, dir, local)),
                Command::Resize { .. } => {}
                other => panic!("unexpected command {other:?}"),
            }
        }
        uploads
    };
    let drop_files =
        |app: &mut PorticoApp, ctx: &egui::Context, time: f64, pos: Pos2, files: Vec<PathBuf>| {
            ctx.run_ui(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1100.0, 720.0))),
                    time: Some(time),
                    events: vec![egui::Event::PointerMoved(pos)],
                    hovered_files: files
                        .first()
                        .map(|p| egui::HoveredFile {
                            path: Some(p.clone()),
                            mime: String::new(),
                        })
                        .into_iter()
                        .collect(),
                    dropped_files: files
                        .into_iter()
                        .map(|p| egui::DroppedFile {
                            path: Some(p),
                            ..Default::default()
                        })
                        .collect(),
                    ..Default::default()
                },
                |ui| app.show(ui),
            )
        };

    // Hovering with files highlights the row the drop would land in.
    let hovered = drop_files(&mut app, &ctx, 0.4, folder, vec![local.clone()]);
    assert!(has_text(&hovered, "↓ /srv/logs"));
    let uploads = drain_uploads(&commands);
    assert_eq!(uploads.len(), 1, "one drop sends one upload");
    assert_eq!(
        (uploads[0].0, uploads[0].1.as_str(), uploads[0].2.as_path()),
        (pane, "/srv/logs", local.as_path())
    );

    // A pointer outside every folder row keeps the listed directory; a dropped
    // directory never becomes an upload.
    let away = drop_files(
        &mut app,
        &ctx,
        0.5,
        Pos2::new(1080.0, 700.0),
        vec![local.clone()],
    );
    assert!(!has_text(&away, "↓ /srv"));
    let uploads = drain_uploads(&commands);
    assert_eq!(uploads.len(), 1);
    assert_eq!(uploads[0].1, "/srv");
    drop_files(&mut app, &ctx, 0.6, folder, vec![nested.clone()]);
    assert!(drain_uploads(&commands).is_empty());
    std::fs::remove_dir_all(&sandbox).unwrap();
}

#[test]
fn appearance_settings_labels_use_english_terms() {
    use portico_model::UiFontWeight;
    let (mut app, _events, _commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.ws.snapshot.settings.language = Language::En;
    app.dialog = Some(Dialog::Settings(app.ws.snapshot.settings.clone()));
    frame(&mut app, &ctx, 0.1, vec![]);
    let dialog = frame(&mut app, &ctx, 0.2, vec![]);
    assert!(has_text(&dialog, "Interface scale"));
    assert!(has_text(&dialog, "Font weight"));
    assert!(has_text(&dialog, "Reset appearance"));
    assert!(has_text(&dialog, "Regular"));
    assert!(has_text(&dialog, "100%"));
    click_at(&mut app, &ctx, 0.1, label(&dialog, "Light"));
    let themes = frame(&mut app, &ctx, 0.2, vec![]);
    assert!(has_text(&themes, "Black & green"));
    click_at(&mut app, &ctx, 0.3, label(&themes, "Black & green"));
    let chosen = frame(&mut app, &ctx, 0.4, vec![]);
    click_at(&mut app, &ctx, 0.5, label(&chosen, "Regular"));
    let weights = frame(&mut app, &ctx, 0.6, vec![]);
    assert!(has_text(&weights, "Light weight"));
    assert!(has_text(&weights, "Bold"));
    assert!(!has_text(&weights, "Сбросить оформление"));
    assert_eq!(
        app.ws.snapshot.settings.ui_font_weight,
        UiFontWeight::Regular
    );
}

#[test]
fn sftp_delete_asks_for_confirmation_and_cancel_sends_no_command() {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("expected SSH connect")
    };
    frame(&mut app, &ctx, 0.1, vec![]);
    events
        .send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
    frame(&mut app, &ctx, 0.2, vec![]);
    let Command::ListDir { request, .. } = commands.try_recv().unwrap() else {
        panic!("expected automatic list")
    };
    events
        .send(Event::Directory {
            pane,
            request,
            path: "/srv".into(),
            entries: vec![
                Entry {
                    name: "logs".into(),
                    size: None,
                    is_dir: true,
                },
                Entry {
                    name: "readme.txt".into(),
                    size: Some(3),
                    is_dir: false,
                },
            ],
        })
        .unwrap();
    let listed = frame(&mut app, &ctx, 0.3, vec![]);
    let row = label(&listed, "readme.txt  ·  3 B");
    let crosses: Vec<Pos2> = inspect(&listed)
        .0
        .into_iter()
        .filter(|(s, _)| s == "×")
        .map(|(_, p)| p)
        .collect();
    assert!(
        crosses.len() >= 2,
        "every listed row carries its own delete button"
    );
    let near = crosses
        .into_iter()
        .min_by(|a, b| {
            (a.y - row.y)
                .abs()
                .partial_cmp(&(b.y - row.y).abs())
                .unwrap()
        })
        .unwrap();
    click_at(&mut app, &ctx, 0.4, near);
    let Some(Dialog::DeleteRemote {
        pane: dialog_pane,
        dir,
        name,
        is_dir,
    }) = app.dialog.as_ref()
    else {
        panic!("delete button must open the confirmation")
    };
    assert_eq!(
        (*dialog_pane, dir.as_str(), name.as_str(), *is_dir),
        (pane, "/srv", "readme.txt", false)
    );
    // The button only asks: nothing may leave the client before confirmation.
    while let Ok(command) = commands.try_recv() {
        assert!(
            matches!(command, Command::Resize { .. }),
            "delete button sent {command:?} before confirmation"
        );
    }
    // Cancel closes the dialog and still sends nothing.
    let asked = frame(&mut app, &ctx, 0.5, vec![]);
    assert!(has_text(&asked, "readme.txt"));
    let cancel = label(&asked, "Отмена");
    click_at(&mut app, &ctx, 0.6, cancel);
    assert!(app.dialog.is_none(), "cancel must close the dialog");
    while let Ok(command) = commands.try_recv() {
        assert!(
            matches!(command, Command::Resize { .. }),
            "cancel sent {command:?}"
        );
    }
    // Confirming sends exactly one delete for the entry the row showed.
    let listed = frame(&mut app, &ctx, 0.7, vec![]);
    let row = label(&listed, "readme.txt  ·  3 B");
    click_at(&mut app, &ctx, 0.8, row);
    frame(
        &mut app,
        &ctx,
        0.85,
        vec![egui::Event::Key {
            key: Key::Delete,
            physical_key: Some(Key::Delete),
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }],
    );
    assert!(matches!(app.dialog, Some(Dialog::DeleteRemote { .. })));
    let asked = frame(&mut app, &ctx, 0.9, vec![]);
    let delete = label(&asked, "Удалить");
    click_at(&mut app, &ctx, 1.0, delete);
    let mut deletes = vec![];
    while let Ok(command) = commands.try_recv() {
        match command {
            Command::Delete {
                pane,
                dir,
                name,
                is_dir,
            } => deletes.push((pane, dir, name, is_dir)),
            Command::Resize { .. } => {}
            other => panic!("unexpected command {other:?}"),
        }
    }
    assert_eq!(
        deletes,
        vec![(pane, "/srv".to_string(), "readme.txt".into(), false)]
    );
    assert!(app.dialog.is_none());
}

#[test]
fn sftp_delete_confirmation_is_disabled_without_a_live_session() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.dialog = Some(Dialog::DeleteRemote {
        pane: 7,
        dir: "/srv".into(),
        name: "readme.txt".into(),
        is_dir: false,
    });
    frame(&mut app, &ctx, 0.1, vec![]);
    let shown = frame(&mut app, &ctx, 0.15, vec![]);
    assert!(
        has_text(&shown, "Сессия больше не подключена."),
        "{:?}",
        inspect(&shown)
            .0
            .iter()
            .map(|(s, _)| s.clone())
            .collect::<Vec<_>>()
    );
    let delete = label(&shown, "Удалить");
    click_at(&mut app, &ctx, 0.2, delete);
    assert!(
        app.dialog.is_some(),
        "a disabled Delete must not close the confirmation"
    );
    while let Ok(command) = commands.try_recv() {
        assert!(
            matches!(command, Command::Resize { .. }),
            "disabled dialog sent {command:?}"
        );
    }
}

/// The editor window paints the detected mode, lets the user pick another one
/// and never changes the draft bytes while doing it.
#[test]
fn editors_limit_reopen_and_reverse_replies_are_isolated() {
    use portico_model::{EditorReply, SecretText};
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("expected SSH connect")
    };
    frame(&mut app, &ctx, 0.1, vec![]);
    events
        .send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
    frame(&mut app, &ctx, 0.2, vec![]);
    while let Ok(command) = commands.try_recv() {
        assert!(matches!(
            command,
            Command::Resize { .. } | Command::ListDir { .. }
        ));
    }
    let mut ids = Vec::new();
    for i in 0..portico_model::MAX_EDITOR_DOCUMENTS {
        app.ws.open_editor(pane, format!("/{i}.ini"));
        let Command::OpenText { doc, .. } = commands.try_recv().unwrap() else {
            panic!("expected OpenText")
        };
        ids.push(doc);
    }
    app.ws.open_editor(pane, "/1.ini".into());
    app.ws.open_editor(pane, "/overflow.ini".into());
    assert_eq!(app.ws.editors.len(), portico_model::MAX_EDITOR_DOCUMENTS);
    assert!(commands.try_recv().is_err());
    for (i, &doc) in ids.iter().enumerate().rev() {
        app.ws.event(Event::Editor {
            pane,
            doc,
            reply: EditorReply::Opened(SecretText::new(format!("value={i}"))),
        });
    }
    for (i, e) in app.ws.editors.iter().enumerate() {
        assert_eq!(e.body().unwrap().expose(), format!("value={i}"));
    }
}
#[test]
fn sftp_editor_detects_and_switches_syntax_without_changing_the_draft() {
    use portico_model::{EditorReply, SecretText};
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("expected SSH connect")
    };
    frame(&mut app, &ctx, 0.1, vec![]);
    events
        .send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
    frame(&mut app, &ctx, 0.2, vec![]);
    while let Ok(command) = commands.try_recv() {
        assert!(matches!(
            command,
            Command::Resize { .. } | Command::ListDir { .. }
        ));
    }
    app.ws.open_editor(pane, "/srv/app.yaml".into());
    let Command::OpenText { doc, .. } = commands.try_recv().unwrap() else {
        panic!("opening the editor must send OpenText")
    };
    let body = "name: value # c\n- port: 22\n";
    events
        .send(Event::Editor {
            pane,
            doc,
            reply: EditorReply::Opened(SecretText::new(body.into())),
        })
        .unwrap();
    // A brand-new `egui::Window` needs one sizing pass before its shapes exist.
    frame(&mut app, &ctx, 0.25, vec![]);
    let shown = frame(&mut app, &ctx, 0.3, vec![]);
    let editor = app.ws.editors.first().expect("editor stays open");
    assert_eq!(editor.mode().label(), "YAML", "detected from the path");
    // The highlighted text edit paints the exact draft, in several colours.
    let colours = painted_colours(&shown, body).unwrap_or_else(|| {
        panic!(
            "draft must be painted; texts: {:?}",
            inspect(&shown)
                .0
                .iter()
                .map(|(s, _)| s.clone())
                .collect::<Vec<_>>()
        )
    });
    assert!(
        colours.len() >= 3,
        "expected keyword/key/comment colours, got {colours:?}"
    );
    // Manual choice: YAML combobox -> Python.
    let combo = label(&shown, "YAML");
    click_at(&mut app, &ctx, 0.4, combo);
    let opened = frame(&mut app, &ctx, 0.5, vec![]);
    let json = label(&opened, "JSON");
    // The popup is a scrolled list: pick a row that is actually inside its clip rect.
    click_at(&mut app, &ctx, 0.6, json);
    let picked = frame(&mut app, &ctx, 0.7, vec![]);
    let editor = app.ws.editors.first().expect("editor stays open");
    assert_eq!(editor.mode().label(), "JSON", "manual override applies");
    assert_eq!(
        editor.body().expect("draft").expose(),
        body,
        "switching the mode must not rewrite the draft"
    );
    painted_colours(&picked, body).expect("draft must still be painted");
    while let Ok(command) = commands.try_recv() {
        assert!(
            matches!(command, Command::Resize { .. }),
            "switching syntax sent {command:?}"
        );
    }
}

fn secondary_click_at(app: &mut PorticoApp, ctx: &egui::Context, time: f64, pos: Pos2) {
    let button = |pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Secondary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    frame(app, ctx, time - 0.01, vec![egui::Event::PointerMoved(pos)]);
    frame(app, ctx, time, vec![button(true), button(false)]);
}

/// The folder row opens its actions on right click; nothing is sent until the
/// user answers the dialog it opens.
#[test]
fn folder_context_menu_opens_rename_and_sends_nothing_by_itself() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    let shown = frame(&mut app, &ctx, 0.05, vec![]);
    let row = label(&shown, "▱ Unix");
    secondary_click_at(&mut app, &ctx, 0.1, row);
    let mut opened = None;
    for step in 0..6 {
        let f = frame(&mut app, &ctx, 0.2 + f64::from(step) * 0.05, vec![]);
        if has_text(&f, "Переименовать…") {
            opened = Some(f);
            break;
        }
    }
    let opened = opened.unwrap_or_else(|| {
        panic!(
            "folder context menu did not open; texts: {:?}",
            inspect(&frame(&mut app, &ctx, 1.0, vec![]))
                .0
                .iter()
                .map(|(s, _)| s.clone())
                .collect::<Vec<_>>()
        )
    });
    // The row is now the selected folder, not a profile.
    assert_eq!(app.folder, "Ops/Unix");
    let rename = label(&opened, "Переименовать…");
    click_at(&mut app, &ctx, 1.1, rename);
    let Some(Dialog::RenameFolder { path, name }) = app.dialog.as_ref() else {
        panic!("rename must open the dialog with the current name");
    };
    assert_eq!((path.as_str(), name.as_str()), ("Ops/Unix", "Unix"));
    while let Ok(command) = commands.try_recv() {
        assert!(
            matches!(command, Command::Resize { .. }),
            "menu sent {command:?} before confirmation"
        );
    }
}

/// Both duplicate actions live in the tree's context menu: one click sends one
/// command for exactly the clicked node, and the source row is never mutated
/// locally — the store answers with a fresh snapshot.
#[test]
fn tree_context_menu_duplicates_one_folder_and_one_connection() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    let shown = frame(&mut app, &ctx, 0.05, vec![]);
    let folder_row = label(&shown, "▱ Unix");
    secondary_click_at(&mut app, &ctx, 0.1, folder_row);
    let mut menu = None;
    for step in 0..6 {
        let f = frame(&mut app, &ctx, 0.2 + f64::from(step) * 0.05, vec![]);
        if has_text(&f, "Дублировать папку") {
            menu = Some(f);
            break;
        }
    }
    let menu = menu.unwrap_or_else(|| panic!("folder menu without duplicate action"));
    let duplicate_folder = label(&menu, "Дублировать папку");
    click_at(&mut app, &ctx, 0.6, duplicate_folder);
    let mut sent = Vec::new();
    while let Ok(command) = commands.try_recv() {
        if !matches!(command, Command::Resize { .. }) {
            sent.push(command);
        }
    }
    assert_eq!(sent.len(), 1, "one click, one command: {sent:?}");
    assert!(
        matches!(&sent[0], Command::DuplicateFolder(path) if path == "Ops/Unix"),
        "one click must copy exactly the clicked folder: {sent:?}"
    );

    // The copied row is not invented locally: before the store answers, the tree
    // still holds one connection.
    let after = frame(&mut app, &ctx, 0.7, vec![]);
    assert!(!has_text(&after, "Unix (copy)"));

    let row = label(&after, "QA target");
    secondary_click_at(&mut app, &ctx, 0.8, row);
    let mut menu = None;
    for step in 0..6 {
        let f = frame(&mut app, &ctx, 0.9 + f64::from(step) * 0.05, vec![]);
        if has_text(&f, "Дублировать") {
            menu = Some(f);
            break;
        }
    }
    let menu = menu.unwrap_or_else(|| panic!("connection menu without duplicate action"));
    let duplicate = label(&menu, "Дублировать");
    click_at(&mut app, &ctx, 1.2, duplicate);
    let mut sent = Vec::new();
    while let Ok(command) = commands.try_recv() {
        if !matches!(command, Command::Resize { .. }) {
            sent.push(command);
        }
    }
    assert_eq!(sent.len(), 1, "one click, one command: {sent:?}");
    assert!(
        matches!(&sent[0], Command::DuplicateProfile(id) if id == "ssh-1"),
        "one click must copy exactly the clicked connection: {sent:?}"
    );
    assert!(app.dialog.is_none(), "duplicate opens no dialog");
}

/// Dragging a folder onto another folder sends one move for that subtree and
/// keeps the selection on it; a drop into its own subtree or onto a taken name
/// is refused here with a notice instead of a command that cannot succeed.
#[test]
fn tree_folder_drop_moves_the_subtree_and_refuses_unsafe_targets() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    let profiles = app.ws.snapshot.profiles.clone();
    app.ws.event(Event::Snapshot(Snapshot {
        profiles: profiles.clone(),
        folders: vec!["Ops".into(), "Ops/Unix".into(), "Archive".into()],
        ..Default::default()
    }));
    app.folder = "Ops/Unix".into();
    app.folded.insert("Ops/Unix".into());
    let drain = || {
        let mut sent = Vec::new();
        while let Ok(command) = commands.try_recv() {
            if !matches!(command, Command::Resize { .. }) {
                sent.push(command);
            }
        }
        sent
    };
    app.drop_folder("Ops/Unix", "Archive", Language::Ru);
    let sent = drain();
    assert_eq!(sent.len(), 1, "one drop, one command: {sent:?}");
    assert!(
        matches!(&sent[0], Command::MoveFolder { path, parent }
            if path == "Ops/Unix" && parent == "Archive"),
        "{sent:?}"
    );
    // The selected folder and its collapse state follow the moved subtree.
    assert_eq!(app.folder, "Archive/Unix");
    assert!(app.folded.contains("Archive/Unix"));
    // Dropping onto the folder that already holds it is a quiet no-op.
    app.drop_folder("Archive/Unix", "Archive", Language::Ru);
    assert!(drain().is_empty());
    // A drop inside its own subtree cannot succeed: a notice, no command.
    app.ws.notice.clear();
    app.drop_folder("Archive/Unix", "Archive/Unix/Inner", Language::Ru);
    assert!(drain().is_empty());
    assert!(app.ws.notice.contains("внутрь"), "{}", app.ws.notice);
    // A target path that already exists is also refused before sending.
    app.ws.notice.clear();
    app.ws.event(Event::Snapshot(Snapshot {
        profiles,
        folders: vec![
            "Ops".into(),
            "Ops/Unix".into(),
            "Archive".into(),
            "Archive/Unix".into(),
        ],
        ..Default::default()
    }));
    app.drop_folder("Ops/Unix", "Archive", Language::Ru);
    assert!(drain().is_empty());
    assert!(
        app.ws.notice.contains("уже существует"),
        "{}",
        app.ws.notice
    );
}

/// Renaming keeps the same folder selected under its new path, refuses the
/// unchanged or untrimmed name, and sends one command with the typed segment.
#[test]
fn folder_rename_sends_one_name_and_follows_the_selection() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.folder = "Ops/Unix".into();
    app.dialog = Some(Dialog::RenameFolder {
        path: "Ops/Unix".into(),
        name: "Unix".into(),
    });
    frame(&mut app, &ctx, 0.08, vec![]);
    let shown = frame(&mut app, &ctx, 0.1, vec![]);
    assert!(has_text(&shown, "Переименовать папку"));
    // An unchanged name would be a no-op; the button stays disabled.
    let same = label(&shown, "Переименовать");
    click_at(&mut app, &ctx, 0.2, same);
    assert!(app.dialog.is_some(), "unchanged name must not send");
    while let Ok(command) = commands.try_recv() {
        assert!(matches!(command, Command::Resize { .. }), "{command:?}");
    }
    let Some(Dialog::RenameFolder { name, .. }) = app.dialog.as_mut() else {
        panic!("dialog stays open");
    };
    name.clear();
    name.push_str(" Servers ");
    let typed = frame(&mut app, &ctx, 0.3, vec![]);
    // Leading/trailing spaces are not a legal segment: still disabled.
    let spaced = label(&typed, "Переименовать");
    click_at(&mut app, &ctx, 0.4, spaced);
    assert!(app.dialog.is_some(), "untrimmed name must not send");
    let Some(Dialog::RenameFolder { name, .. }) = app.dialog.as_mut() else {
        panic!("dialog stays open");
    };
    name.clear();
    name.push_str("Servers");
    let ready = frame(&mut app, &ctx, 0.5, vec![]);
    let rename = label(&ready, "Переименовать");
    click_at(&mut app, &ctx, 0.6, rename);
    let mut sent = vec![];
    while let Ok(command) = commands.try_recv() {
        match command {
            Command::RenameFolder { path, name } => sent.push((path, name)),
            Command::Resize { .. } => {}
            other => panic!("unexpected command {other:?}"),
        }
    }
    assert_eq!(sent, vec![("Ops/Unix".to_string(), "Servers".to_string())]);
    assert!(app.dialog.is_none());
    assert_eq!(app.folder, "Ops/Servers", "selection follows the rename");
}

/// The delete confirmation states how much goes away and sends one subtree
/// deletion only after the explicit press.
#[test]
fn folder_delete_states_the_scope_and_sends_one_subtree_command() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.folder = "Ops".into();
    app.dialog = Some(Dialog::DeleteFolder { path: "Ops".into() });
    frame(&mut app, &ctx, 0.08, vec![]);
    let shown = frame(&mut app, &ctx, 0.1, vec![]);
    assert!(
        has_text(&shown, "Сессии: 1 · Папки: 2 (включая эту)"),
        "scope must name what is removed; texts: {:?}",
        inspect(&shown)
            .0
            .iter()
            .map(|(s, _)| s.clone())
            .collect::<Vec<_>>()
    );
    assert!(has_text(
        &shown,
        "Файлы и сеансы на серверах не затрагиваются."
    ));
    let cancel = label(&shown, "Отмена");
    click_at(&mut app, &ctx, 0.2, cancel);
    assert!(app.dialog.is_none(), "cancel closes without deleting");
    while let Ok(command) = commands.try_recv() {
        assert!(matches!(command, Command::Resize { .. }), "{command:?}");
    }
    assert_eq!(app.folder, "Ops");
    app.dialog = Some(Dialog::DeleteFolder { path: "Ops".into() });
    frame(&mut app, &ctx, 0.28, vec![]);
    let shown = frame(&mut app, &ctx, 0.3, vec![]);
    let delete = label(&shown, "Удалить папку");
    click_at(&mut app, &ctx, 0.4, delete);
    let mut sent = vec![];
    while let Ok(command) = commands.try_recv() {
        match command {
            Command::DeleteFolder { path } => sent.push(path),
            Command::Resize { .. } => {}
            other => panic!("unexpected command {other:?}"),
        }
    }
    assert_eq!(sent, vec!["Ops".to_string()]);
    assert!(app.dialog.is_none());
    assert_eq!(app.folder, "", "deleted folder is no longer selected");
}

/// Folder actions stay disabled while the store cannot be written.
#[test]
fn folder_dialogs_refuse_to_send_without_a_ready_store() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.ws.ready = false;
    app.dialog = Some(Dialog::DeleteFolder { path: "Ops".into() });
    frame(&mut app, &ctx, 0.08, vec![]);
    let shown = frame(&mut app, &ctx, 0.1, vec![]);
    assert!(has_text(&shown, "Список подключений сейчас недоступен."));
    let delete = label(&shown, "Удалить папку");
    click_at(&mut app, &ctx, 0.2, delete);
    assert!(app.dialog.is_some());
    while let Ok(command) = commands.try_recv() {
        assert!(matches!(command, Command::Resize { .. }), "{command:?}");
    }
}

#[test]
fn folder_helpers_count_the_subtree_and_move_the_selection() {
    assert!(super::sidebar::folder_within("Ops/Unix", "Ops"));
    assert!(super::sidebar::folder_within("Ops", "Ops"));
    assert!(!super::sidebar::folder_within("Opsy", "Ops"));
    assert!(!super::sidebar::folder_within("Ops", "Ops/Unix"));
    assert_eq!(
        super::sidebar::folder_after_rename("Ops/Unix", "Ops", "Servers"),
        "Servers/Unix"
    );
    assert_eq!(
        super::sidebar::folder_after_rename("Ops", "Ops", "Servers"),
        "Servers"
    );
    assert_eq!(
        super::sidebar::folder_after_rename("Other", "Ops", "X"),
        "Other"
    );
    assert_eq!(super::sidebar::folder_after_delete("Ops/Unix", "Ops"), "");
    assert_eq!(
        super::sidebar::folder_after_delete("Ops/Unix/child", "Ops/Unix"),
        "Ops"
    );
    assert_eq!(super::sidebar::folder_after_delete("Other", "Ops"), "Other");
    let profile = |id: &str, folder: &str| ProfileMeta {
        icon: None,
        resolution: Default::default(),
        rdp_options: Default::default(),
        gateway: None,
        id: id.into(),
        name: id.into(),
        folder: folder.into(),
        protocol: Protocol::Ssh,
        host: "fixture.invalid".into(),
        port: 22,
        username: "qa".into(),
        has_password: false,
        tags: Vec::new(),
    };
    let folders = vec!["Empty".to_string()];
    let profiles = vec![
        profile("p1", "Ops/Unix/deep"),
        profile("p2", "Ops"),
        profile("p3", "Other"),
    ];
    assert_eq!(
        super::sidebar::folder_usage(&folders, &profiles, "Ops"),
        (2, 3),
        "two sessions and three implicit folders under Ops"
    );
    assert_eq!(
        super::sidebar::folder_usage(&folders, &profiles, "Empty"),
        (0, 1)
    );
    assert!(crate::forms::folder_segment_ok("Servers"));
    assert!(!crate::forms::folder_segment_ok(""));
    assert!(!crate::forms::folder_segment_ok(" Servers"));
    assert!(!crate::forms::folder_segment_ok("a/b"));
    assert!(!crate::forms::folder_segment_ok(".."));
    assert!(!crate::forms::folder_segment_ok("a\tb"));
}

/// Colours of the single galley that paints exactly `text`.
fn painted_colours(output: &FullOutput, text: &str) -> Option<Vec<Color32>> {
    fn walk(shape: &Shape, text: &str, out: &mut Option<Vec<Color32>>) {
        match shape {
            Shape::Vec(items) => {
                for item in items {
                    walk(item, text, out);
                }
            }
            Shape::Text(text_shape) if text_shape.galley.job.text == text => {
                *out = Some(
                    text_shape
                        .galley
                        .job
                        .sections
                        .iter()
                        .map(|section| section.format.color)
                        .collect(),
                );
            }
            _ => {}
        }
    }
    let mut out = None;
    for shape in &output.shapes {
        walk(&shape.shape, text, &mut out);
    }
    out
}

#[test]
fn socks_dialog_controls_only_its_own_pane_proxy() {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("expected SSH connect")
    };
    frame(&mut app, &ctx, 0.1, vec![]);
    events
        .send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
    frame(&mut app, &ctx, 0.2, vec![]);
    while commands.try_recv().is_ok() {}
    app.dialog = Some(Dialog::Tools(Tool::Tunnel {
        pane,
        port: String::new(),
        local: String::new(),
    }));
    frame(&mut app, &ctx, 0.3, vec![]);
    let shown = frame(&mut app, &ctx, 0.35, vec![]);
    assert!(
        has_text(&shown, "Запустить SOCKS5"),
        "{:?}",
        inspect(&shown).0
    );
    let start = label(&shown, "Запустить SOCKS5");
    click_at(&mut app, &ctx, 0.4, start);
    let mut sent = vec![];
    while let Ok(command) = commands.try_recv() {
        match command {
            Command::SocksTunnel { pane: p, enable } => sent.push((p, enable)),
            Command::Resize { .. } | Command::ListDir { .. } => {}
            other => panic!("unexpected command {other:?}"),
        }
    }
    assert_eq!(sent, vec![(pane, true)]);

    // The port published by this pane's session is shown, and only stopping
    // that proxy leaves the dialog with one command.
    events
        .send(Event::SocksStatus {
            pane,
            port: Some(5050),
        })
        .unwrap();
    frame(&mut app, &ctx, 0.5, vec![]);
    app.dialog = Some(Dialog::Tools(Tool::Tunnel {
        pane,
        port: String::new(),
        local: String::new(),
    }));
    frame(&mut app, &ctx, 0.55, vec![]);
    let shown = frame(&mut app, &ctx, 0.6, vec![]);
    assert!(
        has_text(&shown, "socks5://127.0.0.1:5050"),
        "{:?}",
        inspect(&shown).0
    );
    let stop = label(&shown, "Остановить SOCKS5");
    click_at(&mut app, &ctx, 0.7, stop);
    let mut sent = vec![];
    while let Ok(command) = commands.try_recv() {
        match command {
            Command::SocksTunnel { pane: p, enable } => sent.push((p, enable)),
            Command::Resize { .. } | Command::ListDir { .. } => {}
            other => panic!("unexpected command {other:?}"),
        }
    }
    assert_eq!(sent, vec![(pane, false)]);
}

#[test]
fn socks_start_is_disabled_before_the_pane_is_connected() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("expected SSH connect")
    };
    frame(&mut app, &ctx, 0.1, vec![]);
    while commands.try_recv().is_ok() {}
    app.dialog = Some(Dialog::Tools(Tool::Tunnel {
        pane,
        port: String::new(),
        local: String::new(),
    }));
    frame(&mut app, &ctx, 0.15, vec![]);
    let shown = frame(&mut app, &ctx, 0.2, vec![]);
    let start = label(&shown, "Запустить SOCKS5");
    click_at(&mut app, &ctx, 0.3, start);
    while let Ok(command) = commands.try_recv() {
        assert!(
            !matches!(command, Command::SocksTunnel { .. }),
            "a disabled button started the proxy"
        );
    }
}

#[test]
fn diagnostics_dialog_opens_for_the_active_pane_and_shows_its_own_counters() {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("expected SSH connect")
    };
    frame(&mut app, &ctx, 0.1, vec![]);
    events
        .send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
    frame(&mut app, &ctx, 0.2, vec![]);
    while commands.try_recv().is_ok() {}
    {
        let term = app.ws.tab_mut(pane).unwrap().term_mut().unwrap();
        term.received_bytes = 4321;
        term.sent_bytes = 21;
    }
    let shown = frame(&mut app, &ctx, 0.3, vec![]);
    let open = label(&shown, "Диагностика");
    click_at(&mut app, &ctx, 0.4, open);
    let shown = frame(&mut app, &ctx, 0.5, vec![]);
    let (texts, _) = inspect(&shown);
    assert!(
        texts
            .iter()
            .any(|(s, _)| s == "Вывод, полученный этой панелью: 4321 Б"),
        "{texts:?}"
    );
    assert!(
        texts
            .iter()
            .any(|(s, _)| s == "Ввод, отправленный в канал: 21 Б"),
        "{texts:?}"
    );
    assert!(
        has_text(&shown, "это не скорость сети"),
        "the report must name what the numbers do not measure: {texts:?}"
    );
    // Reading the report is passive: no input, resize or SFTP command follows.
    while let Ok(command) = commands.try_recv() {
        assert!(matches!(command, Command::Resize { .. }), "{command:?}");
    }
}

#[test]
fn diagnostics_reports_rdp_numbers_as_unavailable_not_zero() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.ws.event(Event::Snapshot(Snapshot {
        profiles: vec![ProfileMeta {
            icon: None,
            resolution: Default::default(),
            rdp_options: Default::default(),
            gateway: None,
            id: "rdp-1".into(),
            name: "QA desktop".into(),
            folder: String::new(),
            protocol: Protocol::Rdp,
            host: "fixture.invalid".into(),
            port: 3389,
            username: "qa".into(),
            has_password: false,
            tags: Vec::new(),
        }],
        ..Default::default()
    }));
    app.ws.pick("rdp-1");
    app.ws.connect();
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("expected RDP connect")
    };
    app.ws.event(Event::State {
        pane,
        stage: Stage::Connected,
        message: String::new(),
    });
    assert!(matches!(
        app.ws.tab(pane).unwrap().content,
        crate::state::Content::Desktop(_)
    ));
    app.dialog = Some(Dialog::Tools(Tool::Diagnostics { pane }));
    frame(&mut app, &ctx, 0.2, vec![]);
    let shown = frame(&mut app, &ctx, 0.3, vec![]);
    let (texts, _) = inspect(&shown);
    assert!(
        has_text(&shown, "недоступно — клиент не измеряет канал"),
        "{texts:?}"
    );
    assert!(
        has_text(&shown, "недоступно — не запрашивается"),
        "{texts:?}"
    );
    assert!(
        !texts.iter().any(|(s, _)| s.contains("0 Б")),
        "an unmeasured channel must not be rendered as zero: {texts:?}"
    );
}

fn plain_key(key: Key) -> Vec<egui::Event> {
    vec![egui::Event::Key {
        key,
        modifiers: egui::Modifiers::NONE,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
    }]
}

#[test]
fn tree_arrows_walk_the_visible_rows_and_never_connect() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    let first = frame(&mut app, &ctx, 0.0, vec![]);
    click_at(&mut app, &ctx, 0.1, label(&first, "QA target"));
    assert_eq!(app.ws.selected.as_deref(), Some("ssh-1"));
    while commands.try_recv().is_ok() {}

    frame(&mut app, &ctx, 0.2, plain_key(Key::ArrowUp));
    assert_eq!(app.ws.selected, None, "a folder row is not a connection");
    assert_eq!(app.folder, "Ops/Unix");
    frame(&mut app, &ctx, 0.3, plain_key(Key::ArrowUp));
    assert_eq!(app.folder, "Ops");
    frame(&mut app, &ctx, 0.4, plain_key(Key::End));
    assert_eq!(app.ws.selected.as_deref(), Some("ssh-1"));
    assert_eq!(app.folder, "Ops/Unix");
    frame(&mut app, &ctx, 0.5, plain_key(Key::Home));
    assert_eq!(app.folder, "Ops");
    assert_eq!(app.ws.selected, None);
    frame(&mut app, &ctx, 0.6, plain_key(Key::ArrowDown));
    frame(&mut app, &ctx, 0.7, plain_key(Key::ArrowDown));
    assert_eq!(app.ws.selected.as_deref(), Some("ssh-1"));
    // Home/End/arrows only move the cursor: the row is picked, not opened.
    assert!(
        !commands.try_iter().any(|command| matches!(
            command,
            Command::ConnectChecked { .. } | Command::ConnectInteractive { .. }
        )),
        "walking the tree must not open a session"
    );
    assert_eq!(app.ws.tabs.len(), 0);
}

#[test]
fn tree_arrows_collapse_and_expand_the_folder_under_the_cursor() {
    let (mut app, _events, _commands) = fixture();
    let ctx = egui::Context::default();
    let first = frame(&mut app, &ctx, 0.0, vec![]);
    click_at(&mut app, &ctx, 0.1, label(&first, "▱ Ops"));
    assert_eq!(app.folder, "Ops");

    let exact = |output: &FullOutput, text: &str| inspect(output).0.iter().any(|(s, _)| s == text);
    frame(&mut app, &ctx, 0.2, plain_key(Key::ArrowLeft));
    let collapsed = frame(&mut app, &ctx, 0.3, vec![]);
    assert!(app.folded.contains("Ops"));
    assert!(!exact(&collapsed, "QA target"), "children are hidden");
    assert!(!has_text(&collapsed, "▱ Unix"));

    frame(&mut app, &ctx, 0.4, plain_key(Key::ArrowRight));
    let expanded = frame(&mut app, &ctx, 0.5, vec![]);
    assert!(!app.folded.contains("Ops"));
    assert!(exact(&expanded, "QA target"));

    // Enter on a folder toggles it in place, exactly like the square +/−.
    frame(&mut app, &ctx, 0.6, plain_key(Key::Enter));
    let toggled = frame(&mut app, &ctx, 0.7, vec![]);
    assert!(app.folded.contains("Ops"));
    assert!(!exact(&toggled, "QA target"));
}

#[test]
fn profile_rows_keep_enter_f2_and_delete_on_the_keyboard_cursor() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    let first = frame(&mut app, &ctx, 0.0, vec![]);
    click_at(&mut app, &ctx, 0.1, label(&first, "QA target"));
    assert_eq!(app.ws.selected.as_deref(), Some("ssh-1"));
    // A click only selects the row; Enter is what opens the connection.
    assert!(
        !commands.try_iter().any(|command| matches!(
            command,
            Command::ConnectChecked { .. } | Command::ConnectInteractive { .. }
        )),
        "a single click must not connect"
    );
    frame(&mut app, &ctx, 0.2, plain_key(Key::Enter));
    assert!(
        commands.try_iter().any(|command| matches!(
            command,
            Command::ConnectChecked { .. } | Command::ConnectInteractive { .. }
        )),
        "Enter on the focused row must open the connection"
    );
}

#[test]
fn f2_edits_the_focused_connection_without_saving_it() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    let first = frame(&mut app, &ctx, 0.0, vec![]);
    click_at(&mut app, &ctx, 0.1, label(&first, "QA target"));
    while commands.try_recv().is_ok() {}
    frame(&mut app, &ctx, 0.2, plain_key(Key::F2));
    assert!(
        matches!(app.dialog, Some(Dialog::Profile(_))),
        "F2 must open the connection editor for the focused row"
    );
    assert!(
        !commands.try_iter().any(|command| matches!(
            command,
            Command::SaveProfile { .. } | Command::DeleteProfile(_)
        )),
        "opening the editor must not save or delete anything"
    );
}

#[test]
fn delete_asks_before_removing_the_focused_connection() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    let first = frame(&mut app, &ctx, 0.0, vec![]);
    click_at(&mut app, &ctx, 0.1, label(&first, "QA target"));
    while commands.try_recv().is_ok() {}
    // Move to the folder row and back, so the cursor really is keyboard-driven.
    frame(&mut app, &ctx, 0.2, plain_key(Key::ArrowUp));
    frame(&mut app, &ctx, 0.3, plain_key(Key::ArrowDown));
    frame(&mut app, &ctx, 0.4, plain_key(Key::Delete));
    match &app.dialog {
        Some(Dialog::DeleteProfile { id, name }) => {
            assert_eq!(id, "ssh-1");
            assert_eq!(name, "QA target");
        }
        _ => panic!("Delete must ask first"),
    }
    assert!(
        !commands
            .try_iter()
            .any(|command| matches!(command, Command::DeleteProfile(_))),
        "the row must survive until the confirmation is accepted"
    );
}

#[test]
fn sftp_arrows_select_rows_and_enter_opens_them() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.ws.poll();
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("expected SSH connect")
    };
    app.ws.event(Event::State {
        pane,
        stage: Stage::Connected,
        message: String::new(),
    });
    app.ws.list(pane, "/srv".into());
    let Command::ListDir { request, .. } = commands.try_recv().unwrap() else {
        panic!("expected a listing request")
    };
    app.ws.event(Event::Directory {
        pane,
        request,
        path: "/srv".into(),
        entries: vec![
            Entry {
                name: "logs".into(),
                is_dir: true,
                size: None,
            },
            Entry {
                name: "notes.txt".into(),
                is_dir: false,
                size: Some(5),
            },
        ],
    });
    app.files = true;
    let listing = frame(&mut app, &ctx, 0.1, vec![]);
    click_at(&mut app, &ctx, 0.2, label(&listing, "notes.txt  ·  5 B"));
    let selection = |app: &PorticoApp| app.ws.tab(pane).unwrap().sftp.selection.clone();
    assert_eq!(
        selection(&app),
        Some(("/srv".into(), Some("notes.txt".into())))
    );

    frame(&mut app, &ctx, 0.3, plain_key(Key::ArrowUp));
    assert_eq!(selection(&app), Some(("/srv/logs".into(), None)));
    frame(&mut app, &ctx, 0.4, plain_key(Key::ArrowDown));
    assert_eq!(
        selection(&app),
        Some(("/srv".into(), Some("notes.txt".into())))
    );

    // Right on the folder row expands it through the pane's own branch loader,
    // Enter closes it again. An embedded editor takes over the whole window, so
    // the listing keys are exercised while the editor is still closed.
    frame(&mut app, &ctx, 0.5, plain_key(Key::ArrowUp));
    assert_eq!(selection(&app), Some(("/srv/logs".into(), None)));
    frame(&mut app, &ctx, 0.6, plain_key(Key::ArrowRight));
    assert!(
        commands.try_iter().any(|command| matches!(
            command,
            Command::ListDir { pane: p, path, .. } if p == pane && path == "/srv/logs"
        )),
        "Right must expand the folder under the cursor"
    );
    let pending = app
        .ws
        .tab(pane)
        .unwrap()
        .sftp
        .branch_pending
        .as_ref()
        .map(|(id, ..)| *id)
        .expect("the expansion asked the server");
    app.ws.event(Event::Directory {
        pane,
        request: pending,
        path: "/srv/logs".into(),
        entries: vec![Entry {
            name: "today.log".into(),
            is_dir: false,
            size: Some(2),
        }],
    });
    let expanded = frame(&mut app, &ctx, 0.65, vec![]);
    assert!(has_text(&expanded, "today.log"));
    frame(&mut app, &ctx, 0.7, plain_key(Key::ArrowLeft));
    let collapsed = frame(&mut app, &ctx, 0.75, vec![]);
    assert!(
        !has_text(&collapsed, "today.log"),
        "Left collapses it again"
    );

    // Enter on a file opens the text editor, nothing else.
    frame(&mut app, &ctx, 0.8, plain_key(Key::ArrowDown));
    assert_eq!(
        selection(&app),
        Some(("/srv".into(), Some("notes.txt".into())))
    );
    frame(&mut app, &ctx, 0.9, plain_key(Key::Enter));
    assert!(
        commands.try_iter().any(|command| matches!(
            command,
            Command::OpenText { pane: p, path, .. } if p == pane && path == "/srv/notes.txt"
        )),
        "Enter must open the row through the same path as a double click"
    );
    assert_eq!(app.ws.editors.len(), 1);
}

#[test]
fn tree_end_arrow_up_and_home_walk_a_thousand_rows_without_connecting() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    let base = app.ws.snapshot.profiles[0].clone();
    app.ws.snapshot.profiles = (0..1000)
        .map(|i| ProfileMeta {
            id: format!("row-{i:04}"),
            name: format!("Session {i:04}"),
            ..base.clone()
        })
        .collect();
    let first = frame(&mut app, &ctx, 0.1, vec![]);
    assert!(
        inspect(&first)
            .0
            .iter()
            .filter(|(s, _)| s.starts_with("Session "))
            .count()
            < 100
    );
    click_at(&mut app, &ctx, 0.2, label(&first, "Session 0000"));
    assert_eq!(app.ws.selected.as_deref(), Some("row-0000"));
    while commands.try_recv().is_ok() {}

    frame(&mut app, &ctx, 0.3, plain_key(Key::End));
    frame(&mut app, &ctx, 0.36, vec![]);
    let last = frame(&mut app, &ctx, 0.4, vec![]);
    assert_eq!(app.ws.selected.as_deref(), Some("row-0999"));
    assert_eq!(app.folder, "Ops/Unix");
    assert!(
        has_text(&last, "Session 0999"),
        "End must scroll to the tail"
    );

    frame(&mut app, &ctx, 0.5, plain_key(Key::ArrowUp));
    let previous = frame(&mut app, &ctx, 0.6, vec![]);
    assert_eq!(app.ws.selected.as_deref(), Some("row-0998"));
    assert!(has_text(&previous, "Session 0998"));

    frame(&mut app, &ctx, 0.7, plain_key(Key::Home));
    frame(&mut app, &ctx, 0.76, vec![]);
    let head = frame(&mut app, &ctx, 0.8, vec![]);
    assert_eq!(app.ws.selected, None, "Home lands on the first folder row");
    assert_eq!(app.folder, "Ops");
    assert!(
        has_text(&head, "Session 0000"),
        "Home must scroll back to top"
    );

    assert!(commands.try_iter().next().is_none());
}

#[test]
fn ctrl_k_opens_search_on_home_but_preserves_terminal_input() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    let ctrl_k = |repeat| egui::Event::Key {
        key: Key::K,
        modifiers: egui::Modifiers::CTRL,
        physical_key: Some(Key::K),
        pressed: true,
        repeat,
    };
    frame(&mut app, &ctx, 0., vec![]);
    app.sidebar = false;
    frame(&mut app, &ctx, 0.1, vec![ctrl_k(false)]);
    assert!(app.sidebar && ctx.memory(|m| m.has_focus(egui::Id::new("session-filter"))));
    frame(&mut app, &ctx, 0.3, vec![egui::Event::Text("QA".into())]);
    assert_eq!(app.query, "QA");
    assert!(commands.try_recv().is_err());
    app.sidebar = false;
    frame(&mut app, &ctx, 0.35, vec![ctrl_k(true)]);
    assert!(!app.sidebar);
    let mut release = ctrl_k(false);
    if let egui::Event::Key { pressed, .. } = &mut release {
        *pressed = false;
    }
    frame(&mut app, &ctx, 0.36, vec![release]);
    app.ws.local();
    app.sidebar = false;
    frame(&mut app, &ctx, 0.4, vec![ctrl_k(false)]);
    assert!(!app.sidebar);
}

#[test]
fn closing_a_connected_pane_keeps_the_session_duration() {
    let (mut app, _events, _commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    app.pick_profile("ssh-1", true);
    let pane = app.ws.active.expect("active pane");
    app.ws.event(Event::State {
        pane,
        stage: Stage::Connected,
        message: String::new(),
    });
    app.ws.close(pane);
    let ms = app
        .ws
        .durations
        .get("ssh-1")
        .expect("a connected session records its duration");
    assert!(ms < 60_000, "the fixture closes immediately: {ms} ms");
}

#[test]
fn closing_a_pane_that_never_connected_records_no_duration() {
    let (mut app, _events, _commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    app.pick_profile("ssh-1", true);
    let pane = app.ws.active.expect("active pane");
    app.ws.event(Event::State {
        pane,
        stage: Stage::Failed,
        message: "refused".into(),
    });
    app.ws.close(pane);
    assert_eq!(app.ws.durations.get("ssh-1"), None);
}

#[test]
fn saved_forward_rules_autostart_one_rule_per_kind_on_connect() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    app.pick_profile("ssh-1", true);
    let pane = app.ws.active.expect("active pane");
    while commands.try_recv().is_ok() {}
    // Two local rules and one socks rule are all marked auto-start; the
    // transport runs one tunnel of each kind, so only the first local rule
    // may be started.
    let text = "portico-forward;1\nrule-a local a 1 2201 2201 127.0.0.1\nrule-b local b 1 2202 2202 127.0.0.1\nrule-c socks c 1 1080 0\n";
    app.ws.event(Event::Forwards(text.to_string()));
    app.ws.event(Event::State {
        pane,
        stage: Stage::Connected,
        message: String::new(),
    });
    let mut locals = vec![];
    let mut socks = 0;
    while let Ok(command) = commands.try_recv() {
        match command {
            Command::LocalTunnel {
                pane: p,
                remote_port,
                local_port,
            } => locals.push((p, remote_port, local_port)),
            Command::SocksTunnel { pane: p, enable } => {
                assert_eq!(p, pane);
                assert!(enable);
                socks += 1;
            }
            Command::Resize { .. } | Command::ListDir { .. } => {}
            other => panic!("unexpected command {other:?}"),
        }
    }
    assert_eq!(locals, vec![(pane, Some(2201), Some(2201))]);
    assert_eq!(socks, 1, "one SOCKS proxy per pane");
}

#[test]
fn forward_edits_wait_for_the_stored_list_and_never_rewrite_a_foreign_file() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    while commands.try_recv().is_ok() {}
    let rule = portico_model::ForwardRule::new(
        "fwd-1",
        portico_model::ForwardKind::Local,
        "db",
        false,
        2222,
        2201,
        "127.0.0.1",
    )
    .expect("valid rule");
    // No record has been delivered yet: a click must not write an empty list
    // over the rules this process has never read.
    app.ws
        .forwards_edit(crate::forms::ForwardsEdit::Add(rule.clone()));
    assert!(
        commands.try_recv().is_err(),
        "nothing is written before the store delivers its record"
    );
    assert!(!app.ws.notice.is_empty());

    app.ws.event(Event::Forwards(String::new()));
    app.ws.forwards_edit(crate::forms::ForwardsEdit::Add(rule));
    let saved = match commands.try_recv() {
        Ok(Command::SaveForwards(text)) => text,
        other => panic!("expected SaveForwards, got {other:?}"),
    };
    assert!(
        saved.contains("fwd-1 local db 0 2222 2201 127.0.0.1"),
        "{saved}"
    );

    // A file this client cannot parse is shown read-only and never rewritten:
    // adding a rule to it must not produce a save of the (empty) list this
    // process managed to parse out of a foreign file.
    app.ws.event(Event::Forwards("hello\n".to_string()));
    app.ws.forwards_edit(crate::forms::ForwardsEdit::Add(
        portico_model::ForwardRule::new(
            "fwd-2",
            portico_model::ForwardKind::Socks,
            "proxy",
            false,
            1080,
            0,
            "",
        )
        .expect("valid rule"),
    ));
    assert!(
        commands.try_recv().is_err(),
        "an unreadable file is never rewritten"
    );
    assert!(
        app.ws.notice.contains("не читается") || app.ws.notice.contains("unreadable"),
        "the refusal is explained: {}",
        app.ws.notice
    );
}
