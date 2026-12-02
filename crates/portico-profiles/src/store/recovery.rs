use super::Store;
use crate::{Error, Result, storage};
use std::{fs, io::Write, path::PathBuf};
impl Store {
    /// A named, recoverable UTF-8 copy in the caller's user-private profile.
    /// The caller can remove this path only after the remote operation is acknowledged.
    pub fn save_editor_recovery(&self, bytes: &[u8]) -> Result<PathBuf> {
        if bytes.len() > 256 * 1024 {
            return Err(Error::Limit);
        }
        let dir = self.root.join("editor-recovery");
        let mut opts = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            opts.mode(0o700);
        }
        #[cfg(not(unix))]
        let _ = &mut opts;
        match opts.create(&dir) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.into()),
        };
        let m = fs::symlink_metadata(&dir)?;
        if !m.is_dir() || storage::reparse(&m) {
            return Err(Error::InvalidStore);
        }
        if fs::read_dir(&dir)?.take(32).count() >= 32 {
            return Err(Error::Limit);
        }
        let mut tmp = tempfile::Builder::new()
            .prefix("draft-")
            .suffix(".txt")
            .tempfile_in(&dir)?;
        tmp.write_all(bytes)?;
        tmp.as_file().sync_all()?;
        let (_, path) = tmp.keep().map_err(|e| e.error)?;
        #[cfg(unix)]
        fs::File::open(&dir)?.sync_all()?;
        Ok(path)
    }
}
