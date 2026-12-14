//! The `DROPFILES` block behind a Windows file drag.
//!
//! Pulling a remote file out with the mouse needs a shell data object whose
//! `CF_HDROP` payload is exactly this structure: a 20-byte header followed by a
//! UTF-16 list of absolute paths. Nothing here touches the shell, the disk or
//! the network — the bytes are the whole contract, so they can be built and
//! checked without a drag, a window or a clipboard.
//!
//! The header is `pFiles` (offset of the name list, a `u32`), `pt` (two `i32`
//! drop coordinates), `fNC` (whether the drop was on the non-client area) and
//! `fWide`. We always write `pt = 0,0`, `fNC = 0` and `fWide = 1`, and always
//! place the list directly after the header, so `pFiles` is 20.
//!
//! The ANSI form (`fWide = 0`) is refused on both sides rather than guessed:
//! the bytes carry no code page, and a name decoded with the wrong one is a
//! different file. A peer that sends it is told so.

/// Byte length of the `DROPFILES` header before the name list.
pub const HEADER: usize = 20;

/// Upper bound on one drop. Explorer cannot select this many files in one
/// gesture, and a refused oversized list keeps a corrupt payload from
/// reserving memory on the UI thread.
pub const MAX_ITEMS: usize = 32_000;

/// Why a `DROPFILES` block could not be built or read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropError {
    /// No names at all. An empty drop is not a drop.
    Empty,
    /// A name is empty or contains U+0000, which would end it early.
    BadName,
    /// More names than [`MAX_ITEMS`].
    TooMany,
    /// Fewer bytes than the header.
    Short,
    /// `pFiles` points outside the block or into the header.
    Offset,
    /// The list is not two-byte aligned, or the final NUL is missing.
    Unterminated,
    /// `fWide` is not 1: the ANSI variant cannot be decoded reliably.
    Ansi,
}

impl std::fmt::Display for DropError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = match self {
            Self::Empty => "в перетаскивании нет файлов",
            Self::BadName => "имя файла пустое или содержит нулевой символ",
            Self::TooMany => "слишком много файлов за один раз",
            Self::Short => "блок перетаскивания короче заголовка",
            Self::Offset => "смещение списка имён вне блока",
            Self::Unterminated => "список имён не завершён",
            Self::Ansi => "ANSI-вариант списка имён не поддерживается",
        };
        f.write_str(text)
    }
}

/// Whether a path can be put on the wire as drag payload: non-empty and free of
/// U+0000. The shell wants absolute paths; that is the caller's rule, not this
/// module's, because a unit test has no business inventing a drive letter.
pub fn name_ok(path: &str) -> bool {
    !path.is_empty() && !path.contains('\0')
}

/// Build the block for a set of paths, in the order given.
pub fn encode(paths: &[String]) -> Result<Vec<u8>, DropError> {
    if paths.is_empty() {
        return Err(DropError::Empty);
    }
    if paths.len() > MAX_ITEMS {
        return Err(DropError::TooMany);
    }
    if !paths.iter().all(|p| name_ok(p)) {
        return Err(DropError::BadName);
    }
    let mut out = Vec::with_capacity(HEADER + 2 * paths.iter().map(|p| p.len() + 1).sum::<usize>());
    out.extend_from_slice(&(HEADER as u32).to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&1i32.to_le_bytes());
    for path in paths {
        for unit in path.encode_utf16() {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        out.extend_from_slice(&0u16.to_le_bytes());
    }
    out.extend_from_slice(&0u16.to_le_bytes());
    Ok(out)
}

/// Read a block back. Every length and every code unit is checked, so a
/// truncated or hostile block gives an error and never a panic.
pub fn parse(bytes: &[u8]) -> Result<Vec<String>, DropError> {
    if bytes.len() < HEADER {
        return Err(DropError::Short);
    }
    let start = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    if start < HEADER || start > bytes.len() {
        return Err(DropError::Offset);
    }
    let wide = i32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    if wide != 1 {
        return Err(DropError::Ansi);
    }
    let area = &bytes[start..];
    if !area.len().is_multiple_of(2) {
        return Err(DropError::Unterminated);
    }
    let (chunks, _) = area.as_chunks::<2>();
    let units: Vec<u16> = chunks.iter().map(|c| u16::from_le_bytes(*c)).collect();
    // The list ends with one extra zero unit after the last name's own NUL, so
    // the final unit must be zero and the one before it must also be zero. A
    // block with no names at all is a single zero unit — refused as an empty
    // drop, not parsed as one nameless file.
    let Some(&last) = units.last() else {
        return Err(DropError::Unterminated);
    };
    if last != 0 {
        return Err(DropError::Unterminated);
    }
    let body = &units[..units.len() - 1];
    if body.is_empty() {
        return Err(DropError::Empty);
    }
    if body[body.len() - 1] != 0 {
        return Err(DropError::Unterminated);
    }
    let mut names = Vec::new();
    let mut current: Vec<u16> = Vec::new();
    // Each name ends with its own NUL; the body still holds those terminators,
    // so an empty `current` is only reachable between two NULs, which is a gap.
    for &unit in body {
        if unit == 0 {
            if current.is_empty() {
                return Err(DropError::BadName);
            }
            match String::from_utf16(&current) {
                Ok(name) => names.push(name),
                Err(_) => return Err(DropError::BadName),
            }
            if names.len() > MAX_ITEMS {
                return Err(DropError::TooMany);
            }
            current.clear();
        } else {
            current.push(unit);
        }
    }
    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The header of one freshly built block, byte by byte.
    fn header() -> Vec<u8> {
        let mut h = Vec::new();
        h.extend_from_slice(&20u32.to_le_bytes());
        h.extend_from_slice(&[0u8; 12]);
        h.extend_from_slice(&1i32.to_le_bytes());
        h
    }

    /// The UTF-16LE bytes of one name plus its terminator.
    fn name(text: &str) -> Vec<u8> {
        let mut out = Vec::new();
        for unit in text.encode_utf16() {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn one_name_has_the_documented_header_and_length() {
        let block = encode(&["a.txt".to_owned()]).expect("one name");
        let mut want = header();
        want.extend_from_slice(&name("a.txt"));
        want.extend_from_slice(&0u16.to_le_bytes());
        assert_eq!(block, want);
        assert_eq!(block.len(), HEADER + 6 * 2 + 2, "5 units, two NULs");
        assert_eq!(&block[..4], &[20, 0, 0, 0], "pFiles points past the header");
        assert_eq!(&block[16..20], &[1, 0, 0, 0], "fWide says UTF-16");
    }

    #[test]
    fn a_cyrillic_name_keeps_its_code_units_and_order() {
        let first = "Отчёт 2026.txt".to_owned();
        let second = "проект.pdf".to_owned();
        let block = encode(&[first.clone(), second.clone()]).expect("two names");
        let mut want = header();
        want.extend_from_slice(&name(&first));
        want.extend_from_slice(&name(&second));
        want.extend_from_slice(&0u16.to_le_bytes());
        assert_eq!(block, want);
        assert_eq!(parse(&block).expect("parse"), vec![first, second]);
    }

    #[test]
    fn a_block_survives_a_roundtrip_unchanged() {
        let names = vec!["C:/a.txt".to_owned(), "D:/папка/б.bin".to_owned()];
        let block = encode(&names).expect("encode");
        assert_eq!(parse(&block).expect("parse"), names);
    }

    #[test]
    fn every_truncated_prefix_is_an_error_and_never_a_panic() {
        let block = encode(&["C:/a.txt".to_owned(), "C:/b.txt".to_owned()]).expect("encode");
        for cut in 0..block.len() {
            assert!(
                parse(&block[..cut]).is_err(),
                "prefix of {cut} bytes was accepted"
            );
        }
    }

    #[test]
    fn a_header_only_block_is_refused() {
        let mut block = header();
        block.extend_from_slice(&[0, 0]);
        assert_eq!(parse(&block), Err(DropError::Empty));
        assert_eq!(parse(&header()), Err(DropError::Unterminated));
        assert_eq!(parse(&[0u8; 19]), Err(DropError::Short));
    }

    #[test]
    fn an_offset_outside_the_block_is_refused() {
        let mut low = header();
        low[..4].copy_from_slice(&8u32.to_le_bytes());
        low.extend_from_slice(&[0, 0]);
        assert_eq!(parse(&low), Err(DropError::Offset));
        let mut high = header();
        high[..4].copy_from_slice(&4096u32.to_le_bytes());
        high.extend_from_slice(&[0, 0]);
        assert_eq!(parse(&high), Err(DropError::Offset));
    }

    #[test]
    fn the_ansi_variant_is_refused_rather_than_guessed() {
        let mut block = header();
        block[16..20].copy_from_slice(&0i32.to_le_bytes());
        block.extend_from_slice(&name("a.txt"));
        block.extend_from_slice(&0u16.to_le_bytes());
        assert_eq!(parse(&block), Err(DropError::Ansi));
    }

    #[test]
    fn a_missing_final_nul_or_odd_length_is_refused() {
        let mut short = header();
        short.extend_from_slice(&name("a.txt"));
        assert_eq!(parse(&short), Err(DropError::Unterminated));
        let mut odd = encode(&["a.txt".to_owned()]).expect("encode");
        odd.push(0);
        assert_eq!(parse(&odd), Err(DropError::Unterminated));
    }

    #[test]
    fn trailing_bytes_after_the_last_nul_are_refused() {
        let mut block = encode(&["a.txt".to_owned()]).expect("encode");
        block.extend_from_slice(&[7, 0]);
        assert_eq!(parse(&block), Err(DropError::Unterminated));
    }

    #[test]
    fn an_empty_name_or_an_unpaired_surrogate_is_refused() {
        let mut gap = header();
        gap.extend_from_slice(&0u16.to_le_bytes());
        gap.extend_from_slice(&name("a.txt"));
        gap.extend_from_slice(&0u16.to_le_bytes());
        assert_eq!(parse(&gap), Err(DropError::BadName));

        let mut lone = header();
        lone.extend_from_slice(&0xD800u16.to_le_bytes());
        lone.extend_from_slice(&[0, 0, 0, 0]);
        assert_eq!(parse(&lone), Err(DropError::BadName));
    }

    #[test]
    fn encoding_refuses_an_empty_drop_a_zero_byte_name_and_too_many_names() {
        assert_eq!(encode(&[]), Err(DropError::Empty));
        assert_eq!(encode(&["".to_owned()]), Err(DropError::BadName));
        assert_eq!(encode(&["C:/a\0b.txt".to_owned()]), Err(DropError::BadName));
        let many: Vec<String> = (0..=MAX_ITEMS).map(|i| format!("C:/f{i}")).collect();
        assert_eq!(encode(&many), Err(DropError::TooMany));
    }

    #[test]
    fn the_cap_is_the_same_on_both_sides() {
        let many: Vec<String> = (0..MAX_ITEMS).map(|i| format!("C:/f{i}")).collect();
        let block = encode(&many).expect("the cap itself is allowed");
        assert_eq!(parse(&block).expect("parse").len(), MAX_ITEMS);
        let mut over = many;
        over.push("C:/extra".to_owned());
        assert_eq!(encode(&over), Err(DropError::TooMany));
    }
}
