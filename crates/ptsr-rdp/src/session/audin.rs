//! MS-RDPEAI over AUDIO_INPUT. Single-use, bounded, no device access.
use ironrdp_core::{Encode, EncodeResult, WriteCursor};
use ironrdp_dvc::{DvcClientProcessor, DvcEncode, DvcMessage, DvcProcessor};
use ironrdp_pdu::PduResult;

const VERSION: u8 = 1;
const FORMATS: u8 = 2;
const OPEN: u8 = 3;
const OPEN_REPLY: u8 = 4;
const INCOMING: u8 = 5;
const DATA: u8 = 6;
const CHANGE: u8 = 7;
// WAVEFORMATEX, mono PCM S16LE, 16 kHz, no codec extension.
const MONO: [u8; 18] = [1, 0, 1, 0, 128, 62, 0, 0, 0, 125, 0, 0, 2, 0, 16, 0, 0, 0];
const MAX_FRAMES: usize = 1024;

pub enum SourceState {
    Ready,
    Empty,
    End,
}

/// One nonblocking poll per desktop tick at most. Fill the entire slice with
/// 16 kHz mono samples and return Ready, or Empty to retry, End to release.
/// The caller supplies the source; the transport never opens a device.
pub trait PcmSource: Send + Sync {
    fn poll(&mut self, mono: &mut [i16]) -> SourceState;
}

struct Packet(Vec<u8>);
impl Encode for Packet {
    fn encode(&self, dst: &mut WriteCursor<'_>) -> EncodeResult<()> {
        self.0.encode(dst)
    }
    fn size(&self) -> usize {
        self.0.len()
    }
    fn name(&self) -> &'static str {
        "AUDIN"
    }
}
impl DvcEncode for Packet {}
fn packet(bytes: Vec<u8>) -> DvcMessage {
    Box::new(Packet(bytes))
}
fn word(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}
fn offers_mono(body: &[u8]) -> bool {
    if body.len() < 8 {
        return false;
    }
    let mut list = &body[8..];
    let mut found = false;
    for _ in 0..word(body) {
        if list.len() < 18 {
            return false;
        }
        found |= list[..18] == MONO;
        let extra = u16::from_le_bytes([list[16], list[17]]);
        let Some(rest) = list.get(18 + usize::from(extra)..) else {
            return false;
        };
        list = rest;
    }
    found && list.is_empty()
}
#[derive(Clone, Copy)]
enum Phase {
    Version,
    Formats,
    Open,
    Streaming(usize),
    Closed,
}
pub(super) struct Audin {
    phase: Phase,
    source: Option<Box<dyn PcmSource>>,
}
impl Audin {
    pub(super) fn new(source: Box<dyn PcmSource>) -> Self {
        Self {
            phase: Phase::Version,
            source: Some(source),
        }
    }
    fn stop(&mut self) {
        self.phase = Phase::Closed;
        self.source = None;
    }
    fn receive(&mut self, p: &[u8]) -> Vec<DvcMessage> {
        match (self.phase, p) {
            (Phase::Version, [VERSION, 1 | 2, 0, 0, 0]) => {
                self.phase = Phase::Formats;
                vec![packet(p.to_vec())]
            }
            (Phase::Formats, [FORMATS, body @ ..]) if offers_mono(body) => {
                self.phase = Phase::Open;
                let mut reply = vec![FORMATS, 1, 0, 0, 0, 27, 0, 0, 0];
                reply.extend(MONO);
                vec![packet(vec![INCOMING]), packet(reply)]
            }
            (Phase::Open, [OPEN, body @ ..]) => {
                // Only one format in our reply, so the sole valid index is zero.
                if body.len() == 26 && word(&body[4..]) == 0 && body[8..] == MONO {
                    let frames = word(body) as usize;
                    if (1..=MAX_FRAMES).contains(&frames) {
                        self.phase = Phase::Streaming(frames);
                        return vec![
                            packet(vec![CHANGE, 0, 0, 0, 0]),
                            packet(vec![OPEN_REPLY, 0, 0, 0, 0]),
                        ];
                    }
                }
                self.stop();
                vec![packet(vec![OPEN_REPLY, 1, 0, 0, 0])]
            }
            (Phase::Streaming(_), [CHANGE, 0, 0, 0, 0]) => vec![packet(p.to_vec())],
            _ => {
                self.stop();
                vec![]
            }
        }
    }
    pub(super) fn pull(&mut self) -> Option<Vec<DvcMessage>> {
        let Phase::Streaming(frames) = self.phase else {
            return None;
        };
        let mut buf = [0i16; MAX_FRAMES];
        let samples = &mut buf[..frames];
        match self.source.as_mut()?.poll(samples) {
            SourceState::Empty => None,
            SourceState::End => {
                self.stop();
                None
            }
            SourceState::Ready => {
                let mut data = Vec::with_capacity(1 + 2 * frames);
                data.push(DATA);
                for s in samples {
                    data.extend(s.to_le_bytes());
                }
                Some(vec![packet(vec![INCOMING]), packet(data)])
            }
        }
    }
}
ironrdp_svc::impl_as_any!(Audin);
impl DvcClientProcessor for Audin {}
impl DvcProcessor for Audin {
    fn channel_name(&self) -> &str {
        "AUDIO_INPUT"
    }
    fn start(&mut self, _: u32) -> PduResult<Vec<DvcMessage>> {
        Ok(vec![])
    }
    fn process(&mut self, _: u32, payload: &[u8]) -> PduResult<Vec<DvcMessage>> {
        Ok(self.receive(payload))
    }
    fn close(&mut self, _: u32) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    struct Count(Arc<AtomicUsize>);
    impl PcmSource for Count {
        fn poll(&mut self, samples: &mut [i16]) -> SourceState {
            assert_eq!(samples.len(), MAX_FRAMES);
            match self.0.fetch_add(1, Ordering::Relaxed) {
                0 => SourceState::Empty,
                1 => SourceState::Ready,
                _ => SourceState::End,
            }
        }
    }
    fn negotiated(n: &Arc<AtomicUsize>) -> Audin {
        let mut a = Audin::new(Box::new(Count(n.clone())));
        assert!(a.pull().is_none());
        assert_eq!(a.receive(&[VERSION, 2, 0, 0, 0]).len(), 1);
        assert!(a.pull().is_none());
        let mut f = vec![FORMATS, 1, 0, 0, 0, 0, 0, 0, 0];
        f.extend(MONO);
        assert_eq!(a.receive(&f).len(), 2);
        assert!(a.pull().is_none());
        a
    }
    fn open(frames: u32, index: u32) -> Vec<u8> {
        let mut v = vec![OPEN];
        v.extend(frames.to_le_bytes());
        v.extend(index.to_le_bytes());
        v.extend(MONO);
        v
    }
    #[test]
    fn audin_no_pulls_before_open_on_refusal_or_after_close() {
        let n = Arc::new(AtomicUsize::new(0));
        for p in [open(0, 0), open(1025, 0), open(320, 1), vec![OPEN]] {
            let mut a = negotiated(&n);
            assert_eq!(a.receive(&p).len(), 1);
            assert!(a.pull().is_none() && a.source.is_none());
        }
        let mut a = negotiated(&n);
        assert_eq!(a.receive(&open(1024, 0)).len(), 2);
        a.close(1);
        assert!(a.pull().is_none());
        assert!(a.receive(&open(1024, 0)).is_empty());
        assert!(a.source.is_none());
        assert_eq!(n.load(Ordering::Relaxed), 0);
    }
    #[test]
    fn audin_one_bounded_poll_no_backlog_and_permanent_end() {
        let n = Arc::new(AtomicUsize::new(0));
        let mut a = negotiated(&n);
        a.receive(&open(1024, 0));
        assert!(a.pull().is_none());
        assert_eq!(n.load(Ordering::Relaxed), 1);
        let pdus = a.pull().unwrap();
        assert_eq!(pdus.len(), 2);
        assert_eq!(pdus[1].size(), 2049);
        assert_eq!(n.load(Ordering::Relaxed), 2);
        assert!(a.pull().is_none() && a.source.is_none());
        assert!(a.pull().is_none());
        assert_eq!(n.load(Ordering::Relaxed), 3);
    }
}
