//! Bounded regular-expression search for the editor: a small, explicit subset
//! with a step budget, so a hostile pattern cannot stall the UI thread.
//!
//! Supported: literals, `.` (any character except `\n`), classes `[a-z]`,
//! `[^…]` with the `\d \w \s \D \W \S` shorthands outside and `\d \w \s`
//! inside, escaped metacharacters and `\n \t \r`, the greedy quantifiers
//! `* + ?` after one atom, and the anchors `^`/`$` (start and end of the text
//! or of a line). Groups, alternation, back-references, `{m,n}`, unknown
//! letter escapes and negated shorthands inside a class are refused at compile
//! time instead of being approximated.
use std::fmt;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    /// The pattern uses syntax this engine does not implement, or is malformed.
    Syntax,
    /// The match search exceeded its step budget.
    Budget,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Syntax => "unsupported or malformed pattern",
            Self::Budget => "pattern too expensive",
        })
    }
}

/// Base number of steps one search may take. The real limit grows with the
/// text, because scanning a long document costs one step per position; what
/// stays bounded is the work per position, which is where a hostile pattern
/// (`a*a*a*b`) blows up exponentially.
const BUDGET: u32 = 2_000_000;

/// Steps counted against one search. Saturates instead of overflowing so a
/// huge document cannot wrap the counter and silently disable the limit.
struct Meter {
    steps: u32,
    limit: u32,
}

impl Meter {
    fn new(text_len: usize) -> Self {
        let len = u32::try_from(text_len).unwrap_or(u32::MAX);
        Self {
            steps: 0,
            limit: BUDGET.saturating_add(len.saturating_mul(4)),
        }
    }

    fn tick(&mut self) -> Result<(), Error> {
        self.steps = self.steps.saturating_add(1);
        if self.steps > self.limit {
            Err(Error::Budget)
        } else {
            Ok(())
        }
    }
}

#[derive(Clone, Debug)]
enum Atom {
    Lit(char),
    Any,
    /// Inclusive character ranges and the "not one of them" flag.
    Class(Vec<(char, char)>, bool),
    Start,
    End,
}

#[derive(Clone, Debug)]
struct Piece {
    atom: Atom,
    min: u32,
    max: Option<u32>,
}

/// One compiled pattern. Matching never allocates per candidate character.
pub struct Pattern {
    pieces: Vec<Piece>,
    case_sensitive: bool,
}

/// Ranges named by a lowercase shorthand letter, empty for anything else.
fn shorthand(c: char) -> Vec<(char, char)> {
    match c {
        'd' => vec![('0', '9')],
        'w' => vec![('a', 'z'), ('A', 'Z'), ('0', '9'), ('_', '_')],
        // Space, tab, newline, carriage return, vertical tab and form feed.
        's' => vec![
            (' ', ' '),
            ('\t', '\t'),
            ('\n', '\n'),
            ('\r', '\r'),
            ('\u{b}', '\u{c}'),
        ],
        _ => Vec::new(),
    }
}

/// Sort and merge overlapping or adjacent ranges so `has` scans a short list.
fn normalize(mut ranges: Vec<(char, char)>) -> Vec<(char, char)> {
    ranges.sort_unstable();
    let mut merged: Vec<(char, char)> = Vec::with_capacity(ranges.len());
    for (low, high) in ranges {
        match merged.last_mut() {
            Some(last) => {
                let touching =
                    low <= last.1 || u32::from(low) <= u32::from(last.1).saturating_add(1);
                if touching {
                    if high > last.1 {
                        last.1 = high;
                    }
                    continue;
                }
                merged.push((low, high));
            }
            None => merged.push((low, high)),
        }
    }
    merged
}

fn has(ranges: &[(char, char)], c: char) -> bool {
    ranges.iter().any(|&(low, high)| low <= c && c <= high)
}

impl Pattern {
    pub fn compile(text: &str, case_sensitive: bool) -> Result<Self, Error> {
        let chars: Vec<char> = text.chars().collect();
        let mut pieces = Vec::new();
        let mut at = 0;
        while at < chars.len() {
            let (atom, quantifiable) = match chars[at] {
                '.' => {
                    at += 1;
                    (Atom::Any, true)
                }
                '^' => {
                    at += 1;
                    (Atom::Start, false)
                }
                '$' => {
                    at += 1;
                    (Atom::End, false)
                }
                '[' => {
                    let (atom, next) = class(&chars, at)?;
                    at = next;
                    (atom, true)
                }
                '\\' => {
                    let Some(&next) = chars.get(at + 1) else {
                        return Err(Error::Syntax);
                    };
                    let atom = match next {
                        'd' | 'D' | 'w' | 'W' | 's' | 'S' => {
                            let lower = next.to_ascii_lowercase();
                            Atom::Class(normalize(shorthand(lower)), next.is_ascii_uppercase())
                        }
                        'n' => Atom::Lit('\n'),
                        't' => Atom::Lit('\t'),
                        'r' => Atom::Lit('\r'),
                        // An unknown letter escape (`\b`, `\p`, `\x`) is refused
                        // rather than silently read as a literal letter; escaped
                        // punctuation (`\.`, `\*`, `\[`) stays literal.
                        other if other.is_alphanumeric() => return Err(Error::Syntax),
                        other => Atom::Lit(other),
                    };
                    at += 2;
                    (atom, true)
                }
                '(' | ')' | '|' | '{' | '}' | '*' | '+' | '?' => return Err(Error::Syntax),
                c => {
                    at += 1;
                    (Atom::Lit(c), true)
                }
            };
            let mut piece = Piece {
                atom,
                min: 1,
                max: Some(1),
            };
            if let Some(&next) = chars.get(at) {
                let (min, max) = match next {
                    '*' => (0, None),
                    '+' => (1, None),
                    '?' => (0, Some(1)),
                    _ => (1, Some(1)),
                };
                if min != 1 || max != Some(1) {
                    if !quantifiable {
                        return Err(Error::Syntax);
                    }
                    at += 1;
                    piece.min = min;
                    piece.max = max;
                    if matches!(chars.get(at), Some('*' | '+' | '?')) {
                        return Err(Error::Syntax);
                    }
                }
            }
            pieces.push(piece);
        }
        Ok(Self {
            pieces,
            case_sensitive,
        })
    }

    fn same(&self, a: char, b: char) -> bool {
        if a == b {
            return true;
        }
        if self.case_sensitive {
            return false;
        }
        let mut left = a.to_lowercase();
        let mut right = b.to_lowercase();
        matches!((left.next(), left.next(), right.next(), right.next()),
            (Some(x), None, Some(y), None) if x == y)
    }

    fn folded(&self, ranges: &[(char, char)], c: char) -> bool {
        if has(ranges, c) {
            return true;
        }
        if self.case_sensitive {
            return false;
        }
        // A class consumes one scalar. Never match just the first part of
        // a multi-scalar mapping (e.g. the first S of uppercased ß).
        let mut lower = c.to_lowercase();
        let mut upper = c.to_uppercase();
        matches!((lower.next(), lower.next()), (Some(one), None) if has(ranges, one))
            || matches!((upper.next(), upper.next()), (Some(one), None) if has(ranges, one))
    }

    fn one(&self, atom: &Atom, t: &[char], at: usize) -> bool {
        let Some(&c) = t.get(at) else {
            return false;
        };
        match atom {
            Atom::Lit(want) => self.same(c, *want),
            Atom::Any => c != '\n',
            Atom::Class(ranges, negated) => self.folded(ranges, c) != *negated,
            Atom::Start | Atom::End => false,
        }
    }

    /// Lengths to try for one piece, greediest first.
    fn span(
        &self,
        piece: &Piece,
        t: &[char],
        at: usize,
        meter: &mut Meter,
    ) -> Result<std::iter::Rev<std::ops::RangeInclusive<usize>>, Error> {
        let max = piece.max.map_or(t.len().saturating_sub(at), |n| n as usize);
        let mut matched = 0;
        while matched < max && self.one(&piece.atom, t, at + matched) {
            meter.tick()?;
            matched += 1;
        }
        // Every shorter prefix down to min is valid. A reversed range keeps
        // greedy order without allocating a list on each backtracking step.
        Ok((piece.min as usize..=matched).rev())
    }

    fn seq(
        &self,
        from: usize,
        t: &[char],
        at: usize,
        meter: &mut Meter,
    ) -> Result<Option<usize>, Error> {
        meter.tick()?;
        let Some(piece) = self.pieces.get(from) else {
            return Ok(Some(at));
        };
        match piece.atom {
            Atom::Start => {
                return if at == 0 || t.get(at.wrapping_sub(1)) == Some(&'\n') {
                    self.seq(from + 1, t, at, meter)
                } else {
                    Ok(None)
                };
            }
            Atom::End => {
                return if at == t.len() || t.get(at) == Some(&'\n') {
                    self.seq(from + 1, t, at, meter)
                } else {
                    Ok(None)
                };
            }
            _ => {}
        }
        for count in self.span(piece, t, at, meter)? {
            if let Some(end) = self.seq(from + 1, t, at + count, meter)? {
                return Ok(Some(end));
            }
        }
        Ok(None)
    }

    /// Non-overlapping, non-empty matches as UTF-8 byte ranges, leftmost first.
    pub fn find_all(&self, hay: &str) -> Result<Vec<(usize, usize)>, Error> {
        let mut found = Vec::new();
        if self.pieces.is_empty() || hay.is_empty() {
            return Ok(found);
        }
        let t: Vec<char> = hay.chars().collect();
        let mut meter = Meter::new(t.len());
        // Byte offset of every character index plus the end, built once.
        let mut bytes: Vec<usize> = Vec::with_capacity(t.len() + 1);
        let mut byte = 0usize;
        for &c in &t {
            bytes.push(byte);
            byte += c.len_utf8();
        }
        bytes.push(byte);
        let mut at = 0usize;
        while at <= t.len() {
            match self.seq(0, &t, at, &mut meter)? {
                Some(end) if end > at => {
                    found.push((bytes[at], bytes[end]));
                    at = end;
                }
                // Empty matches are skipped, matches never overlap.
                Some(_) | None => at += 1,
            }
        }
        Ok(found)
    }
}

/// Consume one scalar, not a shorthand or the backslash of an escape.
fn class_char(chars: &[char], at: &mut usize) -> Result<char, Error> {
    let c = *chars.get(*at).ok_or(Error::Syntax)?;
    *at += 1;
    if c != '\\' {
        return Ok(c);
    }
    let escaped = *chars.get(*at).ok_or(Error::Syntax)?;
    *at += 1;
    match escaped {
        'n' => Ok('\n'),
        't' => Ok('\t'),
        'r' => Ok('\r'),
        other if other.is_alphanumeric() => Err(Error::Syntax),
        other => Ok(other),
    }
}

/// Parse `[ … ]` starting at `open`; returns the atom and the index after `]`.
fn class(chars: &[char], open: usize) -> Result<(Atom, usize), Error> {
    let mut at = open + 1;
    let negated = chars.get(at) == Some(&'^');
    if negated {
        at += 1;
    }
    let mut ranges = Vec::new();
    // A trailing hyphen is literal, including after a shorthand: `[\d-]`.
    let starts_range = |i: usize| chars.get(i) == Some(&'-') && chars.get(i + 1) != Some(&']');
    while let Some(&c) = chars.get(at) {
        if c == ']' {
            if ranges.is_empty() {
                return Err(Error::Syntax);
            }
            return Ok((Atom::Class(normalize(ranges), negated), at + 1));
        }
        if c == '\\'
            && let Some(&kind @ ('d' | 'w' | 's')) = chars.get(at + 1)
        {
            at += 2;
            if starts_range(at) {
                return Err(Error::Syntax);
            }
            ranges.extend(shorthand(kind));
            continue;
        }
        let from = class_char(chars, &mut at)?;
        let to = if starts_range(at) {
            at += 1;
            class_char(chars, &mut at)?
        } else {
            from
        };
        if from > to {
            return Err(Error::Syntax);
        }
        ranges.push((from, to));
    }
    Err(Error::Syntax)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(pattern: &str, hay: &str) -> Vec<(usize, usize)> {
        Pattern::compile(pattern, true)
            .expect("pattern compiles")
            .find_all(hay)
            .expect("search stays in budget")
    }

    fn texts(pattern: &str, hay: &str) -> Vec<String> {
        find(pattern, hay)
            .into_iter()
            .map(|(a, b)| hay[a..b].to_owned())
            .collect()
    }

    #[test]
    fn literals_keep_utf8_offsets() {
        let hay = "мы привет мир";
        let found = find("привет", hay);
        assert_eq!(found.len(), 1);
        assert_eq!(&hay[found[0].0..found[0].1], "привет");
    }

    #[test]
    fn dot_does_not_cross_a_newline() {
        assert!(find("a.b", "a\nb").is_empty());
        assert_eq!(texts("a.b", "axb"), ["axb"]);
    }

    #[test]
    fn classes_support_ranges_negation_and_shorthands() {
        assert_eq!(texts("[a-c]+", "abcx"), ["abc"]);
        assert_eq!(texts("[^a-c]+", "abcxyz"), ["xyz"]);
        assert_eq!(texts(r"\d+", "x12y345"), ["12", "345"]);
        assert_eq!(texts(r"[\d_]+", "a_1b"), ["_1"]);
        // Non-ASCII ranges must work without any bitmap trick.
        assert_eq!(texts("[абв]+", "где абвгд"), ["абв"]);
        assert_eq!(texts("[а-я]+", "дом 42"), ["дом"]);
        // A negated class written with a shorthand skips whitespace.
        assert_eq!(texts(r"[^\s]+", "ab cd"), ["ab", "cd"]);
    }

    #[test]
    fn class_range_endpoints_must_be_single_characters() {
        for pattern in [
            r"[0-\d]", r"[0-\s]", r"[^0-\w]", r"[0-\D]", r"[0-\q]", r"[\d-9]", r"[0-\]",
        ] {
            assert_eq!(
                Pattern::compile(pattern, true).err(),
                Some(Error::Syntax),
                "{pattern}"
            );
        }
        assert_eq!(texts(r"[\d-]+", "1-2Z"), ["1-2"]);
        assert_eq!(texts(r"[0\-\d]+", "1-2Z"), ["1-2"]);
        assert_eq!(texts(r"[\t-\r]+", "x\t\n\ry"), ["\t\n\r"]);
        assert_eq!(texts(r"[Z-\]]+", "YZ[\\]^"), ["Z[\\]"]);
    }

    #[test]
    fn whitespace_shorthand_covers_line_breaks() {
        assert_eq!(texts(r"\s+", "a\n\tb"), ["\n\t"]);
        assert_eq!(texts(r"\S+", " \r\nxy "), ["xy"]);
    }

    #[test]
    fn greedy_quantifiers_backtrack() {
        assert_eq!(texts("a*b", "aaab"), ["aaab"]);
        assert_eq!(texts(".*c", "abcabc"), ["abcabc"]);
        assert_eq!(texts("a?b", "ab b"), ["ab", "b"]);
    }

    #[test]
    fn anchors_match_line_boundaries() {
        assert_eq!(texts("^cd$", "ab\ncd"), ["cd"]);
        assert_eq!(find("^cd$", "cd"), [(0, 2)]);
        // `^` is a line anchor, not only a text anchor.
        assert_eq!(texts("^b", "a\nb"), ["b"]);
        assert_eq!(texts("b$", "b\na"), ["b"]);
    }

    #[test]
    fn empty_matches_are_skipped_and_matches_never_overlap() {
        assert_eq!(find("a*", "b"), []);
        assert_eq!(texts("aa", "aaaa"), ["aa", "aa"]);
    }

    #[test]
    fn bare_quantifiers_require_an_atom() {
        for pattern in ["*", "+", "?", "*x", "+x", "?x"] {
            assert_eq!(
                Pattern::compile(pattern, true).err(),
                Some(Error::Syntax),
                "{pattern}"
            );
        }
        for pattern in [r"\*", r"\+", r"\?", "[*+?]", "a*"] {
            assert!(Pattern::compile(pattern, true).is_ok(), "{pattern}");
        }
        assert_eq!(texts(r"\*+", "a**b"), ["**"]);
        assert_eq!(texts("[*+?]", "*a+?"), ["*", "+", "?"]);
    }

    #[test]
    fn unsupported_syntax_is_refused() {
        for pattern in [
            "(a)", "a|b", "a{2}", "a**", "^+", "[", "[abc", r"\q", r"[\D]", "[z-a]",
        ] {
            assert_eq!(
                Pattern::compile(pattern, true).err(),
                Some(Error::Syntax),
                "{pattern}"
            );
        }
    }

    #[test]
    fn case_insensitive_classes_never_take_part_of_a_case_mapping() {
        let hits = |pattern, text| {
            Pattern::compile(pattern, false)
                .unwrap()
                .find_all(text)
                .unwrap()
        };
        assert_eq!(hits("[S]", "ßS"), vec![(2, 3)]);
        assert_eq!(hits("[i]", "İi"), vec![(2, 3)]);
        assert_eq!(hits("[^i]", "İi"), vec![(0, 2)]);
        assert_eq!(hits("[İß]", "İß"), vec![(0, 2), (2, 4)]);
        assert_eq!(hits("[ё]", "Ёё"), vec![(0, 2), (2, 4)]);
    }

    #[test]
    fn case_insensitive_folds_single_char_lowercases() {
        let pattern = Pattern::compile("ёж", false).expect("compiles");
        let hay = "ЁЖ ёж";
        let found = pattern.find_all(hay).expect("search");
        assert_eq!(found.len(), 2);
        assert_eq!(&hay[found[1].0..found[1].1], "ёж");
    }

    #[test]
    fn span_only_tries_matched_lengths_and_charges_each_scalar_once() {
        let text = ['!', 'а', 'а', 'а', '!'];
        for (source, at, expected, steps) in [
            ("а+", 0, &[][..], 0),
            ("а*", 0, &[0], 0),
            ("а?", 1, &[1, 0], 1),
            ("а+", 1, &[3, 2, 1], 3),
            ("а*", 1, &[3, 2, 1, 0], 3),
            ("а", text.len(), &[], 0),
        ] {
            let pattern = Pattern::compile(source, true).unwrap();
            let mut meter = Meter {
                steps: 0,
                limit: steps,
            };
            let lengths = pattern
                .span(&pattern.pieces[0], &text, at, &mut meter)
                .unwrap();
            assert!(lengths.eq(expected.iter().copied()), "{source} at {at}");
            assert_eq!(meter.steps, steps);
        }
        let pattern = Pattern::compile("а+", true).unwrap();
        let mut meter = Meter { steps: 0, limit: 2 };
        assert_eq!(
            pattern.span(&pattern.pieces[0], &text, 1, &mut meter).err(),
            Some(Error::Budget)
        );
        assert_eq!(texts("а+а", "ааа!"), ["ааа"]);
    }

    #[test]
    fn exponential_pattern_hits_the_budget_instead_of_hanging() {
        let pattern = Pattern::compile("a*a*a*a*b", true).expect("compiles");
        let hay = "a".repeat(80) + "c";
        assert_eq!(pattern.find_all(&hay).err(), Some(Error::Budget));
    }

    #[test]
    fn a_long_document_with_a_cheap_pattern_stays_in_budget() {
        let hay = "строка текста\n".repeat(5_000);
        let digits = Pattern::compile(r"\d+", true).expect("compiles");
        assert_eq!(digits.find_all(&hay).expect("search"), []);
        let end = Pattern::compile("текста$", true).expect("compiles");
        assert_eq!(end.find_all(&hay).expect("search").len(), 5_000);
    }

    #[test]
    fn no_match_reports_nothing_rather_than_error() {
        assert!(find("zzz", "abc").is_empty());
    }
}
