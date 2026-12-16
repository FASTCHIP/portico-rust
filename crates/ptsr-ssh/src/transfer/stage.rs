//! Session-owned download stages. A name is a hint, never permission to
//! open, truncate, publish or unlink anything found in a directory listing.
use crate::{Error, Result};
use std::{
    collections::VecDeque,
    fs::{File, OpenOptions},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

// The SFTP queue has a single reader. Hold at most this many open partials;
// eviction and disconnect release only the temporary files this queue created.
const CAP: usize = 16;
#[derive(Default)]
pub(super) struct Pending(VecDeque<Part>);

pub(super) struct Part {
    remote: String,
    dst: PathBuf,
    version: String,
    file: Option<NamedTempFile>,
}

impl Pending {
    pub fn take(&mut self, remote: &str, dst: &Path, version: &str) -> Option<Part> {
        let idx = self
            .0
            .iter()
            .position(|p| p.remote == remote && p.dst == dst && p.version == version)?;
        self.0.remove(idx)
    }
    pub fn remember(&mut self, part: Part) {
        if self.0.len() == CAP {
            self.0.pop_front();
        }
        self.0.push_back(part);
    }
    pub fn complete(&mut self, remote: &str, dst: &Path, basename: &str, version: &str) {
        self.0.retain(|p| {
            !(p.remote == remote
                && p.dst == dst
                && stale_stage(&p.version, remote, basename, version))
        });
    }
}

impl Part {
    pub fn create(remote: String, dst: PathBuf, version: String) -> Result<Self> {
        let dir = dst.parent().ok_or(Error::InvalidBasename)?;
        let file = tempfile::Builder::new()
            .prefix(".portico-")
            .rand_bytes(24)
            .suffix(".part")
            .make_in(dir, |path| {
                let mut opts = OpenOptions::new();
                opts.read(true).write(true).create_new(true);
                #[cfg(windows)]
                {
                    // No FILE_SHARE_DELETE: keep this path pinned while resumable.
                    use std::os::windows::fs::OpenOptionsExt;
                    opts.share_mode(3);
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    opts.mode(0o600);
                }
                opts.open(path)
            })?;
        Ok(Self {
            remote,
            dst,
            version,
            file: Some(file),
        })
    }
    fn owned(&self) -> Result<&NamedTempFile> {
        let f = self.file.as_ref().ok_or(Error::StageChanged)?;
        let at_path = std::fs::symlink_metadata(f.path()).map_err(|_| Error::StageChanged)?;
        if !at_path.is_file() {
            return Err(Error::StageNotPrivate);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let held = f.as_file().metadata()?;
            if (held.dev(), held.ino()) != (at_path.dev(), at_path.ino()) || held.nlink() != 1 {
                return Err(Error::StageChanged);
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if at_path.file_attributes() & 0x400 != 0 {
                return Err(Error::StageNotPrivate);
            }
        }
        Ok(f)
    }
    pub fn writer(&self) -> Result<(File, u64)> {
        use std::io::Seek;
        let mut f = self.owned()?.as_file().try_clone()?;
        f.rewind()?;
        let len = f.metadata()?.len();
        Ok((f, len))
    }
    pub fn publish(mut self, length: u64) -> Result<()> {
        if self.owned()?.as_file().metadata()?.len() != length {
            return Err(Error::StageChanged);
        }
        // Close our non-delete-sharing Windows handle before the final move.
        let path = self
            .file
            .take()
            .ok_or(Error::StageChanged)?
            .into_temp_path();
        path.persist_noclobber(&self.dst).map_err(|err| {
            if err.error.kind() == std::io::ErrorKind::AlreadyExists {
                Error::DestinationExists
            } else {
                Error::Io(err.error)
            }
        })
    }
}
impl Drop for Part {
    fn drop(&mut self) {
        let cleanup = self.owned().is_ok();
        if let Some(mut f) = self.file.take() {
            if !cleanup {
                f.disable_cleanup(true);
            }
            // File closes before TempPath runs its destructor.
            drop(f.into_temp_path());
        }
    }
}

/// Stable version key in the in-memory registry, not the physical filename.
pub(crate) fn stage_name(identity: &str, basename: &str, mtime: u32, size: u64) -> String {
    let hash = stage_hash(identity, basename);
    format!(".portico-{hash:016x}.{mtime}.{size}.part")
}

/// Compare two *registry keys* after a successful publish. The caller has
/// already matched the full remote and local paths in this session's cache.
pub(crate) fn stale_stage(name: &str, identity: &str, basename: &str, keep: &str) -> bool {
    if name == keep || !name.ends_with(".part") {
        return false;
    }
    let prefix = format!(".portico-{:016x}.", stage_hash(identity, basename));
    name.len() > prefix.len() + ".part".len() && name.starts_with(&prefix)
}

/// Hash over the remote path and the target name, with a separator that cannot
/// appear in either part, so two different pairs never share a hash input.
fn stage_hash(identity: &str, basename: &str) -> u64 {
    let mut key = Vec::with_capacity(identity.len() + basename.len() + 1);
    key.extend_from_slice(identity.as_bytes());
    key.push(0);
    key.extend_from_slice(basename.as_bytes());
    fnv1a64(&key)
}

/// Stable 64-bit FNV-1a hash of the bytes, hex, lower case, zero padded to 16.
fn fnv1a64(bytes: &[u8]) -> u64 {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = OFFSET_BASIS;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::{fnv1a64, stage_name, stale_stage};

    const REMOTE: &str = "/srv/docs/notes.txt";

    fn hex(bytes: &[u8]) -> String {
        format!("{:016x}", fnv1a64(bytes))
    }

    /// The hash input, built here independently of the module.
    fn key(identity: &str, basename: &str) -> Vec<u8> {
        let mut key = identity.as_bytes().to_vec();
        key.push(0);
        key.extend_from_slice(basename.as_bytes());
        key
    }

    #[test]
    fn competing_writers_keep_the_first_result_and_preserve_unowned_paths() {
        let dir = tempfile::tempdir().unwrap();
        let dst = dir.path().join("notes.txt");
        let version = stage_name(REMOTE, "notes.txt", 1, 3);
        let old_style = dir.path().join(&version);
        std::fs::write(&old_style, b"other").unwrap();
        let make = |bytes: &[u8]| {
            use std::io::Write;
            let part = super::Part::create(REMOTE.into(), dst.clone(), version.clone()).unwrap();
            let (mut f, n) = part.writer().unwrap();
            assert_eq!(n, 0);
            f.write_all(bytes).unwrap();
            part
        };
        let a = make(b"one");
        let b = make(b"two");
        assert_ne!(a.owned().unwrap().path(), b.owned().unwrap().path());
        a.publish(3).unwrap();
        assert!(matches!(b.publish(3), Err(crate::Error::DestinationExists)));
        assert_eq!(std::fs::read(&dst).unwrap(), b"one");
        assert_eq!(std::fs::read(&old_style).unwrap(), b"other");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn eviction_and_disconnect_only_remove_owned_files() {
        let dir = tempfile::tempdir().unwrap();
        let other = dir.path().join(".portico-user.part");
        std::fs::write(&other, b"mine").unwrap();
        let mut pending = super::Pending::default();
        for i in 0..=super::CAP {
            let dst = dir.path().join(format!("local-{i}"));
            let part = super::Part::create(REMOTE.into(), dst, i.to_string()).unwrap();
            pending.remember(part);
        }
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            super::CAP + 1
        );
        assert!(
            pending
                .take(REMOTE, &dir.path().join("local-0"), "0")
                .is_none()
        );
        drop(pending);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        assert_eq!(std::fs::read(other).unwrap(), b"mine");
    }

    #[cfg(unix)]
    #[test]
    fn switched_name_is_never_followed_or_unlinked() {
        let dir = tempfile::tempdir().unwrap();
        let dst = dir.path().join("notes.txt");
        let part = super::Part::create(REMOTE.into(), dst.clone(), "v1".into()).unwrap();
        let path = part.owned().unwrap().path().to_owned();
        std::fs::remove_file(&path).unwrap();
        let foreign = dir.path().join("other");
        std::fs::write(&foreign, b"foreign").unwrap();
        std::os::unix::fs::symlink(&foreign, &path).unwrap();
        assert!(part.writer().is_err());
        assert!(part.publish(7).is_err());
        assert!(path.is_symlink());
        assert!(!dst.exists());
        assert_eq!(std::fs::read(foreign).unwrap(), b"foreign");
    }

    #[test]
    fn fnv1a64_known_vectors() {
        assert_eq!(hex(b""), "cbf29ce484222325");
        assert_eq!(hex(b"a"), "af63dc4c8601ec8c");
        assert_eq!(hex(b"foobar"), "85944171f73967e8");
    }

    #[test]
    fn stage_name_has_the_expected_shape() {
        let expected = format!(
            ".portico-{}.1700000000.4096.part",
            hex(&key(REMOTE, "notes.txt"))
        );
        assert_eq!(stage_name(REMOTE, "notes.txt", 1700000000, 4096), expected);
    }

    #[test]
    fn stage_name_changes_with_the_remote_version() {
        let base = stage_name(REMOTE, "notes.txt", 1700000000, 4096);
        let newer = stage_name(REMOTE, "notes.txt", 1700000001, 4096);
        let larger = stage_name(REMOTE, "notes.txt", 1700000000, 4097);
        assert_ne!(base, newer);
        assert_ne!(base, larger);
        let hash = |name: &str| {
            name.strip_prefix(".portico-")
                .and_then(|rest| rest.split('.').next())
                .map(str::to_owned)
        };
        assert_eq!(hash(&base), hash(&newer));
        assert_eq!(hash(&base), hash(&larger));
    }

    #[test]
    fn a_same_named_file_in_another_directory_gets_its_own_stage() {
        let one = stage_name("/one/notes.txt", "notes.txt", 1700000000, 4096);
        let two = stage_name("/two/notes.txt", "notes.txt", 1700000000, 4096);
        assert_ne!(one, two);
        // Dropping stale stages of one transfer must never reach the other.
        assert!(!stale_stage(&two, "/one/notes.txt", "notes.txt", &one));
        assert!(!stale_stage(&one, "/two/notes.txt", "notes.txt", &two));
    }

    #[test]
    fn the_pair_separator_keeps_path_and_name_apart() {
        let a = stage_name("/x/y", "z", 1, 2);
        let b = stage_name("/x/", "yz", 1, 2);
        assert_ne!(a, b);
    }

    #[test]
    fn stage_name_is_bounded_and_ascii_for_any_input() {
        let long = "x".repeat(255);
        for identity in ["", "/", "/файл/путь", "../a\\b:c", long.as_str()] {
            for name in ["", "файл.bin", long.as_str(), "../a\\b:c"] {
                let stage = stage_name(identity, name, u32::MAX, u64::MAX);
                assert!(stage.len() <= 120, "{stage}");
                assert!(stage.is_ascii(), "{stage}");
                assert_eq!(stage.matches(".part").count(), 1, "{stage}");
                assert!(stage.ends_with(".part"), "{stage}");
            }
        }
    }

    #[test]
    fn stage_name_has_no_separators_or_parent_segments() {
        let stage = stage_name("../a/b\\c", "../a/b\\c", 1, 2);
        assert!(!stage.contains('/'));
        assert!(!stage.contains('\\'));
        assert!(!stage.contains(':'));
        assert!(!stage.contains(".."));
        assert_ne!(stage, "..");
    }

    #[test]
    fn stale_stage_matches_only_other_versions_of_the_same_transfer() {
        let keep = stage_name(REMOTE, "notes.txt", 1700000000, 4096);
        let older = stage_name(REMOTE, "notes.txt", 1699999999, 4096);
        let other = stage_name(REMOTE, "other.txt", 1700000000, 4096);
        assert!(!stale_stage(&keep, REMOTE, "notes.txt", &keep));
        assert!(stale_stage(&older, REMOTE, "notes.txt", &keep));
        assert!(!stale_stage(&other, REMOTE, "notes.txt", &keep));
        assert!(!stale_stage("notes.txt", REMOTE, "notes.txt", &keep));
        assert!(!stale_stage(".portico-", REMOTE, "notes.txt", &keep));
    }
}
