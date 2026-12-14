//! Pure POSIX permission parsing and display. The dialog that collects a mode
//! and the transport that applies it both use these functions, so a value the
//! dialog accepted is judged by exactly the same rule that reaches the server.

/// Bits that say what an entry is (`S_IFMT`).
pub const KIND: u32 = 0o170000;
pub const FILE: u32 = 0o100000;
pub const DIRECTORY: u32 = 0o040000;
/// The only bits a permission dialog may set.
pub const PERMISSIONS: u32 = 0o777;

/// Three octal digits, or four with a leading zero. A sign, a space, a
/// symbolic form, a non-ASCII digit or five digits yields `None`: trimming the
/// input into something the person did not type would hide the mistake.
pub fn parse(input: &str) -> Option<u32> {
    let octal = match input.as_bytes() {
        [a, b, c] => [*a, *b, *c],
        [b'0', a, b, c] => [*a, *b, *c],
        _ => return None,
    };
    let mut value = 0u32;
    for digit in octal {
        if !(b'0'..=b'7').contains(&digit) {
            return None;
        }
        value = value * 8 + u32::from(digit - b'0');
    }
    Some(value)
}

/// `-rwxr-xr-x` for a dialog label. The leading character is `d` for a
/// directory, `-` for a regular file and `?` for anything else, so a row whose
/// type the client does not model never looks like a plain file.
pub fn symbolic(mode: u32) -> String {
    let leading = match mode & KIND {
        FILE => '-',
        DIRECTORY => 'd',
        _ => '?',
    };
    let mut text = String::with_capacity(10);
    text.push(leading);
    for shift in [6, 3, 0] {
        let bits = (mode >> shift) & 0o7;
        text.push(if bits & 0o4 != 0 { 'r' } else { '-' });
        text.push(if bits & 0o2 != 0 { 'w' } else { '-' });
        text.push(if bits & 0o1 != 0 { 'x' } else { '-' });
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_accepts_every_permission_and_both_spellings() {
        for mode in 0..=PERMISSIONS {
            assert_eq!(parse(&format!("{mode:03o}")), Some(mode));
            assert_eq!(parse(&format!("0{mode:03o}")), Some(mode));
        }
        assert_eq!(parse("000"), Some(0));
        assert_eq!(parse("0000"), Some(0));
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
        ] {
            assert_eq!(parse(input), None, "{input:?}");
        }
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
}
