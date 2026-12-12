//! Metadata-only session journal (plan item 6.2).
//!
//! A journal records *facts about* a session — lifecycle events and byte
//! counters — and never its content. The public API accepts no terminal
//! payload at all, so screen text, addresses and user names cannot reach the
//! file even by mistake.
//!
//! Recording is gated by explicit consent at [`SessionJournal::open`]: without
//! consent (or with a zero limit) no file is created and no handle exists.
//!
//! File layout, LF terminated, ASCII only:
//!
//! ```text
//! portico-journal;1
//! S
//! O 128
//! I 12
//! X user
//! ```

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

/// First line of every journal file. Changing it invalidates old readers.
const HEADER: &[u8] = b"portico-journal;1\n";

/// Writer for a separate, content-free session journal file.
///
/// Obtain one with [`SessionJournal::open`]; `None` means the user did not
/// consent or the limit is zero, and nothing was created on disk. Every record
/// method is best effort: a broken journal must never break the session, so
/// write errors are swallowed. Reading tools can therefore trust complete
/// lines only.
pub struct SessionJournal {
    file: Option<File>,
    entries: usize,
    limit: usize,
    stopped: bool,
}

impl SessionJournal {
    /// Opens a new journal at `path`.
    ///
    /// Returns `Ok(None)` without touching the filesystem when `consent` is
    /// `false` or `limit_entries` is `0`. Otherwise the file is created with
    /// `create_new` semantics: an existing file yields
    /// [`io::ErrorKind::AlreadyExists`] and is left untouched, so a previous
    /// journal is never overwritten by accident.
    pub fn open(path: &Path, consent: bool, limit_entries: usize) -> io::Result<Option<Self>> {
        if !consent || limit_entries == 0 {
            return Ok(None);
        }
        let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
        file.write_all(HEADER)?;
        file.flush()?;
        Ok(Some(Self {
            file: Some(file),
            entries: 0,
            limit: limit_entries,
            stopped: false,
        }))
    }

    /// Whether this journal can still accept records.
    pub fn is_open(&self) -> bool {
        self.file.is_some()
    }

    /// Number of records accepted so far (header excluded).
    pub fn entries(&self) -> usize {
        self.entries
    }

    /// Records the session start (`S`).
    pub fn started(&mut self) {
        if self.is_open() {
            self.record("S");
        }
    }

    /// Records `bytes` bytes of terminal output (`O <bytes>`).
    pub fn output(&mut self, bytes: usize) {
        if self.is_open() {
            self.record(&format!("O {bytes}"));
        }
    }

    /// Records `bytes` bytes of terminal input (`I <bytes>`).
    pub fn input(&mut self, bytes: usize) {
        if self.is_open() {
            self.record(&format!("I {bytes}"));
        }
    }

    /// Records the session end (`X <reason>`) and closes the journal.
    ///
    /// Only `user`, `disconnect` and `limit` are written verbatim; any other
    /// string becomes `other`, so free text can never leak into the file.
    pub fn stop(&mut self, reason: &str) {
        if !self.is_open() {
            return;
        }
        self.stopped = true;
        self.record(&format!("X {}", normalize_reason(reason)));
        self.close();
    }

    fn record(&mut self, line: &str) {
        write_line(self.file.as_mut(), line);
        self.entries = self.entries.saturating_add(1);
        if self.entries >= self.limit && !self.stopped {
            self.stopped = true;
            write_line(self.file.as_mut(), "X limit");
            self.close();
        }
    }

    fn close(&mut self) {
        if let Some(mut file) = self.file.take() {
            let _ = file.flush();
        }
    }
}

impl Drop for SessionJournal {
    fn drop(&mut self) {
        self.close();
    }
}

fn write_line(file: Option<&mut File>, line: &str) {
    if let Some(file) = file {
        let _ = file.write_all(line.as_bytes());
        let _ = file.write_all(b"\n");
        let _ = file.flush();
    }
}

fn normalize_reason(reason: &str) -> &'static str {
    match reason {
        "user" => "user",
        "disconnect" => "disconnect",
        "limit" => "limit",
        _ => "other",
    }
}

#[cfg(test)]
mod tests {
    use super::SessionJournal;
    use std::fs;
    use std::io::ErrorKind;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    /// Self-cleaning temp directory; the crate has no tempfile dependency.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("portico-journal-{}-{unique}", std::process::id()));
            fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn open_journal(path: &Path, limit: usize) -> SessionJournal {
        SessionJournal::open(path, true, limit)
            .expect("open should not fail")
            .expect("consent given and limit > 0")
    }

    fn read(path: &Path) -> String {
        fs::read_to_string(path).expect("journal file should exist")
    }

    #[test]
    fn no_file_without_consent() {
        let dir = TempDir::new();
        let path = dir.path().join("journal.log");
        let journal = SessionJournal::open(&path, false, 10).unwrap();
        assert!(journal.is_none());
        assert!(
            !path.exists(),
            "journal must not be created without consent"
        );
    }

    #[test]
    fn no_file_with_zero_limit() {
        let dir = TempDir::new();
        let path = dir.path().join("journal.log");
        let journal = SessionJournal::open(&path, true, 0).unwrap();
        assert!(journal.is_none());
        assert!(!path.exists(), "zero limit means no journal file");
    }

    #[test]
    fn header_and_metadata_lines() {
        let dir = TempDir::new();
        let path = dir.path().join("journal.log");
        let mut journal = open_journal(&path, 10);
        assert!(journal.is_open());
        journal.started();
        journal.output(128);
        journal.input(12);
        journal.stop("user");
        assert!(!journal.is_open());
        assert_eq!(read(&path), "portico-journal;1\nS\nO 128\nI 12\nX user\n");
        assert_eq!(journal.entries(), 4);
    }

    #[test]
    fn limit_writes_single_marker_and_closes() {
        let dir = TempDir::new();
        let path = dir.path().join("journal.log");
        let mut journal = open_journal(&path, 3);
        journal.started();
        journal.output(1);
        journal.input(2);
        assert!(!journal.is_open());
        journal.output(3);
        assert_eq!(read(&path), "portico-journal;1\nS\nO 1\nI 2\nX limit\n");
    }

    #[test]
    fn stop_at_limit_does_not_duplicate_marker() {
        let dir = TempDir::new();
        let path = dir.path().join("journal.log");
        let mut journal = open_journal(&path, 2);
        journal.started();
        journal.stop("user");
        assert_eq!(read(&path), "portico-journal;1\nS\nX user\n");
    }

    #[test]
    fn existing_file_is_never_overwritten() {
        let dir = TempDir::new();
        let path = dir.path().join("journal.log");
        fs::write(&path, "keep me\n").unwrap();
        let error = SessionJournal::open(&path, true, 5)
            .err()
            .expect("must fail");
        assert_eq!(error.kind(), ErrorKind::AlreadyExists);
        assert_eq!(read(&path), "keep me\n");
    }

    #[test]
    fn unknown_reason_is_normalized() {
        let dir = TempDir::new();
        let path = dir.path().join("journal.log");
        let mut journal = open_journal(&path, 5);
        journal.started();
        journal.stop("user secret host name");
        let text = read(&path);
        assert!(text.ends_with("X other\n"));
        assert!(!text.contains("secret"));
    }

    #[test]
    fn stopped_journal_ignores_further_records() {
        let dir = TempDir::new();
        let path = dir.path().join("journal.log");
        let mut journal = open_journal(&path, 5);
        journal.started();
        journal.stop("disconnect");
        journal.output(7);
        journal.input(9);
        journal.stop("user");
        assert_eq!(read(&path), "portico-journal;1\nS\nX disconnect\n");
    }
}
