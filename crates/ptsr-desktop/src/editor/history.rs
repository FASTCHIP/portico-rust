//! Bounded in-memory history of the one draft the editor holds.
//!
//! Nothing is written to disk. The stored text is kept out of every observable
//! surface: it never reaches a log line, a panic message or `Debug` output, so a
//! draft body cannot leak through diagnostics.
use std::fmt;
/// Why a version was captured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reason {
    Opened,
    Saved,
    BeforeMerge,
    MergeApplied,
    Manual,
}
/// Metadata for one stored version. Carries no text, so it is safe to print.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Version {
    pub bytes: usize,
    pub reason: Reason,
}
/// A bounded list of draft versions with one current position.
///
/// `versions` and `reasons` always have the same length, and `position` is
/// `Some` exactly when the history is not empty.
pub(crate) struct DraftHistory {
    versions: Vec<String>,
    reasons: Vec<Reason>,
    position: Option<usize>,
    max_versions: usize,
    max_bytes: usize,
}
impl DraftHistory {
    /// An empty history; `max_versions == 0` or `max_bytes == 0` disables it for
    /// the whole lifetime of the value.
    pub(crate) fn new(max_versions: usize, max_bytes: usize) -> Self {
        Self {
            versions: Vec::new(),
            reasons: Vec::new(),
            position: None,
            max_versions,
            max_bytes,
        }
    }
    /// Store `text` as a new version; `true` only when a version was stored.
    ///
    /// Refused, with the state untouched, when the history is disabled, when the
    /// text alone exceeds `max_bytes`, or when it equals the current version.
    pub(crate) fn record(&mut self, text: &str, reason: Reason) -> bool {
        if self.max_versions == 0 || self.max_bytes == 0 || text.len() > self.max_bytes {
            return false;
        }
        if self.current_text() == Some(text) {
            return false;
        }
        // A new version supersedes everything after the current position: a
        // stale redo tail would otherwise resurrect an abandoned branch.
        if let Some(pos) = self.position {
            self.versions.truncate(pos + 1);
            self.reasons.truncate(pos + 1);
        }
        self.versions.push(text.to_owned());
        self.reasons.push(reason);
        self.position = Some(self.versions.len() - 1);
        let dropped = self.evict();
        // Eviction only removes versions from the front, so indexes shift down by
        // exactly the number removed.
        if let Some(pos) = self.position {
            self.position = Some(pos - dropped.min(pos));
        }
        true
    }
    /// Number of stored versions.
    pub(crate) fn len(&self) -> usize {
        self.versions.len()
    }
    /// Current position, `None` when the history is empty.
    pub(crate) fn position(&self) -> Option<usize> {
        self.position
    }
    /// Metadata of every stored version, in order.
    pub(crate) fn versions(&self) -> Vec<Version> {
        self.versions
            .iter()
            .zip(&self.reasons)
            .map(|(text, reason)| Version {
                bytes: text.len(),
                reason: *reason,
            })
            .collect()
    }
    /// Text at `index`; `None` when out of range.
    pub(crate) fn text(&self, index: usize) -> Option<&str> {
        self.versions.get(index).map(String::as_str)
    }
    /// Text at the current position; `None` when the history is empty.
    pub(crate) fn current_text(&self) -> Option<&str> {
        self.position.and_then(|pos| self.text(pos))
    }
    /// Move one version back and return the new current text; `None` at the
    /// start, and nothing changes then.
    pub(crate) fn undo(&mut self) -> Option<&str> {
        let pos = self.position?;
        if pos == 0 {
            return None;
        }
        self.position = Some(pos - 1);
        self.text(pos - 1)
    }
    /// Move one version forward and return the new current text; `None` at the
    /// end, and nothing changes then.
    pub(crate) fn redo(&mut self) -> Option<&str> {
        let pos = self.position?;
        if pos + 1 >= self.versions.len() {
            return None;
        }
        self.position = Some(pos + 1);
        self.text(pos + 1)
    }
    /// Jump to a stored version; `None` and the position untouched when the
    /// index is out of range.
    pub(crate) fn restore(&mut self, index: usize) -> Option<&str> {
        if index >= self.versions.len() {
            return None;
        }
        self.position = Some(index);
        self.text(index)
    }
    /// Sum of the stored byte lengths.
    pub(crate) fn total_bytes(&self) -> usize {
        self.versions.iter().map(String::len).sum()
    }
    /// Drop oldest versions while the count exceeds `max_versions` and while the
    /// stored bytes exceed `max_bytes`; returns how many were dropped.
    ///
    /// Bounding the byte sum as well as the count keeps a long session from
    /// growing without bound: many small versions would otherwise accumulate
    /// under a generous version cap. The newest version is never dropped, and
    /// `record` has already refused a single text larger than `max_bytes`, so the
    /// byte loop always stops with at least one version left.
    fn evict(&mut self) -> usize {
        let before = self.versions.len();
        while self.versions.len() > self.max_versions {
            self.versions.remove(0);
            self.reasons.remove(0);
        }
        let mut total = self.total_bytes();
        while total > self.max_bytes && self.versions.len() > 1 {
            total -= self.versions.remove(0).len();
            self.reasons.remove(0);
        }
        before - self.versions.len()
    }
}
/// Counts only: the draft text must never appear in formatted output.
impl fmt::Debug for DraftHistory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DraftHistory")
            .field("len", &self.versions.len())
            .field("position", &self.position)
            .field("total_bytes", &self.total_bytes())
            .finish()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn empty_history_has_nothing_to_move() {
        let mut h = DraftHistory::new(4, 64);
        assert_eq!(h.len(), 0);
        assert_eq!(h.position(), None);
        assert_eq!(h.current_text(), None);
        assert_eq!(h.undo(), None);
        assert_eq!(h.redo(), None);
        assert_eq!(h.restore(0), None);
        assert_eq!(h.total_bytes(), 0);
        assert!(h.versions().is_empty());
    }
    #[test]
    fn disabled_history_refuses_every_record() {
        assert!(!DraftHistory::new(0, 64).record("x", Reason::Manual));
        assert!(!DraftHistory::new(4, 0).record("x", Reason::Manual));
        assert!(!DraftHistory::new(0, 0).record("", Reason::Manual));
    }
    #[test]
    fn a_text_over_the_byte_limit_is_refused() {
        let mut h = DraftHistory::new(4, 4);
        assert!(!h.record("hello", Reason::Saved));
        assert_eq!(h.len(), 0);
        assert!(h.record("abcd", Reason::Saved));
        assert_eq!(h.current_text(), Some("abcd"));
    }
    #[test]
    fn repeating_the_current_text_is_refused() {
        let mut h = DraftHistory::new(4, 64);
        assert!(h.record("same", Reason::Opened));
        assert!(!h.record("same", Reason::Saved));
        assert_eq!(h.len(), 1);
        assert_eq!(h.position(), Some(0));
    }
    #[test]
    fn undo_and_redo_walk_without_losing_versions() {
        let mut h = DraftHistory::new(4, 64);
        for (text, reason) in [
            ("v1", Reason::Opened),
            ("v2", Reason::Manual),
            ("v3", Reason::Saved),
        ] {
            assert!(h.record(text, reason));
        }
        assert_eq!(h.position(), Some(2));
        assert_eq!(h.undo(), Some("v2"));
        assert_eq!(h.undo(), Some("v1"));
        assert_eq!(h.undo(), None);
        assert_eq!(h.position(), Some(0));
        assert_eq!(h.redo(), Some("v2"));
        assert_eq!(h.redo(), Some("v3"));
        assert_eq!(h.redo(), None);
        assert_eq!(h.len(), 3);
    }
    #[test]
    fn record_after_undo_drops_the_redo_tail() {
        let mut h = DraftHistory::new(8, 64);
        for text in ["v1", "v2", "v3"] {
            assert!(h.record(text, Reason::Manual));
        }
        assert_eq!(h.undo(), Some("v2"));
        assert!(h.record("v2b", Reason::Manual));
        assert_eq!(h.position(), Some(2));
        assert_eq!(h.len(), 3);
        assert_eq!(h.redo(), None);
        assert_eq!(h.current_text(), Some("v2b"));
    }
    #[test]
    fn the_oldest_version_is_evicted_at_the_count_limit() {
        let mut h = DraftHistory::new(2, 64);
        for text in ["a", "b", "c"] {
            assert!(h.record(text, Reason::Manual));
        }
        assert_eq!(h.len(), 2);
        assert_eq!(h.position(), Some(1));
        assert_eq!(h.current_text(), Some("c"));
        assert_eq!(h.text(0), Some("b"));
        assert_eq!(h.undo(), Some("b"));
        assert_eq!(h.undo(), None);
    }
    #[test]
    fn the_byte_sum_eviction_keeps_the_newest_version_current() {
        let mut h = DraftHistory::new(10, 10);
        assert!(h.record("aaaa", Reason::Manual));
        assert!(h.record("bbbb", Reason::Manual));
        assert!(h.record("cccc", Reason::Manual));
        // Three four-byte versions exceed ten bytes: the oldest two go, the last
        // two stay and the newest one is still current.
        assert_eq!(h.len(), 2);
        assert_eq!(h.total_bytes(), 8);
        assert_eq!(h.current_text(), Some("cccc"));
        assert_eq!(h.position(), Some(1));
        assert_eq!(h.text(0), Some("bbbb"));
    }
    #[test]
    fn restore_out_of_range_leaves_the_position_alone() {
        let mut h = DraftHistory::new(4, 64);
        assert!(h.record("x", Reason::Manual));
        assert!(h.record("y", Reason::Manual));
        assert_eq!(h.restore(9), None);
        assert_eq!(h.position(), Some(1));
        assert_eq!(h.restore(0), Some("x"));
        assert_eq!(h.position(), Some(0));
    }
    #[test]
    fn versions_report_size_and_reason_in_order() {
        let mut h = DraftHistory::new(4, 64);
        assert!(h.record("ab", Reason::Opened));
        assert!(h.record("abcd", Reason::MergeApplied));
        assert_eq!(
            h.versions(),
            [
                Version {
                    bytes: 2,
                    reason: Reason::Opened
                },
                Version {
                    bytes: 4,
                    reason: Reason::MergeApplied
                }
            ]
        );
    }
    #[test]
    fn debug_output_never_contains_text() {
        let mut h = DraftHistory::new(4, 64);
        assert!(h.record("secret_payload", Reason::Manual));
        let shown = format!("{h:?}");
        assert!(!shown.contains("secret_payload"));
        assert!(shown.contains("total_bytes"));
        assert!(shown.contains("len"));
    }
}
