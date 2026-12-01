//! The first, credential-free stage of a Portico RDP connection.
//! No session is authenticated here. Never retry with weaker security.

use ironrdp_core::{ReadCursor, decode_cursor, encode_vec};
use ironrdp_pdu::nego::{ConnectionConfirm, ConnectionRequest, RequestFlags, SecurityProtocol};
use ironrdp_pdu::x224::X224;
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(3);
const CONFIRM_SIZE: usize = 19; // TPKT(4), X.224 CC(7), RDP_NEG_RSP or FAILURE(8)
const LEGACY_SIZE: usize = 11;

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum NlaMode {
    Hybrid,
    HybridEx,
}

impl fmt::Display for NlaMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Hybrid => "HYBRID",
            Self::HybridEx => "HYBRID_EX",
        })
    }
}

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    InvalidFrame,
    ServerRefused(u32),
    NlaRequired,
    InvalidPort,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "network I/O: {e}"),
            Self::InvalidFrame => f.write_str("invalid X.224 negotiation confirm"),
            Self::ServerRefused(code) => write!(f, "RDP negotiation refused (code {code})"),
            Self::NlaRequired => f.write_str("server did not select a requested NLA protocol"),
            Self::InvalidPort => f.write_str("a non-zero loopback port is required"),
        }
    }
}
impl std::error::Error for Error {}
impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// The TCP stream is dropped as soon as the server selects a mode. No hostname,
/// account, cookie, password, TLS override or general-purpose dial target is accepted.
pub fn negotiate_loopback(port: u16) -> Result<NlaMode, Error> {
    if port == 0 {
        return Err(Error::InvalidPort);
    }
    let target = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut stream = TcpStream::connect_timeout(&target, TIMEOUT)?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    negotiate(&mut stream)
}

fn negotiate(stream: &mut (impl Read + Write)) -> Result<NlaMode, Error> {
    let request = X224(ConnectionRequest {
        nego_data: None,
        flags: RequestFlags::empty(),
        // MS-RDPBCGR 2.2.1.1.1 recommends advertising the TLS substrate of
        // CredSSP as well. A TLS-only selection is still rejected below.
        protocol: SecurityProtocol::SSL | SecurityProtocol::HYBRID | SecurityProtocol::HYBRID_EX,
        correlation_info: None,
    });
    let bytes = encode_vec(&request).map_err(|_| Error::InvalidFrame)?;
    stream.write_all(&bytes)?;
    stream.flush()?;
    let mut frame = [0; CONFIRM_SIZE];
    stream.read_exact(&mut frame[..4])?;
    let size = usize::from(u16::from_be_bytes([frame[2], frame[3]]));
    if frame[..2] != [3, 0] || !matches!(size, CONFIRM_SIZE | LEGACY_SIZE) {
        return Err(Error::InvalidFrame);
    }
    stream.read_exact(&mut frame[4..size])?;
    if usize::from(frame[4]) != size - 5 || (size == CONFIRM_SIZE && frame[13..15] != [8, 0]) {
        return Err(Error::InvalidFrame);
    }
    let mut cursor = ReadCursor::new(&frame[..size]);
    let X224(confirm) =
        decode_cursor::<X224<ConnectionConfirm>>(&mut cursor).map_err(|_| Error::InvalidFrame)?;
    if !cursor.is_empty() {
        return Err(Error::InvalidFrame);
    }
    match confirm {
        ConnectionConfirm::Response {
            protocol: SecurityProtocol::HYBRID,
            ..
        } => Ok(NlaMode::Hybrid),
        ConnectionConfirm::Response {
            protocol: SecurityProtocol::HYBRID_EX,
            ..
        } => Ok(NlaMode::HybridEx),
        ConnectionConfirm::Response { .. } => Err(Error::NlaRequired),
        ConnectionConfirm::Failure { code } => Err(Error::ServerRefused(u32::from(code))),
    }
}
