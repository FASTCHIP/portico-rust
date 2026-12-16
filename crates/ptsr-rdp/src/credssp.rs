//! CredSSP (NTLMv2) over an already verified TLS transport.
//!
//! This is a one-shot loopback stage: TLS with the pinned profile certificate is
//! completed first, and only then is the password source called. No desktop
//! session, no Kerberos exchange and no real host is involved.
//! Every byte of the handshake is framed as a DER `TSRequest` (MS-CSSP 2.2.1).
//!
//! The authentication protocol is an explicit part of [`Identity`]. A protocol
//! this build cannot run is refused before the socket and before the password
//! source, so asking for Kerberos never turns into a silent NTLM logon.
//!
//! The MD5/SHA-256 implementations below exist because this workspace pins its
//! dependency set offline and carries no MD5 provider; they are covered by
//! published test vectors in the unit tests.

use super::{Error, NlaMode, VerifiedTls, tls, with_verified_loopback_tls};
use rustls::pki_types::CertificateDer;
use std::fmt;
use std::io::{self, Read, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_MESSAGE: usize = 64 * 1024;
const NONCE_LEN: usize = 32;
const VERSION: u32 = 6;

/// Authentication protocol the caller asks for, stated explicitly.
///
/// The choice is never adjusted on the caller's behalf: [`Protocol::Kerberos`]
/// exists so that the refusal is a visible, testable outcome instead of an
/// implicit downgrade to NTLM.
#[derive(Debug, Clone, Copy, Default, Eq, PartialEq)]
pub enum Protocol {
    /// NTLMv2 inside CredSSP (MS-NLMP). The only exchange this build implements.
    #[default]
    Ntlm,
    /// Kerberos inside CredSSP. Declared, deliberately not implemented here.
    Kerberos,
}

impl Protocol {
    /// Stable token for machine-readable output.
    pub fn label(self) -> &'static str {
        match self {
            Self::Ntlm => "ntlm",
            Self::Kerberos => "kerberos",
        }
    }

    /// Exact, case-sensitive parse. No aliases: a typo must not select a protocol.
    pub fn from_label(text: &str) -> Option<Self> {
        match text {
            "ntlm" => Some(Self::Ntlm),
            "kerberos" => Some(Self::Kerberos),
            _ => None,
        }
    }
}

impl fmt::Display for Protocol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Identity used by the NTLMv2 exchange. All fields are non-secret.
#[derive(Debug, Clone)]
pub struct Identity {
    pub user: String,
    pub domain: String,
    pub protocol: Protocol,
}

/// What the stage proved: TLS with the pinned certificate and a server that
/// accepted the NTLMv2 response. Nothing about a desktop or a real domain.
#[derive(Debug)]
pub struct Outcome {
    mode: NlaMode,
}

impl Outcome {
    pub fn mode(&self) -> NlaMode {
        self.mode
    }
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub enum CredsspError {
    MessageTooLarge,
    Unterminated,
    BadTag(u8),
    BadLength,
    BadOrder,
    DuplicateField(u8),
    UnsupportedVersion(u32),
    MissingField(&'static str),
    BadInteger,
    Ntlm(&'static str),
    ServerRejected(u32),
    NoPassword,
    Transport(&'static str),
    /// The caller asked for an authentication protocol this build does not run.
    /// Nothing was sent and the password source was not called.
    UnsupportedProtocol(Protocol),
}

impl fmt::Display for CredsspError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MessageTooLarge => f.write_str("CredSSP message exceeds 64 KiB"),
            Self::Unterminated => f.write_str("CredSSP message is truncated or indefinite"),
            Self::BadTag(tag) => write!(f, "unexpected DER tag 0x{tag:02x}"),
            Self::BadLength => f.write_str("invalid DER length"),
            Self::BadOrder => f.write_str("TSRequest fields are out of order"),
            Self::DuplicateField(tag) => write!(f, "duplicate TSRequest field 0x{tag:02x}"),
            Self::UnsupportedVersion(v) => write!(f, "CredSSP version {v} is not supported"),
            Self::MissingField(name) => write!(f, "TSRequest without {name}"),
            Self::BadInteger => f.write_str("invalid DER INTEGER"),
            Self::Ntlm(reason) => write!(f, "NTLM: {reason}"),
            Self::ServerRejected(code) => {
                let failure = LogonFailure::classify(*code);
                write!(
                    f,
                    "CredSSP server rejected the logon: {} (code 0x{code:08x})",
                    failure.text()
                )
            }
            Self::NoPassword => f.write_str("the password source returned an empty secret"),
            Self::Transport(reason) => f.write_str(reason),
            Self::UnsupportedProtocol(protocol) => write!(
                f,
                "{protocol} authentication is not implemented in this build; \
                 no other protocol was attempted"
            ),
        }
    }
}

impl std::error::Error for CredsspError {}

/// Why a server refused the logon, read from the `errorCode` of the final
/// `TSRequest` (MS-CSSP 2.2.1.3, MS-ERREF).
///
/// The mapping is deliberately narrow. A code outside the table is reported as
/// [`LogonFailure::Unrecognised`] and never guessed into "wrong password": an
/// unknown refusal may mean a domain, policy or time problem, and telling the
/// user their password is wrong would be a false statement.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum LogonFailure {
    NoSuchUser,
    WrongPassword,
    /// `STATUS_LOGON_FAILURE`: the server did not say whether the account or the
    /// password was wrong, and neither may be inferred here.
    LogonRejected,
    AccountRestriction,
    InvalidLogonHours,
    InvalidWorkstation,
    PasswordExpired,
    AccountDisabled,
    LogonTypeNotGranted,
    AccountExpired,
    PasswordMustChange,
    AccountLocked,
    NoLogonServers,
    TimeDifference,
    TrustFailure,
    Unrecognised(u32),
}

impl LogonFailure {
    /// NTSTATUS meanings from MS-ERREF 2.3.1 and the logon status values in
    /// MS-NLMP 3.2.5.1.2; nothing else is mapped.
    pub fn classify(code: u32) -> Self {
        match code {
            0xc000_0064 => Self::NoSuchUser,
            0xc000_006a => Self::WrongPassword,
            0xc000_006d => Self::LogonRejected,
            0xc000_006e => Self::AccountRestriction,
            0xc000_006f => Self::InvalidLogonHours,
            0xc000_0070 => Self::InvalidWorkstation,
            0xc000_0071 => Self::PasswordExpired,
            0xc000_0072 => Self::AccountDisabled,
            0xc000_015b => Self::LogonTypeNotGranted,
            0xc000_0193 => Self::AccountExpired,
            0xc000_0224 => Self::PasswordMustChange,
            0xc000_0234 => Self::AccountLocked,
            0xc000_005e => Self::NoLogonServers,
            0xc000_0133 => Self::TimeDifference,
            0xc000_018b => Self::TrustFailure,
            other => Self::Unrecognised(other),
        }
    }

    /// Stable token for machine-readable output and for the pane text lookup.
    pub fn slug(self) -> &'static str {
        match self {
            Self::NoSuchUser => "no-such-user",
            Self::WrongPassword => "wrong-password",
            Self::LogonRejected => "logon-rejected",
            Self::AccountRestriction => "account-restriction",
            Self::InvalidLogonHours => "invalid-logon-hours",
            Self::InvalidWorkstation => "invalid-workstation",
            Self::PasswordExpired => "password-expired",
            Self::AccountDisabled => "account-disabled",
            Self::LogonTypeNotGranted => "logon-type-not-granted",
            Self::AccountExpired => "account-expired",
            Self::PasswordMustChange => "password-must-change",
            Self::AccountLocked => "account-locked",
            Self::NoLogonServers => "no-logon-servers",
            Self::TimeDifference => "time-difference",
            Self::TrustFailure => "trust-failure",
            Self::Unrecognised(_) => "unrecognised",
        }
    }

    /// What the code actually proves, in one sentence.
    pub fn text(self) -> &'static str {
        match self {
            Self::NoSuchUser => "the account does not exist on this server",
            Self::WrongPassword => "the password does not match the account",
            Self::LogonRejected => {
                "the logon was refused; the server did not distinguish user from password"
            }
            Self::AccountRestriction => "the account is restricted by policy",
            Self::InvalidLogonHours => "the account may not log on at this time",
            Self::InvalidWorkstation => "the account may not log on from this client",
            Self::PasswordExpired => "the password has expired",
            Self::AccountDisabled => "the account is disabled",
            Self::LogonTypeNotGranted => "the account has no right to this logon type",
            Self::AccountExpired => "the account has expired",
            Self::PasswordMustChange => "the password must be changed before logon",
            Self::AccountLocked => "the account is locked out",
            Self::NoLogonServers => "no logon server was available",
            Self::TimeDifference => "the client and the server clocks differ too much",
            Self::TrustFailure => "the domain trust relationship failed",
            Self::Unrecognised(_) => {
                "the server refused the logon with a code this client does not map"
            }
        }
    }

    /// True when the refusal is about the domain or the server, not the credentials.
    pub fn infrastructure(self) -> bool {
        matches!(
            self,
            Self::NoLogonServers | Self::TimeDifference | Self::TrustFailure
        )
    }

    /// The server's own code, when the mapping did not recognise it.
    pub fn unmapped(self) -> Option<u32> {
        match self {
            Self::Unrecognised(code) => Some(code),
            _ => None,
        }
    }
}

/// One machine-readable line for a refused logon, with a stable field order.
///
/// The refusal is never dressed up as an authentication success: `authenticated`
/// and `desktop` stay false, and the server's own code is always present so a
/// script can tell a mapped cause from an unmapped one.
pub fn refused_line(port: u16, protocol: Protocol, code: u32) -> String {
    let failure = LogonFailure::classify(code);
    format!(
        "RDP_CREDSSP_REFUSED endpoint=127.0.0.1:{port} protocol={} cause={} code=0x{code:08x} \
         infrastructure={} authenticated=false desktop=false",
        protocol.label(),
        failure.slug(),
        failure.infrastructure()
    )
}

/// Complete TLS with the pinned profile certificate, then run one NTLMv2
/// CredSSP exchange on 127.0.0.1. `password` is invoked exactly once and only
/// after the certificate was accepted; it never touches an argument list.
pub fn credssp_loopback(
    port: u16,
    profile: &Path,
    identity: &Identity,
    password: impl FnOnce() -> String,
) -> Result<Outcome, Error> {
    // The protocol is refused before the profile, the socket and the password:
    // an unimplemented choice must not degrade into NTLM, and it must not read
    // anything either.
    if identity.protocol != Protocol::Ntlm {
        return Err(CredsspError::UnsupportedProtocol(identity.protocol).into());
    }
    if identity.user.is_empty() || identity.user.len() > 256 || identity.domain.len() > 256 {
        return Err(CredsspError::Ntlm("empty or oversized identity").into());
    }
    let pin = tls::read_pin(profile)?;
    let identity = identity.clone();
    let result = with_verified_loopback_tls(port, profile, move |session| {
        let secret = password();
        exchange(session, &pin, &identity, &secret).map(|()| session.mode())
    })?;
    let mode = result?;
    Ok(Outcome { mode })
}

fn exchange(
    session: &mut VerifiedTls,
    pin: &CertificateDer<'static>,
    identity: &Identity,
    password: &str,
) -> Result<(), CredsspError> {
    if password.is_empty() {
        return Err(CredsspError::NoPassword);
    }
    let stream = &mut session._stream;
    write_message(stream, &TsRequest::negotiate(ntlm::negotiate_message()))?;

    let challenge_message = read_message(stream)?;
    let challenge_bytes = challenge_message.negotiated()?;
    let challenge = ntlm::Challenge::parse(challenge_bytes)?;

    let ntowf = ntlm::ntowf_v2(&identity.user, &identity.domain, password);
    let timestamp = filetime_now();
    let seed = sha256(&timestamp.to_le_bytes());
    let mut client_challenge = [0u8; 8];
    client_challenge.copy_from_slice(&seed[..8]);
    let (nt_response, proof) = ntlm::nt_v2_response(
        &ntowf,
        &challenge.server_challenge,
        &challenge.target_info,
        timestamp,
        &client_challenge,
    )?;
    let lm_response = ntlm::lm_v2_response(&ntowf, &challenge.server_challenge, &client_challenge);
    let authenticate = ntlm::authenticate_message(
        &lm_response,
        &nt_response,
        &identity.domain,
        &identity.user,
        challenge.flags,
    );
    let key = ntlm::subject_public_key(pin.as_ref())?;
    let nonce = seed;
    let pubkey = ntlm::client_to_server_binding_hash(&nonce, &key);
    let _session_base_key = ntlm::session_base_key(&ntowf, &proof);
    write_message(
        stream,
        &TsRequest::authenticate(authenticate, pubkey, nonce),
    )?;

    let final_message = read_message(stream)?;
    match final_message.error {
        Some(0) | None => {}
        Some(code) => return Err(CredsspError::ServerRejected(code)),
    }
    if final_message.nego.is_some() {
        return Err(CredsspError::BadOrder);
    }
    Ok(())
}

fn filetime_now() -> u64 {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    since.as_secs() * 10_000_000 + 116_444_736_000_000_000 + u64::from(since.subsec_nanos()) / 100
}

/// One DER `TSRequest`. Optional fields keep their wire order.
#[derive(Debug, Clone, Default, Eq, PartialEq)]
pub struct TsRequest {
    pub version: u32,
    pub nego: Option<Vec<u8>>,
    pub auth: Option<Vec<u8>>,
    pub pubkey: Option<Vec<u8>>,
    pub error: Option<u32>,
    pub nonce: Option<Vec<u8>>,
}

impl TsRequest {
    pub fn negotiate(token: Vec<u8>) -> Self {
        Self {
            version: VERSION,
            nego: Some(token),
            ..Self::default()
        }
    }

    pub fn authenticate(token: Vec<u8>, pubkey: [u8; 32], nonce: [u8; NONCE_LEN]) -> Self {
        Self {
            version: VERSION,
            nego: Some(token),
            pubkey: Some(pubkey.to_vec()),
            nonce: Some(nonce.to_vec()),
            ..Self::default()
        }
    }

    pub fn encode(&self) -> Result<Vec<u8>, CredsspError> {
        let mut body = Vec::new();
        let mut version = Vec::new();
        push_integer(&mut version, u64::from(self.version))?;
        push_tlv(&mut body, 0xa0, &version);
        if let Some(token) = &self.nego {
            let mut item = Vec::new();
            push_tlv(&mut item, 0xa0, &tlv(0x04, token));
            let mut list = Vec::new();
            push_tlv(&mut list, 0x30, &item);
            push_tlv(&mut body, 0xa1, &list);
        }
        if let Some(auth) = &self.auth {
            push_tlv(&mut body, 0xa2, &tlv(0x04, auth));
        }
        if let Some(pubkey) = &self.pubkey {
            push_tlv(&mut body, 0xa3, &tlv(0x04, pubkey));
        }
        if let Some(error) = self.error {
            let mut value = Vec::new();
            push_integer(&mut value, u64::from(error))?;
            push_tlv(&mut body, 0xa4, &value);
        }
        if let Some(nonce) = &self.nonce {
            push_tlv(&mut body, 0xa5, &tlv(0x04, nonce));
        }
        Ok(tlv(0x30, &body))
    }

    /// Decode exactly one message, rejecting trailing bytes and unknown fields.
    pub fn decode(bytes: &[u8]) -> Result<Self, CredsspError> {
        let mut outer = Reader::new(bytes);
        let body = outer.expect(0x30)?;
        if !outer.is_empty() {
            return Err(CredsspError::BadOrder);
        }
        let mut inner = Reader::new(body);
        let mut request = Self::default();
        let mut last_tag = 0u8;
        let mut version_seen = false;
        while !inner.is_empty() {
            let tag = inner.peek().ok_or(CredsspError::Unterminated)?;
            if tag <= last_tag {
                return Err(if tag == last_tag {
                    CredsspError::DuplicateField(tag)
                } else {
                    CredsspError::BadOrder
                });
            }
            last_tag = tag;
            match tag {
                0xa0 => {
                    if version_seen {
                        return Err(CredsspError::DuplicateField(tag));
                    }
                    version_seen = true;
                    request.version = read_integer(inner.expect(0xa0)?)?;
                }
                0xa1 => {
                    if request.nego.is_some() {
                        return Err(CredsspError::DuplicateField(tag));
                    }
                    let mut list = Reader::new(inner.expect(0xa1)?);
                    let mut item = Reader::new(list.expect(0x30)?);
                    if !list.is_empty() {
                        return Err(CredsspError::BadOrder);
                    }
                    let mut token = Reader::new(item.expect(0xa0)?);
                    request.nego = Some(token.expect(0x04)?.to_vec());
                }
                0xa2 => request.auth = Some(read_octets(&mut inner, 0xa2)?),
                0xa3 => request.pubkey = Some(read_octets(&mut inner, 0xa3)?),
                0xa4 => request.error = Some(read_integer(inner.expect(0xa4)?)?),
                0xa5 => request.nonce = Some(read_octets(&mut inner, 0xa5)?),
                other => return Err(CredsspError::BadTag(other)),
            }
        }
        if !version_seen {
            return Err(CredsspError::MissingField("version"));
        }
        if !(5..=VERSION).contains(&request.version) {
            return Err(CredsspError::UnsupportedVersion(request.version));
        }
        Ok(request)
    }

    fn negotiated(&self) -> Result<&[u8], CredsspError> {
        self.nego
            .as_deref()
            .ok_or(CredsspError::MissingField("negoTokens"))
    }
}

fn read_octets(reader: &mut Reader<'_>, tag: u8) -> Result<Vec<u8>, CredsspError> {
    let mut inner = Reader::new(reader.expect(tag)?);
    let bytes = inner.expect(0x04)?.to_vec();
    if !inner.is_empty() {
        return Err(CredsspError::BadOrder);
    }
    Ok(bytes)
}

pub fn write_message(stream: &mut impl Write, message: &TsRequest) -> Result<(), CredsspError> {
    let bytes = message.encode()?;
    if bytes.len() > MAX_MESSAGE {
        return Err(CredsspError::MessageTooLarge);
    }
    stream
        .write_all(&bytes)
        .map_err(|_| CredsspError::Transport("cannot write a CredSSP message"))?;
    stream
        .flush()
        .map_err(|_| CredsspError::Transport("cannot flush a CredSSP message"))
}

/// Read one length-delimited message. A peer that stops after the header, a
/// length above 64 KiB or an indefinite length is rejected before allocating.
pub fn read_message(stream: &mut impl Read) -> Result<TsRequest, CredsspError> {
    let mut header = [0u8; 2];
    stream
        .read_exact(&mut header)
        .map_err(|_| CredsspError::Transport("truncated CredSSP header"))?;
    if header[0] != 0x30 {
        return Err(CredsspError::BadTag(header[0]));
    }
    if header[1] == 0x80 {
        return Err(CredsspError::BadLength);
    }
    let extra = if header[1] < 0x80 {
        0
    } else {
        usize::from(header[1] & 0x7f)
    };
    if extra > 3 {
        return Err(CredsspError::BadLength);
    }
    let mut prefix = Vec::with_capacity(extra);
    for _ in 0..extra {
        let mut byte = [0u8; 1];
        stream
            .read_exact(&mut byte)
            .map_err(|_| CredsspError::Transport("truncated CredSSP length"))?;
        prefix.push(byte[0]);
    }
    let length = if extra == 0 {
        usize::from(header[1])
    } else {
        let mut value = 0usize;
        for byte in &prefix {
            value = (value << 8) | usize::from(*byte);
        }
        value
    };
    if length == 0 {
        return Err(CredsspError::BadLength);
    }
    if length + 2 + extra > MAX_MESSAGE {
        return Err(CredsspError::MessageTooLarge);
    }
    let mut body = vec![0u8; length];
    stream
        .read_exact(&mut body)
        .map_err(|_| CredsspError::Transport("truncated CredSSP body"))?;
    let mut message = Vec::with_capacity(length + 2 + extra);
    message.push(0x30);
    if extra == 0 {
        message.push(header[1]);
    } else {
        message.push(0x80 | extra as u8);
        message.extend_from_slice(&prefix);
    }
    message.extend_from_slice(&body);
    TsRequest::decode(&message)
}

// ---- DER helpers -----------------------------------------------------------

fn tlv(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 6);
    push_tlv(&mut out, tag, body);
    out
}

fn push_tlv(out: &mut Vec<u8>, tag: u8, body: &[u8]) {
    out.push(tag);
    push_len(out, body.len());
    out.extend_from_slice(body);
}

fn push_len(out: &mut Vec<u8>, len: usize) {
    if len < 0x80 {
        out.push(len as u8);
        return;
    }
    let bytes = len.to_be_bytes();
    let skip = bytes.iter().take_while(|b| **b == 0).count();
    let significant = &bytes[skip..];
    out.push(0x80 | significant.len() as u8);
    out.extend_from_slice(significant);
}

fn push_integer(out: &mut Vec<u8>, value: u64) -> Result<(), CredsspError> {
    let bytes = value.to_be_bytes();
    let skip = bytes.iter().take_while(|b| **b == 0).count();
    let mut content = bytes[skip..].to_vec();
    if content.is_empty() {
        content.push(0);
    } else if content[0] & 0x80 != 0 {
        content.insert(0, 0);
    }
    if content.len() > 8 {
        return Err(CredsspError::BadInteger);
    }
    out.extend_from_slice(&tlv(0x02, &content));
    Ok(())
}

fn read_integer(body: &[u8]) -> Result<u32, CredsspError> {
    let mut reader = Reader::new(body);
    let content = reader.expect(0x02)?;
    if !reader.is_empty() || content.is_empty() || content.len() > 5 {
        return Err(CredsspError::BadInteger);
    }
    let mut value: u64 = 0;
    for (index, byte) in content.iter().enumerate() {
        if index == 0 && content.len() > 1 && *byte == 0x00 && content[1] & 0x80 == 0 {
            return Err(CredsspError::BadInteger);
        }
        value = (value << 8) | u64::from(*byte);
    }
    u32::try_from(value).map_err(|_| CredsspError::BadInteger)
}

struct Reader<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, position: 0 }
    }

    fn is_empty(&self) -> bool {
        self.position >= self.bytes.len()
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.position).copied()
    }

    fn expect(&mut self, tag: u8) -> Result<&'a [u8], CredsspError> {
        let found = self.peek().ok_or(CredsspError::Unterminated)?;
        if found != tag {
            return Err(CredsspError::BadTag(found));
        }
        self.position += 1;
        let first = self.peek().ok_or(CredsspError::Unterminated)?;
        self.position += 1;
        let length = if first < 0x80 {
            usize::from(first)
        } else {
            let count = usize::from(first & 0x7f);
            if count == 0 || count > 3 {
                return Err(CredsspError::BadLength);
            }
            let mut value = 0usize;
            for _ in 0..count {
                let byte = self.peek().ok_or(CredsspError::Unterminated)?;
                self.position += 1;
                value = (value << 8) | usize::from(byte);
            }
            if count == 1 && value < 0x80 {
                return Err(CredsspError::BadLength);
            }
            value
        };
        if length > self.bytes.len() - self.position {
            return Err(CredsspError::Unterminated);
        }
        let body = &self.bytes[self.position..self.position + length];
        self.position += length;
        Ok(body)
    }
}

// ---- NTLM -----------------------------------------------------------------

pub mod ntlm {
    use super::CredsspError;

    const SIGNATURE: &[u8; 8] = b"NTLMSSP\0";
    const TYPE_NEGOTIATE: u32 = 1;
    const TYPE_CHALLENGE: u32 = 2;
    const TYPE_AUTHENTICATE: u32 = 3;

    pub const NEGOTIATE_UNICODE: u32 = 0x0000_0001;
    pub const REQUEST_TARGET: u32 = 0x0000_0004;
    pub const NEGOTIATE_NTLM: u32 = 0x0000_0200;
    pub const NEGOTIATE_ALWAYS_SIGN: u32 = 0x0000_8000;
    pub const NEGOTIATE_EXTENDED_SESSION_SECURITY: u32 = 0x0008_0000;
    pub const NEGOTIATE_TARGET_INFO: u32 = 0x0080_0000;
    pub const NEGOTIATE_128: u32 = 0x2000_0000;
    pub const NEGOTIATE_56: u32 = 0x8000_0000;

    const FLAGS: u32 = NEGOTIATE_UNICODE
        | REQUEST_TARGET
        | NEGOTIATE_NTLM
        | NEGOTIATE_ALWAYS_SIGN
        | NEGOTIATE_EXTENDED_SESSION_SECURITY
        | NEGOTIATE_TARGET_INFO
        | NEGOTIATE_128
        | NEGOTIATE_56;

    fn utf16(text: &str) -> Vec<u8> {
        let mut out = Vec::with_capacity(text.len() * 2);
        for unit in text.encode_utf16() {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        out
    }

    fn read_u16(bytes: &[u8], at: usize) -> Result<u16, CredsspError> {
        bytes
            .get(at..at + 2)
            .map(|slice| u16::from_le_bytes([slice[0], slice[1]]))
            .ok_or(CredsspError::Ntlm("truncated field length"))
    }

    fn read_u32(bytes: &[u8], at: usize) -> Result<u32, CredsspError> {
        bytes
            .get(at..at + 4)
            .map(|slice| u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
            .ok_or(CredsspError::Ntlm("truncated field"))
    }

    /// A `Len, MaxLen, Offset` descriptor, checked against the buffer.
    fn descriptor(bytes: &[u8], at: usize) -> Result<&[u8], CredsspError> {
        let len = usize::from(read_u16(bytes, at)?);
        let max = usize::from(read_u16(bytes, at + 2)?);
        let offset = read_u32(bytes, at + 4)? as usize;
        if max < len {
            return Err(CredsspError::Ntlm("MaxLen below Len"));
        }
        let end = offset
            .checked_add(len)
            .ok_or(CredsspError::Ntlm("field offset overflow"))?;
        bytes
            .get(offset..end)
            .ok_or(CredsspError::Ntlm("field outside the message"))
    }

    pub fn negotiate_message() -> Vec<u8> {
        let mut message = Vec::with_capacity(32);
        message.extend_from_slice(SIGNATURE);
        message.extend_from_slice(&TYPE_NEGOTIATE.to_le_bytes());
        message.extend_from_slice(&FLAGS.to_le_bytes());
        // Empty domain and workstation, both at the end of the header.
        for _ in 0..2 {
            message.extend_from_slice(&[0, 0, 0, 0, 32, 0, 0, 0]);
        }
        message
    }

    /// A parsed NTLM CHALLENGE (type 2), fields read at their fixed offsets.
    #[derive(Debug, Clone)]
    pub struct Challenge {
        pub flags: u32,
        pub server_challenge: [u8; 8],
        pub target_info: Vec<u8>,
    }

    impl Challenge {
        pub fn parse(bytes: &[u8]) -> Result<Self, CredsspError> {
            if bytes.len() < 48 {
                return Err(CredsspError::Ntlm("challenge is shorter than 48 bytes"));
            }
            if &bytes[..8] != SIGNATURE {
                return Err(CredsspError::Ntlm("missing NTLMSSP signature"));
            }
            if read_u32(bytes, 8)? != TYPE_CHALLENGE {
                return Err(CredsspError::Ntlm("not a CHALLENGE message"));
            }
            let flags = read_u32(bytes, 20)?;
            let required = NEGOTIATE_UNICODE | NEGOTIATE_NTLM | NEGOTIATE_EXTENDED_SESSION_SECURITY;
            if flags & required != required {
                return Err(CredsspError::Ntlm("challenge lacks UNICODE, NTLM or ESS"));
            }
            let mut server_challenge = [0u8; 8];
            server_challenge.copy_from_slice(&bytes[24..32]);
            let target_info = descriptor(bytes, 40)?.to_vec();
            if target_info.is_empty() {
                return Err(CredsspError::Ntlm("challenge without target info"));
            }
            if target_info.len() < 4 || target_info[target_info.len() - 4..] != [0, 0, 0, 0] {
                return Err(CredsspError::Ntlm("target info without MsvAvEOL"));
            }
            Ok(Self {
                flags,
                server_challenge,
                target_info,
            })
        }
    }

    /// A parsed NTLM AUTHENTICATE (type 3).
    #[derive(Debug, Clone)]
    pub struct Authenticate {
        pub lm: Vec<u8>,
        pub nt: Vec<u8>,
        pub domain: Vec<u8>,
        pub user: Vec<u8>,
        pub workstation: Vec<u8>,
        pub flags: u32,
    }

    impl Authenticate {
        pub fn parse(bytes: &[u8]) -> Result<Self, CredsspError> {
            if bytes.len() < 64 {
                return Err(CredsspError::Ntlm("authenticate is shorter than 64 bytes"));
            }
            if &bytes[..8] != SIGNATURE {
                return Err(CredsspError::Ntlm("missing NTLMSSP signature"));
            }
            if read_u32(bytes, 8)? != TYPE_AUTHENTICATE {
                return Err(CredsspError::Ntlm("not an AUTHENTICATE message"));
            }
            let mut fields = Vec::with_capacity(6);
            for at in [12usize, 20, 28, 36, 44, 52] {
                fields.push(descriptor(bytes, at)?.to_vec());
            }
            Ok(Self {
                // NegotiateFlags follow the six 8-byte descriptors, i.e. at 60,
                // not at 56 (that would read the tail of the session-key descriptor).
                flags: read_u32(bytes, 60)?,
                lm: fields[0].clone(),
                nt: fields[1].clone(),
                domain: fields[2].clone(),
                user: fields[3].clone(),
                workstation: fields[4].clone(),
            })
        }
    }

    pub fn authenticate_message(
        lm: &[u8],
        nt: &[u8],
        domain: &str,
        user: &str,
        flags: u32,
    ) -> Vec<u8> {
        let domain = utf16(domain);
        let user = utf16(user);
        let workstation: [u8; 0] = [];
        let session_key: [u8; 0] = [];
        let fields: [&[u8]; 6] = [lm, nt, &domain, &user, &workstation, &session_key];
        let mut header = Vec::with_capacity(64);
        header.extend_from_slice(SIGNATURE);
        header.extend_from_slice(&TYPE_AUTHENTICATE.to_le_bytes());
        let mut offset = 64usize;
        let mut payload = Vec::new();
        for field in fields {
            let len = field.len() as u16;
            header.extend_from_slice(&len.to_le_bytes());
            header.extend_from_slice(&len.to_le_bytes());
            header.extend_from_slice(&(offset as u32).to_le_bytes());
            payload.extend_from_slice(field);
            offset += field.len();
        }
        header.extend_from_slice(&(flags & FLAGS).to_le_bytes());
        header.extend_from_slice(&payload);
        header
    }

    /// MD5(UTF-16LE(password)) — the NT one-way function.
    pub fn nt_hash(password: &str) -> [u8; 16] {
        super::md5(&utf16(password))
    }

    /// HMAC-MD5(NT-hash, UTF-16LE(upper(user)) || UTF-16LE(domain)).
    pub fn ntowf_v2(user: &str, domain: &str, password: &str) -> [u8; 16] {
        let upper = user.to_uppercase();
        let mut data = utf16(&upper);
        data.extend_from_slice(&utf16(domain));
        super::hmac_md5(&nt_hash(password), &data)
    }

    /// The NTLMv2 blob of MS-NLMP 2.2.2.1, without the leading proof.
    pub fn nt_v2_blob(
        target_info: &[u8],
        timestamp: u64,
        client_challenge: &[u8; 8],
    ) -> Result<Vec<u8>, CredsspError> {
        if target_info.len() < 4 || target_info[target_info.len() - 4..] != [0, 0, 0, 0] {
            return Err(CredsspError::Ntlm("target info without MsvAvEOL"));
        }
        let mut blob = Vec::with_capacity(32 + target_info.len() + 4);
        blob.extend_from_slice(&[0x01, 0x01, 0x00, 0x00]);
        blob.extend_from_slice(&[0, 0, 0, 0]);
        blob.extend_from_slice(&timestamp.to_le_bytes());
        blob.extend_from_slice(client_challenge);
        blob.extend_from_slice(&[0, 0, 0, 0]);
        blob.extend_from_slice(target_info);
        blob.extend_from_slice(&[0, 0, 0, 0]);
        Ok(blob)
    }

    /// NTProofStr || blob, plus the proof on its own.
    pub fn nt_v2_response(
        ntowf: &[u8; 16],
        server_challenge: &[u8; 8],
        target_info: &[u8],
        timestamp: u64,
        client_challenge: &[u8; 8],
    ) -> Result<(Vec<u8>, [u8; 16]), CredsspError> {
        let blob = nt_v2_blob(target_info, timestamp, client_challenge)?;
        let mut data = Vec::with_capacity(8 + blob.len());
        data.extend_from_slice(server_challenge);
        data.extend_from_slice(&blob);
        let proof = super::hmac_md5(ntowf, &data);
        let mut response = Vec::with_capacity(16 + blob.len());
        response.extend_from_slice(&proof);
        response.extend_from_slice(&blob);
        Ok((response, proof))
    }

    pub fn lm_v2_response(
        ntowf: &[u8; 16],
        server_challenge: &[u8; 8],
        client_challenge: &[u8; 8],
    ) -> [u8; 24] {
        let mut data = Vec::with_capacity(16);
        data.extend_from_slice(server_challenge);
        data.extend_from_slice(client_challenge);
        let proof = super::hmac_md5(ntowf, &data);
        let mut response = [0u8; 24];
        response[..16].copy_from_slice(&proof);
        response[16..].copy_from_slice(client_challenge);
        response
    }

    pub fn session_base_key(ntowf: &[u8; 16], proof: &[u8; 16]) -> [u8; 16] {
        super::hmac_md5(ntowf, proof)
    }

    /// The raw `subjectPublicKey` bits of a DER certificate.
    pub fn subject_public_key(certificate: &[u8]) -> Result<Vec<u8>, CredsspError> {
        let mut outer = super::Reader::new(certificate);
        let certificate = outer.expect(0x30)?;
        let mut body = super::Reader::new(certificate);
        let tbs = body.expect(0x30)?;
        let mut tbs_reader = super::Reader::new(tbs);
        if tbs_reader.peek() == Some(0xa0) {
            tbs_reader.expect(0xa0)?;
        }
        for tag in [0x02u8, 0x30, 0x30, 0x30, 0x30] {
            tbs_reader.expect(tag)?;
        }
        let mut spki = super::Reader::new(tbs_reader.expect(0x30)?);
        spki.expect(0x30)?;
        let bits = spki.expect(0x03)?;
        if bits.first() != Some(&0) {
            return Err(CredsspError::Ntlm(
                "subject public key is not octet aligned",
            ));
        }
        Ok(bits[1..].to_vec())
    }

    /// SHA-256 of the client-to-server binding label, the nonce and the key.
    pub fn client_to_server_binding_hash(nonce: &[u8], key: &[u8]) -> [u8; 32] {
        let mut data = Vec::with_capacity(48 + nonce.len() + key.len());
        data.extend_from_slice(b"CredSSP Client-To-Server Binding Hash\0");
        data.extend_from_slice(nonce);
        data.extend_from_slice(key);
        super::sha256(&data)
    }
}

// ---- hashes ---------------------------------------------------------------

const MD5_S: [u32; 64] = [
    7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9,
    14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10, 15,
    21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
];

const MD5_K: [u32; 64] = [
    0xd76a_a478,
    0xe8c7_b756,
    0x2420_70db,
    0xc1bd_ceee,
    0xf57c_0faf,
    0x4787_c62a,
    0xa830_4613,
    0xfd46_9501,
    0x6980_98d8,
    0x8b44_f7af,
    0xffff_5bb1,
    0x895c_d7be,
    0x6b90_1122,
    0xfd98_7193,
    0xa679_438e,
    0x49b4_0821,
    0xf61e_2562,
    0xc040_b340,
    0x265e_5a51,
    0xe9b6_c7aa,
    0xd62f_105d,
    0x0244_1453,
    0xd8a1_e681,
    0xe7d3_fbc8,
    0x21e1_cde6,
    0xc337_07d6,
    0xf4d5_0d87,
    0x455a_14ed,
    0xa9e3_e905,
    0xfcef_a3f8,
    0x676f_02d9,
    0x8d2a_4c8a,
    0xfffa_3942,
    0x8771_f681,
    0x6d9d_6122,
    0xfde5_380c,
    0xa4be_ea44,
    0x4bde_cfa9,
    0xf6bb_4b60,
    0xbebf_bc70,
    0x289b_7ec6,
    0xeaa1_27fa,
    0xd4ef_3085,
    0x0488_1d05,
    0xd9d4_d039,
    0xe6db_99e5,
    0x1fa2_7cf8,
    0xc4ac_5665,
    0xf429_2244,
    0x432a_ff97,
    0xab94_23a7,
    0xfc93_a039,
    0x655b_59c3,
    0x8f0c_cc92,
    0xffef_f47d,
    0x8584_5dd1,
    0x6fa8_7e4f,
    0xfe2c_e6e0,
    0xa301_4314,
    0x4e08_11a1,
    0xf753_7e82,
    0xbd3a_f235,
    0x2ad7_d2bb,
    0xeb86_d391,
];

pub(crate) fn md5(data: &[u8]) -> [u8; 16] {
    let mut state = [0x6745_2301u32, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];
    let mut message = data.to_vec();
    let bits = (data.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bits.to_le_bytes());
    for chunk in message.as_chunks::<64>().0 {
        let mut words = [0u32; 16];
        for (index, word) in chunk.as_slice().as_chunks::<4>().0.iter().enumerate() {
            words[index] = u32::from_le_bytes(*word);
        }
        let [mut a, mut b, mut c, mut d] = state;
        for round in 0..64 {
            let (f, g) = match round / 16 {
                0 => ((b & c) | (!b & d), round),
                1 => ((d & b) | (!d & c), (5 * round + 1) % 16),
                2 => (b ^ c ^ d, (3 * round + 5) % 16),
                _ => (c ^ (b | !d), (7 * round) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            b = b.wrapping_add(
                a.wrapping_add(f)
                    .wrapping_add(MD5_K[round])
                    .wrapping_add(words[g])
                    .rotate_left(MD5_S[round]),
            );
            a = temp;
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
    }
    let mut out = [0u8; 16];
    for (index, word) in state.iter().enumerate() {
        out[index * 4..index * 4 + 4].copy_from_slice(&word.to_le_bytes());
    }
    out
}

pub(crate) fn hmac_md5(key: &[u8; 16], data: &[u8]) -> [u8; 16] {
    // HMAC uses a 64-byte block: the key is zero-padded to the block size.
    let mut inner = Vec::with_capacity(64 + data.len());
    let mut outer = Vec::with_capacity(64);
    let mut block = [0u8; 64];
    block[..16].copy_from_slice(key);
    for byte in block {
        inner.push(byte ^ 0x36);
        outer.push(byte ^ 0x5c);
    }
    inner.extend_from_slice(data);
    let digest = md5(&inner);
    outer.extend_from_slice(&digest);
    md5(&outer)
}

const SHA256_K: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

pub(crate) fn sha256(data: &[u8]) -> [u8; 32] {
    let mut state = [
        0x6a09_e667u32,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];
    let mut message = data.to_vec();
    let bits = (data.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bits.to_be_bytes());
    for chunk in message.as_chunks::<64>().0 {
        let mut schedule = [0u32; 64];
        for (index, word) in chunk.as_slice().as_chunks::<4>().0.iter().enumerate() {
            schedule[index] = u32::from_be_bytes(*word);
        }
        for index in 16..64 {
            let s0 = schedule[index - 15].rotate_right(7)
                ^ schedule[index - 15].rotate_right(18)
                ^ (schedule[index - 15] >> 3);
            let s1 = schedule[index - 2].rotate_right(17)
                ^ schedule[index - 2].rotate_right(19)
                ^ (schedule[index - 2] >> 10);
            schedule[index] = schedule[index - 16]
                .wrapping_add(s0)
                .wrapping_add(schedule[index - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = state;
        for index in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let choose = (e & f) ^ (!e & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(choose)
                .wrapping_add(SHA256_K[index])
                .wrapping_add(schedule[index]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let majority = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(majority);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        for (slot, value) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *slot = slot.wrapping_add(value);
        }
    }
    let mut out = [0u8; 32];
    for (index, word) in state.iter().enumerate() {
        out[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

impl From<CredsspError> for Error {
    fn from(error: CredsspError) -> Self {
        Self::Credssp(error)
    }
}

/// Read the password for the CLI from standard input. Never from `argv`.
pub fn password_from_stdin() -> io::Result<String> {
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    Ok(line.trim_end_matches(['\r', '\n']).to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    #[test]
    fn published_md5_and_sha256_vectors_hold() {
        assert_eq!(hex(&md5(b"")), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(hex(&md5(b"abc")), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex(&sha256(&(0u8..32).collect::<Vec<_>>())),
            "630dcd2966c4336691125448bbb25b4ff412a49c732db2c8abc1b8581bd710dd"
        );
    }

    #[test]
    fn rfc2202_hmac_md5_case_two_holds() {
        // RFC 2202 case 2 uses the 4-byte key "Jefe"; HMAC pads a short key
        // with zeros, so the 16-byte array below is the same key material.
        let mut key = [0u8; 16];
        key[..4].copy_from_slice(b"Jefe");
        assert_eq!(
            hex(&hmac_md5(&key, b"what do ya want for nothing?")),
            "750c783e6ab0b503eaa86e310a5db738"
        );
    }

    #[test]
    fn synthetic_ntlmv2_vectors_match_an_independent_calculation() {
        let ntowf = ntlm::ntowf_v2("operator17", "PORTICO", "Portico!17-test");
        assert_eq!(
            hex(&ntlm::nt_hash("Portico!17-test")),
            "093fa7fd464d042dfeb055b401b78c4e"
        );
        assert_eq!(hex(&ntowf), "ae8665b7c80c2ae7ebfafbe643a166f9");

        let domain: Vec<u8> = "PORTICO"
            .encode_utf16()
            .flat_map(|unit| unit.to_le_bytes())
            .collect();
        let user: Vec<u8> = "operator17"
            .encode_utf16()
            .flat_map(|unit| unit.to_le_bytes())
            .collect();
        let mut target_info = vec![0x02, 0x00, 0x0e, 0x00];
        target_info.extend_from_slice(&domain);
        target_info.extend_from_slice(&[0x01, 0x00, 0x14, 0x00]);
        target_info.extend_from_slice(&user);
        target_info.extend_from_slice(&[0, 0, 0, 0]);

        let server = [0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef];
        let client = [0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77];
        let timestamp = 132_742_800_000_000_000;
        let (response, proof) =
            ntlm::nt_v2_response(&ntowf, &server, &target_info, timestamp, &client)
                .expect("well formed target info");
        assert_eq!(hex(&proof), "cff5eecf0a80d9654b7dc71d16de6a44");
        assert_eq!(response.len(), 78 + 16);
        assert_eq!(
            hex(&response),
            "cff5eecf0a80d9654b7dc71d16de6a44010100000000000000a07d90df98d70100112233445566770000000002000e0050004f0052005400490043004f00010014006f00700065007200610074006f007200310037000000000000000000"
        );
        assert_eq!(
            hex(&ntlm::lm_v2_response(&ntowf, &server, &client)),
            "860fa6d72ee08acf2fb5b5a6c59f70ab0011223344556677"
        );
        assert_eq!(
            hex(&ntlm::session_base_key(&ntowf, &proof)),
            "008575f656ccac0b37bfadef2eab9f1f"
        );
    }

    #[test]
    fn challenge_parsing_is_strict_about_offsets_and_terminator() {
        let mut challenge = Vec::new();
        challenge.extend_from_slice(b"NTLMSSP\0");
        challenge.extend_from_slice(&2u32.to_le_bytes());
        challenge.extend_from_slice(&[0, 0, 0, 0, 48, 0, 0, 0]);
        challenge.extend_from_slice(
            &(ntlm::NEGOTIATE_UNICODE
                | ntlm::NEGOTIATE_NTLM
                | ntlm::NEGOTIATE_EXTENDED_SESSION_SECURITY)
                .to_le_bytes(),
        );
        challenge.extend_from_slice(&[9; 8]);
        challenge.extend_from_slice(&[0; 8]);
        challenge.extend_from_slice(&[4, 0, 4, 0, 48, 0, 0, 0]);
        challenge.extend_from_slice(&[0, 0, 0, 0]);
        let parsed = ntlm::Challenge::parse(&challenge).expect("valid challenge");
        assert_eq!(parsed.server_challenge, [9; 8]);
        assert_eq!(parsed.target_info, vec![0, 0, 0, 0]);

        let mut no_eol = challenge.clone();
        no_eol[48] = 0x02;
        assert!(matches!(
            ntlm::Challenge::parse(&no_eol),
            Err(CredsspError::Ntlm("target info without MsvAvEOL"))
        ));
        let mut out_of_range = challenge.clone();
        out_of_range[44..48].copy_from_slice(&4096u32.to_le_bytes());
        assert!(matches!(
            ntlm::Challenge::parse(&out_of_range),
            Err(CredsspError::Ntlm("field outside the message"))
        ));
        assert!(matches!(
            ntlm::Challenge::parse(&challenge[..40]),
            Err(CredsspError::Ntlm("challenge is shorter than 48 bytes"))
        ));
        let mut bad_signature = challenge.clone();
        bad_signature[0] = b'X';
        assert!(matches!(
            ntlm::Challenge::parse(&bad_signature),
            Err(CredsspError::Ntlm("missing NTLMSSP signature"))
        ));
        let mut wrong_type = challenge.clone();
        wrong_type[8..12].copy_from_slice(&1u32.to_le_bytes());
        assert!(matches!(
            ntlm::Challenge::parse(&wrong_type),
            Err(CredsspError::Ntlm("not a CHALLENGE message"))
        ));
    }

    #[test]
    fn authenticate_flags_are_read_at_offset_sixty() {
        let flags = ntlm::NEGOTIATE_UNICODE | ntlm::NEGOTIATE_NTLM;
        let message =
            ntlm::authenticate_message(&[0xab; 24], &[0xcd; 48], "PORTICO", "operator17", flags);
        let parsed = ntlm::Authenticate::parse(&message).expect("parse own AUTHENTICATE");
        assert_eq!(parsed.flags, flags, "flags sit after the six descriptors");
        // The bytes an off-by-four read would mistake for flags: the tail of the
        // empty EncryptedRandomSessionKey descriptor (its buffer offset, 64).
        let misread = u32::from_le_bytes([message[56], message[57], message[58], message[59]]);
        assert_ne!(misread, flags, "the regression must be observable");
        assert_eq!(
            parsed.user,
            "operator17"
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<u8>>()
        );
        assert_eq!(
            parsed.domain,
            "PORTICO"
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<u8>>()
        );
        assert_eq!(parsed.nt, vec![0xcd; 48]);
        assert_eq!(parsed.lm, vec![0xab; 24]);
    }

    #[test]
    fn tsrequest_round_trips_and_rejects_malformed_fields() {
        let request = TsRequest::negotiate(ntlm::negotiate_message());
        let encoded = request.encode().expect("encode");
        assert_eq!(TsRequest::decode(&encoded).expect("decode"), request);

        let authenticate = TsRequest::authenticate(vec![1, 2, 3], [7; 32], [9; 32]);
        let encoded = authenticate.encode().expect("encode");
        let decoded = TsRequest::decode(&encoded).expect("decode");
        assert_eq!(decoded.pubkey, Some(vec![7; 32]));
        assert_eq!(decoded.nonce, Some(vec![9; 32]));

        let mut trailing = encoded.clone();
        trailing.push(0);
        assert!(matches!(
            TsRequest::decode(&trailing),
            Err(CredsspError::BadOrder)
        ));

        let mut version_four = Vec::new();
        let mut body = Vec::new();
        let mut value = Vec::new();
        push_integer(&mut value, 4).expect("integer");
        push_tlv(&mut body, 0xa0, &value);
        push_tlv(&mut version_four, 0x30, &body);
        assert!(matches!(
            TsRequest::decode(&version_four),
            Err(CredsspError::UnsupportedVersion(4))
        ));

        let mut unknown = Vec::new();
        let mut body = Vec::new();
        let mut value = Vec::new();
        push_integer(&mut value, 6).expect("integer");
        push_tlv(&mut body, 0xa0, &value);
        push_tlv(&mut body, 0xa6, &[0]);
        push_tlv(&mut unknown, 0x30, &body);
        assert!(matches!(
            TsRequest::decode(&unknown),
            Err(CredsspError::BadTag(0xa6))
        ));

        let mut duplicate = Vec::new();
        let mut body = Vec::new();
        let mut value = Vec::new();
        push_integer(&mut value, 6).expect("integer");
        push_tlv(&mut body, 0xa0, &value);
        push_tlv(&mut body, 0xa4, &value);
        push_tlv(&mut body, 0xa4, &value);
        push_tlv(&mut duplicate, 0x30, &body);
        assert!(matches!(
            TsRequest::decode(&duplicate),
            Err(CredsspError::DuplicateField(0xa4))
        ));
    }

    #[test]
    fn subject_public_key_is_read_from_the_certificate_sequence() {
        let key = [0x30, 0x03, 0x01, 0x02, 0x03];
        let mut spki = Vec::new();
        push_tlv(&mut spki, 0x30, &[]);
        let mut bit_string = vec![0u8];
        bit_string.extend_from_slice(&key);
        push_tlv(&mut spki, 0x03, &bit_string);
        let mut tbs = Vec::new();
        push_tlv(&mut tbs, 0x02, &[1]);
        push_tlv(&mut tbs, 0x30, &[]);
        push_tlv(&mut tbs, 0x30, &[]);
        push_tlv(&mut tbs, 0x30, &[]);
        push_tlv(&mut tbs, 0x30, &[]);
        push_tlv(&mut tbs, 0x30, &spki);
        let mut outer_body = Vec::new();
        outer_body.extend_from_slice(&tlv(0x30, &tbs));
        outer_body.extend_from_slice(&tlv(0x30, &[]));
        outer_body.extend_from_slice(&tlv(0x03, &[0, 0]));
        assert_eq!(
            ntlm::subject_public_key(&tlv(0x30, &outer_body)).expect("key"),
            key
        );
        let mut not_aligned = outer_body.clone();
        let index = not_aligned
            .windows(2)
            .position(|pair| pair == [0x03, 0x06])
            .expect("bit string present");
        not_aligned[index + 2] = 3;
        assert!(ntlm::subject_public_key(&tlv(0x30, &not_aligned)).is_err());
    }

    #[test]
    fn every_mapped_logon_code_keeps_its_own_cause() {
        for (code, failure, slug) in [
            (0xc000_0064u32, LogonFailure::NoSuchUser, "no-such-user"),
            (0xc000_006a, LogonFailure::WrongPassword, "wrong-password"),
            (0xc000_006d, LogonFailure::LogonRejected, "logon-rejected"),
            (
                0xc000_006e,
                LogonFailure::AccountRestriction,
                "account-restriction",
            ),
            (
                0xc000_006f,
                LogonFailure::InvalidLogonHours,
                "invalid-logon-hours",
            ),
            (
                0xc000_0070,
                LogonFailure::InvalidWorkstation,
                "invalid-workstation",
            ),
            (
                0xc000_0071,
                LogonFailure::PasswordExpired,
                "password-expired",
            ),
            (
                0xc000_0072,
                LogonFailure::AccountDisabled,
                "account-disabled",
            ),
            (
                0xc000_015b,
                LogonFailure::LogonTypeNotGranted,
                "logon-type-not-granted",
            ),
            (0xc000_0193, LogonFailure::AccountExpired, "account-expired"),
            (
                0xc000_0224,
                LogonFailure::PasswordMustChange,
                "password-must-change",
            ),
            (0xc000_0234, LogonFailure::AccountLocked, "account-locked"),
            (
                0xc000_005e,
                LogonFailure::NoLogonServers,
                "no-logon-servers",
            ),
            (0xc000_0133, LogonFailure::TimeDifference, "time-difference"),
            (0xc000_018b, LogonFailure::TrustFailure, "trust-failure"),
        ] {
            assert_eq!(LogonFailure::classify(code), failure, "0x{code:08x}");
            assert_eq!(failure.slug(), slug, "0x{code:08x}");
            assert_eq!(failure.unmapped(), None, "0x{code:08x}");
            assert!(!failure.text().is_empty(), "0x{code:08x}");
        }
    }

    #[test]
    fn only_domain_and_server_codes_count_as_infrastructure() {
        for code in [0xc000_005e, 0xc000_0133, 0xc000_018b] {
            assert!(
                LogonFailure::classify(code).infrastructure(),
                "0x{code:08x}"
            );
        }
        for code in [
            0xc000_0064u32,
            0xc000_006a,
            0xc000_006d,
            0xc000_006e,
            0xc000_006f,
            0xc000_0070,
            0xc000_0071,
            0xc000_0072,
            0xc000_015b,
            0xc000_0193,
            0xc000_0224,
            0xc000_0234,
            0xc001_2345,
        ] {
            assert!(
                !LogonFailure::classify(code).infrastructure(),
                "0x{code:08x}"
            );
        }
    }

    #[test]
    fn an_unknown_refusal_code_is_never_described_as_a_wrong_password() {
        for code in [0u32, 5, 0x8007_0052, 0xc001_2345, 0xc000_ffff, u32::MAX] {
            let failure = LogonFailure::classify(code);
            assert_eq!(failure, LogonFailure::Unrecognised(code), "0x{code:08x}");
            assert_eq!(failure.unmapped(), Some(code));
            assert_eq!(failure.slug(), "unrecognised");
            assert!(
                !failure.text().contains("password"),
                "0x{code:08x} must not claim a password problem: {}",
                failure.text()
            );
        }
    }

    #[test]
    fn a_rejection_message_states_the_cause_and_keeps_the_code() {
        let wrong = CredsspError::ServerRejected(0xc000_006a).to_string();
        assert!(wrong.contains("0xc000006a"), "{wrong}");
        assert!(
            wrong.contains(LogonFailure::WrongPassword.text()),
            "{wrong}"
        );
        let unknown = CredsspError::ServerRejected(0xc001_2345).to_string();
        assert!(unknown.contains("0xc0012345"), "{unknown}");
        assert!(!unknown.contains("password"), "{unknown}");
    }

    #[test]
    fn a_refusal_line_states_the_cause_the_code_and_no_success() {
        assert_eq!(
            refused_line(4321, Protocol::Ntlm, 0xc000_006a),
            "RDP_CREDSSP_REFUSED endpoint=127.0.0.1:4321 protocol=ntlm cause=wrong-password \
             code=0xc000006a infrastructure=false authenticated=false desktop=false"
        );
        let unmapped = refused_line(1, Protocol::Ntlm, 0xc001_2345);
        assert!(unmapped.contains("cause=unrecognised"), "{unmapped}");
        assert!(unmapped.contains("code=0xc0012345"), "{unmapped}");
        assert!(
            unmapped.contains("authenticated=false desktop=false"),
            "{unmapped}"
        );
        assert!(!unmapped.contains("password"), "{unmapped}");
        let infrastructure = refused_line(9, Protocol::Ntlm, 0xc000_005e);
        assert!(
            infrastructure.contains("cause=no-logon-servers")
                && infrastructure.contains("infrastructure=true"),
            "{infrastructure}"
        );
    }

    #[test]
    fn protocol_labels_round_trip_exactly() {
        for protocol in [Protocol::Ntlm, Protocol::Kerberos] {
            assert_eq!(Protocol::from_label(protocol.label()), Some(protocol));
        }
        assert_eq!(Protocol::default(), Protocol::Ntlm);
        for text in ["", "NTLM", "Kerberos", "ntlm ", "negotiate", "k\rberos"] {
            assert_eq!(Protocol::from_label(text), None, "{text:?}");
        }
    }
}
