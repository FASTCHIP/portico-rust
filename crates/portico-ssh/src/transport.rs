mod agent;
mod interactive;
mod jump;
mod mux;
mod reconnect;
use crate::{TransferLimits, TransferSession};
pub use interactive::{InteractiveField, InteractiveRequest};
pub use jump::JumpRoute;
pub use reconnect::{Attempts, CancelToken, Outcome, PolicyError, ReconnectPolicy, Supervisor};
pub use russh::keys::ssh_key::{PrivateKey, PublicKey};
use russh::{
    Channel, ChannelMsg, Disconnect, client,
    keys::{PrivateKeyWithHashAlg, PublicKeyOrCertificate},
};
use std::{
    future::Future,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{io::AsyncReadExt, time::timeout};
use zeroize::Zeroizing;

const CONTROL_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_KEY_BYTES: usize = 1024 * 1024;
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid SSH endpoint")]
    InvalidEndpoint,
    #[error("host pin belongs to another endpoint: {pinned:?}, requested {requested:?}")]
    WrongPinEndpoint {
        pinned: Endpoint,
        requested: Endpoint,
    },
    #[error("SSH host key changed: expected {expected}, received {actual}")]
    HostKeyMismatch { expected: String, actual: String },
    #[error("SSH exchange did not present a host key")]
    NoHostKey,
    #[error("SSH transport: {0}")]
    Ssh(#[from] russh::Error),
    #[error("SSH key: {0}")]
    Key(#[from] russh::keys::Error),
    #[error("I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("SFTP: {0}")]
    Sftp(#[from] russh_sftp::client::error::Error),
    #[error("malformed or unsupported SFTP response")]
    SftpProtocol,
    #[error("operation timed out: {0}")]
    Timeout(&'static str),
    #[error("local SSH agent unavailable or signature refused")]
    AgentUnavailable,
    #[error("SSH agent must offer exactly one plain public key")]
    AgentIdentityRequired,
    #[error("SSH authentication rejected")]
    AuthenticationRejected,
    #[error("selected SSH key does not match the fingerprint of its key-list entry")]
    KeyFingerprintMismatch,
    #[error("invalid SSH interactive reply")]
    InvalidInteractiveReply,
    #[error("operation canceled")]
    Cancelled,
    #[error("invalid terminal dimensions or terminal type")]
    InvalidTerminal,
    #[error("invalid file basename")]
    InvalidBasename,
    #[error("invalid remote path")]
    InvalidRemotePath,
    #[error("select a regular file")]
    NotAFile,
    #[error("file is not UTF-8 editor text")]
    NotText,
    #[error("text has a character the target encoding cannot store")]
    Unencodable,
    #[error("editor snapshot belongs to another SFTP session")]
    WrongEditSession,
    #[error("source file no longer exists")]
    MissingSource,
    #[error("source changed on the server; overwrite refused")]
    Conflict,
    #[error("only regular files up to 2 MiB without setuid/setgid can be replaced")]
    NotReplaceable,
    #[error("server does not support atomic SFTP replace; the original was not changed")]
    ReplaceUnsupported,
    #[error("staging file is not a new private regular file")]
    StageNotPrivate,
    #[error("partial download no longer matches the file it was started from")]
    StageChanged,
    #[error("server did not confirm the staging file's content, mode or owner")]
    StageUnconfirmed,
    #[error("remote entry changed or is not the confirmed type")]
    EntryChanged,
    #[error("the remote directory already exists: {0}")]
    DirectoryExists(String),
    #[error("a local tree was refused: {0}")]
    TreeRefused(String),
    #[error("uploaded bytes did not match the local file: {0}")]
    TreeMismatch(String),
    #[error("use three octal digits; setuid, setgid and sticky bits are not accepted here")]
    InvalidMode,
    #[error("server did not confirm the requested permissions")]
    ModeUnconfirmed,
    #[error("destination already exists")]
    DestinationExists,
    #[error("server did not confirm publication; check the destination before retrying: {0}")]
    PublishUnconfirmed(Box<Error>),
    #[error("resource limit exceeded: {0}")]
    Limit(&'static str),
    #[error("transfer length changed or did not match the announced length")]
    LengthChanged,
    #[error("operation failed ({operation}); partial-file cleanup also failed ({cleanup})")]
    Cleanup {
        operation: Box<Error>,
        cleanup: Box<Error>,
    },
    #[error("invalid dynamic-forward target")]
    InvalidTunnelTarget,
    #[error("malformed SOCKS5 request")]
    SocksProtocol,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Endpoint {
    host: String,
    port: u16,
}
impl Endpoint {
    pub fn new(host: impl Into<String>, port: u16) -> Result<Self> {
        let host = host.into();
        if host.is_empty()
            || host.len() > 253
            || host.chars().any(|c| c.is_control() || c.is_whitespace())
            || port == 0
        {
            return Err(Error::InvalidEndpoint);
        }
        Ok(Self { host, port })
    }
    pub fn host(&self) -> &str {
        &self.host
    }
    pub fn port(&self) -> u16 {
        self.port
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostPin {
    endpoint: Endpoint,
    key: PublicKey,
}
impl HostPin {
    pub fn new(endpoint: Endpoint, key: PublicKey) -> Self {
        Self { endpoint, key }
    }
    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }
    pub fn key(&self) -> &PublicKey {
        &self.key
    }
    pub fn fingerprint(&self) -> String {
        fingerprint(&self.key)
    }
}
fn fingerprint(key: &PublicKey) -> String {
    key.fingerprint(russh::keys::ssh_key::HashAlg::Sha256)
        .to_string()
}

/// Strips the `SHA256:` prefix and `=` padding, the spelling the key list
/// stores, so a stored entry and a live key can be compared directly.
pub fn normalize_fingerprint(text: &str) -> String {
    let text = text.trim();
    let text = text.strip_prefix("SHA256:").unwrap_or(text);
    text.trim_end_matches('=').to_owned()
}

/// Stored-form fingerprint of a decoded private key.
pub fn key_fingerprint(key: &PrivateKey) -> String {
    normalize_fingerprint(&fingerprint(key.public_key()))
}

/// What a key file can do without a passphrase.
///
/// Reading a key file is the only way to know whether it is encrypted, so this
/// function reads at most [`MAX_KEY_BYTES`] of it, is never called for a path
/// outside the user's own drive, and returns no key material and no path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum KeyFileProbe {
    /// The file decodes without a passphrase; the value is the stored-form
    /// fingerprint of the decoded key.
    Usable(String),
    /// A valid key that needs a passphrase the caller has not supplied.
    NeedsPassphrase,
    /// Missing, not a file, too large, or not a private key at all.
    Unusable,
}

/// Decides whether a key file can be used for a login without asking the user
/// for a passphrase. A file that is missing or unreadable is reported, never
/// guessed at, and a decode failure other than "encrypted" is `Unusable`.
pub async fn probe_key_file(path: &std::path::Path) -> KeyFileProbe {
    let metadata = match tokio::fs::metadata(path).await {
        Ok(m) if m.is_file() => m,
        _ => return KeyFileProbe::Unusable,
    };
    if metadata.len() > MAX_KEY_BYTES as u64 {
        return KeyFileProbe::Unusable;
    }
    let file = match tokio::fs::File::open(path).await {
        Ok(f) => f,
        Err(_) => return KeyFileProbe::Unusable,
    };
    let mut text = Zeroizing::new(Vec::new());
    if file
        .take((MAX_KEY_BYTES + 1) as u64)
        .read_to_end(&mut text)
        .await
        .is_err()
        || text.len() > MAX_KEY_BYTES
    {
        return KeyFileProbe::Unusable;
    }
    let decoded = tokio::task::spawn_blocking(move || {
        let Ok(encoded) = std::str::from_utf8(&text) else {
            return KeyFileProbe::Unusable;
        };
        match russh::keys::decode_secret_key(encoded, None) {
            Ok(key) => KeyFileProbe::Usable(key_fingerprint(&key)),
            Err(russh::keys::Error::KeyIsEncrypted) => KeyFileProbe::NeedsPassphrase,
            Err(_) => KeyFileProbe::Unusable,
        }
    })
    .await;
    decoded.unwrap_or(KeyFileProbe::Unusable)
}

/// A key observed on a rejected connection. It is not a trusted pin.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostProbe(HostPin);

impl HostProbe {
    pub fn endpoint(&self) -> &Endpoint {
        self.0.endpoint()
    }
    pub fn key(&self) -> &PublicKey {
        self.0.key()
    }
    pub fn fingerprint(&self) -> String {
        self.0.fingerprint()
    }
    /// Only call after the human has verified and explicitly approved the key.
    pub fn approve(self) -> HostPin {
        self.0
    }
}

struct HostCheck {
    expected: Option<PublicKey>,
    observed: Arc<Mutex<Option<PublicKey>>>,
}
impl client::Handler for HostCheck {
    type Error = russh::Error;
    async fn check_server_key(
        &mut self,
        key: &PublicKeyOrCertificate,
    ) -> std::result::Result<bool, Self::Error> {
        let PublicKeyOrCertificate::PublicKey { key, .. } = key else {
            return Ok(false);
        };
        *self.observed.lock().expect("host check lock") = Some(key.clone());
        Ok(self
            .expected
            .as_ref()
            .is_some_and(|expected| key.key_data() == expected.key_data()))
    }
}

enum Link<'a> {
    Direct,
    Gateway(&'a client::Handle<HostCheck>),
}

async fn exchange(
    link: Link<'_>,
    endpoint: &Endpoint,
    expected: Option<PublicKey>,
) -> (Result<client::Handle<HostCheck>>, Option<PublicKey>) {
    let observed = Arc::new(Mutex::new(None));
    let check = HostCheck {
        expected,
        observed: observed.clone(),
    };
    let cfg = client::Config {
        keepalive_interval: Some(Duration::from_secs(15)),
        keepalive_max: 3,
        window_size: 256 * 1024,
        channel_buffer_size: 32,
        ..Default::default()
    };
    let outcome = control("host key exchange", async {
        match link {
            Link::Direct => {
                client::connect(Arc::new(cfg), (endpoint.host(), endpoint.port()), check).await
            }
            Link::Gateway(gateway) => {
                let channel = gateway
                    .channel_open_direct_tcpip(
                        endpoint.host(),
                        u32::from(endpoint.port()),
                        "127.0.0.1",
                        0,
                    )
                    .await?;
                client::connect_stream(Arc::new(cfg), channel.into_stream(), check).await
            }
        }
    })
    .await;
    let key = observed.lock().expect("host check lock").take();
    (outcome, key)
}

/// The handshake always rejects the key. Use the result for a human trust
/// decision; it is not proof of trust or a connection that can authenticate.
pub async fn probe_host_key(endpoint: &Endpoint) -> Result<HostProbe> {
    probe_via(Link::Direct, endpoint).await
}
async fn probe_via(link: Link<'_>, endpoint: &Endpoint) -> Result<HostProbe> {
    let (outcome, observed) = exchange(link, endpoint, None).await;
    if let Some(key) = observed {
        return Ok(HostProbe(HostPin::new(endpoint.clone(), key)));
    }
    outcome?;
    Err(Error::NoHostKey)
}

/// Open a new connection and verify the exact endpoint and key. No fallback.
pub async fn connect_verified(endpoint: &Endpoint, pin: &HostPin) -> Result<VerifiedConnection> {
    verified_via(Link::Direct, endpoint, pin).await
}
async fn verified_via(
    link: Link<'_>,
    endpoint: &Endpoint,
    pin: &HostPin,
) -> Result<VerifiedConnection> {
    if endpoint != pin.endpoint() {
        return Err(Error::WrongPinEndpoint {
            pinned: pin.endpoint().clone(),
            requested: endpoint.clone(),
        });
    }
    let (outcome, observed) = exchange(link, endpoint, Some(pin.key().clone())).await;
    if let Some(actual) = observed
        .as_ref()
        .filter(|key| key.key_data() != pin.key().key_data())
    {
        return Err(Error::HostKeyMismatch {
            expected: pin.fingerprint(),
            actual: fingerprint(actual),
        });
    }
    let handle = outcome?;
    if observed.is_none() {
        return Err(Error::NoHostKey);
    }
    Ok(VerifiedConnection {
        handle,
        gateway: None,
    })
}

pub enum Credential {
    Password(Zeroizing<String>),
    PrivateKey(Box<PrivateKey>),
    KeyFile {
        path: PathBuf,
        passphrase: Option<Zeroizing<String>>,
        /// Fingerprint recorded for this key in the key list. When present the
        /// decoded key must produce exactly this fingerprint, otherwise the
        /// login stops before any authentication attempt.
        expected_fingerprint: Option<String>,
    },
}

impl Credential {
    pub fn password(password: impl Into<String>) -> Self {
        Self::Password(Zeroizing::new(password.into()))
    }
}

pub struct VerifiedConnection {
    gateway: Option<jump::Gateway>,
    handle: client::Handle<HostCheck>,
}
impl VerifiedConnection {
    /// Call the supplied credential source only on an already verified handle.
    /// A failed method never falls back to another method.
    pub async fn authenticate<F, Fut>(mut self, username: &str, credential: F) -> Result<Session>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<Credential>>,
    {
        if username.is_empty() || username.len() > 1024 || username.chars().any(char::is_control) {
            return Err(Error::AuthenticationRejected);
        }
        if self.handle.is_closed() {
            return Err(russh::Error::Disconnect.into());
        }
        let response = match credential().await? {
            Credential::Password(password) => {
                if password.len() > 64 * 1024 {
                    return Err(Error::Limit("password bytes"));
                }
                control(
                    "password authentication",
                    self.handle
                        .authenticate_password(username, password.as_str()),
                )
                .await?
            }
            Credential::PrivateKey(key) => self.authenticate_key(username, *key).await?,
            Credential::KeyFile {
                path,
                passphrase,
                expected_fingerprint,
            } => {
                if !control("key path metadata", tokio::fs::metadata(&path))
                    .await?
                    .is_file()
                {
                    return Err(Error::NotAFile);
                }
                let file = control("open key file", tokio::fs::File::open(path)).await?;
                if !control("key metadata", file.metadata()).await?.is_file() {
                    return Err(Error::NotAFile);
                }
                let mut text = Zeroizing::new(Vec::new());
                control(
                    "read key file",
                    file.take((MAX_KEY_BYTES + 1) as u64).read_to_end(&mut text),
                )
                .await?;
                if text.len() > MAX_KEY_BYTES {
                    return Err(Error::Limit("private key bytes"));
                }
                let key = control("decode selected key", async move {
                    tokio::task::spawn_blocking(move || {
                        let encoded = std::str::from_utf8(&text)
                            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
                        Ok::<_, Error>(russh::keys::decode_secret_key(
                            encoded,
                            passphrase.as_ref().map(|p| p.as_str()),
                        )?)
                    })
                    .await
                    .map_err(std::io::Error::other)?
                })
                .await?;
                if let Some(expected) = expected_fingerprint
                    && key_fingerprint(&key) != normalize_fingerprint(&expected)
                {
                    return Err(Error::KeyFingerprintMismatch);
                }
                self.authenticate_key(username, key).await?
            }
        };
        if !response.success() {
            return Err(Error::AuthenticationRejected);
        }
        Ok(self.into_session())
    }

    fn into_session(self) -> Session {
        Session {
            handle: self.handle,
            gateway: self.gateway,
            pty_slot: Arc::new(tokio::sync::Semaphore::new(1)),
            mux_slot: Arc::new(tokio::sync::Semaphore::new(1)),
            probe_slot: Arc::new(tokio::sync::Semaphore::new(1)),
            sftp_slot: Arc::new(tokio::sync::Semaphore::new(1)),
        }
    }

    async fn authenticate_key(
        &mut self,
        username: &str,
        key: PrivateKey,
    ) -> Result<client::AuthResult> {
        let hash = if key.algorithm().is_rsa() {
            Some(
                control(
                    "RSA signature algorithm",
                    self.handle.best_supported_rsa_hash(),
                )
                .await?
                .flatten()
                .ok_or(Error::AuthenticationRejected)?,
            )
        } else {
            None
        };
        control(
            "public key authentication",
            self.handle
                .authenticate_publickey(username, PrivateKeyWithHashAlg::new(Arc::new(key), hash)),
        )
        .await
    }
}

pub struct Session {
    gateway: Option<jump::Gateway>,
    handle: client::Handle<HostCheck>,
    pty_slot: Arc<tokio::sync::Semaphore>,
    mux_slot: Arc<tokio::sync::Semaphore>,
    probe_slot: Arc<tokio::sync::Semaphore>,
    sftp_slot: Arc<tokio::sync::Semaphore>,
}
impl Session {
    /// A fixed IPv4 loopback service on this authenticated server; no DNS or new login.
    pub async fn loopback_stream(
        &self,
        port: u16,
        origin: u16,
    ) -> Result<impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + use<>> {
        if port == 0 {
            return Err(Error::Limit("zero tunnel port"));
        }
        Ok(control(
            "local forward",
            self.handle.channel_open_direct_tcpip(
                "127.0.0.1",
                u32::from(port),
                "127.0.0.1",
                u32::from(origin),
            ),
        )
        .await?
        .into_stream())
    }
    /// A connection to any host and port as the authenticated server sees them.
    /// The name is sent to the server and resolved there; the host is never
    /// resolved locally, so a dynamic SOCKS5 client cannot be redirected by a
    /// local DNS answer. Origin stays the loopback port of the local client.
    pub async fn direct_stream(
        &self,
        host: &str,
        port: u16,
        origin: u16,
    ) -> Result<impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + use<>> {
        validate_tunnel_host(host)?;
        if port == 0 {
            return Err(Error::Limit("zero tunnel port"));
        }
        Ok(control(
            "dynamic forward",
            self.handle.channel_open_direct_tcpip(
                host,
                u32::from(port),
                "127.0.0.1",
                u32::from(origin),
            ),
        )
        .await?
        .into_stream())
    }
    pub async fn open_pty(&self, terminal: &str, size: TerminalSize) -> Result<Pty> {
        size.check()?;
        if terminal.is_empty()
            || terminal.len() > 64
            || !terminal
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_+.".contains(&c))
        {
            return Err(Error::InvalidTerminal);
        }
        let slot = self
            .pty_slot
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::Limit("one PTY per SSH connection"))?;
        let channel = control("open PTY channel", self.handle.channel_open_session()).await?;
        let mut channel = ManagedChannel(Some((channel, slot)));
        {
            control(
                "request PTY",
                channel.request_pty(
                    true,
                    terminal,
                    size.cols,
                    size.rows,
                    size.pixel_width,
                    size.pixel_height,
                    &[],
                ),
            )
            .await?;
            channel_reply(&mut channel, "PTY request").await?;
            control("request shell", channel.request_shell(true)).await?;
            channel_reply(&mut channel, "shell request").await?;
        }
        Ok(Pty { channel })
    }

    pub async fn open_sftp(&self, limits: TransferLimits) -> Result<TransferSession> {
        let slot = self
            .sftp_slot
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::Limit("one SFTP channel per SSH connection"))?;
        let channel = control("open SFTP channel", self.handle.channel_open_session()).await?;
        let mut channel = ManagedChannel(Some((channel, slot)));
        control(
            "request SFTP subsystem",
            channel.request_subsystem(true, "sftp"),
        )
        .await?;
        channel_reply(&mut channel, "SFTP subsystem").await?;
        let (channel, slot) = channel.0.take().expect("live channel");
        TransferSession::new(channel.into_stream(), limits, slot).await
    }

    pub async fn close(self) -> Result<()> {
        let result = disconnect(self.handle).await;
        if let Some(gateway) = self.gateway {
            let outer = gateway.close().await;
            result.and(outer)
        } else {
            result
        }
    }
}

async fn disconnect(handle: client::Handle<HostCheck>) -> Result<()> {
    control(
        "disconnect",
        handle.disconnect(Disconnect::ByApplication, "Session closed", "en"),
    )
    .await?;
    match control("wait for SSH disconnect", handle).await {
        // russh's run loop returns Disconnect for the local disconnect path.
        Err(Error::Ssh(russh::Error::Disconnect)) => Ok(()),
        outcome => outcome,
    }
}

/// A host name or IP literal that may be sent to the server on the user's
/// behalf. IP literals and dotted names only: no scheme, no port, no path.
pub fn validate_tunnel_host(host: &str) -> Result<()> {
    let valid = !host.is_empty()
        && host.len() <= 255
        && host.is_ascii()
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b':' | b'_'))
        && !host.starts_with('.')
        && !host.ends_with('.')
        && !host.contains("..");
    if valid {
        Ok(())
    } else {
        Err(Error::InvalidTunnelTarget)
    }
}

pub(crate) async fn control<T, E: Into<Error>>(
    operation: &'static str,
    future: impl Future<Output = std::result::Result<T, E>>,
) -> Result<T> {
    timeout(CONTROL_TIMEOUT, future)
        .await
        .map_err(|_| Error::Timeout(operation))?
        .map_err(Into::into)
}

async fn channel_reply(channel: &mut Channel<client::Msg>, operation: &'static str) -> Result<()> {
    control(operation, async {
        loop {
            match channel.wait().await {
                Some(ChannelMsg::Success) => return Ok(()),
                Some(ChannelMsg::WindowAdjusted { .. }) => {}
                _ => {
                    return Err(std::io::Error::other(format!(
                        "SSH channel did not accept {operation}"
                    )));
                }
            }
        }
    })
    .await
}

/// Keep the channel permit until CLOSE has been queued, including on drop or
/// cancellation while waiting for the server to accept a channel request.
struct ManagedChannel(Option<(Channel<client::Msg>, tokio::sync::OwnedSemaphorePermit)>);
impl std::ops::Deref for ManagedChannel {
    type Target = Channel<client::Msg>;
    fn deref(&self) -> &Self::Target {
        &self.0.as_ref().expect("live channel").0
    }
}
impl std::ops::DerefMut for ManagedChannel {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0.as_mut().expect("live channel").0
    }
}
impl Drop for ManagedChannel {
    fn drop(&mut self) {
        if let Some((channel, permit)) = self.0.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(async move {
                let _permit = permit;
                let _ = control("close abandoned SSH channel", channel.close()).await;
            });
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TerminalSize {
    pub cols: u32,
    pub rows: u32,
    pub pixel_width: u32,
    pub pixel_height: u32,
}
impl TerminalSize {
    pub fn cells(cols: u32, rows: u32) -> Self {
        Self {
            cols,
            rows,
            pixel_width: 0,
            pixel_height: 0,
        }
    }
    fn check(self) -> Result<()> {
        if (1..=16_384).contains(&self.cols) && (1..=16_384).contains(&self.rows) {
            Ok(())
        } else {
            Err(Error::InvalidTerminal)
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum PtyEvent {
    Output(Vec<u8>),
    Extended { code: u32, bytes: Vec<u8> },
    ExitStatus(u32),
    Eof,
    Closed,
}

pub struct Pty {
    channel: ManagedChannel,
}
impl Pty {
    pub async fn write(&self, bytes: &[u8]) -> Result<()> {
        if bytes.len() > 64 * 1024 {
            return Err(Error::Limit("PTY input bytes per write"));
        }
        control("write PTY", self.channel.data_bytes(bytes.to_vec())).await
    }
    /// Cancel-safe: select against UI input and dispatch writes after a branch
    /// is selected. Bytes can contain partial UTF-8/VT sequences.
    pub async fn read(&mut self) -> PtyEvent {
        loop {
            match self.channel.wait().await {
                Some(ChannelMsg::Data { data }) => return PtyEvent::Output(data.to_vec()),
                Some(ChannelMsg::ExtendedData { data, ext }) => {
                    return PtyEvent::Extended {
                        code: ext,
                        bytes: data.to_vec(),
                    };
                }
                Some(ChannelMsg::ExitStatus { exit_status }) => {
                    return PtyEvent::ExitStatus(exit_status);
                }
                Some(ChannelMsg::Eof) => return PtyEvent::Eof,
                None | Some(ChannelMsg::Close) => return PtyEvent::Closed,
                _ => {}
            }
        }
    }
    pub async fn resize(&self, size: TerminalSize) -> Result<()> {
        size.check()?;
        control(
            "resize PTY",
            self.channel
                .window_change(size.cols, size.rows, size.pixel_width, size.pixel_height),
        )
        .await
    }
    pub async fn close(mut self) -> Result<()> {
        control("close PTY", self.channel.close()).await?;
        self.channel.0.take();
        Ok(())
    }
}
