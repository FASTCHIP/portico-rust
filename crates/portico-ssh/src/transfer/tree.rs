//! Pure planning for a recursive SFTP tree copy (plan item 6.3, recursion).
//!
//! The transport lists one directory at a time; this module turns those flat
//! listings into a deterministic, ordered plan and refuses anything it cannot
//! copy safely. Nothing here performs I/O, dials, or reads configuration:
//! the caller lists and transfers, this module only decides.
//!
//! The rules that matter for the release:
//! - a plan is only built from names that are legal on the destination, so a
//!   remote tree cannot create a path the local file system would fold onto
//!   another entry (the destination is Windows);
//! - a file whose parent directory is not part of the same listing is refused
//!   instead of being created at an implicit depth;
//! - depth, entry count and total bytes are checked before any transfer, so a
//!   hostile tree cannot exhaust the queue one file at a time;
//! - parents always come before their children, and the order is independent
//!   of the order the server happened to return.

use super::validate_basename;
use std::{collections::HashMap, path::Path};

/// What a listed entry is. Links, devices and sockets are never planned: the
/// caller lists only regular files and directories.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
}

/// One entry of a listing, as seen on the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Item<'a> {
    /// Path relative to the copied directory, `/`-separated, no leading slash.
    pub path: &'a str,
    pub kind: Kind,
    pub size: u64,
}

/// Caps applied before a single byte moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Maximum number of components in a relative path.
    pub max_depth: usize,
    pub max_entries: usize,
    pub max_total_bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_depth: 32,
            max_entries: 10_000,
            max_total_bytes: 1 << 40,
        }
    }
}

/// One step of the plan. Directories are created in order; files are sent in
/// order into directories that already exist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Dir(String),
    File { path: String, size: u64 },
}

/// Why a tree was refused before it started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refuse {
    /// A path or one of its components is not a portable single name.
    InvalidName(String),
    /// Deeper than `Limits::max_depth`.
    Depth(String),
    /// More entries than `Limits::max_entries`.
    TooManyEntries,
    /// Files add up to more than `Limits::max_total_bytes`.
    TooManyBytes,
    /// The same path was listed twice.
    Duplicate(String),
    /// The same path was listed as both a file and a directory.
    KindClash(String),
    /// The parent of this path is missing or is not a directory.
    MissingParent(String),
    /// Two siblings differ only by case, which the destination folds together.
    CaseClash(String),
}

fn depth(path: &str) -> usize {
    path.split('/').count()
}

fn parent(path: &str) -> Option<&str> {
    path.rfind('/').map(|at| &path[..at])
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Build the ordered plan for one directory tree.
///
/// `items` are relative paths of everything below the copied directory,
/// including its subdirectories. The directed tree is validated first and only
/// then sorted, so a refused tree never yields a partial plan. Order is
/// `(depth, path)`, which puts every parent before its children and makes the
/// result independent of listing order.
pub fn plan(items: &[Item<'_>], limits: Limits) -> Result<Vec<Step>, Refuse> {
    if items.len() > limits.max_entries {
        return Err(Refuse::TooManyEntries);
    }
    let mut kinds: HashMap<&str, Kind> = HashMap::with_capacity(items.len());
    for item in items {
        match kinds.insert(item.path, item.kind) {
            Some(previous) if previous != item.kind => {
                return Err(Refuse::KindClash(item.path.to_owned()));
            }
            Some(_) => return Err(Refuse::Duplicate(item.path.to_owned())),
            None => {}
        }
    }
    for item in items {
        if item.path.is_empty()
            || item.path.len() > 4096
            || item.path.starts_with('/')
            || item.path.chars().any(char::is_control)
        {
            return Err(Refuse::InvalidName(item.path.to_owned()));
        }
        for component in item.path.split('/') {
            if component == "." || component == ".." || validate_basename(component).is_err() {
                return Err(Refuse::InvalidName(item.path.to_owned()));
            }
        }
        if depth(item.path) > limits.max_depth {
            return Err(Refuse::Depth(item.path.to_owned()));
        }
        if let Some(parent) = parent(item.path) {
            match kinds.get(parent) {
                Some(Kind::Dir) => {}
                _ => return Err(Refuse::MissingParent(item.path.to_owned())),
            }
        }
    }
    // Exact duplicates were rejected above. Check both case directions: e.g.
    // final sigma and sigma have distinct lowercase forms but the same uppercase.
    let mut lower = std::collections::HashSet::with_capacity(items.len());
    let mut upper = std::collections::HashSet::with_capacity(items.len());
    for item in items {
        let dir = parent(item.path);
        let name = basename(item.path);
        let caps = super::upper_name(name);
        if !lower.insert((dir, name.to_lowercase())) || !upper.insert((dir, caps)) {
            return Err(Refuse::CaseClash(item.path.to_owned()));
        }
    }
    let mut total = 0u64;
    for item in items {
        if item.kind == Kind::File {
            total = total.checked_add(item.size).ok_or(Refuse::TooManyBytes)?;
        }
    }
    if total > limits.max_total_bytes {
        return Err(Refuse::TooManyBytes);
    }

    let mut ordered: Vec<&Item<'_>> = items.iter().collect();
    ordered.sort_by(|left, right| {
        depth(left.path)
            .cmp(&depth(right.path))
            .then_with(|| left.path.cmp(right.path))
    });
    Ok(ordered
        .into_iter()
        .map(|item| match item.kind {
            Kind::Dir => Step::Dir(item.path.to_owned()),
            Kind::File => Step::File {
                path: item.path.to_owned(),
                size: item.size,
            },
        })
        .collect())
}

/// Why a local directory could not be turned into a plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanError {
    /// The tree broke a planning rule (name, depth, count, bytes).
    Refused(Refuse),
    /// A link, device, socket or a name that is not valid UTF-8 sits in the
    /// tree. Following a link could leave the copied directory, so it is
    /// refused instead of being flattened.
    NotPlain(String),
    /// A directory could not be read; the relative name is reported, not the
    /// absolute path of the user's folder.
    Unreadable(String),
}

/// Read a local directory tree into the ordered plan of `plan`.
///
/// Only regular files and directories are accepted. Names must be UTF-8 and
/// portable. Bound the entry count and recursion during the walk, then
/// enforce all limits in `plan` before any transfer. The caller owns
/// the root itself: the plan contains only what is inside it.
pub fn scan(root: &Path, limits: Limits) -> Result<Vec<Step>, ScanError> {
    let mut found: Vec<(String, Kind, u64)> = Vec::new();
    walk(root, "", 0, limits, &mut found)?;
    let items: Vec<Item<'_>> = found
        .iter()
        .map(|(path, kind, size)| Item {
            path: path.as_str(),
            kind: *kind,
            size: *size,
        })
        .collect();
    plan(&items, limits).map_err(ScanError::Refused)
}

/// Recheck directories from the selected root down after a pause. This
/// catches prior substitutions, not races between a check and an open.
pub(super) fn check_dirs(root: &Path, relative: &str) -> crate::Result<()> {
    let mut dir = root.to_path_buf();
    crate::check_sync_root(&dir).map_err(|_| crate::Error::TreeRefused("root".into()))?;
    for component in Path::new(relative).components() {
        dir.push(component);
        crate::check_sync_root(&dir).map_err(|_| crate::Error::TreeRefused(relative.to_owned()))?;
    }
    Ok(())
}

fn walk(
    root: &Path,
    prefix: &str,
    depth: usize,
    limits: Limits,
    found: &mut Vec<(String, Kind, u64)>,
) -> Result<(), ScanError> {
    let dir = if prefix.is_empty() {
        root.to_path_buf()
    } else {
        root.join(prefix)
    };
    crate::check_sync_root(&dir).map_err(|error| {
        if error.kind() == std::io::ErrorKind::InvalidInput {
            ScanError::NotPlain(prefix.to_owned())
        } else {
            ScanError::Unreadable(prefix.to_owned())
        }
    })?;
    let listing = std::fs::read_dir(&dir).map_err(|_| ScanError::Unreadable(prefix.to_owned()))?;
    for entry in listing {
        let entry = entry.map_err(|_| ScanError::Unreadable(prefix.to_owned()))?;
        // An empty directory is still allowed as the last planned entry.
        if found.len() >= limits.max_entries {
            return Err(ScanError::Refused(Refuse::TooManyEntries));
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            return Err(ScanError::NotPlain(prefix.to_owned()));
        };
        let relative = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let kind = entry
            .file_type()
            .map_err(|_| ScanError::Unreadable(relative.clone()))?;
        if kind.is_symlink() {
            return Err(ScanError::NotPlain(relative));
        }
        if kind.is_dir() {
            if depth + 1 > limits.max_depth {
                return Err(ScanError::Refused(Refuse::Depth(relative)));
            }
            found.push((relative.clone(), Kind::Dir, 0));
            walk(root, &relative, depth + 1, limits, found)?;
        } else if kind.is_file() {
            let size = entry
                .metadata()
                .map_err(|_| ScanError::Unreadable(relative.clone()))?
                .len();
            found.push((relative, Kind::File, size));
        } else {
            return Err(ScanError::NotPlain(relative));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Item, Kind, Limits, Refuse, ScanError, Step, plan};

    fn limits() -> Limits {
        Limits::default()
    }

    fn dir(path: &str) -> Item<'_> {
        Item {
            path,
            kind: Kind::Dir,
            size: 0,
        }
    }

    fn file(path: &str, size: u64) -> Item<'_> {
        Item {
            path,
            kind: Kind::File,
            size,
        }
    }

    fn owned(steps: &[Step]) -> Vec<(String, u64)> {
        steps
            .iter()
            .map(|step| match step {
                Step::Dir(path) => (format!("d:{path}"), 0),
                Step::File { path, size } => (format!("f:{path}"), *size),
            })
            .collect()
    }

    #[test]
    fn empty_listing_is_an_empty_plan() {
        assert_eq!(plan(&[], limits()), Ok(Vec::new()));
    }

    #[test]
    fn single_file_keeps_its_size() {
        assert_eq!(
            plan(&[file("a.txt", 7)], limits()),
            Ok(vec![Step::File {
                path: "a.txt".to_owned(),
                size: 7
            }])
        );
    }

    #[test]
    fn parents_come_before_children_and_order_is_by_depth_then_path() {
        let items = [
            file("z/deep/x.bin", 3),
            dir("z/deep"),
            dir("z"),
            file("z/a.txt", 1),
            file("b.txt", 2),
        ];
        let plan = plan(&items, limits()).expect("valid tree");
        // Depth first, then path, and nothing else: at depth 1 the file "b.txt"
        // precedes the directory "z" because "b" sorts before "z". The rule that
        // matters is that no child is ever emitted before its own parent.
        assert_eq!(
            owned(&plan),
            vec![
                ("f:b.txt".to_owned(), 2),
                ("d:z".to_owned(), 0),
                ("f:z/a.txt".to_owned(), 1),
                ("d:z/deep".to_owned(), 0),
                ("f:z/deep/x.bin".to_owned(), 3),
            ]
        );
    }

    #[test]
    fn shuffled_input_gives_the_same_plan() {
        let forward = [dir("d"), dir("d/e"), file("d/e/f", 1), file("d/g", 2)];
        let mut backward = forward;
        backward.reverse();
        assert_eq!(
            plan(&forward, limits()),
            plan(&backward, limits()),
            "listing order must not change the plan"
        );
    }

    #[test]
    fn hidden_files_are_copyable() {
        // Leading dots are ordinary on POSIX servers; only "." and ".." are paths.
        assert!(plan(&[file(".bashrc", 1), dir(".config")], limits()).is_ok());
        assert!(plan(&[file(".config/settings", 1), dir(".config")], limits()).is_ok());
    }

    #[test]
    fn dot_dot_and_dot_components_are_refused() {
        assert_eq!(
            plan(&[dir("..")], limits()),
            Err(Refuse::InvalidName("..".to_owned()))
        );
        assert_eq!(
            plan(&[dir("a/../b")], limits()),
            Err(Refuse::InvalidName("a/../b".to_owned()))
        );
        assert_eq!(
            plan(&[file("./x", 0)], limits()),
            Err(Refuse::InvalidName("./x".to_owned()))
        );
    }

    #[test]
    fn absolute_and_backslash_paths_are_refused() {
        assert_eq!(
            plan(&[file("/etc/passwd", 0)], limits()),
            Err(Refuse::InvalidName("/etc/passwd".to_owned()))
        );
        assert_eq!(
            plan(&[file("a\\b", 0)], limits()),
            Err(Refuse::InvalidName("a\\b".to_owned()))
        );
        assert_eq!(
            plan(&[file("a//b", 0)], limits()),
            Err(Refuse::InvalidName("a//b".to_owned()))
        );
    }

    #[test]
    fn names_a_windows_destination_cannot_hold_are_refused() {
        for bad in ["trailing.", "trailing ", "col:on", "quest?ion", "a\u{7}b"] {
            assert_eq!(
                plan(&[file(bad, 0)], limits()),
                Err(Refuse::InvalidName(bad.to_owned())),
                "expected refusal for {bad:?}"
            );
        }
        assert_eq!(
            plan(&[file("CON", 0)], limits()),
            Err(Refuse::InvalidName("CON".to_owned()))
        );
        assert_eq!(
            plan(&[file("nul.txt", 0)], limits()),
            Err(Refuse::InvalidName("nul.txt".to_owned()))
        );
    }

    #[test]
    fn a_missing_or_file_parent_is_refused() {
        assert_eq!(
            plan(&[file("x/a", 0)], limits()),
            Err(Refuse::MissingParent("x/a".to_owned()))
        );
        assert_eq!(
            plan(&[file("x", 1), file("x/a", 0)], limits()),
            Err(Refuse::MissingParent("x/a".to_owned())),
            "a regular file cannot be a parent"
        );
    }

    #[test]
    fn duplicates_and_kind_clashes_are_refused() {
        assert_eq!(
            plan(&[file("a", 1), file("a", 1)], limits()),
            Err(Refuse::Duplicate("a".to_owned()))
        );
        assert_eq!(
            plan(&[file("a", 1), dir("a")], limits()),
            Err(Refuse::KindClash("a".to_owned()))
        );
    }

    #[test]
    fn sibling_uppercase_matches_are_checked_per_character_and_parent() {
        for (first, second) in [
            ("d/ı.txt", "d/I.txt"),
            ("d/S", "d/ſ"),
            ("d/πς", "d/πσ"),
            ("d/ßς", "d/ßσ"),
            ("d/ẞ", "d/ß"),
        ] {
            assert_eq!(
                plan(&[dir("d"), file(first, 1), file(second, 2)], limits()),
                Err(Refuse::CaseClash(second.into())),
                "{first} and {second}"
            );
        }
        assert!(
            plan(
                &[
                    dir("a"),
                    dir("b"),
                    file("a/ı.txt", 1),
                    file("b/I.txt", 2),
                    file("ß", 1),
                    file("ss", 2)
                ],
                limits()
            )
            .is_ok()
        );
    }

    #[test]
    fn siblings_differing_only_by_case_are_refused() {
        assert_eq!(
            plan(&[file("A", 1), file("a", 1)], limits()),
            Err(Refuse::CaseClash("a".to_owned()))
        );
        assert_eq!(
            plan(&[dir("П"), dir("п")], limits()),
            Err(Refuse::CaseClash("п".to_owned()))
        );
        // Different directories are different names, so these are fine.
        assert!(
            plan(
                &[dir("one"), dir("two"), file("one/A", 1), file("two/a", 1)],
                limits()
            )
            .is_ok()
        );
    }

    #[test]
    fn depth_is_counted_in_components_and_the_limit_is_inclusive() {
        let mut caps = limits();
        caps.max_depth = 2;
        assert!(plan(&[dir("a"), file("a/b", 0)], caps).is_ok());
        assert_eq!(
            plan(&[dir("a"), dir("a/b"), file("a/b/c", 0)], caps),
            Err(Refuse::Depth("a/b/c".to_owned()))
        );
        assert_eq!(
            plan(&[file("a/b/c", 0)], caps),
            Err(Refuse::Depth("a/b/c".to_owned())),
            "depth is checked before the missing parents"
        );
    }

    #[test]
    fn entry_and_byte_limits_are_inclusive_and_do_not_overflow() {
        let mut caps = limits();
        caps.max_entries = 2;
        caps.max_total_bytes = 10;
        assert!(plan(&[file("a", 5), file("b", 5)], caps).is_ok());
        assert_eq!(
            plan(&[file("a", 5), file("b", 5), file("c", 0)], caps),
            Err(Refuse::TooManyEntries)
        );
        assert_eq!(
            plan(&[file("a", 5), file("b", 6)], caps),
            Err(Refuse::TooManyBytes)
        );
        assert_eq!(
            plan(
                &[file("a", u64::MAX), file("b", u64::MAX)],
                Limits::default()
            ),
            Err(Refuse::TooManyBytes),
            "sum must not wrap into an allowed total"
        );
        caps.max_total_bytes = u64::MAX;
        for (a, b) in [(u64::MAX, 0), (u64::MAX - 1, 1), (1, u64::MAX - 1)] {
            assert!(plan(&[file("a", a), file("b", b)], caps).is_ok());
        }
        for (a, b) in [(u64::MAX, 1), (1, u64::MAX)] {
            assert_eq!(
                plan(&[file("a", a), file("b", b)], caps),
                Err(Refuse::TooManyBytes)
            );
        }
    }

    #[test]
    fn refusal_reports_the_offending_path_not_a_valid_one() {
        let items = [dir("ok"), file("ok/fine", 1), file("bad\u{1}", 0)];
        match plan(&items, limits()) {
            Err(Refuse::InvalidName(path)) => assert_eq!(path, "bad\u{1}"),
            other => panic!("expected a refusal naming the bad path, got {other:?}"),
        }
    }

    /// A one-off local folder under the process temp dir, removed on drop.
    struct Scratch(std::path::PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Self {
            use std::hash::{BuildHasher, RandomState};
            let unique = RandomState::new().hash_one((tag, std::process::id()));
            let path = std::env::temp_dir().join(format!("portico-tree-{unique:016x}"));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn write(&self, relative: &str, bytes: &[u8]) {
            let path = self.0.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, bytes).unwrap();
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn scan_reads_a_real_folder_parents_first_and_sizes_from_disk() {
        let scratch = Scratch::new("scan-order");
        scratch.write("b.txt", b"12345");
        scratch.write("sub/a.txt", b"123");
        scratch.write("sub/deep/empty", b"");
        scratch.write(".bashrc", b"x");
        let steps = super::scan(&scratch.0, limits()).unwrap();
        assert_eq!(
            owned(&steps),
            [
                ("f:.bashrc".to_owned(), 1),
                ("f:b.txt".to_owned(), 5),
                ("d:sub".to_owned(), 0),
                ("f:sub/a.txt".to_owned(), 3),
                ("d:sub/deep".to_owned(), 0),
                ("f:sub/deep/empty".to_owned(), 0),
            ],
            "parents before children, deterministic order, sizes from the disk"
        );
    }

    #[test]
    fn scan_refuses_an_entry_limit_before_any_transfer_is_planned() {
        let scratch = Scratch::new("scan-limit");
        for name in ["a", "b", "c"] {
            scratch.write(name, b"x");
        }
        let mut caps = limits();
        caps.max_entries = 2;
        assert_eq!(
            super::scan(&scratch.0, caps),
            Err(ScanError::Refused(Refuse::TooManyEntries))
        );
    }

    #[test]
    fn walk_budget_stops_during_listing_not_just_during_planning() {
        let folder = Scratch::new("wide");
        let mut caps = limits();
        caps.max_entries = 0;
        assert_eq!(super::scan(&folder.0, caps), Ok(vec![]));
        for name in ["a", "b", "c"] {
            folder.write(name, b"x");
        }
        for count in [2, 0] {
            caps.max_entries = count;
            let mut found = Vec::new();
            let result = super::walk(&folder.0, "", 0, caps, &mut found);
            assert_eq!(found.len(), count);
            assert_eq!(result, Err(ScanError::Refused(Refuse::TooManyEntries)));
        }
        caps.max_entries = 3;
        assert_eq!(super::scan(&folder.0, caps).unwrap().len(), 3);
        let nested = Scratch::new("nested");
        std::fs::create_dir_all(nested.0.join("a/b/c")).unwrap();
        assert_eq!(super::scan(&nested.0, caps).unwrap().len(), 3);
        nested.write("a/b/c/file", b"x");
        assert_eq!(
            super::scan(&nested.0, caps),
            Err(ScanError::Refused(Refuse::TooManyEntries))
        );
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn walk_budget_never_reads_a_linked_root_or_subfolder() {
        let folder = Scratch::new("linked");
        folder.write("outside/file", b"x");
        std::fs::create_dir(folder.0.join("tree")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("../outside", folder.0.join("tree/link")).unwrap();
        #[cfg(windows)]
        assert!(
            std::process::Command::new("cmd.exe")
                .current_dir(&folder.0)
                .args(["/d", "/c", "mklink", "/j", "tree\\link", "outside"])
                .output()
                .unwrap()
                .status
                .success()
        );
        let root = folder.0.join("tree");
        let link = root.join("link").join("");
        assert_eq!(std::fs::read(link.join("file")).unwrap(), b"x");
        assert_eq!(
            super::scan(&link, limits()),
            Err(ScanError::NotPlain(String::new()))
        );
        assert_eq!(
            super::scan(&root, limits()),
            Err(ScanError::NotPlain("link".into()))
        );
    }

    #[test]
    fn scan_reports_a_missing_root_as_unreadable_and_never_panics() {
        let missing = std::env::temp_dir().join("portico-tree-does-not-exist-0000");
        assert_eq!(
            super::scan(&missing, limits()),
            Err(ScanError::Unreadable(String::new()))
        );
    }
}
