//! Saved SSH key list shown in the key manager dialog (plan item 6.2).
//!
//! The store keeps one printable record; this module owns its interpretation:
//! a record that parses becomes an editable list, a record that does not parse
//! stays read-only, so a foreign or hand-edited file is never overwritten by a
//! click in the interface. Nothing here reads a key file, starts an agent or
//! touches the network: private key material never enters this crate.
use portico_model::keys::{KeyEntry, KeyList};

/// The saved keys plus their readability state.
///
/// `KeyList` deliberately has no `Debug`, so the manual implementation below
/// prints only counts: a log line must not become a copy of the key list.
#[derive(Clone)]
pub(crate) struct SavedKeys {
    list: KeyList,
    /// `false` when the stored text exists but is not a valid key list.
    readable: bool,
    /// Set once the store has delivered its record; until then nothing may be
    /// saved, because a write would replace a list this process never read.
    loaded: bool,
}

impl Default for SavedKeys {
    fn default() -> Self {
        Self {
            list: KeyList::new(),
            readable: true,
            loaded: false,
        }
    }
}

impl std::fmt::Debug for SavedKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SavedKeys")
            .field("entries", &self.list.len())
            .field("readable", &self.readable)
            .field("loaded", &self.loaded)
            .finish()
    }
}

/// What the key manager may change in the saved list. Nothing here connects:
/// a key is described, never used.
#[derive(Debug, Clone)]
pub(crate) enum KeyEdit {
    Add(KeyEntry),
    /// Label and comment in one step, so a refused comment cannot leave a
    /// half-renamed list behind.
    Update {
        id: u64,
        label: String,
        comment: String,
    },
    Remove(u64),
    SetDefault(Option<u64>),
}

impl SavedKeys {
    /// `None` means the store found a record it could not read; `Some("")` means
    /// there is no record yet. A record that does not parse is read-only.
    pub fn load(text: Option<&str>) -> Self {
        let (list, readable) = match text {
            None => (KeyList::new(), false),
            Some("") => (KeyList::new(), true),
            Some(text) => match KeyList::parse(text) {
                Ok(list) => (list, true),
                Err(_) => (KeyList::new(), false),
            },
        };
        Self {
            list,
            readable,
            loaded: true,
        }
    }

    /// `true` once the stored record has been delivered by the backend.
    pub fn loaded(&self) -> bool {
        self.loaded
    }

    pub fn readable(&self) -> bool {
        self.readable
    }

    pub fn list(&self) -> &KeyList {
        &self.list
    }

    /// Text to persist, or `None` while the stored record is unreadable.
    pub fn text(&self) -> Option<String> {
        (self.loaded && self.readable).then(|| self.list.encode())
    }

    /// Applies one edit; a refused edit leaves the list untouched and returns
    /// the model's own message, never a silent replacement.
    pub fn apply(&mut self, edit: KeyEdit) -> Result<(), String> {
        if !self.loaded || !self.readable {
            return Err("Сохранённый список ключей не читается: правки запрещены".into());
        }
        match edit {
            KeyEdit::Add(entry) => self.list.add(entry).map_err(|e| e.to_string()),
            KeyEdit::Update { id, label, comment } => {
                let mut next = self.list.clone();
                next.rename(id, &label).map_err(|e| e.to_string())?;
                next.set_comment(id, &comment).map_err(|e| e.to_string())?;
                self.list = next;
                Ok(())
            }
            KeyEdit::Remove(id) => self.list.remove(id).map_err(|e| e.to_string()),
            KeyEdit::SetDefault(id) => self.list.set_default(id).map_err(|e| e.to_string()),
        }
    }

    /// Advance the maximum when possible; a record ending at u64::MAX
    /// must not make all subsequent additions collide with that entry.
    pub fn next_id(&self) -> u64 {
        let max = self.list.entries().iter().map(|e| e.id).max().unwrap_or(0);
        max.checked_add(1).unwrap_or_else(|| {
            (1..=self.list.len() as u64 + 1)
                .find(|&id| self.list.get(id).is_none())
                .unwrap_or(1)
        })
    }
}

/// Short form of a fingerprint for a narrow column.
///
/// Characters are counted, not bytes, so a multi-byte string is never cut in
/// half. A value that already fits — or a width too small to shorten usefully —
/// is returned unchanged; anything longer keeps roughly two thirds of its start,
/// one ellipsis and the rest of its end, and never exceeds `width` characters.
pub fn short_fingerprint(fp: &str, width: usize) -> String {
    let chars: Vec<char> = fp.chars().collect();
    if chars.len() <= width || width < 12 {
        return fp.to_owned();
    }
    let head = (width - 1) * 2 / 3;
    let tail = (width - 1) - head;
    let mut out: String = chars[..head].iter().collect();
    out.push('…');
    out.extend(chars[chars.len() - tail..].iter());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use portico_model::keys::{Algorithm, KeyError};

    const FP_A: &str = "e2zq7NBcN4pFMjFGGOlQd0FgF0GFA0GF0AEB0D0B0AX";
    const FP_B: &str = "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";

    fn entry(id: u64, label: &str, fingerprint: &str) -> KeyEntry {
        KeyEntry {
            id,
            label: label.to_owned(),
            algorithm: Algorithm::Ed25519,
            fingerprint: fingerprint.to_owned(),
            comment: String::new(),
            path: format!("/home/user/.ssh/key{id}"),
        }
    }

    #[test]
    fn empty_text_is_readable_and_empty() {
        let keys = SavedKeys::load(Some(""));
        assert!(keys.loaded());
        assert!(keys.readable());
        assert!(keys.list().is_empty());
        assert_eq!(keys.text().as_deref(), Some("portico-keys;1\n"));
    }

    #[test]
    fn default_state_is_not_loaded() {
        let keys = SavedKeys::default();
        assert!(!keys.loaded());
        assert!(
            keys.text().is_none(),
            "never write a list before its first read"
        );
    }

    #[test]
    fn foreign_text_is_read_only_and_never_rewritten() {
        let keys = SavedKeys::load(Some("this is not a key list\n"));
        assert!(keys.loaded());
        assert!(!keys.readable());
        assert!(keys.list().is_empty());
        assert!(keys.text().is_none(), "no record may be produced");
        let mut keys = keys;
        assert!(keys.apply(KeyEdit::Add(entry(1, "k", FP_A))).is_err());
        assert!(keys.text().is_none());
    }

    #[test]
    fn a_valid_record_loads_with_its_default() {
        let doc = format!("portico-keys;1\nE\t7\ted25519\t{FP_A}\twork\t\t/home/u/.ssh/id\nD\t7\n");
        let keys = SavedKeys::load(Some(&doc));
        assert!(keys.readable());
        assert_eq!(keys.list().len(), 1);
        assert_eq!(keys.list().default_id(), Some(7));
        assert_eq!(keys.text().as_deref(), Some(doc.as_str()));
    }

    #[test]
    fn every_edit_round_trips_through_the_record() {
        let mut keys = SavedKeys::load(Some(""));
        keys.apply(KeyEdit::Add(entry(1, "work", FP_A))).unwrap();
        keys.apply(KeyEdit::Add(entry(2, "backup", FP_B))).unwrap();
        keys.apply(KeyEdit::Update {
            id: 1,
            label: "office".into(),
            comment: "yubikey".into(),
        })
        .unwrap();
        keys.apply(KeyEdit::SetDefault(Some(2))).unwrap();
        let text = keys.text().unwrap();
        let back = SavedKeys::load(Some(&text));
        assert!(back.readable());
        assert_eq!(back.list().default_id(), Some(2));
        let got = back.list().get(1).expect("entry survived");
        assert_eq!(got.label, "office");
        assert_eq!(got.comment, "yubikey");
    }

    #[test]
    fn duplicate_fingerprint_is_refused_and_changes_nothing() {
        let mut keys = SavedKeys::load(Some(""));
        keys.apply(KeyEdit::Add(entry(1, "one", FP_A))).unwrap();
        let before = keys.text().unwrap();
        let err = keys.apply(KeyEdit::Add(entry(2, "two", FP_A))).unwrap_err();
        assert!(err.contains("already"), "model message is passed through");
        assert_eq!(keys.text().unwrap(), before);
    }

    #[test]
    fn empty_rename_keeps_the_old_label() {
        let mut keys = SavedKeys::load(Some(""));
        keys.apply(KeyEdit::Add(entry(1, "keep", FP_A))).unwrap();
        assert!(
            keys.apply(KeyEdit::Update {
                id: 1,
                comment: String::new(),
                label: String::new()
            })
            .is_err()
        );
        assert_eq!(keys.list().get(1).unwrap().label, "keep");
    }

    #[test]
    fn removing_the_default_leaves_no_default() {
        let mut keys = SavedKeys::load(Some(""));
        keys.apply(KeyEdit::Add(entry(3, "only", FP_A))).unwrap();
        keys.apply(KeyEdit::SetDefault(Some(3))).unwrap();
        keys.apply(KeyEdit::Remove(3)).unwrap();
        assert_eq!(keys.list().default_id(), None);
        assert!(keys.list().is_empty());
    }

    #[test]
    fn default_of_unknown_id_is_refused() {
        let mut keys = SavedKeys::load(Some(""));
        keys.apply(KeyEdit::Add(entry(1, "k", FP_A))).unwrap();
        assert!(keys.apply(KeyEdit::SetDefault(Some(9))).is_err());
        assert_eq!(keys.list().default_id(), None);
    }

    #[test]
    fn model_errors_are_reported_not_swallowed() {
        let mut keys = SavedKeys::load(Some(""));
        keys.apply(KeyEdit::Add(entry(1, "k", FP_A))).unwrap();
        let err = keys
            .apply(KeyEdit::Update {
                id: 1,
                label: "k".into(),
                comment: "a".repeat(129),
            })
            .unwrap_err();
        assert!(!err.is_empty());
        let err = keys.apply(KeyEdit::Remove(1)).map(|_| ());
        assert_eq!(err, Ok(()));
        let again = keys.apply(KeyEdit::Remove(1));
        assert_eq!(
            again,
            Err(KeyError::UnknownId.to_string()),
            "removing twice reports the model's refusal"
        );
    }

    #[test]
    fn an_update_with_a_bad_comment_changes_nothing() {
        let mut keys = SavedKeys::load(Some(""));
        keys.apply(KeyEdit::Add(entry(1, "keep", FP_A))).unwrap();
        let before = keys.text().unwrap();
        let err = keys
            .apply(KeyEdit::Update {
                id: 1,
                label: "renamed".into(),
                comment: "a".repeat(129),
            })
            .unwrap_err();
        assert!(!err.is_empty());
        assert_eq!(keys.text().unwrap(), before, "neither field was written");
        assert_eq!(keys.list().get(1).unwrap().label, "keep");
        keys.apply(KeyEdit::Update {
            id: 1,
            label: "renamed".into(),
            comment: "yubikey".into(),
        })
        .unwrap();
        let entry = keys.list().get(1).unwrap();
        assert_eq!(entry.label, "renamed");
        assert_eq!(entry.comment, "yubikey");
    }

    #[test]
    fn a_record_the_store_could_not_read_is_never_rewritten() {
        // The store reports `None` for a foreign, oversized or non-UTF-8 file:
        // that must not look like "no keys yet", or a click would replace it.
        let mut keys = SavedKeys::load(None);
        assert!(keys.loaded());
        assert!(!keys.readable());
        assert!(keys.text().is_none());
        assert!(keys.apply(KeyEdit::Add(entry(1, "k", FP_A))).is_err());
        assert!(keys.text().is_none());
    }

    #[test]
    fn a_new_id_is_one_past_the_highest_stored_one() {
        let mut keys = SavedKeys::load(Some(""));
        assert_eq!(keys.next_id(), 1, "an empty list starts at one");
        keys.apply(KeyEdit::Add(entry(4, "a", FP_A))).unwrap();
        keys.apply(KeyEdit::Add(entry(9, "b", FP_B))).unwrap();
        assert_eq!(keys.next_id(), 10, "the highest id wins, not the count");
        keys.apply(KeyEdit::Remove(9)).unwrap();
        assert_eq!(keys.next_id(), 5);
    }

    #[test]
    fn saturated_id_still_chooses_an_unused_entry() {
        let mut keys = SavedKeys::load(Some(""));
        keys.apply(KeyEdit::Add(entry(u64::MAX, "high", FP_A)))
            .unwrap();
        keys.apply(KeyEdit::Add(entry(1, "lowest", FP_B))).unwrap();
        assert_eq!(keys.next_id(), 2);
    }

    #[test]
    fn a_fingerprint_that_fits_is_left_alone() {
        assert_eq!(short_fingerprint("", 16), "");
        assert_eq!(short_fingerprint("ABCD1234", 16), "ABCD1234");
        let exact = "A".repeat(16);
        assert_eq!(short_fingerprint(&exact, 16), exact);
    }

    #[test]
    fn a_long_fingerprint_keeps_its_start_and_end() {
        let fp = "abcdefghijklmnopqrstuvwxyz0123456789ABCDEFG";
        let short = short_fingerprint(fp, 16);
        assert_eq!(short.chars().count(), 16);
        assert_eq!(short.matches('…').count(), 1);
        assert!(short.starts_with("abcdefghij"), "start survives: {short}");
        assert!(short.ends_with("CDEFG"), "end survives: {short}");
        assert_ne!(short, fp);
    }

    #[test]
    fn a_width_too_small_to_shorten_changes_nothing() {
        let fp = "abcdefghijklmnopqrstuvwxyz";
        assert_eq!(short_fingerprint(fp, 11), fp);
    }

    #[test]
    fn shortening_never_splits_a_multi_byte_character() {
        let fp: String = "ключ".repeat(10);
        let short = short_fingerprint(&fp, 14);
        assert_eq!(short.chars().count(), 14);
        assert_eq!(short.matches('…').count(), 1);
        let head: String = short.chars().take(8).collect();
        let tail: String = short.chars().skip(9).collect();
        assert!(fp.starts_with(&head), "head is a real prefix: {head}");
        assert!(fp.ends_with(&tail), "tail is a real suffix: {tail}");
        assert!(!short.contains('\u{FFFD}'), "no replacement characters");
    }
}
