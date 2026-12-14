//! Literal, non-overlapping search. All stored offsets refer to the original
//! UTF-8 bytes. Compare lowercase iterators per character instead of slicing
//! the input using the byte length of a normalized or case-converted string.
use zeroize::Zeroize;

#[cfg(test)]
/// Byte offsets of line starts in one text.
///
/// A gutter only needs to know where lines begin; counting rows and drawing
/// numbers stays with the pane, which knows the font metrics.
pub struct Gutter {
    /// Always starts with `0`; one entry per line, including a final empty line
    /// after a trailing newline.
    lines: Vec<usize>,
}

#[cfg(test)]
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

/// One search with the rules the editor offers: literal text, or a bounded
/// regular expression with the same case and whole-word filters.
pub struct Query {
    pub text: String,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
}

impl Query {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            case_sensitive: true,
            whole_word: false,
            regex: false,
        }
    }

    /// Every match, or the reason the regular expression could not be used.
    /// Callers must show the error instead of silently reporting "no matches".
    pub fn search(&self, hay: &str) -> Result<Vec<(usize, usize)>, super::regex::Error> {
        // Validate nonempty patterns even when the document is empty.
        if self.text.is_empty() || (!self.regex && hay.is_empty()) {
            return Ok(Vec::new());
        }
        if !self.regex {
            return Ok(self.literal(hay));
        }
        let pattern = super::regex::Pattern::compile(&self.text, self.case_sensitive)?;
        let hits = pattern.find_all(hay)?;
        Ok(if self.whole_word {
            hits.into_iter()
                .filter(|&(a, b)| self.bounded(hay, a, b))
                .collect()
        } else {
            hits
        })
    }

    /// Matches only; an unusable regular expression yields an empty list. The
    /// toolbar uses `search` so the user still sees why nothing matched.
    #[cfg(test)]
    pub fn matches(&self, hay: &str) -> Vec<(usize, usize)> {
        self.search(hay).unwrap_or_default()
    }

    fn word(c: char) -> bool {
        c == '_' || c.is_alphanumeric()
    }

    fn bounded(&self, hay: &str, start: usize, end: usize) -> bool {
        !self.whole_word
            || (!hay[..start].chars().next_back().is_some_and(Self::word)
                && !hay[end..].chars().next().is_some_and(Self::word))
    }

    fn literal(&self, hay: &str) -> Vec<(usize, usize)> {
        let mut found = Vec::new();
        let pattern: Vec<char> = self.text.chars().collect();
        let n = pattern.len();
        let eq = |a: char, b: char| {
            a == b || (!self.case_sensitive && a.to_lowercase().eq(b.to_lowercase()))
        };
        // Prefix table and a ring of byte offsets keep work linear even for
        // repeated text and long queries. Skip overlapping accepted matches.
        let mut fallback = vec![0usize; n];
        let mut k = 0;
        for i in 1..n {
            while k > 0 && !eq(pattern[k], pattern[i]) {
                k = fallback[k - 1];
            }
            if eq(pattern[k], pattern[i]) {
                k += 1;
            }
            fallback[i] = k;
        }
        let mut offsets = vec![0usize; n];
        k = 0;
        for (i, (byte, c)) in hay.char_indices().enumerate() {
            offsets[i % n] = byte;
            while k > 0 && !eq(pattern[k], c) {
                k = fallback[k - 1];
            }
            if eq(pattern[k], c) {
                k += 1;
            }
            if k == n {
                let a = offsets[(i + 1 - n) % n];
                let b = byte + c.len_utf8();
                if self.bounded(hay, a, b) {
                    found.push((a, b));
                    k = 0;
                } else {
                    k = fallback[k - 1];
                }
            }
        }
        found
    }

    #[cfg(test)]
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
}
impl Drop for Query {
    fn drop(&mut self) {
        self.text.zeroize();
    }
}

/// Refuse the whole edit before allocating the output if it cannot fit.
/// Count the real BOM and CRLF bytes, including newlines in the replacement.
pub(super) fn replaced(
    hay: &str,
    hits: &[(usize, usize)],
    replacement: &str,
    bom: bool,
    crlf: bool,
) -> Option<String> {
    let encoded_len = |s: &str| {
        s.len()
            + if crlf {
                s.bytes().filter(|&b| b == b'\n').count()
            } else {
                0
            }
    };
    let mut size = encoded_len(hay).checked_add(if bom { 3 } else { 0 })?;
    let mut previous = 0;
    for &(a, b) in hits {
        if a < previous || b <= a {
            return None;
        }
        size = size.checked_sub(encoded_len(hay.get(a..b)?))?;
        previous = b;
    }
    size = size.checked_add(hits.len().checked_mul(encoded_len(replacement))?)?;
    if size > super::MAX {
        return None;
    }
    let mut out = String::with_capacity(size);
    previous = 0;
    for &(a, b) in hits {
        out.push_str(&hay[previous..a]);
        out.push_str(replacement);
        previous = b;
    }
    out.push_str(&hay[previous..]);
    Some(out)
}

#[cfg(test)]
fn replace_all(hay: &str, query: &Query, replacement: &str) -> (String, usize) {
    let hits = query.matches(hay);
    (
        replaced(hay, &hits, replacement, false, false).unwrap(),
        hits.len(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(text: &str) -> Query {
        Query::new(text)
    }

    #[test]
    fn cyrillic_insensitive_and_word_boundaries_preserve_source_offsets() {
        let mut q = query("ёж");
        q.case_sensitive = false;
        q.whole_word = true;
        let text = "🐾 ЁЖ ёжик стёж ёж_2, ёЖ!";
        let found = q.matches(text);
        assert_eq!(
            found.iter().map(|&(a, b)| &text[a..b]).collect::<Vec<_>>(),
            ["ЁЖ", "ёЖ"]
        );
        assert_eq!(
            replace_all(text, &q, "кот").0,
            "🐾 кот ёжик стёж ёж_2, кот!"
        );
    }

    #[test]
    fn lowercase_length_change_keeps_byte_offsets() {
        let mut q = query("ключ");
        q.case_sensitive = false;
        assert_eq!(
            replace_all("İЯ КЛЮЧ: 🔑 ключ", &q, "новый").0,
            "İЯ новый: 🔑 новый"
        );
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

    #[test]
    fn regex_mode_replaces_through_the_same_byte_ranges() {
        let mut q = query(r"\d+");
        q.regex = true;
        let text = "порт 22 и 2222, ключ 7";
        assert_eq!(
            replace_all(text, &q, "#"),
            ("порт # и #, ключ #".to_string(), 3)
        );
        let found = q.search(text).expect("compiles");
        let hits: Vec<&str> = found.iter().map(|&(a, b)| &text[a..b]).collect();
        assert_eq!(hits, ["22", "2222", "7"]);
    }

    #[test]
    fn regex_mode_keeps_case_and_whole_word_filters() {
        let mut q = query("КОТ");
        q.regex = true;
        q.case_sensitive = false;
        // Three hits: the pattern is not anchored, so the prefix inside
        // "котлета" counts too. Only the whole-word filter removes it.
        assert_eq!(q.search("кот КОТ котлета").expect("compiles").len(), 3);
        q.whole_word = true;
        let found = q.search("кот КОТ котлета").expect("compiles");
        assert_eq!(found.len(), 2);
        assert_eq!(&"кот КОТ котлета"[found[1].0..found[1].1], "КОТ");
    }

    #[test]
    fn regex_syntax_error_and_budget_are_reported_not_hidden() {
        let mut bad = query("a(b)");
        bad.regex = true;
        assert_eq!(bad.search("ab"), Err(super::super::regex::Error::Syntax));
        assert!(bad.matches("ab").is_empty(), "matches still never panics");
        assert_eq!(
            replace_all("ab", &bad, "x").1,
            0,
            "an error replaces nothing"
        );
        let mut q = query("a*a*a*a*a*b");
        q.regex = true;
        let hay = "a".repeat(90) + "c";
        assert_eq!(q.search(&hay), Err(super::super::regex::Error::Budget));
        assert_eq!(
            replace_all(&hay, &q, "x").1,
            0,
            "an over-budget search replaces nothing"
        );
    }
}
