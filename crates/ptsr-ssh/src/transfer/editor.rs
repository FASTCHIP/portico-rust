//! Bounded editor operations. A preflight is never a write lock; a save is a
//! private staging copy plus a server-side POSIX rename, never a truncation.
use super::encoding::{Decoded, Encoding};
use super::*;
use std::{sync::Arc, time::Duration};
use zeroize::Zeroizing;
const MAX_TEXT: u64 = 256 * 1024;
// Save versions kept in memory for one open document; nothing is persisted.
const MAX_VERSIONS: usize = 32;
fn seed_history(text: &str) -> History {
    let mut history = History::new(MAX_VERSIONS, MAX_TEXT as usize);
    history.record(text);
    history
}
// Save only documents this editor can reopen and validate on the same connection.
const REPLACE_MAX: u64 = MAX_TEXT;
/// Editable text carries no control characters except line endings and tabs;
/// CP1251 has no code point for its one undefined byte (0x98), so that byte
/// round-trips as U+0098 and is accepted only for documents decoded as CP1251.
fn valid_text(text: &str, encoding: Encoding) -> bool {
    text.chars().all(|c| {
        !c.is_control()
            || matches!(c, '\r' | '\n' | '\t')
            || (encoding == Encoding::Cp1251 && c == '\u{98}')
    })
}
pub(super) struct Readback {
    attrs: Attrs,
    bytes: Zeroizing<Vec<u8>>,
}
pub(super) struct SaveRequest {
    remote: String,
    expect: Attrs,
    base: [u8; 32],
    bytes: Zeroizing<Vec<u8>>,
}
pub(super) struct SaveOutcome {
    attrs: Attrs,
    bytes: u64,
}
/// Original editable-file bytes and metadata, tied to the SFTP channel. Never logged.
pub struct TextSnapshot {
    scope: Arc<()>,
    remote: String,
    attrs: Attrs,
    text: Zeroizing<String>,
    encoding: Encoding,
    history: History,
}
impl TextSnapshot {
    pub fn text(&self) -> &str {
        &self.text
    }
    pub fn path(&self) -> &str {
        &self.remote
    }
    /// Encoding the server file is currently stored with. A save keeps it unless
    /// the user explicitly targets another one.
    pub fn encoding(&self) -> Encoding {
        self.encoding
    }
    /// Stored save versions of this document, newest last (client side only).
    pub fn versions(&self) -> usize {
        self.history.len()
    }
    /// Index of the version a save would start from, `None` when empty.
    pub fn version(&self) -> Option<usize> {
        self.history.position()
    }
    /// Move back one saved version; the snapshot's own text is NOT changed, so a
    /// caller has to opt into the returned text explicitly.
    pub fn undo(&mut self) -> Option<&str> {
        self.history.undo()
    }
    pub fn redo(&mut self) -> Option<&str> {
        self.history.redo()
    }
    pub fn restore(&mut self, index: usize) -> Option<&str> {
        self.history.restore(index)
    }
    /// The exact bytes a save would write back for the current text.
    fn encoded(&self) -> Option<Vec<u8>> {
        self.encoding.encode(&self.text)
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceState {
    Unchanged,
    Changed,
    Missing,
}
fn editor_path(remote: &str) -> Result<&str> {
    path(remote)?;
    let mut parts = remote
        .strip_prefix('/')
        .ok_or(Error::InvalidRemotePath)?
        .split('/');
    if parts.any(|p| p.is_empty() || matches!(p, "." | "..")) {
        return Err(Error::InvalidRemotePath);
    }
    Ok(remote)
}
fn digest(bytes: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let hash = Sha256::digest(bytes);
    let mut out = [0u8; 32];
    out.copy_from_slice(hash.as_slice());
    out
}
fn same_stamp(a: &Attrs, b: &Attrs) -> bool {
    a.size == b.size
        && a.permissions == b.permissions
        && a.mtime == b.mtime
        && a.uid == b.uid
        && a.gid == b.gid
}
/// SFTP v3 cannot copy ACLs, extended attributes or hard-link relationships.
/// A reported gap in owner/mode data is refused instead of guessed.
fn replaceable(a: &Attrs) -> Result<()> {
    if a.uid.is_none() || a.gid.is_none() || a.mtime.is_none() {
        return Err(Error::NotReplaceable);
    }
    Ok(())
}
fn regular_replace(a: &Attrs, limit: u64) -> Result<u64> {
    let size = regular_size(a)?;
    if a.permissions.is_none_or(|mode| mode & 0o6000 != 0) || size > REPLACE_MAX.min(limit) {
        return Err(Error::NotReplaceable);
    }
    Ok(size)
}
fn parent(remote: &str) -> Result<&str> {
    let (dir, _) = remote.rsplit_once('/').ok_or(Error::InvalidRemotePath)?;
    Ok(if dir.is_empty() { "/" } else { dir })
}
impl TransferSession {
    /// Retains UTF-8 BOM, CRLF and final newline exactly as transferred; a file
    /// that is not valid UTF-8 is opened as CP1251 and written back as CP1251.
    pub async fn open_text(&mut self, remote: &str) -> Result<TextSnapshot> {
        let remote = editor_path(remote)?.to_owned();
        let read = self
            .dispatch(|tx| Job::EditorRead(remote.clone(), tx))
            .await?;
        let Decoded { text, encoding } = encoding::decode(&read.bytes);
        if !valid_text(&text, encoding) {
            return Err(Error::NotText);
        }
        Ok(TextSnapshot {
            scope: self.editor_scope.clone(),
            remote,
            attrs: read.attrs,
            history: seed_history(&text),
            text: Zeroizing::new(text),
            encoding,
        })
    }
    /// Read the current server version of the same document as a fresh snapshot,
    /// leaving `source` (and its save baseline) untouched. A conflict view uses it
    /// to show the base text, the local edit and the server text side by side.
    pub async fn reread(&mut self, source: &TextSnapshot) -> Result<TextSnapshot> {
        if !Arc::ptr_eq(&self.editor_scope, &source.scope) {
            return Err(Error::WrongEditSession);
        }
        let remote = source.remote.clone();
        self.open_text(&remote).await
    }
    /// Check the original path/bytes/metadata. Errors (e.g. permission denied)
    /// are not evidence of a match. Concurrent writers can still act afterwards.
    pub async fn check_text(&mut self, source: &TextSnapshot) -> Result<SourceState> {
        if !Arc::ptr_eq(&self.editor_scope, &source.scope) {
            return Err(Error::WrongEditSession);
        }
        let read = match self
            .dispatch(|tx| Job::EditorRead(source.remote.clone(), tx))
            .await
        {
            Ok(r) => r,
            Err(Error::MissingSource) => return Ok(SourceState::Missing),
            Err(Error::NotAFile | Error::Limit("editor bytes")) => return Ok(SourceState::Changed),
            Err(e) => return Err(e),
        };
        Ok(
            if check_stamp(&read.attrs, &source.attrs).is_ok()
                && source.encoded().is_some_and(|b| read.bytes.as_slice() == b)
            {
                SourceState::Unchanged
            } else {
                SourceState::Changed
            },
        )
    }
    /// Replace the file through a private staging copy and an atomic POSIX
    /// rename, keeping the encoding the file was opened with.
    pub async fn save_text(&mut self, source: &mut TextSnapshot, text: &str) -> Result<u64> {
        self.save_text_as(source, text, source.encoding).await
    }
    /// Replace the file through a private staging copy and an atomic POSIX
    /// rename, writing `text` in the explicitly chosen `encoding`.
    ///
    /// The unchanged check still compares the server bytes with the encoding the
    /// file is currently stored in, so transcode-on-save cannot hide a foreign
    /// edit. On success the snapshot remembers `encoding` as the new one.
    /// The original is only read; a lost rename acknowledgement is never retried
    /// or rolled back. ACLs, xattrs and hard links cannot be carried over SFTP v3
    /// and are not claimed.
    pub async fn save_text_as(
        &mut self,
        source: &mut TextSnapshot,
        text: &str,
        encoding: Encoding,
    ) -> Result<u64> {
        if !Arc::ptr_eq(&self.editor_scope, &source.scope) {
            return Err(Error::WrongEditSession);
        }
        if !valid_text(text, encoding) {
            return Err(Error::NotText);
        }
        let base = source.encoded().ok_or(Error::Unencodable)?;
        let bytes = encoding.encode(text).ok_or(Error::Unencodable)?;
        if bytes.len() as u64 > REPLACE_MAX {
            return Err(Error::Limit("editor save bytes"));
        }
        let request = SaveRequest {
            remote: source.remote.clone(),
            expect: source.attrs.clone(),
            base: digest(&base),
            bytes: Zeroizing::new(bytes),
        };
        let outcome = self
            .dispatch(|reply| Job::EditorSave(Box::new(request), reply))
            .await?;
        source.attrs = outcome.attrs;
        source.history.record(text);
        source.text = Zeroizing::new(text.to_owned());
        source.encoding = encoding;
        Ok(outcome.bytes)
    }
}
impl Sftp {
    pub(super) async fn editor_read(
        &self,
        remote: &str,
        reply: &Reply<Readback>,
    ) -> Result<Readback> {
        let attrs = match control("stat editor source", self.raw.lstat(remote)).await {
            Ok(a) => a.attrs,
            Err(ref e) if status(e, StatusCode::NoSuchFile) => return Err(Error::MissingSource),
            Err(e) => return Err(e),
        };
        let len = regular_size(&attrs)?;
        if len > MAX_TEXT.min(self.limits.max_file_bytes) {
            return Err(Error::Limit("editor bytes"));
        }
        active(reply)?;
        let h = control(
            "open editor source",
            self.raw.open(remote, OpenFlags::READ, Attrs::default()),
        )
        .await?
        .handle;
        let mut bytes = Zeroizing::new(Vec::with_capacity(len as usize));
        let read = tokio::time::timeout(
            Duration::from_secs(30),
            self.read_file(&mut *bytes, &h, &attrs, len, 0, reply),
        )
        .await
        .unwrap_or(Err(Error::Timeout("read editor source")));
        combine(read, self.close(&h).await)?;
        active(reply)?;
        let after = control("recheck editor path", self.raw.lstat(remote))
            .await?
            .attrs;
        check_stamp(&attrs, &after)?;
        Ok(Readback { attrs, bytes })
    }
    pub(super) async fn editor_save(
        &self,
        save: SaveRequest,
        reply: &Reply<SaveOutcome>,
    ) -> Result<SaveOutcome> {
        if !self.posix_rename {
            return Err(Error::ReplaceUnsupported);
        }
        let limit = REPLACE_MAX.min(self.limits.max_file_bytes);
        if save.bytes.len() as u64 > limit {
            return Err(Error::Limit("editor save bytes"));
        }
        active(reply)?;
        let stage = upload_stage(
            parent(&save.remote)?,
            RandomState::new().hash_one((&save.remote, save.bytes.len())),
        )?;
        let original = self
            .check_original(&save.remote, &save.expect, &save.base, reply)
            .await?;
        active(reply)?;
        let flags = OpenFlags::READ | OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE;
        let attrs = Attrs {
            permissions: Some(0o600),
            ..Attrs::default()
        };
        let handle = control("create editor stage", self.raw.open(&stage, flags, attrs))
            .await?
            .handle;
        // Exclusive creation succeeded. Even a rejected handle needs cleanup.
        let copy = self
            .stage_copy(&handle, &original, &save.bytes, limit, reply)
            .await;
        let staged = match combine(copy, self.close(&handle).await) {
            Ok(staged) => staged,
            Err(e) => return combine(Err(e), self.remove_stage(&stage, &save.remote).await),
        };
        // The stage must still be the file this session wrote before publishing.
        let after = match control("recheck editor stage", self.raw.lstat(&stage)).await {
            Ok(a) => a.attrs,
            Err(e) => {
                let _ = self.remove_stage(&stage, &save.remote).await;
                return Err(e);
            }
        };
        if !same_stamp(&after, &staged) {
            let _ = self.remove_stage(&stage, &save.remote).await;
            return Err(Error::Conflict);
        }
        // Narrow the window between the first check and the rename.
        if let Err(e) = self
            .check_original(&save.remote, &save.expect, &save.base, reply)
            .await
            .and_then(|_| active(reply))
        {
            return combine(Err(e), self.remove_stage(&stage, &save.remote).await);
        }
        match control(
            "replace original atomically",
            self.raw.posix_rename(&stage, &save.remote),
        )
        .await
        {
            Ok(_) => Ok(SaveOutcome {
                attrs: staged,
                bytes: save.bytes.len() as u64,
            }),
            Err(e) => {
                let _ = self.remove_stage(&stage, &save.remote).await;
                Err(if status(&e, StatusCode::OpUnsupported) {
                    Error::ReplaceUnsupported
                } else {
                    Error::PublishUnconfirmed(Box::new(e))
                })
            }
        }
    }
    /// Verification of the original path: metadata, bytes and write access.
    /// This handle is never truncated, written or setstat'ed.
    async fn check_original<T>(
        &self,
        remote: &str,
        expect: &Attrs,
        base: &[u8; 32],
        reply: &Reply<T>,
    ) -> Result<Attrs> {
        let before = match control("stat editor source", self.raw.lstat(remote)).await {
            Ok(a) => a.attrs,
            Err(ref e) if status(e, StatusCode::NoSuchFile) => return Err(Error::MissingSource),
            Err(e) => return Err(e),
        };
        regular_replace(&before, self.limits.max_file_bytes)?;
        replaceable(&before)?;
        if !same_stamp(&before, expect) {
            return Err(Error::Conflict);
        }
        active(reply)?;
        let handle = control(
            "open editor source for replacement",
            self.raw
                .open(remote, OpenFlags::READ | OpenFlags::WRITE, Attrs::default()),
        )
        .await?
        .handle;
        let result = async {
            let h = checked_handle(&handle)?;
            let inside = self.fstat(h).await?;
            if !same_stamp(&before, &inside) {
                return Err(Error::Conflict);
            }
            let size = regular_replace(&inside, self.limits.max_file_bytes)?;
            let mut bytes = Vec::with_capacity(size as usize);
            self.read_file(&mut bytes, &handle, &inside, size, 0, reply)
                .await
                .map_err(|e| match e {
                    Error::LengthChanged => Error::Conflict,
                    e => e,
                })?;
            if digest(&bytes) != *base {
                return Err(Error::Conflict);
            }
            if !same_stamp(&self.fstat(h).await?, &inside) {
                return Err(Error::Conflict);
            }
            Ok(inside)
        }
        .await;
        combine(result, self.close(&handle).await)
    }
    /// Write and verify the private staging copy: content, mode and owner.
    async fn stage_copy<T>(
        &self,
        handle: &SftpHandle,
        original: &Attrs,
        bytes: &[u8],
        limit: u64,
        reply: &Reply<T>,
    ) -> Result<Attrs> {
        let h = checked_handle(handle)?;
        let created = self.fstat(h).await?;
        if regular_replace(&created, limit)? != 0
            || created.permissions.is_none_or(|mode| mode & 0o077 != 0)
        {
            return Err(Error::StageNotPrivate);
        }
        replaceable(&created)?;
        for (index, part) in bytes.chunks(CHUNK).enumerate() {
            active(reply)?;
            control(
                "stream editor stage",
                self.raw.write(h, (index * CHUNK) as u64, part.to_vec()),
            )
            .await?;
        }
        let owner = original.uid != created.uid || original.gid != created.gid;
        if owner {
            control(
                "set editor stage owner",
                self.raw.fsetstat(
                    h,
                    Attrs {
                        uid: original.uid,
                        gid: original.gid,
                        ..Attrs::default()
                    },
                ),
            )
            .await?;
        }
        if owner || created.permissions != original.permissions {
            let mode = original.permissions.ok_or(Error::NotReplaceable)? & 0o7777;
            control(
                "set editor stage mode",
                self.raw.fsetstat(
                    h,
                    Attrs {
                        permissions: Some(mode),
                        ..Attrs::default()
                    },
                ),
            )
            .await?;
        }
        let staged = self.fstat(h).await?;
        if staged.size != Some(bytes.len() as u64)
            || staged.permissions != original.permissions
            || staged.uid != original.uid
            || staged.gid != original.gid
        {
            return Err(Error::StageUnconfirmed);
        }
        let mut back = Vec::with_capacity(bytes.len());
        self.read_file(&mut back, handle, &staged, bytes.len() as u64, 0, reply)
            .await?;
        if digest(&back) != digest(bytes) {
            return Err(Error::StageUnconfirmed);
        }
        Ok(staged)
    }
    /// Remove only the session's own stage name; the target is never touched.
    async fn remove_stage(&self, stage: &str, target: &str) -> Result<()> {
        if stage == target {
            return Err(Error::InvalidRemotePath);
        }
        match control("remove editor stage", self.raw.remove(stage)).await {
            Err(ref e) if status(e, StatusCode::NoSuchFile) => Ok(()),
            other => other.map(drop),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use russh_sftp::protocol::{self, Data, Handle, Status};
    use std::result::Result as StdResult;

    fn original() -> Attrs {
        Attrs {
            size: Some(0),
            permissions: Some(0o100600),
            uid: Some(1),
            gid: Some(1),
            atime: Some(7),
            mtime: Some(7),
            ..Default::default()
        }
    }
    struct Peer {
        reject_stage: bool,
        invalid: Vec<u8>,
        fail_close: bool,
        stage: Option<String>,
        trace: std::sync::mpsc::Sender<&'static str>,
    }
    impl russh_sftp::server::Handler for Peer {
        type Error = StatusCode;
        fn unimplemented(&self) -> StatusCode {
            StatusCode::Failure
        }
        async fn lstat(&mut self, id: u32, name: String) -> StdResult<protocol::Attrs, StatusCode> {
            assert_eq!(name, "/text");
            Ok(protocol::Attrs {
                id,
                attrs: original(),
            })
        }
        async fn open(
            &mut self,
            id: u32,
            name: String,
            flags: OpenFlags,
            _: Attrs,
        ) -> StdResult<Handle, StatusCode> {
            if name == "/text" {
                assert_eq!(flags.bits(), (OpenFlags::READ | OpenFlags::WRITE).bits());
                if self.reject_stage {
                    return Ok(Handle {
                        id,
                        handle: "source".into(),
                    });
                }
            } else {
                assert!(
                    self.reject_stage && flags.contains(OpenFlags::CREATE | OpenFlags::EXCLUDE)
                );
                self.stage = Some(name);
            }
            self.trace.send("open").unwrap();
            Ok(Handle {
                id,
                handle: self.invalid.clone().into(),
            })
        }
        async fn fstat(
            &mut self,
            id: u32,
            h: SftpHandle,
        ) -> StdResult<protocol::Attrs, StatusCode> {
            if h.as_bytes() != b"source" {
                self.trace.send("invalid stat").unwrap();
                return Err(StatusCode::Failure);
            }
            Ok(protocol::Attrs {
                id,
                attrs: original(),
            })
        }
        async fn read(
            &mut self,
            _: u32,
            h: SftpHandle,
            offset: u64,
            len: u32,
        ) -> StdResult<Data, StatusCode> {
            assert_eq!(h.as_bytes(), b"source");
            assert_eq!((offset, len), (0, 1));
            Err(StatusCode::Eof)
        }
        async fn close(&mut self, _: u32, h: SftpHandle) -> StdResult<Status, StatusCode> {
            if h.as_bytes() == b"source" {
                self.trace.send("source closed").unwrap();
                return Err(StatusCode::Ok);
            }
            assert_eq!(h.as_bytes(), self.invalid);
            self.trace.send("close").unwrap();
            Err(if self.fail_close {
                StatusCode::Failure
            } else {
                StatusCode::Ok
            })
        }
        async fn remove(&mut self, _: u32, path: String) -> StdResult<Status, StatusCode> {
            assert_eq!(self.stage.take(), Some(path));
            self.trace.send("remove").unwrap();
            Err(StatusCode::Ok)
        }
    }
    struct RecheckPeer {
        stage: Option<String>,
        cancel: Option<oneshot::Receiver<Result<SaveOutcome>>>,
        fail_remove: bool,
        trace: std::sync::mpsc::Sender<&'static str>,
    }
    impl russh_sftp::server::Handler for RecheckPeer {
        type Error = StatusCode;
        fn unimplemented(&self) -> StatusCode {
            self.trace.send("unexpected").unwrap();
            StatusCode::Failure
        }
        async fn lstat(&mut self, id: u32, name: String) -> StdResult<protocol::Attrs, StatusCode> {
            let mut attrs = original();
            if name == "/text" {
                if self.stage.is_some() {
                    self.trace.send("recheck source").unwrap();
                    if self.cancel.is_none() {
                        attrs.mtime = Some(8);
                    }
                }
            } else {
                assert_eq!(self.stage.as_ref(), Some(&name));
                self.trace.send("recheck stage").unwrap();
            }
            Ok(protocol::Attrs { id, attrs })
        }
        async fn open(
            &mut self,
            id: u32,
            name: String,
            flags: OpenFlags,
            _: Attrs,
        ) -> StdResult<Handle, StatusCode> {
            let handle = if name == "/text" {
                "source"
            } else {
                assert!(flags.contains(OpenFlags::CREATE | OpenFlags::EXCLUDE));
                assert!(self.stage.replace(name).is_none());
                "stage"
            };
            Ok(Handle {
                id,
                handle: handle.into(),
            })
        }
        async fn fstat(
            &mut self,
            id: u32,
            _: SftpHandle,
        ) -> StdResult<protocol::Attrs, StatusCode> {
            Ok(protocol::Attrs {
                id,
                attrs: original(),
            })
        }
        async fn read(
            &mut self,
            _: u32,
            _: SftpHandle,
            offset: u64,
            len: u32,
        ) -> StdResult<Data, StatusCode> {
            assert_eq!((offset, len), (0, 1));
            Err(StatusCode::Eof)
        }
        async fn close(&mut self, _: u32, h: SftpHandle) -> StdResult<Status, StatusCode> {
            if h.as_bytes() == b"source" {
                self.trace.send("source closed").unwrap();
                if self.stage.is_some() {
                    drop(self.cancel.take().unwrap());
                }
            } else {
                assert_eq!(h.as_bytes(), b"stage");
                self.trace.send("stage closed").unwrap();
            }
            Err(StatusCode::Ok)
        }
        async fn remove(&mut self, _: u32, path: String) -> StdResult<Status, StatusCode> {
            assert_eq!(self.stage.take(), Some(path));
            self.trace.send("remove").unwrap();
            Err(if self.fail_remove {
                StatusCode::PermissionDenied
            } else {
                StatusCode::Ok
            })
        }
        async fn extended(
            &mut self,
            _: u32,
            _: String,
            _: Vec<u8>,
        ) -> StdResult<protocol::Packet, StatusCode> {
            self.trace.send("unexpected rename").unwrap();
            Err(StatusCode::Failure)
        }
    }
    #[tokio::test]
    async fn editor_stage_path_checked_before_source_io() {
        struct Probe(std::sync::mpsc::Sender<String>);
        impl russh_sftp::server::Handler for Probe {
            type Error = StatusCode;
            fn unimplemented(&self) -> StatusCode {
                StatusCode::Failure
            }
            async fn lstat(
                &mut self,
                _: u32,
                name: String,
            ) -> StdResult<protocol::Attrs, StatusCode> {
                self.0.send(name).unwrap();
                Err(StatusCode::NoSuchFile)
            }
        }
        let (trace, events) = std::sync::mpsc::channel();
        let mut sftp = super::super::tests::session(Probe(trace)).await;
        let save = |len| {
            let folder = format!("/é{}", "a".repeat(len - 3usize));
            assert_eq!(folder.len(), len);
            SaveRequest {
                remote: format!("{folder}/x"),
                expect: original(),
                base: digest(b""),
                bytes: Zeroizing::new(Vec::new()),
            }
        };
        let (reply, _keep) = oneshot::channel();
        assert!(matches!(
            sftp.editor_save(save(4066), &reply).await,
            Err(Error::ReplaceUnsupported)
        ));
        sftp.posix_rename = true;
        let (cancelled, rx) = oneshot::channel();
        drop(rx);
        assert!(matches!(
            sftp.editor_save(save(4066), &cancelled).await,
            Err(Error::Cancelled)
        ));
        let valid = save(4065);
        let source = valid.remote.clone();
        assert!(matches!(
            sftp.editor_save(valid, &reply).await,
            Err(Error::MissingSource)
        ));
        assert_eq!(events.try_iter().collect::<Vec<_>>(), [source]);
        let invalid = sftp.editor_save(save(4066), &reply).await;
        assert_eq!(events.try_iter().count(), 0);
        assert!(matches!(invalid, Err(Error::InvalidRemotePath)));
    }

    #[tokio::test]
    async fn editor_recheck_preserves_cleanup_failure_before_rename() {
        for cancel in [false, true] {
            for fail_remove in [false, true] {
                let (trace, events) = std::sync::mpsc::channel();
                let (reply, rx) = oneshot::channel();
                let mut live = Some(rx);
                let mut sftp = super::super::tests::session(RecheckPeer {
                    stage: None,
                    cancel: if cancel { live.take() } else { None },
                    fail_remove,
                    trace,
                })
                .await;
                sftp.posix_rename = true;
                // An empty document still requires a verified exclusive stage.
                let save = SaveRequest {
                    remote: "/text".into(),
                    expect: original(),
                    base: digest(b""),
                    bytes: Zeroizing::new(Vec::new()),
                };
                let Err(err) = sftp.editor_save(save, &reply).await else {
                    panic!("unexpected publication")
                };
                let mut expected = vec![
                    "source closed",
                    "stage closed",
                    "recheck stage",
                    "recheck source",
                ];
                if cancel {
                    expected.push("source closed");
                }
                expected.push("remove");
                assert_eq!(events.try_iter().collect::<Vec<_>>(), expected);
                let primary = if fail_remove {
                    let Error::Cleanup { operation, cleanup } = err else {
                        panic!("lost cleanup error: {err:?}")
                    };
                    assert!(status(&cleanup, StatusCode::PermissionDenied));
                    *operation
                } else {
                    err
                };
                assert!(matches!(
                    (cancel, primary),
                    (false, Error::Conflict) | (true, Error::Cancelled)
                ));
            }
        }
    }

    async fn rejected_handle(reject_stage: bool) {
        for len in [0, 257] {
            for fail_close in [false, true] {
                let (trace, events) = std::sync::mpsc::channel();
                let mut sftp = super::super::tests::session(Peer {
                    reject_stage,
                    invalid: vec![0xab; len],
                    fail_close,
                    stage: None,
                    trace,
                })
                .await;
                sftp.posix_rename = true;
                let (reply, _rx) = oneshot::channel();
                let save = SaveRequest {
                    remote: "/text".into(),
                    expect: original(),
                    base: digest(b""),
                    bytes: Zeroizing::new(b"edit".to_vec()),
                };
                let Err(err) = sftp.editor_save(save, &reply).await else {
                    panic!("invalid handle accepted")
                };
                let seen = events.try_iter().collect::<Vec<_>>();
                if reject_stage {
                    assert_eq!(seen, ["source closed", "open", "close", "remove"])
                } else {
                    assert_eq!(seen, ["open", "close"])
                }
                if fail_close {
                    assert!(
                        matches!(err,Error::Cleanup{operation,cleanup} if matches!(*operation,Error::SftpProtocol) && status(&cleanup,StatusCode::Failure))
                    );
                } else {
                    assert!(matches!(err, Error::SftpProtocol))
                }
            }
        }
    }
    #[tokio::test]
    async fn editor_rejected_source_handle_is_closed() {
        rejected_handle(false).await;
    }
    #[tokio::test]
    async fn editor_rejected_stage_handle_is_closed_and_removed() {
        rejected_handle(true).await;
    }
}
