use crate::{
    Error, Result,
    metrics::{self, Sample},
    transport::control,
};
use russh_sftp::{
    client::{Config, RawSftpSession, error::Error as WireError},
    protocol::{FileAttributes as Attrs, OpenFlags, SftpHandle, StatusCode},
};
use std::{
    hash::{BuildHasher, RandomState},
    path::{Path, PathBuf},
};
use tokio::{
    fs::File,
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::{OwnedSemaphorePermit, mpsc, oneshot},
};

mod compare;
mod editor;
mod encoding;
mod history;
mod merge;
mod mode;
mod progress;
mod resume;
mod speed;
mod stage;
mod sync;
mod tree;
pub use compare::{
    Clash as CompareClash, Row as CompareRow, Side as CompareSide, Verdict as CompareVerdict,
    compare as compare_dirs,
};
pub use editor::{SourceState, TextSnapshot};
pub use encoding::Encoding;
pub use history::History;
pub use merge::{Block, MergeError};
pub use mode::parse as parse_mode;
pub use mode::symbolic as describe_mode;
pub use progress::{Progress, Tracker as ProgressTracker, TransferSample};
pub use resume::{RefuseReason, Resume, plan as plan_resume};
pub use speed::Speed;
pub use sync::{Limits as SyncLimits, Plan as SyncPlan, plan as plan_sync};
pub use tree::{
    Item as TreeItem, Kind as TreeKind, Limits as TreeLimits, Refuse as TreeRefuse,
    ScanError as TreeScanError, Step as TreeStep, plan as plan_tree, scan as scan_tree,
};
// Keep uppercase expansions such as ß → SS out of the filename comparison.
// This is a conservative portability check, not a filesystem-specific collation.
fn upper_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            let mut mapped = c.to_uppercase();
            match (mapped.next(), mapped.next()) {
                (Some(single), None) => single,
                _ => c,
            }
        })
        .collect()
}

/// Occupied spellings in one directory, including non-comparable entries.
#[derive(Default)]
pub struct OccupiedNames {
    lower: std::collections::HashSet<String>,
    upper: std::collections::HashSet<String>,
}

impl OccupiedNames {
    /// Record both keys even if another spelling already occupies one of them.
    pub fn record(&mut self, name: &str) {
        self.lower.insert(name.to_lowercase());
        self.upper.insert(upper_name(name));
    }

    pub fn contains(&self, name: &str) -> bool {
        !self.lower.is_empty()
            && (self.lower.contains(&name.to_lowercase()) || self.upper.contains(&upper_name(name)))
    }
}

/// Conflicts with the lines each side holds, for a three-column save view.
/// Refused above `merge::MAX_LINES` lines on any side instead of a partial answer.
pub fn text_blocks(
    base: &str,
    local: &str,
    remote: &str,
) -> std::result::Result<Vec<Block>, MergeError> {
    merge::blocks(base, local, remote)
}
/// Base line ranges that both the local edit and the current server text changed,
/// for a three-version view of a save conflict. Refused above `merge::MAX_LINES`
/// lines on any side instead of returning a partial answer.
pub fn text_conflicts(
    base: &str,
    local: &str,
    remote: &str,
) -> std::result::Result<Vec<(usize, usize)>, MergeError> {
    let local_hunks = merge::hunks(base, local)?;
    let remote_hunks = merge::hunks(base, remote)?;
    Ok(merge::conflicts(&local_hunks, &remote_hunks))
}
const CHUNK: usize = 32 * 1024;
const MAX_FILE_BYTES: u64 = 1 << 40;

#[derive(Clone, Copy, Debug)]
pub struct TransferLimits {
    pub max_file_bytes: u64,
    pub max_entries: usize,
}
impl Default for TransferLimits {
    fn default() -> Self {
        Self {
            max_file_bytes: 1024 * 1024 * 1024,
            max_entries: 10_000,
        }
    }
}
/// What one recursive upload actually did. Directories and files count only
/// what the server confirmed, so a stopped walk reports its real progress.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TreeReport {
    pub dirs: usize,
    pub files: usize,
    pub bytes: u64,
}
#[derive(Debug)]
pub struct Directory {
    pub path: String,
    pub entries: Vec<Entry>,
}
#[derive(Debug)]
pub struct Entry {
    pub name: String,
    pub size: Option<u64>,
    pub mode: Option<u32>,
    pub modified: Option<u32>,
}
impl Entry {
    pub fn is_dir(&self) -> bool {
        self.mode.is_some_and(|mode| mode & 0o170000 == 0o040000)
    }
}

/// Portable single name, never a path, DOS device name, or alternate data stream.
pub fn validate_basename(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > 255
        || name.ends_with(['.', ' '])
        || name
            .chars()
            .any(|c| c.is_control() || "/\\<>:\"|?*".contains(c))
    {
        return Err(Error::InvalidBasename);
    }
    let device = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    let numbered = ["COM", "LPT"].into_iter().any(|prefix| {
        matches!(
            device.strip_prefix(prefix),
            Some("1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
        )
    });
    if numbered
        || matches!(
            device.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
    {
        return Err(Error::InvalidBasename);
    }
    Ok(())
}
fn path(p: &str) -> Result<&str> {
    if p.is_empty() || p.len() > 4096 || p.chars().any(char::is_control) {
        return Err(Error::InvalidRemotePath);
    }
    Ok(p)
}
fn join(dir: &str, name: &str) -> Result<String> {
    validate_basename(name)?;
    path(dir)?;
    let joined = format!("{}/{name}", dir.trim_end_matches('/'));
    path(&joined)?;
    Ok(joined)
}

fn upload_stage(dir: &str, nonce: u64) -> Result<String> {
    join(dir, &format!(".portico-{nonce:016x}.part"))
}

// Use exactly the same parents during preflight and transfer, including `/`.
fn tree_file_parts<'a>(root: &str, relative: &'a str) -> (&'a str, String, &'a str) {
    match relative.rsplit_once('/') {
        Some((dir, name)) => (dir, format!("{}/{dir}", root.trim_end_matches('/')), name),
        None => ("", root.to_owned(), relative),
    }
}

/// Cancellation, pause and publish share one synchronised transition. An
/// in-flight chunk may finish after pause, but the next chunk and the final
/// rename wait. Once publication has begun its actual outcome wins.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Phase {
    #[default]
    Active,
    Paused,
    Cancelled,
    Publishing,
    Unconfirmed,
}
#[derive(Clone)]
pub struct TransferGate {
    phase: tokio::sync::watch::Sender<Phase>,
    /// The last offset the worker reported. `watch` keeps only the current
    /// value, so a slow pane reads the newest offset instead of a backlog.
    progress: tokio::sync::watch::Sender<Option<Progress>>,
}
impl Default for TransferGate {
    fn default() -> Self {
        Self {
            phase: tokio::sync::watch::channel(Phase::Active).0,
            progress: tokio::sync::watch::channel(None).0,
        }
    }
}
impl TransferGate {
    fn transition(&self, from: Phase, to: Phase) -> bool {
        self.phase.send_if_modified(|phase| {
            if *phase != from {
                return false;
            }
            *phase = to;
            true
        })
    }
    pub fn try_cancel(&self) -> bool {
        self.phase.send_if_modified(|phase| {
            if !matches!(phase, Phase::Active | Phase::Paused) {
                return false;
            }
            *phase = Phase::Cancelled;
            true
        })
    }
    pub fn set_paused(&self, paused: bool) -> bool {
        if paused {
            self.transition(Phase::Active, Phase::Paused)
        } else {
            self.transition(Phase::Paused, Phase::Active)
        }
    }
    async fn checkpoint(&self) -> Result<()> {
        let current = *self.phase.borrow();
        if current == Phase::Active {
            return Ok(());
        }
        if current != Phase::Paused {
            return Err(Error::Cancelled);
        }
        let mut rx = self.phase.subscribe();
        let state = *rx
            .wait_for(|s| *s != Phase::Paused)
            .await
            .map_err(|_| Error::Cancelled)?;
        if state == Phase::Active {
            Ok(())
        } else {
            Err(Error::Cancelled)
        }
    }
    async fn begin_publish(&self) -> Result<()> {
        loop {
            self.checkpoint().await?;
            if self.transition(Phase::Active, Phase::Publishing) {
                return Ok(());
            }
        }
    }
    fn mark_unconfirmed(&self) {
        self.transition(Phase::Publishing, Phase::Unconfirmed);
    }
    /// A tree copy publishes several files through one gate. Once a file has
    /// been published the phase has to return to `Active`, or the next file
    /// would read the finished publication as a cancellation. Only a gate that
    /// is still `Publishing` is reset, so a cancellation that arrived before
    /// this file was published is preserved and stops the walk.
    fn finish_step(&self) -> Result<()> {
        let reset = self.phase.send_if_modified(|phase| {
            if *phase == Phase::Publishing {
                *phase = Phase::Active;
                true
            } else {
                false
            }
        });
        if reset {
            return Ok(());
        }
        match *self.phase.borrow() {
            Phase::Active | Phase::Paused => Ok(()),
            Phase::Publishing | Phase::Cancelled | Phase::Unconfirmed => Err(Error::Cancelled),
        }
    }
    pub fn unconfirmed(&self) -> bool {
        *self.phase.borrow() == Phase::Unconfirmed
    }
    /// Report the file offset already written on the destination. A repeated
    /// offset does not wake the pane, so a chunk loop may call this freely.
    pub(crate) fn report(&self, done: u64) {
        self.progress.send_if_modified(|current| {
            let reported = *current;
            if reported.is_some_and(|p| p.done == done) {
                return false;
            }
            *current = Some(Progress {
                done,
                total: reported.map_or(0, |p| p.total),
            });
            true
        });
    }
    /// The first observation contains both the total and the verified local
    /// prefix. Publishing these together keeps pre-existing bytes out of the
    /// rate estimate and prevents foreign data from being counted as received.
    fn announce(&self, total: u64, verified: u64) {
        self.progress.send_replace(Some(Progress {
            done: verified,
            total,
        }));
    }
    /// Where the pane reads progress from. The receiver is created before the
    /// transfer starts, so the first sample cannot be missed.
    pub fn progress(&self) -> tokio::sync::watch::Receiver<Option<Progress>> {
        self.progress.subscribe()
    }
}
// A dropped request may strand the worker inside a pause. Wake it even if
// the controller disappears without sending a separate cancellation.
struct CancelOnDrop(TransferGate);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.try_cancel();
    }
}

type Reply<T> = oneshot::Sender<Result<T>>;
enum Job {
    EditorRead(String, Reply<editor::Readback>),
    EditorSave(Box<editor::SaveRequest>, Reply<editor::SaveOutcome>),
    List(String, Reply<Directory>),
    Upload(
        PathBuf,
        String,
        String,
        Option<u64>,
        TransferGate,
        Reply<u64>,
    ),
    Download(String, PathBuf, String, TransferGate, Reply<u64>),
    Remove(String, String, bool, Reply<()>),
    Chmod(String, String, u32, u32, Reply<u32>),
    /// Create one remote directory, never an existing one.
    Mkdir(String, Reply<()>),
    /// Compare a whole remote file with the local source byte for byte.
    Verify(PathBuf, String, u64, Reply<bool>),
    /// One read-only poll of fixed Linux counters on this channel.
    Metrics(Reply<Sample>),
    Close(Reply<()>),
}

/// A serialized SFTP v3 channel on the authenticated SSH connection. A dropped
/// transfer future stops at the next request boundary and cleans up the stage;
/// a previously dispatched publish cannot be canceled. Lost transport can
/// prevent remote cleanup.
pub struct TransferSession {
    jobs: mpsc::Sender<Job>,
    max_file_bytes: u64,
    editor_scope: std::sync::Arc<()>,
}
impl TransferSession {
    pub(crate) async fn new(
        io: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
        limits: TransferLimits,
        slot: OwnedSemaphorePermit,
    ) -> Result<Self> {
        let raw = RawSftpSession::new_with_config(
            io,
            Config {
                max_packet_len: 256 * 1024,
                max_concurrent_reads: 1,
                max_concurrent_writes: 1,
                ..Default::default()
            },
        );
        let init = control("initialize SFTP", raw.init()).await?;
        if init.version != 3 {
            return Err(Error::SftpProtocol);
        }
        // RawSftpSession exposes v3 attributes only: extended pairs and hard
        // links are neither reported nor preserved by a POSIX rename.
        let posix_rename = init
            .extensions
            .get("posix-rename@openssh.com")
            .is_some_and(|v| v == "1");
        let statvfs = init
            .extensions
            .get("statvfs@openssh.com")
            .is_some_and(|v| v == "2");
        let (jobs, mut queue) = mpsc::channel(1);
        tokio::spawn(async move {
            let mut sftp = Sftp {
                raw,
                limits,
                posix_rename,
                statvfs,
                pending: stage::Pending::default(),
                previous_ticks: None,
                info: None,
            };
            while let Some(job) = queue.recv().await {
                match job {
                    Job::EditorRead(path, reply) => {
                        if !reply.is_closed() {
                            let result = sftp.editor_read(&path, &reply).await;
                            let _ = reply.send(result);
                        }
                    }
                    Job::EditorSave(save, reply) => {
                        if !reply.is_closed() {
                            let result = sftp.editor_save(*save, &reply).await;
                            let _ = reply.send(result);
                        }
                    }
                    Job::List(path, reply) => {
                        if !reply.is_closed() {
                            let result = sftp.read_dir(&path, &reply).await;
                            let _ = reply.send(result);
                        }
                    }
                    Job::Upload(local, dir, name, expected, gate, reply) => {
                        if !reply.is_closed() {
                            let result = sftp
                                .upload(&local, &dir, &name, expected, &gate, &reply)
                                .await;
                            let _ = reply.send(result);
                        }
                    }
                    Job::Download(remote, dir, name, gate, reply) => {
                        if !reply.is_closed() {
                            let result = sftp.download(&remote, &dir, &name, &gate, &reply).await;
                            let _ = reply.send(result);
                        }
                    }
                    Job::Remove(dir, name, is_dir, reply) => {
                        if !reply.is_closed() {
                            let result = sftp.remove(&dir, &name, is_dir).await;
                            let _ = reply.send(result);
                        }
                    }
                    Job::Chmod(dir, name, shown, requested, reply) => {
                        if !reply.is_closed() {
                            let result = sftp.set_permissions(&dir, &name, shown, requested).await;
                            let _ = reply.send(result);
                        }
                    }
                    Job::Mkdir(remote, reply) => {
                        if !reply.is_closed() {
                            let result = sftp.make_dir(&remote).await;
                            let _ = reply.send(result);
                        }
                    }
                    Job::Verify(local, remote, length, reply) => {
                        if !reply.is_closed() {
                            let result = sftp.verify(&local, &remote, length, &reply).await;
                            let _ = reply.send(result);
                        }
                    }
                    Job::Metrics(reply) => {
                        if !reply.is_closed() {
                            let result = sftp.metrics(&reply).await;
                            let _ = reply.send(result);
                        }
                    }
                    Job::Close(reply) => {
                        let result = sftp.raw.close_session().map_err(Error::from);
                        drop(sftp);
                        drop(slot);
                        let _ = reply.send(result);
                        return;
                    }
                }
            }
        });
        Ok(Self {
            jobs,
            max_file_bytes: limits.max_file_bytes.min(MAX_FILE_BYTES),
            editor_scope: std::sync::Arc::new(()),
        })
    }
    async fn dispatch<T>(&mut self, make: impl FnOnce(Reply<T>) -> Job) -> Result<T> {
        let (tx, rx) = oneshot::channel();
        self.jobs
            .send(make(tx))
            .await
            .map_err(|_| Error::SftpProtocol)?;
        rx.await.map_err(|_| Error::SftpProtocol)?
    }
    pub async fn read_dir(&mut self, remote: &str) -> Result<Directory> {
        path(remote)?;
        self.dispatch(|reply| Job::List(remote.to_owned(), reply))
            .await
    }
    /// Publish under a new name. The destination is never unlinked or opened
    /// for writing. Publish uses v3 non-overwriting RENAME, not POSIX replace.
    pub async fn upload(
        &mut self,
        local_file: &Path,
        remote_dir: &str,
        basename: &str,
    ) -> Result<u64> {
        self.upload_controlled(local_file, remote_dir, basename, TransferGate::default())
            .await
    }
    /// Same checks as the standard transfer; the gate arbitrates cancellation.
    pub async fn upload_controlled(
        &mut self,
        local_file: &Path,
        remote_dir: &str,
        basename: &str,
        gate: TransferGate,
    ) -> Result<u64> {
        self.upload_with_size(local_file, remote_dir, basename, None, gate)
            .await
    }
    async fn upload_with_size(
        &mut self,
        local_file: &Path,
        remote_dir: &str,
        basename: &str,
        expected: Option<u64>,
        gate: TransferGate,
    ) -> Result<u64> {
        join(remote_dir, basename)?;
        let _cancel_on_drop = CancelOnDrop(gate.clone());
        self.dispatch(|reply| {
            Job::Upload(
                local_file.to_owned(),
                remote_dir.to_owned(),
                basename.to_owned(),
                expected,
                gate,
                reply,
            )
        })
        .await
    }
    /// Stage the file privately; publish without replacing an existing entry.
    pub async fn download(
        &mut self,
        remote: &str,
        local_dir: &Path,
        basename: &str,
    ) -> Result<u64> {
        self.download_controlled(remote, local_dir, basename, TransferGate::default())
            .await
    }
    /// Same checks as the standard transfer; the gate arbitrates cancellation.
    pub async fn download_controlled(
        &mut self,
        remote: &str,
        local_dir: &Path,
        basename: &str,
        gate: TransferGate,
    ) -> Result<u64> {
        path(remote)?;
        validate_basename(basename)?;
        let _cancel_on_drop = CancelOnDrop(gate.clone());
        self.dispatch(|reply| {
            Job::Download(
                remote.to_owned(),
                local_dir.to_owned(),
                basename.to_owned(),
                gate,
                reply,
            )
        })
        .await
    }
    pub async fn close(mut self) -> Result<()> {
        self.dispatch(Job::Close).await
    }
    /// One read-only poll over this channel: fixed `/proc` files and, when the
    /// server offers it, `statvfs@openssh.com` for `/`. The UI cannot choose
    /// paths, commands or accounts; every counter that cannot be read is `None`.
    pub async fn metrics(&mut self) -> Result<Sample> {
        self.dispatch(Job::Metrics).await
    }
    /// Remove one named entry the user confirmed in the listing. The type must
    /// still match what was shown; a directory is removed only when empty and a
    /// symbolic link removes the link, never its target. No recursive delete.
    pub async fn remove(&mut self, remote_dir: &str, basename: &str, is_dir: bool) -> Result<()> {
        join(remote_dir, basename)?;
        self.dispatch(|reply| {
            Job::Remove(remote_dir.to_owned(), basename.to_owned(), is_dir, reply)
        })
        .await
    }
    /// Create one remote directory. Never recursive on the server side and
    /// never silent over an existing name: the caller creates parents first,
    /// from the plan, so an unexpected entry stops the copy instead of being
    /// merged into.
    pub async fn mkdir(&mut self, remote: &str) -> Result<()> {
        path(remote)?;
        self.dispatch(|reply| Job::Mkdir(remote.to_owned(), reply))
            .await
    }
    /// Upload a local directory tree into `remote_dir`: every directory is
    /// created in plan order, every file is published through the ordinary
    /// non-overwriting upload, and every published file is then compared with
    /// the local source byte for byte. A refusal, a mismatch or a cancellation
    /// stops the walk at that step. Nothing already published is removed, so
    /// the peer holds exactly the entries that were confirmed before the stop;
    /// the caller learns where it stopped from the returned error.
    pub async fn upload_tree(
        &mut self,
        local_root: &Path,
        remote_dir: &str,
        limits: tree::Limits,
    ) -> Result<TreeReport> {
        self.upload_tree_controlled(local_root, remote_dir, limits, TransferGate::default())
            .await
    }
    /// Same walk as `upload_tree`; the gate arbitrates pause and cancellation
    /// between steps and inside each file.
    pub async fn upload_tree_controlled(
        &mut self,
        local_root: &Path,
        remote_dir: &str,
        limits: tree::Limits,
        gate: TransferGate,
    ) -> Result<TreeReport> {
        self.copy_tree(local_root, remote_dir, limits, gate, None)
            .await
    }

    /// Sync one new child of the selected folder. Include the new root in the
    /// report, but never create it if the local tree fails validation.
    pub async fn upload_new_folder(
        &mut self,
        selected: &Path,
        remote_parent: &str,
        name: &str,
        limits: tree::Limits,
        gate: TransferGate,
    ) -> Result<TreeReport> {
        let target = join(remote_parent, name)?;
        tree::check_dirs(selected, "")?;
        self.copy_tree(&selected.join(name), &target, limits, gate, Some(selected))
            .await
    }

    async fn copy_tree(
        &mut self,
        local_root: &Path,
        remote_dir: &str,
        limits: tree::Limits,
        gate: TransferGate,
        create_under: Option<&Path>,
    ) -> Result<TreeReport> {
        path(remote_dir)?;
        let steps =
            tree::scan(local_root, limits).map_err(|e| Error::TreeRefused(format!("{e:?}")))?;
        let root = remote_dir.trim_end_matches('/');
        // Check the whole plan before creating even the root. A short leaf
        // may fit while its fixed-width temporary sibling does not.
        for step in &steps {
            match step {
                tree::Step::Dir(dir) => {
                    path(&format!("{root}/{dir}"))?;
                }
                tree::Step::File { path: file, size } => {
                    if *size > self.max_file_bytes {
                        return Err(Error::Limit("upload bytes"));
                    }
                    let (_, parent, name) = tree_file_parts(remote_dir, file);
                    join(&parent, name)?;
                    upload_stage(&parent, 0)?;
                }
            }
        }
        let mut report = TreeReport::default();
        let check_source = |dir: &str| {
            if let Some(selected) = create_under {
                tree::check_dirs(selected, "")?;
            }
            tree::check_dirs(local_root, dir)
        };
        if create_under.is_some() {
            gate.checkpoint().await?;
            check_source("")?;
            self.mkdir(remote_dir).await?;
            report.dirs += 1;
            check_source("")?;
        }
        for step in steps {
            gate.checkpoint().await?;
            match step {
                tree::Step::Dir(relative) => {
                    check_source(&relative)?;
                    self.mkdir(&format!("{root}/{relative}")).await?;
                    report.dirs += 1;
                }
                tree::Step::File {
                    path: relative,
                    size,
                } => {
                    let (dir, parent, name) = tree_file_parts(remote_dir, &relative);
                    check_source(dir)?;
                    let local = local_root.join(&relative);
                    let written = self
                        .upload_with_size(&local, &parent, name, Some(size), gate.clone())
                        .await?;
                    if written != size {
                        return Err(Error::LengthChanged);
                    }
                    check_source(dir)?;
                    if !self
                        .verify_file(&local, &join(&parent, name)?, size)
                        .await?
                    {
                        return Err(Error::TreeMismatch(relative));
                    }
                    // One shared gate covers the whole walk; the published
                    // file must hand it back before the next step.
                    gate.finish_step()?;
                    report.files += 1;
                    report.bytes += written;
                }
            }
        }
        Ok(report)
    }
    /// Compare one published file with the local source; the answer is `false`
    /// when the server holds different bytes, not an error.
    async fn verify_file(&mut self, local: &Path, remote: &str, length: u64) -> Result<bool> {
        path(remote)?;
        self.dispatch(|reply| Job::Verify(local.to_owned(), remote.to_owned(), length, reply))
            .await
    }
    /// Replace the nine permission bits of one entry the row showed with
    /// `shown`. The type is preserved, the listing is re-checked, and the
    /// server's own answer is verified before a new mode is reported.
    pub async fn set_permissions(
        &mut self,
        remote_dir: &str,
        basename: &str,
        shown: u32,
        requested: u32,
    ) -> Result<u32> {
        join(remote_dir, basename)?;
        self.dispatch(|reply| {
            Job::Chmod(
                remote_dir.to_owned(),
                basename.to_owned(),
                shown,
                requested,
                reply,
            )
        })
        .await
    }
}

struct Sftp {
    pending: stage::Pending,
    raw: RawSftpSession,
    limits: TransferLimits,
    posix_rename: bool,
    statvfs: bool,
    /// Aggregate CPU ticks from the previous poll, for the usage delta.
    previous_ticks: Option<[u64; 8]>,
    info: Option<metrics::HostInfo>,
}
impl Sftp {
    /// Read one fixed counter file with its own cap. A missing or unreadable
    /// file yields an empty string: that counter is unknown, not zero.
    async fn counter(
        &self,
        path: &str,
        cap: usize,
        stop: Stop,
        receiver: &Reply<Sample>,
    ) -> String {
        const READ: u32 = 4096;
        if receiver.is_closed() {
            return String::new();
        }
        let opened = control(
            "open host counter",
            self.raw.open(path, OpenFlags::READ, Attrs::default()),
        )
        .await;
        let Ok(opened) = opened else {
            return String::new();
        };
        let handle = opened.handle;
        let mut bytes = Vec::with_capacity(cap.min(READ as usize));
        let mut result = Ok(());
        for _ in 0..64 {
            if receiver.is_closed() || bytes.len() >= cap {
                break;
            }
            let want = (cap - bytes.len()).min(READ as usize) as u32;
            match control(
                "read host counter",
                self.raw.read(&handle, bytes.len() as u64, want),
            )
            .await
            {
                Err(Error::Sftp(WireError::Status(ref s))) if s.status_code == StatusCode::Eof => {
                    break;
                }
                Err(e) => {
                    result = Err(e);
                    break;
                }
                Ok(reply) => {
                    if reply.data.is_empty() || reply.data.len() > want as usize {
                        result = Err(Error::SftpProtocol);
                        break;
                    }
                    bytes.extend_from_slice(&reply.data);
                    if stop.reached(&bytes) {
                        break;
                    }
                }
            }
        }
        let closed = self.close(&handle).await;
        if result.is_err() || closed.is_err() {
            return String::new();
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }
    /// Root filesystem via the OpenSSH extension, if the server negotiated v2.
    async fn disk(&self) -> Option<metrics::Disk> {
        if !self.statvfs {
            return None;
        }
        let vfs = control("statvfs", self.raw.statvfs("/")).await.ok()?;
        metrics::root_disk(
            vfs.fragment_size,
            vfs.blocks,
            vfs.blocks_free,
            vfs.blocks_avail,
        )
    }
    async fn metrics(&mut self, receiver: &Reply<Sample>) -> Result<Sample> {
        let files = &metrics::FILES;
        let stat = self
            .counter(files.stat.0, files.stat.1, Stop::Line, receiver)
            .await;
        let mem = self
            .counter(files.mem.0, files.mem.1, Stop::Meminfo, receiver)
            .await;
        let up = self
            .counter(files.uptime.0, files.uptime.1, Stop::Line, receiver)
            .await;
        let load = self
            .counter(files.load.0, files.load.1, Stop::Line, receiver)
            .await;
        if self.info.is_none() && !receiver.is_closed() {
            let os = self
                .counter(files.os.0, files.os.1, Stop::None, receiver)
                .await;
            let model = self
                .counter(files.model.0, files.model.1, Stop::CpuModel, receiver)
                .await;
            let cpus = self
                .counter(files.cpus.0, files.cpus.1, Stop::Line, receiver)
                .await;
            if !receiver.is_closed() {
                self.info = Some(metrics::describe(&os, &model, &cpus));
            }
        }
        let ticks = metrics::cpu_ticks(&stat);
        let sample = Sample {
            cpu: metrics::cpu_usage(self.previous_ticks, ticks),
            memory: metrics::memory(&mem),
            disk: if receiver.is_closed() {
                None
            } else {
                self.disk().await
            },
            uptime: metrics::uptime(&up),
            load: metrics::load_one(&load),
            info: self.info.clone().unwrap_or_default(),
        };
        self.previous_ticks = ticks;
        Ok(sample)
    }
    async fn read_dir(&self, remote: &str, reply: &Reply<Directory>) -> Result<Directory> {
        let names = control("resolve remote directory", self.raw.realpath(remote))
            .await?
            .files;
        let [name] = names.as_slice() else {
            return Err(Error::SftpProtocol);
        };
        let canonical =
            std::str::from_utf8(name.filename.as_bytes()).map_err(|_| Error::InvalidRemotePath)?;
        path(canonical)?;
        active(reply)?;
        let handle = control("open remote directory", self.raw.opendir(canonical))
            .await?
            .handle;
        let list = self.read_entries(&handle, reply).await;
        let mut entries = combine(list, self.close(&handle).await)?;
        entries.sort_unstable_by(|a, b| {
            b.is_dir()
                .cmp(&a.is_dir())
                .then_with(|| a.name.cmp(&b.name))
        });
        Ok(Directory {
            path: canonical.to_owned(),
            entries,
        })
    }
    async fn read_entries(
        &self,
        handle: &SftpHandle,
        reply: &Reply<Directory>,
    ) -> Result<Vec<Entry>> {
        let h = checked_handle(handle)?;
        let mut entries = Vec::new();
        let mut used = 0;
        loop {
            active(reply)?;
            let names = match control("read remote directory page", self.raw.readdir(h)).await {
                Err(e) if status(&e, StatusCode::Eof) => break,
                other => other?.files,
            };
            if names.is_empty()
                || names.len() > self.limits.max_entries.min(100_000).saturating_sub(used)
            {
                return Err(Error::Limit("SFTP directory entries"));
            }
            used += names.len();
            for name in names {
                if let Ok(filename) = std::str::from_utf8(name.filename.as_bytes())
                    && validate_basename(filename).is_ok()
                {
                    entries.push(Entry {
                        name: filename.into(),
                        size: name.attrs.size,
                        mode: name.attrs.permissions,
                        modified: name.attrs.mtime,
                    });
                }
            }
        }
        // A directory and a file with the same name sort into different groups,
        // but both would address the same path. Reject before combining CLOSE.
        let mut seen = std::collections::HashSet::with_capacity(entries.len());
        if entries
            .iter()
            .any(|entry| !seen.insert(entry.name.as_str()))
        {
            return Err(Error::SftpProtocol);
        }
        Ok(entries)
    }
    async fn upload(
        &self,
        local_file: &Path,
        remote_dir: &str,
        basename: &str,
        expected: Option<u64>,
        gate: &TransferGate,
        reply: &Reply<u64>,
    ) -> Result<u64> {
        let dst = join(remote_dir, basename)?;
        // The source may have waited in the queue since the user selected it.
        // Check the immediate parent first, then the leaf without following links.
        let parent = local_file
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        check_transfer_parent(parent).await?;
        let meta = control(
            "local upload metadata",
            tokio::fs::symlink_metadata(local_file),
        )
        .await?;
        if !meta.is_file() {
            return Err(Error::NotAFile);
        }
        let mut source = control("open upload source", File::open(local_file)).await?;
        let metadata = control("upload metadata", source.metadata()).await?;
        if !metadata.is_file() {
            return Err(Error::NotAFile);
        }
        // Enforce the scanned budget on the open handle before remote staging.
        let length = metadata.len();
        if expected.is_some_and(|planned| planned != length) {
            return Err(Error::LengthChanged);
        }
        if length > self.limits.max_file_bytes.min(MAX_FILE_BYTES) {
            return Err(Error::Limit("upload bytes"));
        }
        let dst = dst.as_str();
        let stage = upload_stage(remote_dir, RandomState::new().hash_one(dst))?;
        let stage = stage.as_str();
        if stage == dst {
            return Err(Error::InvalidBasename);
        }
        gate.checkpoint().await?;
        active(reply)?;
        // Announce only a transfer that passed local and remote path checks.
        gate.announce(length, 0);
        match control("check remote destination", self.raw.lstat(dst)).await {
            Ok(_) => return Err(Error::DestinationExists),
            Err(ref e) if status(e, StatusCode::NoSuchFile) => {}
            Err(e) => return Err(e),
        }
        // Cancellation during LSTAT need not close the reply channel.
        gate.checkpoint().await?;
        active(reply)?;
        let attrs = Attrs {
            permissions: Some(0o600),
            ..Attrs::default()
        };
        let flags = OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE;
        // Never unlink an unacknowledged or failed exclusive creation.
        let handle = control(
            "create exclusive remote stage",
            self.raw.open(stage, flags, attrs),
        )
        .await?
        .handle;
        let result = self
            .write_file(&mut source, &handle, length, gate, reply)
            .await;
        let closed = self.close(&handle).await;
        let result = async {
            let count = combine(result, closed)?;
            active(reply)?;
            gate.begin_publish().await?;
            match control("publish remote file", self.raw.rename(stage, dst)).await {
                Ok(_) => Ok(count),
                Err(ref e)
                    if status(e, StatusCode::Failure)
                        && control("check remote destination", self.raw.lstat(dst))
                            .await
                            .is_ok() =>
                {
                    Err(Error::DestinationExists)
                }
                Err(e @ Error::Sftp(WireError::Status(_))) => Err(e),
                Err(e) => {
                    gate.mark_unconfirmed();
                    Err(Error::PublishUnconfirmed(Box::new(e)))
                }
            }
        }
        .await;
        if result.is_ok() {
            return result;
        }
        let cleanup = match control("remove remote stage", self.raw.remove(stage)).await {
            Err(ref e) if status(e, StatusCode::NoSuchFile) => Ok(()),
            other => other.map(drop),
        };
        combine(result, cleanup)
    }
    async fn write_file(
        &self,
        source: &mut File,
        handle: &SftpHandle,
        length: u64,
        gate: &TransferGate,
        reply: &Reply<u64>,
    ) -> Result<u64> {
        let h = checked_handle(handle)?;
        let staged = self.fstat(h).await?;
        if regular_size(&staged)? != 0 || staged.permissions.is_none_or(|m| m & 0o7077 != 0) {
            return Err(Error::SftpProtocol);
        }
        let mut chunk = vec![0u8; CHUNK];
        let mut offset = 0;
        while offset < length {
            gate.checkpoint().await?;
            active(reply)?;
            let count = (length - offset).min(CHUNK as u64) as usize;
            let n = control("read upload source", source.read(&mut chunk[..count])).await?;
            if n == 0 {
                return Err(Error::LengthChanged);
            }
            control(
                "stream upload chunk",
                self.raw.write(h, offset, chunk[..n].to_vec()),
            )
            .await?;
            offset += n as u64;
            gate.report(offset);
        }
        if control("check upload length", source.read(&mut chunk[..1])).await? != 0 {
            return Err(Error::LengthChanged);
        }
        let finished = self.fstat(h).await?;
        if regular_size(&finished)? != length {
            return Err(Error::LengthChanged);
        }
        if finished.permissions.is_none_or(|m| m & 0o7077 != 0) {
            return Err(Error::SftpProtocol);
        }
        Ok(offset)
    }
    async fn download(
        &mut self,
        remote: &str,
        local_dir: &Path,
        basename: &str,
        gate: &TransferGate,
        reply: &Reply<u64>,
    ) -> Result<u64> {
        // Inspect the selected name, not only the resolved destination. These
        // checks do not pin the directory or any of its ancestors.
        check_transfer_parent(local_dir).await?;
        let dir = control(
            "resolve download directory",
            tokio::fs::canonicalize(local_dir),
        )
        .await?;
        let dst = dir.join(basename);
        match control("check local destination", tokio::fs::symlink_metadata(&dst)).await {
            Ok(_) => return Err(Error::DestinationExists),
            Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        check_transfer_parent(local_dir).await?;
        let announced = control("stat remote path", self.raw.lstat(remote))
            .await?
            .attrs;
        let length = regular_size(&announced)?;
        let limit = self.limits.max_file_bytes.min(MAX_FILE_BYTES);
        if length > limit {
            return Err(Error::Limit("download bytes"));
        }
        active(reply)?;
        let version = stage::stage_name(remote, basename, announced.mtime.unwrap_or(0), length);
        // One remote handle carries both the prefix check and the suffix fetch.
        let handle = control(
            "open download source",
            self.raw.open(remote, OpenFlags::READ, Attrs::default()),
        )
        .await?
        .handle;
        // A failed OPEN must leave the session's resumable stage intact.
        let mut cached = self.pending.take(remote, &dst, &version);
        // Resolve the private stage and the resume offset. A local stage whose
        // bytes are not the announced document's prefix is proven foreign (a
        // name, a size and a time are only a hint, never an identity), so it is
        // discarded and the file is fetched again from zero. Refusing forever
        // would leave the download impossible while the hidden stage stayed.
        let mut restarted = false;
        let (part, start, mut out) = loop {
            let stage = match cached.take() {
                Some(p) => Ok(p),
                None => {
                    let (r, d, v) = (remote.to_owned(), dst.clone(), version.clone());
                    local_fs(move || stage::Part::create(r, d, v)).await
                }
            };
            let (part, (writer, local_len)) = match stage.and_then(|part| {
                let writer = part.writer()?;
                Ok((part, writer))
            }) {
                Ok(ready) => ready,
                Err(e) => return combine(Err(e), self.close(&handle).await),
            };
            let mut out = File::from_std(writer);
            let start = match resume::plan(Some(local_len), length, limit) {
                resume::Resume::Refuse(resume::RefuseReason::TooLarge) => {
                    let _ = self.close(&handle).await;
                    return Err(Error::Limit("download bytes"));
                }
                resume::Resume::Refuse(resume::RefuseReason::LocalLonger) => {
                    let _ = self.close(&handle).await;
                    self.pending.remember(part);
                    return Err(Error::StageChanged);
                }
                resume::Resume::Restart => 0,
                resume::Resume::AppendFrom(n) => n,
                resume::Resume::AlreadyComplete => length,
            };
            if start == 0 {
                break (part, start, out);
            }
            match self
                .check_prefix(&mut out, &handle, &announced, start, gate, reply)
                .await
            {
                Ok(()) => break (part, start, out),
                Err(Error::StageChanged) if !restarted => {
                    restarted = true;
                    // Close the local handle before the stage so its own
                    // temporary file is really removed, never left unelidable.
                    drop(out);
                    drop(part);
                }
                Err(e) => {
                    let _ = self.close(&handle).await;
                    self.pending.remember(part);
                    return Err(e);
                }
            }
        };
        // Fetch the missing suffix on the same handle. Empty and fully staged
        // files go through the EOF check too.
        let result = async {
            let transfer = async {
                gate.announce(length, start);
                self.read_stream(
                    &mut out,
                    &handle,
                    &announced,
                    length,
                    (start, Some(gate)),
                    reply,
                )
                .await
            }
            .await;
            combine(transfer, self.close(&handle).await)?;
            control("flush download", out.flush()).await?;
            control("sync download", out.sync_all()).await?;
            let current = control("recheck download path", self.raw.lstat(remote))
                .await?
                .attrs;
            check_stamp(&current, &announced)?;
            active(reply)
        }
        .await;
        // Wait for pending local I/O before parking the descriptor or publishing.
        drop(out.into_std().await);
        if let Err(e) = result {
            self.pending.remember(part);
            return Err(e);
        }
        active(reply)?;
        gate.begin_publish().await?;
        local_fs(move || part.publish(length)).await?;
        self.pending.complete(remote, &dst, basename, &version);
        Ok(length)
    }
    async fn check_prefix<T>(
        &self,
        out: &mut File,
        handle: &SftpHandle,
        announced: &Attrs,
        start: u64,
        gate: &TransferGate,
        reply: &Reply<T>,
    ) -> Result<()> {
        let h = checked_handle(handle)?;
        check_stamp(&self.fstat(h).await?, announced)?;
        // No trusted server digest is available here: metadata and sample
        // windows are insufficient. Compare all existing bytes in bounded
        // chunks, leaving the cursor at the first missing byte.
        if start > 0 {
            let mut prefix = vec![0u8; CHUNK];
            let mut offset = 0;
            while offset < start {
                gate.checkpoint().await?;
                active(reply)?;
                let n = (start - offset).min(CHUNK as u64) as u32;
                let bytes = control("verify download prefix", self.raw.read(h, offset, n))
                    .await?
                    .data;
                if bytes.is_empty() || bytes.len() > n as usize {
                    return Err(Error::LengthChanged);
                }
                let local = &mut prefix[..bytes.len()];
                control("read download prefix", out.read_exact(local))
                    .await
                    .map_err(|e| match e {
                        Error::Io(ref io) if io.kind() == std::io::ErrorKind::UnexpectedEof => {
                            Error::StageChanged
                        }
                        other => other,
                    })?;
                if bytes.as_slice() != local {
                    return Err(Error::StageChanged);
                }
                offset += bytes.len() as u64;
            }
        }
        Ok(())
    }
    async fn read_file<T>(
        &self,
        out: &mut (impl AsyncWrite + Unpin),
        handle: &SftpHandle,
        announced: &Attrs,
        length: u64,
        start: u64,
        reply: &Reply<T>,
    ) -> Result<u64> {
        self.read_stream(out, handle, announced, length, (start, None), reply)
            .await
    }
    async fn read_stream<T>(
        &self,
        out: &mut (impl AsyncWrite + Unpin),
        handle: &SftpHandle,
        announced: &Attrs,
        length: u64,
        resume: (u64, Option<&TransferGate>),
        reply: &Reply<T>,
    ) -> Result<u64> {
        let (start, gate) = resume;
        let h = checked_handle(handle)?;
        check_stamp(&self.fstat(h).await?, announced)?;
        if start > length {
            return Err(Error::StageChanged);
        }
        let mut offset = start;
        loop {
            if let Some(gate) = gate {
                gate.checkpoint().await?;
            }
            active(reply)?;
            let count = (length - offset).clamp(1, CHUNK as u64) as u32;
            match control("stream download chunk", self.raw.read(h, offset, count)).await {
                Err(e) if status(&e, StatusCode::Eof) && offset == length => break,
                Err(e) if status(&e, StatusCode::Eof) => return Err(Error::LengthChanged),
                response => {
                    let data = response?.data;
                    if data.is_empty()
                        || data.len() > count as usize
                        || data.len() as u64 > length - offset
                    {
                        return Err(Error::LengthChanged);
                    }
                    control("write download", out.write_all(&data)).await?;
                    offset += data.len() as u64;
                    if let Some(gate) = gate {
                        gate.report(offset);
                    }
                }
            }
        }
        check_stamp(&self.fstat(h).await?, announced)?;
        Ok(offset)
    }
    async fn remove(&self, dir: &str, basename: &str, is_dir: bool) -> Result<()> {
        let target = join(dir, basename)?;
        let seen = control("stat removal target", self.raw.lstat(&target))
            .await?
            .attrs;
        let kind = seen.permissions.map(|mode| mode & 0o170000);
        let confirmed = if is_dir {
            kind == Some(0o040000)
        } else {
            matches!(kind, Some(0o100000 | 0o120000))
        };
        if !confirmed {
            return Err(Error::EntryChanged);
        }
        // The listing the user confirmed may be stale: refuse when the entry
        // changed while the dialog was open instead of deleting another object.
        let again = control("re-stat removal target", self.raw.lstat(&target))
            .await?
            .attrs;
        check_stamp(&seen, &again).map_err(|_| Error::EntryChanged)?;
        let result = if is_dir {
            control("remove remote directory", self.raw.rmdir(&target)).await
        } else {
            control("remove remote file", self.raw.remove(&target)).await
        };
        result.map(drop)
    }
    /// Create one directory. The server's own failure on an existing name is
    /// reported as `DirectoryExists`: a tree copy never merges into a folder it
    /// did not just create.
    async fn make_dir(&self, remote: &str) -> Result<()> {
        match control(
            "create remote directory",
            self.raw.mkdir(remote.to_owned(), Attrs::default()),
        )
        .await
        {
            Ok(_) => Ok(()),
            Err(Error::Sftp(WireError::Status(s))) if s.status_code == StatusCode::Failure => {
                Err(Error::DirectoryExists(remote.to_owned()))
            }
            Err(e) => Err(e),
        }
    }
    /// Compare a published file with the local source byte for byte. The
    /// length is checked on both sides first, then 32 KiB chunks of the remote
    /// file are read back and compared with a fresh read of the local file, so
    /// a server that kept the size but lost or reordered content cannot pass.
    async fn verify(
        &self,
        local: &Path,
        remote: &str,
        length: u64,
        reply: &Reply<bool>,
    ) -> Result<bool> {
        if length > self.limits.max_file_bytes.min(MAX_FILE_BYTES) {
            return Err(Error::Limit("verify bytes"));
        }
        if !control("verify source type", tokio::fs::symlink_metadata(local))
            .await?
            .is_file()
        {
            return Err(Error::NotAFile);
        }
        let mut source = control("open verify source", File::open(local)).await?;
        if control("verify source metadata", source.metadata())
            .await?
            .len()
            != length
        {
            // The local file moved on after it was sent: the copy is not wrong,
            // it just cannot be confirmed against these bytes any more.
            return Err(Error::LengthChanged);
        }
        let attrs = control("stat verify target", self.raw.lstat(remote))
            .await?
            .attrs;
        if regular_size(&attrs)? != length {
            return Ok(false);
        }
        let handle = control(
            "open verify target",
            self.raw.open(remote, OpenFlags::READ, Attrs::default()),
        )
        .await?
        .handle;
        let result: Result<bool> = async {
            let mut local_buf = vec![0u8; CHUNK];
            let mut offset = 0u64;
            while offset < length {
                active(reply)?;
                let want = (length - offset).min(CHUNK as u64) as usize;
                let data = match control(
                    "read verify target",
                    self.raw.read(&handle, offset, want as u32),
                )
                .await
                {
                    Err(e) if status(&e, StatusCode::Eof) => return Ok(false),
                    response => response?.data,
                };
                // A short DATA packet advances both files by its actual length.
                let got = data.len();
                if got == 0 || got > want {
                    return Ok(false);
                }
                control(
                    "read verify source",
                    source.read_exact(&mut local_buf[..got]),
                )
                .await?;
                if data != local_buf[..got] {
                    return Ok(false);
                }
                offset += got as u64;
            }
            // Matching prefixes do not rule out growth after the initial stats,
            // including when both files were reported empty.
            active(reply)?;
            if control("read verify source", source.read(&mut local_buf[..1])).await? != 0 {
                return Err(Error::LengthChanged);
            }
            active(reply)?;
            match control("read verify target", self.raw.read(&handle, offset, 1)).await {
                Err(e) if status(&e, StatusCode::Eof) => Ok(true),
                Ok(_) => Ok(false),
                Err(e) => Err(e),
            }
        }
        .await;
        let closed = self.close(&handle).await;
        let same = result?;
        closed?;
        Ok(same)
    }
    /// Change only the nine permission bits, and only for the entry the row
    /// showed: the mode on the server must still be the one the pane displays,
    /// the type is carried over from the server's own value, and the result is
    /// read back before it is reported. SFTP v3 has no separate "permissions
    /// only" request, so every other attribute stays unset.
    async fn set_permissions(
        &self,
        dir: &str,
        basename: &str,
        shown: u32,
        requested: u32,
    ) -> Result<u32> {
        let target = join(dir, basename)?;
        let before = control("stat mode target", self.raw.lstat(&target))
            .await?
            .attrs;
        let current = before.permissions.ok_or(Error::ModeUnconfirmed)?;
        if current & 0o7777 != shown & 0o7777 {
            return Err(Error::EntryChanged);
        }
        let wanted = mode::replace(current, requested)?;
        control(
            "change remote mode",
            self.raw.setstat(
                &target,
                Attrs {
                    permissions: Some(wanted),
                    ..Attrs::default()
                },
            ),
        )
        .await?;
        let after = control("re-stat mode target", self.raw.lstat(&target))
            .await?
            .attrs;
        // Nothing but the permission bits may move: a mode change never alters
        // the length, the modification time or the owner.
        if after.size != before.size
            || after.mtime != before.mtime
            || after.uid != before.uid
            || after.gid != before.gid
        {
            return Err(Error::EntryChanged);
        }
        let applied = after.permissions.ok_or(Error::ModeUnconfirmed)?;
        mode::confirm(current, applied, requested)
    }
    async fn fstat(&self, handle: &[u8]) -> Result<Attrs> {
        Ok(control("stat remote handle", self.raw.fstat(handle))
            .await?
            .attrs)
    }
    async fn close(&self, handle: &SftpHandle) -> Result<()> {
        control("close remote handle", self.raw.close(handle.as_bytes()))
            .await
            .map(drop)
    }
}
/// Where to stop reading a counter file, so a many-core host does not stream
/// its whole `cpuinfo` over the SSH channel on every poll.
enum Stop {
    /// One complete line is enough (`/proc/stat`, `/proc/uptime`, ...).
    Line,
    /// Both memory fields are present.
    Meminfo,
    /// A CPU model line is present.
    CpuModel,
    /// Read up to the cap (`/etc/os-release`).
    None,
}
impl Stop {
    fn reached(&self, bytes: &[u8]) -> bool {
        match self {
            Self::Line => bytes.contains(&b'\n'),
            Self::Meminfo => {
                let text = String::from_utf8_lossy(bytes);
                text.lines().any(|l| l.starts_with("MemTotal:"))
                    && text.lines().any(|l| l.starts_with("MemAvailable:"))
            }
            Self::CpuModel => String::from_utf8_lossy(bytes).lines().any(|line| {
                line.split_once(':')
                    .is_some_and(|(key, _)| matches!(key.trim(), "model name" | "Hardware"))
            }),
            Self::None => false,
        }
    }
}

fn checked_handle(handle: &SftpHandle) -> Result<&[u8]> {
    let h = handle.as_bytes();
    if h.is_empty() || h.len() > 256 {
        return Err(Error::SftpProtocol);
    }
    Ok(h)
}
fn status(error: &Error, code: StatusCode) -> bool {
    matches!(error, Error::Sftp(WireError::Status(s)) if s.status_code == code)
}
fn check_stamp(a: &Attrs, b: &Attrs) -> Result<()> {
    if a.size != b.size
        || a.permissions != b.permissions
        || a.mtime != b.mtime
        || a.uid != b.uid
        || a.gid != b.gid
    {
        return Err(Error::LengthChanged);
    }
    Ok(())
}
fn regular_size(a: &Attrs) -> Result<u64> {
    if !a.permissions.is_some_and(|m| m & 0o170000 == 0o100000) {
        return Err(Error::NotAFile);
    }
    a.size.ok_or(Error::SftpProtocol)
}
fn active<T>(reply: &Reply<T>) -> Result<()> {
    if reply.is_closed() {
        return Err(Error::Cancelled);
    }
    Ok(())
}
async fn check_transfer_parent(dir: &Path) -> Result<()> {
    let meta = control(
        "check local transfer directory",
        tokio::fs::symlink_metadata(dir.components().as_path()),
    )
    .await?;
    crate::check_directory_metadata(&meta).map_err(Error::Io)
}

async fn local_fs<T: Send + 'static>(
    task: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(task)
        .await
        .map_err(std::io::Error::other)?
}
fn combine<T>(result: Result<T>, cleanup: Result<()>) -> Result<T> {
    match (result, cleanup) {
        (Ok(v), Ok(())) => Ok(v),
        (Err(e), Ok(())) | (Ok(_), Err(e)) => Err(e),
        (Err(operation), Err(cleanup)) => Err(Error::Cleanup {
            operation: Box::new(operation),
            cleanup: Box::new(cleanup),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct SetupPeer {
        remove_dir: Option<PathBuf>,
        trace: std::sync::mpsc::Sender<&'static str>,
        fail_close: bool,
    }

    impl russh_sftp::server::Handler for SetupPeer {
        type Error = StatusCode;
        fn unimplemented(&self) -> StatusCode {
            StatusCode::Failure
        }
        async fn lstat(
            &mut self,
            id: u32,
            _: String,
        ) -> std::result::Result<russh_sftp::protocol::Attrs, StatusCode> {
            Ok(russh_sftp::protocol::Attrs {
                id,
                attrs: Attrs {
                    size: Some(5),
                    permissions: Some(0o100600),
                    ..Default::default()
                },
            })
        }
        async fn open(
            &mut self,
            id: u32,
            _: String,
            flags: OpenFlags,
            _: Attrs,
        ) -> std::result::Result<russh_sftp::protocol::Handle, StatusCode> {
            assert_eq!(flags.bits(), OpenFlags::READ.bits());
            self.trace.send("open").unwrap();
            // Make local stage creation fail only after destination preflight.
            let dir = self.remove_dir.take().ok_or(StatusCode::Failure)?;
            std::fs::remove_dir(dir).unwrap();
            Ok(russh_sftp::protocol::Handle {
                id,
                handle: "source".into(),
            })
        }
        async fn close(
            &mut self,
            id: u32,
            h: SftpHandle,
        ) -> std::result::Result<russh_sftp::protocol::Status, StatusCode> {
            assert_eq!(h.as_bytes(), b"source");
            self.trace.send("close").unwrap();
            if self.fail_close {
                return Err(StatusCode::Failure);
            }
            Ok(russh_sftp::protocol::Status {
                id,
                status_code: StatusCode::Ok,
                error_message: String::new(),
                language_tag: String::new(),
            })
        }
    }

    pub(super) async fn session(peer: impl russh_sftp::server::Handler + Send + 'static) -> Sftp {
        let (client, server) = tokio::io::duplex(1024);
        russh_sftp::server::run(server, peer).await;
        let raw = RawSftpSession::new_with_config(client, Config::default());
        raw.init().await.unwrap();
        Sftp {
            raw,
            limits: TransferLimits::default(),
            pending: stage::Pending::default(),
            posix_rename: false,
            statvfs: false,
            previous_ticks: None,
            info: None,
        }
    }

    #[tokio::test]
    async fn directory_rejects_duplicate_rows_and_closes_once() {
        use russh_sftp::protocol::{File, Handle, Name, Status};
        use std::result::Result as StdResult;
        struct Pages {
            pages: std::vec::IntoIter<Vec<File>>,
            closes: std::sync::mpsc::Sender<()>,
            fail_close: bool,
        }
        impl russh_sftp::server::Handler for Pages {
            type Error = StatusCode;
            fn unimplemented(&self) -> StatusCode {
                StatusCode::Failure
            }
            async fn realpath(&mut self, id: u32, path: String) -> StdResult<Name, StatusCode> {
                Ok(Name {
                    id,
                    files: vec![File::dummy(path)],
                })
            }
            async fn opendir(&mut self, id: u32, _: String) -> StdResult<Handle, StatusCode> {
                Ok(Handle {
                    id,
                    handle: "dir".into(),
                })
            }
            async fn readdir(&mut self, id: u32, h: SftpHandle) -> StdResult<Name, StatusCode> {
                assert_eq!(h.as_bytes(), b"dir");
                Ok(Name {
                    id,
                    files: self.pages.next().ok_or(StatusCode::Eof)?,
                })
            }
            async fn close(&mut self, _: u32, h: SftpHandle) -> StdResult<Status, StatusCode> {
                assert_eq!(h.as_bytes(), b"dir");
                self.closes.send(()).unwrap();
                Err(if self.fail_close {
                    StatusCode::Failure
                } else {
                    StatusCode::Ok
                })
            }
        }
        async fn list(pages: Vec<Vec<File>>, limit: usize, fail_close: bool) -> Result<Directory> {
            let (closes, rx) = std::sync::mpsc::channel();
            let mut sftp = session(Pages {
                pages: pages.into_iter(),
                closes,
                fail_close,
            })
            .await;
            sftp.limits.max_entries = limit;
            let (reply, _keep) = oneshot::channel();
            let result = sftp.read_dir("/", &reply).await;
            assert_eq!(rx.try_iter().count(), 1);
            result
        }
        let file = || File::dummy("a");
        let dir = |name| {
            File::new(
                name,
                Attrs {
                    permissions: Some(0o40755),
                    ..Default::default()
                },
            )
        };
        let valid = list(
            vec![
                vec![File::dummy("."), file()],
                vec![File::dummy("."), dir("A")],
            ],
            4,
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            valid
                .entries
                .iter()
                .map(|e| e.name.as_str())
                .collect::<Vec<_>>(),
            ["A", "a"]
        );
        assert!(matches!(
            list(vec![vec![File::dummy(".")], vec![file()]], 1, false).await,
            Err(Error::Limit("SFTP directory entries"))
        ));
        let split = || vec![vec![dir("a"), dir("z")], vec![file()]];
        for pages in [split(), vec![vec![file(), file()]]] {
            assert!(matches!(
                list(pages, 3, false).await,
                Err(Error::SftpProtocol)
            ));
        }
        assert!(
            matches!(list(split(), 3, true).await, Err(Error::Cleanup {operation, ..}) if matches!(*operation, Error::SftpProtocol))
        );
    }

    async fn setup_peer(
        remove_dir: Option<PathBuf>,
        fail_close: bool,
    ) -> (Sftp, std::sync::mpsc::Receiver<&'static str>) {
        let (trace, events) = std::sync::mpsc::channel();
        let sftp = session(SetupPeer {
            remove_dir,
            trace,
            fail_close,
        })
        .await;
        (sftp, events)
    }

    struct UploadProbe {
        cancel_on_stat: Option<TransferGate>,
        events: std::sync::mpsc::Sender<(&'static str, usize)>,
    }
    impl russh_sftp::server::Handler for UploadProbe {
        type Error = StatusCode;
        fn unimplemented(&self) -> StatusCode {
            StatusCode::Failure
        }
        async fn lstat(
            &mut self,
            id: u32,
            name: String,
        ) -> std::result::Result<russh_sftp::protocol::Attrs, StatusCode> {
            self.events.send(("stat", name.len())).unwrap();
            if let Some(gate) = &self.cancel_on_stat {
                assert!(gate.try_cancel());
            }
            if name == "/exists" {
                return Ok(russh_sftp::protocol::Attrs {
                    id,
                    attrs: Attrs::default(),
                });
            }
            Err(StatusCode::NoSuchFile)
        }
        async fn open(
            &mut self,
            _: u32,
            name: String,
            _: OpenFlags,
            _: Attrs,
        ) -> std::result::Result<russh_sftp::protocol::Handle, StatusCode> {
            self.events.send(("open", name.len())).unwrap();
            Err(StatusCode::PermissionDenied)
        }
    }

    async fn probe_upload(
        dir: &str,
        name: &str,
        gate: TransferGate,
        cancel_on_stat: bool,
    ) -> (Result<u64>, Vec<(&'static str, usize)>) {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("file");
        std::fs::write(&src, b"abc").unwrap();
        let (events, trace) = std::sync::mpsc::channel();
        let sftp = session(UploadProbe {
            cancel_on_stat: cancel_on_stat.then(|| gate.clone()),
            events,
        })
        .await;
        let (reply, _rx) = oneshot::channel();
        let result = sftp.upload(&src, dir, name, None, &gate, &reply).await;
        (result, trace.try_iter().collect())
    }

    #[tokio::test]
    async fn upload_stage_limit_precedes_progress_and_remote_stat() {
        let dir = format!("/{}", "я".repeat(2032));
        assert_eq!(dir.len(), 4065);
        let gate = TransferGate::default();
        let (result, trace) = probe_upload(&dir, "x", gate.clone(), false).await;
        assert_eq!(trace, [("stat", 4067), ("open", 4096)]);
        assert!(status(&result.unwrap_err(), StatusCode::PermissionDenied));
        assert_eq!(
            gate.progress().borrow().map(|p| (p.done, p.total)),
            Some((0, 3))
        );
        let (result, trace) = probe_upload("/", "exists", TransferGate::default(), false).await;
        assert!(matches!(result, Err(Error::DestinationExists)));
        assert_eq!(trace, [("stat", 7)]);
        let gate = TransferGate::default();
        let (result, trace) = probe_upload(&(dir + "x"), "x", gate.clone(), false).await;
        assert!(matches!(result, Err(Error::InvalidRemotePath)));
        assert!(trace.is_empty(), "{trace:?}");
        assert!(gate.progress().borrow().is_none());
    }

    #[tokio::test]
    async fn upload_cancel_before_stat_sends_no_request() {
        let gate = TransferGate::default();
        assert!(gate.try_cancel());
        let (result, trace) = probe_upload("/", "x", gate.clone(), false).await;
        assert!(trace.is_empty(), "{trace:?}");
        assert!(matches!(result, Err(Error::Cancelled)));
        assert!(gate.progress().borrow().is_none());
    }

    #[tokio::test]
    async fn upload_cancel_during_stat_skips_exclusive_open() {
        let (result, trace) = probe_upload("/", "x", TransferGate::default(), true).await;
        assert_eq!(trace, [("stat", 2)]);
        assert!(matches!(result, Err(Error::Cancelled)));
    }

    #[tokio::test]
    async fn upload_stage_checks_final_permissions_before_publishing() {
        use russh_sftp::protocol::{self, Handle, Status};
        use std::result::Result as StdResult;
        struct Peer {
            stage: Option<String>,
            written: bool,
            mode: u32,
            size: u64,
            trace: std::sync::mpsc::Sender<&'static str>,
        }
        impl russh_sftp::server::Handler for Peer {
            type Error = StatusCode;
            fn unimplemented(&self) -> StatusCode {
                StatusCode::Failure
            }
            async fn lstat(
                &mut self,
                _: u32,
                name: String,
            ) -> StdResult<protocol::Attrs, StatusCode> {
                assert_eq!(name, "/out");
                Err(StatusCode::NoSuchFile)
            }
            async fn open(
                &mut self,
                id: u32,
                name: String,
                flags: OpenFlags,
                _: Attrs,
            ) -> StdResult<Handle, StatusCode> {
                assert_eq!(
                    flags.bits(),
                    (OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE).bits()
                );
                assert_ne!(name, "/out");
                self.stage = Some(name);
                self.trace.send("open").unwrap();
                Ok(Handle {
                    id,
                    handle: "stage".into(),
                })
            }
            async fn fstat(
                &mut self,
                id: u32,
                h: SftpHandle,
            ) -> StdResult<protocol::Attrs, StatusCode> {
                assert_eq!(h.as_bytes(), b"stage");
                self.trace.send("stat").unwrap();
                let (size, mode) = if self.written {
                    (self.size, self.mode)
                } else {
                    (0, 0o100600)
                };
                Ok(protocol::Attrs {
                    id,
                    attrs: Attrs {
                        size: Some(size),
                        permissions: Some(mode),
                        ..Default::default()
                    },
                })
            }
            async fn write(
                &mut self,
                _: u32,
                h: SftpHandle,
                offset: u64,
                bytes: Vec<u8>,
            ) -> StdResult<Status, StatusCode> {
                assert_eq!(h.as_bytes(), b"stage");
                assert_eq!(offset, 0);
                assert_eq!(bytes, b"abc");
                self.written = true;
                self.trace.send("write").unwrap();
                Err(StatusCode::Ok)
            }
            async fn close(&mut self, _: u32, h: SftpHandle) -> StdResult<Status, StatusCode> {
                assert_eq!(h.as_bytes(), b"stage");
                self.trace.send("close").unwrap();
                Err(StatusCode::Ok)
            }
            async fn remove(&mut self, _: u32, name: String) -> StdResult<Status, StatusCode> {
                assert_eq!(self.stage.take(), Some(name));
                self.trace.send("remove").unwrap();
                Err(StatusCode::Ok)
            }
            async fn rename(
                &mut self,
                _: u32,
                from: String,
                to: String,
            ) -> StdResult<Status, StatusCode> {
                assert_eq!(self.stage.take(), Some(from));
                assert_eq!(to, "/out");
                self.trace.send("rename").unwrap();
                Err(StatusCode::Ok)
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("source");
        std::fs::write(&src, b"abc").unwrap();
        for (size, mode) in [(3, 0o100600), (4, 0o100644), (3, 0o100644), (3, 0o104600)] {
            let (trace, events) = std::sync::mpsc::channel();
            let sftp = session(Peer {
                stage: None,
                written: false,
                mode,
                size,
                trace,
            })
            .await;
            let (reply, _rx) = oneshot::channel();
            let outcome = sftp
                .upload(&src, "/", "out", None, &TransferGate::default(), &reply)
                .await;
            let last = if mode == 0o100600 { "rename" } else { "remove" };
            assert_eq!(
                events.try_iter().collect::<Vec<_>>(),
                ["open", "stat", "write", "stat", "close", last]
            );
            match (size, mode) {
                (4, _) => assert!(matches!(outcome, Err(Error::LengthChanged))),
                (_, 0o100600) => assert_eq!(outcome.unwrap(), 3),
                _ => assert!(matches!(outcome, Err(Error::SftpProtocol))),
            }
        }
    }

    #[tokio::test]
    async fn download_setup_preserves_the_prefix_if_remote_open_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let dst = tmp.path().canonicalize().unwrap().join("out");
        let version = stage::stage_name("/src", "out", 0, 5);
        let part = stage::Part::create("/src".into(), dst.clone(), version.clone()).unwrap();
        std::io::Write::write_all(&mut part.writer().unwrap().0, b"abc").unwrap();
        let (mut sftp, events) = setup_peer(None, false).await;
        sftp.pending.remember(part);
        let (reply, _rx) = oneshot::channel();
        let err = sftp
            .download("/src", tmp.path(), "out", &TransferGate::default(), &reply)
            .await
            .unwrap_err();
        assert!(status(&err, StatusCode::Failure));
        assert_eq!(events.try_iter().collect::<Vec<_>>(), ["open"]);
        assert!(!dst.exists());
        let part = sftp
            .pending
            .take("/src", &dst, &version)
            .expect("retained partial");
        let (mut file, len) = part.writer().unwrap();
        assert_eq!(len, 3);
        let mut bytes = [0; 3];
        std::io::Read::read_exact(&mut file, &mut bytes).unwrap();
        assert_eq!(&bytes, b"abc");
    }

    #[tokio::test]
    async fn download_setup_closes_once_on_local_error_and_reports_both_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("target");
        for fail_close in [false, true] {
            std::fs::create_dir(&folder).unwrap();
            let (mut sftp, events) = setup_peer(Some(folder.clone()), fail_close).await;
            let (reply, _rx) = oneshot::channel();
            let err = sftp
                .download("/src", &folder, "out", &TransferGate::default(), &reply)
                .await
                .unwrap_err();
            assert!(!folder.exists());
            assert_eq!(events.try_iter().collect::<Vec<_>>(), ["open", "close"]);
            let operation = if fail_close {
                let Error::Cleanup { operation, cleanup } = err else {
                    panic!("lost cleanup error")
                };
                assert!(status(&cleanup, StatusCode::Failure));
                *operation
            } else {
                err
            };
            assert!(matches!(operation, Error::Io(e) if e.kind() == std::io::ErrorKind::NotFound));
        }
    }

    #[tokio::test]
    async fn verify_fragments_checks_the_tail_and_closes_on_every_outcome() {
        use russh_sftp::{
            protocol::{self, Data, Handle, Status},
            server,
        };
        use std::sync::mpsc::channel;

        #[derive(Clone, Copy, Debug, PartialEq)]
        enum End {
            Eof,
            ExtraByte,
            EmptyData,
            Failure,
            LocalAppend,
        }
        struct Peer {
            size: u64,
            end: End,
            source: PathBuf,
            tail: Option<&'static [u8]>,
            cancel: Option<oneshot::Receiver<Result<bool>>>,
            trace: std::sync::mpsc::Sender<Option<(u64, u32)>>,
        }
        impl server::Handler for Peer {
            type Error = StatusCode;
            fn unimplemented(&self) -> StatusCode {
                StatusCode::Failure
            }
            async fn lstat(
                &mut self,
                id: u32,
                _: String,
            ) -> std::result::Result<protocol::Attrs, StatusCode> {
                Ok(protocol::Attrs {
                    id,
                    attrs: Attrs {
                        size: Some(self.size),
                        permissions: Some(0o100600),
                        ..Default::default()
                    },
                })
            }
            async fn open(
                &mut self,
                id: u32,
                _: String,
                flags: OpenFlags,
                _: Attrs,
            ) -> std::result::Result<Handle, StatusCode> {
                assert_eq!(flags.bits(), OpenFlags::READ.bits());
                if self.end == End::LocalAppend {
                    let mut file = tokio::fs::OpenOptions::new()
                        .append(true)
                        .open(&self.source)
                        .await
                        .unwrap();
                    file.write_all(b"!").await.unwrap();
                    file.flush().await.unwrap();
                }
                Ok(Handle {
                    id,
                    handle: "file".into(),
                })
            }
            async fn read(
                &mut self,
                id: u32,
                h: SftpHandle,
                offset: u64,
                len: u32,
            ) -> std::result::Result<Data, StatusCode> {
                assert_eq!(h.as_bytes(), b"file");
                self.trace.send(Some((offset, len))).unwrap();
                let bytes: &[u8] = match offset {
                    n if n == self.size => match self.end {
                        End::ExtraByte => b"!",
                        End::EmptyData => b"",
                        End::Failure => return Err(StatusCode::Failure),
                        _ => return Err(StatusCode::Eof),
                    },
                    0 => {
                        self.cancel.take();
                        b"abc"
                    }
                    3 => b"defg",
                    7 => self.tail.take().ok_or(StatusCode::Eof)?,
                    _ => return Err(StatusCode::Failure),
                };
                Ok(Data {
                    id,
                    data: bytes.to_vec(),
                })
            }
            async fn close(
                &mut self,
                id: u32,
                h: SftpHandle,
            ) -> std::result::Result<Status, StatusCode> {
                assert_eq!(h.as_bytes(), b"file");
                self.trace.send(None).unwrap();
                Ok(Status {
                    id,
                    status_code: StatusCode::Ok,
                    error_message: String::new(),
                    language_tag: String::new(),
                })
            }
        }
        async fn verify(
            size: u64,
            tail: Option<&'static [u8]>,
            cancel: bool,
            end: End,
        ) -> (Result<bool>, Vec<Option<(u64, u32)>>) {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("source");
            std::fs::write(&path, &b"abcdefghij"[..size as usize]).unwrap();
            let (client, server) = tokio::io::duplex(1024);
            let (trace, events) = channel();
            let (reply, rx) = oneshot::channel();
            let mut peer = Peer {
                size,
                end,
                source: path.clone(),
                tail,
                cancel: None,
                trace,
            };
            if cancel {
                peer.cancel = Some(rx);
            }
            server::run(server, peer).await;
            let raw = RawSftpSession::new_with_config(client, Config::default());
            raw.init().await.unwrap();
            let sftp = Sftp {
                raw,
                limits: TransferLimits::default(),
                pending: stage::Pending::default(),
                posix_rename: false,
                statvfs: false,
                previous_ticks: None,
                info: None,
            };
            let result = sftp.verify(&path, "/target", size, &reply).await;
            (result, events.try_iter().collect())
        }
        let (cancelled, seen) = verify(10, None, true, End::Eof).await;
        assert!(matches!(cancelled, Err(Error::Cancelled)));
        assert_eq!(seen, [Some((0, 10)), None]);
        let reads = [Some((0, 10)), Some((3, 7)), Some((7, 3))];
        for tail in [Some(&b"hiX"[..]), Some(b""), Some(b"hijk"), None] {
            let (result, seen) = verify(10, tail, false, End::Eof).await;
            assert!(!result.unwrap());
            assert_eq!(seen, [reads.as_slice(), &[None]].concat());
        }
        for size in [10, 0] {
            for end in [
                End::LocalAppend,
                End::ExtraByte,
                End::EmptyData,
                End::Failure,
                End::Eof,
            ] {
                let (result, seen) = verify(size, Some(b"hij"), false, end).await;
                let mut expected = if size == 0 {
                    Vec::new()
                } else {
                    reads.to_vec()
                };
                if end != End::LocalAppend {
                    expected.push(Some((size, 1)));
                }
                expected.push(None);
                match end {
                    End::LocalAppend => assert!(matches!(result, Err(Error::LengthChanged))),
                    End::Failure => assert!(status(&result.unwrap_err(), StatusCode::Failure)),
                    _ => assert_eq!(result.unwrap(), end == End::Eof, "{size} {end:?}: {seen:?}"),
                }
                assert_eq!(seen, expected, "{size} {end:?}");
            }
        }
    }

    #[tokio::test]
    async fn paused_publish_wakes_on_resume_or_dropped_consumer() {
        for resume in [true, false] {
            let gate = super::TransferGate::default();
            let guard = super::CancelOnDrop(gate.clone());
            assert!(gate.set_paused(true));
            assert!(!gate.set_paused(true));
            let mut commit = std::pin::pin!(gate.begin_publish());
            tokio::select! {biased; _=&mut commit=>panic!("paused commit proceeded"), _=std::future::ready(())=>{}}
            if resume {
                assert!(gate.set_paused(false));
            } else {
                drop(guard);
            }
            let result = tokio::time::timeout(std::time::Duration::from_secs(2), &mut commit)
                .await
                .expect("stuck worker");
            assert_eq!(result.is_ok(), resume);
            assert!(!gate.set_paused(true));
        }
    }
    #[tokio::test]
    async fn cancellation_and_publication_are_mutually_exclusive() {
        let early = super::TransferGate::default();
        assert!(early.try_cancel());
        assert!(matches!(
            early.clone().begin_publish().await,
            Err(super::Error::Cancelled)
        ));
        assert!(!early.try_cancel());
        let late = super::TransferGate::default();
        let peer = late.clone();
        peer.begin_publish().await.unwrap();
        assert!(!late.try_cancel());
        assert!(!late.unconfirmed());
        peer.mark_unconfirmed();
        assert!(late.unconfirmed());
        assert!(!late.try_cancel());
    }
    #[test]
    fn an_empty_download_publishes_a_real_empty_file_and_never_a_short_one() {
        let dir = tempfile::tempdir().unwrap();
        let dst = dir.path().join("empty.bin");
        // announce size 0, staged size 0: the stage may be published and the
        // destination is a real file with zero bytes, not a missing path.
        let part =
            super::stage::Part::create("/srv/empty.bin".into(), dst.clone(), "v0".into()).unwrap();
        part.publish(0).unwrap();
        let published = std::fs::symlink_metadata(&dst).unwrap();
        assert!(published.is_file());
        assert_eq!(published.len(), 0);
        // A stage whose length does not match the announced size is refused,
        // in both directions, and nothing appears at the destination.
        for (staged, announced) in [(0u64, 1u64), (1, 0)] {
            let other = dir.path().join(format!("staged-{staged}-{announced}.bin"));
            let part =
                super::stage::Part::create("/srv/empty.bin".into(), other.clone(), "v1".into())
                    .unwrap();
            {
                let (mut writer, len) = part.writer().unwrap();
                assert_eq!(len, 0);
                std::io::Write::write_all(&mut writer, &vec![0u8; staged as usize]).unwrap();
            }
            assert!(matches!(
                part.publish(announced),
                Err(super::Error::StageChanged)
            ));
            assert!(!other.exists());
        }
    }
    #[test]
    fn basename_rejects_traversal_and_devices() {
        for name in [
            "",
            ".",
            "..",
            "a/b",
            "a\\b",
            "a:",
            "a\0b",
            "NUL.txt",
            "com¹.txt",
            "a.",
            "a ",
        ] {
            assert!(validate_basename(name).is_err(), "{name:?}");
        }
        for name in ["a", ".config", "файл.bin", "file with space"] {
            assert!(validate_basename(name).is_ok(), "{name:?}");
        }
    }
}
