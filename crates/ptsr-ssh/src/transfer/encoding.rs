//! Byte <-> text re-encoding for editable remote files.
//!
//! Pure functions: no I/O, no async, no network. The transfer layer decodes the
//! bytes that arrived over SFTP so the editor can show a non-UTF-8 file and then
//! writes the same bytes back.
//!
//! Policy: valid UTF-8 (a leading BOM stays an ordinary first character) is kept
//! as UTF-8; anything else is read as windows-1251, one byte per character.
//! `Encoding::encode` is the exact inverse of `decode` for every byte sequence
//! and returns `None` only for text that cp1251 cannot spell.

/// Text encoding a remote file was read with, and that a save may target.
///
/// Public because the editor shows it and lets the user pick the encoding the
/// next save writes: a document opened as windows-1251 can be saved as UTF-8 and
/// the other way round, byte for byte, with no silent replacement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    /// The bytes were valid UTF-8.
    Utf8,
    /// The bytes were not valid UTF-8 and were read as windows-1251.
    Cp1251,
}

/// A decoded file body together with the encoding it was decoded as.
pub(crate) struct Decoded {
    /// File body as text. A UTF-8 BOM, if present, is the first character.
    pub text: String,
    /// Encoding `text` was produced with; used to write the bytes back.
    pub encoding: Encoding,
}

/// windows-1251 code points for bytes `0x80..=0xFF`, 16 rows of 8 values.
/// The one byte windows-1251 leaves undefined (`0x98`) maps to `U+0098` so that
/// decoding and re-encoding stay exact; control characters are rejected later
/// by the editor's own text check, not here.
const CP1251_HIGH: [u16; 128] = [
    0x0402, 0x0403, 0x201A, 0x0453, 0x201E, 0x2026, 0x2020, 0x2021, 0x20AC, 0x2030, 0x0409, 0x2039,
    0x040A, 0x040C, 0x040B, 0x040F, 0x0452, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014,
    0x0098, 0x2122, 0x0459, 0x203A, 0x045A, 0x045C, 0x045B, 0x045F, 0x00A0, 0x040E, 0x045E, 0x0408,
    0x00A4, 0x0490, 0x00A6, 0x00A7, 0x0401, 0x00A9, 0x0404, 0x00AB, 0x00AC, 0x00AD, 0x00AE, 0x0407,
    0x00B0, 0x00B1, 0x0406, 0x0456, 0x0491, 0x00B5, 0x00B6, 0x00B7, 0x0451, 0x2116, 0x0454, 0x00BB,
    0x0458, 0x0405, 0x0455, 0x0457, 0x0410, 0x0411, 0x0412, 0x0413, 0x0414, 0x0415, 0x0416, 0x0417,
    0x0418, 0x0419, 0x041A, 0x041B, 0x041C, 0x041D, 0x041E, 0x041F, 0x0420, 0x0421, 0x0422, 0x0423,
    0x0424, 0x0425, 0x0426, 0x0427, 0x0428, 0x0429, 0x042A, 0x042B, 0x042C, 0x042D, 0x042E, 0x042F,
    0x0430, 0x0431, 0x0432, 0x0433, 0x0434, 0x0435, 0x0436, 0x0437, 0x0438, 0x0439, 0x043A, 0x043B,
    0x043C, 0x043D, 0x043E, 0x043F, 0x0440, 0x0441, 0x0442, 0x0443, 0x0444, 0x0445, 0x0446, 0x0447,
    0x0448, 0x0449, 0x044A, 0x044B, 0x044C, 0x044D, 0x044E, 0x044F,
];

/// Largest code point that has a windows-1251 byte (`U+2122`).
const CP1251_REVERSE_LEN: usize = 0x2123;

/// Reverse index built from [`CP1251_HIGH`]: `CP1251_REVERSE[cp]` is the byte
/// plus one, or `0` when `cp` has no windows-1251 byte. The `+ 1` keeps `0` free
/// as the "absent" marker so no byte value has to be reserved.
const fn build_cp1251_reverse() -> [u16; CP1251_REVERSE_LEN] {
    let mut table = [0u16; CP1251_REVERSE_LEN];
    let mut i = 0usize;
    while i < 0x80 {
        table[i] = i as u16 + 1;
        i += 1;
    }
    let mut j = 0usize;
    while j < 128 {
        table[CP1251_HIGH[j] as usize] = j as u16 + 0x81;
        j += 1;
    }
    table
}

/// See [`build_cp1251_reverse`].
static CP1251_REVERSE: [u16; CP1251_REVERSE_LEN] = build_cp1251_reverse();

/// Decodes `raw` bytes: valid UTF-8 as-is, everything else as windows-1251.
pub(crate) fn decode(raw: &[u8]) -> Decoded {
    match std::str::from_utf8(raw) {
        Ok(text) => Decoded {
            text: text.to_owned(),
            encoding: Encoding::Utf8,
        },
        Err(_) => {
            let text = raw
                .iter()
                .map(|&b| {
                    let code = if b < 0x80 {
                        u32::from(b)
                    } else {
                        u32::from(CP1251_HIGH[usize::from(b - 0x80)])
                    };
                    char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER)
                })
                .collect();
            Decoded {
                text,
                encoding: Encoding::Cp1251,
            }
        }
    }
}

impl Encoding {
    /// Bytes to write back, or `None` when `text` cannot be represented exactly.
    pub(crate) fn encode(self, text: &str) -> Option<Vec<u8>> {
        match self {
            Self::Utf8 => Some(text.as_bytes().to_vec()),
            Self::Cp1251 => text
                .chars()
                .map(|c| {
                    let cp = c as usize;
                    CP1251_REVERSE
                        .get(cp)
                        .copied()
                        .filter(|slot| *slot != 0)
                        .map(|slot| (slot - 1) as u8)
                })
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(raw: &[u8]) {
        let d = decode(raw);
        assert_eq!(d.encoding.encode(&d.text), Some(raw.to_vec()));
    }

    #[test]
    fn ascii_is_utf8() {
        let d = decode(b"abc\r\n");
        assert_eq!(d.encoding, Encoding::Utf8);
        assert_eq!(d.text, "abc\r\n");
    }

    #[test]
    fn utf8_bom_stays_a_character() {
        let raw = b"\xef\xbb\xbfx=1\n";
        let d = decode(raw);
        assert_eq!(d.encoding, Encoding::Utf8);
        assert_eq!(d.text, "\u{feff}x=1\n");
        roundtrip(raw);
    }

    #[test]
    fn cp1251_privet() {
        let raw = [0xCF, 0xF0, 0xE8, 0xE2, 0xE5, 0xF2];
        let d = decode(&raw);
        assert_eq!(d.encoding, Encoding::Cp1251);
        assert_eq!(d.text, "Привет");
        assert_eq!(d.encoding.encode(&d.text), Some(raw.to_vec()));
    }

    #[test]
    fn every_single_byte_roundtrips() {
        for b in 0u16..=255 {
            roundtrip(&[b as u8]);
        }
    }

    #[test]
    fn mixed_buffer_roundtrips() {
        let raw: Vec<u8> = (0u16..=255).map(|b| b as u8).collect();
        roundtrip(&raw);
    }

    #[test]
    fn unrepresentable_characters_are_rejected() {
        assert_eq!(Encoding::Cp1251.encode("Ω"), None);
        assert_eq!(Encoding::Cp1251.encode("🙂"), None);
        assert_eq!(Encoding::Cp1251.encode("\u{feff}"), None);
        assert_eq!(
            Encoding::Cp1251.encode("Привет"),
            Some(vec![0xCF, 0xF0, 0xE8, 0xE2, 0xE5, 0xF2])
        );
    }

    #[test]
    fn empty_input() {
        let d = decode(b"");
        assert_eq!(d.encoding, Encoding::Utf8);
        assert!(d.text.is_empty());
        assert_eq!(d.encoding.encode(&d.text), Some(Vec::new()));
    }

    #[test]
    fn broken_utf8_falls_back_to_cp1251() {
        let d = decode(&[0xC3, 0x28]);
        assert_eq!(d.encoding, Encoding::Cp1251);
        assert_eq!(d.text, "Г(");
        roundtrip(&[0xC3, 0x28]);
    }

    /// Pins the table itself: separate byte values, the accents windows-1251 puts
    /// in 0x80..=0xBF, and the one undefined byte with its documented mapping.
    #[test]
    fn known_cp1251_mappings() {
        assert_eq!(decode(&[0xC0]).text, "А");
        assert_eq!(decode(&[0xFF]).text, "я");
        assert_eq!(decode(&[0xB9]).text, "№");
        assert_eq!(decode(&[0x88]).text, "€");
        assert_eq!(decode(&[0x98]).text, "\u{98}");
        assert_eq!(Encoding::Cp1251.encode("№"), Some(vec![0xB9]));
        assert_eq!(Encoding::Cp1251.encode("\u{98}"), Some(vec![0x98]));
    }
}
