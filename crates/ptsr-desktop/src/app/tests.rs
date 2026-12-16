use super::*;
use crate::tools::Tool;
use eframe::egui::{Color32, FullOutput, Pos2, RawInput, Rect, Shape};
use ptsr_model::{EditorEncoding, Entry, Snapshot};
use std::sync::mpsc::{Receiver, Sender, channel};

pub(super) fn fixture() -> (PtsrApp, Sender<Event>, Receiver<Command>) {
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
    (PtsrApp::new(tx, rx), event_tx, command_rx)
}

#[test]
fn security_overview_waits_for_a_fresh_reply() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    click_text(&mut app, &ctx, 0.3, "Безопасность…");
    let pending = frame(&mut app, &ctx, 0.5, vec![]);
    assert!(has_text(&pending, "Чтение сводки…"));
    assert!(!has_text(&pending, "Занято:"));
    let request = || match commands.try_recv().unwrap() {
        Command::ReadSecurityOverview { request } => request,
        _ => panic!("expected overview only"),
    };
    let old = request();
    click_text(&mut app, &ctx, 0.8, "Закрыть");
    click_text(&mut app, &ctx, 1.1, "Безопасность…");
    let current = request();
    assert_ne!(current, old);
    let reply = |request, overview| Event::SecurityOverview { request, overview };
    app.ws.event(reply(old, None));
    assert!(has_text(
        &frame(&mut app, &ctx, 1.3, vec![]),
        "Чтение сводки…"
    ));
    app.ws.event(reply(current, None));
    let error = frame(&mut app, &ctx, 1.5, vec![]);
    assert!(has_text(&error, "Сводка недоступна"));
    assert!(!has_text(&error, "Ключи SSH: 0"));
    click_text(&mut app, &ctx, 1.8, "Обновить");
    let retry = request();
    app.ws.event(reply(
        retry,
        Some(ptsr_model::SecurityOverview {
            ssh_pins: 0,
            rdp_pins: 0,
            drives: Default::default(),
            to_remote: 0,
            to_local: 0,
            drafts_used: Some(0),
        }),
    ));
    app.ws.event(reply(current, None));
    let empty = frame(&mut app, &ctx, 2., vec![]);
    label(&empty, "Ключи SSH: 0");
    label(&empty, "Папки с записью: 0");
    label(&empty, "Папки только для чтения: 0");
    label(&empty, "Отдельные файлы: 0");
    assert!(!has_text(&empty, "Отозвать доступ к файлам и папкам…"));
    label(&empty, "Занято: 0/32");
    assert!(commands.try_recv().is_err());
}

#[test]
fn security_revoke_requires_the_same_profiles_even_with_equal_counts() {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    let mut book = app.ws.snapshot.clone();
    let mut profile = book.profiles[0].clone();
    profile.id = "rdp-a".into();
    profile.protocol = Protocol::Rdp;
    profile.rdp_options.clipboard.to_remote = true;
    profile.rdp_options.clipboard.to_local = true;
    book.profiles.push(profile);
    events.send(Event::Snapshot(book.clone())).unwrap();
    click_text(&mut app, &ctx, 0.3, "Безопасность…");
    let Command::ReadSecurityOverview { request } = commands.try_recv().unwrap() else {
        panic!("expected overview");
    };
    events
        .send(Event::SecurityOverview {
            request,
            overview: Some(ptsr_model::SecurityOverview {
                ssh_pins: 0,
                rdp_pins: 0,
                drives: Default::default(),
                to_remote: 1,
                to_local: 1,
                drafts_used: Some(0),
            }),
        })
        .unwrap();
    let ready = frame(&mut app, &ctx, 0.5, vec![]);
    label(&ready, "На сервер: 1");
    label(&ready, "С сервера: 1");
    click_text(&mut app, &ctx, 0.9, "Отключить обмен текстом…");
    let confirm = frame(&mut app, &ctx, 1.1, vec![]);
    label(&confirm, "Профилей RDP: 1");
    label(&confirm, "Подтвердить отключение");
    assert!(commands.try_recv().is_err());
    book.profiles[1].id = "rdp-b".into();
    events.send(Event::Snapshot(book)).unwrap();
    click_text(&mut app, &ctx, 1.5, "Подтвердить отключение");
    let refused = frame(&mut app, &ctx, 1.7, vec![]);
    assert!(has_text(&refused, "Профили изменились"));
    assert!(commands.try_recv().is_err());
}

#[test]
fn protected_drafts_require_a_fresh_list_from_the_toolbar() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    click_text(&mut app, &ctx, 0.3, "Черновики…");
    let pending = frame(&mut app, &ctx, 0.5, vec![]);
    assert!(has_text(&pending, "Чтение списка черновиков"));
    assert!(!has_text(&pending, "Сохранить открытый текст"));
    assert!(matches!(commands.try_recv(), Ok(Command::ListDrafts)));
    assert!(commands.try_recv().is_err());
}

#[test]
fn recovery_quota_distinguishes_legacy_from_missing_and_unreadable() {
    for legacy in [Some(31), Some(32), Some(33), None] {
        let (mut app, events, commands) = fixture();
        let ctx = egui::Context::default();
        frame(&mut app, &ctx, 0.0, vec![]);
        click_text(&mut app, &ctx, 0.3, "Черновики…");
        assert!(matches!(commands.try_recv(), Ok(Command::ListDrafts)));
        events
            .send(Event::Drafts(legacy.map(|legacy| {
                ptsr_model::DraftInventory {
                    legacy,
                    ignored: 1,
                    protected: Vec::new(),
                }
            })))
            .unwrap();
        frame(&mut app, &ctx, 0.5, vec![]);
        let p = frame(&mut app, &ctx, 0.7, vec![]);
        assert_eq!(has_text(&p, "Нет защищённых черновиков."), legacy.is_some());
        assert_eq!(
            has_text(&p, "Запись на сервер заблокирована"),
            legacy.is_some_and(|n| n >= 32)
        );
        assert_eq!(has_text(&p, "Есть место"), legacy == Some(31));
        if let Some(n) = legacy {
            label(&p, &format!("Занято: {n}/32"));
            label(&p, &format!("Старые копии: {n} · Не учитываются: 1"));
        } else {
            assert!(has_text(&p, "Не удалось прочитать список черновиков"));
            assert!(!has_text(&p, "Занято:"));
        }
    }
}

#[test]
fn protected_drafts_reject_nonlocal_or_ambiguous_destinations() {
    use ptsr_model::draft_destination;
    use std::path::Path;
    for value in [
        "relative",
        "/tmp/a/..",
        "/tmp/name/",
        "/tmp/name/.",
        "/tmp/../name",
        "/tmp/line\nbreak",
    ] {
        assert!(!draft_destination(Path::new(value)));
    }
    #[cfg(windows)]
    for value in [
        r"\\server\share\name",
        r"\\.\NUL",
        r"C:\dir\file:stream",
        r"C:\dir\NUL.txt",
        r"C:\trailing.\name",
        r"C:\dir\..\name",
        r"C:\dir\name\",
    ] {
        assert!(!draft_destination(Path::new(value)));
    }
    let tmp = tempfile::tempdir().unwrap();
    assert!(draft_destination(&tmp.path().join("Мой файл.txt")));
}

#[test]
fn folder_tags_are_edited_on_the_clicked_branch_only_after_confirmation() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    let shown = frame(&mut app, &ctx, 0.05, vec![]);
    secondary_click_at(&mut app, &ctx, 0.1, label(&shown, "▱ Unix"));
    frame(&mut app, &ctx, 0.3, vec![]);
    let menu = frame(&mut app, &ctx, 0.4, vec![]);
    click_at(&mut app, &ctx, 0.5, label(&menu, "Метки папки…"));
    frame(&mut app, &ctx, 0.7, vec![]);
    let dialog = frame(&mut app, &ctx, 0.8, vec![]);
    assert!(has_text(&dialog, "Ops/Unix"));
    click_at(&mut app, &ctx, 0.9, label(&dialog, "Отмена"));
    assert!(app.dialog.is_none());
    assert!(commands.try_recv().is_err());
}

#[test]
fn restored_telnet_needs_consent_for_the_same_pane_and_destination() {
    for changed in [false, true] {
        let (mut app, tx, rx) = fixture();
        let ctx = egui::Context::default();
        frame(&mut app, &ctx, 0., vec![]);
        let mut book = app.ws.snapshot.clone();
        let profile = &mut book.profiles[0];
        profile.protocol = Protocol::Telnet;
        profile.port = 2323;
        profile.username.clear();
        profile.has_password = false;
        tx.send(Event::Snapshot(book.clone())).unwrap();
        let layout = "ptsr-layout;1;0\n2;1;0,1;ssh-1";
        tx.send(Event::Layout(layout.into())).unwrap();
        frame(&mut app, &ctx, 0.1, vec![]);
        let rendered = frame(&mut app, &ctx, 0.2, vec![]);
        let right = inspect(&rendered)
            .0
            .into_iter()
            .filter(|(s, _)| s == "Подключиться")
            .map(|(_, pos)| pos)
            .max_by(|a, b| a.x.total_cmp(&b.x))
            .unwrap();
        click_at(&mut app, &ctx, 0.3, right);
        assert!(rx.try_recv().is_err(), "dial before Telnet consent");
        frame(&mut app, &ctx, 0.4, vec![]);
        let modal = frame(&mut app, &ctx, 0.5, vec![]);
        label(&modal, "QA target — fixture.invalid:2323");
        if changed {
            book.profiles[0].port += 1;
            tx.send(Event::Snapshot(book.clone())).unwrap();
        }
        let approve = label(&modal, "Подключиться без шифрования");
        click_at(&mut app, &ctx, 0.6, approve);
        if changed {
            assert!(app.ws.notice.contains("назначение изменилось"));
        } else {
            assert!(
                matches!(rx.try_recv(), Ok(Command::ConnectChecked { pane: 2, target, .. }) if target == book.profiles[0])
            );
        }
        assert!(rx.try_recv().is_err());
        assert_eq!(app.ws.layout_record(), layout);
        assert_eq!(app.ws.tab(1).unwrap().stage, Stage::Closed);
    }
}

#[test]
fn template_save_preserves_tag_boundaries_until_the_field_is_edited() {
    for edited in [false, true] {
        let (mut app, _tx, rx) = fixture();
        let ctx = egui::Context::default();
        frame(&mut app, &ctx, 0., vec![]);
        let mut source = app.ws.snapshot.profiles[0].clone();
        source.tags = vec!["отдел 7".into(), "a,b".into(), "qa".into()];
        app.dialog = Some(Dialog::Profile(ProfileForm::from_template(&source)));
        frame(&mut app, &ctx, 0.1, vec![]);
        frame(&mut app, &ctx, 0.2, vec![]);
        let text = |s: &str| vec![egui::Event::Text(s.into())];
        let form = frame(&mut app, &ctx, 0.3, text("New"));
        let tags = label(&form, "отдел 7, a,b, qa");
        let host = egui::pos2(tags.x, label(&form, "Удалённый хост *").y);
        click_at(&mut app, &ctx, 0.4, host);
        frame(&mut app, &ctx, 0.5, text("new.invalid"));
        if edited {
            click_at(&mut app, &ctx, 0.6, tags);
            frame(&mut app, &ctx, 0.7, text("x"));
        }
        let form = frame(&mut app, &ctx, 0.8, vec![]);
        click_at(&mut app, &ctx, 0.9, label(&form, "Сохранить"));
        let Command::SaveProfile { draft, .. } = rx.try_recv().unwrap() else {
            panic!("expected only a profile save");
        };
        assert_eq!(draft.id, None);
        assert_eq!(draft.name, "New");
        assert_eq!(draft.host, "new.invalid");
        if edited {
            assert!(draft.tags.iter().any(|tag| tag.contains('x')));
        } else {
            assert_eq!(draft.tags, source.tags);
        }
        assert!(rx.try_recv().is_err());
    }
}

#[test]
fn ssh_reconnect_in_one_frame_reopens_files_and_only_requested_metrics() {
    for enabled in [true, false] {
        let (mut app, events, commands) = fixture();
        let ctx = egui::Context::default();
        frame(&mut app, &ctx, 0., vec![]);
        app.ws.snapshot.settings.ssh_metrics = enabled;
        app.pick_profile("ssh-1", true);
        let pane = app.ws.active.unwrap();
        let state = |stage| Event::State {
            pane,
            stage,
            message: String::new(),
        };
        let requests = || {
            let mut lists = Vec::new();
            let mut watches = Vec::new();
            for command in commands.try_iter() {
                match command {
                    Command::ListDir {
                        pane: id,
                        request,
                        path,
                    } => {
                        assert_eq!((id, path.as_str()), (pane, "."));
                        lists.push(request);
                    }
                    Command::WatchMetrics { pane: id, enable } => watches.push((id, enable)),
                    _ => {}
                }
            }
            (lists, watches)
        };
        events.send(state(Stage::Connected)).unwrap();
        frame(&mut app, &ctx, 0.1, vec![]);
        let (initial, watches) = requests();
        assert_eq!(initial.len(), 1);
        assert_eq!(watches, Vec::from_iter(enabled.then_some((pane, true))));
        events.send(Event::TransferChannelClosed(pane)).unwrap();
        events.send(state(Stage::Connecting)).unwrap();
        events.send(state(Stage::Connected)).unwrap();
        frame(&mut app, &ctx, 0.2, vec![]);
        frame(&mut app, &ctx, 0.3, vec![]);
        let (fresh, resumed) = requests();
        assert_eq!((fresh.len(), resumed), (1, watches));
        assert_ne!(fresh, initial);
    }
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
        state: ptsr_model::MetricsState::Timeout,
    })
    .unwrap();
    let picture = frame(&mut app, &ctx, 3., vec![]);
    assert!(!has_text(&picture, "Сервер не ответил"));
    assert!(app.ws.tab(panes[0]).unwrap().metrics.is_none());
    tx.send(Event::Metrics {
        pane: panes[1],
        state: ptsr_model::MetricsState::Unavailable,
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
    use ptsr_model::{
        command_queue::{self, Delivery},
        rdp::Input,
    };
    let (tx, commands) = command_queue::channel(1);
    let (_events, rx) = channel();
    let mut app = PtsrApp::new(tx, rx);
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
    app: &mut PtsrApp,
    ctx: &egui::Context,
    time: f64,
    events: Vec<egui::Event>,
) -> FullOutput {
    frame_at(app, ctx, time, events, Vec2::new(1100.0, 720.0))
}
pub(super) fn frame_at(
    app: &mut PtsrApp,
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
pub(super) fn click_at(app: &mut PtsrApp, ctx: &egui::Context, time: f64, pos: Pos2) {
    frame(app, ctx, time - 0.01, vec![egui::Event::PointerMoved(pos)]);
    frame(app, ctx, time, click(pos));
}
pub(super) fn click_at_size(
    app: &mut PtsrApp,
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
/// Clicks the widget labelled `name` once the window has stopped moving.
///
/// A modal anchored to the centre re-measures itself for a frame or two after
/// its content arrives, so a position taken from an older frame can land just
/// outside the widget. Coordinates are re-read until the label holds still for
/// two frames; a layout that never settles is reported instead of clicked into
/// the void.
pub(super) fn click_text(
    app: &mut PtsrApp,
    ctx: &egui::Context,
    time: f64,
    name: &str,
) -> FullOutput {
    let mut spot = label(&frame(app, ctx, time - 0.12, vec![]), name);
    let mut still = 0;
    for step in 0..8 {
        let at = time - 0.11 + 0.01 * step as f64;
        let picture = frame(app, ctx, at, vec![egui::Event::PointerMoved(spot)]);
        let next = label(&picture, name);
        if (next - spot).length() < 0.01 {
            still += 1;
            if still == 2 {
                return frame(app, ctx, time, click(spot));
            }
        } else {
            still = 0;
        }
        spot = next;
    }
    panic!("the layout around {name} did not settle");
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

fn local_chord(modifiers: egui::Modifiers, pressed: bool) -> egui::Event {
    egui::Event::Key {
        key: Key::T,
        physical_key: Some(Key::T),
        modifiers,
        pressed,
        repeat: false,
    }
}

#[test]
fn local_shortcut_uses_keydown_not_modifiers_at_frame_end() {
    use egui::Modifiers as M;
    let (mut app, _tx, cmd) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    let chord = M::CTRL | M::SHIFT;
    for modifiers in [M::CTRL, M::SHIFT, chord | M::ALT, chord | M::MAC_CMD] {
        frame(
            &mut app,
            &ctx,
            0.1,
            vec![local_chord(modifiers, true), local_chord(M::NONE, false)],
        );
        assert!(app.ws.active.is_none());
    }
    frame(
        &mut app,
        &ctx,
        0.2,
        vec![local_chord(chord, true), local_chord(M::NONE, false)],
    );
    let active = app
        .ws
        .active
        .expect("quick key release must still open a tab");
    assert!(matches!(cmd.try_recv(), Ok(Command::OpenLocal {pane,..}) if pane == active));
    assert!(
        !cmd.try_iter()
            .any(|c| matches!(c, Command::OpenLocal { .. } | Command::Input { .. }))
    );
    ctx.input(|i| {
        assert!(!i.events.contains(&local_chord(chord, true)));
        assert!(i.events.contains(&local_chord(M::NONE, false)));
    });
}

#[test]
fn local_shortcut_does_not_repeat_or_steal_another_views_input() {
    let chord = egui::Modifiers::CTRL | egui::Modifiers::SHIFT;
    for case in ["dialog", "rdp", "prompt", "previous prompt", "repeat"] {
        let (mut app, _tx, cmd) = fixture();
        let ctx = egui::Context::default();
        frame(&mut app, &ctx, 0., vec![]);
        app.ws.pick("ssh-1");
        match case {
            "dialog" => app.dialog = Some(Dialog::About),
            "rdp" => {
                app.ws.snapshot.profiles[0].protocol = Protocol::Rdp;
                app.ws.connect();
                assert_eq!(app.ws.active_tab().unwrap().protocol, Some(Protocol::Rdp));
            }
            "prompt" => {
                app.ws.connect_interactive();
                let pane = app.ws.active.unwrap();
                app.ws.event(Event::Interactive {
                    pane,
                    round: 1,
                    title: String::new(),
                    instructions: String::new(),
                    fields: vec!["Field".into()],
                });
                assert_eq!(app.ws.active_interactive(), Some((pane, 1)));
            }
            "previous prompt" => app.shown_interactive = Some((1, 1)),
            "repeat" => {
                frame(
                    &mut app,
                    &ctx,
                    0.1,
                    vec![local_chord(egui::Modifiers::NONE, true)],
                );
            }
            _ => unreachable!(),
        }
        let before = app.ws.active;
        let _ = ctx.run_ui(
            RawInput {
                modifiers: chord,
                events: vec![local_chord(chord, true)],
                ..Default::default()
            },
            |ui| app.show(ui),
        );
        assert_eq!(app.ws.active, before, "{case}");
        assert!(
            !cmd.try_iter()
                .any(|c| matches!(c, Command::OpenLocal { .. })),
            "{case}"
        );
    }
}

#[test]
fn find_chord_requires_a_fresh_exact_press() {
    use egui::Modifiers as M;
    let (mut app, _tx, _cmd) = fixture();
    let ctx = egui::Context::default();
    app.ws.local();
    let id = app.ws.active.unwrap();
    frame(&mut app, &ctx, 0., vec![]);
    let chord = M::CTRL | M::SHIFT | M::COMMAND;
    let mut send = |time, modifiers, pressed, expected: bool| {
        let key = egui::Event::Key {
            key: Key::F,
            physical_key: Some(Key::F),
            modifiers,
            pressed,
            repeat: false,
        };
        frame(&mut app, &ctx, time, vec![key]);
        assert_eq!(
            app.ws
                .tab_mut(id)
                .unwrap()
                .term_mut()
                .unwrap()
                .find
                .is_some(),
            expected
        );
        ctx.input(|i| {
            assert_eq!(
                i.events
                    .iter()
                    .any(|e| matches!(e, egui::Event::Key { key: Key::F, .. })),
                !expected
            )
        });
    };
    send(0.1, chord | M::ALT, true, false);
    send(0.2, chord, true, false);
    send(0.3, chord, false, false);
    send(0.4, chord, true, true);
}

#[test]
fn find_repeated_submissions_allow_long_scans_to_finish() {
    use egui::Modifiers as M;
    for submit in [Some(M::NONE), Some(M::SHIFT), None] {
        let (mut app, event, cmd) = fixture();
        let ctx = egui::Context::default();
        frame(&mut app, &ctx, 0., vec![]);
        app.ws.local();
        let id = app.ws.active.unwrap();
        cmd.recv().unwrap();
        event
            .send(Event::State {
                pane: id,
                stage: Stage::Connected,
                message: String::new(),
            })
            .unwrap();
        app.focus_terminal = true;
        frame(&mut app, &ctx, 0.1, vec![]);
        let rows = format!(
            "hit\r\n{}hit\r\n{}hit",
            "row\r\n".repeat(120),
            "row\r\n".repeat(120)
        );
        event
            .send(Event::Bytes {
                pane: id,
                bytes: rows.into_bytes(),
            })
            .unwrap();
        frame(&mut app, &ctx, 0.2, vec![]);
        let key = |key, modifiers| egui::Event::Key {
            key,
            modifiers,
            physical_key: Some(key),
            pressed: true,
            repeat: false,
        };
        frame(&mut app, &ctx, 0.3, vec![key(Key::F, M::CTRL | M::SHIFT)]);
        frame(&mut app, &ctx, 0.4, vec![egui::Event::Text("hit".into())]);
        let output = frame(&mut app, &ctx, 0.5, vec![]);
        let search = label(
            &output,
            app.ws.snapshot.settings.language.text("Искать", "Search"),
        );
        let term = app.ws.tab_mut(id).unwrap().term_mut().unwrap();
        let history = term.screen().scrollback_len();
        assert!(history > 128);
        // Even when the time budget expires, advance processes at least one row.
        let budget = history + usize::from(term.screen().size().0.get()) + 1;
        frame(&mut app, &ctx, 0.6, vec![egui::Event::PointerMoved(search)]);
        for i in 0..budget {
            let events = match submit {
                Some(mods) => vec![key(Key::Enter, mods)],
                None => click(search),
            };
            frame(&mut app, &ctx, 0.7 + i as f64 * 0.05, events);
            let term = app.ws.tab_mut(id).unwrap().term_mut().unwrap();
            let find = term.find.as_ref().unwrap();
            if find.done() {
                break;
            }
            assert!(find.busy());
            if i > 0 {
                assert!(!find.hits.is_empty(), "lost first row: {submit:?}");
            }
        }
        let term = app.ws.tab_mut(id).unwrap().term_mut().unwrap();
        let find = term.find.as_ref().unwrap();
        assert!(find.done(), "{submit:?}");
        assert_eq!(find.hits.len(), 3);
        assert_eq!(
            find.index,
            if submit == Some(M::SHIFT) {
                2
            } else {
                usize::from(submit.is_some())
            }
        );
        assert!(!cmd.try_iter().any(|c| matches!(c, Command::Input { .. })));
    }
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
            bytes: b"proof\r\nproof\r\nproof".to_vec(),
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
    let current = |app: &mut PtsrApp| {
        let term = app.ws.tab_mut(id).unwrap().term_mut().unwrap();
        let find = term.find.as_ref().unwrap();
        assert_eq!(find.hits.len(), 3);
        find.index
    };
    assert_eq!(current(&mut app), 0);
    // With only two hits, forward and backward produce the same index.
    use egui::Modifiers as Mods;
    for (time, mods, expected) in [
        (0.65, Mods::SHIFT, 2),
        (0.67, Mods::NONE, 0),
        (0.69, Mods::NONE, 1),
        (0.71, Mods::ALT, 1),
        (0.73, Mods::CTRL, 1),
        (0.75, Mods::ALT | Mods::SHIFT, 1),
        (0.77, Mods::SHIFT, 0),
    ] {
        frame(&mut app, &ctx, time, vec![key(Key::Enter, mods)]);
        assert_eq!(current(&mut app), expected, "{mods:?}");
    }
    // A click beats the opposing Enter; two keyboard directions cancel.
    let lang = app.ws.snapshot.settings.language;
    for (time, button, mods, expected) in [
        (0.78, lang.text("Назад", "Previous match"), Mods::NONE, 2),
        (0.79, lang.text("Вперёд", "Next match"), Mods::SHIFT, 0),
    ] {
        let out = frame(&mut app, &ctx, time - 0.008, vec![]);
        let pos = label(&out, button);
        frame(
            &mut app,
            &ctx,
            time - 0.004,
            vec![egui::Event::PointerMoved(pos)],
        );
        let mut events = click(pos);
        events.push(key(Key::Enter, mods));
        frame(&mut app, &ctx, time, events);
        assert_eq!(current(&mut app), expected, "{button}");
    }
    frame(
        &mut app,
        &ctx,
        0.795,
        vec![key(Key::Enter, Mods::SHIFT), key(Key::Enter, Mods::NONE)],
    );
    assert_eq!(current(&mut app), 0);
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
        ui_font_weight: ptsr_model::UiFontWeight::Bold,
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
        mode: None,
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
fn draft_reveal_expires_without_extending_on_repaint() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    frame(&mut app, &ctx, 0., vec![]);
    let p = app.ws.snapshot.profiles[0].clone();
    app.dialog = Some(Dialog::Profile(ProfileForm::new(Some(p), String::new())));
    frame(&mut app, &ctx, 0.5, vec![]);
    click_text(&mut app, &ctx, 1., "Не менять");
    frame(&mut app, &ctx, 1.5, vec![]);
    click_text(&mut app, &ctx, 2., "Ввести вручную");
    frame(&mut app, &ctx, 2.5, vec![]);
    let input = "Яж";
    let field = frame(&mut app, &ctx, 3., vec![egui::Event::Text(input.into())]);
    let (caption, _) = inspect(&field)
        .0
        .into_iter()
        .find(|(s, _)| s.starts_with("Показать"))
        .unwrap();
    let check = |out: &FullOutput, visible: bool| {
        let glyphs: String = inspect(out)
            .0
            .into_iter()
            .filter(|(s, _)| matches!(s.as_str(), "Я" | "ж" | "•"))
            .map(|(s, _)| s)
            .collect();
        assert!(glyphs == if visible { input } else { "••" });
        let nodes = &out.platform_output.accesskit_update.as_ref().unwrap().nodes;
        let flag = &nodes
            .iter()
            .find(|(_, n)| n.label() == Some(&caption))
            .unwrap()
            .1;
        assert_eq!(flag.toggled(), Some(visible.into()));
    };
    check(&field, false);
    let shown = click_text(&mut app, &ctx, 4., &caption);
    check(&frame(&mut app, &ctx, 13.9, vec![]), true);
    let expired = frame(&mut app, &ctx, 14., vec![]);
    assert!(
        has_text(&expired, "•"),
        "not masked at the ten-second deadline"
    );
    check(&expired, false);
    check(&shown, true);
    check(&click_text(&mut app, &ctx, 15., &caption), true);
    check(&click_text(&mut app, &ctx, 16., &caption), false);
    assert!(commands.try_recv().is_err());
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
        matches!(commands.try_recv(),Ok(Command::SaveProfile{draft,password:ptsr_model::PasswordChange::New(s)}) if draft.name.contains("-edited") && s.expose()=="qa-mask")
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
                mode: None,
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
fn saved_key_choice_forgets_removed_entry_even_if_file_still_exists() {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!()
    };
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    assert!(file.is_file());
    let first = format!(
        "ptsr-keys;1\nE\t1\ted25519\t{}\tAlpha\t\t/unused\n",
        "A".repeat(43)
    );
    let both = format!(
        "{first}E\t2\ted25519\t{}\tBravo\t\t{}\nD\t1\n",
        "B".repeat(43),
        file.display()
    );
    events.send(Event::Keys(Some(both))).unwrap();
    events
        .send(Event::Password {
            pane,
            label: "QA".into(),
        })
        .unwrap();
    let mut now = 0.1;
    let mut draw = |app: &mut PtsrApp, name: &str| {
        now += 0.2;
        frame(app, &ctx, now, vec![]);
        let view = frame(app, &ctx, now + 0.01, vec![]);
        if !name.is_empty() {
            click_at(app, &ctx, now + 0.02, label(&view, name));
        }
        view
    };
    draw(&mut app, "Использовать файл ключа SSH");
    draw(&mut app, "Bravo");
    let path = file.to_str().unwrap();
    assert!(has_text(&draw(&mut app, ""), path));
    draw(&mut app, "Выбрать вручную");
    assert!(!has_text(&draw(&mut app, ""), path));
    draw(&mut app, "Bravo");
    assert!(has_text(&draw(&mut app, ""), path));
    events.send(Event::Keys(Some(first))).unwrap();
    let after = draw(&mut app, "Отправить");
    assert!(!has_text(&after, path) && !has_text(&after, "Bravo"));
    assert!(has_text(&draw(&mut app, ""), "Абсолютный локальный путь"));
    assert!(commands.try_recv().is_err());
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
        matches!(command, Command::AnswerKeyFile { pane: p, path: f, saved: None, passphrase: Some(s) } if p == pane && f == path && s.expose() == "optional-fixture-secret")
    );
    assert!(app.challenge_key.is_none() && app.challenge_secret.empty());
}

#[test]
fn ssh_paste_confirmation_is_an_opt_in_setting() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    let home = frame(&mut app, &ctx, 0.05, vec![]);
    click_at(&mut app, &ctx, 0.1, label(&home, "Настройки"));
    let dialog = frame(&mut app, &ctx, 0.2, vec![]);
    let choice = "Всегда подтверждать вставку в SSH";
    assert!(has_text(&dialog, choice), "missing SSH paste setting");
    click_at(&mut app, &ctx, 0.3, label(&dialog, choice));
    let edited = frame(&mut app, &ctx, 0.4, vec![]);
    click_at(&mut app, &ctx, 0.5, label(&edited, "Сохранить"));
    let saved = commands
        .try_iter()
        .find_map(|command| match command {
            Command::SaveSettings(s) => Some(s),
            _ => None,
        })
        .expect("saved SSH paste setting");
    assert_eq!(
        saved,
        Settings {
            confirm_all_ssh_pastes: true,
            ssh_metrics: false,
            ..Default::default()
        }
    );
}

#[test]
fn appearance_settings_apply_black_green_scale_and_weight_then_reset_on_minimal_window() {
    use ptsr_model::UiFontWeight;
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
    use ptsr_model::UiFontWeight;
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
                    mode: None,
                },
                Entry {
                    name: "readme.txt".into(),
                    size: Some(3),
                    is_dir: false,
                    mode: None,
                },
            ],
        })
        .unwrap();
    let listed = frame(&mut app, &ctx, 0.3, vec![]);
    let folder = label(&listed, "▱ logs");

    // Synthetic local files: one regular file and one directory that must be
    // ignored instead of being queued as an upload.
    let sandbox = std::env::temp_dir().join(format!("ptsr-drop-{}", std::process::id()));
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
    let drop_with_events = |app: &mut PtsrApp,
                            time: f64,
                            pos: Pos2,
                            files: Vec<PathBuf>,
                            mut events: Vec<egui::Event>| {
        events.push(egui::Event::PointerMoved(pos));
        ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1100.0, 720.0))),
                time: Some(time),
                events,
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

    let drop_files =
        |app: &mut PtsrApp, time, pos, files| drop_with_events(app, time, pos, files, vec![]);
    // Raw file events bypass ordinary widget interaction. Neither an open
    // dialog nor the disabled background of a separate modal accepts a drop.
    app.dialog = Some(Dialog::Settings(app.ws.snapshot.settings.clone()));
    frame(&mut app, &ctx, 0.31, vec![]);
    let blocked = drop_files(&mut app, 0.32, folder, vec![local.clone()]);
    assert!(matches!(app.dialog, Some(Dialog::Settings(_))));
    assert!(drain_uploads(&commands).is_empty(), "drop behind settings");
    assert!(!has_text(&blocked, "↓ /srv/logs"));
    let closing = drop_with_events(
        &mut app,
        0.33,
        folder,
        vec![local.clone()],
        plain_key(Key::Escape),
    );
    assert!(app.dialog.is_none());
    assert!(drain_uploads(&commands).is_empty(), "drop during dismissal");
    assert!(!has_text(&closing, "↓ /srv/logs"));
    app.ws.exchange.open(crate::exchange::Direction::Import);
    let blocked = drop_files(&mut app, 0.34, folder, vec![local.clone()]);
    assert!(app.dialog.is_none() && app.ws.exchange.opened());
    assert!(drain_uploads(&commands).is_empty(), "disabled sidebar");
    assert!(!has_text(&blocked, "↓ /srv/logs"));
    app.ws.exchange.disconnected();
    frame(&mut app, &ctx, 0.35, vec![]);
    assert!(drain_uploads(&commands).is_empty(), "no replay after close");

    // Hovering with files highlights the row the drop would land in.
    let hovered = drop_files(&mut app, 0.4, folder, vec![local.clone()]);
    assert!(has_text(&hovered, "↓ /srv/logs"));
    let uploads = drain_uploads(&commands);
    assert_eq!(uploads.len(), 1, "one drop sends one upload");
    assert_eq!(
        (uploads[0].0, uploads[0].1.as_str(), uploads[0].2.as_path()),
        (pane, "/srv/logs", local.as_path())
    );

    #[cfg(any(unix, windows))]
    {
        let linked = crate::state::linked_test_folder(&sandbox).join("payload.txt");
        std::fs::write(sandbox.join("other/payload.txt"), b"wrong").unwrap();
        assert_eq!(std::fs::read(&linked).unwrap(), b"wrong");
        let mixed = drop_files(&mut app, 0.45, folder, vec![linked, local.clone()]);
        assert!(has_text(&mixed, "↓ /srv/logs"));
        let uploads = drain_uploads(&commands);
        assert_eq!(uploads.len(), 1, "only the ordinary file uploads");
        assert_eq!(
            (uploads[0].0, uploads[0].1.as_str(), uploads[0].2.as_path()),
            (pane, "/srv/logs", local.as_path())
        );
    }

    // A pointer outside every folder row keeps the listed directory; a dropped
    // directory never becomes an upload.
    let away = drop_files(&mut app, 0.5, Pos2::new(1080.0, 700.0), vec![local.clone()]);
    assert!(!has_text(&away, "↓ /srv"));
    let uploads = drain_uploads(&commands);
    assert_eq!(uploads.len(), 1);
    assert_eq!(uploads[0].1, "/srv");
    drop_files(&mut app, 0.6, folder, vec![nested]);
    assert!(drain_uploads(&commands).is_empty());

    app.ws.list(pane, "/next".into());
    assert!(matches!(commands.try_recv(), Ok(Command::ListDir { .. })));
    let pending = drop_files(&mut app, 0.7, folder, vec![local]);
    assert!(!has_text(&pending, "↓ /srv"));
    assert!(drain_uploads(&commands).is_empty(), "stale destination");
    std::fs::remove_dir_all(&sandbox).unwrap();
}

#[test]
fn appearance_settings_labels_use_english_terms() {
    use ptsr_model::UiFontWeight;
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
                    mode: None,
                },
                Entry {
                    name: "readme.txt".into(),
                    size: Some(3),
                    is_dir: false,
                    mode: None,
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
    use ptsr_model::{EditorReply, SecretText};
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
    for i in 0..ptsr_model::MAX_EDITOR_DOCUMENTS {
        app.ws.open_editor(pane, format!("/{i}.ini"));
        let Command::OpenText { doc, .. } = commands.try_recv().unwrap() else {
            panic!("expected OpenText")
        };
        ids.push(doc);
    }
    app.ws.open_editor(pane, "/1.ini".into());
    app.ws.open_editor(pane, "/overflow.ini".into());
    assert_eq!(app.ws.editors.len(), ptsr_model::MAX_EDITOR_DOCUMENTS);
    assert!(commands.try_recv().is_err());
    for (i, &doc) in ids.iter().enumerate().rev() {
        app.ws.event(Event::Editor {
            pane,
            doc,
            reply: EditorReply::Opened {
                text: SecretText::new(format!("value={i}")),
                encoding: EditorEncoding::Utf8,
            },
        });
    }
    for (i, e) in app.ws.editors.iter().enumerate() {
        assert_eq!(e.body().unwrap().expose(), format!("value={i}"));
    }
}
#[test]
fn sftp_editor_detects_and_switches_syntax_without_changing_the_draft() {
    use ptsr_model::{EditorReply, SecretText};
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
            reply: EditorReply::Opened {
                text: SecretText::new(body.into()),
                encoding: EditorEncoding::Utf8,
            },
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

fn secondary_click_at(app: &mut PtsrApp, ctx: &egui::Context, time: f64, pos: Pos2) {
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

#[test]
fn create_folder_waits_for_a_live_session_list() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    app.dialog = Some(Dialog::Folder(" Ops/New ".into()));
    let warning = "Список подключений сейчас недоступен.";
    for (time, ready, offline) in [(0.3, false, false), (0.6, true, true)] {
        app.ws.ready = ready;
        app.ws.offline = offline;
        frame(&mut app, &ctx, time - 0.2, vec![]);
        let shot = click_text(&mut app, &ctx, time, "Создать");
        assert!(
            !commands
                .try_iter()
                .any(|c| matches!(c, Command::AddFolder(_)))
        );
        assert!(has_text(&shot, warning));
        assert!(matches!(&app.dialog, Some(Dialog::Folder(s)) if s == " Ops/New "));
    }
    app.ws.offline = false;
    let shot = frame(&mut app, &ctx, 0.7, vec![]);
    assert!(!has_text(&shot, warning));
    assert!(
        !commands
            .try_iter()
            .any(|c| matches!(c, Command::AddFolder(_)))
    );
    click_text(&mut app, &ctx, 1., "Создать");
    assert!(app.dialog.is_none());
    let sent: Vec<_> = commands
        .try_iter()
        .filter_map(|c| match c {
            Command::AddFolder(s) => Some(s),
            _ => None,
        })
        .collect();
    assert_eq!(sent, ["Ops/New"]);
}

#[test]
fn disconnected_folder_drafts_are_cancellable_but_not_submittable() {
    for rename in [false, true] {
        let (mut app, events, commands) = fixture();
        let ctx = egui::Context::default();
        frame(&mut app, &ctx, 0., vec![]);
        app.dialog = Some(if rename {
            Dialog::RenameFolder {
                path: "Ops/Unix".into(),
                name: "Draft".into(),
            }
        } else {
            Dialog::Folder("Draft".into())
        });
        frame(&mut app, &ctx, 0.1, vec![]);
        drop(events);
        frame(&mut app, &ctx, 0.2, vec![]);
        assert!(app.ws.offline);
        let shot = click_text(
            &mut app,
            &ctx,
            0.5,
            if rename {
                "Переименовать"
            } else {
                "Создать"
            },
        );
        assert!(has_text(&shot, "Список подключений сейчас недоступен."));
        assert!(
            matches!(&app.dialog,Some(Dialog::Folder(name) | Dialog::RenameFolder {name,..}) if name == "Draft")
        );
        click_text(&mut app, &ctx, 0.8, "Отмена");
        assert!(app.dialog.is_none());
        app.dialog = Some(Dialog::delete_folder(&app.ws.snapshot, "Ops"));
        frame(&mut app, &ctx, 1., vec![]);
        assert!(app.dialog.is_none());
        assert!(!commands.try_iter().any(|c| matches!(
            c,
            Command::AddFolder(_) | Command::RenameFolder { .. } | Command::DeleteFolder { .. }
        )));
    }
}

#[test]
fn bulk_preview_from_sidebar_cancels_then_sends_only_the_displayed_changes() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    let mut first = app.ws.snapshot.profiles[0].clone();
    first.has_password = false;
    first.tags = vec!["qa".into()];
    let mut second = first.clone();
    second.id = "ssh-2".into();
    second.name = "Second".into();
    second.folder = "Lab".into();
    second.port = 2222;
    let mut third = first.clone();
    third.id = "ssh-3".into();
    third.name = "Third".into();
    third.tags.clear();
    let original = vec![first, second, third];
    app.ws.snapshot.profiles = original.clone();
    app.ws.pick("ssh-1");
    for id in ["ssh-2", "ssh-3"] {
        app.ws.pick_click(
            &[],
            id,
            crate::state::ClickMods {
                toggle: true,
                extend: false,
            },
        );
    }
    let edit = |app: &mut PtsrApp, port| {
        let Some(Dialog::GroupEdit(form)) = &mut app.dialog else {
            panic!("expected batch form")
        };
        form.set_fields(" Ops\\Unix/ ", "#QA, qa", port);
    };
    let check = |out: &FullOutput| {
        assert!(has_text(out, "Изменятся профили: 2 из 3"));
        assert!(has_text(out, "Папка: 1 · Метки: 1 · Порт: 1 · Шлюз: 0"));
    };
    click_text(&mut app, &ctx, 0.3, "Групповая правка (3)");
    edit(&mut app, "22");
    frame(&mut app, &ctx, 0.4, vec![]);
    check(&frame(&mut app, &ctx, 0.5, vec![]));
    click_text(&mut app, &ctx, 0.7, "Отмена");
    assert!(app.dialog.is_none());
    assert_eq!(app.ws.snapshot.profiles, original);
    assert!(commands.try_recv().is_err());
    click_text(&mut app, &ctx, 1.0, "Групповая правка (3)");
    frame(&mut app, &ctx, 1.1, vec![]);
    assert!(has_text(
        &frame(&mut app, &ctx, 1.2, vec![]),
        "Нет изменений"
    ));
    edit(&mut app, "2222");
    frame(&mut app, &ctx, 1.3, vec![]);
    let before = frame(&mut app, &ctx, 1.4, vec![]);
    assert!(has_text(&before, "Изменятся профили: 3 из 3"));
    let pos = label(&before, "Применить");
    let mut press = click(pos);
    let release = press.pop().unwrap();
    frame(&mut app, &ctx, 1.5, press);
    assert!(commands.try_recv().is_err());
    // Update between press and release: the command must match the final frame.
    edit(&mut app, "22");
    check(&frame(&mut app, &ctx, 1.6, vec![release]));
    assert!(app.dialog.is_none());
    let Command::SaveGroup { drafts } = commands.try_recv().unwrap() else {
        panic!("expected group save")
    };
    assert_eq!(drafts.len(), 2);
    for (draft, source) in drafts.iter().zip(&original[1..]) {
        assert_eq!(draft.id.as_ref(), Some(&source.id));
        assert_eq!(draft.name, source.name);
        assert_eq!(draft.host, source.host);
        assert_eq!(draft.username, source.username);
        assert_eq!(draft.port, 22);
        assert_eq!(draft.folder, "Ops/Unix");
        assert_eq!(draft.tags, ["qa"]);
        assert!(draft.gateway.is_none());
    }
    assert!(commands.try_recv().is_err());
}

#[test]
fn bulk_preview_disables_invalid_and_equivalent_edits_and_retries_busy() {
    use ptsr_model::command_queue::{self, Delivery};
    let (mut initial, _events, _commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut initial, &ctx, 0.0, vec![]);
    let (tx, commands) = command_queue::channel(1);
    let (_events, rx) = channel();
    let mut app = PtsrApp::new(tx, rx);
    let mut snapshot = initial.ws.snapshot.clone();
    snapshot.settings.language = Language::En;
    let mut other = snapshot.profiles[0].clone();
    other.id = "second".into();
    other.name = "Second".into();
    snapshot.profiles.push(other);
    app.ws.event(Event::Snapshot(snapshot));
    let profiles = &app.ws.snapshot.profiles;
    app.dialog = Some(Dialog::GroupEdit(crate::forms::GroupEditForm::new(
        profiles, profiles,
    )));
    let ctx = egui::Context::default();
    let edit = |app: &mut PtsrApp, tags, port| {
        let Some(Dialog::GroupEdit(form)) = &mut app.dialog else {
            panic!("lost draft")
        };
        form.set_fields("Ops/Unix/", tags, port);
    };
    for (i, (tags, port, message)) in [
        ("", "22", "No changes"),
        ("qa", "0", "The port must be a number"),
        ("#", "22", "A tag cannot be empty"),
        ("qa", "2222", "saved password"),
    ]
    .into_iter()
    .enumerate()
    {
        let t = i as f64;
        edit(&mut app, tags, port);
        frame(&mut app, &ctx, t, vec![]);
        assert!(
            has_text(&frame(&mut app, &ctx, t + 0.1, vec![]), message),
            "{message}"
        );
        click_text(&mut app, &ctx, t + 0.3, "Apply");
        assert!(matches!(app.dialog, Some(Dialog::GroupEdit(_))));
    }
    assert!(app.ws.send(Command::AddFolder("busy".into())));
    edit(&mut app, "qa", "22");
    frame(&mut app, &ctx, 4.0, vec![]);
    click_text(&mut app, &ctx, 4.3, "Apply");
    let busy = frame(&mut app, &ctx, 4.4, vec![]);
    assert!(has_text(&busy, "Changes not sent"));
    assert!(has_text(
        &busy,
        "Folder: 0 · Tags: 2 · Port: 0 · Gateway: 0"
    ));
    assert!(matches!(
        commands.recv(),
        Delivery::Command(Command::AddFolder(_))
    ));
    frame(&mut app, &ctx, 4.5, vec![]);
    assert!(app.dialog.is_some());
    click_text(&mut app, &ctx, 4.8, "Apply");
    assert!(app.dialog.is_none());
    assert!(!app.ws.send(Command::AddFolder("probe".into())));
    assert!(
        matches!(commands.recv(), Delivery::Command(Command::SaveGroup { drafts })
        if drafts.len() == 2 && drafts.iter().all(|d| d.tags == ["qa"] && d.port == 22))
    );
}

#[test]
fn folder_drafts_survive_a_busy_queue_until_explicit_retry() {
    use ptsr_model::command_queue::{self, Delivery};
    let (initial, _events, _commands) = fixture();
    for rename in [true, false] {
        let (tx, commands) = command_queue::channel(1);
        let (_events, rx) = channel();
        let mut app = PtsrApp::new(tx, rx);
        app.ws.event(Event::Snapshot(initial.ws.snapshot.clone()));
        let ctx = egui::Context::default();
        app.folder = "Ops/Unix".into();
        app.dialog = Some(if rename {
            Dialog::RenameFolder {
                path: app.folder.clone(),
                name: "Servers".into(),
            }
        } else {
            Dialog::Folder(" Ops/New ".into())
        });
        let button = if rename {
            "Переименовать"
        } else {
            "Создать"
        };
        let fill = |app: &mut PtsrApp| assert!(app.ws.send(Command::AddFolder("busy".into())));
        let drain = || {
            assert!(
                matches!(commands.recv(), Delivery::Command(Command::AddFolder(s)) if s == "busy")
            )
        };
        fill(&mut app);
        frame(&mut app, &ctx, 0.1, vec![]);
        click_text(&mut app, &ctx, 0.3, button);
        assert!(app.ws.notice.contains("Служба занята"));
        assert_eq!(app.folder, "Ops/Unix");
        match &app.dialog {
            Some(Dialog::RenameFolder { path, name }) if rename => {
                assert_eq!(path, "Ops/Unix");
                assert_eq!(name, "Servers");
            }
            Some(Dialog::Folder(path)) if !rename => assert_eq!(path, " Ops/New "),
            _ => panic!("lost folder draft"),
        }
        drain();
        frame(&mut app, &ctx, 0.4, vec![]);
        fill(&mut app);
        drain();
        click_text(&mut app, &ctx, 0.7, button);
        assert!(app.dialog.is_none());
        assert!(!app.ws.send(Command::AddFolder("probe".into())));
        match commands.recv() {
            Delivery::Command(Command::RenameFolder { path, name }) if rename => {
                assert_eq!(path, "Ops/Unix");
                assert_eq!(name, "Servers");
                assert_eq!(app.folder, "Ops/Servers");
            }
            Delivery::Command(Command::AddFolder(path)) if !rename => assert_eq!(path, "Ops/New"),
            _ => panic!("unexpected command"),
        }
    }
}

#[test]
fn folder_delete_rejects_replaced_child_even_when_counts_match() {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    app.ws.snapshot.folders = vec!["Ops".into(), "Ops/Unix".into(), "Ops/Empty".into()];
    app.folder = "Ops".into();
    app.ws.selected = None;
    click_text(&mut app, &ctx, 0.3, "Удалить");
    frame(&mut app, &ctx, 0.4, vec![]);
    let shown = frame(&mut app, &ctx, 0.5, vec![]);
    assert!(has_text(&shown, "Сессии: 1 · Папки: 3 (включая эту)"));
    let delete = label(&shown, "Удалить папку");
    let mut changed = app.ws.snapshot.clone();
    changed.profiles[0].id = "replacement".into();
    events.send(Event::Snapshot(changed)).unwrap();
    let stale = frame(&mut app, &ctx, 0.7, click(delete));
    let next = frame(&mut app, &ctx, 0.8, vec![]);
    assert!(
        !commands
            .try_iter()
            .any(|c| matches!(c, Command::DeleteFolder { .. })),
        "stale confirmation sent"
    );
    for out in [&stale, &next] {
        assert!(has_text(out, Language::Ru.deletion_refused()));
    }
    assert!(has_text(&shown, "Ops/Empty") && has_text(&shown, "Ops/Unix · QA target"));
}

/// The delete confirmation states how much goes away and sends one subtree
/// deletion only after the explicit press.
#[test]
fn folder_delete_states_the_scope_and_sends_one_subtree_command() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.folder = "Ops".into();
    app.ws.snapshot.folders = vec!["Ops".into(), "Ops/Unix".into()];
    app.dialog = Some(Dialog::delete_folder(&app.ws.snapshot, "Ops"));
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
    app.dialog = Some(Dialog::delete_folder(&app.ws.snapshot, "Ops"));
    frame(&mut app, &ctx, 0.28, vec![]);
    let shown = frame(&mut app, &ctx, 0.3, vec![]);
    let delete = label(&shown, "Удалить папку");
    click_at(&mut app, &ctx, 0.4, delete);
    let mut sent = vec![];
    while let Ok(command) = commands.try_recv() {
        match command {
            Command::DeleteFolder { expected } => {
                assert!(expected.matches(&app.ws.snapshot));
                sent.push(expected.path);
            }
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
    app.ws.snapshot.folders = vec!["Ops".into(), "Ops/Unix".into()];
    app.dialog = Some(Dialog::delete_folder(&app.ws.snapshot, "Ops"));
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
fn ssh_paste_confirmation_expires_before_the_replacement_pty_can_receive_input() {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("expected SSH connect")
    };
    let state = |stage| Event::State {
        pane,
        stage,
        message: String::new(),
    };
    events.send(state(Stage::Connected)).unwrap();
    frame(&mut app, &ctx, 0.1, vec![]);
    click_at(&mut app, &ctx, 0.2, Pos2::new(700., 400.));
    let paste = || vec![egui::Event::Paste("one\ntwo".into())];
    frame(&mut app, &ctx, 0.3, paste());
    frame(&mut app, &ctx, 0.4, vec![]);
    let shown = frame(&mut app, &ctx, 0.5, vec![]);
    let target = label(&shown, "Вставить текст");
    let mut gesture = click(target);
    let release = gesture.pop().unwrap();
    frame(&mut app, &ctx, 0.6, gesture);
    let inputs = || {
        commands
            .try_iter()
            .filter_map(|cmd| match cmd {
                Command::Input { pane, bytes } => Some((pane, bytes)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert!(inputs().is_empty());
    // No intervening disconnected frame or tab switch to clear the dialog.
    events.send(Event::TransferChannelClosed(pane)).unwrap();
    events.send(state(Stage::Connecting)).unwrap();
    events.send(state(Stage::Connected)).unwrap();
    let replaced = frame(&mut app, &ctx, 0.7, vec![release]);
    assert!(app.ws.tab(pane).unwrap().connected_ssh());
    assert!(inputs().is_empty(), "old paste reached replacement PTY");
    assert!(!has_text(&replaced, "Вставить текст"));

    click_at(&mut app, &ctx, 0.9, Pos2::new(700., 400.));
    events
        .send(Event::Bytes {
            pane,
            bytes: b"\x1b[?2004h".to_vec(),
        })
        .unwrap();
    frame(&mut app, &ctx, 1.0, paste());
    frame(&mut app, &ctx, 1.1, vec![]);
    let fresh = frame(&mut app, &ctx, 1.2, vec![]);
    assert!(inputs().is_empty());
    click_at(&mut app, &ctx, 1.3, label(&fresh, "Вставить текст"));
    frame(&mut app, &ctx, 1.4, vec![]);
    assert_eq!(inputs(), [(pane, b"\x1b[200~one\ntwo\x1b[201~".to_vec())]);
}

#[test]
fn journal_checked_dialog_cannot_authorize_a_replacement_ssh_session() {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("expected SSH connect")
    };
    let state = |stage| Event::State {
        pane,
        stage,
        message: String::new(),
    };
    events.send(state(Stage::Connected)).unwrap();
    frame(&mut app, &ctx, 0.1, vec![]);
    let live = frame(&mut app, &ctx, 0.2, vec![]);
    click_at(&mut app, &ctx, 0.3, label(&live, "Журнал"));
    frame(&mut app, &ctx, 0.4, vec![]);
    let prompt = frame(&mut app, &ctx, 0.5, vec![]);
    let mark = label(&prompt, "Я согласен на запись фактов этого сеанса");
    click_at(&mut app, &ctx, 0.6, mark);
    assert!(matches!(
        app.dialog,
        Some(Dialog::Journal { consent: true, .. })
    ));
    events.send(Event::TransferChannelClosed(pane)).unwrap();
    events.send(state(Stage::Connecting)).unwrap();
    events.send(state(Stage::Connected)).unwrap();
    let replaced = frame(&mut app, &ctx, 0.7, vec![]);
    assert!(app.ws.tab(pane).unwrap().connected_ssh());
    assert!(!has_text(&replaced, "Начать запись"));
    assert!(has_text(
        &replaced,
        "Сеанс SSH недоступен. Запись невозможна."
    ));
    // The modal recenters after losing the checkbox and start button.
    let settled = frame(&mut app, &ctx, 0.8, vec![]);
    click_at(&mut app, &ctx, 0.9, label(&settled, "Отмена"));
    assert!(app.dialog.is_none() && !app.ws.recording(pane));
}

#[test]
fn journal_end_disables_stale_consent_but_allows_cancel() {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("expected SSH connect")
    };
    let state = |stage| Event::State {
        pane,
        stage,
        message: String::new(),
    };
    events.send(state(Stage::Connected)).unwrap();
    frame(&mut app, &ctx, 0.1, vec![]);
    app.dialog = Some(Dialog::Journal {
        pane,
        generation: app.ws.tab(pane).unwrap().ssh_generation,
        consent: true,
    });
    frame(&mut app, &ctx, 0.2, vec![]);
    let live = frame(&mut app, &ctx, 0.3, vec![]);
    assert!(has_text(&live, "Начать запись"));
    events.send(state(Stage::Closed)).unwrap();
    frame(&mut app, &ctx, 0.4, vec![]);
    let ended = frame(&mut app, &ctx, 0.5, vec![]);
    assert!(!has_text(&ended, "Начать запись") && !has_text(&ended, "Запись идёт."));
    assert!(has_text(&ended, "Сеанс SSH недоступен. Запись невозможна."));
    click_at(&mut app, &ctx, 0.6, label(&ended, "Отмена"));
    assert!(app.dialog.is_none() && !app.ws.recording(pane));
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
    modified_key(key, egui::Modifiers::NONE)
}
fn modified_key(key: Key, modifiers: egui::Modifiers) -> Vec<egui::Event> {
    vec![egui::Event::Key {
        key,
        modifiers,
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

fn left_press(app: &mut PtsrApp, ctx: &egui::Context, time: f64) {
    let mut keys = plain_key(Key::ArrowLeft);
    frame(app, ctx, time, keys.clone());
    if let egui::Event::Key { pressed, .. } = &mut keys[0] {
        *pressed = false;
    }
    frame(app, ctx, time + 0.02, keys);
}

#[test]
fn left_on_folded_profile_folder_selects_parent_without_connecting() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    let first = frame(&mut app, &ctx, 0.0, vec![]);
    click_at(&mut app, &ctx, 0.1, label(&first, "▱ Unix"));
    assert_eq!(app.folder, "Ops/Unix");
    left_press(&mut app, &ctx, 0.2);
    assert!(app.folded.contains("Ops/Unix"));
    assert_eq!(app.folder, "Ops/Unix");
    left_press(&mut app, &ctx, 0.3);
    assert_eq!(app.folder, "Ops");
    assert!(app.folded.contains("Ops/Unix"));
    assert!(!app.folded.contains("Ops"));
    assert!(app.ws.selected.is_none() && app.ws.tabs.is_empty());
    left_press(&mut app, &ctx, 0.4);
    assert!(app.folded.contains("Ops"));
    assert!(!commands.try_iter().any(|c| matches!(
        c,
        Command::ConnectChecked { .. } | Command::ConnectInteractive { .. }
    )));
}

#[test]
fn pending_branch_right_keeps_request_left_cancels_and_retry_ignores_late_reply() {
    let (mut app, ctx, _events, commands, pane) = comparison_fixture();
    let folder = |name: &str| Entry {
        name: name.into(),
        is_dir: true,
        size: None,
        mode: None,
    };
    app.ws.tab_mut(pane).unwrap().sftp.entries = vec![folder("a")];
    let listing = frame(&mut app, &ctx, 0.1, vec![]);
    click_at(&mut app, &ctx, 0.2, label(&listing, "▱ a"));
    let requests = || {
        commands
            .try_iter()
            .filter_map(|cmd| match cmd {
                Command::ListDir {
                    pane: p,
                    path,
                    request,
                } => {
                    assert_eq!(p, pane);
                    assert_eq!(path, "/test/a");
                    Some(request)
                }
                Command::Resize { .. } => None,
                _ => panic!("unexpected command during expansion"),
            })
            .collect::<Vec<_>>()
    };
    for (time, mods) in [(0.25, egui::Modifiers::ALT), (0.27, egui::Modifiers::SHIFT)] {
        frame(&mut app, &ctx, time, modified_key(Key::ArrowRight, mods));
        assert!(requests().is_empty());
        assert!(app.ws.tab(pane).unwrap().sftp.branch_pending.is_none());
    }
    frame(&mut app, &ctx, 0.3, plain_key(Key::ArrowRight));
    let pending = app
        .ws
        .tab(pane)
        .unwrap()
        .sftp
        .branch_pending
        .clone()
        .unwrap();
    assert_eq!(requests(), [pending.0]);
    for (time, mods) in [(0.33, egui::Modifiers::ALT), (0.36, egui::Modifiers::SHIFT)] {
        frame(&mut app, &ctx, time, modified_key(Key::ArrowLeft, mods));
        assert_eq!(
            app.ws.tab(pane).unwrap().sftp.branch_pending.as_ref(),
            Some(&pending)
        );
        assert!(requests().is_empty());
    }
    frame(&mut app, &ctx, 0.4, plain_key(Key::ArrowRight));
    assert_eq!(
        app.ws.tab(pane).unwrap().sftp.branch_pending.as_ref(),
        Some(&pending)
    );
    left_press(&mut app, &ctx, 0.5);
    assert!(app.ws.tab(pane).unwrap().sftp.branch_pending.is_none());
    assert!(requests().is_empty());
    frame(&mut app, &ctx, 0.6, plain_key(Key::ArrowRight));
    let retry = app
        .ws
        .tab(pane)
        .unwrap()
        .sftp
        .branch_pending
        .clone()
        .unwrap();
    assert_ne!(retry.0, pending.0);
    assert_eq!(requests(), [retry.0]);
    let reply = |request, name| Event::Directory {
        pane,
        request,
        path: "/test/a".into(),
        entries: vec![folder(name)],
    };
    app.ws.event(reply(pending.0, "stale"));
    let tree = &app.ws.tab(pane).unwrap().sftp;
    assert_eq!(tree.branch_pending.as_ref(), Some(&retry));
    assert!(tree.branches.is_empty());
    app.ws.event(reply(retry.0, "current"));
    let listing = frame(&mut app, &ctx, 0.7, vec![]);
    assert!(has_text(&listing, "▱ current") && !has_text(&listing, "▱ stale"));
    assert!(requests().is_empty());
}

#[test]
fn pending_branch_left_only_cancels_its_own_row() {
    let (mut app, ctx, _events, commands, pane) = comparison_fixture();
    let folder = |name: &str| Entry {
        name: name.into(),
        is_dir: true,
        size: None,
        mode: None,
    };
    let tree = &mut app.ws.tab_mut(pane).unwrap().sftp;
    tree.entries = vec![folder("a")];
    tree.branches
        .insert("/test/a".into(), vec![folder("b"), folder("bb")]);
    let listing = frame(&mut app, &ctx, 0.1, vec![]);
    click_at(&mut app, &ctx, 0.2, label(&listing, "▱ b"));
    frame(&mut app, &ctx, 0.3, plain_key(Key::ArrowRight));
    let pending = app
        .ws
        .tab(pane)
        .unwrap()
        .sftp
        .branch_pending
        .clone()
        .unwrap();
    assert_eq!(pending.1, "/test/a/b");
    frame(&mut app, &ctx, 0.4, plain_key(Key::ArrowDown));
    assert_eq!(
        app.ws.tab(pane).unwrap().sftp.selection,
        Some(("/test/a/bb".into(), None))
    );
    left_press(&mut app, &ctx, 0.5);
    let tree = &app.ws.tab(pane).unwrap().sftp;
    assert_eq!(tree.selection, Some(("/test/a".into(), None)));
    assert_eq!(tree.branch_pending.as_ref(), Some(&pending));
    frame(&mut app, &ctx, 0.6, plain_key(Key::ArrowDown));
    assert_eq!(
        app.ws.tab(pane).unwrap().sftp.selection,
        Some((pending.1, None))
    );
    left_press(&mut app, &ctx, 0.7);
    let tree = &app.ws.tab(pane).unwrap().sftp;
    assert!(tree.branch_pending.is_none());
    assert!(tree.branches.contains_key("/test/a"));
    assert_eq!(
        commands
            .try_iter()
            .filter(|c| matches!(c, Command::ListDir { .. }))
            .count(),
        1
    );
}

#[test]
fn left_on_folded_remote_folder_selects_parent_without_listing() {
    let (mut app, ctx, _events, commands, pane) = comparison_fixture();
    let folder = |name: &str| Entry {
        name: name.into(),
        is_dir: true,
        size: None,
        mode: None,
    };
    let tree = &mut app.ws.tab_mut(pane).unwrap().sftp;
    tree.entries = vec![folder("a")];
    tree.branches.insert("/test/a".into(), vec![folder("b")]);
    tree.branches.insert("/test/a/b".into(), vec![folder("c")]);
    let listing = frame(&mut app, &ctx, 0.1, vec![]);
    click_at(&mut app, &ctx, 0.2, label(&listing, "▱ b"));
    assert_eq!(
        app.ws.tab(pane).unwrap().sftp.selection,
        Some(("/test/a/b".into(), None))
    );
    left_press(&mut app, &ctx, 0.3);
    let tree = &app.ws.tab(pane).unwrap().sftp;
    assert!(!tree.branches.contains_key("/test/a/b"));
    assert!(tree.branches.contains_key("/test/a"));
    left_press(&mut app, &ctx, 0.4);
    let tree = &app.ws.tab(pane).unwrap().sftp;
    assert_eq!(tree.selection, Some(("/test/a".into(), None)));
    assert!(tree.branches.contains_key("/test/a"));
    left_press(&mut app, &ctx, 0.5);
    assert!(app.ws.tab(pane).unwrap().sftp.branches.is_empty());
    assert!(
        !commands
            .try_iter()
            .any(|c| matches!(c, Command::ListDir { .. } | Command::OpenText { .. }))
    );
}

#[test]
fn tree_arrows_collapse_and_expand_the_folder_under_the_cursor() {
    let (mut app, _events, _commands) = fixture();
    let ctx = egui::Context::default();
    let first = frame(&mut app, &ctx, 0.0, vec![]);
    click_at(&mut app, &ctx, 0.1, label(&first, "▱ Ops"));
    assert_eq!(app.folder, "Ops");

    let exact = |output: &FullOutput, text: &str| inspect(output).0.iter().any(|(s, _)| s == text);
    for (time, mods) in [(0.15, egui::Modifiers::ALT), (0.17, egui::Modifiers::SHIFT)] {
        let output = frame(&mut app, &ctx, time, modified_key(Key::ArrowLeft, mods));
        assert!(!app.folded.contains("Ops"));
        assert!(exact(&output, "QA target"));
    }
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
fn deletion_confirmation_identifies_the_target_and_rejects_a_changed_snapshot() {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    let first = frame(&mut app, &ctx, 0.0, vec![]);
    click_at(&mut app, &ctx, 0.1, label(&first, "QA target"));
    frame(&mut app, &ctx, 0.2, plain_key(Key::Delete));
    frame(&mut app, &ctx, 0.3, vec![]);
    let shown = frame(&mut app, &ctx, 0.4, vec![]);
    assert!(has_text(&shown, "Подтвердить удаление"));
    for field in [
        "Папка: Ops/Unix",
        "SSH · fixture.invalid:22",
        "Пользователь: qa",
    ] {
        assert!(has_text(&shown, field), "missing deletion detail: {field}");
    }
    let mut changed = app.ws.snapshot.clone();
    changed.profiles[0].port = 2222;
    events.send(Event::Snapshot(changed)).unwrap();
    let refused = frame(
        &mut app,
        &ctx,
        0.5,
        click(label(&shown, "Подтвердить удаление")),
    );
    assert!(has_text(&refused, "Запись изменилась"));
    assert!(!has_text(&refused, "Подтвердить удаление"));
    let next = frame(&mut app, &ctx, 0.6, vec![]);
    assert!(
        has_text(&next, "Запись изменилась"),
        "refusal dismissed by the stale click"
    );
    assert!(commands.try_recv().is_err());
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
        Some(Dialog::DeleteProfile(profile)) => {
            assert_eq!(profile, &app.ws.snapshot.profiles[0]);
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

fn comparison_fixture() -> (
    PtsrApp,
    egui::Context,
    Sender<Event>,
    Receiver<Command>,
    PaneId,
) {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("expected SSH connect")
    };
    app.ws.event(Event::State {
        pane,
        stage: Stage::Connected,
        message: String::new(),
    });
    frame(&mut app, &ctx, 0.05, vec![]);
    let request = commands
        .try_iter()
        .find_map(|cmd| match cmd {
            Command::ListDir { request, .. } => Some(request),
            _ => None,
        })
        .expect("initial list");
    app.ws.event(Event::Directory {
        pane,
        request,
        path: "/test".into(),
        entries: vec![],
    });
    app.files = true;
    (app, ctx, events, commands, pane)
}

#[cfg(windows)]
#[test]
fn explorer_preparation_needs_a_listed_file_and_an_explicit_click() {
    let (mut app, ctx, _events, commands, pane) = comparison_fixture();
    let name = "отчёт 1.txt";
    let remote = &mut app.ws.tab_mut(pane).unwrap().sftp;
    remote.selection = Some(("/test".into(), Some(name.into())));
    assert!(remote.local.folder.is_none());
    click_text(&mut app, &ctx, 0.4, "Для Проводника");
    assert!(
        commands
            .try_iter()
            .all(|c| matches!(c, Command::Resize { .. }))
    );
    app.ws.tab_mut(pane).unwrap().sftp.entries.push(Entry {
        name: name.into(),
        size: Some(4),
        mode: None,
        is_dir: false,
    });
    click_text(&mut app, &ctx, 0.9, "Для Проводника");
    let Command::Download {
        pane: target,
        dir,
        name: file,
        local,
    } = commands.try_recv().unwrap()
    else {
        panic!("expected a download")
    };
    assert_eq!(target, pane);
    assert_eq!(dir, "/test");
    assert_eq!(file, name);
    assert_eq!(local.file_name().unwrap(), name);
    assert!(!local.exists());
    let parent = local.parent().unwrap();
    assert!(parent.is_absolute() && parent.is_dir());
    assert!(commands.try_recv().is_err());
    use ptsr_model::{TransferKind, TransferState};
    let update = |id, state| Event::TransferUpdate {
        pane,
        transfer: id,
        name: name.into(),
        kind: TransferKind::Download,
        state,
    };
    app.ws.event(update(41, TransferState::Queued));
    app.ws.event(Event::DownloadTarget {
        pane,
        transfer: 41,
        local: parent.join("other"),
    });
    app.ws.event(update(41, TransferState::Done));
    let pending = frame(&mut app, &ctx, 1.0, vec![]);
    assert!(has_text(&pending, "Запрошена временная копия"));
    app.ws.event(update(42, TransferState::Queued));
    app.ws.event(Event::DownloadTarget {
        pane,
        transfer: 42,
        local: local.clone(),
    });
    app.ws.event(update(42, TransferState::Running));
    let bytes = b"\x00\xff\r\n";
    std::fs::write(&local, bytes).unwrap();
    let received = parent.join(format!("{name}.received"));
    let running = frame(&mut app, &ctx, 1.1, vec![]);
    assert!(has_text(&running, "Отменить подготовку"));
    app.ws.event(update(42, TransferState::Done));
    let mut time = 1.2;
    let wait = |app: &mut PtsrApp, time: &mut f64, text: &str| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        loop {
            *time += 0.04;
            let out = frame(app, &ctx, *time, vec![]);
            if has_text(&out, text) {
                break label(&out, text);
            }
            assert!(
                std::time::Instant::now() < deadline,
                "missing {text}: {:?}",
                inspect(&out).0
            );
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
    };
    let pos = wait(&mut app, &mut time, "Перетащите в Проводник");
    let rejected = ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1100., 720.))),
            time: Some(time + 0.01),
            dropped_files: vec![egui::DroppedFile {
                path: Some(local.clone()),
                ..Default::default()
            }],
            ..Default::default()
        },
        |ui| app.show(ui),
    );
    assert!(has_text(&rejected, "Перетащите в Проводник"));
    assert!(
        commands
            .try_iter()
            .all(|c| !matches!(c, Command::Upload { .. }))
    );
    assert!(!received.exists());
    assert!(std::fs::write(&local, b"oops").is_err());
    let mut press = click(pos);
    press.pop();
    frame(&mut app, &ctx, time + 0.1, press);
    assert!(!received.exists());
    frame(
        &mut app,
        &ctx,
        time + 0.2,
        vec![egui::Event::PointerMoved(pos + Vec2::new(32., 0.))],
    );
    time += 0.3;
    wait(&mut app, &mut time, "Копия передана");
    assert_eq!(std::fs::read(&received).unwrap(), bytes);
    assert_eq!(std::fs::read(&local).unwrap(), bytes);
    drop(app);
    assert!(!parent.exists());
}

#[test]
fn sync_busy_blocks_the_target_but_not_its_neighbour() {
    let (mut app, ctx, _events, commands, pane) = comparison_fixture();
    let local = tempfile::tempdir().unwrap();
    let remote = &mut app.ws.tab_mut(pane).unwrap().sftp;
    assert!(
        remote
            .local
            .open(&local.path().to_string_lossy(), Language::Ru)
    );
    remote.sync_pending = Some(42);
    let size = Vec2::new(1200., 1400.);
    let compare = |app: &mut PtsrApp, time| {
        let shot = frame_at(app, &ctx, time - 0.02, vec![], size);
        click_at_size(app, &ctx, time, label(&shot, "⇄ Сравнить"), size);
        commands
            .try_iter()
            .filter(|c| !matches!(c, Command::Resize { .. }))
            .collect::<Vec<_>>()
    };
    for (i, target) in [
        Some("/test"),
        Some("/test/"),
        Some("//./test"),
        Some("/dir/../test"),
        None,
    ]
    .into_iter()
    .enumerate()
    {
        app.ws.tab_mut(pane).unwrap().sftp.sync_target = target.map(|p| (p.into(), 1));
        assert!(compare(&mut app, 0.3 + i as f64 * 0.5).is_empty());
        assert!(!app.ws.compare_dirs(pane, local.path().to_owned()));
        assert!(commands.try_recv().is_err());
    }
    app.ws.tab_mut(pane).unwrap().sftp.sync_target = Some(("/test2".into(), 1));
    assert!(
        matches!(compare(&mut app, 3.0).as_slice(), [Command::CompareDirs { path, .. }] if path == "/test")
    );
    assert_eq!(app.ws.tab(pane).unwrap().sftp.sync_pending, Some(42));
}

// Short visible names, but enough escaped bytes and destination text to
// exercise the limit on the complete record, independently of the row cap.
fn forward_size_record(bytes: usize) -> String {
    let mut text = String::from("ptsr-forward;1\n");
    let fixed = "r00 local a%25b 1 1234 22 \n";
    let padding = bytes - text.len() - 32 * fixed.len();
    for i in 0..32 {
        let host = "x".repeat(padding / 32 + usize::from(i < padding % 32));
        text.push_str(&format!("r{i:02} local a%25b 1 1234 22 {host}\n"));
    }
    assert_eq!(text.len(), bytes);
    assert_eq!(
        ptsr_model::ForwardList::parse(&text).unwrap().render(),
        text
    );
    text
}

#[test]
fn forward_size_toggle_counts_the_canonical_lf_but_still_allows_removal() {
    use crate::forms::ForwardsEdit;
    for bytes in [8192, 8193] {
        let (mut app, _events, commands) = fixture();
        let text = forward_size_record(bytes);
        app.ws.event(Event::Forwards(text.trim_end().into()));
        app.ws.forwards_edit(ForwardsEdit::ToggleAuto("r00".into()));
        assert_eq!(app.ws.forwards.text().unwrap(), text);
        if bytes == 8192 {
            assert!(app.ws.forwards_pending);
            assert!(
                matches!(commands.try_recv(),Ok(Command::SaveForwards(s)) if s == text.replacen(" 1 "," 0 ",1))
            );
        } else {
            assert!(!app.ws.forwards_pending && commands.try_recv().is_err());
            assert!(app.ws.notice.contains("8192"));
            app.ws.forwards_edit(ForwardsEdit::Remove("r00".into()));
            assert!(
                matches!(commands.try_recv(),Ok(Command::SaveForwards(s)) if s.len()<8192 && !s.contains("r00 "))
            );
        }
    }
}

#[test]
fn forward_size_long_list_keeps_save_reachable_and_preserves_rejected_fields() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    app.pick_profile("ssh-1", true);
    let pane = app.ws.active.unwrap();
    let text = forward_size_record(8192);
    app.ws.event(Event::Forwards(text.clone()));
    app.dialog = Some(Dialog::Tools(Tool::Tunnel {
        pane,
        port: "2200".into(),
        local: "4500".into(),
    }));
    frame(&mut app, &ctx, 0.1, vec![]);
    let shown = frame(&mut app, &ctx, 0.2, vec![]);
    let save = label(&shown, "Сохранить правило");
    assert!((0.0..720.0).contains(&save.y), "save at {save:?}");
    while commands.try_recv().is_ok() {}
    click_at(&mut app, &ctx, 0.3, save);
    let refused = frame(&mut app, &ctx, 0.4, vec![]);
    assert!(has_text(&refused, "8192 байт"));
    assert!(matches!(
        &app.dialog,
        Some(Dialog::Tools(Tool::Tunnel { port, local, .. })) if port == "2200" && local == "4500"
    ));
    assert_eq!(app.ws.forwards.text().unwrap(), text);
    assert!(!app.ws.forwards_pending);
    assert!(
        !commands
            .try_iter()
            .any(|c| matches!(c, Command::SaveForwards(_)))
    );
}

#[test]
fn forward_size_scroll_to_last_rule_keeps_the_form_fixed_and_deletes_only_that_rule() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    app.pick_profile("ssh-1", true);
    let pane = app.ws.active.unwrap();
    let mut text = String::from("ptsr-forward;1\n");
    for i in 0..64 {
        text.push_str(&format!("r{i:02} socks proxy{i:02} 0 1080 0\n"));
    }
    app.ws.event(Event::Forwards(text.clone()));
    app.dialog = Some(Dialog::Tools(Tool::Tunnel {
        pane,
        port: String::new(),
        local: String::new(),
    }));
    frame(&mut app, &ctx, 0.1, vec![]);
    let top = frame(&mut app, &ctx, 0.2, vec![]);
    let save = label(&top, "Сохранить правило");
    let first = label(&top, "Автозапуск");
    assert!(has_text(&top, "proxy00") && !has_text(&top, "proxy63"));
    frame(
        &mut app,
        &ctx,
        0.3,
        vec![
            egui::Event::PointerMoved(first),
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: Vec2::new(0., -100.),
                phase: egui::TouchPhase::Move,
                modifiers: egui::Modifiers::NONE,
            },
        ],
    );
    for i in 4..10 {
        frame(&mut app, &ctx, f64::from(i) / 10., vec![]);
    }
    let bottom = frame(&mut app, &ctx, 1., vec![]);
    assert!(has_text(&bottom, "proxy63") && !has_text(&bottom, "proxy00"));
    assert_eq!(label(&bottom, "Сохранить правило"), save);
    // The sidebar behind the modal also has a Delete button.
    let rows = inspect(&bottom).0;
    let last = rows
        .iter()
        .find(|(s, _)| s.starts_with("proxy63 ·"))
        .unwrap()
        .1;
    let delete = rows
        .iter()
        .find(|(s, pos)| s == "Удалить" && pos.x > last.x && (pos.y - last.y).abs() < 2.)
        .unwrap()
        .1;
    while commands.try_recv().is_ok() {}
    click_at(&mut app, &ctx, 1.1, delete);
    let expected = text.strip_suffix("r63 socks proxy63 0 1080 0\n").unwrap();
    assert!(matches!(commands.try_recv(), Ok(Command::SaveForwards(s)) if s == expected));
    assert!(commands.try_recv().is_err());
}

#[test]
fn forward_disk_conflict_clears_auto_start_and_renders_a_locked_list() {
    use crate::forms::ForwardsEdit;
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    app.pick_profile("ssh-1", true);
    let pane = app.ws.active.unwrap();
    while commands.try_recv().is_ok() {}
    app.ws.event(Event::Forwards(
        "ptsr-forward;1\nrule-a socks proxy 1 1080 0\n".into(),
    ));
    app.ws.forwards_edit(ForwardsEdit::Remove("rule-a".into()));
    assert!(matches!(commands.try_recv(), Ok(Command::SaveForwards(_))));
    assert!(app.ws.forwards_pending);
    app.ws.event(Event::ForwardsUnavailable);
    assert!(!app.ws.forwards_pending && app.ws.forwards.loaded() && !app.ws.forwards.readable());
    assert!(app.ws.forwards.autostart(pane).is_empty());
    app.ws.forwards_edit(ForwardsEdit::Add(
        ptsr_model::ForwardRule::new(
            "rule-b",
            ptsr_model::ForwardKind::Socks,
            "proxy",
            false,
            1080,
            0,
            "",
        )
        .unwrap(),
    ));
    assert!(commands.try_recv().is_err());
    app.dialog = Some(Dialog::Tools(Tool::Tunnel {
        pane,
        port: String::new(),
        local: String::new(),
    }));
    frame(&mut app, &ctx, 0.1, vec![]);
    let shown = frame(&mut app, &ctx, 0.2, vec![]);
    assert!(has_text(&shown, "Изменения и автозапуск отключены"));
    assert!(!has_text(&shown, "Сохранённых правил нет"));
}

#[test]
fn forward_ack_busy_and_delay_keep_the_last_confirmed_autostart() {
    use crate::forms::ForwardsEdit;
    use ptsr_model::command_queue::{self, Delivery};
    let (tx, commands) = command_queue::channel(1);
    let (_events, rx) = std::sync::mpsc::channel();
    let mut app = PtsrApp::new(tx, rx);
    app.ws
        .event(Event::Snapshot(fixture().0.ws.snapshot.clone()));
    let saved = "ptsr-forward;1\nrule-a socks proxy 1 1080 0\n";
    app.ws.event(Event::Forwards(saved.into()));
    assert!(app.ws.send(Command::AddFolder("busy".into())));
    app.ws.forwards_edit(ForwardsEdit::Remove("rule-a".into()));
    assert_eq!(app.ws.forwards.autostart(7).len(), 1);
    assert!(app.ws.notice.contains("Служба занята"));
    assert!(matches!(
        commands.recv(),
        Delivery::Command(Command::AddFolder(_))
    ));
    for refused in [true, false] {
        app.ws
            .forwards_edit(ForwardsEdit::ToggleAuto("rule-a".into()));
        assert!(!app.ws.send(Command::AddFolder("probe".into())));
        let Delivery::Command(Command::SaveForwards(text)) = commands.recv() else {
            panic!("missing save")
        };
        assert!(text.contains("rule-a socks proxy 0 1080 0"));
        assert_eq!(app.ws.forwards.autostart(7).len(), 1);
        app.ws.forwards_edit(ForwardsEdit::Remove("rule-a".into()));
        assert!(app.ws.send(Command::AddFolder("probe".into())));
        assert!(matches!(
            commands.recv(),
            Delivery::Command(Command::AddFolder(_))
        ));
        app.ws
            .event(Event::Forwards(if refused { saved.into() } else { text }));
        assert_eq!(app.ws.forwards.autostart(7).len(), usize::from(refused));
    }
}

#[test]
fn remote_navigation_blocks_comparison_until_a_fresh_listing() {
    let (mut app, ctx, _events, commands, pane) = comparison_fixture();
    let local = tempfile::tempdir().unwrap();
    assert!(
        app.ws
            .tab_mut(pane)
            .unwrap()
            .sftp
            .local
            .open(&local.path().to_string_lossy(), Language::Ru)
    );
    let size = Vec2::new(1200., 1400.);
    let compare = |app: &mut PtsrApp, time| {
        let shot = frame_at(app, &ctx, time - 0.02, vec![], size);
        click_at_size(app, &ctx, time, label(&shot, "⇄ Сравнить"), size);
        commands
            .try_iter()
            .find(|c| !matches!(c, Command::Resize { .. }))
    };
    let navigate = |app: &mut PtsrApp| {
        app.ws.list(pane, "/new".into());
        let Some(Command::ListDir { request, .. }) = commands
            .try_iter()
            .find(|c| !matches!(c, Command::Resize { .. }))
        else {
            panic!("expected a list request")
        };
        request
    };
    let blocked = |app: &mut PtsrApp, time| {
        assert!(
            compare(app, time).is_none(),
            "button compared the previous directory"
        );
        assert!(!app.ws.compare_dirs(pane, local.path().to_owned()));
        assert!(commands.try_recv().is_err());
    };
    let first = navigate(&mut app);
    blocked(&mut app, 0.3);
    app.ws.event(Event::DirectoryError {
        pane,
        request: first,
        message: String::new(),
    });
    blocked(&mut app, 0.6);
    let expired = navigate(&mut app);
    app.ws.tab_mut(pane).unwrap().sftp.deadline = Some(std::time::Instant::now());
    app.ws.poll();
    assert!(!app.ws.tab(pane).unwrap().sftp.list_error.is_empty());
    blocked(&mut app, 0.9);
    let retry = navigate(&mut app);
    let listing = |request| Event::Directory {
        pane,
        request,
        path: "/new".into(),
        entries: vec![],
    };
    app.ws.event(listing(expired));
    assert_eq!(app.ws.tab(pane).unwrap().sftp.pending, Some(retry));
    blocked(&mut app, 1.2);
    app.ws.event(listing(retry));
    assert!(
        matches!(compare(&mut app,1.5), Some(Command::CompareDirs {path, local:dir, ..}) if path == "/new" && dir == local.path())
    );
}

fn select_address() -> egui::Event {
    egui::Event::Key {
        key: Key::A,
        physical_key: Some(Key::A),
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::CTRL | egui::Modifiers::COMMAND,
    }
}

#[test]
fn address_enter_requires_a_fresh_plain_press_on_both_sides() {
    use egui::Modifiers as M;
    let tmp = tempfile::tempdir().unwrap();
    for local in [false, true] {
        let (mut app, ctx, _events, commands, pane) = comparison_fixture();
        let size = Vec2::new(1200., 1400.);
        let shot = frame_at(&mut app, &ctx, 0.2, vec![], size);
        let button = |text: &str| {
            let mut rows: Vec<_> = inspect(&shot)
                .0
                .into_iter()
                .filter_map(|(s, pos)| (s == text).then_some(pos))
                .collect();
            rows.sort_by(|a, b| a.y.total_cmp(&b.y));
            rows[usize::from(local)]
        };
        let field = button("↑").lerp(button("↻"), 0.5);
        let target = if local {
            tmp.path().to_string_lossy().into_owned()
        } else {
            "/target".into()
        };
        click_at_size(&mut app, &ctx, 0.3, field, size);
        frame_at(
            &mut app,
            &ctx,
            0.4,
            vec![select_address(), egui::Event::Text(target.clone())],
            size,
        );
        let enter = |modifiers, pressed| {
            vec![egui::Event::Key {
                key: Key::Enter,
                physical_key: Some(Key::Enter),
                modifiers,
                pressed,
                repeat: false,
            }]
        };
        let mut time = 0.5;
        for mods in [M::SHIFT, M::ALT, M::CTRL | M::COMMAND] {
            for keys in [enter(mods, true), enter(M::NONE, true)] {
                frame_at(&mut app, &ctx, time, keys, size);
                let remote = &app.ws.tab(pane).unwrap().sftp;
                if local {
                    assert_eq!(remote.local.address, target);
                    assert!(remote.local.folder.is_none(), "{mods:?}");
                } else {
                    assert_eq!(remote.address, target);
                    assert!(remote.pending.is_none(), "{mods:?}");
                }
                assert!(
                    commands
                        .try_iter()
                        .all(|c| matches!(c, Command::Resize { .. }))
                );
                // A single-line edit can surrender focus even on a rejected Enter.
                click_at_size(&mut app, &ctx, time + 0.1, field, size);
                time += 0.3;
            }
            frame_at(&mut app, &ctx, time, enter(M::NONE, false), size);
            time += 0.1;
        }
        frame_at(&mut app, &ctx, time, plain_key(Key::Enter), size);
        if local {
            assert_eq!(
                app.ws.tab(pane).unwrap().sftp.local.folder.as_deref(),
                Some(tmp.path())
            );
        } else {
            assert!(
                matches!(commands.try_recv(), Ok(Command::ListDir {pane: id, path, ..}) if id == pane && path == target)
            );
        }
        assert!(commands.try_recv().is_err());
    }
}

#[test]
fn editing_remote_address_blocks_drops_and_retires_late_listings() {
    for pending in [false, true] {
        let (mut app, ctx, _events, commands, pane) = comparison_fixture();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("payload.txt");
        std::fs::write(&file, b"sample").unwrap();
        let remote = &mut app.ws.tab_mut(pane).unwrap().sftp;
        assert!(
            remote
                .local
                .open(&dir.path().to_string_lossy(), Language::Ru)
        );
        remote.selection = Some((remote.path.clone(), None));
        remote.compare = Some(crate::state::CompareView {
            request: 42,
            path: remote.path.clone(),
            ..Default::default()
        });
        remote.sync_pending = Some(99);
        // The fixture stops consuming commands at the automatic ListDir.
        assert!(
            commands
                .try_iter()
                .all(|c| matches!(c, Command::Resize { .. }))
        );
        let late = if pending {
            app.ws.list(pane, "/late".into());
            let Command::ListDir { request, .. } = commands.try_recv().unwrap() else {
                panic!()
            };
            Some(request)
        } else {
            None
        };
        let size = Vec2::new(1200., 1400.);
        let shot = frame_at(&mut app, &ctx, 0.2, vec![], size);
        let field = label(&shot, "↑").lerp(label(&shot, "↻"), 0.5);
        click_at_size(&mut app, &ctx, 0.3, field, size);
        let _ = ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                time: Some(0.4),
                events: vec![select_address(), egui::Event::Text("/new".into())],
                dropped_files: vec![egui::DroppedFile {
                    path: Some(file),
                    ..Default::default()
                }],
                ..Default::default()
            },
            |ui| app.show(ui),
        );
        let remote = &app.ws.tab(pane).unwrap().sftp;
        assert_eq!(remote.address, "/new");
        assert!(
            commands
                .try_iter()
                .all(|c| matches!(c, Command::Resize { .. }))
        );
        assert!(!remote.listing_ready() && remote.pending.is_none() && remote.deadline.is_none());
        assert!(remote.selection.is_none() && remote.compare.is_none());
        assert_eq!(remote.sync_pending, Some(99));
        assert_eq!(remote.local.folder.as_deref(), Some(dir.path()));
        let listing = |request, path: &str| Event::Directory {
            pane,
            request,
            path: path.into(),
            entries: vec![],
        };
        if let Some(old) = late {
            app.ws.event(listing(old, "/late"));
            assert_eq!(app.ws.tab(pane).unwrap().sftp.address, "/new");
        }
        frame_at(&mut app, &ctx, 0.5, plain_key(Key::Enter), size);
        let Command::ListDir { request, path, .. } = commands.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(path, "/new");
        assert!(commands.try_recv().is_err());
        app.ws.event(listing(request, &path));
        let remote = &app.ws.tab(pane).unwrap().sftp;
        assert!(remote.listing_ready() && remote.path == path);
    }
}

#[test]
fn empty_remote_draft_survives_switching_panes() {
    let (mut app, ctx, _events, commands, pane) = comparison_fixture();
    let size = Vec2::new(1200., 1400.);
    let shot = frame_at(&mut app, &ctx, 0.2, vec![], size);
    let field = label(&shot, "↑").lerp(label(&shot, "↻"), 0.5);
    click_at_size(&mut app, &ctx, 0.3, field, size);
    let mut keys = vec![select_address()];
    keys.extend(plain_key(Key::Backspace));
    frame_at(&mut app, &ctx, 0.4, keys, size);
    assert!(app.ws.tab(pane).unwrap().sftp.address.is_empty());
    app.ws.set_active(None);
    app.sync_files();
    app.ws.focus(pane);
    app.sync_files();
    assert!(
        !commands
            .try_iter()
            .any(|c| matches!(c, Command::ListDir { .. }))
    );
    assert!(app.ws.tab(pane).unwrap().sftp.address.is_empty());
    let mut keys = vec![egui::Event::Text("/fresh".into())];
    keys.extend(plain_key(Key::Enter));
    frame_at(&mut app, &ctx, 0.5, keys, size);
    assert!(matches!(commands.try_recv(), Ok(Command::ListDir {path, ..}) if path == "/fresh"));
}

#[test]
fn editing_local_address_retires_targets_before_enter() {
    let (mut app, ctx, _events, commands, pane) = comparison_fixture();
    let root = tempfile::tempdir().unwrap();
    let child = root.path().join("child");
    std::fs::create_dir(&child).unwrap();
    std::fs::write(root.path().join("old.txt"), b"old").unwrap();
    std::fs::write(child.join("new.txt"), b"new").unwrap();
    let remote = &mut app.ws.tab_mut(pane).unwrap().sftp;
    assert!(
        remote
            .local
            .open(&root.path().to_string_lossy(), Language::Ru)
    );
    assert!(remote.local.select("old.txt"));
    remote.local.truncated = true;
    remote.local.skipped = 1;
    remote.compare = Some(crate::state::CompareView {
        request: 42,
        path: remote.path.clone(),
        local: remote.local.address.clone(),
        ..Default::default()
    });
    let size = Vec2::new(1200., 1400.);
    let shot = frame_at(&mut app, &ctx, 0.2, vec![], size);
    let bottom = |label: &str| {
        inspect(&shot)
            .0
            .into_iter()
            .filter(|(s, _)| s == label)
            .map(|(_, pos)| pos)
            .max_by(|a, b| a.y.total_cmp(&b.y))
            .unwrap()
    };
    let field = bottom("↑").lerp(bottom("↻"), 0.5);
    click_at_size(&mut app, &ctx, 0.3, field, size);
    let remote = &mut app.ws.tab_mut(pane).unwrap().sftp;
    assert!(remote.local.selected_file().is_some() && remote.sync_offer(42).is_some());
    remote.sync_pending = Some(99);
    let address = child.to_string_lossy().into_owned();
    let edited = frame_at(
        &mut app,
        &ctx,
        0.4,
        vec![select_address(), egui::Event::Text(address.clone())],
        size,
    );
    let remote = &app.ws.tab(pane).unwrap().sftp;
    let local = &remote.local;
    assert_eq!(local.address, address);
    assert!(local.folder.is_none() && local.entries.is_empty() && local.selected.is_none());
    assert!(local.error.is_empty() && !local.truncated && local.skipped == 0);
    assert!(local.selected_file().is_none() && local.save_target("other.txt").is_none());
    assert!(remote.compare.is_none());
    assert_eq!(remote.sync_pending, Some(99));
    assert!(has_text(&edited, "Синхронизация…"));
    frame_at(&mut app, &ctx, 0.5, plain_key(Key::Enter), size);
    let local = &app.ws.tab(pane).unwrap().sftp.local;
    assert_eq!(local.folder.as_ref(), Some(&child));
    assert_eq!(local.entries.len(), 1);
    assert_eq!(local.entries[0].name, "new.txt");
    assert!(
        commands
            .try_iter()
            .all(|c| matches!(c, Command::Resize { .. }))
    );
}

#[test]
fn local_navigation_invalidates_offers_and_ignores_late_comparisons() {
    use ptsr_model::compare::{Line, Verdict};
    let (mut app, ctx, _events, commands, pane) = comparison_fixture();
    let sandbox = tempfile::tempdir().unwrap();
    let root = sandbox.path().to_path_buf();
    let child = root.join("child");
    std::fs::create_dir(&child).unwrap();
    let remote = &mut app.ws.tab_mut(pane).unwrap().sftp;
    assert!(remote.local.open(&root.to_string_lossy(), Language::Ru));
    let size = Vec2::new(1200., 1400.);
    let press = |app: &mut PtsrApp, time: f64, name: &str| {
        let shot = frame_at(app, &ctx, time - 0.02, vec![], size);
        // Both toolbars use the same arrows. Choose the local one below.
        let pos = inspect(&shot)
            .0
            .into_iter()
            .filter(|(s, _)| s == name)
            .map(|(_, pos)| pos)
            .max_by(|a, b| a.y.total_cmp(&b.y))
            .expect("local control");
        click_at_size(app, &ctx, time, pos, size);
    };
    let compare = |app: &mut PtsrApp| {
        let local = app.ws.tab(pane).unwrap().sftp.local.folder.clone().unwrap();
        assert!(app.ws.compare_dirs(pane, local));
        let command = commands
            .try_iter()
            .find(|c| !matches!(c, Command::Resize { .. }));
        let Some(Command::CompareDirs {
            request,
            local,
            path,
            ..
        }) = command
        else {
            panic!("expected comparison");
        };
        let reply = Event::Compared {
            pane,
            request,
            path,
            local: local.to_string_lossy().into_owned(),
            lines: vec![Line {
                name: "sample".into(),
                verdict: Verdict::OnlyLocal,
                local_size: Some(1),
                remote_size: None,
            }],
            skipped: 0,
        };
        (request, reply)
    };
    let (old, result) = compare(&mut app);
    app.ws.event(result);
    press(&mut app, 0.3, "child");
    let remote = &app.ws.tab(pane).unwrap().sftp;
    assert_eq!(remote.local.selected.as_deref(), Some("child"));
    assert!(remote.compare.is_some());
    press(&mut app, 0.4, "child");
    assert_eq!(
        app.ws.tab(pane).unwrap().sftp.local.folder.as_ref(),
        Some(&child)
    );
    assert!(!app.ws.sync_local(pane, old, vec!["sample".into()]));
    for (time, action, invalid) in [(1., "↑", false), (2., "↻", false), (3., "↻", true)] {
        let (request, late) = compare(&mut app);
        if invalid {
            let remote = &mut app.ws.tab_mut(pane).unwrap().sftp;
            remote.local.address = "relative".into();
            remote.sync_pending = Some(99);
        }
        press(&mut app, time, action);
        app.ws.event(late);
        let remote = &app.ws.tab(pane).unwrap().sftp;
        assert!(remote.compare_pending.is_none() && remote.compare.is_none());
        assert_eq!(remote.local.folder.as_ref(), (!invalid).then_some(&root));
        assert!(!app.ws.sync_local(pane, request, vec!["sample".into()]));
    }
    assert_eq!(app.ws.tab(pane).unwrap().sftp.sync_pending, Some(99));
    let shot = frame_at(&mut app, &ctx, 3.1, vec![], size);
    assert!(has_text(&shot, "Синхронизация…"));
    assert!(!has_text(&shot, "Отправить локальные"));
    let remote = &mut app.ws.tab_mut(pane).unwrap().sftp;
    remote.sync_pending = None;
    assert!(remote.local.open(&root.to_string_lossy(), Language::Ru));
    let (fresh, result) = compare(&mut app);
    app.ws.event(result);
    press(&mut app, 4., "⇧ Отправить локальные…");
    let Some(Dialog::Sync {
        comparison,
        local,
        rows,
        ..
    }) = &app.dialog
    else {
        panic!("expected a fresh offer")
    };
    assert_eq!(*comparison, fresh);
    assert_eq!(local, &root);
    assert_eq!(rows, &[(String::from("sample"), true)]);
    assert!(
        !commands
            .try_iter()
            .any(|c| matches!(c, Command::SyncLocal { .. }))
    );
}

#[test]
fn sync_banner_follows_the_confirmed_target_not_the_current_listing() {
    use ptsr_model::compare::{Line, Verdict};
    let (mut app, ctx, _events, commands, pane) = comparison_fixture();
    let remote = &mut app.ws.tab_mut(pane).unwrap().sftp;
    let target = format!("/root/{}/\n\u{202e}отчёт", "я".repeat(300));
    remote.path = target.clone();
    remote.compare = Some(crate::state::CompareView {
        request: 42,
        path: target.clone(),
        local: "drafts".into(),
        lines: ["first", "second"]
            .map(|name| Line {
                name: name.into(),
                verdict: Verdict::OnlyLocal,
                local_size: Some(1),
                remote_size: None,
            })
            .into(),
        ..Default::default()
    });
    assert!(app.ws.sync_local(
        pane,
        42,
        vec!["first".into(), "first".into(), "second".into()]
    ));
    app.ws.list(pane, "/other".into());
    let mut sent = commands
        .try_iter()
        .filter(|cmd| !matches!(cmd, Command::Resize { .. }));
    assert!(
        matches!(sent.next(), Some(Command::SyncLocal {path,names,..}) if path == target && names.len()==2)
    );
    let Some(Command::ListDir { request, .. }) = sent.next() else {
        panic!("missing navigation")
    };
    app.ws.event(Event::Directory {
        pane,
        request,
        path: "/other".into(),
        entries: vec![],
    });
    let size = Vec2::new(1200., 1400.);
    for (time, lang, prefix) in [(0.4, Language::Ru, "Синхр."), (2.0, Language::En, "Sync")] {
        app.ws.snapshot.settings.language = lang;
        let shot = frame_at(&mut app, &ctx, time, vec![], size);
        let banner = format!("{prefix} 2 → …яяяя/��отчёт");
        assert!(has_text(&shot, &banner));
        let pos = label(&shot, &banner);
        frame_at(
            &mut app,
            &ctx,
            time + 0.1,
            vec![egui::Event::PointerMoved(pos)],
            size,
        );
        frame_at(&mut app, &ctx, time + 0.9, vec![], size);
        let tip = frame_at(&mut app, &ctx, time + 1.1, vec![], size);
        assert!(has_text(&tip, &format!("…{}/��отчёт", "я".repeat(248))));
    }
    let remote = &mut app.ws.tab_mut(pane).unwrap().sftp;
    assert_eq!(remote.path, "/other");
    assert_eq!(remote.sync_target.take(), Some((target, 2)));
    assert!(has_text(
        &frame_at(&mut app, &ctx, 3.4, vec![], size),
        "Synchronising…"
    ));
    assert!(!sent.any(|cmd| matches!(cmd, Command::SyncLocal { .. })));
}

#[test]
fn sync_dialog_rechecks_the_exact_offer_before_sending() {
    use ptsr_model::compare::{Line, Verdict};
    let (mut app, ctx, _events, commands, pane) = comparison_fixture();
    let view = crate::state::CompareView {
        request: 42,
        path: "/test".into(),
        local: "drafts".into(),
        lines: ["first", "second"]
            .map(|name| Line {
                name: name.into(),
                verdict: Verdict::OnlyLocal,
                local_size: Some(1),
                remote_size: None,
            })
            .into(),
        ..Default::default()
    };
    app.dialog = Some(Dialog::Sync {
        pane,
        comparison: view.request,
        path: view.path.clone(),
        local: view.local.clone().into(),
        rows: vec![("first".into(), true), ("second".into(), true)],
    });
    frame(&mut app, &ctx, 0.1, vec![]);
    let mut time = 0.4;
    for case in [
        "list", "error", "compare", "sync", "missing", "id", "path", "pane", "local",
    ] {
        let remote = &mut app.ws.tab_mut(pane).unwrap().sftp;
        remote.pending = (case == "list").then_some(43);
        remote.list_error = if case == "error" {
            "retry".into()
        } else {
            String::new()
        };
        remote.compare_pending = (case == "compare").then_some(44);
        remote.sync_pending = (case == "sync").then_some(45);
        remote.path = if case == "pane" {
            "/elsewhere".into()
        } else {
            view.path.clone()
        };
        let mut current = view.clone();
        match case {
            "id" => current.request += 1,
            "path" => current.path = "/other".into(),
            "local" => current.local = "other".into(),
            _ => {}
        }
        remote.compare = (case != "missing").then_some(current);
        app.ws.notice.clear();
        let shot = click_text(&mut app, &ctx, time, "Отправить 2");
        assert!(has_text(&shot, "Сравнение устарело"), "{case}");
        assert!(app.ws.notice.is_empty(), "controller was called: {case}");
        assert!(matches!(app.dialog, Some(Dialog::Sync { .. })));
        assert!(
            !commands
                .try_iter()
                .any(|c| matches!(c, Command::SyncLocal { .. }))
        );
        time += 0.3;
    }
    app.ws.snapshot.settings.language = Language::En;
    let shot = click_text(&mut app, &ctx, time, "first");
    assert!(has_text(&shot, "Comparison is stale"));
    app.ws.tab_mut(pane).unwrap().sftp.compare = Some(view);
    click_text(&mut app, &ctx, time + 0.4, "Send 1");
    assert!(app.dialog.is_none());
    let mut sent = commands
        .try_iter()
        .filter(|c| matches!(c, Command::SyncLocal { .. }));
    assert!(
        matches!(sent.next(), Some(Command::SyncLocal { pane: id, path, local, names, .. })
        if id == pane && path == "/test" && local == std::path::Path::new("drafts") && names == ["second"])
    );
    assert!(sent.next().is_none());
}

#[test]
fn sftp_incomplete_comparison_never_claims_no_conflicts() {
    use ptsr_model::compare::{Line, Verdict};
    let (mut app, ctx, _events, _commands, pane) = comparison_fixture();
    for (n, (verdict, skipped, incomplete)) in [
        (Verdict::Same, 0, false),
        (Verdict::Unverifiable, 0, true),
        (Verdict::Same, 1, true),
        (Verdict::SizeDiffers, 1, true),
    ]
    .into_iter()
    .enumerate()
    {
        let remote = &mut app.ws.tab_mut(pane).unwrap().sftp;
        remote.path = "/test".into();
        remote.compare = Some(crate::state::CompareView {
            path: remote.path.clone(),
            skipped,
            lines: vec![Line {
                name: "file".into(),
                verdict,
                local_size: Some(1),
                remote_size: Some(1),
            }],
            only_conflicts: true,
            ..Default::default()
        });
        let shot = frame_at(
            &mut app,
            &ctx,
            n as f64 + 0.1,
            vec![],
            Vec2::new(1200., 1400.),
        );
        assert!(has_text(&shot, "Только конфликты"));
        assert_eq!(has_text(&shot, "Конфликтов нет"), !incomplete, "{n}");
        assert_eq!(has_text(&shot, "Сравнение неполное"), incomplete, "{n}");
        assert!(!has_text(&shot, "Отправить локальные"));
        app.ws.snapshot.settings.language = Language::En;
        let en = frame_at(
            &mut app,
            &ctx,
            n as f64 + 0.2,
            vec![],
            Vec2::new(1200., 1400.),
        );
        assert_eq!(has_text(&en, "Incomplete comparison"), incomplete);
        assert_eq!(has_text(&en, "No conflicts."), !incomplete);
        app.ws.snapshot.settings.language = Language::Ru;
    }
}

#[test]
fn listing_enter_only_opens_a_fresh_unmodified_row() {
    use egui::Modifiers;
    for is_dir in [false, true] {
        let (mut app, ctx, _events, commands, pane) = comparison_fixture();
        app.ws.tab_mut(pane).unwrap().sftp.entries = vec![Entry {
            name: "note".into(),
            is_dir,
            size: Some(5),
            mode: None,
        }];
        let listing = frame(&mut app, &ctx, 0.1, vec![]);
        let text = if is_dir { "▱ note" } else { "note  ·  5 B" };
        click_at(&mut app, &ctx, 0.2, label(&listing, text));
        let opens = || {
            commands
                .try_iter()
                .filter_map(|cmd| match cmd {
                    Command::ListDir { pane, path, .. } => Some((true, pane, path)),
                    Command::OpenText { pane, path, .. } => Some((false, pane, path)),
                    Command::Resize { .. } => None,
                    _ => panic!("unexpected command in listing"),
                })
                .collect::<Vec<_>>()
        };
        assert!(opens().is_empty());
        let mut time = 0.3;
        let mut enter = |modifiers, pressed| {
            time += 0.05;
            frame(
                &mut app,
                &ctx,
                time,
                vec![egui::Event::Key {
                    key: Key::Enter,
                    physical_key: Some(Key::Enter),
                    modifiers,
                    pressed,
                    repeat: false,
                }],
            );
        };
        for mods in [
            Modifiers::CTRL | Modifiers::COMMAND,
            Modifiers::ALT,
            Modifiers::SHIFT,
        ] {
            enter(mods, true);
            assert!(opens().is_empty(), "{mods:?}");
            // Release the modifier while still holding Enter: this is a repeat.
            enter(Modifiers::NONE, true);
            assert!(opens().is_empty(), "held Enter");
            enter(Modifiers::NONE, false);
            assert!(opens().is_empty());
        }
        enter(Modifiers::NONE, true);
        assert_eq!(opens(), [(is_dir, pane, "/test/note".into())]);
    }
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
                mode: None,
            },
            Entry {
                name: "notes.txt".into(),
                is_dir: false,
                size: Some(5),
                mode: None,
            },
        ],
    });
    app.files = true;
    let listing = frame(&mut app, &ctx, 0.1, vec![]);
    click_at(&mut app, &ctx, 0.2, label(&listing, "notes.txt  ·  5 B"));
    let selection = |app: &PtsrApp| app.ws.tab(pane).unwrap().sftp.selection.clone();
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
            mode: None,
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
    let text = "ptsr-forward;1\nrule-a local a 1 2201 2201 127.0.0.1\nrule-b local b 1 2202 2202 127.0.0.1\nrule-c socks c 1 1080 0\n";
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
    let rule = ptsr_model::ForwardRule::new(
        "fwd-1",
        ptsr_model::ForwardKind::Local,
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
        ptsr_model::ForwardRule::new(
            "fwd-2",
            ptsr_model::ForwardKind::Socks,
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

#[test]
fn pulling_a_remote_file_to_the_local_pane_proposes_a_download_and_asks_first() {
    pull_to_local("notes.txt", true, |_, _| {});
}

#[test]
fn pulling_a_remote_file_rechecks_the_destination_on_release() {
    // Valid on the remote side, but not a safe local leaf.
    pull_to_local("notes:txt", false, |_, _| {});
    pull_to_local("notes.txt", false, |sftp, _| {
        std::fs::create_dir(sftp.local.folder.as_ref().unwrap().join("notes.txt")).unwrap();
    });
}

#[test]
fn pulling_a_remote_file_requires_the_local_folder_at_release() {
    for replace in [false, true] {
        pull_to_local("notes.txt", false, |sftp, _| {
            let folder = sftp.local.folder.as_ref().unwrap();
            std::fs::remove_dir(folder).unwrap();
            if replace {
                std::fs::write(folder, b"not a folder").unwrap();
            }
        });
    }
}

#[test]
fn pulling_a_remote_file_rejects_a_stale_listing() {
    pull_to_local("notes.txt", false, |sftp, _| sftp.pending = Some(88));
    pull_to_local("notes.txt", false, |sftp, _| sftp.path = "/other".into());
    pull_to_local("notes.txt", false, |sftp, _| sftp.entries.clear());
    pull_to_local("notes.txt", false, |sftp, _| {
        sftp.local.folder = Some(sftp.local.folder.as_ref().unwrap().join("other"));
    });
}

#[test]
fn pulling_a_remote_file_rejects_another_panes_identical_row() {
    pull_to_local("notes.txt", false, |_, ctx| {
        let mut drag = egui::DragAndDrop::take_payload::<sidebar::DragNode>(ctx).unwrap();
        let sidebar::DragNode::RemoteFile { pane, .. } = std::sync::Arc::make_mut(&mut drag) else {
            panic!("expected a remote file");
        };
        *pane += 1;
        egui::DragAndDrop::set_payload(ctx, (*drag).clone());
    });
}

fn pull_to_local(
    leaf: &str,
    accept: bool,
    before_release: impl FnOnce(&mut crate::state::Sftp, &egui::Context),
) {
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
                mode: None,
            },
            Entry {
                name: leaf.into(),
                is_dir: false,
                size: Some(5),
                mode: None,
            },
        ],
    });
    let folder = std::env::temp_dir().join(format!(
        "ptsr-drag-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir(&folder).unwrap();
    let sftp = &mut app.ws.tab_mut(pane).unwrap().sftp;
    sftp.local.folder = Some(folder.clone());
    sftp.selection = Some(("/srv/logs".into(), None));
    app.files = true;
    let mut time = 0.1;
    let mut step = |app: &mut PtsrApp, events| {
        time += 0.05;
        frame(app, &ctx, time, events)
    };
    let press = |pos: Pos2, pressed: bool| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    };
    let pic = step(&mut app, vec![]);
    // Baseline: whatever the pane asked for up to here (listing, local folder)
    // is not part of the gesture under test.
    while commands.try_recv().is_ok() {}
    let zone = label(&pic, "Локальная папка");
    let drop_at = Pos2::new(zone.x + 30., zone.y + 20.);
    let file = label(&pic, &format!("{leaf}  ·  5 B"));
    step(&mut app, vec![egui::Event::PointerMoved(file)]);
    step(&mut app, vec![press(file, true)]);
    step(
        &mut app,
        vec![egui::Event::PointerMoved(Pos2::new(
            file.x + 8.,
            file.y + 8.,
        ))],
    );
    step(&mut app, vec![egui::Event::PointerMoved(drop_at)]);
    step(&mut app, vec![]);
    assert!(
        app.dialog.is_none(),
        "a drag in flight must not open the transfer dialog"
    );
    assert!(
        matches!(egui::DragAndDrop::payload::<sidebar::DragNode>(&ctx).as_deref(),
        Some(sidebar::DragNode::RemoteFile { pane: source, name, .. }) if *source == pane && name == leaf)
    );
    before_release(&mut app.ws.tab_mut(pane).unwrap().sftp, &ctx);
    step(&mut app, vec![press(drop_at, false)]);
    assert!(commands.try_recv().is_err(), "release must not transfer");
    if !accept {
        assert!(app.dialog.is_none(), "unexpected proposal for {leaf}");
        if folder.is_file() {
            assert_eq!(std::fs::read(&folder).unwrap(), b"not a folder");
            std::fs::remove_file(folder).unwrap();
        } else if folder.try_exists().unwrap() {
            std::fs::remove_dir_all(folder).unwrap();
        }
        return;
    }
    let target = folder.join(leaf);
    match &app.dialog {
        Some(Dialog::Transfer {
            pane: at,
            dir,
            name,
            local,
        }) => {
            assert_eq!(*at, pane);
            assert_eq!(dir, "/srv");
            assert_eq!(name.as_deref(), Some(leaf));
            assert_eq!(local.path().as_ref(), Some(&target));
        }
        _ => panic!("expected the transfer dialog"),
    }
    step(&mut app, vec![]);
    let modal = step(&mut app, vec![]);
    assert!(commands.try_recv().is_err());
    step(&mut app, click(label(&modal, "Передать")));
    assert!(
        matches!(commands.try_recv(), Ok(Command::Download { pane: at, dir, name, local })
        if at == pane && dir == "/srv" && name == leaf && local == target)
    );
    assert!(commands.try_recv().is_err());
    assert!(!target.exists());
    std::fs::remove_dir(folder).unwrap();

    // A folder row has no recursive download, so it stays undraggable.
    app.dialog = None;
    while commands.try_recv().is_ok() {}
    let fresh = step(&mut app, vec![]);
    let dir_row = label(&fresh, "▱ logs");
    step(&mut app, vec![egui::Event::PointerMoved(dir_row)]);
    step(&mut app, vec![press(dir_row, true)]);
    step(
        &mut app,
        vec![egui::Event::PointerMoved(Pos2::new(
            dir_row.x + 8.,
            dir_row.y + 8.,
        ))],
    );
    step(&mut app, vec![egui::Event::PointerMoved(drop_at)]);
    step(&mut app, vec![press(drop_at, false)]);
    assert!(
        app.dialog.is_none(),
        "a folder row must not start a download"
    );
    assert!(commands.try_recv().is_err());
}

#[test]
fn a_taken_download_destination_is_refused_before_any_command_and_a_fresh_name_is_not() {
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
        entries: vec![Entry {
            name: "notes.txt".into(),
            is_dir: false,
            size: Some(5),
            mode: None,
        }],
    });
    app.files = true;
    let dir = std::env::temp_dir().join(format!(
        "ptsr-download-dialog-{}-{}",
        std::process::id(),
        line!()
    ));
    std::fs::create_dir_all(&dir).expect("scratch folder");
    let taken = dir.join("Notes.txt");
    std::fs::write(&taken, b"an older document").expect("existing document");

    // A name that is already taken: the dialog explains the refusal and the
    // confirm button stays dead, so no command and no byte leaves the window.
    app.dialog = Some(Dialog::Transfer {
        pane,
        dir: "/srv".into(),
        name: Some("notes.txt".into()),
        local: crate::picker::Selection::chosen(taken.clone()),
    });
    frame(&mut app, &ctx, 0.2, vec![]);
    let pic = frame(&mut app, &ctx, 0.25, vec![]);
    let rendered: Vec<String> = inspect(&pic).0.into_iter().map(|(s, _)| s).collect();
    assert!(
        has_text(&pic, "уже есть") || has_text(&pic, "already taken"),
        "a taken destination is explained: dialog={} offline={} {:?}",
        app.dialog.is_some(),
        app.ws.offline,
        rendered
    );
    let confirm = label(&pic, "Передать");
    while commands.try_recv().is_ok() {}
    frame(&mut app, &ctx, 0.3, click(confirm));
    while let Ok(command) = commands.try_recv() {
        assert!(
            !matches!(command, Command::Download { .. }),
            "a taken destination sent {command:?}"
        );
    }
    assert_eq!(
        std::fs::read(&taken).expect("document intact"),
        b"an older document",
        "the existing document is never replaced"
    );

    // A typed directory suffix must not become a fresh filename after
    // normalisation, even when the path does not exist yet.
    let fresh = dir.join("fresh.txt");
    let invalid = format!("{}/.", fresh.display());
    app.dialog = Some(Dialog::Transfer {
        pane,
        dir: "/srv".into(),
        name: Some("notes.txt".into()),
        local: crate::picker::Selection::suggest(std::path::Path::new(&invalid)),
    });
    frame(&mut app, &ctx, 0.32, vec![]);
    let pic = frame(&mut app, &ctx, 0.34, vec![]);
    frame(&mut app, &ctx, 0.36, click(label(&pic, "Передать")));
    assert!(
        commands
            .try_iter()
            .all(|c| !matches!(c, Command::Download { .. }))
    );
    assert!(matches!(app.dialog, Some(Dialog::Transfer { .. })));

    #[cfg(any(unix, windows))]
    {
        let linked = crate::state::linked_test_folder(&dir);
        std::fs::write(dir.join("other/report.txt"), b"other").unwrap();
        for (i, name, file) in [
            (0, Some("notes.txt"), "fresh.txt"),
            (1, Some("notes.txt"), "report.txt"),
            (2, None, "report.txt"),
        ] {
            app.dialog = Some(Dialog::Transfer {
                pane,
                dir: "/srv".into(),
                name: name.map(str::to_owned),
                local: crate::picker::Selection::chosen(linked.join(file)),
            });
            let time = 0.37 + f64::from(i) * 0.01;
            frame(&mut app, &ctx, time, vec![]);
            let pic = frame(&mut app, &ctx, time + 0.002, vec![]);
            frame(&mut app, &ctx, time + 0.005, click(label(&pic, "Передать")));
            assert!(
                commands
                    .try_iter()
                    .all(|c| !matches!(c, Command::Download { .. } | Command::Upload { .. })),
                "{i}"
            );
            assert!(matches!(app.dialog, Some(Dialog::Transfer { .. })));
            assert!(has_text(&pic, "обычную папку") || has_text(&pic, "regular folder"));
        }
        assert_eq!(
            std::fs::read(dir.join("other/report.txt")).unwrap(),
            b"other"
        );
    }

    // The same dialog with a fresh name still offers the transfer, and only the
    // click sends it; the dialog itself creates nothing.
    app.dialog = Some(Dialog::Transfer {
        pane,
        dir: "/srv".into(),
        name: Some("notes.txt".into()),
        local: crate::picker::Selection::suggest(&fresh),
    });
    let pic = frame(&mut app, &ctx, 0.4, vec![]);
    assert!(
        !has_text(&pic, "уже есть") && !has_text(&pic, "already taken"),
        "a fresh name is not refused"
    );
    let confirm = label(&pic, "Передать");
    while commands.try_recv().is_ok() {}
    frame(&mut app, &ctx, 0.5, click(confirm));
    let mut sent = None;
    while let Ok(command) = commands.try_recv() {
        if let Command::Download { local, .. } = command {
            sent = Some(local);
        }
    }
    assert_eq!(
        sent,
        Some(fresh.clone()),
        "a fresh destination is sent only after the click"
    );
    assert!(!fresh.exists(), "the dialog itself writes no file");
    let _ = std::fs::remove_dir_all(&dir);
}
