//! The local half of one SFTP tab: a single folder read on demand.
//!
//! The pane never walks a tree, never follows a symbolic link and never opens
//! a file: it only shows names, kinds and sizes, so a network share or a
//! mounted device cannot turn one click into an unbounded scan. The folder is
//! released together with the tab.
use portico_model::Language;
use std::{
    fs,
    path::{Component, Path, PathBuf},
};

/// One read cannot freeze the pane on an enormous folder.
const MAX_ROWS: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LocalEntry {
    pub name: String,
    pub is_dir: bool,
    /// A link is shown but never entered and never offered for a transfer.
    pub is_link: bool,
    /// Only a regular file carries a size.
    pub size: Option<u64>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Scan {
    pub entries: Vec<LocalEntry>,
    /// Names that were not valid UTF-8 or whose metadata could not be read.
    pub skipped: usize,
    /// The folder held more entries than the cap could show.
    pub truncated: bool,
}

/// Reads one level of `dir`. Errors are per entry: an entry that vanished
/// between enumeration and metadata is counted, not fatal. The first `cap`
/// readable entries in directory order are kept and then sorted, so a huge
/// folder costs a bounded amount of memory.
pub(crate) fn scan(dir: &Path, cap: usize) -> std::io::Result<Scan> {
    let mut entries = Vec::new();
    let mut skipped = 0usize;
    let mut truncated = false;
    for item in fs::read_dir(dir)? {
        let Ok(item) = item else {
            skipped += 1;
            continue;
        };
        let Some(name) = item.file_name().to_str().map(str::to_owned) else {
            skipped += 1;
            continue;
        };
        let Ok(meta) = item.metadata() else {
            skipped += 1;
            continue;
        };
        if entries.len() >= cap {
            truncated = true;
            break;
        }
        let kind = meta.file_type();
        entries.push(LocalEntry {
            name,
            is_dir: kind.is_dir(),
            is_link: kind.is_symlink(),
            size: (!kind.is_dir() && !kind.is_symlink()).then_some(meta.len()),
        });
    }
    entries.sort_by(|a, b| {
        (!a.is_dir, a.name.to_lowercase())
            .cmp(&(!b.is_dir, b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(Scan {
        entries,
        skipped,
        truncated,
    })
}

/// Joins a row name to its folder only when the name is one direct child:
/// a dot, a dot-dot, a separator, a drive prefix or a control character is
/// refused, so a listing can never address anything outside the shown folder.
///
/// The same function joins a *remote* name to the local destination folder, so
/// the name is also checked against the rules of the local filesystem. A name
/// that Windows would resolve to another object — a device, an alternate data
/// stream, a name with a trailing dot or space that the filesystem trims — is
/// refused instead of being silently rewritten: a file must never land under a
/// name the user did not see.
pub(crate) fn child(dir: &Path, name: &str) -> Option<PathBuf> {
    // Components alone would silently discard a trailing separator or `/.`.
    if name.chars().any(char::is_control) || name.contains([':', '/', '\\']) {
        return None;
    }
    let mut parts = Path::new(name).components();
    if !matches!(parts.next(), Some(Component::Normal(_))) || parts.next().is_some() {
        return None;
    }
    if rejected_by_local_rules(name) {
        return None;
    }
    Some(dir.join(name))
}

/// Characters Windows refuses in a name, plus the names the system reserves
/// for devices even when they carry an extension (`CON.txt`, `nul.log`).
#[cfg(windows)]
fn rejected_by_local_rules(name: &str) -> bool {
    if name.contains(['<', '>', '"', '|', '?', '*']) {
        return true;
    }
    // Windows drops trailing dots and spaces, so "notes." names "notes".
    if name.ends_with('.') || name.ends_with(' ') {
        return true;
    }
    let stem = name.split('.').next().unwrap_or(name);
    let stem = stem.trim_end_matches([' ', '.']);
    let upper = stem.to_ascii_uppercase();
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CLOCK$") {
        return true;
    }
    for prefix in ["COM", "LPT"] {
        if let Some(rest) = upper.strip_prefix(prefix)
            && matches!(
                rest,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        {
            return true;
        }
    }
    false
}

/// A POSIX filesystem keeps dots, spaces and most punctuation, so only the
/// checks above apply; `:` is refused everywhere to keep one rule set.
#[cfg(not(windows))]
fn rejected_by_local_rules(_name: &str) -> bool {
    false
}

/// Inspect the full spelling before the OS can strip a suffix, including on
/// an intermediate directory. Explicit navigation is not a name alias.
pub(crate) fn has_windows_path_alias(path: &str) -> bool {
    cfg!(windows)
        && path
            .split(['/', '\\'])
            .any(|part| !matches!(part, "." | "..") && part.ends_with([' ', '.']))
}

/// The folder the user chose and the rows read from it. Nothing here talks to
/// a server: the remote listing stays the property of the session tab.
#[derive(Default)]
pub(crate) struct LocalPane {
    /// What the user typed; kept apart from `folder` so a failed read does not
    /// silently rewrite the field.
    pub address: String,
    pub folder: Option<PathBuf>,
    pub entries: Vec<LocalEntry>,
    pub selected: Option<String>,
    pub error: String,
    pub skipped: usize,
    pub truncated: bool,
}

// Check the directory itself even when the typed path ends with a separator
// or `/.`. On Windows a junction can look like an ordinary directory.
pub(crate) fn plain_folder(folder: &Path) -> std::io::Result<bool> {
    let meta = fs::symlink_metadata(folder.components().as_path())?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            // FILE_ATTRIBUTE_REPARSE_POINT
            return Ok(false);
        }
    }
    Ok(meta.is_dir())
}

#[cfg(all(test, any(unix, windows)))]
pub(crate) fn linked_test_folder(root: &Path) -> PathBuf {
    let target = root.join("other");
    let link = root.join("listed");
    fs::create_dir(&target).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target, &link).unwrap();
    #[cfg(windows)]
    assert!(
        std::process::Command::new("cmd.exe")
            .current_dir(root)
            .args(["/d", "/c", "mklink", "/j", "listed", "other"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(link.canonicalize().unwrap(), target.canonicalize().unwrap());
    link
}

impl LocalPane {
    fn refuse(&mut self, lang: Language, ru: &str, en: &str) -> bool {
        self.error = lang.text(ru, en).to_owned();
        false
    }

    /// Retire the last read without changing the address or touching the disk.
    pub fn clear_listing(&mut self) {
        self.selected = None;
        self.entries.clear();
        self.folder = None;
        self.skipped = 0;
        self.truncated = false;
        self.error.clear();
    }

    /// Reads the typed folder. A relative or empty address, a regular file and
    /// an unreadable folder all leave no rows and set one message.
    pub fn open(&mut self, address: &str, lang: Language) -> bool {
        self.clear_listing();
        if address.trim().is_empty() {
            return self.refuse(lang, "Укажите локальную папку.", "Choose a local folder.");
        }
        if address.chars().any(char::is_control) || !Path::new(address).is_absolute() {
            return self.refuse(
                lang,
                "Нужен абсолютный путь без служебных символов.",
                "An absolute path without control characters is required.",
            );
        }
        if has_windows_path_alias(address) {
            return self.refuse(
                lang,
                "Имя папки не должно заканчиваться пробелом или точкой.",
                "A folder name must not end with a space or dot.",
            );
        }
        let folder = PathBuf::from(address);
        match plain_folder(&folder) {
            Ok(true) => {}
            Ok(false) => {
                return self.refuse(
                    lang,
                    "Выберите обычную папку, а не файл или ссылку.",
                    "Choose a regular folder, not a file or link.",
                );
            }
            Err(_) => return self.refuse(lang, "Папка недоступна.", "The folder is not readable."),
        }
        match scan(&folder, MAX_ROWS) {
            Ok(result) => {
                address.clone_into(&mut self.address);
                self.folder = Some(folder);
                self.entries = result.entries;
                self.skipped = result.skipped;
                self.truncated = result.truncated;
                true
            }
            Err(_) => self.refuse(lang, "Папка недоступна.", "The folder is not readable."),
        }
    }

    /// Re-reads whatever the address field holds. The field is the only source
    /// of a new folder, so a refresh never silently reads another path.
    pub fn refresh(&mut self, lang: Language) -> bool {
        let address = self.address.clone();
        self.open(&address, lang)
    }

    /// One step to the parent folder; the filesystem root stays the root.
    pub fn up(&mut self, lang: Language) -> bool {
        let Some(parent) = self.folder.as_deref().and_then(Path::parent) else {
            return false;
        };
        let address = parent.to_string_lossy().into_owned();
        self.open(&address, lang)
    }

    /// Selects a row that is actually shown; any other name clears the choice.
    pub fn select(&mut self, name: &str) -> bool {
        if self.entries.iter().any(|e| e.name == name) {
            self.selected = Some(name.to_owned());
            true
        } else {
            self.selected = None;
            false
        }
    }

    pub fn selected_entry(&self) -> Option<&LocalEntry> {
        let name = self.selected.as_deref()?;
        self.entries.iter().find(|e| e.name == name)
    }

    /// A file the queue may upload: a regular file of this folder, never a
    /// link and never a folder.
    ///
    /// The row was read earlier, so the target is checked again here without
    /// following links: between the listing and the click the same name can be
    /// replaced by a folder, a link or a device, and an upload must never open
    /// whatever now sits under that name.
    pub fn selected_file(&self) -> Option<PathBuf> {
        let entry = self.selected_entry()?;
        if entry.is_dir || entry.is_link {
            return None;
        }
        let folder = self.folder.as_deref()?;
        if !plain_folder(folder).ok()? {
            return None;
        }
        let path = child(folder, &entry.name)?;
        let meta = fs::symlink_metadata(&path).ok()?;
        meta.file_type().is_file().then_some(path)
    }

    /// Where a remote file may be written: this folder, same base name, and
    /// only when the name is a direct child.
    ///
    /// The destination is checked as it is now, not as it was listed: a name
    /// already taken by a folder is refused, and so is a name the local
    /// filesystem would fold onto another shown name — on a case-insensitive
    /// folder `notes.md` and `Notes.md` are one file, and a download must not
    /// silently replace a document the user sees under a different spelling.
    pub fn save_target(&self, remote_name: &str) -> Option<PathBuf> {
        let folder = self.folder.as_deref()?;
        let path = child(folder, remote_name)?;
        if self
            .entries
            .iter()
            .any(|e| e.name != remote_name && same_name(&e.name, remote_name))
        {
            return None;
        }
        // A missing parent also yields NotFound. Only suggest a missing leaf
        // under a live directory; this check does not authorize an overwrite.
        if !plain_folder(folder).ok()? {
            return None;
        }
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_file() => Some(path),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Some(path),
            _ => None,
        }
    }
}

/// Whether two names address one object on the destination filesystem.
/// Only a case-insensitive folder can fold them; POSIX keeps them apart.
#[cfg(windows)]
fn same_name(shown: &str, incoming: &str) -> bool {
    shown.to_lowercase() == incoming.to_lowercase()
}

#[cfg(not(windows))]
fn same_name(_shown: &str, _incoming: &str) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    /// A fresh folder under the session temporary directory; the name is
    /// unique per test so parallel runs never share rows.
    fn fixture(tag: &str) -> PathBuf {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("portico-local-{}-{n}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn names(scan: &Scan) -> Vec<&str> {
        scan.entries.iter().map(|e| e.name.as_str()).collect()
    }

    #[test]
    fn scan_puts_folders_first_and_keeps_file_sizes() {
        let dir = fixture("order");
        fs::create_dir(dir.join("books")).unwrap();
        fs::write(dir.join("b.txt"), b"abc").unwrap();
        fs::write(dir.join("я.txt"), b"x").unwrap();
        let result = scan(&dir, MAX_ROWS).unwrap();
        assert_eq!(names(&result), ["books", "b.txt", "я.txt"]);
        assert_eq!(result.entries[0].size, None);
        assert_eq!(result.entries[1].size, Some(3));
        assert_eq!(result.entries[2].size, Some(1));
        assert_eq!(result.skipped, 0);
        assert!(!result.truncated);
    }

    #[test]
    fn scan_stops_at_the_cap_and_says_so() {
        let dir = fixture("cap");
        for n in 0..5 {
            fs::write(dir.join(format!("f{n}.bin")), b"1").unwrap();
        }
        let result = scan(&dir, 3).unwrap();
        assert_eq!(result.entries.len(), 3);
        assert!(result.truncated);
        assert_eq!(names(&result), ["f0.bin", "f1.bin", "f2.bin"]);
    }

    #[test]
    fn scan_reads_one_level_only() {
        let dir = fixture("depth");
        fs::create_dir_all(dir.join("sub/deeper")).unwrap();
        fs::write(dir.join("sub/deeper/hidden.txt"), b"x").unwrap();
        let result = scan(&dir, MAX_ROWS).unwrap();
        assert_eq!(names(&result), ["sub"]);
        assert!(result.entries[0].is_dir);
    }

    #[test]
    fn scan_refuses_a_missing_path_and_a_regular_file() {
        let dir = fixture("refuse");
        assert!(scan(&dir.join("nope"), MAX_ROWS).is_err());
        let file = dir.join("plain.txt");
        fs::write(&file, b"x").unwrap();
        assert!(scan(&file, MAX_ROWS).is_err());
    }

    #[test]
    #[cfg(any(unix, windows))]
    fn local_parent_replaced_after_listing_cannot_redirect_a_transfer() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("listed");
        let other = root.path().join("other");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("row"), b"listed").unwrap();
        let mut pane = LocalPane::default();
        let address = format!("{}/", folder.display());
        assert!(pane.open(&address, Language::En));
        assert!(pane.select("row"));
        assert_eq!(pane.selected_file(), Some(folder.join("row")));
        assert_eq!(pane.save_target("new"), Some(folder.join("new")));
        fs::rename(&folder, root.path().join("old")).unwrap();
        assert_eq!(linked_test_folder(root.path()), folder);
        fs::write(other.join("row"), b"other").unwrap();
        assert_eq!(fs::read(folder.join("row")).unwrap(), b"other");
        assert_eq!(pane.selected_file(), None);
        assert_eq!(pane.save_target("new"), None);
        assert!(!pane.refresh(Language::En));
        assert!(pane.folder.is_none() && pane.entries.is_empty());
        assert_eq!(fs::read(other.join("row")).unwrap(), b"other");
    }

    #[test]
    fn save_target_needs_a_live_parent_even_for_a_missing_leaf() {
        let folder = fixture("stale-parent");
        let mut pane = LocalPane::default();
        assert!(pane.open(folder.to_str().unwrap(), Language::En));
        let target = folder.join("notes.txt");
        assert_eq!(pane.save_target("notes.txt"), Some(target.clone()));
        fs::write(&target, b"existing").unwrap();
        assert_eq!(pane.save_target("notes.txt"), Some(target.clone()));
        assert_eq!(fs::read(&target).unwrap(), b"existing");
        fs::remove_file(target).unwrap();
        fs::remove_dir(&folder).unwrap();
        assert_eq!(pane.save_target("notes.txt"), None);
        fs::write(&folder, b"replacement").unwrap();
        assert_eq!(pane.save_target("notes.txt"), None);
        assert_eq!(fs::read(folder).unwrap(), b"replacement");
    }

    #[test]
    fn save_target_requires_an_unchanged_leaf_name() {
        let dir = fixture("leaf");
        let mut pane = LocalPane::default();
        assert!(pane.open(dir.to_str().unwrap(), Language::En));
        for name in [".env", "café", "文件.txt"] {
            assert_eq!(pane.save_target(name), Some(dir.join(name)));
        }
        for name in ["a/", "a\\", "a/.", "a\\.", "a//", "a/./b", "a\\.\\b"] {
            assert_eq!(pane.save_target(name), None, "accepted {name:?}");
            assert_eq!(child(&dir, name), None, "joined {name:?}");
        }
    }

    #[test]
    fn child_accepts_one_normal_name_only() {
        let dir = Path::new("C:/base");
        assert_eq!(
            child(dir, "отчёт.txt"),
            Some(PathBuf::from("C:/base").join("отчёт.txt"))
        );
        for bad in ["", ".", "..", "a/b", "a\\b", "C:x", "nul\u{1}"] {
            assert_eq!(child(dir, bad), None, "accepted {bad:?}");
        }
    }

    /// A remote name is joined to the local folder, so a name the local system
    /// would resolve to another object must be refused, not rewritten.
    #[test]
    #[cfg(windows)]
    fn child_refuses_names_windows_would_rewrite() {
        let dir = Path::new("C:/base");
        for bad in [
            "CON",
            "con",
            "Con.txt",
            "nul.log",
            "aux",
            "prn.dat",
            "COM1",
            "com9.txt",
            "LPT1",
            "lpt3.log",
            "clock$",
            "trailing.",
            "trailing ",
            "dot. ",
            "stream:name",
            "que?stion",
            "sta*r",
            "pi|pe",
            "less<",
            "gre>ater",
            "quo\"te",
        ] {
            assert_eq!(child(dir, bad), None, "accepted {bad:?}");
        }
        // Names that only look like devices stay usable.
        for good in [
            "console.txt",
            "COM10.log",
            "aux-1",
            "null.txt",
            "CONTRACT.md",
            "note.txt",
            ".hidden",
            "отчёт (1).txt",
        ] {
            assert_eq!(
                child(dir, good),
                Some(PathBuf::from("C:/base").join(good)),
                "refused {good:?}"
            );
        }
    }

    /// The rule depends on the destination filesystem, so a POSIX folder keeps
    /// names Windows would refuse; only the folder-escape checks apply there.
    #[test]
    #[cfg(not(windows))]
    fn child_keeps_posix_names_accepted() {
        let dir = Path::new("/base");
        assert_eq!(
            child(dir, "trailing."),
            Some(PathBuf::from("/base").join("trailing."))
        );
        assert_eq!(
            child(dir, "com1"),
            Some(PathBuf::from("/base").join("com1"))
        );
    }

    #[test]
    fn local_address_never_switches_to_a_trimmed_folder() {
        let root = fixture("address");
        let dir = root.join("notes");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("entry"), b"ok").unwrap();
        let text = dir.to_str().unwrap();
        let mut pane = LocalPane::default();
        for bad in [format!("{text}\t"), format!("\n{text}"), format!(" {text}")] {
            assert!(pane.open(text, Language::En));
            assert!(pane.select("entry"));
            pane.address = bad.clone();
            assert!(!pane.refresh(Language::En), "{bad:?}");
            assert_eq!(pane.address, bad);
            assert!(pane.folder.is_none() && pane.entries.is_empty() && pane.selected.is_none());
            assert!(pane.save_target("other").is_none());
        }
        assert!(!pane.open(" \t ", Language::En));
        assert_eq!(pane.error, "Choose a local folder.");
        #[cfg(windows)]
        for suffix in [" ", ".", "./child", " \\child"] {
            assert!(!pane.open(&format!("{text}{suffix}"), Language::En));
            assert!(pane.error.contains("space or dot"));
        }
        #[cfg(unix)]
        for suffix in [" ", "."] {
            let exact = format!("{text}{suffix}");
            fs::create_dir(&exact).unwrap();
            assert!(pane.open(&exact, Language::En));
            assert!(pane.entries.is_empty());
            assert_eq!(pane.address, exact);
        }
        assert!(pane.open(&format!("{text}/./../notes/"), Language::En));
        assert!(pane.select("entry"));
    }

    #[test]
    fn open_refuses_relative_and_file_addresses_without_rows() {
        let dir = fixture("open");
        let mut pane = LocalPane::default();
        assert!(!pane.open("relative/path", Language::Ru));
        assert!(pane.folder.is_none());
        assert!(pane.entries.is_empty());
        assert!(!pane.error.is_empty());
        let file = dir.join("f.txt");
        fs::write(&file, b"x").unwrap();
        assert!(!pane.open(&file.to_string_lossy(), Language::Ru));
        assert!(pane.error.contains("файл"));
        assert!(pane.folder.is_none());
    }

    #[test]
    fn open_reads_a_folder_and_clears_a_stale_selection_on_change() {
        let dir = fixture("select");
        fs::create_dir(dir.join("inner")).unwrap();
        fs::write(dir.join("note.md"), b"hi").unwrap();
        let mut pane = LocalPane::default();
        assert!(pane.open(&dir.to_string_lossy(), Language::Ru));
        assert_eq!(pane.entries.len(), 2);
        assert!(pane.select("note.md"));
        assert_eq!(pane.selected_file(), Some(dir.join("note.md")));
        assert_eq!(pane.save_target("note.md"), Some(dir.join("note.md")));
        // A folder row is never an upload source, and `..` is never a target.
        assert!(pane.select("inner"));
        assert_eq!(pane.selected_file(), None);
        assert_eq!(pane.save_target(".."), None);
        // Walking up clears the old selection instead of carrying its name.
        assert!(pane.up(Language::Ru));
        pane.select("select");
        assert_eq!(pane.selected, None);
    }

    /// A row is read once and used later: the upload source is re-checked
    /// without following links, so a name replaced after the listing cannot
    /// make the queue open a folder, a link or a device.
    #[test]
    fn selected_file_rechecks_the_target_and_refuses_a_replacement() {
        let dir = fixture("recheck");
        fs::write(dir.join("doc.txt"), b"abc").unwrap();
        let mut pane = LocalPane::default();
        assert!(pane.open(&dir.to_string_lossy(), Language::Ru));
        assert!(pane.select("doc.txt"));
        assert_eq!(pane.selected_file(), Some(dir.join("doc.txt")));
        // The same name is now a folder: the stale row must not be uploaded.
        fs::remove_file(dir.join("doc.txt")).unwrap();
        fs::create_dir(dir.join("doc.txt")).unwrap();
        assert_eq!(pane.selected_file(), None);
        // And once it is gone there is no path at all.
        fs::remove_dir(dir.join("doc.txt")).unwrap();
        assert_eq!(pane.selected_file(), None);
    }

    /// On a case-insensitive folder one download must not land on a document
    /// shown under another spelling, and never onto a folder.
    #[test]
    #[cfg(windows)]
    fn save_target_refuses_case_aliases_and_folders() {
        let dir = fixture("alias");
        fs::write(dir.join("Notes.md"), b"x").unwrap();
        fs::create_dir(dir.join("papers")).unwrap();
        let mut pane = LocalPane::default();
        assert!(pane.open(&dir.to_string_lossy(), Language::Ru));
        assert_eq!(pane.save_target("notes.md"), None, "alias of Notes.md");
        assert_eq!(pane.save_target("PAPERS"), None, "a folder is not a target");
        assert_eq!(pane.save_target("Notes.md"), Some(dir.join("Notes.md")));
        assert_eq!(pane.save_target("fresh.md"), Some(dir.join("fresh.md")));
    }

    /// POSIX keeps `notes.md` and `Notes.md` as two files, so the alias rule
    /// must not refuse a name there.
    #[test]
    #[cfg(not(windows))]
    fn save_target_keeps_posix_case_distinct() {
        let dir = fixture("alias-posix");
        fs::write(dir.join("Notes.md"), b"x").unwrap();
        let mut pane = LocalPane::default();
        assert!(pane.open(&dir.to_string_lossy(), Language::Ru));
        assert_eq!(pane.save_target("notes.md"), Some(dir.join("notes.md")));
    }

    #[test]
    fn session_reset_keeps_the_local_folder_and_drops_remote_rows() {
        use portico_model::{TransferKind, TransferState};
        let dir = fixture("reset");
        fs::write(dir.join("keep.txt"), b"x").unwrap();
        let mut sftp = crate::state::Sftp::default();
        assert!(sftp.local.open(&dir.to_string_lossy(), Language::Ru));
        sftp.path = "/srv".into();
        sftp.apply_transfer(1, TransferKind::Upload, "x".into(), TransferState::Running);
        sftp.reset_remote();
        assert_eq!(sftp.path, "");
        assert!(sftp.transfers.is_empty());
        assert_eq!(sftp.local.folder, Some(dir.clone()));
        assert_eq!(sftp.local.entries.len(), 1);
    }
}
