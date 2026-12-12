//! Fixed single-line button lists. Measure one actual row, including theme-dependent spacing.
use super::*;
pub(super) fn rows(
    ui: &mut Ui,
    len: usize,
    keep: Option<usize>,
    mut row: impl FnMut(&mut Ui, usize),
) {
    if len == 0 {
        return;
    }
    let top = ui.cursor().top();
    row(ui, 0);
    let step = ui.cursor().top() - top;
    // Keep a complete navigation map on keyboard frames, including off-screen Home/End targets.
    let walk = ui.input(|i| {
        i.events.iter().any(|e| {
            matches!(
                e,
                egui::Event::Key {
                    key: Key::ArrowDown
                        | Key::ArrowUp
                        | Key::ArrowLeft
                        | Key::ArrowRight
                        | Key::Home
                        | Key::End
                        | Key::Tab,
                    pressed: true,
                    ..
                }
            )
        })
    });
    if len < 32 || !step.is_finite() || step <= 0.0 || walk {
        for i in 1..len {
            row(ui, i);
        }
        return;
    }
    let clip = ui.clip_rect();
    let first = (((clip.top() - top) / step).floor() as usize)
        .saturating_sub(2)
        .clamp(1, len);
    let end = (((clip.bottom() - top) / step).ceil() as usize)
        .saturating_add(2)
        .clamp(first, len);
    let skip = |ui: &mut Ui, n: usize| {
        if n > 0 {
            ui.add_space(step * n as f32);
            ui.skip_ahead_auto_ids(n);
        }
    };
    // egui applies a scroll request on a later pass. A focused offscreen row must
    // survive the interim pass or the next arrow key loses its destination.
    let gap = |ui: &mut Ui, lo: usize, hi: usize, draw: &mut dyn FnMut(&mut Ui, usize)| {
        if let Some(i) = keep.filter(|i| (lo..hi).contains(i)) {
            skip(ui, i - lo);
            draw(ui, i);
            skip(ui, hi - i - 1);
        } else {
            skip(ui, hi - lo);
        }
    };
    gap(ui, 1, first, &mut row);
    for i in first..end {
        row(ui, i);
    }
    gap(ui, end, len, &mut row);
}
