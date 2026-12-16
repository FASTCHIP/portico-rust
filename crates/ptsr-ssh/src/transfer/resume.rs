//! Pure planning for an interrupted SFTP download ("докачка", plan item 6.3).
//!
//! The transport opens the remote file, learns its size once, and then asks
//! this module what to do with a local partial file. Nothing here performs
//! I/O, dials or reads configuration: the caller does that and merely turns
//! the answer into actions.
//!
//! The central rule is that a local file which is longer than the remote one
//! is never appended to: appending would splice two different files together.
//! A shorter local file is only used when the caller itself created it for
//! this very transfer, which is the caller's responsibility, not this one's.

/// What to do with a partially transferred file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resume {
    /// No usable partial file: start from zero and truncate the local file.
    Restart,
    /// Keep the first `n` local bytes already on disk and ask for the rest.
    AppendFrom(u64),
    /// The local file already has exactly the remote size; nothing to transfer.
    AlreadyComplete,
    /// The transfer must not start at all; the reason is shown to the user.
    Refuse(RefuseReason),
}

/// Why a transfer was refused before it started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefuseReason {
    /// The remote file is larger than the caller's limit.
    TooLarge,
    /// The local file is longer than the remote one.
    LocalLonger,
}

/// Decide how to continue a download.
///
/// `local` is the size of the partial file the caller keeps for this transfer
/// (`None` when it does not exist yet), `remote` is the size the server
/// announced, and `limit` is the caller's cap in bytes.
///
/// Order matters and is fixed: the byte limit is checked first, because a file
/// that may not be transferred must not be resumed either. Then an absent file
/// restarts, a longer file is refused, an equal one is complete, and only a
/// strictly shorter one is appended to. A limit equal to the remote size is
/// accepted; only a strictly larger remote size is refused.
pub fn plan(local: Option<u64>, remote: u64, limit: u64) -> Resume {
    if remote > limit {
        return Resume::Refuse(RefuseReason::TooLarge);
    }
    match local {
        None => Resume::Restart,
        Some(size) if size > remote => Resume::Refuse(RefuseReason::LocalLonger),
        Some(size) if size == remote => Resume::AlreadyComplete,
        Some(size) => Resume::AppendFrom(size),
    }
}

#[cfg(test)]
mod tests {
    use super::{RefuseReason, Resume, plan};

    #[test]
    fn absent_local_file_restarts() {
        assert_eq!(plan(None, 4096, 4096), Resume::Restart);
        assert_eq!(plan(None, 0, 0), Resume::Restart);
    }

    #[test]
    fn empty_partial_file_appends_from_zero() {
        assert_eq!(plan(Some(0), 4096, 4096), Resume::AppendFrom(0));
    }

    #[test]
    fn equal_size_is_already_complete() {
        assert_eq!(plan(Some(4096), 4096, 4096), Resume::AlreadyComplete);
        assert_eq!(plan(Some(0), 0, 0), Resume::AlreadyComplete);
    }

    #[test]
    fn longer_local_file_is_refused() {
        assert_eq!(
            plan(Some(5000), 4096, 4096),
            Resume::Refuse(RefuseReason::LocalLonger)
        );
        assert_eq!(
            plan(Some(1), 0, 0),
            Resume::Refuse(RefuseReason::LocalLonger)
        );
    }

    #[test]
    fn limit_is_checked_before_everything_else() {
        assert_eq!(
            plan(Some(4096), 4096, 4095),
            Resume::Refuse(RefuseReason::TooLarge)
        );
        assert_eq!(
            plan(None, 4096, 4095),
            Resume::Refuse(RefuseReason::TooLarge)
        );
        assert_eq!(
            plan(Some(9000), 8192, 8191),
            Resume::Refuse(RefuseReason::TooLarge)
        );
    }

    #[test]
    fn limit_equal_to_remote_is_accepted() {
        assert_eq!(plan(Some(2048), 4096, 4096), Resume::AppendFrom(2048));
        assert_eq!(plan(Some(4096), 4096, 4096), Resume::AlreadyComplete);
    }

    #[test]
    fn one_byte_short_appends_from_that_byte() {
        assert_eq!(plan(Some(4095), 4096, 4096), Resume::AppendFrom(4095));
    }

    #[test]
    fn extreme_sizes_do_not_overflow() {
        assert_eq!(
            plan(Some(u64::MAX), u64::MAX, u64::MAX),
            Resume::AlreadyComplete
        );
        assert_eq!(
            plan(Some(u64::MAX), 0, u64::MAX),
            Resume::Refuse(RefuseReason::LocalLonger)
        );
        assert_eq!(plan(Some(0), u64::MAX, u64::MAX), Resume::AppendFrom(0));
    }
}
