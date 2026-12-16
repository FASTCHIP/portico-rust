use super::Store;
use crate::{Error, Result, storage};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};
const MAX: usize = 256 * 1024;
#[cfg(windows)]
const BINDING: &[u8] = b"PTSR.EditorRecovery.v1";
fn seal(bytes: &[u8]) -> Result<Vec<u8>> {
    #[cfg(windows)]
    {
        windows_dpapi::encrypt_data(bytes, windows_dpapi::Scope::User, Some(BINDING))
            .map_err(|_| Error::VaultUnavailable)
    }
    #[cfg(not(windows))]
    {
        let _ = bytes;
        Err(Error::VaultUnavailable)
    }
}
fn open_blob(blob: &[u8]) -> Result<zeroize::Zeroizing<Vec<u8>>> {
    #[cfg(windows)]
    {
        windows_dpapi::decrypt_data(blob, windows_dpapi::Scope::User, Some(BINDING))
            .map(zeroize::Zeroizing::new)
            .map_err(|_| Error::CredentialLocked)
    }
    #[cfg(not(windows))]
    {
        let _ = blob;
        Err(Error::VaultUnavailable)
    }
}
fn is_draft(p: &Path) -> Result<bool> {
    let m = fs::symlink_metadata(p)?;
    if !m.is_file() || storage::reparse(&m) {
        return Ok(false);
    }
    let stem_ok = p
        .file_stem()
        .and_then(|v| v.to_str())
        .and_then(|s| s.strip_prefix("draft-"))
        .is_some_and(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_alphanumeric()));
    let ext_ok = matches!(
        p.extension().and_then(|v| v.to_str()),
        Some("txt" | "dpapi"),
    );
    Ok(stem_ok && ext_ok)
}

/// Count unrelated entries without reading any bodies. The visitor can stop early
/// when saving, while listing always reads the entire directory or fails.
fn scan_drafts(dir: &Path, mut visit: impl FnMut(PathBuf) -> Result<()>) -> Result<usize> {
    let mut ignored = 0;
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if is_draft(&path)? {
            visit(path)?;
        } else {
            ignored += 1;
        }
    }
    Ok(ignored)
}

impl Store {
    /// A named, recoverable UTF-8 copy in the caller's user-private profile.
    /// The caller can remove this path only after the remote operation is acknowledged.
    pub fn save_editor_recovery(&self, bytes: &[u8]) -> Result<PathBuf> {
        if bytes.len() > MAX {
            return Err(Error::DraftTooLarge);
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
        let mut count = 0usize;
        scan_drafts(&dir, |_| {
            count += 1;
            if count >= ptsr_model::DraftInventory::LIMIT {
                return Err(Error::Limit);
            }
            Ok(())
        })?;
        let payload = seal(bytes)?;
        if open_blob(&payload)?.as_slice() != bytes {
            return Err(Error::CredentialLocked);
        }
        let mut tmp = tempfile::Builder::new()
            .prefix("draft-")
            .suffix(".dpapi")
            .tempfile_in(&dir)?;
        tmp.write_all(&payload)?;
        tmp.as_file().sync_all()?;
        let (_, path) = tmp.keep().map_err(|e| e.error)?;
        #[cfg(unix)]
        fs::File::open(&dir)?.sync_all()?;
        Ok(path)
    }

    fn visit_editor_copies(
        profile: &Path,
        visit: impl FnMut(PathBuf) -> Result<()>,
    ) -> Result<usize> {
        let meta = fs::symlink_metadata(profile)?;
        if !profile.is_absolute() || !meta.is_dir() || storage::reparse(&meta) {
            return Err(Error::InvalidStore);
        }
        let dir = profile.join("editor-recovery");
        let m = match fs::symlink_metadata(&dir) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(e) => return Err(e.into()),
        };
        if !m.is_dir() || storage::reparse(&m) {
            return Err(Error::InvalidStore);
        }
        scan_drafts(&dir, visit)
    }

    /// List file names only; old plaintext copies are not read or silently migrated.
    pub fn list_editor_copies(profile: &Path) -> Result<Vec<PathBuf>> {
        let mut rows = Vec::new();
        Self::visit_editor_copies(profile, |path| {
            rows.push(path);
            Ok(())
        })?;
        rows.sort();
        Ok(rows)
    }

    /// Only generated protected names leave the store; count old copies in place.
    pub fn draft_inventory(&self) -> Result<ptsr_model::DraftInventory> {
        let mut inventory = ptsr_model::DraftInventory::default();
        inventory.ignored = Self::visit_editor_copies(&self.root, |path| {
            if path.extension().is_some_and(|ext| ext == "dpapi") {
                let name = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .ok_or(Error::InvalidStore)?;
                inventory.protected.push(name.to_owned());
            } else {
                inventory.legacy += 1;
            }
            Ok(())
        })?;
        inventory.protected.sort();
        Ok(inventory)
    }

    pub fn protected_drafts(&self) -> Result<Vec<String>> {
        Ok(self.draft_inventory()?.protected)
    }

    /// The desktop submits the displayed name, not a row number or a path.
    pub fn recover_draft(&self, name: &str, destination: &Path) -> Result<()> {
        if !ptsr_model::draft_destination(destination) {
            return Err(Error::InvalidInput("destination"));
        }
        let parent = destination
            .parent()
            .ok_or(Error::InvalidInput("destination"))?;
        let mut dir = PathBuf::new();
        for part in parent.components() {
            dir.push(part);
            if matches!(part, std::path::Component::Normal(_)) {
                let meta = fs::symlink_metadata(&dir)?;
                if !meta.is_dir() || storage::reparse(&meta) {
                    return Err(Error::InvalidInput("destination"));
                }
            }
        }
        // Never place plaintext back into this profile or replace an existing file.
        if parent.canonicalize()?.starts_with(&self.root)
            || !matches!(fs::symlink_metadata(destination), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
        {
            return Err(Error::InvalidInput("destination"));
        }
        let source = Self::list_editor_copies(&self.root)?
            .into_iter()
            .find(|p| {
                p.extension().is_some_and(|ext| ext == "dpapi")
                    && p.file_name().and_then(|s| s.to_str()) == Some(name)
            })
            .ok_or(Error::NotFound)?;
        Self::recover_editor_copy(&source, destination)
    }

    pub fn delete_editor_copy(path: &Path) -> Result<()> {
        let profile = path
            .parent()
            .and_then(Path::parent)
            .ok_or(Error::InvalidInput("draft path"))?;
        if !Self::list_editor_copies(profile)?.iter().any(|p| p == path) {
            return Err(Error::InvalidInput("draft path"));
        }
        // Never allow maintenance to remove a recovery copy before a live editor receives its acknowledgement.
        let _lock = storage::locked_directory(profile)?;
        if !Self::list_editor_copies(profile)?.iter().any(|p| p == path) {
            return Err(Error::NotFound);
        }
        fs::remove_file(path)?;
        Ok(())
    }
    /// Explicit human-initiated plaintext export. Source is never deleted; destination must be new.
    pub fn recover_editor_copy(source: &Path, destination: &Path) -> Result<()> {
        if !source.is_absolute()
            || !destination.is_absolute()
            || source.extension().and_then(|s| s.to_str()) != Some("dpapi")
        {
            return Err(Error::InvalidInput("draft paths"));
        }
        let meta = fs::symlink_metadata(source)?;
        if !meta.is_file() || storage::reparse(&meta) || meta.len() > (MAX + 8192) as u64 {
            return Err(Error::InvalidStore);
        }
        let blob = storage::read_raw(source)?.ok_or(Error::NotFound)?;
        let plain = open_blob(&blob)?;
        if plain.len() > MAX {
            return Err(Error::Limit);
        }
        let mut tmp = tempfile::NamedTempFile::new_in(
            destination
                .parent()
                .ok_or(Error::InvalidInput("destination"))?,
        )?;
        tmp.write_all(&plain)?;
        tmp.as_file().sync_all()?;
        tmp.persist_noclobber(destination).map_err(|e| e.error)?;
        Ok(())
    }
}
