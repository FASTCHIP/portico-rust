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

mod editor;
mod encoding;
mod history;
mod merge;
pub use editor::{SourceState, TextSnapshot};
pub use history::History;
pub use merge::{Block, MergeError};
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

type Reply<T> = oneshot::Sender<Result<T>>;
enum Job {
    EditorRead(String, Reply<editor::Readback>),
    EditorSave(Box<editor::SaveRequest>, Reply<editor::SaveOutcome>),
    List(String, Reply<Directory>),
    Upload(PathBuf, String, String, Reply<u64>),
    Download(String, PathBuf, String, Reply<u64>),
    Remove(String, String, bool, Reply<()>),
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
                    Job::Upload(local, dir, name, reply) => {
                        if !reply.is_closed() {
                            let result = sftp.upload(&local, &dir, &name, &reply).await;
                            let _ = reply.send(result);
                        }
                    }
                    Job::Download(remote, dir, name, reply) => {
                        if !reply.is_closed() {
                            let result = sftp.download(&remote, &dir, &name, &reply).await;
                            let _ = reply.send(result);
                        }
                    }
                    Job::Remove(dir, name, is_dir, reply) => {
                        if !reply.is_closed() {
                            let result = sftp.remove(&dir, &name, is_dir).await;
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
        join(remote_dir, basename)?;
        self.dispatch(|reply| {
            Job::Upload(
                local_file.to_owned(),
                remote_dir.to_owned(),
                basename.to_owned(),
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
        path(remote)?;
        validate_basename(basename)?;
        self.dispatch(|reply| {
            Job::Download(
                remote.to_owned(),
                local_dir.to_owned(),
                basename.to_owned(),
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
}

struct Sftp {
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
                Err(e) if status(&e, StatusCode::Eof) => return Ok(entries),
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
    }
    async fn upload(
        &self,
        local_file: &Path,
        remote_dir: &str,
        basename: &str,
        reply: &Reply<u64>,
    ) -> Result<u64> {
        let dst = join(remote_dir, basename)?;
        if !control("local upload metadata", tokio::fs::metadata(local_file))
            .await?
            .is_file()
        {
            return Err(Error::NotAFile);
        }
        let mut source = control("open upload source", File::open(local_file)).await?;
        let metadata = control("upload metadata", source.metadata()).await?;
        if !metadata.is_file() {
            return Err(Error::NotAFile);
        }
        let length = metadata.len();
        if length > self.limits.max_file_bytes.min(MAX_FILE_BYTES) {
            return Err(Error::Limit("upload bytes"));
        }
        let dst = dst.as_str();
        match control("check remote destination", self.raw.lstat(dst)).await {
            Ok(_) => return Err(Error::DestinationExists),
            Err(ref e) if status(e, StatusCode::NoSuchFile) => {}
            Err(e) => return Err(e),
        }
        active(reply)?;
        let stage = join(
            remote_dir,
            &format!(".portico-{:016x}.part", RandomState::new().hash_one(dst)),
        )?;
        let stage = stage.as_str();
        if stage == dst {
            return Err(Error::InvalidBasename);
        }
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
        let result = self.write_file(&mut source, &handle, length, reply).await;
        let closed = self.close(&handle).await;
        let result = async {
            let count = combine(result, closed)?;
            active(reply)?;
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
                Err(e) => Err(Error::PublishUnconfirmed(Box::new(e))),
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
        }
        if control("check upload length", source.read(&mut chunk[..1])).await? != 0
            || regular_size(&self.fstat(h).await?)? != length
        {
            return Err(Error::LengthChanged);
        }
        Ok(offset)
    }
    async fn download(
        &self,
        remote: &str,
        local_dir: &Path,
        basename: &str,
        reply: &Reply<u64>,
    ) -> Result<u64> {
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
        let announced = control("stat remote path", self.raw.lstat(remote))
            .await?
            .attrs;
        let length = regular_size(&announced)?;
        if length > self.limits.max_file_bytes.min(MAX_FILE_BYTES) {
            return Err(Error::Limit("download bytes"));
        }
        active(reply)?;
        let (stage, file) = local_fs(move || {
            let stage = tempfile::Builder::new()
                .prefix(".portico-")
                .suffix(".part")
                .tempfile_in(dir)?;
            let file = stage.reopen()?;
            Ok((stage, file))
        })
        .await?;
        let mut out = File::from_std(file);
        let handle = control(
            "open download source",
            self.raw.open(remote, OpenFlags::READ, Attrs::default()),
        )
        .await?
        .handle;
        let result = self
            .read_file(&mut out, &handle, &announced, length, reply)
            .await;
        let bytes = combine(result, self.close(&handle).await)?;
        control("flush download", out.flush()).await?;
        control("sync download", out.sync_all()).await?;
        drop(out);
        active(reply)?;
        local_fs(move || {
            stage.persist_noclobber(dst).map_err(|err| {
                if err.error.kind() == std::io::ErrorKind::AlreadyExists {
                    Error::DestinationExists
                } else {
                    err.error.into()
                }
            })?;
            Ok(())
        })
        .await?;
        Ok(bytes)
    }
    async fn read_file<T>(
        &self,
        out: &mut (impl AsyncWrite + Unpin),
        handle: &SftpHandle,
        announced: &Attrs,
        length: u64,
        reply: &Reply<T>,
    ) -> Result<u64> {
        let h = checked_handle(handle)?;
        check_stamp(&self.fstat(h).await?, announced)?;
        let mut offset = 0;
        loop {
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
