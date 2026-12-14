//! Safe POSIX mode changes: parse what a person typed, keep the entry's type,
//! and confirm what the server actually applied before the pane is told the
//! mode changed. An octal string is never a full mode, so anything beyond the
//! nine permission bits is refused instead of being quietly discarded.

use crate::{Error, Result};

pub use portico_model::mode::{DIRECTORY, FILE, KIND, PERMISSIONS};

/// Three octal digits, or four with a leading zero. A sign, a space, a
/// symbolic form, a non-ASCII digit or five digits is refused: trimming input
/// into something the person did not type hides the mistake. The rule itself
/// lives in `portico_model::mode`, so the dialog and the transport accept
/// exactly the same strings.
pub fn parse(input: &str) -> Result<u32> {
    portico_model::mode::parse(input).ok_or(Error::InvalidMode)
}

/// The attribute value to send for an entry whose current mode is `old`.
///
/// The type is preserved because SFTP v3 carries one combined value: sending
/// `0o644` alone is a request to change the entry's kind as well. Anything we
/// cannot describe exactly — a link, a device, an unknown high bit, an existing
/// setuid/setgid/sticky bit — is refused instead of rewritten.
pub fn replace(old: u32, requested: u32) -> Result<u32> {
    if requested > PERMISSIONS {
        return Err(Error::InvalidMode);
    }
    let kind = old & KIND;
    if !matches!(kind, FILE | DIRECTORY) {
        return Err(Error::EntryChanged);
    }
    // Every bit that is neither the kind nor a permission bit is unknown to
    // this dialog: a setuid/setgid/sticky bit or a bit only the server models.
    // Masking it away would erase it and then report a change that is not what
    // the entry now has.
    if old & !(KIND | PERMISSIONS) != 0 {
        return Err(Error::InvalidMode);
    }
    Ok(kind | requested)
}

/// What the server left behind after the request, or an error when it did not
/// do what was asked. A server that answers `OK` while keeping the old mode, or
/// that changes the type, must not be reported as a successful change.
pub fn confirm(before: u32, after: u32, requested: u32) -> Result<u32> {
    if after & KIND != before & KIND || after & PERMISSIONS != requested {
        return Err(Error::ModeUnconfirmed);
    }
    Ok(after)
}

/// `-rwxr-xr-x` for a dialog label. The leading character is `d` for a
/// directory, `-` for a regular file and `?` for anything else, so a row whose
/// type the client does not model never looks like a plain file.
pub fn symbolic(mode: u32) -> String {
    portico_model::mode::symbolic(mode)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// setuid, setgid and sticky live in the same nibble as the permissions and
    /// are refused rather than silently cleared or carried over.
    const SPECIAL: u32 = 0o7000;

    fn refused<T: std::fmt::Debug>(result: Result<T>) -> bool {
        matches!(result, Err(Error::InvalidMode))
    }

    #[test]
    fn parse_refuses_anything_that_is_not_three_octal_digits() {
        for input in [
            "",
            " ",
            "755 ",
            " 755",
            "+755",
            "-755",
            "0755\n",
            "01777",
            "00000",
            "7555",
            "77",
            "8",
            "888",
            "７５５",
            "u+rwx",
            "rwxr-xr-x",
            "0x1ff",
            "1e3",
            "0755,",
            "７",
        ] {
            assert!(refused(parse(input)), "{input:?}");
        }
    }

    #[test]
    fn parse_accepts_every_permission_and_both_spellings() {
        for mode in 0..=PERMISSIONS {
            assert_eq!(parse(&format!("{mode:03o}")).unwrap(), mode);
            assert_eq!(parse(&format!("0{mode:03o}")).unwrap(), mode);
        }
        assert_eq!(parse("000").unwrap(), 0);
        assert_eq!(parse("0000").unwrap(), 0);
    }

    #[test]
    fn replace_keeps_the_type_and_exactly_the_requested_bits() {
        for kind in [FILE, DIRECTORY] {
            for mode in 0..=PERMISSIONS {
                assert_eq!(replace(kind | 0o644, mode).unwrap(), kind | mode);
            }
        }
    }

    #[test]
    fn replace_refuses_unknown_mode_bits_instead_of_dropping_them() {
        // A server can report bits this client does not model. Writing the mode
        // back would erase them without saying so.
        assert!(refused(replace(FILE | 0o644 | (1 << 24), 0o600)));
        assert!(refused(replace(FILE | 0o644 | (1 << 20), 0o600)));
    }

    #[test]
    fn replace_refuses_special_bits_and_other_entry_types() {
        // Not a regular file or directory: the row's type changed.
        for old in [
            0o120777, 0o140600, 0o020666, 0o060644, 0o010600, 0o170000, 0,
        ] {
            assert!(
                matches!(replace(old, 0o600), Err(Error::EntryChanged)),
                "{old:o}"
            );
        }
        // setuid, setgid and sticky: present on the server, not handled here.
        for old in [FILE | 0o4644, FILE | 0o2644, FILE | 0o1644, FILE | 0o7644] {
            assert!(refused(replace(old, 0o600)), "{old:o}");
        }
        assert!(refused(replace(FILE | 0o644, SPECIAL | 0o600)));
        assert!(refused(replace(FILE | 0o644, 0o1000 | 0o600)));
    }

    #[test]
    fn symbolic_names_every_bit_and_the_kind() {
        assert_eq!(symbolic(FILE | 0o755), "-rwxr-xr-x");
        assert_eq!(symbolic(DIRECTORY | 0o700), "drwx------");
        assert_eq!(symbolic(FILE), "----------");
        assert_eq!(symbolic(FILE | 0o644), "-rw-r--r--");
        assert_eq!(symbolic(0o120777), "?rwxrwxrwx");
        assert_eq!(symbolic(0), "?---------");
    }

    #[test]
    fn confirm_accepts_only_the_requested_permissions() {
        assert_eq!(
            confirm(FILE | 0o644, FILE | 0o600, 0o600).unwrap(),
            FILE | 0o600
        );
        // Server answered OK but kept the old mode.
        assert!(matches!(
            confirm(FILE | 0o644, FILE | 0o644, 0o600),
            Err(Error::ModeUnconfirmed)
        ));
        // Server changed the kind, or added bits nobody asked for.
        assert!(matches!(
            confirm(FILE | 0o644, DIRECTORY | 0o600, 0o600),
            Err(Error::ModeUnconfirmed)
        ));
        assert!(matches!(
            confirm(FILE | 0o644, FILE | 0o6644, 0o600),
            Err(Error::ModeUnconfirmed)
        ));
        assert!(matches!(
            confirm(FILE | 0o644, FILE | 0o640, 0o600),
            Err(Error::ModeUnconfirmed)
        ));
    }
}
