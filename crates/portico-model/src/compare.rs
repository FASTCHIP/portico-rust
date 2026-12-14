//! Shared verdict of a local-versus-remote listing comparison (plan item 6.3,
//! comparison and conflicts).
//!
//! The algorithm itself lives in `portico-ssh` next to the listings it reads;
//! this module holds the small contract the transport sends and the window
//! draws, so the interface crate needs no transport dependency. Nothing here
//! performs I/O and nothing here decides to write: a verdict is a statement
//! about what the two listings showed, not proof about their bytes.

/// What the comparison decided for one name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Both sides agree on name, kind, size and modification time. The bytes
    /// are still unproven, so a caller must not treat this as "already copied".
    Same,
    OnlyLocal,
    OnlyRemote,
    KindDiffers,
    SizeDiffers,
    /// Size agrees but the modification times differ or one of them is unknown.
    MetaDiffers,
    /// One side did not report a size or a modification time, so equality
    /// cannot be established at all.
    Unverifiable,
    /// The two sides spell one name differently only by case, which on the
    /// destination is one file.
    CaseAlias,
}

impl Verdict {
    /// A name that exists on both sides and cannot be treated as equal. These
    /// are the rows a synchronisation must refuse instead of uploading over.
    pub fn is_conflict(self) -> bool {
        matches!(
            self,
            Self::KindDiffers | Self::SizeDiffers | Self::MetaDiffers | Self::CaseAlias
        )
    }

    /// Short fixed text for a row badge; never localized, never a file name.
    pub fn badge(self) -> &'static str {
        match self {
            Self::Same => "=",
            Self::OnlyLocal => "LOCAL",
            Self::OnlyRemote => "REMOTE",
            Self::KindDiffers => "KIND",
            Self::SizeDiffers => "SIZE",
            Self::MetaDiffers => "META",
            Self::Unverifiable => "?",
            Self::CaseAlias => "CASE",
        }
    }

    /// Display order: what the user can act on first, equal rows last.
    pub fn rank(self) -> u8 {
        match self {
            Self::OnlyLocal => 0,
            Self::SizeDiffers => 1,
            Self::KindDiffers => 2,
            Self::MetaDiffers => 3,
            Self::CaseAlias => 4,
            Self::Unverifiable => 5,
            Self::OnlyRemote => 6,
            Self::Same => 7,
        }
    }
}

/// One compared name, as the transport sends it. Sizes are kept because the
/// row shows them; `None` means the listing carried no size at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    /// The name as the local side spells it when present, otherwise remote.
    pub name: String,
    pub verdict: Verdict,
    pub local_size: Option<u64>,
    pub remote_size: Option<u64>,
}

/// Deterministic display order: verdict rank first, then the name by bytes.
/// Independent of the order the file systems returned.
pub fn order(lines: &mut [Line]) {
    lines.sort_by(|a, b| {
        a.verdict
            .rank()
            .cmp(&b.verdict.rank())
            .then_with(|| a.name.as_bytes().cmp(b.name.as_bytes()))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(name: &str, verdict: Verdict) -> Line {
        Line {
            name: name.to_owned(),
            verdict,
            local_size: None,
            remote_size: None,
        }
    }

    #[test]
    fn conflicts_are_the_verdicts_that_exist_on_both_sides_but_differ() {
        for v in [
            Verdict::KindDiffers,
            Verdict::SizeDiffers,
            Verdict::MetaDiffers,
            Verdict::CaseAlias,
        ] {
            assert!(v.is_conflict(), "{v:?}");
        }
        for v in [
            Verdict::Same,
            Verdict::OnlyLocal,
            Verdict::OnlyRemote,
            Verdict::Unverifiable,
        ] {
            assert!(!v.is_conflict(), "{v:?}");
        }
    }

    #[test]
    fn badges_are_unique_so_a_row_cannot_be_misread() {
        let all = [
            Verdict::Same,
            Verdict::OnlyLocal,
            Verdict::OnlyRemote,
            Verdict::KindDiffers,
            Verdict::SizeDiffers,
            Verdict::MetaDiffers,
            Verdict::Unverifiable,
            Verdict::CaseAlias,
        ];
        let mut seen: Vec<&str> = all.iter().map(|v| v.badge()).collect();
        seen.sort_unstable();
        let count = seen.len();
        seen.dedup();
        assert_eq!(seen.len(), count);
    }

    #[test]
    fn ordering_puts_actionable_rows_first_and_is_stable_by_name() {
        let mut lines = vec![
            line("same.txt", Verdict::Same),
            line("b.txt", Verdict::OnlyRemote),
            line("new.txt", Verdict::OnlyLocal),
            line("big.txt", Verdict::SizeDiffers),
        ];
        order(&mut lines);
        let names: Vec<&str> = lines.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["new.txt", "big.txt", "b.txt", "same.txt"]);
    }

    #[test]
    fn ordering_uses_bytes_not_locale_so_cyrillic_does_not_move() {
        let mut lines = vec![
            line("ёж.txt", Verdict::OnlyLocal),
            line("Ёлка.txt", Verdict::OnlyLocal),
        ];
        order(&mut lines);
        let names: Vec<&str> = lines.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["Ёлка.txt", "ёж.txt"]);
    }

    #[test]
    fn empty_input_stays_empty() {
        let mut lines: Vec<Line> = Vec::new();
        order(&mut lines);
        assert!(lines.is_empty());
    }
}
