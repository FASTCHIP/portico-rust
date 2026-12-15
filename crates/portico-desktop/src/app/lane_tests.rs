//! Cache-invalidation and virtualized-row bounds. Row counts stay identical across
//! snapshots, so only the epoch can expose a stale index.
use super::tests::{fixture, frame, inspect};
use super::visible::rows;
use super::*;
use eframe::egui::{Pos2 as EPos2, RawInput, Rect, Vec2 as EVec2};

fn tree_text(app: &mut PorticoApp, ctx: &egui::Context, time: f64) -> Vec<String> {
    let out = frame(app, ctx, time, vec![]);
    inspect(&out).0.into_iter().map(|(t, _)| t).collect()
}

fn snapshot_in(app: &PorticoApp, folder: &str, names: &[&str]) -> portico_model::Snapshot {
    let template = app.ws.snapshot.profiles[0].clone();
    let mut snapshot = app.ws.snapshot.clone();
    snapshot.folders.clear();
    snapshot.profiles = names
        .iter()
        .enumerate()
        .map(|(i, name)| ProfileMeta {
            id: format!("p{i}"),
            name: (*name).into(),
            folder: folder.into(),
            ..template.clone()
        })
        .collect();
    snapshot
}

#[test]
fn dynamic_groups_menu_keeps_search_private() {
    use super::tests::{click_at, label};
    let (mut app, _tx, rx) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    app.query = "unrelated text".into();
    let before = frame(&mut app, &ctx, 0.1, vec![]);
    click_at(&mut app, &ctx, 0.2, label(&before, "Группы"));
    let menu = frame(&mut app, &ctx, 0.6, vec![]);
    click_at(&mut app, &ctx, 0.7, label(&menu, "Создать группу"));
    let form = tree_text(&mut app, &ctx, 1.1);
    assert!(form.iter().any(|s| s == "Метка"));
    assert_eq!(form.iter().filter(|s| *s == "unrelated text").count(), 1);
    assert_eq!(app.query, "unrelated text");
    assert!(rx.try_recv().is_err());
}

#[test]
fn favorites_filter_is_independent_of_text_and_does_not_connect() {
    use super::tests::{click_at, label};
    let (mut app, tx, rx) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    let book = snapshot_in(&app, "Ops", &["North", "South"]);
    tx.send(Event::Snapshot(book)).unwrap();
    app.query = "north".into();
    let before = frame(&mut app, &ctx, 0.1, vec![]);
    click_at(&mut app, &ctx, 0.2, label(&before, "Избранное"));
    let empty = frame(&mut app, &ctx, 0.6, vec![]);
    assert!(
        inspect(&empty)
            .0
            .iter()
            .any(|(s, _)| s == "Нет подходящих сессий")
    );
    assert_eq!(app.query, "north");
    click_at(&mut app, &ctx, 0.8, label(&empty, "Избранное"));
    let restored = tree_text(&mut app, &ctx, 1.2);
    assert!(restored.iter().any(|s| s == "North"));
    assert!(!restored.iter().any(|s| s == "South"));
    assert!(rx.try_recv().is_err());
}

#[test]
fn tree_rebuilds_folder_rows_when_counts_are_unchanged() {
    let (mut app, tx, _rx) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);

    tx.send(Event::Snapshot(snapshot_in(&app, "Old", &["Alpha One"])))
        .unwrap();
    let first = tree_text(&mut app, &ctx, 0.1);
    assert!(first.iter().any(|t| t.contains("Old")), "{first:?}");
    assert!(first.iter().any(|t| t == "Alpha One"), "{first:?}");

    // Same folder count, same profile count: only the epoch may invalidate the index.
    tx.send(Event::Snapshot(snapshot_in(&app, "New", &["Beta One"])))
        .unwrap();
    let second = tree_text(&mut app, &ctx, 0.2);
    assert!(second.iter().any(|t| t.contains("New")), "{second:?}");
    assert!(
        !second.iter().any(|t| t.contains("Old")),
        "stale folder row: {second:?}"
    );
    assert!(second.iter().any(|t| t == "Beta One"), "{second:?}");
    assert!(
        !second.iter().any(|t| t == "Alpha One"),
        "stale session row: {second:?}"
    );
}

#[test]
fn ten_thousand_sessions_keep_filter_and_tree_navigation_bounded() {
    use super::tests::{click_at, label};
    use super::visible::BUILT;

    let (mut app, tx, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    let template = app.ws.snapshot.profiles[0].clone();
    let mut snapshot = app.ws.snapshot.clone();
    snapshot.profiles = (0..10_000)
        .map(|i| ProfileMeta {
            name: format!("Node {i:04}"),
            id: format!("p{i}"),
            folder: String::new(),
            ..template.clone()
        })
        .collect();
    tx.send(Event::Snapshot(snapshot)).unwrap();
    frame(&mut app, &ctx, 0.1, vec![]);
    let filter = egui::Id::new("session-filter");
    ctx.memory_mut(|m| m.request_focus(filter));
    frame(&mut app, &ctx, 0.2, vec![egui::Event::Text("Node".into())]);
    assert_eq!(app.query, "Node");
    let mut peak = 0;
    let mut press = |app: &mut PorticoApp, time, key| {
        let event = |pressed| egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        BUILT.set(0);
        let start = std::time::Instant::now();
        frame(app, &ctx, time, vec![event(true)]);
        let elapsed = start.elapsed();
        let built = BUILT.get();
        println!(
            "{time} {key:?} rows={built} selected={:?} {elapsed:?}",
            app.ws.selected
        );
        assert!(built > 0);
        peak = peak.max(built);
        frame(app, &ctx, time + 0.01, vec![event(false)]);
        frame(app, &ctx, time + 0.02, vec![])
    };
    press(&mut app, 0.3, Key::Home);
    frame(&mut app, &ctx, 0.35, vec![egui::Event::Text(" ".into())]);
    assert_eq!(app.query, " Node");
    let top = press(&mut app, 0.4, Key::End);
    assert!(ctx.memory(|m| m.has_focus(filter)));
    assert!(app.ws.selected.is_none());
    click_at(&mut app, &ctx, 0.5, label(&top, "Node 0000"));
    assert_eq!(app.ws.selected.as_deref(), Some("p0"));
    let tail = press(&mut app, 0.6, Key::End);
    assert_eq!(app.ws.selected.as_deref(), Some("p9999"));
    let bottom = label(&tail, "Node 9999");
    assert!((0.0..720.0).contains(&bottom.y));
    let prev = press(&mut app, 0.7, Key::ArrowUp);
    assert_eq!(app.ws.selected.as_deref(), Some("p9998"));
    assert!(label(&prev, "Node 9998").y < bottom.y);
    let head = press(&mut app, 0.8, Key::Home);
    assert_eq!(app.ws.selected.as_deref(), Some("p0"));
    assert_eq!(label(&head, "Node 0000").y, label(&top, "Node 0000").y);
    press(&mut app, 0.9, Key::ArrowDown);
    assert_eq!(app.ws.selected.as_deref(), Some("p1"));
    assert!(app.ws.tabs.is_empty() && commands.try_recv().is_err());
    assert!(peak < 150, "tree and Home built {peak} rows in one frame");
}

fn rows_frame(height: f32, len: usize, keep: Option<usize>) -> (Vec<usize>, f32) {
    let ctx = egui::Context::default();
    let mut drawn = Vec::new();
    let mut bottom = 0.0f32;
    let _ = ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(EPos2::ZERO, EVec2::new(400.0, height))),
            ..Default::default()
        },
        |ui| {
            rows(ui, len, keep, |ui, i| {
                drawn.push(i);
                ui.add(Button::new(format!("row {i}")).min_size(EVec2::new(380.0, 20.0)));
            });
            bottom = ui.min_rect().bottom();
        },
    );
    (drawn, bottom)
}

#[test]
fn rows_skip_offscreen_rows_but_reserve_their_height() {
    let (short, short_bottom) = rows_frame(400.0, 2, None);
    assert_eq!(short, vec![0, 1]);
    let step = short_bottom / 2.0;
    assert!(step > 10.0 && step.is_finite(), "step {step}");

    let (drawn, bottom) = rows_frame(400.0, 200, None);
    assert_eq!(drawn.first(), Some(&0), "first row is always drawn");
    assert!(
        drawn.len() < 60,
        "expected a virtualized window, drew {} rows",
        drawn.len()
    );
    let expected = step * 200.0;
    assert!(
        (bottom - expected).abs() <= expected * 0.1,
        "reserved {bottom} is not within 10% of {expected} for skipped rows"
    );
}

#[test]
fn rows_keep_only_the_selected_offscreen_row() {
    let (drawn, bottom) = rows_frame(400.0, 200, Some(150));
    assert!(drawn.contains(&150), "kept row missing: {drawn:?}");
    assert!(
        drawn.len() < 60,
        "keep must not disable virtualization: {}",
        drawn.len()
    );
    let (plain, plain_bottom) = rows_frame(400.0, 200, None);
    assert!(
        (bottom - plain_bottom).abs() < 1.0,
        "keep changed reserved height {bottom} vs {plain_bottom}"
    );
    assert!(plain.len() + 1 >= drawn.len());
}

#[test]
fn rows_below_the_threshold_are_all_drawn_and_an_empty_list_allocates_nothing() {
    let (drawn, _) = rows_frame(400.0, 20, None);
    assert_eq!(drawn, (0..20).collect::<Vec<_>>());

    let (empty, bottom) = rows_frame(400.0, 0, Some(3));
    assert!(empty.is_empty(), "{empty:?}");
    assert!(bottom <= 1.0, "empty list allocated {bottom}");
}
