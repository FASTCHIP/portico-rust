//! Fixed single-line button lists. Measure one actual row, including theme-dependent spacing.
use super::*;

#[cfg(test)]
thread_local! {
    pub(super) static BUILT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(super) fn rows(
    ui: &mut Ui,
    len: usize,
    keep: Option<usize>,
    mut row: impl FnMut(&mut Ui, usize),
) {
    if len == 0 {
        return;
    }
    #[cfg(test)]
    let mut row = |ui: &mut Ui, index| {
        BUILT.set(BUILT.get() + 1);
        row(ui, index);
    };
    let top = ui.cursor().top();
    row(ui, 0);
    let step = ui.cursor().top() - top;
    if len < 32 || !step.is_finite() || step <= 0.0 {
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
    // Only the owner of the focused widget interprets a key. Even if a field
    // owns it, keeping the group boundaries and immediate neighbours is cheap.
    // Row zero is already present. The anchor must survive delayed scrolling.
    let navigate = ui.input(|i| {
        [Key::ArrowUp, Key::ArrowDown, Key::Home, Key::End, Key::Tab]
            .iter()
            .any(|&key| i.key_pressed(key))
    });
    let gap = |ui: &mut Ui, mut lo: usize, hi: usize, draw: &mut dyn FnMut(&mut Ui, usize)| {
        let mut include = |i: usize| {
            if (lo..hi).contains(&i) {
                skip(ui, i - lo);
                draw(ui, i);
                lo = i + 1;
            }
        };
        if navigate {
            include(1);
        }
        if let Some(i) = keep.filter(|&i| i < len) {
            let radius = usize::from(navigate);
            for j in i.saturating_sub(radius)..=i + radius {
                include(j);
            }
        }
        if navigate {
            include(len - 1);
        }
        skip(ui, hi - lo);
    };
    gap(ui, 1, first, &mut row);
    for i in first..end {
        row(ui, i);
    }
    gap(ui, end, len, &mut row);
}
