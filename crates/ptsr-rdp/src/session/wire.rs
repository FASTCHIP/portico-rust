use std::io::{self, Read, Write};
use std::time::{Duration, Instant};

use ironrdp_connector::MonotonicInstant;
use ironrdp_pdu::{Action, PduInfo};

pub(super) const ACTIVE_POLL: Duration = Duration::from_millis(25);
pub(super) const MAX_RDP_PDU: usize = u16::MAX as usize;
const MAX_TS_REQUEST: usize = 64 * 1024;
const READ_CHUNK: usize = 4096;

#[derive(Debug)]
pub(super) enum ReadError {
    Invalid,
    Io,
}

pub(super) enum Poll<T> {
    Ready(T),
    Pending,
    Closed,
}

// Read only the header until its size is known, then request at most the
// validated remaining length. No read_exact: a timeout must not lose progress.
pub(super) struct Wire<S> {
    stream: S,
    epoch: Instant,
    pub(super) bytes: Vec<u8>,
    pending: Vec<Vec<u8>>,
}

impl<S: Read + Write> Wire<S> {
    pub(super) fn new(stream: S) -> Self {
        Self {
            stream,
            epoch: Instant::now(),
            bytes: Vec::new(),
            pending: Vec::new(),
        }
    }

    /// Keeps a frame that belongs to a static channel until the desktop loop runs.
    ///
    /// The connector only decodes activation PDUs. A channel frame that arrives
    /// before the activation finished (a server may send Capabilities and
    /// Monitor Ready right after the channel join) would be handed to the
    /// connector, ignored as an unexpected PDU, and dropped together with the
    /// buffer — the desktop would then never see the server's first channel
    /// bytes. Replaying the preserved frames in arrival order keeps them.
    pub(super) fn stash(&mut self) {
        if !self.bytes.is_empty() {
            self.pending.push(std::mem::take(&mut self.bytes));
        }
    }

    /// Next frame preserved during activation, oldest first.
    pub(super) fn take_pending(&mut self) -> Option<Vec<u8>> {
        if self.pending.is_empty() {
            None
        } else {
            Some(self.pending.remove(0))
        }
    }

    /// Whether the buffered frame is a static channel PDU addressed to one of `channels`.
    ///
    /// Only such a frame is worth preserving: the activation sequence decodes no
    /// channel payload, so anything else in the buffer must still reach it.
    pub(super) fn carries_static_channel_frame(&self, channels: &[u16]) -> bool {
        ironrdp_pdu::mcs::decode_send_data_indication(&self.bytes)
            .is_ok_and(|ctx| channels.contains(&ctx.channel_id))
    }

    pub(super) fn received_at(&self) -> MonotonicInstant {
        MonotonicInstant::from_millis(
            u64::try_from(self.epoch.elapsed().as_millis()).unwrap_or(u64::MAX),
        )
    }

    pub(super) fn stream(&self) -> &S {
        &self.stream
    }

    pub(super) fn send(&mut self, data: &[u8]) -> io::Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        self.stream.write_all(data)?;
        self.stream.flush()
    }

    fn poll<T: Copy>(
        &mut self,
        deadline: Instant,
        limit: usize,
        header: impl Fn(&[u8]) -> Result<Option<(usize, T)>, ReadError>,
    ) -> Result<Poll<T>, ReadError> {
        let mut scratch = [0; READ_CHUNK];
        loop {
            let needed = if let Some((length, metadata)) = header(&self.bytes)? {
                // Reject malformed sizes before extending or reserving for the body.
                if !(self.bytes.len()..=limit).contains(&length) || length == 0 {
                    return Err(ReadError::Invalid);
                }
                if length == self.bytes.len() {
                    return Ok(Poll::Ready(metadata));
                }
                (length - self.bytes.len()).min(READ_CHUNK)
            } else {
                if self.bytes.len() >= 4 {
                    return Err(ReadError::Invalid);
                }
                1
            };
            if Instant::now() >= deadline {
                return Ok(Poll::Pending);
            }
            match self.stream.read(&mut scratch[..needed]) {
                Ok(0) if self.bytes.is_empty() => return Ok(Poll::Closed),
                Ok(0) => return Err(ReadError::Io),
                Ok(n) => self.bytes.extend_from_slice(&scratch[..n]),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                    ) =>
                {
                    return Ok(Poll::Pending);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => (),
                Err(_) => return Err(ReadError::Io),
            }
        }
    }

    pub(super) fn active(&mut self, deadline: Instant) -> Result<Poll<Action>, ReadError> {
        self.poll(deadline, MAX_RDP_PDU, rdp_header)
    }

    pub(super) fn read_activation(&mut self, deadline: Instant) -> Result<(), ReadError> {
        self.read_handshake(deadline, MAX_RDP_PDU, |bytes| match rdp_header(bytes)? {
            Some((length, Action::X224)) => Ok(Some((length, ()))),
            Some((_, Action::FastPath)) => Err(ReadError::Invalid),
            None => Ok(None),
        })
    }

    pub(super) fn read_credssp(&mut self, deadline: Instant) -> Result<(), ReadError> {
        self.read_handshake(deadline, MAX_TS_REQUEST, ts_header)
    }

    fn read_handshake(
        &mut self,
        deadline: Instant,
        limit: usize,
        header: impl Fn(&[u8]) -> Result<Option<(usize, ())>, ReadError>,
    ) -> Result<(), ReadError> {
        while Instant::now() < deadline {
            match self.poll(deadline, limit, &header)? {
                Poll::Ready(()) if Instant::now() < deadline => return Ok(()),
                Poll::Ready(()) | Poll::Closed => break,
                Poll::Pending => (), // The handshake socket uses a blocking timeout.
            }
        }
        Err(ReadError::Io)
    }
}

fn rdp_header(bytes: &[u8]) -> Result<Option<(usize, Action)>, ReadError> {
    let info = ironrdp_pdu::find_size(bytes).map_err(|_| ReadError::Invalid)?;
    if matches!(info, Some(PduInfo { action: Action::X224, length }) if length < 7 || bytes[..2] != [3, 0])
    {
        return Err(ReadError::Invalid);
    }
    Ok(info.map(|info| (info.length, info.action)))
}

fn ts_header(bytes: &[u8]) -> Result<Option<(usize, ())>, ReadError> {
    match bytes {
        [] | [0x30] => Ok(None),
        [0x30, n, ..] if *n < 128 && *n != 0 => Ok(Some((2 + usize::from(*n), ()))),
        [0x30, 0x81] | [0x30, 0x82] | [0x30, 0x82, _] => Ok(None),
        [0x30, 0x81, n, ..] if *n >= 128 => Ok(Some((3 + usize::from(*n), ()))),
        [0x30, 0x82, hi, lo, ..] if *hi != 0 => {
            Ok(Some((4 + usize::from(u16::from_be_bytes([*hi, *lo])), ())))
        }
        _ => Err(ReadError::Invalid), // Wrong tag, indefinite, non-minimal, or oversized.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    #[derive(Default)]
    struct Script(VecDeque<Option<u8>>);
    impl Read for Script {
        fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
            match self.0.pop_front() {
                Some(Some(byte)) => {
                    data[0] = byte;
                    Ok(1)
                }
                Some(None) => Err(io::ErrorKind::TimedOut.into()),
                None => Ok(0),
            }
        }
    }
    impl Write for Script {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            Ok(data.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn channel_frame(channel_id: u16, user_data: &[u8]) -> Vec<u8> {
        use ironrdp_core::{WriteBuf, encode_buf};
        use ironrdp_pdu::mcs::SendDataIndication;
        use ironrdp_pdu::x224::X224;
        let mut buffer = WriteBuf::new();
        encode_buf(
            &X224(SendDataIndication {
                initiator_id: 1002,
                channel_id,
                user_data: std::borrow::Cow::Borrowed(user_data),
            }),
            &mut buffer,
        )
        .expect("a channel frame encodes");
        buffer.into_inner()
    }

    #[test]
    fn a_static_channel_frame_is_kept_and_replayed_byte_for_byte() {
        let deadline = Instant::now() + Duration::from_secs(2);
        let first = channel_frame(1003, &[0x05, 0x00, 0x00, 0x0c]);
        let second = channel_frame(1003, &[0x07, 0x00, 0x00, 0x04]);
        let script = first.iter().chain(&second).copied().map(Some).collect();
        let mut wire = Wire::new(Script(script));
        assert!(wire.read_activation(deadline).is_ok());
        assert!(wire.carries_static_channel_frame(&[1003]));
        assert_eq!(wire.bytes, first);
        wire.stash();
        assert!(wire.bytes.is_empty());
        // Clearing the buffer for the connector does not lose the next frame.
        assert!(wire.read_activation(deadline).is_ok());
        assert_eq!(wire.bytes, second);
        wire.stash();
        assert_eq!(wire.take_pending().as_deref(), Some(first.as_slice()));
        assert_eq!(wire.take_pending().as_deref(), Some(second.as_slice()));
        assert_eq!(wire.take_pending(), None);
    }

    #[test]
    fn only_a_data_indication_for_one_of_our_channels_is_kept() {
        let deadline = Instant::now() + Duration::from_secs(2);
        let ours = channel_frame(1003, &[0x0d, 0x00, 0x00, 0x00]);
        let mut wire = Wire::new(Script(ours.iter().copied().map(Some).collect()));
        assert!(wire.read_activation(deadline).is_ok());
        assert!(wire.carries_static_channel_frame(&[1003, 1004]));
        // The IO channel and a channel we did not negotiate are not ours to keep.
        assert!(!wire.carries_static_channel_frame(&[1002]));
        assert!(!wire.carries_static_channel_frame(&[]));
        // Anything that is not a Data Indication must still reach the connector.
        const CAPABILITY_EXCHANGE: [u8; 12] =
            [3, 0, 0, 12, 2, 0xf0, 0x80, 0x7f, 0x66, 0x82, 0x80, 0];
        let mut other = Wire::new(Script(
            CAPABILITY_EXCHANGE.iter().copied().map(Some).collect(),
        ));
        assert!(other.read_activation(deadline).is_ok());
        assert!(!other.carries_static_channel_frame(&[1003]));
    }

    #[test]
    fn split_header_and_body_survive_timeouts_and_keep_next_pdu_separate() {
        let mut wire = Wire::new(Script(VecDeque::from([
            Some(3),
            None,
            Some(0),
            Some(0),
            Some(7),
            Some(2),
            None,
            Some(0xf0),
            Some(0x80),
            Some(0),
            Some(3),
            Some(0xab),
        ])));
        let deadline = Instant::now() + Duration::from_secs(2);
        assert!(matches!(wire.active(deadline), Ok(Poll::Pending)));
        assert_eq!(wire.bytes, &[3]);
        assert!(matches!(wire.active(deadline), Ok(Poll::Pending)));
        assert_eq!(wire.bytes, &[3, 0, 0, 7, 2]);
        assert!(matches!(
            wire.active(deadline),
            Ok(Poll::Ready(Action::X224))
        ));
        assert_eq!(wire.bytes, &[3, 0, 0, 7, 2, 0xf0, 0x80]);
        wire.bytes.clear();
        assert!(matches!(
            wire.active(deadline),
            Ok(Poll::Ready(Action::FastPath))
        ));
        assert_eq!(wire.bytes, &[0, 3, 0xab]);
        wire.bytes.clear();
        assert!(matches!(wire.active(deadline), Ok(Poll::Closed)));
    }

    #[test]
    fn credssp_length_is_bounded_before_reading_any_body() {
        let deadline = Instant::now() + Duration::from_secs(2);
        for malformed in [
            &[0x30, 0x82, 0xff, 0xff][..],
            &[0x30, 0x80],
            &[0x30, 0x81, 0x7f],
            &[0x30, 0x83],
        ] {
            let mut wire = Wire::new(Script(
                malformed.iter().copied().chain([0xff]).map(Some).collect(),
            ));
            assert!(matches!(
                wire.read_credssp(deadline),
                Err(ReadError::Invalid)
            ));
            assert_eq!(wire.bytes, malformed);
            assert_eq!(wire.stream().0.len(), 1);
        }
        let mut wire = Wire::new(Script(VecDeque::from([
            Some(0x30),
            Some(2),
            Some(1),
            Some(2),
        ])));
        assert!(wire.read_credssp(deadline).is_ok());
        assert_eq!(wire.bytes, &[0x30, 2, 1, 2]);
    }

    #[test]
    fn rejects_underlength_activation_header_and_truncated_active_frame() {
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut invalid = Wire::new(Script([3, 0, 0, 6, 0xff].into_iter().map(Some).collect()));
        assert!(matches!(
            invalid.read_activation(deadline),
            Err(ReadError::Invalid)
        ));
        assert_eq!(invalid.stream().0.len(), 1);
        let mut broken = Wire::new(Script([3, 0, 0, 7, 2].into_iter().map(Some).collect()));
        assert!(matches!(broken.active(deadline), Err(ReadError::Io)));
        let mut expired = Wire::new(Script([3].into_iter().map(Some).collect()));
        assert!(matches!(
            expired.read_activation(Instant::now()),
            Err(ReadError::Io)
        ));
        assert_eq!(expired.stream().0.len(), 1);
    }
}
