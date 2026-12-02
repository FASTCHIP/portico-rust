//! Incremental literal search over decoded VT cells, including scrollback and soft wraps.
use std::collections::VecDeque;
const HIT_LIMIT: usize = 4096;
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) struct Pos(pub usize, pub u16);
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct Hit {
    pub start: Pos,
    pub end: Pos,
} // Inclusive physical cell endpoints.
struct Scan {
    needle: Vec<char>,
    failure: Vec<usize>,
    at: usize,
    seen: VecDeque<(Pos, Pos)>,
    line: usize,
    history: usize,
    rows: u16,
    cols: u16,
}
impl Scan {
    fn new(s: &str, screen: &vt100::Screen) -> Self {
        let needle: Vec<_> = s.chars().flat_map(char::to_lowercase).collect();
        let mut failure = vec![0; needle.len()];
        let mut k = 0;
        for i in 1..needle.len() {
            while k > 0 && needle[i] != needle[k] {
                k = failure[k - 1]
            }
            if needle[i] == needle[k] {
                k += 1;
            }
            failure[i] = k;
        }
        let (rows, cols) = screen.size();
        Self {
            needle,
            failure,
            at: 0,
            seen: VecDeque::new(),
            line: 0,
            history: screen.scrollback_len(),
            rows: rows.get(),
            cols: cols.get(),
        }
    }
    fn feed(&mut self, c: char, from: Pos, to: Pos, hits: &mut Vec<Hit>) {
        for c in c.to_lowercase() {
            if self.seen.len() == self.needle.len() {
                self.seen.pop_front();
            }
            self.seen.push_back((from, to));
            while self.at > 0 && self.needle[self.at] != c {
                self.at = self.failure[self.at - 1];
            }
            if self.needle[self.at] == c {
                self.at += 1;
            }
            if self.at == self.needle.len() {
                let start = self.seen.front().expect("full needle").0;
                hits.push(Hit { start, end: to });
                self.at = 0;
                self.seen.clear();
            }
        }
    }
    fn row(&mut self, screen: &mut vt100::Screen, hits: &mut Vec<Hit>) {
        // The public VT API uses viewport-relative cell coordinates. Restore the user's viewport after each batch.
        let line = self.line;
        let origin = line.min(self.history);
        screen.set_scrollback(self.history - origin);
        let visible = (line - origin) as u16;
        let last = (0..self.cols).rev().find(|&col| {
            screen
                .cell(visible, col)
                .is_some_and(|c| c.has_contents() || c.is_wide_continuation())
        });
        if let Some(last) = last {
            for col in 0..=last {
                if hits.len() >= HIT_LIMIT {
                    break;
                }
                let Some(cell) = screen.cell(visible, col) else {
                    continue;
                };
                if cell.is_wide_continuation() {
                    continue;
                }
                let start = Pos(line, col);
                let end = Pos(line, col.saturating_add(u16::from(cell.is_wide())));
                if cell.has_contents() {
                    for c in cell.contents().chars() {
                        self.feed(c, start, end, hits);
                        if hits.len() >= HIT_LIMIT {
                            break;
                        }
                    }
                } else {
                    self.feed(' ', start, end, hits);
                }
            }
        }
        if !screen.row_wrapped(visible) {
            self.at = 0;
            self.seen.clear();
        }
        self.line += 1;
    }
}
#[derive(Default)]
pub(crate) struct Find {
    pub query: String,
    pub autofocus: bool,
    rev: Option<u64>,
    job: Option<Scan>,
    pub hits: Vec<Hit>,
    pub index: usize,
    pub capped: bool,
}
impl Find {
    pub fn permitted(&self) -> bool {
        !self.query.is_empty() && self.query.chars().take(257).count() <= 256
    }
    pub fn clear(&mut self) {
        self.job = None;
        self.rev = None;
        self.hits.clear();
        self.index = 0;
        self.capped = false;
    }
    pub fn start(&mut self, screen: &vt100::Screen, rev: u64) {
        self.clear();
        if self.permitted() {
            self.job = Some(Scan::new(&self.query, screen));
            self.rev = Some(rev);
        }
    }
    pub fn busy(&self) -> bool {
        self.job.is_some()
    }
    pub fn done(&self) -> bool {
        self.rev.is_some() && !self.busy()
    }
    pub fn active(&self) -> Option<Hit> {
        if self.done() {
            self.hits.get(self.index).copied()
        } else {
            None
        }
    }
    pub fn step(&mut self, back: bool) {
        let n = self.hits.len();
        if self.done() && n > 0 {
            self.index = if back {
                (self.index + n - 1) % n
            } else {
                (self.index + 1) % n
            };
        }
    }
    pub fn advance(&mut self, screen: &mut vt100::Screen, rev: u64, budget: usize) -> bool {
        if self.rev.is_some_and(|v| v != rev) {
            self.clear();
            return false;
        }
        let Some(scan) = &mut self.job else {
            return false;
        };
        let old = screen.scrollback();
        let end = scan.history + usize::from(scan.rows);
        let stop = (scan.line + budget).min(end);
        let clock = std::time::Instant::now();
        while scan.line < stop && self.hits.len() < HIT_LIMIT {
            scan.row(screen, &mut self.hits);
            if clock.elapsed() > std::time::Duration::from_millis(4) {
                break;
            }
        }
        screen.set_scrollback(old);
        if scan.line >= end || self.hits.len() >= HIT_LIMIT {
            self.capped = self.hits.len() >= HIT_LIMIT;
            self.job = None;
            return true;
        }
        false
    }
    pub fn paint_hit(&self, p: Pos) -> Option<bool> {
        if !self.done() {
            return None;
        }
        let i = self.hits.partition_point(|h| h.end < p);
        self.hits
            .get(i)
            .filter(|h| h.start <= p && p <= h.end)
            .map(|_| i == self.index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vt::Terminal;
    fn completed(t: &mut Terminal, needle: &str) -> Find {
        let mut f = Find {
            query: needle.into(),
            ..Default::default()
        };
        f.start(t.screen(), t.revision());
        while f.busy() {
            let rev = t.revision();
            f.advance(t.screen_mut(), rev, 1);
        }
        f
    }
    #[test]
    fn search_decoded_history_crosses_soft_wraps_not_line_breaks() {
        let mut t = Terminal::new(5, 2, 64);
        t.process("abcЖж接口zz\r\n123\r\n456\r\n123\r\n456".as_bytes());
        let f = completed(&mut t, "ЖЖ接");
        assert_eq!(f.hits.len(), 1);
        let h = f.hits[0];
        assert_eq!(h.start, Pos(0, 3));
        assert!(h.end.0 > h.start.0);
        let f = completed(&mut t, "3456");
        assert!(f.hits.is_empty());
        let mut f = completed(&mut t, "123");
        assert_eq!(f.hits.len(), 2);
        let a = f.active();
        f.step(false);
        assert_ne!(a, f.active());
        f.step(true);
        assert_eq!(a, f.active());
        assert_eq!(t.screen().scrollback(), 0);
    }
    #[test]
    fn search_stops_on_revision_change_and_never_resurrects_erased_output() {
        let mut t = Terminal::new(12, 2, 32);
        t.process(b"\x1b[31mALPHA\x1b[0m\r\nold\r\nlast");
        let mut f = Find {
            query: "alpha".into(),
            ..Find::default()
        };
        f.start(t.screen(), t.revision());
        let rev = t.revision();
        f.advance(t.screen_mut(), rev, 1);
        t.process(b"\x1b[2J\x1b[3J");
        let rev = t.revision();
        f.advance(t.screen_mut(), rev, 1);
        assert!(!f.busy() && f.active().is_none());
        assert!(completed(&mut t, "alpha").hits.is_empty());
    }
    #[test]
    fn bounded_search_does_not_change_live_cursor_or_leak_terminal_control_bytes() {
        let mut t = Terminal::new(40, 2, 200);
        for _ in 0..120 {
            t.process(b"word word\r\n");
        }
        t.scroll = 20;
        t.apply_scroll();
        let f = completed(&mut t, "word");
        assert_eq!(f.hits.len(), 240);
        assert_eq!(t.screen().scrollback(), 20);
        assert_eq!(t.process(b"\x1b[5n"), b"\x1b[0n");
        assert!(completed(&mut t, "[5n").hits.is_empty());
    }
}
