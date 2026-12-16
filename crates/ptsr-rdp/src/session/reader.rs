//! A single virtual reader, with no card. No PC/SC, device lookup or card operations.
use super::rdpdr::{STATUS_INVALID_HANDLE, STATUS_INVALID_PARAMETER, STATUS_SUCCESS};
use ptsr_model::rdp::rdpdr::{self, DeviceAnnounce};

pub(super) const DEVICE: u32 = 3;
const ESTABLISH: u32 = 0x0009_0014;
const RELEASE: u32 = 0x0009_0018;
const LIST_W: u32 = 0x0009_002c;
const SCARD_E_INVALID_HANDLE: u32 = 0x8010_0003;
const SCARD_E_INSUFFICIENT_BUFFER: u32 = 0x8010_0008;
const REFERENT: u32 = 0x0002_0000;
const COMMON: [u8; 8] = [1, 0x10, 8, 0, 0xcc, 0xcc, 0xcc, 0xcc];

/// One nonblocking in-memory label, at most 126 UTF-16 units, without NUL.
pub trait ReaderSource: Send + Sync {
    fn name(&mut self) -> &str;
}

pub(super) fn announce() -> DeviceAnnounce {
    DeviceAnnounce {
        device_type: rdpdr::DTYP_SMARTCARD,
        device_id: DEVICE,
        preferred_dos_name: *b"SCARD\0\0\0",
        device_data: Vec::new(),
    }
}

pub(super) struct Reader {
    source: Box<dyn ReaderSource>,
    confirmed: bool,
    last: u32,
    live: Option<u32>,
}

fn word(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

// MS-RDPESC: OutputBufferLength, NDR headers and a single aligned result object.
fn reply(words: &[u32], tail: &[u8]) -> Vec<u8> {
    let size = (words.len() * 4 + tail.len()).next_multiple_of(8);
    let mut out = ((16 + size) as u32).to_le_bytes().to_vec();
    out.extend(COMMON);
    out.extend((size as u32).to_le_bytes());
    out.extend(0u32.to_le_bytes());
    for w in words {
        out.extend(w.to_le_bytes());
    }
    out.extend(tail);
    out.resize(20 + size, 0);
    out
}

impl Reader {
    pub(super) fn new(source: Box<dyn ReaderSource>) -> Self {
        Self {
            source,
            confirmed: false,
            last: 0,
            live: None,
        }
    }
    pub(super) fn confirm(&mut self, accepted: bool) {
        self.confirmed = accepted;
        if !accepted {
            self.live = None;
        }
    }
    pub(super) fn service(&mut self, minor: u32, file: u32, body: &[u8]) -> (u32, Vec<u8>) {
        if !self.confirmed {
            return (STATUS_INVALID_HANDLE, vec![0; 4]);
        }
        if minor == 0
            && file == 0
            && let Some(data) = self.control(body)
        {
            return (STATUS_SUCCESS, data);
        }
        (STATUS_INVALID_PARAMETER, vec![0; 4])
    }
    fn control(&mut self, body: &[u8]) -> Option<Vec<u8>> {
        let capacity = word(body, 0)? as usize;
        let input = body.get(32..)?;
        let obj = input.get(16..)?;
        if word(body, 4)? as usize != input.len()
            || input[..8] != COMMON
            || word(input, 8)? as usize != obj.len()
            || word(input, 12)? != 0
        {
            return None;
        }
        let code = word(body, 8)?;
        if code == ESTABLISH {
            if obj.len() != 8 || word(obj, 0)? > 2 || self.live.is_some() || capacity < 40 {
                return None;
            }
            let id = self.last.checked_add(1)?;
            self.last = id;
            self.live = Some(id);
            return Some(reply(&[0, 4, REFERENT, 4, id], &[]));
        }
        // Only a four-byte context and an unfiltered wide list with a caller buffer.
        let deferred = match code {
            RELEASE if obj.len() == 16 && capacity >= 24 => 8,
            LIST_W if obj.len() == 32 && capacity >= 32 && obj[8..20] == [0; 12] => 24,
            _ => return None,
        };
        if word(obj, 0)? != 4 || word(obj, 4)? == 0 || word(obj, deferred)? != 4 {
            return None;
        }
        let valid = self.live == Some(word(obj, deferred + 4)?);
        if code == RELEASE {
            if valid {
                self.live = None;
            }
            return Some(reply(
                &[if valid { 0 } else { SCARD_E_INVALID_HANDLE }],
                &[],
            ));
        }
        if !valid {
            return Some(reply(&[SCARD_E_INVALID_HANDLE, 0, 0], &[]));
        }
        let limit = word(obj, 20)? as usize;
        let name = self.source.name();
        if name.is_empty() || name.len() > 378 || name.contains('\0') {
            return None;
        }
        let units = name.encode_utf16().count() + 2;
        if units > 128 {
            return None;
        }
        if units > limit || (32 + 2 * units).next_multiple_of(8) > capacity {
            return Some(reply(&[SCARD_E_INSUFFICIENT_BUFFER, 0, 0], &[]));
        }
        let bytes: Vec<_> = name
            .encode_utf16()
            .chain([0, 0])
            .flat_map(u16::to_le_bytes)
            .collect();
        let n = bytes.len() as u32;
        Some(reply(&[0, n, REFERENT, n], &bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Label(&'static str);
    impl ReaderSource for Label {
        fn name(&mut self) -> &str {
            self.0
        }
    }
    fn request(code: u32, words: &[u32]) -> Vec<u8> {
        let mut data = vec![0; 32];
        data[..4].copy_from_slice(&512u32.to_le_bytes());
        data[8..12].copy_from_slice(&code.to_le_bytes());
        let packet = reply(words, &[]);
        data[4..8].copy_from_slice(&packet[..4]);
        data.extend(&packet[4..]);
        data
    }
    fn list(id: u32) -> Vec<u8> {
        request(LIST_W, &[4, REFERENT, 0, 0, 0, 128, 4, id])
    }
    #[test]
    fn reader_restart_and_release_invalidate_without_reuse() {
        let mut r = Reader::new(Box::new(Label("A")));
        let start = request(ESTABLISH, &[0]);
        assert_eq!(r.service(0, 0, &start).0, STATUS_INVALID_HANDLE);
        for id in 1..=3 {
            r.confirm(true);
            assert_eq!(word(&r.service(0, 0, &start).1, 36), Some(id));
            let old = request(RELEASE, &[4, REFERENT, 4, id - 1]);
            for call in [old, list(id - 1)] {
                assert_eq!(
                    word(&r.service(0, 0, &call).1, 20),
                    Some(SCARD_E_INVALID_HANDLE)
                );
            }
            assert_eq!(&r.service(0, 0, &list(id)).1[36..42], b"A\0\0\0\0\0");
            if id == 1 {
                r.confirm(false);
            } else {
                let close = request(RELEASE, &[4, REFERENT, 4, id]);
                assert_eq!(word(&r.service(0, 0, &close).1, 20), Some(0));
                assert_eq!(
                    word(&r.service(0, 0, &close).1, 20),
                    Some(SCARD_E_INVALID_HANDLE)
                );
            }
        }
    }
    #[test]
    fn reader_rejects_bad_lengths_small_buffer_and_multiple_names() {
        let mut r = Reader::new(Box::new(Label("A")));
        r.confirm(true);
        let mut start = request(ESTABLISH, &[0]);
        start[0] = 16;
        start[1] = 0;
        assert!(r.control(&start).is_none());
        assert_eq!(r.last, 0);
        r.control(&request(ESTABLISH, &[0])).unwrap();
        let mut call = list(1);
        for i in 0..call.len() {
            assert!(r.control(&call[..i]).is_none());
        }
        call[68] = 1;
        assert_eq!(
            word(&r.control(&call).unwrap(), 20),
            Some(SCARD_E_INSUFFICIENT_BUFFER)
        );
        r.source = Box::new(Label("A\0B"));
        assert!(r.control(&list(1)).is_none());
        assert_eq!(r.live, Some(1));
    }
}
