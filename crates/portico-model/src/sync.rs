//! Contract of a confirmed, one-directional upload of the names a comparison
//! reported as existing only on the local side (plan item 6.3, synchronisation).
//!
//! A comparison is read-only and its answer is a snapshot. Synchronisation is
//! the only step that writes, and only after the user confirmed the exact
//! names it showed: every name is created anew, nothing already on the server
//! is overwritten, nothing is deleted, and a name the server gained after the
//! snapshot is refused instead of being merged into. This module holds only
//! the vocabulary shared by the transport and the window; the planner lives in
//! `portico-ssh` next to the listings it reads, and nothing here performs I/O.

/// Why one confirmed name was not sent. A refusal always travels with its
/// name, so the user sees which row stayed behind and why.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// Not a portable single name: empty, a separator, `.`/`..`, NUL, or a
    /// name the destination file system would spell differently.
    UnsafeName,
    /// The local entry is gone, or its metadata cannot be read.
    MissingLocal,
    /// A symbolic link, device or socket on the local side. Its target is
    /// never read: a link would let one confirmation leave the chosen folder.
    NotAFileOrFolder,
    /// The server already has an entry with this name, including one that
    /// differs only by case. The confirmed preview is stale; the entry is
    /// never replaced or merged into.
    AppearedRemotely,
    /// The same name was confirmed twice.
    Duplicate,
    /// More names than one confirmation may carry.
    TooMany,
}

/// One confirmed name that may be sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Publish one local regular file into the remote folder.
    File { name: String },
    /// Create one remote folder and publish the local folder's tree into it.
    Folder { name: String },
}

/// What one synchronisation actually did. Every number counts only what the
/// server confirmed, so a run stopped by an error still reports real progress.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Report {
    pub files: usize,
    pub dirs: usize,
    pub bytes: u64,
    pub refused: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_report_starts_empty_and_only_counts_what_was_confirmed() {
        let empty = Report::default();
        assert_eq!(
            (empty.files, empty.dirs, empty.bytes, empty.refused),
            (0, 0, 0, 0)
        );
    }

    #[test]
    fn refusals_are_distinct_so_a_message_cannot_be_ambiguous() {
        let all = [
            Refusal::UnsafeName,
            Refusal::MissingLocal,
            Refusal::NotAFileOrFolder,
            Refusal::AppearedRemotely,
            Refusal::Duplicate,
            Refusal::TooMany,
        ];
        let mut codes: Vec<String> = all.iter().map(|r| format!("{r:?}")).collect();
        codes.sort();
        let count = codes.len();
        codes.dedup();
        assert_eq!(codes.len(), count);
    }
}
