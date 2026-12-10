use super::tests::{fixture, frame, inspect, label};
use super::*;
use egui::{Event as Input, FullOutput, PointerButton, Pos2, Rect, Shape};
fn text_pos(pic: &FullOutput, word: &str) -> (Pos2, Rect) {
    pic.shapes
        .iter()
        .find_map(|s| match &s.shape {
            Shape::Text(t) if t.galley.job.text == word => Some((t.pos, s.clip_rect)),
            _ => None,
        })
        .unwrap_or_else(|| panic!("missing {word}"))
}
fn button(pos: Pos2, pressed: bool) -> Input {
    Input::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    }
}
fn ghost(pic: &FullOutput) -> Option<(String, Pos2)> {
    inspect(pic)
        .0
        .into_iter()
        .find(|(t, _)| t.starts_with("QA target\n"))
}
#[test]
fn drag_long_tree_scrolls_both_edges_previews_exact_destination_and_only_moves_once() {
    let (mut app, _tx, rx) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    app.ws.snapshot.folders = (0..60).map(|i| format!("Dir{i:02}")).collect();
    app.ws.snapshot.profiles[0].folder = "Dir00".into();
    let mut time = 0.1;
    let mut step = |app: &mut PorticoApp, events| {
        time += 0.025;
        frame(app, &ctx, time, events)
    };
    let mut pic = step(&mut app, vec![]);
    for _ in 0..3 {
        pic = step(&mut app, vec![]);
    }
    let start = label(&pic, "QA target");
    let (name, clip) = text_pos(&pic, "▱ Dir00");
    assert!(
        (name.x - text_pos(&pic, "Сессии пользователя").0.x).abs() < 28.,
        "not left aligned: {name:?} {clip:?}"
    );
    let y_top = name.y;
    step(&mut app, vec![Input::PointerMoved(start)]);
    step(&mut app, vec![button(start, true)]);
    let p = egui::pos2(start.x + 10., start.y + 25.);
    step(&mut app, vec![Input::PointerMoved(p)]);
    let bottom = egui::pos2(start.x, clip.bottom() - 8.);
    pic = step(&mut app, vec![Input::PointerMoved(bottom)]);
    assert!(ghost(&pic).is_some(), "missing source preview");
    for _ in 0..100 {
        pic = step(&mut app, vec![]);
    }
    assert!(
        ghost(&pic).unwrap().0.contains("Dir59"),
        "bottom: {:?} {clip:?}",
        ghost(&pic)
    );
    let top = egui::pos2(start.x, clip.top() + 6.);
    step(&mut app, vec![Input::PointerMoved(top)]);
    for _ in 0..100 {
        pic = step(&mut app, vec![]);
    }
    assert!((text_pos(&pic, "▱ Dir00").0.y - y_top).abs() < 0.1);
    let target = "Dir04";
    let over = egui::pos2(clip.right() - 26., label(&pic, "▱ Dir04").y);
    let shown = step(&mut app, vec![Input::PointerMoved(over)]);
    let (caption, at) = ghost(&shown).unwrap();
    assert_eq!(caption, format!("QA target\n→ {target}"));
    assert!(at.x > over.x);
    assert!(shown.shapes.iter().any(|s|matches!(&s.shape,Shape::Rect(r) if r.rect.contains(over) && r.rect.width()>clip.width()*0.8 && r.stroke.width==1.5)),"no full-row indicator");
    assert!(rx.try_recv().is_err());
    let done = step(&mut app, vec![button(over, false)]);
    assert!(ghost(&done).is_none());
    assert!(
        matches!(rx.try_recv(),Ok(Command::MoveProfile{id,folder}) if id=="ssh-1" && folder==target)
    );
    assert!(rx.try_recv().is_err());
    assert!(app.ws.tabs.is_empty());
}
#[test]
fn filter_matches_mixed_case_protocol_without_text_coincidence() {
    let (mut app, _tx, _rx) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    let proto = app.ws.snapshot.profiles[0].clone();
    app.ws.snapshot.profiles.clear();
    for (i, p) in [Protocol::Ssh, Protocol::Rdp, Protocol::Telnet]
        .into_iter()
        .enumerate()
    {
        let mut row = proto.clone();
        row.id = format!("p{i}");
        row.name = format!("Row {i}");
        row.folder = "Test".into();
        row.protocol = p;
        app.ws.snapshot.profiles.push(row);
    }
    for (i, q) in ["sSh", "RdP", "TELNET"].iter().enumerate() {
        app.query = q.to_string();
        let shot = frame(&mut app, &ctx, i as f64 + 1., vec![]);
        let seen: Vec<_> = inspect(&shot)
            .0
            .into_iter()
            .map(|(s, _)| s)
            .filter(|s| matches!(s.as_str(), "Row 0" | "Row 1" | "Row 2"))
            .collect();
        assert_eq!(seen, vec![format!("Row {i}")]);
    }
}
#[test]
fn tree_drop_outside_or_on_source_or_escape_does_not_move_to_root() {
    for mode in ["outside", "same", "escape", "root"] {
        let (mut app, _tx, rx) = fixture();
        let ctx = egui::Context::default();
        let p = frame(&mut app, &ctx, 0., vec![]);
        let from = label(&p, "QA target");
        let parent = label(&p, "▱ Unix");
        let root = label(&p, "Сессии пользователя");
        frame(&mut app, &ctx, 0.1, vec![Input::PointerMoved(from)]);
        frame(&mut app, &ctx, 0.2, vec![button(from, true)]);
        let pos = match mode {
            "outside" => egui::pos2(800., 355.),
            "same" => parent,
            _ => root,
        };
        let mid = frame(&mut app, &ctx, 0.3, vec![Input::PointerMoved(pos)]);
        assert!(ghost(&mid).is_some());
        if mode == "escape" {
            frame(
                &mut app,
                &ctx,
                0.4,
                vec![Input::Key {
                    key: Key::Escape,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Default::default(),
                }],
            );
        }
        frame(&mut app, &ctx, 0.5, vec![button(pos, false)]);
        if mode == "root" {
            assert!(
                matches!(rx.try_recv(),Ok(Command::MoveProfile{folder,..}) if folder.is_empty())
            );
        }
        assert!(rx.try_recv().is_err(), "{mode}");
    }
}
