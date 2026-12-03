use super::tests::{fixture, frame, frame_at};
use super::*;
use egui::{Event as Input, FullOutput, PointerButton, Pos2, Shape};

fn grip(pic: &FullOutput) -> Pos2 {
    pic.shapes
        .iter()
        .find_map(|s| match &s.shape {
            Shape::Circle(c) if c.radius == 1.5 => Some(c.center),
            _ => None,
        })
        .expect("painted divider grip")
}
fn button(pos: Pos2, pressed: bool) -> Input {
    Input::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    }
}

#[test]
fn drag_sftp_both_ways_resizes_the_same_ssh_terminal_and_only_saves_on_release() {
    let (mut app, tx, rx) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    app.pick_profile("ssh-1", true);
    let pane = app.ws.active.unwrap();
    tx.send(Event::State {
        pane,
        stage: Stage::Connected,
        message: String::new(),
    })
    .unwrap();
    let mut scene = frame(&mut app, &ctx, 0.2, vec![]);
    assert!(app.files);
    rx.try_iter().for_each(drop);
    let mut time = 0.3;
    for dx in [180.0, -215.0] {
        let initial = app.ws.snapshot.settings.clone();
        let cols_before = app.ws.geometry.0;
        let start = grip(&scene);
        let end = start + egui::vec2(dx, 0.0);
        for events in [
            vec![Input::PointerMoved(start)],
            vec![button(start, true)],
            vec![Input::PointerMoved(end)],
        ] {
            scene = frame(&mut app, &ctx, time, events);
            time += 0.1;
        }
        assert!((grip(&scene).x - end.x).abs() < 1.0);
        assert_eq!(app.ws.snapshot.settings, initial);
        let cmds = rx.try_iter().collect::<Vec<_>>();
        let cols = app.ws.geometry.0;
        assert!(if dx > 0.0 {
            cols < cols_before
        } else {
            cols > cols_before
        });
        assert!(
            cmds.iter()
                .any(|c| matches!(c,Command::Resize{pane:id,cols:n,..} if *id==pane && *n==cols))
        );
        assert!(
            cmds.iter()
                .all(|c| matches!(c,Command::Resize{pane:id,..} if *id==pane))
        );
        scene = frame(&mut app, &ctx, time, vec![button(end, false)]);
        time += 0.1;
        let mut expected = initial.clone();
        expected.sidebar_width = (f32::from(initial.sidebar_width) + dx) as u16;
        assert_eq!(app.ws.snapshot.settings, expected);
        assert!(matches!(rx.try_recv(),Ok(Command::SaveSettings(ref s)) if s==&expected));
        assert!(rx.try_recv().is_err());
        assert_eq!(app.ws.active, Some(pane));
    }
}

#[test]
fn narrow_window_clamps_layout_without_overwriting_saved_width() {
    let (mut app, _tx, rx) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    app.ws.snapshot.settings.sidebar_width = 700;
    let wide = frame(&mut app, &ctx, 0.1, vec![]);
    let narrow = frame_at(&mut app, &ctx, 0.2, vec![], Vec2::new(645., 450.));
    assert!(grip(&wide).x - grip(&narrow).x > 250.);
    let back = frame(&mut app, &ctx, 0.3, vec![]);
    assert_eq!(grip(&wide).x, grip(&back).x);
    assert_eq!(app.ws.snapshot.settings.sidebar_width, 700);
    assert!(rx.try_recv().is_err());
}

#[test]
fn raised_controls_reverse_bevel_on_press_without_changing_hit_box() {
    for theme in [Theme::Light, Theme::Dark, Theme::BlackGreen] {
        let ctx = egui::Context::default();
        let p = theme.palette();
        let draw = |events: Vec<Input>| {
            let mut rect = egui::Rect::NOTHING;
            let out = ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    ui.set_style(visual(theme, p));
                    rect = ui.add(raised("SFTP")).rect;
                },
            );
            let lines: Vec<_> = out
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    Shape::LineSegment { points, stroke }
                        if points[0].y == points[1].y && rect.contains(points[0]) =>
                    {
                        Some(stroke.color)
                    }
                    _ => None,
                })
                .collect();
            (rect, lines)
        };
        let (r, normal) = draw(vec![]);
        let pos = r.center();
        draw(vec![Input::PointerMoved(pos)]);
        let (down, pressed) = draw(vec![button(pos, true)]);
        assert_eq!(r, down);
        assert_eq!(normal.len(), 2);
        assert_ne!(normal[0], normal[1]);
        assert_eq!(pressed, [normal[1], normal[0]]);
    }
}
