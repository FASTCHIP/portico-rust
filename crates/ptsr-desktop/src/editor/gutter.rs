//! Gutter line numbers for the file text area (plan 6.4, lane B, «нумерация строк»).
//!
//! The arithmetic is pure: it works on the row flags of an already laid out
//! galley, so a wrapped visual row keeps the number of the logical line it
//! belongs to instead of inventing one. Nothing here touches the clock, the
//! filesystem or the terminal.
use eframe::egui;

/// Number of decimal digits needed for `1..=total`; at least one column so the
/// gutter never collapses to zero width.
pub(crate) fn digits(total: usize) -> usize {
    let mut count = 1usize;
    let mut n = total;
    while n > 9 {
        count = count.saturating_add(1);
        n /= 10;
    }
    count
}

/// Gutter width in characters, saturating at `usize::MAX`.
pub(crate) fn gutter_chars(total: usize, padding: usize) -> usize {
    digits(total).saturating_add(padding)
}

/// Right-aligned label of exactly `width` characters. Line `0` is not a line
/// and yields an empty string; a number wider than `width` is returned whole,
/// because truncating a number would show a different line.
pub(crate) fn label(line: usize, width: usize) -> String {
    if line == 0 {
        return String::new();
    }
    let number = line.to_string();
    let mut out = String::with_capacity(width.max(number.len()));
    for _ in number.len()..width {
        out.push(' ');
    }
    out.push_str(&number);
    out
}

/// One entry per visual row: `Some(line)` on the first visual row of a logical
/// line, `None` on the rows a wrapped line continues into.
///
/// `ends_with_newline[i]` is the galley flag of row `i`. A blank entry list
/// yields one empty logical line, which is what an empty document shows.
pub(crate) fn heads(ends_with_newline: &[bool]) -> Vec<Option<usize>> {
    let mut out = Vec::with_capacity(ends_with_newline.len().max(1));
    let mut line = 1usize;
    if ends_with_newline.is_empty() {
        out.push(Some(line));
        return out;
    }
    for index in 0..ends_with_newline.len() {
        if index == 0 {
            out.push(Some(line));
        } else if ends_with_newline[index - 1] {
            line = line.saturating_add(1);
            out.push(Some(line));
        } else {
            out.push(None);
        }
    }
    out
}

/// Number of logical lines in `text`: every newline ends a line, and an empty
/// document still shows line 1.
pub(crate) fn line_count(text: &str) -> usize {
    text.as_bytes()
        .iter()
        .filter(|b| **b == b'\n')
        .count()
        .saturating_add(1)
}

/// Paints the numbers of the rows that intersect `clip`, to the left of the
/// text. The monospace advance comes from the interface style, so every label
/// ends exactly a small gap before the first glyph column.
pub(crate) fn paint(
    ui: &egui::Ui,
    galley_pos: egui::Pos2,
    galley: &egui::Galley,
    clip: egui::Rect,
    total: usize,
) {
    let font = egui::TextStyle::Monospace.resolve(ui.style());
    let color = ui.visuals().weak_text_color();
    let char_width = ui.fonts_mut(|f| f.glyph_width(&font, '0'));
    if !char_width.is_finite() || char_width <= 0.0 || !galley_pos.x.is_finite() {
        return;
    }
    let flags: Vec<bool> = galley.rows.iter().map(|r| r.ends_with_newline).collect();
    let heads = heads(&flags);
    let width = gutter_chars(total, 0);
    let gap = (char_width * 0.75).max(4.0);
    let right = galley_pos.x - gap;
    for (row, head) in galley.rows.iter().zip(heads.iter()) {
        let Some(line) = head else {
            continue;
        };
        let top = galley_pos.y + row.pos.y;
        let rect = egui::Rect::from_min_max(
            egui::pos2(right - char_width * width as f32, top),
            egui::pos2(right, top + row.size.y),
        );
        if !clip.intersects(rect) {
            continue;
        }
        ui.painter().text(
            egui::pos2(right, top),
            egui::Align2::RIGHT_TOP,
            label(*line, width),
            font.clone(),
            color,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digits_has_at_least_one_column() {
        assert_eq!(digits(0), 1);
        assert_eq!(digits(1), 1);
        assert_eq!(digits(9), 1);
    }

    #[test]
    fn digits_grows_on_each_power_of_ten() {
        assert_eq!(digits(10), 2);
        assert_eq!(digits(99), 2);
        assert_eq!(digits(100), 3);
        assert_eq!(digits(999_999), 6);
    }

    #[test]
    fn digits_of_largest_usize_is_twenty() {
        assert_eq!(digits(usize::MAX), 20);
    }

    #[test]
    fn gutter_chars_adds_padding_and_saturates() {
        assert_eq!(gutter_chars(5, 2), 3);
        assert_eq!(gutter_chars(0, 0), 1);
        assert_eq!(gutter_chars(10, usize::MAX), usize::MAX);
    }

    #[test]
    fn label_is_right_aligned_to_the_requested_width() {
        assert_eq!(label(7, 3), "  7");
        assert_eq!(label(70, 3), " 70");
        assert_eq!(label(700, 3), "700");
    }

    #[test]
    fn label_never_truncates_a_number() {
        assert_eq!(label(12345, 3), "12345");
    }

    #[test]
    fn label_of_line_zero_is_empty() {
        assert_eq!(label(0, 4), "");
    }

    #[test]
    fn line_count_of_empty_document_is_one() {
        assert_eq!(line_count(""), 1);
        assert_eq!(line_count("a"), 1);
        assert_eq!(line_count("a\n"), 2);
        assert_eq!(line_count("a\r\nb"), 2);
    }

    #[test]
    fn heads_counts_one_line_per_newline() {
        // "a\nb" -> two rows, first ends with a newline.
        assert_eq!(heads(&[true, false]), vec![Some(1), Some(2)]);
    }

    #[test]
    fn heads_leaves_continuation_rows_blank() {
        // One logical line wrapped into three visual rows.
        assert_eq!(heads(&[false, false, true]), vec![Some(1), None, None]);
    }

    #[test]
    fn heads_of_text_ending_with_newline_keeps_the_trailing_blank_row() {
        // "a\n" -> ["a" with newline, empty last row].
        assert_eq!(heads(&[true, false]), vec![Some(1), Some(2)]);
        // "a\nb\n" -> [a, b, empty].
        assert_eq!(heads(&[true, true, false]), vec![Some(1), Some(2), Some(3)]);
    }

    #[test]
    fn heads_of_empty_document_is_the_first_line() {
        assert_eq!(heads(&[]), vec![Some(1)]);
        assert_eq!(heads(&[false]), vec![Some(1)]);
    }

    #[test]
    fn heads_saturates_instead_of_overflowing() {
        let flags = vec![true; 3];
        assert_eq!(heads(&flags), vec![Some(1), Some(2), Some(3)]);
    }
}
