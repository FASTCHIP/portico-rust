use std::fs::{self, File, Metadata, OpenOptions, TryLockError};
use std::io::{self, Read, Write};
use std::path::Path;

use serde::{Serialize, de::DeserializeOwned};

use crate::{Error, Result};

const MAX_FILE: usize = 16 * 1024 * 1024;

pub(crate) fn reparse(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // FILE_ATTRIBUTE_REPARSE_POINT, including junctions.
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.is_symlink()
    }
}

pub(crate) fn locked_directory(path: &Path) -> Result<(std::path::PathBuf, File)> {
    fs::create_dir_all(path)?;
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || reparse(&meta) {
        return Err(Error::InvalidStore);
    }
    let path = path.canonicalize()?;
    let lock_path = path.join("profiles.lock");
    match fs::symlink_metadata(&lock_path) {
        Ok(m) if !m.is_file() || reparse(&m) => return Err(Error::InvalidStore),
        Ok(_) => (),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let lock = options.open(lock_path)?;
    match lock.try_lock() {
        Ok(()) => Ok((path, lock)),
        Err(TryLockError::WouldBlock) => Err(Error::InUse),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}

pub(crate) fn read_raw(path: &Path) -> Result<Option<Vec<u8>>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if !meta.is_file() || reparse(&meta) || meta.len() > MAX_FILE as u64 {
        return Err(Error::InvalidStore);
    }
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_FILE as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_FILE {
        return Err(Error::InvalidStore);
    }
    Ok(Some(bytes))
}

pub(crate) fn decode<T: DeserializeOwned>(raw: &Option<Vec<u8>>) -> Result<Option<T>> {
    raw.as_deref()
        .map(|bytes| serde_json::from_slice(bytes).map_err(|_| Error::InvalidStore))
        .transpose()
}

#[derive(Default)]
struct Bounded(Vec<u8>);

impl Write for Bounded {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() > MAX_FILE - self.0.len() {
            return Err(io::Error::other("store size limit"));
        }
        self.0.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(crate) fn replace<T: Serialize>(
    root: &Path,
    file: impl AsRef<Path>,
    data: &T,
    exists: bool,
) -> Result<Vec<u8>> {
    let mut bytes = Bounded::default();
    serde_json::to_writer(&mut bytes, data).map_err(|_| Error::Limit)?;
    let mut temp = tempfile::Builder::new()
        .prefix(".portico-")
        .tempfile_in(root)?;
    temp.write_all(&bytes.0)?;
    temp.as_file().sync_all()?;
    let target = root.join(file);
    // Never truncate the active database. An uncommitted temp is removed by RAII.
    let committed = if exists {
        temp.persist(&target)
    } else {
        temp.persist_noclobber(&target)
    }
    .map_err(|e| e.error)?;
    drop(committed);
    // The replace already committed; don't leave stale cached state if a later sync fails.
    // The same-dir rename is atomic on the supported local filesystems. Power-loss durability
    // of the rename itself is filesystem-dependent; try an additional directory sync on Unix.
    #[cfg(unix)]
    let _ = File::open(root).and_then(|dir| dir.sync_all());
    Ok(bytes.0)
}

/// Atomically replaces a small text file inside `root` without JSON framing, so the
/// record stays readable. Same temp-file rename as `replace`; never truncates in place.
pub(crate) fn replace_bytes(
    root: &Path,
    file: impl AsRef<Path>,
    bytes: &[u8],
    exists: bool,
) -> Result<()> {
    if bytes.len() > MAX_FILE {
        return Err(Error::Limit);
    }
    let mut temp = tempfile::Builder::new()
        .prefix(".portico-")
        .tempfile_in(root)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    let target = root.join(file);
    let committed = if exists {
        temp.persist(&target)
    } else {
        temp.persist_noclobber(&target)
    }
    .map_err(|e| e.error)?;
    drop(committed);
    #[cfg(unix)]
    let _ = File::open(root).and_then(|dir| dir.sync_all());
    Ok(())
}
