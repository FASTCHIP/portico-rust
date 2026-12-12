//! Literal find/replace and line numbering for the editor (plan item 6.4 B).
//!
//! The `regex` crate is not available offline, so search is deliberately
//! literal: a plain substring with optional ASCII-only case folding and an
//! optional whole-word rule. Nothing here interprets `$1`, escapes or
//! character classes, and every returned range lies on `char` boundaries of
//! the searched text, so callers can slice with it safely.
//!
//! Case folding covers ASCII letters only: `É` and `é` are different
//! characters, and byte offsets never change because of a case-insensitive
//! comparison. That limitation is documented rather than hidden.
//!
//! The module is UI-free and pure; the editor pane wires it in a later step of
//! the same plan item, so the API is exercised by tests for now.
#![allow(dead_code)]

/// Byte offsets of line starts in one text.
///
/// A gutter only needs to know where lines begin; counting rows and drawing
/// numbers stays with the pane, which knows the font metrics.
pub struct Gutter {
    /// Always starts with `0`; one entry per line, including a final empty line
    /// after a trailing newline.
    lines: Vec<usize>,
}

impl Gutter {
    pub fn new(text: &str) -> Self {
        let mut lines = vec![0usize];
        for (idx, byte) in text.bytes().enumerate() {
            if byte == b'\n' {
                lines.push(idx + 1);
            }
        }
        Self { lines }
    }

    /// Number of logical lines; empty text is one line.
    pub fn count(&self) -> usize {
        self.lines.len()
    }

    /// 1-based line number that contains `byte`.
    ///
    /// Offsets past the end belong to the last line, so a stale caret after a
    /// deletion still yields a line instead of a panic.
    pub fn line_of(&self, byte: usize) -> usize {
        match self.lines.binary_search(&byte) {
            Ok(index) => index + 1,
            Err(0) => 1,
            Err(index) => index.min(self.lines.len()),
        }
    }

    /// Width in digits of the largest line number, at least 1.
    pub fn number_width(&self) -> usize {
        let mut width = 1;
        let mut value = self.count();
        while value >= 10 {
            value /= 10;
            width += 1;
        }
        width
    }

    /// Byte offset where `line` (1-based) starts, clamped to the last line.
    pub fn start_of(&self, line: usize) -> usize {
        self.lines
            .get(line.saturating_sub(1))
            .copied()
            .unwrap_or_default()
    }
}

/// One literal search with the two rules the editor offers.
pub struct Query {
    pub text: String,
    pub case_sensitive: bool,
    pub whole_word: bool,
}

impl Query {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            case_sensitive: true,
            whole_word: false,
        }
    }

    /// Non-overlapping matches, left to right, as byte ranges on `char`
    /// boundaries. An empty query matches nothing.
    pub fn matches(&self, hay: &str) -> Vec<(usize, usize)> {
        let mut found = Vec::new();
        let needle = self.text.as_bytes();
        if needle.is_empty() || hay.is_empty() || needle.len() > hay.len() {
            return found;
        }
        let bytes = hay.as_bytes();
        let mut pos = 0;
        while pos + needle.len() <= bytes.len() {
            if !hay.is_char_boundary(pos) {
                pos += 1;
                continue;
            }
            let end = pos + needle.len();
            if !hay.is_char_boundary(end) {
                pos += 1;
                continue;
            }
            let candidate = &bytes[pos..end];
            let equal = if self.case_sensitive {
                candidate == needle
            } else {
                candidate.eq_ignore_ascii_case(needle)
            };
            if equal && self.word_boundary_ok(bytes, pos, end) {
                found.push((pos, end));
                pos = end;
            } else {
                pos += 1;
            }
        }
        found
    }

    /// Offset of the first match strictly after `from`, wrapping to the start.
    /// Used by "find next", which must not stay on the current match.
    pub fn next_after(&self, hay: &str, from: usize) -> Option<(usize, usize)> {
        let matches = self.matches(hay);
        matches
            .iter()
            .copied()
            .find(|(start, _)| *start > from)
            .or_else(|| matches.first().copied())
    }

    fn word_boundary_ok(&self, bytes: &[u8], start: usize, end: usize) -> bool {
        if !self.whole_word {
            return true;
        }
        let before = match start.checked_sub(1).map(|i| bytes[i]) {
            Some(byte) => !(byte.is_ascii_alphanumeric() || byte == b'_'),
            None => true,
        };
        let after = match bytes.get(end) {
            Some(byte) => !(byte.is_ascii_alphanumeric() || *byte == b'_'),
            None => true,
        };
        before && after
    }
}

/// Replaces every non-overlapping match with the literal `replacement`.
///
/// Matches are computed on the original text, so a replacement that contains
/// the query is not replaced again.
pub fn replace_all(hay: &str, query: &Query, replacement: &str) -> (String, usize) {
    let matches = query.matches(hay);
    if matches.is_empty() {
        return (hay.to_owned(), 0);
    }
    let mut out = String::with_capacity(hay.len());
    let mut previous = 0;
    for &(start, end) in &matches {
        out.push_str(&hay[previous..start]);
        out.push_str(replacement);
        previous = end;
    }
    out.push_str(&hay[previous..]);
    (out, matches.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(text: &str) -> Query {
        Query::new(text)
    }

    #[test]
    fn empty_text_is_one_line() {
        let gutter = Gutter::new("");
        assert_eq!(gutter.count(), 1);
        assert_eq!(gutter.line_of(0), 1);
        assert_eq!(gutter.number_width(), 1);
    }

    #[test]
    fn trailing_newline_creates_an_empty_last_line() {
        let gutter = Gutter::new("one\ntwo\n");
        assert_eq!(gutter.count(), 3);
        assert_eq!(gutter.start_of(3), 8);
        assert_eq!(gutter.line_of(8), 3);
    }

    #[test]
    fn crlf_offsets_point_after_the_newline() {
        let text = "a\r\nb\r\n";
        let gutter = Gutter::new(text);
        assert_eq!(gutter.count(), 3);
        assert_eq!(&text[gutter.start_of(2)..], "b\r\n");
        assert_eq!(gutter.line_of(1), 1);
        assert_eq!(gutter.line_of(3), 2);
    }

    #[test]
    fn line_of_saturates_past_the_end() {
        let gutter = Gutter::new("only");
        assert_eq!(gutter.line_of(999), 1);
        assert_eq!(Gutter::new("a\nb").line_of(999), 2);
        assert_eq!(gutter.start_of(99), 0);
    }

    #[test]
    fn number_width_grows_with_the_line_count() {
        let many = "x\n".repeat(99);
        assert_eq!(Gutter::new(&many).count(), 100);
        assert_eq!(Gutter::new(&many).number_width(), 3);
        assert_eq!(Gutter::new("x\n".repeat(9).as_str()).number_width(), 2);
    }

    #[test]
    fn unicode_text_matches_later_occurrence_on_char_boundaries() {
        let hay = "привет мир, привет";
        let found = query("привет").matches(hay);
        assert_eq!(found.len(), 2);
        for (start, end) in found {
            assert!(hay.is_char_boundary(start) && hay.is_char_boundary(end));
            assert_eq!(&hay[start..end], "привет");
        }
    }

    #[test]
    fn case_insensitive_matches_uppercase_occurrences() {
        let mut q = query("abc");
        q.case_sensitive = false;
        let found = q.matches("xABCy abc");
        assert_eq!(found, vec![(1, 4), (6, 9)]);
        assert_eq!(replace_all("ABC", &q, "z").0, "z");
    }

    #[test]
    fn whole_word_rejects_substring_inside_an_identifier() {
        let mut q = query("dir");
        q.whole_word = true;
        assert!(q.matches("dirty").is_empty());
        assert_eq!(q.matches("a dir here"), vec![(2, 5)]);
        assert!(q.matches("dir_1").is_empty());
    }

    #[test]
    fn overlapping_candidates_yield_non_overlapping_ranges() {
        let found = query("aa").matches("aaaa");
        assert_eq!(found, vec![(0, 2), (2, 4)]);
    }

    #[test]
    fn empty_query_matches_nothing_and_replaces_nothing() {
        let q = query("");
        assert!(q.matches("anything").is_empty());
        assert_eq!(
            replace_all("anything", &q, "x"),
            ("anything".to_string(), 0)
        );
    }

    #[test]
    fn replacement_containing_the_query_is_not_reapplied() {
        let q = query("cat");
        assert_eq!(replace_all("cat and cat", &q, "cat!").0, "cat! and cat!");
    }

    #[test]
    fn unicode_replacement_keeps_the_rest_intact() {
        let q = query("мир");
        assert_eq!(
            replace_all("привет мир!", &q, "вселенная").0,
            "привет вселенная!"
        );
    }

    #[test]
    fn next_after_advances_and_wraps() {
        let q = query("ab");
        assert_eq!(q.next_after("ab ab", 0), Some((3, 5)));
        assert_eq!(q.next_after("ab ab", 3), Some((0, 2)));
        assert_eq!(q.next_after("zzz", 0), None);
    }

    #[test]
    fn needle_longer_than_haystack_matches_nothing() {
        assert!(query("longer").matches("no").is_empty());
    }
}
