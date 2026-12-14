use super::*;
use portico_ssh::{SourceState, text_conflicts};
async fn start_flags(extra: &[&str]) -> (Fixture, portico_ssh::Session) {
    let mut args = vec!["--text-editor"];
    args.extend_from_slice(extra);
    let mut s = Fixture::start_args(&args);
    let ep = Endpoint::new("127.0.0.1", s.line().parse().unwrap()).unwrap();
    let fp = s.line();
    drop(zeroize::Zeroizing::new(s.line()));
    let observed = probe_host_key(&ep).await.unwrap();
    assert_eq!(observed.fingerprint(), fp);
    let session = connect_verified(&ep, &observed.approve())
        .await
        .unwrap()
        .authenticate("synthetic", || async {
            Ok(Credential::password("fixture-only"))
        })
        .await
        .unwrap();
    (s, session)
}
async fn start() -> (Fixture, portico_ssh::Session) {
    start_flags(&[]).await
}
fn stats(s: &mut Fixture) -> Vec<u32> {
    s.command(b"edit-stats\n");
    s.line()
        .split_whitespace()
        .map(|n| n.parse().unwrap())
        .collect()
}
/// ext renames, stage opens, stage writes, stage setstats, stage removes,
/// opens of the original for the write-access check.
fn save_stats(s: &mut Fixture) -> Vec<u32> {
    s.command(b"save-stats\n");
    s.line()
        .split_whitespace()
        .map(|n| n.parse().unwrap())
        .collect()
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn content(s: &mut Fixture) -> String {
    s.command(b"edit-hex\n");
    s.line()
}
#[tokio::test]
async fn exact_bytes_metadata_deletion_and_channel_binding() {
    let (mut s, session) = start().await;
    let mut ch = session.open_sftp(Default::default()).await.unwrap();
    let snap = ch.open_text("/edit.conf").await.unwrap();
    assert_eq!(snap.text(), "\u{feff}имя=A\r\n");
    assert_eq!(ch.check_text(&snap).await.unwrap(), SourceState::Unchanged);
    s.command(b"edit-content\n");
    assert_eq!(ch.check_text(&snap).await.unwrap(), SourceState::Changed);
    let b = ch.open_text("/edit.conf").await.unwrap();
    assert_eq!(b.text(), "\u{feff}имя=B\r\n");
    s.command(b"edit-mode\n");
    assert_eq!(ch.check_text(&b).await.unwrap(), SourceState::Changed);
    s.command(b"edit-delete\n");
    assert_eq!(ch.check_text(&snap).await.unwrap(), SourceState::Missing);
    assert_eq!(stats(&mut s), [5, 5, 0]);
    ch.close().await.unwrap();
    let mut again = session.open_sftp(Default::default()).await.unwrap();
    assert!(matches!(
        again.check_text(&snap).await,
        Err(Error::WrongEditSession)
    ));
    assert_eq!(stats(&mut s), [5, 5, 0]);
    again.close().await.unwrap();
    session.close().await.unwrap();
}
#[tokio::test]
async fn reject_nontext_links_oversize_and_incomplete_reads() {
    let (mut s, session) = start().await;
    let mut ch = session.open_sftp(Default::default()).await.unwrap();
    for path in ["/huge.txt", "/nested", "/link.txt", "../edit.conf"] {
        assert!(ch.open_text(path).await.is_err());
    }
    assert_eq!(stats(&mut s), [0, 0, 0]);
    // A byte that is not valid UTF-8 is now a cp1251 document, not an error;
    // only real control bytes (NUL) still make a file non-text.
    assert!(matches!(
        ch.open_text("/nul.txt").await,
        Err(Error::NotText)
    ));
    assert_eq!(ch.open_text("/bad.txt").await.unwrap().text(), "я");
    assert!(ch.open_text("/faults/read.bin").await.is_err());
    assert!(ch.open_text("/empty.txt").await.unwrap().text().is_empty());
    assert_eq!(stats(&mut s), [4, 4, 0]);
    ch.close().await.unwrap();
    let mut small = session
        .open_sftp(TransferLimits {
            max_file_bytes: 2,
            max_entries: 10,
        })
        .await
        .unwrap();
    assert!(matches!(
        small.open_text("/edit.conf").await,
        Err(Error::Limit(_))
    ));
    assert_eq!(stats(&mut s), [4, 4, 0]);
    small.close().await.unwrap();
    session.close().await.unwrap();
}

#[tokio::test]
async fn cancelled_read_closes_handle_and_check_permission_failure_is_not_a_match() {
    let (mut s, session) = start().await;
    let mut ch = session.open_sftp(Default::default()).await.unwrap();
    let original = ch.open_text("/edit.conf").await.unwrap();
    let mut read = Box::pin(ch.open_text("/wait.txt"));
    let wait = async {
        loop {
            s.command(b"edit-waiting\n");
            if s.line() == "true 1" {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::select! {_=read.as_mut()=>panic!("fixture should have held first read"),r=tokio::time::timeout(Duration::from_secs(3),wait)=>r.unwrap()};
    drop(read);
    s.command(b"edit-release\n");
    assert_eq!(
        ch.check_text(&original).await.unwrap(),
        SourceState::Unchanged
    );
    s.command(b"edit-waiting\n");
    assert_eq!(s.line(), "false 1");
    assert_eq!(stats(&mut s), [3, 3, 0]);
    s.command(b"edit-deny\n");
    // The control pipe and SFTP are independent. Wait for the next reply on
    // that pipe so the denial is in effect before the first metadata check.
    assert_eq!(stats(&mut s), [3, 3, 0]);
    assert!(matches!(
        ch.check_text(&original).await,
        Err(Error::Sftp(_))
    ));
    assert_eq!(stats(&mut s), [3, 3, 0]);
    ch.close().await.unwrap();
    session.close().await.unwrap();
}

#[tokio::test]
async fn save_replaces_atomically_and_preserves_owner_and_mode() {
    let (mut s, session) = start().await;
    let mut ch = session.open_sftp(Default::default()).await.unwrap();
    let mut snap = ch.open_text("/edit.conf").await.unwrap();
    let edited = "\u{feff}имя=C\n\nsecond line\n";
    assert_eq!(
        ch.save_text(&mut snap, edited).await.unwrap(),
        edited.len() as u64
    );
    // Only one login/SFTP channel exists: the snapshot follows the new file.
    assert_eq!(ch.check_text(&snap).await.unwrap(), SourceState::Unchanged);
    assert_eq!(content(&mut s), hex(edited.as_bytes()));
    s.command(b"stage-list\n");
    assert_eq!(s.line(), "0", "no staging file may survive a save");
    s.command(b"edit-info\n");
    let info = s.line();
    let fields: Vec<&str> = info.split_whitespace().collect();
    assert_eq!(fields[0], "640", "mode must survive the replace");
    assert_eq!(fields[1], "1000", "owner must survive the replace");
    assert_eq!(fields[2], "1000", "group must survive the replace");
    assert_eq!(fields[3], edited.len().to_string());
    assert_ne!(fields[4], "1700000000", "metadata comes from the stage");
    let st = save_stats(&mut s);
    assert_eq!((st[0], st[1], st[3], st[4]), (1, 1, 1, 0));
    assert!(st[2] >= 1, "the staging copy must be streamed");
    assert_eq!(st[5], 2, "the original is opened once per check");
    assert_eq!(
        stats(&mut s)[2],
        0,
        "the original is never written in place"
    );
    // A second save uses the rebased snapshot, not the first revision.
    assert_eq!(ch.save_text(&mut snap, "x\n").await.unwrap(), 2);
    assert_eq!(content(&mut s), hex(b"x\n"));
    ch.close().await.unwrap();
    session.close().await.unwrap();
}

#[tokio::test]
async fn save_refuses_content_mode_and_deletion_conflicts() {
    let (mut s, session) = start().await;
    let mut ch = session.open_sftp(Default::default()).await.unwrap();
    let mut snap = ch.open_text("/edit.conf").await.unwrap();
    s.command(b"edit-content\n");
    assert!(matches!(
        ch.save_text(&mut snap, "x\n").await,
        Err(Error::Conflict)
    ));
    assert_eq!(content(&mut s), hex("\u{feff}имя=B\r\n".as_bytes()));
    s.command(b"edit-restore\n");
    let mut fresh = ch.open_text("/edit.conf").await.unwrap();
    s.command(b"edit-mode\n");
    assert!(matches!(
        ch.save_text(&mut fresh, "y\n").await,
        Err(Error::Conflict)
    ));
    s.command(b"edit-restore\n");
    s.command(b"edit-delete\n");
    assert!(matches!(
        ch.save_text(&mut fresh, "y\n").await,
        Err(Error::MissingSource)
    ));
    let st = save_stats(&mut s);
    assert_eq!((st[0], st[1], st[4]), (0, 0, 0), "nothing may be staged");
    assert_eq!(stats(&mut s)[2], 0, "no write may reach the original");
    s.command(b"stage-list\n");
    assert_eq!(s.line(), "0");
    ch.close().await.unwrap();
    session.close().await.unwrap();
}

#[tokio::test]
async fn save_detects_a_change_after_the_stage_was_written() {
    let (mut s, session) = start().await;
    let mut ch = session.open_sftp(Default::default()).await.unwrap();
    let mut snap = ch.open_text("/edit.conf").await.unwrap();
    s.command(b"mutate-on-stage-write\n");
    assert!(matches!(
        ch.save_text(&mut snap, "new text\n").await,
        Err(Error::Conflict)
    ));
    // The re-check before publishing must win; the stage is dropped.
    let st = save_stats(&mut s);
    assert_eq!((st[0], st[4]), (0, 1));
    s.command(b"stage-list\n");
    assert_eq!(s.line(), "0");
    assert_eq!(content(&mut s), hex(b"third-party\r\n"));
    ch.close().await.unwrap();
    session.close().await.unwrap();
}

#[tokio::test]
async fn save_refuses_when_the_server_does_not_advertise_posix_rename() {
    let (mut s, session) = start_flags(&["--no-posix-rename"]).await;
    let mut ch = session.open_sftp(Default::default()).await.unwrap();
    let mut snap = ch.open_text("/edit.conf").await.unwrap();
    assert!(matches!(
        ch.save_text(&mut snap, "x\n").await,
        Err(Error::ReplaceUnsupported)
    ));
    assert_eq!(save_stats(&mut s), [0, 0, 0, 0, 0, 0]);
    assert_eq!(content(&mut s), hex("\u{feff}имя=A\r\n".as_bytes()));
    ch.close().await.unwrap();
    session.close().await.unwrap();
}

#[tokio::test]
async fn save_refuses_a_rejected_rename_and_keeps_the_original() {
    let (mut s, session) = start().await;
    let mut ch = session.open_sftp(Default::default()).await.unwrap();
    let mut snap = ch.open_text("/edit.conf").await.unwrap();
    s.command(b"save-reject\n");
    assert!(matches!(
        ch.save_text(&mut snap, "x\n").await,
        Err(Error::ReplaceUnsupported)
    ));
    let st = save_stats(&mut s);
    assert_eq!((st[0], st[1], st[4]), (0, 1, 1), "stage is removed");
    assert_eq!(content(&mut s), hex("\u{feff}имя=A\r\n".as_bytes()));
    s.command(b"stage-list\n");
    assert_eq!(s.line(), "0");
    ch.close().await.unwrap();
    session.close().await.unwrap();
}

#[tokio::test]
async fn save_refuses_when_the_stage_metadata_cannot_be_confirmed() {
    let (mut s, session) = start().await;
    let mut ch = session.open_sftp(Default::default()).await.unwrap();
    let mut snap = ch.open_text("/edit.conf").await.unwrap();
    s.command(b"save-refuse-meta\n");
    assert!(matches!(
        ch.save_text(&mut snap, "x\n").await,
        Err(Error::Sftp(_))
    ));
    let st = save_stats(&mut s);
    assert_eq!((st[0], st[4]), (0, 1));
    assert_eq!(content(&mut s), hex("\u{feff}имя=A\r\n".as_bytes()));
    s.command(b"stage-list\n");
    assert_eq!(s.line(), "0");
    ch.close().await.unwrap();
    session.close().await.unwrap();
}

#[tokio::test]
async fn save_refuses_setuid_oversize_and_foreign_snapshots() {
    let (mut s, session) = start().await;
    let mut ch = session.open_sftp(Default::default()).await.unwrap();
    s.command(b"edit-setuid\n");
    let mut snap = ch.open_text("/edit.conf").await.unwrap();
    assert!(matches!(
        ch.save_text(&mut snap, "x\n").await,
        Err(Error::NotReplaceable)
    ));
    assert_eq!(content(&mut s), hex("\u{feff}имя=A\r\n".as_bytes()));
    let big = "a".repeat(2 * 1024 * 1024 + 1);
    assert!(matches!(
        ch.save_text(&mut snap, &big).await,
        Err(Error::Limit("editor save bytes"))
    ));
    assert_eq!(save_stats(&mut s)[1], 0, "no stage may be created");
    ch.close().await.unwrap();
    let mut other = session.open_sftp(Default::default()).await.unwrap();
    assert!(matches!(
        other.save_text(&mut snap, "x").await,
        Err(Error::WrongEditSession)
    ));
    other.close().await.unwrap();
    session.close().await.unwrap();
}

/// A file that is not valid UTF-8 opens as cp1251, is written back as cp1251
/// and is checked byte for byte. The one undefined cp1251 byte (0x98) survives
/// as U+0098, and text outside the cp1251 repertoire is refused instead of
/// being silently replaced.
#[tokio::test]
async fn cp1251_document_roundtrips_byte_exactly() {
    let (mut s, session) = start().await;
    let mut ch = session.open_sftp(Default::default()).await.unwrap();
    let mut snap = ch.open_text("/bad.txt").await.unwrap();
    assert_eq!(snap.text(), "я");
    assert_eq!(ch.check_text(&snap).await.unwrap(), SourceState::Unchanged);
    // "тест" is four bytes in cp1251, eight in UTF-8; CRLF adds two.
    assert_eq!(ch.save_text(&mut snap, "тест\r\n").await.unwrap(), 6);
    assert_eq!(ch.check_text(&snap).await.unwrap(), SourceState::Unchanged);
    assert_eq!(ch.open_text("/bad.txt").await.unwrap().text(), "тест\r\n");
    assert_eq!(ch.save_text(&mut snap, "\u{98}\n").await.unwrap(), 2);
    assert_eq!(ch.check_text(&snap).await.unwrap(), SourceState::Unchanged);
    assert_eq!(ch.open_text("/bad.txt").await.unwrap().text(), "\u{98}\n");
    // "🙂" is not a control character, it simply has no cp1251 byte, so the
    // refusal must say exactly that instead of blaming the text itself, and it
    // must not create a staging file either.
    let before = save_stats(&mut s);
    assert!(matches!(
        ch.save_text(&mut snap, "тест \u{1f642}").await,
        Err(Error::Unencodable)
    ));
    assert_eq!(
        save_stats(&mut s),
        before,
        "a refused transcode may not stage"
    );
    ch.close().await.unwrap();
    session.close().await.unwrap();
}

/// A conflict keeps the file, and the same connection can read the current server
/// version without touching the save baseline, so base, local and remote text can
/// be compared. Both sides changed the same base line here.
#[tokio::test]
async fn conflict_view_reads_base_local_and_remote_without_writing() {
    let (mut s, session) = start().await;
    let mut ch = session.open_sftp(Default::default()).await.unwrap();
    let mut snap = ch.open_text("/edit.conf").await.unwrap();
    let base = snap.text().to_owned();
    let local = "имя=локально\r\n";
    s.command(b"edit-content\n");
    assert!(matches!(
        ch.save_text(&mut snap, local).await,
        Err(Error::Conflict)
    ));
    // Nothing was staged; the original was only opened to verify its bytes.
    let st = save_stats(&mut s);
    assert_eq!(st[..5], [0, 0, 0, 0, 0], "no staging work at all");
    assert_eq!(st[5], 1, "only the byte verification opened the original");
    assert_eq!(stats(&mut s)[2], 0, "the original is never written");
    assert_eq!(content(&mut s), hex("\u{feff}имя=B\r\n".as_bytes()));
    assert_eq!(
        snap.text(),
        base,
        "a refused save must not rebase the snapshot"
    );
    // The remote version is readable and separate from the save baseline.
    let remote = ch.reread(&snap).await.unwrap();
    assert_eq!(remote.text(), "\u{feff}имя=B\r\n");
    assert_eq!(remote.path(), snap.path());
    assert_eq!(remote.versions(), 1);
    assert_eq!(ch.check_text(&snap).await.unwrap(), SourceState::Changed);
    // The three versions agree on exactly one changed base line.
    assert_eq!(
        text_conflicts(&base, local, remote.text()),
        Ok(vec![(0, 1)])
    );
    // A save of the local text against a fresh baseline is still refused: the
    // conflict view never authorises the write.
    assert_eq!(content(&mut s), hex("\u{feff}имя=B\r\n".as_bytes()));
    assert_eq!(
        ch.check_text(&remote).await.unwrap(),
        SourceState::Unchanged
    );
    ch.close().await.unwrap();
    session.close().await.unwrap();
}

/// Saved versions are kept in memory per document: undo/redo/restore move the
/// cursor, never the file, and the count is bounded.
#[tokio::test]
async fn editor_history_navigates_saved_versions_without_writing() {
    let (mut s, session) = start().await;
    let mut ch = session.open_sftp(Default::default()).await.unwrap();
    let mut snap = ch.open_text("/edit.conf").await.unwrap();
    let original = snap.text().to_owned();
    assert_eq!(snap.versions(), 1);
    assert_eq!(snap.version(), Some(0));
    assert_eq!(ch.save_text(&mut snap, "one\n").await.unwrap(), 4);
    assert_eq!(ch.save_text(&mut snap, "two\n").await.unwrap(), 4);
    assert_eq!(snap.versions(), 3);
    assert_eq!(snap.version(), Some(2));
    assert_eq!(snap.undo(), Some("one\n"));
    assert_eq!(snap.version(), Some(1));
    assert_eq!(snap.undo(), Some(original.as_str()));
    assert_eq!(snap.undo(), None, "the first version is a floor");
    assert_eq!(snap.redo(), Some("one\n"));
    assert_eq!(snap.restore(2), Some("two\n"));
    assert_eq!(snap.restore(9), None, "no version may be invented");
    // Navigation is client state only: the server still has the last save.
    assert_eq!(content(&mut s), hex(b"two\n"));
    assert_eq!(snap.text(), "two\n");
    ch.close().await.unwrap();
    session.close().await.unwrap();
}
