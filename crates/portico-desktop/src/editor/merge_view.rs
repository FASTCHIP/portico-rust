//! Pure state of a three-version save-conflict view: the opened base text, the
//! local draft and the current server text, split into the blocks both sides
//! changed. No egui and no I/O here; `editor.rs` draws this and writes the
//! result back into the draft.
//!
//! The editor removes the BOM and normalises uniform CRLF. Mixed endings
//! remain literal in the draft and must survive outside replaced blocks.
use portico_model::ConflictBlock;
/// Which side wins one conflict block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Side {
    #[default]
    Local,
    Remote,
}
/// The three texts as lines, the conflict blocks and one choice per block.
pub(crate) struct MergeView {
    base: Vec<String>,
    local: Vec<String>,
    remote: Vec<String>,
    blocks: Vec<ConflictBlock>,
    choices: Vec<Side>,
    /// Only relevant to the combination that failed to apply.
    pub(super) over_limit: bool,
    /// Keep a local final newline if at least one line survives.
    local_trailing_nl: bool,
}
impl MergeView {
    /// `None` when a block does not fit its own text or the blocks are not
    /// ascending and disjoint in all three coordinate spaces: a wrong comparison
    /// is worse than none.
    pub(crate) fn new(
        base: &str,
        local: &str,
        remote: &str,
        blocks: Vec<ConflictBlock>,
    ) -> Option<Self> {
        let base_lines: Vec<String> = base.lines().map(String::from).collect();
        // Keep the CR of mixed endings in the draft: lines() would silently
        // rewrite untouched CRLF lines to LF when we join the result.
        let local_lines: Vec<String> = local.split_terminator('\n').map(String::from).collect();
        let remote_lines: Vec<String> = remote.lines().map(String::from).collect();
        let fits = |r: (u32, u32), len: usize| r.0 <= r.1 && (r.1 as usize) <= len;
        for b in &blocks {
            if !fits(b.base, base_lines.len())
                || !fits(b.local, local_lines.len())
                || !fits(b.remote, remote_lines.len())
            {
                return None;
            }
        }
        // Local spans are checked on their own: earlier edits make them differ
        // from the base spans, and an overlap would corrupt the rebuild.
        let ordered = |f: fn(&ConflictBlock) -> (u32, u32)| {
            blocks.windows(2).all(|w| f(&w[0]).1 <= f(&w[1]).0)
        };
        if !ordered(|b| b.base) || !ordered(|b| b.local) || !ordered(|b| b.remote) {
            return None;
        }
        let choices = vec![Side::Local; blocks.len()];
        Some(Self {
            base: base_lines,
            local: local_lines,
            remote: remote_lines,
            blocks,
            choices,
            over_limit: false,
            local_trailing_nl: local.ends_with('\n'),
        })
    }
    /// The conflict blocks in ascending base order.
    pub(crate) fn blocks(&self) -> &[ConflictBlock] {
        &self.blocks
    }
    /// Lines of block `i` on the base text; empty for an out-of-range index.
    pub(crate) fn base_lines(&self, i: usize) -> &[String] {
        self.blocks
            .get(i)
            .map_or(&[], |b| &self.base[b.base.0 as usize..b.base.1 as usize])
    }
    /// Lines of block `i` on the local text; empty for an out-of-range index.
    pub(crate) fn local_lines(&self, i: usize) -> &[String] {
        self.blocks
            .get(i)
            .map_or(&[], |b| &self.local[b.local.0 as usize..b.local.1 as usize])
    }
    /// Lines of block `i` on the server text; empty for an out-of-range index.
    pub(crate) fn remote_lines(&self, i: usize) -> &[String] {
        self.blocks.get(i).map_or(&[], |b| {
            &self.remote[b.remote.0 as usize..b.remote.1 as usize]
        })
    }
    /// Current choice for block `i`; `Local` for an out-of-range index.
    pub(crate) fn choice(&self, i: usize) -> Side {
        self.choices.get(i).copied().unwrap_or_default()
    }
    /// Choose a side for block `i`; an out-of-range index is a no-op.
    pub(crate) fn choose(&mut self, i: usize, side: Side) {
        if let Some(slot) = self.choices.get_mut(i)
            && *slot != side
        {
            *slot = side;
            self.over_limit = false;
        }
    }
    pub(crate) fn choose_all(&mut self, side: Side) {
        if self.choices.iter().any(|&old| old != side) {
            self.choices.fill(side);
            self.over_limit = false;
        }
    }
    /// How many blocks currently resolve to the server side.
    pub(crate) fn remote_count(&self) -> usize {
        self.choices.iter().filter(|s| **s == Side::Remote).count()
    }
    /// `(taken from the server, total blocks)`.
    pub(crate) fn summary(&self) -> (usize, usize) {
        (self.remote_count(), self.blocks.len())
    }
    /// The local text with every server-chosen local span replaced by the
    /// server lines. Everything outside the blocks is untouched, and the
    /// trailing newline of the local text is preserved exactly.
    pub(crate) fn merged(&self) -> String {
        let mut out: Vec<&str> = Vec::with_capacity(self.local.len());
        let mut cursor = 0usize;
        for (i, block) in self.blocks.iter().enumerate() {
            let start = block.local.0 as usize;
            let end = block.local.1 as usize;
            out.extend(self.local[cursor..start].iter().map(String::as_str));
            if self.choice(i) == Side::Remote {
                let (rs, re) = (block.remote.0 as usize, block.remote.1 as usize);
                out.extend(self.remote[rs..re].iter().map(String::as_str));
            } else {
                out.extend(self.local[start..end].iter().map(String::as_str));
            }
            cursor = end;
        }
        out.extend(self.local[cursor..].iter().map(String::as_str));
        let mut text = out.join("\n");
        // Both [] and [""] join to "". Only the retained blank line needs
        // its terminator; deleting every line must not leave a phantom line.
        if !out.is_empty() && self.local_trailing_nl {
            text.push('\n');
        }
        text
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn block(base: (u32, u32), local: (u32, u32), remote: (u32, u32)) -> ConflictBlock {
        ConflictBlock {
            base,
            local,
            remote,
        }
    }
    #[test]
    fn merge_deleting_every_line_differs_from_retaining_one_blank_line() {
        for (server, count, expected) in [("", 0, ""), ("\n", 1, "\n"), ("new\n", 1, "new\n")] {
            let mut view = MergeView::new(
                "base\n",
                "mine\n",
                server,
                vec![block((0, 1), (0, 1), (0, count))],
            )
            .unwrap();
            view.choose_all(Side::Remote);
            assert_eq!(view.merged().as_bytes(), expected.as_bytes());
            view.choose_all(Side::Local);
            assert_eq!(view.merged(), "mine\n");
        }
    }
    #[test]
    fn all_local_returns_local_verbatim() {
        for local in ["a\nb\n", "a\nb", "", "\n", "x\n\ny\n", "tail\n\n"] {
            let view = MergeView::new(local, local, local, Vec::new()).expect("valid view");
            assert_eq!(view.merged(), local, "local {local:?}");
        }
    }
    #[test]
    fn all_remote_takes_every_block() {
        let base = "a\nb\nc\nd\ne";
        let local = "a\nB\nc\nd\nE";
        let remote = "a\nX\nc\nd\nY";
        let blocks = vec![block((1, 2), (1, 2), (1, 2)), block((4, 5), (4, 5), (4, 5))];
        let mut view = MergeView::new(base, local, remote, blocks).expect("valid view");
        assert_eq!(view.merged(), local);
        view.choose_all(Side::Remote);
        assert_eq!(view.remote_count(), 2);
        assert_eq!(view.merged(), "a\nX\nc\nd\nY");
        view.choose(0, Side::Local);
        assert_eq!(view.merged(), "a\nB\nc\nd\nY");
        assert_eq!(view.summary(), (1, 2));
    }
    #[test]
    fn insertion_block_only_inserts() {
        let local = "a\nb\nc";
        let remote = "a\nX\nY\nb\nc";
        let blocks = vec![block((1, 1), (1, 1), (1, 3))];
        let mut view = MergeView::new(local, local, remote, blocks).expect("valid view");
        assert_eq!(view.merged(), local);
        view.choose(0, Side::Remote);
        assert_eq!(view.merged(), remote);
    }
    #[test]
    fn deletion_block_removes_local_lines() {
        let base = "a\nb\nc\nd";
        let local = "a\nB\nC\nD";
        let remote = "a\nD";
        let blocks = vec![block((1, 3), (1, 3), (1, 1))];
        let mut view = MergeView::new(base, local, remote, blocks).expect("valid view");
        assert_eq!(view.merged(), local);
        view.choose(0, Side::Remote);
        assert_eq!(view.merged(), remote);
    }
    #[test]
    fn trailing_newline_is_preserved_both_ways() {
        let remote = "x\nz";
        let blocks = vec![block((1, 2), (1, 2), (1, 2))];
        let mut with = MergeView::new("x\ny", "x\ny\n", remote, blocks.clone()).expect("valid");
        with.choose(0, Side::Remote);
        assert_eq!(with.merged(), "x\nz\n");
        let mut without = MergeView::new("x\ny", "x\ny", remote, blocks).expect("valid");
        without.choose(0, Side::Remote);
        assert_eq!(without.merged(), "x\nz");
    }
    #[test]
    fn lone_newline_keeps_its_blank_line() {
        // The local text is one empty terminated line, so the server line is
        // inserted above it and the blank line stays: "server\n\n". An empty
        // join must not be read as "the text had no trailing newline".
        let blocks = vec![block((0, 0), (0, 0), (0, 1))];
        let mut view = MergeView::new("", "\n", "server\n", blocks).expect("valid view");
        assert_eq!(view.merged(), "\n");
        view.choose(0, Side::Remote);
        assert_eq!(view.merged(), "server\n\n");
    }
    #[test]
    fn out_of_bounds_or_unsorted_blocks_are_refused() {
        let text = "a\nb\nc";
        let past_remote = vec![block((0, 1), (0, 1), (0, 99))];
        assert!(MergeView::new(text, text, text, past_remote).is_none());
        let past_local = vec![block((0, 1), (0, 9), (0, 1))];
        assert!(MergeView::new(text, text, text, past_local).is_none());
        let inverted = vec![block((2, 1), (0, 1), (0, 1))];
        assert!(MergeView::new(text, text, text, inverted).is_none());
        let unsorted = vec![block((2, 3), (2, 3), (2, 3)), block((0, 1), (0, 1), (0, 1))];
        assert!(MergeView::new(text, text, text, unsorted).is_none());
        let overlapping_local = vec![block((0, 1), (0, 2), (0, 1)), block((1, 2), (1, 3), (1, 2))];
        assert!(MergeView::new(text, text, text, overlapping_local).is_none());
        let valid = vec![block((0, 1), (0, 1), (0, 1))];
        assert!(MergeView::new(text, text, text, valid).is_some());
    }
    #[test]
    fn remote_ranges_cannot_repeat_or_reorder_server_lines() {
        let build = |first, second| {
            let blocks = vec![block((0, 1), (0, 1), first), block((1, 2), (1, 2), second)];
            MergeView::new("a\nb", "A\nB", "X\nY\nZ", blocks)
        };
        assert!(build((0, 2), (1, 3)).is_none());
        assert!(build((2, 3), (0, 1)).is_none());
        for (second, expected) in [((1, 3), "X\nY\nZ"), ((1, 1), "X")] {
            let mut view = build((0, 1), second).expect("adjacent ranges");
            view.choose_all(Side::Remote);
            assert_eq!(view.merged(), expected);
        }
    }
    #[test]
    fn empty_blocks_keep_the_local_text() {
        let text = "hello\nworld";
        let view = MergeView::new(text, text, text, Vec::new()).expect("valid view");
        assert_eq!(view.merged(), text);
        assert_eq!(view.summary(), (0, 0));
        assert!(view.blocks().is_empty());
    }
    #[test]
    fn out_of_range_index_is_not_a_panic() {
        let blocks = vec![block((1, 2), (1, 2), (1, 2))];
        let mut view = MergeView::new("a\nb", "a\nb", "a\nc", blocks).expect("valid view");
        assert_eq!(view.choice(99), Side::Local);
        view.choose(99, Side::Remote);
        assert_eq!(view.remote_count(), 0);
        assert!(view.local_lines(99).is_empty());
        assert!(view.base_lines(99).is_empty());
        assert!(view.remote_lines(99).is_empty());
    }
    #[test]
    fn block_lines_show_each_side() {
        let blocks = vec![block((1, 2), (1, 2), (1, 3))];
        let view = MergeView::new("a\nb", "a\nB", "a\nx\ny", blocks).expect("valid view");
        assert_eq!(view.base_lines(0), ["b"]);
        assert_eq!(view.local_lines(0), ["B"]);
        assert_eq!(view.remote_lines(0), ["x", "y"]);
    }
    #[test]
    fn choose_all_then_back_to_local() {
        let local = "a\nB\nc";
        let blocks = vec![block((1, 2), (1, 2), (1, 2))];
        let mut view = MergeView::new("a\nb\nc", local, "a\nX\nc", blocks).expect("valid view");
        view.choose_all(Side::Remote);
        assert_eq!(view.merged(), "a\nX\nc");
        view.choose_all(Side::Local);
        assert_eq!(view.remote_count(), 0);
        assert_eq!(view.merged(), local);
    }
}
