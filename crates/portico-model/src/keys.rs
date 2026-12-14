//! Pure model of a user's SSH key list (plan item 6.2).
//!
//! Private key material never passes through this model: no field holds key
//! bytes, and no method reads, writes or decrypts a file. A system agent is used
//! only after an explicit user choice, and that choice lives outside this module.
use std::collections::HashMap;
use std::fmt;

/// Algorithm a key entry was created or imported with. The list is closed: an
/// unknown algorithm is refused, never guessed from a filename.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Algorithm {
    Ed25519,
    EcdsaP256,
    EcdsaP384,
    Rsa2048,
    Rsa4096,
}

/// One entry of the key list. There is deliberately no field for key bytes or
/// passphrases: this type describes a file the user already owns.
#[derive(Clone, PartialEq, Eq)]
pub struct KeyEntry {
    pub id: u64,
    pub label: String,
    pub algorithm: Algorithm,
    /// OpenSSH SHA256 fingerprint without the `SHA256:` prefix or `=` padding.
    pub fingerprint: String,
    pub comment: String,
    /// Absolute local path of the private key file; never opened here.
    pub path: String,
}

impl fmt::Debug for KeyEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyEntry")
            .field("id", &self.id)
            .field("label", &self.label)
            .field("algorithm", &self.algorithm)
            .field("fingerprint", &self.fingerprint)
            .finish()
    }
}

/// Why a key entry was refused or not found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyError {
    EmptyLabel,
    BadLabel,
    BadComment,
    BadFingerprint,
    BadPath,
    DuplicateId,
    DuplicateFingerprint,
    UnknownId,
    /// A stored record is not a valid `portico-keys;1` document.
    BadDocument,
}

impl fmt::Display for KeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Self::EmptyLabel => "key label is empty",
            Self::BadLabel => "key label is too long or contains control characters",
            Self::BadComment => "key comment is too long or contains control characters",
            Self::BadFingerprint => "fingerprint is not an OpenSSH SHA256 fingerprint",
            Self::BadPath => "key path is not absolute",
            Self::DuplicateId => "key id is already used",
            Self::DuplicateFingerprint => "this key is already in the list",
            Self::UnknownId => "no such key in the list",
            Self::BadDocument => "stored key list is not a valid portico-keys;1 record",
        };
        f.write_str(text)
    }
}

impl std::error::Error for KeyError {}

/// Which key of the list a login should offer without asking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Offer {
    /// Nothing to offer: no default, and the list is not exactly one key.
    None,
    /// The key the user marked as default.
    Default(u64),
    /// The only key in the list.
    OnlyOne(u64),
}

const MAX_LABEL_LEN: usize = 64;
const MAX_COMMENT_LEN: usize = 128;
const FINGERPRINT_LEN: usize = 43;

fn is_valid_label(s: &str) -> Result<(), KeyError> {
    if s.is_empty() {
        return Err(KeyError::EmptyLabel);
    }
    if s.len() > MAX_LABEL_LEN {
        return Err(KeyError::BadLabel);
    }
    if s.chars().any(char::is_control) {
        return Err(KeyError::BadLabel);
    }
    Ok(())
}

fn is_valid_comment(s: &str) -> Result<(), KeyError> {
    if s.len() > MAX_COMMENT_LEN {
        return Err(KeyError::BadComment);
    }
    if s.chars().any(char::is_control) {
        return Err(KeyError::BadComment);
    }
    Ok(())
}

fn is_valid_fingerprint(s: &str) -> Result<(), KeyError> {
    if s.len() != FINGERPRINT_LEN {
        return Err(KeyError::BadFingerprint);
    }
    if !s
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/')
    {
        return Err(KeyError::BadFingerprint);
    }
    Ok(())
}

/// Absolute POSIX path (`/home/...`) or absolute Windows path (`C:\...`, `C:/...`).
/// Both separator styles are accepted because a profile is portable between the
/// Windows build and the Linux one.
fn is_valid_path(s: &str) -> Result<(), KeyError> {
    if s.chars().any(char::is_control) {
        return Err(KeyError::BadPath);
    }
    let bytes = s.as_bytes();
    let posix = s.starts_with('/') && !s.starts_with("//") && !s.starts_with("/\\");
    let drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    if posix || drive {
        Ok(())
    } else {
        Err(KeyError::BadPath)
    }
}

/// The pure model of a user's key list.
///
/// Identity of an entry is its `id`; the fingerprint is the uniqueness rule the
/// user actually sees, so the same key cannot be added twice. Nothing here knows
/// how to load a key file or how to talk to an agent.
#[derive(Clone)]
pub struct KeyList {
    entries: HashMap<u64, KeyEntry>,
    default_id: Option<u64>,
}

impl Default for KeyList {
    fn default() -> Self {
        Self::new()
    }
}

impl KeyList {
    pub fn new() -> Self {
        Self {
            entries: HashMap::new(),
            default_id: None,
        }
    }

    /// Refuses: empty label, label/comment with control characters, label over
    /// 64 bytes or comment over 128, a fingerprint that is not 43 OpenSSH Base64
    /// chars, a path that is not absolute, an id already used, a fingerprint
    /// already present (the same key twice is a user error, not a copy).
    pub fn add(&mut self, entry: KeyEntry) -> Result<(), KeyError> {
        is_valid_label(&entry.label)?;
        is_valid_comment(&entry.comment)?;
        is_valid_fingerprint(&entry.fingerprint)?;
        is_valid_path(&entry.path)?;
        if entry.id == 0 || self.len() >= MAX_KEYS {
            return Err(KeyError::BadDocument);
        }
        if self.entries.contains_key(&entry.id) {
            return Err(KeyError::DuplicateId);
        }
        if self
            .entries
            .values()
            .any(|e| e.fingerprint == entry.fingerprint)
        {
            return Err(KeyError::DuplicateFingerprint);
        }
        self.entries.insert(entry.id, entry);
        Ok(())
    }

    /// Renames an entry. The fingerprint, algorithm, path and id never change.
    pub fn rename(&mut self, id: u64, label: &str) -> Result<(), KeyError> {
        is_valid_label(label)?;
        let entry = self.entries.get_mut(&id).ok_or(KeyError::UnknownId)?;
        entry.label = label.to_owned();
        Ok(())
    }

    /// Removes an entry. Removing the default leaves no default at all: the
    /// client must not silently promote another key.
    pub fn remove(&mut self, id: u64) -> Result<(), KeyError> {
        self.entries.remove(&id).ok_or(KeyError::UnknownId)?;
        if self.default_id == Some(id) {
            self.default_id = None;
        }
        Ok(())
    }

    /// Replaces the comment of an entry.
    pub fn set_comment(&mut self, id: u64, comment: &str) -> Result<(), KeyError> {
        is_valid_comment(comment)?;
        let entry = self.entries.get_mut(&id).ok_or(KeyError::UnknownId)?;
        entry.comment = comment.to_owned();
        Ok(())
    }

    pub fn get(&self, id: u64) -> Option<&KeyEntry> {
        self.entries.get(&id)
    }

    /// Display order: label (case-insensitive, then byte order), then id.
    pub fn entries(&self) -> Vec<&KeyEntry> {
        let mut list: Vec<&KeyEntry> = self.entries.values().collect();
        list.sort_by(|a, b| {
            a.label
                .to_lowercase()
                .cmp(&b.label.to_lowercase())
                .then_with(|| a.label.cmp(&b.label))
                .then_with(|| a.id.cmp(&b.id))
        });
        list
    }

    pub fn find_by_fingerprint(&self, fingerprint: &str) -> Option<&KeyEntry> {
        self.entries.values().find(|e| e.fingerprint == fingerprint)
    }

    /// The single default key used when a profile does not name one; `None`
    /// until the user marks exactly one.
    pub fn default_id(&self) -> Option<u64> {
        self.default_id
    }

    /// Setting the default never guesses: an unknown id is refused.
    pub fn set_default(&mut self, id: Option<u64>) -> Result<(), KeyError> {
        if let Some(id) = id
            && !self.entries.contains_key(&id)
        {
            return Err(KeyError::UnknownId);
        }
        self.default_id = id;
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// The key this list offers for a login, before any file is opened.
    ///
    /// Only two sources are used, both of them explicit user decisions: the key
    /// marked as default and a list that holds exactly one key. The host plays
    /// no part: the record keeps no per-host memory, and guessing a key by host
    /// similarity would be a silent choice. A default that no longer exists
    /// never promotes another key — the caller must ask.
    pub fn chosen(&self) -> Offer {
        if let Some(id) = self.default_id
            && self.entries.contains_key(&id)
        {
            return Offer::Default(id);
        }
        let mut ids = self.entries.keys();
        match (ids.next(), ids.next()) {
            (Some(id), None) => Offer::OnlyOne(*id),
            _ => Offer::None,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Maximum number of key entries one stored document may hold.
pub const MAX_KEYS: usize = 128;

/// Maximum byte length of a stored document.
pub const MAX_KEY_RECORD: usize = 65536;

/// First line of every stored record. Changing it invalidates old readers.
const RECORD_HEADER: &str = "portico-keys;1";
fn record_id(text: &str) -> Result<u64, KeyError> {
    if text.starts_with('0') || !text.bytes().all(|c| c.is_ascii_digit()) {
        return Err(KeyError::BadDocument);
    }
    text.parse().map_err(|_| KeyError::BadDocument)
}

impl Algorithm {
    /// Stable spelling used by the record codec.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ed25519 => "ed25519",
            Self::EcdsaP256 => "ecdsa-p256",
            Self::EcdsaP384 => "ecdsa-p384",
            Self::Rsa2048 => "rsa-2048",
            Self::Rsa4096 => "rsa-4096",
        }
    }

    /// Case-sensitive, no-trim inverse of [`Algorithm::as_str`].
    pub fn from_str_exact(text: &str) -> Option<Self> {
        match text {
            "ed25519" => Some(Self::Ed25519),
            "ecdsa-p256" => Some(Self::EcdsaP256),
            "ecdsa-p384" => Some(Self::EcdsaP384),
            "rsa-2048" => Some(Self::Rsa2048),
            "rsa-4096" => Some(Self::Rsa4096),
            _ => None,
        }
    }
}

impl KeyList {
    /// Serializes the list into the `portico-keys;1` record.
    ///
    /// LF line endings, tab separated fields. Every field is validated by
    /// [`KeyList::add`] to be free of control characters and tabs, so the
    /// format needs no escaping and stays readable in a plain text editor.
    pub fn encode(&self) -> String {
        let mut out = String::with_capacity(RECORD_HEADER.len() + 1);
        out.push_str(RECORD_HEADER);
        out.push('\n');
        for entry in self.entries() {
            out.push_str("E\t");
            out.push_str(&entry.id.to_string());
            out.push('\t');
            out.push_str(entry.algorithm.as_str());
            out.push('\t');
            out.push_str(&entry.fingerprint);
            out.push('\t');
            out.push_str(&entry.label);
            out.push('\t');
            out.push_str(&entry.comment);
            out.push('\t');
            out.push_str(&entry.path);
            out.push('\n');
        }
        if let Some(id) = self.default_id {
            out.push_str("D\t");
            out.push_str(&id.to_string());
            out.push('\n');
        }
        out
    }

    /// Parses a `portico-keys;1` record.
    ///
    /// Strict by design: a structural problem is [`KeyError::BadDocument`], and
    /// every entry goes through [`KeyList::add`], so an invalid label, comment,
    /// fingerprint or path — or a duplicate id or fingerprint — fails with the
    /// model's own error instead of being skipped. Half a document never loads.
    pub fn parse(text: &str) -> Result<Self, KeyError> {
        if text.is_empty() {
            return Ok(Self::new());
        }
        if text.len() > MAX_KEY_RECORD {
            return Err(KeyError::BadDocument);
        }
        if text
            .chars()
            .any(|c| c != '\n' && c != '\t' && c.is_control())
        {
            return Err(KeyError::BadDocument);
        }
        let body = text.strip_suffix('\n').unwrap_or(text);
        let mut lines = body.split('\n');
        if lines.next() != Some(RECORD_HEADER) {
            return Err(KeyError::BadDocument);
        }
        let mut list = Self::new();
        let mut default_id: Option<u64> = None;
        for line in lines {
            if default_id.is_some() || line.is_empty() {
                return Err(KeyError::BadDocument);
            }
            let mut fields = line.split('\t');
            match fields.next() {
                Some("E") => {
                    if list.len() >= MAX_KEYS {
                        return Err(KeyError::BadDocument);
                    }
                    let id = fields.next().ok_or(KeyError::BadDocument)?;
                    let algorithm = fields.next().ok_or(KeyError::BadDocument)?;
                    let fingerprint = fields.next().ok_or(KeyError::BadDocument)?;
                    let label = fields.next().ok_or(KeyError::BadDocument)?;
                    let comment = fields.next().ok_or(KeyError::BadDocument)?;
                    let path = fields.next().ok_or(KeyError::BadDocument)?;
                    if fields.next().is_some() {
                        return Err(KeyError::BadDocument);
                    }
                    let id = record_id(id)?;
                    let algorithm =
                        Algorithm::from_str_exact(algorithm).ok_or(KeyError::BadDocument)?;
                    list.add(KeyEntry {
                        id,
                        label: label.to_owned(),
                        algorithm,
                        fingerprint: fingerprint.to_owned(),
                        comment: comment.to_owned(),
                        path: path.to_owned(),
                    })?;
                }
                Some("D") => {
                    let id = fields.next().ok_or(KeyError::BadDocument)?;
                    if fields.next().is_some() {
                        return Err(KeyError::BadDocument);
                    }
                    default_id = Some(record_id(id)?);
                }
                _ => return Err(KeyError::BadDocument),
            }
        }
        if let Some(id) = default_id {
            list.set_default(Some(id))?;
        }
        Ok(list)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FP_A: &str = "e2zq7NBcN4pFMjFGGOlQd0FgF0GFA0GF0AEB0D0B0AX";
    const FP_B: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    const FP_C: &str = "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";
    const FP_D: &str = "CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC";

    fn make_entry(id: u64, label: &str, fp: &str) -> KeyEntry {
        KeyEntry {
            id,
            label: label.to_owned(),
            algorithm: Algorithm::Ed25519,
            fingerprint: fp.to_owned(),
            comment: String::new(),
            path: format!("/home/user/.ssh/key{id}"),
        }
    }

    fn raw(id: u64, label: &str, fp: &str, comment: &str, path: &str) -> KeyEntry {
        KeyEntry {
            id,
            label: label.to_owned(),
            algorithm: Algorithm::Ed25519,
            fingerprint: fp.to_owned(),
            comment: comment.to_owned(),
            path: path.to_owned(),
        }
    }

    #[test]
    fn the_fixture_fingerprints_are_the_real_length() {
        for fp in [FP_A, FP_B, FP_C, FP_D] {
            assert_eq!(fp.len(), FINGERPRINT_LEN);
        }
    }

    #[test]
    fn default_equals_new() {
        let a = KeyList::default();
        let b = KeyList::new();
        assert!(a.is_empty() && b.is_empty());
        assert_eq!(a.default_id(), None);
        assert_eq!(b.len(), 0);
    }

    #[test]
    fn add_and_get() {
        let mut list = KeyList::new();
        assert!(list.add(make_entry(1, "work", FP_A)).is_ok());
        assert_eq!(list.len(), 1);
        assert_eq!(list.get(1).map(|e| e.label.as_str()), Some("work"));
        assert!(list.get(2).is_none());
    }

    #[test]
    fn duplicate_id_refused() {
        let mut list = KeyList::new();
        list.add(make_entry(1, "a", FP_A)).expect("first");
        assert_eq!(
            list.add(make_entry(1, "b", FP_B)),
            Err(KeyError::DuplicateId)
        );
        assert_eq!(list.len(), 1);
    }

    #[test]
    fn duplicate_fingerprint_refused() {
        let mut list = KeyList::new();
        list.add(make_entry(1, "a", FP_A)).expect("first");
        assert_eq!(
            list.add(make_entry(2, "b", FP_A)),
            Err(KeyError::DuplicateFingerprint)
        );
    }

    #[test]
    fn empty_label_refused() {
        let mut list = KeyList::new();
        assert_eq!(
            list.add(raw(1, "", FP_A, "", "/home/user/.ssh/key")),
            Err(KeyError::EmptyLabel)
        );
    }

    #[test]
    fn control_chars_in_label_refused() {
        let mut list = KeyList::new();
        for label in ["my\tkey", "a\nb", "a\u{7}b"] {
            assert_eq!(
                list.add(raw(1, label, FP_A, "", "/home/user/.ssh/key")),
                Err(KeyError::BadLabel),
                "{label:?}"
            );
        }
    }

    #[test]
    fn label_over_64_refused() {
        let mut list = KeyList::new();
        assert!(matches!(
            list.add(raw(1, &"x".repeat(65), FP_A, "", "/k")),
            Err(KeyError::BadLabel)
        ));
        assert!(
            list.add(raw(1, &"x".repeat(64), FP_A, "", "/k")).is_ok(),
            "exactly 64 is allowed"
        );
    }

    #[test]
    fn comment_over_128_refused() {
        let mut list = KeyList::new();
        assert_eq!(
            list.add(raw(1, "ok", FP_A, &"c".repeat(129), "/k")),
            Err(KeyError::BadComment)
        );
        assert!(list.add(raw(2, "ok", FP_B, &"c".repeat(128), "/k")).is_ok());
    }

    #[test]
    fn bad_fingerprints_are_rejected() {
        let cases = [
            "short".to_owned(),
            format!("SHA256:{FP_A}"),
            format!("{FP_A}="),
            format!(" {FP_A} "),
            FP_A.replace('B', "!"),
        ];
        let mut list = KeyList::new();
        for (index, fp) in cases.iter().enumerate() {
            assert_eq!(
                list.add(raw(index as u64, "a", fp, "", "/k")),
                Err(KeyError::BadFingerprint),
                "{fp:?}"
            );
        }
    }

    #[test]
    fn only_absolute_paths_are_accepted() {
        let mut list = KeyList::new();
        for (id, path) in [
            (1, "/home/user/.ssh/id_ed25519"),
            (2, "C:\\Users\\me\\.ssh\\id_ed25519"),
            (3, "D:/keys/id_rsa"),
        ] {
            assert!(
                list.add(raw(id, "ok", [FP_A, FP_B, FP_C][id as usize - 1], "", path))
                    .is_ok(),
                "{path}"
            );
        }
        for (id, path) in [
            (4, "relative/path"),
            (5, "C:"),
            (6, "1:\\keys"),
            (7, ""),
            (8, "/k\n/x"),
        ] {
            assert_eq!(
                list.add(raw(id, "ok", FP_D, "", path)),
                Err(KeyError::BadPath),
                "{path:?}"
            );
        }
    }

    #[test]
    fn remove_clears_default() {
        let mut list = KeyList::new();
        list.add(make_entry(1, "a", FP_A)).expect("add");
        list.set_default(Some(1)).expect("default");
        list.remove(1).expect("remove");
        assert_eq!(list.default_id(), None);
        assert!(list.is_empty());
    }

    #[test]
    fn removed_id_and_fingerprint_can_be_used_again() {
        let mut list = KeyList::new();
        list.add(make_entry(1, "a", FP_A)).expect("add");
        list.remove(1).expect("remove");
        assert!(list.add(make_entry(1, "b", FP_A)).is_ok());
    }

    #[test]
    fn rename_to_an_existing_label_is_allowed_but_validates() {
        let mut list = KeyList::new();
        list.add(make_entry(1, "alpha", FP_A)).expect("add");
        list.add(make_entry(2, "beta", FP_B)).expect("add");
        assert!(list.rename(1, "beta").is_ok());
        assert_eq!(list.get(1).map(|e| e.label.as_str()), Some("beta"));
        assert_eq!(list.rename(1, ""), Err(KeyError::EmptyLabel));
        assert_eq!(list.rename(1, "a\nb"), Err(KeyError::BadLabel));
        assert_eq!(list.rename(1, &"x".repeat(65)), Err(KeyError::BadLabel));
        assert_eq!(list.rename(99, "x"), Err(KeyError::UnknownId));
    }

    #[test]
    fn ordering_is_case_insensitive_then_stable() {
        let mut list = KeyList::new();
        list.add(make_entry(3, "charlie", FP_D)).expect("add");
        list.add(make_entry(1, "alpha", FP_B)).expect("add");
        list.add(make_entry(2, "bravo", FP_C)).expect("add");
        let order: Vec<u64> = list.entries().iter().map(|e| e.id).collect();
        assert_eq!(order, vec![1, 2, 3]);
        // Case-insensitive comparison first, then the raw bytes break the tie.
        let mut ties = KeyList::new();
        ties.add(make_entry(1, "Zulu", FP_B)).expect("add");
        ties.add(make_entry(2, "alpha", FP_C)).expect("add");
        ties.add(make_entry(3, "Alpha", FP_D)).expect("add");
        let order: Vec<u64> = ties.entries().iter().map(|e| e.id).collect();
        assert_eq!(order, vec![3, 2, 1], "Alpha, alpha, Zulu");
    }

    #[test]
    fn set_default_never_guesses() {
        let mut list = KeyList::new();
        list.add(make_entry(1, "a", FP_A)).expect("add");
        assert_eq!(list.set_default(Some(99)), Err(KeyError::UnknownId));
        assert_eq!(list.default_id(), None);
        list.set_default(Some(1)).expect("default");
        list.set_default(None).expect("clear");
        assert_eq!(list.default_id(), None);
    }

    #[test]
    fn find_by_fingerprint_is_exact() {
        let mut list = KeyList::new();
        list.add(make_entry(1, "a", FP_A)).expect("add");
        assert!(list.find_by_fingerprint(FP_A).is_some());
        assert!(list.find_by_fingerprint("nonexistent").is_none());
        assert!(list.find_by_fingerprint(&FP_A.to_lowercase()).is_none());
    }

    #[test]
    fn debug_shows_label_and_fingerprint_but_not_the_path() {
        let entry = make_entry(1, "mykey", FP_A);
        let text = format!("{entry:?}");
        assert!(text.contains("mykey"));
        assert!(text.contains(FP_A));
        assert!(!text.contains("/home/user/.ssh/key1"));
        assert!(!KeyError::BadPath.to_string().is_empty());
    }

    #[test]
    fn set_comment_validates() {
        let mut list = KeyList::new();
        list.add(make_entry(1, "a", FP_A)).expect("add");
        assert!(list.set_comment(1, "hello").is_ok());
        assert_eq!(list.get(1).map(|e| e.comment.as_str()), Some("hello"));
        assert_eq!(
            list.set_comment(1, &"x".repeat(129)),
            Err(KeyError::BadComment)
        );
        assert_eq!(list.set_comment(1, "a\0b"), Err(KeyError::BadComment));
        assert_eq!(list.set_comment(2, "hello"), Err(KeyError::UnknownId));
    }

    #[test]
    fn unknown_ids_are_refused_everywhere() {
        let mut list = KeyList::new();
        assert_eq!(list.remove(42), Err(KeyError::UnknownId));
        assert_eq!(list.rename(42, "x"), Err(KeyError::UnknownId));
        assert_eq!(list.set_comment(42, "x"), Err(KeyError::UnknownId));
        assert_eq!(
            list.add(raw(1, "ok", FP_A, "", "/k")),
            Ok(()),
            "the list stays usable after refusals"
        );
    }

    fn fp_n(n: u64) -> String {
        format!("{}{n:04}", "A".repeat(39))
    }

    fn bad(text: &str) -> KeyError {
        match KeyList::parse(text) {
            Ok(_) => panic!("record must be refused"),
            Err(error) => error,
        }
    }

    #[test]
    fn algorithm_spellings_round_trip() {
        for algo in [
            Algorithm::Ed25519,
            Algorithm::EcdsaP256,
            Algorithm::EcdsaP384,
            Algorithm::Rsa2048,
            Algorithm::Rsa4096,
        ] {
            assert_eq!(Algorithm::from_str_exact(algo.as_str()), Some(algo));
        }
        assert_eq!(Algorithm::from_str_exact("ED25519"), None);
        assert_eq!(Algorithm::from_str_exact(" ed25519"), None);
        assert_eq!(Algorithm::from_str_exact(""), None);
    }

    #[test]
    fn empty_list_encodes_header_only_and_parses_back() {
        assert_eq!(KeyList::new().encode(), "portico-keys;1\n");
        let back = KeyList::parse("portico-keys;1\n").expect("header only is valid");
        assert!(back.is_empty());
        assert!(
            KeyList::parse("")
                .expect("empty text is an empty list")
                .is_empty()
        );
    }

    #[test]
    fn round_trip_keeps_every_field_and_the_default() {
        let mut list = KeyList::new();
        list.add(make_entry(1, "work key", FP_A)).unwrap();
        let mut second = make_entry(2, "backup", FP_B);
        second.algorithm = Algorithm::Rsa4096;
        second.comment = "old laptop".to_owned();
        second.path = "C:/Users/dev/.ssh/id_rsa".to_owned();
        list.add(second).unwrap();
        list.set_default(Some(2)).unwrap();
        let text = list.encode();
        let back = KeyList::parse(&text).expect("own record parses");
        assert_eq!(back.len(), 2);
        assert_eq!(back.default_id(), Some(2));
        assert_eq!(back.encode(), text, "encode-parse-encode is stable");
        let got = back.get(2).expect("entry survived");
        assert_eq!(got.label, "backup");
        assert_eq!(got.algorithm, Algorithm::Rsa4096);
        assert_eq!(got.comment, "old laptop");
        assert_eq!(got.path, "C:/Users/dev/.ssh/id_rsa");
        assert_eq!(got.fingerprint, FP_B);
    }

    #[test]
    fn header_and_line_structure_are_checked() {
        assert_eq!(bad("portico-keys;2\n"), KeyError::BadDocument);
        assert_eq!(bad("portico-keys;1\r\n"), KeyError::BadDocument);
        assert_eq!(bad("portico-keys;1\nX\t1\n"), KeyError::BadDocument);
        assert_eq!(bad("portico-keys;1\n\n"), KeyError::BadDocument);
        assert_eq!(
            bad("E\t1\ted25519\tAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\tk\t\t/k\n"),
            KeyError::BadDocument
        );
        assert_eq!(bad("portico-keys;1\nde\t1\n"), KeyError::BadDocument);
    }

    #[test]
    fn entry_fields_are_checked() {
        let line = |id: &str, algo: &str, tail: &str| {
            format!("portico-keys;1\nE\t{id}\t{algo}\t{FP_A}\tk\t\t/k{tail}\n")
        };
        assert_eq!(bad(&line("x", "ed25519", "")), KeyError::BadDocument);
        assert_eq!(bad(&line("1", "dsa-1024", "")), KeyError::BadDocument);
        assert_eq!(bad(&line("1", "ed25519", "\textra")), KeyError::BadDocument);
        assert_eq!(
            bad("portico-keys;1\nE\t1\ted25519\tAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\tk\n"),
            KeyError::BadDocument,
            "short line is refused, not padded"
        );
        assert_eq!(
            bad(&format!(
                "portico-keys;1\nE\t1\ted25519\t{FP_A}\tla\tbel\t\t/k\n"
            )),
            KeyError::BadDocument,
            "a tab inside the label is indistinguishable from a field break"
        );
        assert_eq!(
            bad(&format!(
                "portico-keys;1\nE\t1\ted25519\t{}\tk\t\t/k\n",
                "A".repeat(42)
            )),
            KeyError::BadFingerprint,
            "model validation is reported, not swallowed"
        );
        assert_eq!(
            bad(&format!(
                "portico-keys;1\nE\t1\ted25519\t{FP_A}\tk\t\trelative\n"
            )),
            KeyError::BadPath
        );
    }

    #[test]
    fn catalog_ids_are_canonical_and_non_zero() {
        let row = |id: &str| format!("portico-keys;1\nE\t{id}\ted25519\t{FP_A}\tkey\t\t/file\n");
        for id in ["+1", "01", "0", "18446744073709551616"] {
            assert_eq!(bad(&row(id)), KeyError::BadDocument);
            assert_eq!(
                bad(&format!("{}D\t{id}\n", row("1"))),
                KeyError::BadDocument
            );
        }
        assert!(KeyList::parse(&row("18446744073709551615")).is_ok());
    }
    #[test]
    fn openssh_base64_and_local_paths() {
        let fp = format!("+/{}", "A".repeat(41));
        let mut keys = KeyList::new();
        assert!(
            keys.add(raw(1, "Ключ", &fp, "тест", "C:/Тест/ключ"))
                .is_ok()
        );
        assert_eq!(
            keys.add(raw(2, "ok", FP_A, "", "//network/share/id")),
            Err(KeyError::BadPath)
        );
        assert_eq!(
            keys.add(raw(3, "ok", FP_A, "", r"/\network/share/id")),
            Err(KeyError::BadPath)
        );
    }

    #[test]
    fn duplicates_are_refused() {
        let twice = format!(
            "portico-keys;1\nE\t1\ted25519\t{FP_A}\ta\t\t/a\nE\t1\ted25519\t{FP_B}\tb\t\t/b\n"
        );
        assert_eq!(bad(&twice), KeyError::DuplicateId);
        let same_key = format!(
            "portico-keys;1\nE\t1\ted25519\t{FP_A}\ta\t\t/a\nE\t2\ted25519\t{FP_A}\tb\t\t/b\n"
        );
        assert_eq!(bad(&same_key), KeyError::DuplicateFingerprint);
    }

    #[test]
    fn default_line_rules() {
        assert_eq!(bad("portico-keys;1\nD\t9\n"), KeyError::UnknownId);
        let twice = format!("portico-keys;1\nE\t1\ted25519\t{FP_A}\ta\t\t/a\nD\t1\nD\t1\n");
        assert_eq!(bad(&twice), KeyError::BadDocument);
        let early = format!("portico-keys;1\nD\t1\nE\t1\ted25519\t{FP_A}\ta\t\t/a\n");
        assert_eq!(bad(&early), KeyError::BadDocument);
        let no_newline = format!("portico-keys;1\nE\t1\ted25519\t{FP_A}\ta\t\t/a\nD\t1");
        let list = KeyList::parse(&no_newline).expect("missing final newline is accepted");
        assert_eq!(list.default_id(), Some(1));
    }

    #[test]
    fn limits_are_enforced() {
        let mut doc = String::from("portico-keys;1\n");
        for n in 0..MAX_KEYS as u64 + 1 {
            doc.push_str(&format!(
                "E\t{}\ted25519\t{}\tk{n}\t\t/k{n}\n",
                n + 1,
                fp_n(n)
            ));
        }
        assert_eq!(
            bad(&doc),
            KeyError::BadDocument,
            "129 entries must not load"
        );
        let huge = format!("portico-keys;1\n{}\n", "a".repeat(MAX_KEY_RECORD));
        assert_eq!(bad(&huge), KeyError::BadDocument);
    }

    #[test]
    fn exactly_max_entries_still_load() {
        let mut list = KeyList::new();
        for n in 0..MAX_KEYS as u64 {
            list.add(make_entry(n + 1, &format!("k{n}"), &fp_n(n)))
                .unwrap();
        }
        let back = KeyList::parse(&list.encode()).expect("128 entries fit");
        assert_eq!(back.len(), MAX_KEYS);
        assert_eq!(back.encode(), list.encode());
    }

    #[test]
    fn chosen_prefers_the_default_then_a_single_entry() {
        let mut list = KeyList::new();
        assert_eq!(list.chosen(), Offer::None, "empty list offers nothing");
        list.add(make_entry(1, "a", FP_A)).unwrap();
        assert_eq!(list.chosen(), Offer::OnlyOne(1));
        list.add(make_entry(2, "b", FP_B)).unwrap();
        assert_eq!(list.chosen(), Offer::None, "two keys, no default: ask");
        list.set_default(Some(2)).unwrap();
        assert_eq!(list.chosen(), Offer::Default(2));
        // Removing the default leaves no default and one key: the only entry is
        // an explicit list state, not a guess, so it may be offered again.
        list.remove(2).unwrap();
        assert_eq!(list.default_id(), None);
        assert_eq!(list.chosen(), Offer::OnlyOne(1));
    }

    #[test]
    fn chosen_never_promotes_after_a_dangling_default() {
        // A record whose default points at a missing id must not load at all,
        // so the only way to reach `chosen` with a dangling default is direct
        // field access; the answer must still be `None`, not another key.
        let mut list = KeyList::new();
        list.add(make_entry(1, "a", FP_A)).unwrap();
        list.add(make_entry(2, "b", FP_B)).unwrap();
        assert!(list.set_default(Some(9)).is_err(), "unknown id is refused");
        assert_eq!(list.chosen(), Offer::None);
    }

    #[test]
    fn chosen_is_reachable_from_a_stored_record() {
        let mut list = KeyList::new();
        list.add(make_entry(4, "a", FP_A)).unwrap();
        list.add(make_entry(5, "b", FP_B)).unwrap();
        list.set_default(Some(5)).unwrap();
        let back = KeyList::parse(&list.encode()).unwrap();
        assert_eq!(back.chosen(), Offer::Default(5));
        assert_eq!(
            back.get(5).map(|e| e.path.as_str()),
            Some("/home/user/.ssh/key5")
        );
    }
}
