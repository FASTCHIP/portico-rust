//! Pinned RDP certificates as the security window shows them (plan items 7.1
//! and 8.1).
//!
//! The store owns the file; this module owns the last record it delivered and
//! whether that record can be trusted to describe the whole list. A record
//! that does not parse is kept read-only: a window that showed a partial list
//! would invite a revoke against an address the store never held.
use ptsr_model::pins::{self, Pin};

/// The pinned rows plus their readability state.
#[derive(Clone, Debug, Default)]
pub(crate) struct PinnedCerts {
    rows: Vec<Pin>,
    /// Set once the store has delivered a record.
    loaded: bool,
    /// The record exists but could not be read or did not describe every line.
    /// Revoke is refused while this is set.
    unreadable: bool,
    pub too_large: bool,
}

impl PinnedCerts {
    /// SSH fingerprints are validated base64 from Store, not RDP hex records.
    pub fn ssh(rows: Option<Vec<Pin>>) -> Self {
        Self {
            loaded: true,
            unreadable: rows.is_none(),
            rows: rows.unwrap_or_default(),
            too_large: false,
        }
    }

    pub fn oversized() -> Self {
        Self {
            loaded: true,
            unreadable: true,
            too_large: true,
            ..Self::default()
        }
    }

    /// `None` means the store found a record it could not read; `Some("")`
    /// means there are no pins yet. A record whose lines do not all parse is
    /// treated as unreadable rather than as a shorter list.
    pub fn load(text: Option<&str>) -> Self {
        let Some(text) = text else {
            return Self {
                loaded: true,
                unreadable: true,
                ..Self::default()
            };
        };
        if text.len() > pins::MAX_RECORD {
            return Self::oversized();
        }
        let rows = pins::parse(text);
        let lines = text.lines().filter(|l| !l.is_empty()).count();
        Self {
            unreadable: rows.len() != lines,
            rows,
            loaded: true,
            too_large: false,
        }
    }

    pub fn rows(&self) -> &[Pin] {
        &self.rows
    }

    pub fn loaded(&self) -> bool {
        self.loaded
    }

    pub fn unreadable(&self) -> bool {
        self.unreadable
    }

    /// Addresses that carry more than one fingerprint; the window marks them.
    pub fn conflicts(&self) -> Vec<(String, u16)> {
        pins::conflicts(&self.rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "SHA256:00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
    const B: &str = "SHA256:ffeeddccbbaa99887766554433221100ffeeddccbbaa99887766554433221100";

    #[test]
    fn an_empty_record_is_a_readable_empty_list() {
        let pins = PinnedCerts::load(Some(""));
        assert!(pins.loaded());
        assert!(!pins.unreadable());
        assert!(pins.rows().is_empty());
    }

    #[test]
    fn a_short_record_is_readable_and_a_damaged_one_is_not() {
        let pins = PinnedCerts::load(Some(&format!("a.example\t3389\t{A}\n")));
        assert!(!pins.unreadable());
        assert_eq!(pins.rows().len(), 1);
        // One line that does not parse means the list is not what the store
        // holds: revoke must stay off instead of working from a shorter list.
        let damaged = PinnedCerts::load(Some(&format!("a.example\t3389\t{A}\nb.example\t3389\n")));
        assert!(damaged.unreadable());
        assert_eq!(damaged.rows().len(), 1);
    }

    #[test]
    fn an_unreadable_store_is_not_an_empty_list() {
        let pins = PinnedCerts::load(None);
        assert!(pins.loaded());
        assert!(pins.unreadable());
        assert!(pins.rows().is_empty());
    }

    #[test]
    fn a_default_value_has_not_been_loaded_yet() {
        let pins = PinnedCerts::default();
        assert!(!pins.loaded());
        assert!(pins.rows().is_empty());
    }

    #[test]
    fn conflicts_survive_the_record_round_trip() {
        let text = format!("a\t3389\t{A}\na\t3389\t{B}\nb\t3389\t{A}\n");
        let pins = PinnedCerts::load(Some(&text));
        assert_eq!(pins.rows().len(), 3);
        assert_eq!(pins.conflicts(), vec![("a".to_owned(), 3389)]);
    }
}
