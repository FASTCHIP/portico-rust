//! Bounded version history for one open document (plan item 6.4, edit history).
//! Versions live in memory only: nothing is written to disk, and no content is
//! ever printed, formatted or logged.
use std::fmt;
/// A bounded, in-memory version history with undo, redo and restore.
///
/// An empty history is also produced by `max_versions == 0` or `max_bytes == 0`;
/// recording is then refused for the whole lifetime of the value.
pub struct History {
    versions: Vec<String>,
    position: Option<usize>,
    max_versions: usize,
    max_bytes: usize,
}
impl History {
    /// `max_versions` and `max_bytes` bound the stored versions, not their count
    /// of characters.
    pub fn new(max_versions: usize, max_bytes: usize) -> Self {
        Self {
            versions: Vec::new(),
            position: None,
            max_versions,
            max_bytes,
        }
    }
    /// `true` only when the version was added. Refused (state unchanged) when the
    /// history is disabled, the text exceeds `max_bytes`, or the text equals the
    /// current version. A successful record drops the redo tail.
    pub fn record(&mut self, text: &str) -> bool {
        if self.max_versions == 0 || self.max_bytes == 0 || text.len() > self.max_bytes {
            return false;
        }
        if self.current().is_some_and(|cur| cur == text) {
            return false;
        }
        if let Some(pos) = self.position {
            self.versions.truncate(pos + 1);
        }
        self.versions.push(text.to_owned());
        while self.versions.len() > self.max_versions {
            self.versions.remove(0);
        }
        self.position = Some(self.versions.len().saturating_sub(1));
        true
    }
    /// The version at the current position; `None` when empty.
    pub fn current(&self) -> Option<&str> {
        self.position
            .and_then(|pos| self.versions.get(pos))
            .map(String::as_str)
    }
    /// Move one version back and return the new current version.
    pub fn undo(&mut self) -> Option<&str> {
        let pos = self.position?;
        if pos == 0 {
            return None;
        }
        self.position = Some(pos - 1);
        self.current()
    }
    /// Move one version forward and return the new current version.
    pub fn redo(&mut self) -> Option<&str> {
        let pos = self.position?;
        if pos + 1 >= self.versions.len() {
            return None;
        }
        self.position = Some(pos + 1);
        self.current()
    }
    /// Jump to `index` without changing the stored versions; `None` when the
    /// index is out of range, and the position is then left untouched.
    pub fn restore(&mut self, index: usize) -> Option<&str> {
        if index >= self.versions.len() {
            return None;
        }
        self.position = Some(index);
        self.current()
    }
    /// Number of stored versions.
    pub fn len(&self) -> usize {
        self.versions.len()
    }
    /// Always false for an empty history; kept so `len()` has a companion.
    pub fn is_empty(&self) -> bool {
        self.versions.is_empty()
    }
    /// Current position, `None` when empty.
    pub fn position(&self) -> Option<usize> {
        self.position
    }
}
/// Prints counts only: version text must never reach a log line or a panic message.
impl fmt::Debug for History {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let bytes: usize = self.versions.iter().map(String::len).sum();
        f.debug_struct("History")
            .field("len", &self.versions.len())
            .field("position", &self.position)
            .field("total_bytes", &bytes)
            .finish()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn empty_history_has_no_current_version() {
        let mut h = History::new(4, 64);
        assert!(h.is_empty());
        assert_eq!(h.len(), 0);
        assert_eq!(h.current(), None);
        assert_eq!(h.position(), None);
        assert_eq!(h.undo(), None);
        assert_eq!(h.redo(), None);
        assert_eq!(h.restore(0), None);
    }
    #[test]
    fn disabled_history_refuses_every_record() {
        assert!(!History::new(0, 64).record("hello"));
        assert!(!History::new(4, 0).record("hello"));
        assert!(!History::new(0, 0).record(""));
    }
    #[test]
    fn text_over_the_byte_limit_is_refused() {
        let mut h = History::new(4, 5);
        assert!(!h.record("toolong"));
        assert!(h.is_empty());
        assert!(h.record("abcde"));
        assert_eq!(h.current(), Some("abcde"));
    }
    #[test]
    fn repeating_the_current_version_is_refused() {
        let mut h = History::new(4, 64);
        assert!(h.record("aaa"));
        assert!(!h.record("aaa"));
        assert_eq!(h.len(), 1);
        assert_eq!(h.position(), Some(0));
    }
    #[test]
    fn undo_and_redo_navigate_without_losing_versions() {
        let mut h = History::new(4, 64);
        for text in ["v1", "v2", "v3"] {
            assert!(h.record(text));
        }
        assert_eq!(h.current(), Some("v3"));
        assert_eq!(h.undo(), Some("v2"));
        assert_eq!(h.undo(), Some("v1"));
        assert_eq!(h.undo(), None);
        assert_eq!(h.redo(), Some("v2"));
        assert_eq!(h.redo(), Some("v3"));
        assert_eq!(h.redo(), None);
        assert_eq!(h.len(), 3);
    }
    #[test]
    fn record_after_undo_drops_the_redo_tail() {
        let mut h = History::new(8, 64);
        for text in ["v1", "v2", "v3"] {
            assert!(h.record(text));
        }
        assert_eq!(h.undo(), Some("v2"));
        assert!(h.record("v2b"));
        assert_eq!(h.current(), Some("v2b"));
        assert_eq!(h.len(), 3);
        assert_eq!(h.position(), Some(2));
        assert_eq!(h.redo(), None);
        assert_eq!(h.undo(), Some("v2"));
    }
    #[test]
    fn the_oldest_version_is_evicted_at_the_limit() {
        let mut h = History::new(2, 64);
        for text in ["a", "b", "c"] {
            assert!(h.record(text));
        }
        assert_eq!(h.len(), 2);
        assert_eq!(h.position(), Some(1));
        assert_eq!(h.current(), Some("c"));
        assert_eq!(h.undo(), Some("b"));
        assert_eq!(h.undo(), None);
    }
    #[test]
    fn restore_stays_inside_the_stored_versions() {
        let mut h = History::new(4, 64);
        assert!(h.record("x"));
        assert!(h.record("y"));
        assert_eq!(h.restore(9), None);
        assert_eq!(h.position(), Some(1));
        assert_eq!(h.restore(0), Some("x"));
        assert_eq!(h.position(), Some(0));
        assert_eq!(h.restore(1), Some("y"));
    }
    #[test]
    fn debug_output_never_contains_text() {
        let mut h = History::new(4, 64);
        assert!(h.record("secret_payload"));
        assert!(h.record("another_secret"));
        let shown = format!("{h:?}");
        assert!(!shown.contains("secret_payload"));
        assert!(!shown.contains("another_secret"));
        assert!(shown.contains("total_bytes"));
    }
}
