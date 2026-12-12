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
