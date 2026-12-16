//! Edit marks: 1-based, inclusive line ranges of the draft that differ from the
//! version it was opened from (plan step 6.4 B, «отметки правок»).
//!
//! The module is pure text arithmetic: no clock, no I/O, no UI types. The
//! editor asks for the marks of `opened` against the current draft and paints
//! those lines; a contiguous run of changed lines is always one range.
/// Hard cap on reported ranges; further differences extend the last range.
const MAX_MARKS: usize = 256;
/// 1-based, inclusive line ranges that differ from the base text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct EditMarks {
    ranges: Vec<(u32, u32)>,
}
impl EditMarks {
    /// Diff `base` against `current`; both are plain text, lines split on `'\n'`.
    pub fn between(base: &str, current: &str) -> Self {
        let base_lines = split_lines(base);
        let cur_lines = split_lines(current);
        let base_len = base_lines.len();
        let cur_len = cur_lines.len();
        // A draft emptied completely still marks the first line, otherwise the
        // status line would claim there is nothing to review.
        if cur_len == 0 {
            return Self {
                ranges: if base_len == 0 {
                    Vec::new()
                } else {
                    vec![(1, 1)]
                },
            };
        }
        let common = base_len.min(cur_len);
        let mut prefix = 0;
        while prefix < common && base_lines[prefix] == cur_lines[prefix] {
            prefix += 1;
        }
        let mut suffix = 0;
        while suffix < common - prefix
            && base_lines[base_len - 1 - suffix] == cur_lines[cur_len - 1 - suffix]
        {
            suffix += 1;
        }
        let base_mid = &base_lines[prefix..base_len - suffix];
        let cur_mid = &cur_lines[prefix..cur_len - suffix];
        let mut ranges = Vec::new();
        let (mut old, mut new) = (0, 0);
        while old < base_mid.len() && new < cur_mid.len() {
            if base_mid[old] == cur_mid[new] {
                old += 1;
                new += 1;
                continue;
            }
            // Re-align after a short insertion or deletion. Bound the work on
            // every keystroke; ambiguous shifts fall back to a replacement.
            let (skip_old, skip_new) = edit_span(&base_mid[old..], &cur_mid[new..]);
            let start = line_number(prefix + new);
            old += skip_old;
            new += skip_new;
            let end = if skip_new == 0 {
                start // A deletion marks the line at the gap.
            } else {
                line_number(prefix + new - 1)
            };
            push(&mut ranges, start, end, cur_len);
        }
        if new < cur_mid.len() || old < base_mid.len() {
            let start = line_number(prefix + new);
            let end = line_number(prefix + cur_mid.len().saturating_sub(1));
            push(&mut ranges, start, end, cur_len);
        }
        Self { ranges }
    }
    /// The marked ranges, ascending and never overlapping.
    pub fn ranges(&self) -> &[(u32, u32)] {
        &self.ranges
    }
    /// `true` when nothing changed.
    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }
    /// A short count for the status line: `Some(n)` marked ranges.
    pub fn summary(&self) -> Option<usize> {
        if self.ranges.is_empty() {
            None
        } else {
            Some(self.ranges.len())
        }
    }
}
/// Consume at least one line from two nonempty, mismatched slices. Prefer
/// staying in sync when the next aligned lines match (e.g. repeated blanks).
fn edit_span(old: &[&str], new: &[&str]) -> (usize, usize) {
    const LOOKAHEAD: usize = 32;
    for distance in 1..=LOOKAHEAD {
        let a = old.get(distance);
        let b = new.get(distance);
        if a == b {
            break;
        }
        match (a == new.first(), b == old.first()) {
            (true, false) => return (distance, 0),
            (false, true) => return (0, distance),
            (true, true) => break,
            (false, false) => continue,
        }
    }
    (1, 1)
}

/// One-based line number of a zero-based index.
fn line_number(index: usize) -> u32 {
    u32::try_from(index).unwrap_or(u32::MAX - 1) + 1
}
/// Plain `split('\n')` semantics: an empty text has no lines, a text ending in
/// `'\n'` has a final empty line.
fn split_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        Vec::new()
    } else {
        text.split('\n').collect()
    }
}
/// Push `(start, end)` clamped into `1..=lines`, joining the previous range when
/// the two touch or when the hard cap is already reached.
fn push(ranges: &mut Vec<(u32, u32)>, start: u32, end: u32, lines: usize) {
    let last_line = u32::try_from(lines).unwrap_or(u32::MAX).max(1);
    let start = start.clamp(1, last_line);
    let end = end.clamp(start, last_line);
    let capped = ranges.len() >= MAX_MARKS;
    if let Some(last) = ranges.last_mut()
        && (capped || last.1.saturating_add(1) >= start)
    {
        last.1 = last.1.max(end);
        return;
    }
    ranges.push((start, end));
}
#[cfg(test)]
mod tests {
    use super::EditMarks;

    #[test]
    fn identical_text_has_no_marks() {
        let marks = EditMarks::between("aaa\nbbb\nccc", "aaa\nbbb\nccc");
        assert!(marks.is_empty());
        assert_eq!(marks.summary(), None);
    }

    #[test]
    fn changed_middle_line_is_marked() {
        let marks = EditMarks::between("aaa\nbbb\nccc", "aaa\nXXX\nccc");
        assert_eq!(marks.ranges(), &[(2, 2)]);
        assert_eq!(marks.summary(), Some(1));
    }

    #[test]
    fn inserted_line_marks_only_the_insertion() {
        // The trailing `ccc` is a common suffix and must not be marked again.
        let marks = EditMarks::between("aaa\nccc", "aaa\nbbb\nccc");
        assert_eq!(marks.ranges(), &[(2, 2)]);
    }

    #[test]
    fn deleted_line_marks_one_line_inside_the_current_text() {
        let marks = EditMarks::between("aaa\nbbb\nccc", "aaa\nccc");
        assert_eq!(marks.ranges(), &[(2, 2)]);
        assert!(marks.ranges().iter().all(|&(a, b)| b <= 2 && a >= 1));
    }

    #[test]
    fn appended_lines_mark_the_tail() {
        let marks = EditMarks::between("aaa\nbbb", "aaa\nbbb\nccc\nddd");
        assert_eq!(marks.ranges(), &[(3, 4)]);
    }

    #[test]
    fn two_separated_changes_give_two_ascending_ranges() {
        let marks = EditMarks::between("aaa\nbbb\nccc\nddd\neee", "AAA\nbbb\nCCC\nddd\neee");
        assert_eq!(marks.ranges(), &[(1, 1), (3, 3)]);
    }

    #[test]
    fn shifted_middle_between_two_edits_stays_unmarked() {
        let base = "a\nb\nc\nd";
        let inserted = EditMarks::between(base, "a\nnew\nb\nc\nd\nend");
        assert_eq!(inserted.ranges(), &[(2, 2), (6, 6)]);
        let replaced = EditMarks::between(base, "a\nnew\nb\nc\nend");
        assert_eq!(replaced.ranges(), &[(2, 2), (5, 5)]);
        let removed = EditMarks::between("a\nold\nb\nc\nd", "a\nb\nc\nend");
        assert_eq!(removed.ranges(), &[(2, 2), (4, 4)]);
    }

    #[test]
    fn repeated_blanks_and_a_shift_at_the_lookahead_limit() {
        let repeated = EditMarks::between("a\n\nb\n\nc", "x\n\nb\n\ny");
        assert_eq!(repeated.ranges(), &[(1, 1), (5, 5)]);
        let current = format!("{}a\nb\nnew", "insert\n".repeat(32));
        let shifted = EditMarks::between("a\nb\nold", &current);
        assert_eq!(shifted.ranges(), &[(1, 32), (35, 35)]);
    }

    #[test]
    fn adjacent_changes_are_one_range() {
        // The spec's ninth case: two neighbouring changed lines are one run,
        // so the summary counts one range — not two.
        let marks = EditMarks::between("aaa\nbbb", "AAA\nBBB");
        assert_eq!(marks.ranges(), &[(1, 2)]);
        assert_eq!(marks.summary(), Some(1));
    }

    #[test]
    fn emptying_the_draft_marks_the_first_line() {
        let marks = EditMarks::between("aaa\nbbb\nccc", "");
        assert_eq!(marks.ranges(), &[(1, 1)]);
        assert!(EditMarks::between("", "").is_empty());
    }

    #[test]
    fn filling_an_empty_draft_marks_every_line() {
        let marks = EditMarks::between("", "aaa\nbbb");
        assert_eq!(marks.ranges(), &[(1, 2)]);
    }

    #[test]
    fn a_trailing_newline_is_a_line_of_its_own() {
        let marks = EditMarks::between("aaa\nbbb\n", "aaa\nbbb\nccc\n");
        assert_eq!(marks.ranges(), &[(3, 3)]);
        assert!(EditMarks::between("aaa\n", "aaa\n").is_empty());
    }

    #[test]
    fn a_prefix_and_a_suffix_never_overlap() {
        // `x` is both the common prefix and a candidate suffix here; the suffix
        // must stay empty so the middle stays a valid slice and the added line
        // is the only marked one.
        let marks = EditMarks::between(
            "x", "x
x",
        );
        assert_eq!(marks.ranges(), &[(2, 2)]);
        let marks = EditMarks::between(
            "a
b
a", "a
a",
        );
        assert_eq!(marks.ranges(), &[(2, 2)]);
    }

    #[test]
    fn many_changes_are_capped_and_stay_inside_the_text() {
        let base: String = (0..600).map(|i| format!("base{i}\n")).collect();
        let current: String = (0..600)
            .map(|i| {
                if i % 2 == 0 {
                    format!("base{i}\n")
                } else {
                    format!("cur{i}\n")
                }
            })
            .collect();
        let marks = EditMarks::between(&base, &current);
        assert_eq!(marks.ranges().len(), 256);
        assert_eq!(marks.ranges().last().map(|r| r.1), Some(600));
        assert!(marks.ranges().iter().all(|&(a, b)| a >= 1 && a <= b));
        assert!(
            marks.ranges().windows(2).all(|w| w[0].1 < w[1].0),
            "ranges must stay ascending and disjoint"
        );
    }

    #[test]
    fn all_lines_changed_is_one_range() {
        let base: String = (0..300).map(|i| format!("base{i}\n")).collect();
        let current: String = (0..300).map(|i| format!("cur{i}\n")).collect();
        let marks = EditMarks::between(&base, &current);
        assert_eq!(marks.ranges(), &[(1, 300)]);
    }
}
