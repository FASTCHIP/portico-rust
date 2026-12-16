//! Shared display projections and user-initiated commands. No credential reading, sockets or UI here.
use serde::{Deserialize, Serialize};
mod forward;
mod journal;
mod session_icon;
pub use forward::{ForwardError, ForwardKind, ForwardList, ForwardRule, MAX_FORWARD_RECORD};
pub use journal::SessionJournal;
pub use session_icon::SessionIcon;
use std::fmt;
use std::path::PathBuf;
use zeroize::Zeroizing;

/// One identity for the CLI, the desktop and the Windows package manifest.
pub fn build_label() -> String {
    format!(
        "PTSR {} ({})",
        env!("CARGO_PKG_VERSION"),
        include_str!("../../../PREVIEW_BUILD").trim()
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    Light,
    Dark,
    #[serde(rename = "black-green")]
    BlackGreen,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UiFontWeight {
    Light,
    #[default]
    Regular,
    Bold,
}
pub const UI_SCALE_PERCENTAGES: [u16; 6] = [80, 90, 100, 110, 125, 150];
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    #[default]
    Ru,
    En,
}
impl Language {
    pub fn rdp_text_change_refused(self) -> &'static str {
        self.text(
            "Для смены назначения отключите оба направления в разделе «Взаимодействие → Обмен текстом». Сохраните изменения, затем разрешите обмен заново.",
            "To change the destination, turn off both directions under Experience → Text sharing. Save the changes, then enable sharing again.",
        )
    }

    pub fn deletion_refused(self) -> &'static str {
        self.text(
            "Запись изменилась или удалена. Выберите её заново.",
            "Entry changed or removed. Select it again.",
        )
    }

    pub fn text<'a>(self, ru: &'a str, en: &'a str) -> &'a str {
        match self {
            Self::Ru => ru,
            Self::En => en,
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    #[default]
    Ssh,
    Telnet,
    Rdp,
}
impl Protocol {
    pub fn default_port(self) -> u16 {
        match self {
            Self::Ssh => 22,
            Self::Telnet => 23,
            Self::Rdp => 3389,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub theme: Theme,
    pub ui_scale_percent: u16,
    pub ui_font_weight: UiFontWeight,
    pub language: Language,
    pub font_size: u8,
    pub history: u32,
    pub copy_on_select: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub confirm_all_ssh_pastes: bool,
    pub ssh_metrics: bool,
    pub sidebar_width: u16,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: Theme::Light,
            ui_scale_percent: 100,
            ui_font_weight: UiFontWeight::Regular,
            language: Language::Ru,
            font_size: 14,
            history: 10000,
            copy_on_select: true,
            confirm_all_ssh_pastes: false,
            ssh_metrics: true,
            sidebar_width: 280,
        }
    }
}
impl Settings {
    pub fn valid(&self) -> bool {
        UI_SCALE_PERCENTAGES.contains(&self.ui_scale_percent)
            && matches!(self.font_size, 12 | 14 | 16 | 18 | 20 | 24)
            && matches!(self.history, 1000 | 5000 | 10000 | 50000)
            && (180..=900).contains(&self.sidebar_width)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GatewayRef {
    /// Pin the route as well as the immediate gateway. Omit for legacy
    /// direct gateways to preserve the serialized credential binding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<Box<GatewayRef>>,
    pub id: String,
    pub host: String,
    pub port: u16,
    pub username: String,
}
impl GatewayRef {
    pub fn from_profile(p: &ProfileMeta) -> Box<Self> {
        Box::new(Self {
            via: p.gateway.clone(),
            id: p.id.clone(),
            host: p.host.clone(),
            port: p.port,
            username: p.username.clone(),
        })
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileDraft {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<SessionIcon>,
    #[serde(default, skip_serializing_if = "rdp::Resolution::is_default")]
    pub resolution: rdp::Resolution,
    #[serde(default, skip_serializing_if = "rdp::Options::is_default")]
    pub rdp_options: rdp::Options,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<Box<GatewayRef>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,

    pub id: Option<String>,
    pub name: String,
    pub folder: String,
    pub protocol: Protocol,
    pub host: String,
    pub port: u16,
    pub username: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<SessionIcon>,
    #[serde(default, skip_serializing_if = "rdp::Resolution::is_default")]
    pub resolution: rdp::Resolution,
    #[serde(default, skip_serializing_if = "rdp::Options::is_default")]
    pub rdp_options: rdp::Options,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<Box<GatewayRef>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,

    pub id: String,
    pub name: String,
    pub folder: String,
    pub protocol: Protocol,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub has_password: bool,
}
impl ProfileMeta {
    /// User consent binds the transport endpoint, not an editable display name.
    pub fn same_destination(&self, other: &Self) -> bool {
        self.gateway == other.gateway
            && self.id == other.id
            && self.protocol == other.protocol
            && self.host == other.host
            && self.port == other.port
            && self.username == other.username
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountMeta {
    pub id: String,
    pub name: String,
    pub username: String,
}
/// A local book rule, not a folder or a frozen list of profile IDs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DynamicGroup {
    pub name: String,
    pub tag: String,
    pub protocol: Protocol,
}
impl DynamicGroup {
    pub const LIMIT: usize = 32;

    pub fn can_add_to(&self, groups: &[Self]) -> bool {
        let valid = |s: &str, max| {
            !s.is_empty()
                && s == s.trim()
                && s.chars().count() <= max
                && !s.chars().any(char::is_control)
        };
        groups.len() < Self::LIMIT
            && valid(&self.name, 48)
            && valid(&self.tag, 24)
            && !self.tag.starts_with('#')
            && self.tag == self.tag.to_lowercase()
            && !groups
                .iter()
                .any(|g| g.name.to_lowercase() == self.name.to_lowercase())
    }

    pub fn matches(&self, profile: &ProfileMeta) -> bool {
        self.protocol == profile.protocol
            && profile
                .tags
                .iter()
                .any(|tag| tag == &self.tag || tag.to_lowercase() == self.tag)
    }
}

pub const RECENT_LIMIT: usize = 8;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    /// Local profile IDs and elapsed milliseconds, newest completion first.
    #[serde(skip)]
    pub recent: Vec<(String, u64)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dynamic_groups: Vec<DynamicGroup>,
    /// Local book membership, independent of display names and portable tags.
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub favorites: std::collections::BTreeSet<String>,
    #[serde(default)]
    pub macros: Vec<manual_macro::MacroMeta>,
    pub profiles: Vec<ProfileMeta>,
    pub accounts: Vec<AccountMeta>,
    pub folders: Vec<String>,
    /// Local labels by full canonical path, never copied into a profile.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub folder_tags: std::collections::BTreeMap<String, Vec<String>>,
    pub settings: Settings,
}

impl Snapshot {
    /// A bidirectional profile is still just one revocation target.
    pub fn sharing_rdp_text(&self) -> impl Iterator<Item = &ProfileMeta> {
        self.profiles
            .iter()
            .filter(|p| p.protocol == Protocol::Rdp && p.rdp_options.clipboard.advertised())
    }
}

/// The exact book entries offered for deletion, without passwords or unrelated rows.
#[derive(Clone, PartialEq, Eq)]
pub struct FolderDeletion {
    pub path: String,
    pub folders: Vec<(String, Vec<String>)>,
    pub profiles: Vec<ProfileMeta>,
}

impl FolderDeletion {
    fn contains(&self, path: &str) -> bool {
        path == self.path
            || path
                .strip_prefix(&self.path)
                .is_some_and(|tail| tail.starts_with('/'))
    }

    fn entries<'a>(
        &'a self,
        book: &'a Snapshot,
    ) -> impl Iterator<Item = (&'a String, &'a [String])> {
        // Store snapshots include implicit ancestors as well as empty folders.
        book.folders
            .iter()
            .filter(|p| self.contains(p))
            .map(|p| (p, book.folder_tags.get(p).map_or(&[][..], Vec::as_slice)))
    }

    fn sessions<'a>(&'a self, book: &'a Snapshot) -> impl Iterator<Item = &'a ProfileMeta> {
        book.profiles.iter().filter(|p| self.contains(&p.folder))
    }

    pub fn capture(book: &Snapshot, path: &str) -> Self {
        let mut target = Self {
            path: path.into(),
            folders: Vec::new(),
            profiles: Vec::new(),
        };
        target.folders = target
            .entries(book)
            .map(|(p, tags)| (p.clone(), tags.to_vec()))
            .collect();
        target.profiles = target.sessions(book).cloned().collect();
        target
    }

    /// Check both before sending and at the writer; no per-frame book clone.
    pub fn matches(&self, book: &Snapshot) -> bool {
        !self.path.is_empty()
            && self.folders.iter().any(|(p, _)| p == &self.path)
            && self
                .entries(book)
                .eq(self.folders.iter().map(|(p, tags)| (p, tags.as_slice())))
            && self.sessions(book).eq(&self.profiles)
    }
}

/// A one-operation input: neither serializable nor cloneable. Debug never contains its value.
pub struct SecretText(Zeroizing<String>);
impl SecretText {
    pub fn new(s: String) -> Self {
        Self(Zeroizing::new(s))
    }
    pub fn into_zeroizing(self) -> Zeroizing<String> {
        self.0
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
}
impl fmt::Debug for SecretText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}
#[derive(Debug)]
pub enum PasswordChange {
    Keep,
    Clear,
    New(SecretText),
    FromAccount(String),
}
pub type PaneId = u64;
/// Concurrent SFTP editor documents (global UI bound, enforced per worker as well).
pub const MAX_EDITOR_DOCUMENTS: usize = 8;
/// Encoding an editor document is read with and written back as.
///
/// Only two values exist, so neither the wire format nor the profile can ask for
/// an encoding the editor cannot reproduce byte for byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorEncoding {
    /// Valid UTF-8 on the server, written back as UTF-8.
    Utf8,
    /// Not valid UTF-8 on the server, read and written as windows-1251.
    Cp1251,
}
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum Stage {
    Connecting,
    Authenticating,
    Connected,
    Closed,
    Failed,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub is_dir: bool,
    /// A remote entry with missing size is not a zero-length file.
    pub size: Option<u64>,
    /// The mode the server listed for this row, type bits included. It is what
    /// the row showed, so a permission change is refused when it no longer
    /// matches. `None` means the listing carried no mode at all.
    pub mode: Option<u32>,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JumpStep {
    GatewayKey,
    ContinueToGateway,
    SecondGatewayKey,
    Continue,
    TargetKey,
}
/// One read-only poll of a remote host's Linux counters. Every field is
/// optional: a counter the client could not read is unknown, never zero.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HostInfo {
    /// `PRETTY_NAME` as literal text, never sourced or executed.
    pub os: Option<String>,
    pub model: Option<String>,
    pub cpus: Option<u32>,
}
/// Ephemeral connection choice. Never inferred from a saved profile or a server prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SshLogin {
    Standard,
    Interactive,
    Agent,
}

impl SshLogin {
    pub fn command(
        self,
        profile: Option<&ProfileMeta>,
        pane: PaneId,
        cols: u16,
        rows: u16,
    ) -> Command {
        let Some(target) = profile.cloned() else {
            return Command::OpenLocal { pane, cols, rows };
        };
        match self {
            Self::Standard => Command::ConnectChecked {
                pane,
                target,
                cols,
                rows,
            },
            Self::Interactive => Command::ConnectInteractive {
                pane,
                target,
                cols,
                rows,
            },
            Self::Agent => Command::ConnectAgent {
                pane,
                target,
                cols,
                rows,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostMemory {
    pub total: u64,
    pub used: Option<u64>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostDisk {
    pub total: u64,
    pub used: u64,
    pub available: u64,
    pub pct: u8,
}
#[derive(Debug, Clone, PartialEq, Default)]
pub struct HostSample {
    pub cpu: Option<u8>,
    pub memory: Option<HostMemory>,
    pub disk: Option<HostDisk>,
    pub uptime: Option<u64>,
    pub load: Option<f64>,
    pub info: HostInfo,
}
/// Why the host strip is not showing numbers; `Live` carries the latest poll.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum MetricsState {
    #[default]
    Opening,
    Live(HostSample),
    /// The host exposes no Linux counters (or none of them could be parsed).
    Unavailable,
    Sftp,
    Timeout,
    Ended,
}
/// Lexical gate shared by the picker and store. Do not probe a network or
/// device namespace to decide whether it is an acceptable plaintext target.
pub fn draft_destination(path: &std::path::Path) -> bool {
    use std::path::Component;
    let Some(text) = path.to_str() else {
        return false;
    };
    if !path.is_absolute()
        || text.chars().any(char::is_control)
        || !path
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|s| text.ends_with(s))
    {
        return false;
    }
    path.components().all(|part| match part {
        Component::Prefix(p) => matches!(p.kind(), std::path::Prefix::Disk(_)),
        Component::RootDir => true,
        Component::CurDir | Component::ParentDir => false,
        Component::Normal(value) => {
            let Some(name) = value.to_str() else {
                return false;
            };
            if !cfg!(windows) {
                return true;
            }
            let stem = name
                .split('.')
                .next()
                .unwrap_or_default()
                .trim_end()
                .to_ascii_uppercase();
            !name.contains([':', '*', '?', '"', '<', '>', '|'])
                && !name.ends_with([' ', '.'])
                && !matches!(
                    stem.as_str(),
                    "CON" | "PRN" | "AUX" | "NUL" | "CLOCK$" | "CONIN$" | "CONOUT$"
                )
                && !["COM", "LPT"].into_iter().any(|prefix| {
                    stem.strip_prefix(prefix)
                        .is_some_and(|s| s.chars().count() == 1 && "0123456789¹²³".contains(s))
                })
        }
    })
}

pub enum Command {
    Mux {
        pane: PaneId,
        epoch: u64,
        request: mux::Request,
    },
    /// Start or stop polling this pane's host metrics. Read-only, fixed paths.
    WatchMetrics {
        pane: PaneId,
        enable: bool,
    },
    OpenText {
        pane: PaneId,
        doc: u64,
        path: String,
    },
    /// Re-read the source and compare it with the draft the user holds, so a
    /// refusal can show what the server has. The text never appears in logs.
    CheckText {
        pane: PaneId,
        doc: u64,
        text: SecretText,
    },
    /// Write the draft back over the source in the chosen encoding. The text never
    /// appears in logs.
    SaveText {
        pane: PaneId,
        doc: u64,
        text: SecretText,
        encoding: EditorEncoding,
    },
    ForgetText {
        pane: PaneId,
        doc: u64,
    },
    AnswerJump {
        pane: PaneId,
        step: JumpStep,
        fingerprint: Option<String>,
        accept: bool,
    },
    SaveMacro {
        name: String,
        body: SecretText,
    },
    DeleteMacro(String),
    PlayMacro {
        pane: PaneId,
        id: String,
    },
    Interchange(interchange::Operation),
    SaveSettings(Settings),
    /// Persist the workspace pane layout record. Never contains profile data beyond ids.
    SaveLayout(String),
    /// Persist the saved SSH forward rules; the text is the model's own record.
    SaveForwards(String),
    /// Persist the saved SSH key list; the text is the model's own record and
    /// never contains private key material.
    SaveKeys(String),
    SaveProfile {
        draft: ProfileDraft,
        password: PasswordChange,
    },
    /// Save several edited drafts in one all-or-nothing store transaction.
    /// Used by the group-edit dialog; passwords are kept, never replaced.
    SaveGroup {
        drafts: Vec<ProfileDraft>,
    },
    AddDynamicGroup(DynamicGroup),
    RemoveDynamicGroup(DynamicGroup),
    SetFavorite {
        id: String,
        enabled: bool,
    },
    /// Exact non-secret metadata the user confirmed, not just a reusable ID.
    DeleteProfile(ProfileMeta),
    AddFolder(String),
    SetFolderTags {
        path: String,
        tags: Vec<String>,
    },
    /// Rename the last segment of an existing folder; child folders and profiles follow.
    RenameFolder {
        path: String,
        name: String,
    },
    /// Remove a folder subtree, including the profiles stored in it, in one transaction.
    DeleteFolder {
        expected: FolderDeletion,
    },
    /// Move one saved connection to another existing folder (empty = root). The
    /// profile keeps its identity, password and host pin; only the folder changes.
    MoveProfile {
        id: String,
        folder: String,
    },
    /// Move a folder subtree under another existing folder (empty = root). The
    /// rows keep their identity and secrets; every path in the subtree follows.
    MoveFolder {
        path: String,
        parent: String,
    },
    /// Copy one saved connection under a new identity in the same folder. The saved
    /// password is re-sealed for the copy inside the store and never reaches the UI.
    DuplicateProfile(String),
    /// Copy a folder with its subfolders and connections under a fresh name beside it.
    DuplicateFolder(String),
    CreateAccount {
        name: String,
        username: String,
        password: SecretText,
    },
    EditAccount {
        id: String,
        name: String,
        username: String,
        password: Option<SecretText>,
    },
    DeleteAccount(AccountMeta),
    PromoteProfile {
        id: String,
        name: String,
    },
    OpenLocal {
        pane: PaneId,
        cols: u16,
        rows: u16,
    },
    Connect {
        pane: PaneId,
        profile: String,
        cols: u16,
        rows: u16,
    },
    /// Native UI opens only the destination the user saw, even across queued edits.
    ConnectChecked {
        pane: PaneId,
        target: ProfileMeta,
        cols: u16,
        rows: u16,
    },
    /// Measure incoming stereo PCM for this attempt only, without playback.
    ConnectSoundOnce {
        pane: PaneId,
        target: ProfileMeta,
        cols: u16,
        rows: u16,
        feed: rdp::SoundFeed,
    },
    /// One complete, opaque print job for this login. Not a profile setting.
    ConnectPrintOnce {
        pane: PaneId,
        target: ProfileMeta,
        cols: u16,
        rows: u16,
        job: std::sync::mpsc::SyncSender<Vec<u8>>,
    },
    /// Use the local SSH agent only for this target. Never enable agent forwarding.
    ConnectAgent {
        pane: PaneId,
        target: ProfileMeta,
        cols: u16,
        rows: u16,
    },
    /// SSH only; explicitly selected for this connection, never inferred from server text.
    ConnectInteractive {
        pane: PaneId,
        target: ProfileMeta,
        cols: u16,
        rows: u16,
    },
    AnswerInteractive {
        pane: PaneId,
        round: u64,
        answers: Vec<SecretText>,
    },
    AnswerTrust {
        pane: PaneId,
        fingerprint: String,
        accept: bool,
    },
    ReadSecurityOverview {
        request: u64,
    },
    RevokeRdpDrives {
        request: u64,
        expected: DriveOverview,
    },
    /// Clear both directions for precisely the saved rows confirmed in the overview.
    RevokeRdpText {
        request: u64,
        expected: Vec<ProfileMeta>,
    },
    /// Protected editor copies in the active store. Never accept a source path.
    ListDrafts,
    RecoverDraft {
        name: String,
        destination: PathBuf,
    },
    ListSshPins,
    ForgetSshPin(pins::Pin),
    /// Answer the question "which certificates are pinned to which address".
    /// Carries no secret: the answer is a public fingerprint.
    ListRdpPins,
    /// Revoke exactly one pin. The store refuses a stale row, a missing row and
    /// a malformed fingerprint, so the window cannot widen the blast radius by
    /// asking for the wrong thing.
    ForgetRdpPin {
        host: String,
        port: u16,
        fingerprint: String,
    },
    /// Ask which local folder one RDP profile may redirect. Carries no secret:
    /// the answer is a path the person chose in this profile.
    RdpShareStatus {
        request: u64,
        profile: String,
    },
    /// Record the folder the person just picked in the system dialog. The store
    /// canonicalizes it and refuses a relative path, a missing directory and a
    /// non-RDP profile, so the window can only grant one existing directory to
    /// the profile it is editing.
    SetRdpShare {
        request: u64,
        profile: String,
        root: PathBuf,
    },
    /// Allow listing and reading an existing folder, never changing it.
    SetRdpReadOnlyFolder {
        request: u64,
        profile: String,
        root: PathBuf,
    },
    /// Replace the profile grant with read-only access to this file, never its folder.
    SetRdpFile {
        request: u64,
        profile: String,
        path: PathBuf,
    },
    /// Revoke the grant: no disk reaches the server at the next login.
    ClearRdpShare {
        request: u64,
        profile: String,
    },
    AnswerPassword {
        pane: PaneId,
        answer: SecretText,
    },
    AnswerKeyFile {
        pane: PaneId,
        path: PathBuf,
        /// Exact catalog selection shown at confirmation; None for a manual file.
        saved: Option<Box<keys::KeyEntry>>,
        passphrase: Option<SecretText>,
    },
    /// Disable text sharing for this pane, including automatic retries, not its profile.
    StopRdpText {
        pane: PaneId,
    },
    /// Drop this pane's drive and prevent its return on automatic retries.
    StopRdpDrive {
        pane: PaneId,
    },
    RdpInput {
        pane: PaneId,
        events: Vec<rdp::Input>,
    },
    /// Ask the server to change the desktop size through the Display Control
    /// channel. Only a frame of the new size proves the request took effect.
    RdpResize {
        pane: PaneId,
        width: u16,
        height: u16,
    },
    Input {
        pane: PaneId,
        bytes: Vec<u8>,
    },
    Resize {
        pane: PaneId,
        cols: u16,
        rows: u16,
    },
    Close(PaneId),
    LocalTunnel {
        pane: PaneId,
        remote_port: Option<u16>,
        /// Preferred loopback port. `None` lets the client pick a free one; a
        /// busy port is reported, never silently replaced by another port.
        local_port: Option<u16>,
    },
    /// Starts or stops a loopback SOCKS5 proxy on `pane`'s existing SSH session.
    SocksTunnel {
        pane: PaneId,
        enable: bool,
    },
    ListDir {
        pane: PaneId,
        request: u64,
        path: String,
    },
    Upload {
        pane: PaneId,
        dir: String,
        local: PathBuf,
    },
    Download {
        pane: PaneId,
        dir: String,
        name: String,
        local: PathBuf,
    },
    /// Pause a running transfer or resume its existing private stage.
    PauseTransfer {
        pane: PaneId,
        transfer: u64,
        paused: bool,
    },
    /// Stops one transfer of `pane`. A queued transfer never touches the
    /// network; a running one can stop before publication. A final id is
    /// ignored, so a late cancel can neither restart nor republish it.
    CancelTransfer {
        pane: PaneId,
        transfer: u64,
    },
    /// Delete one entry the user confirmed in a listing. `is_dir` is what the
    /// row showed; the transport refuses when the entry is no longer that type.
    Delete {
        pane: PaneId,
        dir: String,
        name: String,
        is_dir: bool,
    },
    /// Change the permissions of one entry the user saw. `shown` is the whole
    /// mode including type bits, exactly as the row displayed it; the transport
    /// refuses when the server no longer reports that mode. `requested` holds
    /// only the nine permission bits.
    Chmod {
        pane: PaneId,
        dir: String,
        name: String,
        shown: u32,
        requested: u32,
    },
    /// Compare one remote directory with one local folder, name by name. The
    /// request only reads: nothing on either side is created, changed or
    /// deleted, and the answer is a listing comparison, not proof of bytes.
    /// `local` must be an absolute folder inside the user's own tree.
    CompareDirs {
        pane: PaneId,
        request: u64,
        path: String,
        local: PathBuf,
    },
    /// Send the names a comparison reported as existing only locally. This is
    /// the only step of the comparison that writes: every confirmed name is
    /// created anew in `path`, an entry the server already has is refused
    /// instead of replaced, and nothing is ever deleted. `names` is exactly
    /// what the user confirmed, so a name the server gained in between is
    /// refused as a stale preview.
    SyncLocal {
        pane: PaneId,
        request: u64,
        path: String,
        local: PathBuf,
        names: Vec<String>,
    },
}
/// Direction of one file transfer as the pane shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferKind {
    Upload,
    Download,
}
/// Lifecycle of one transfer of a pane's queue. `Cancelled` is not `Failed`:
/// the user stopped it, so no result may be presented as a completed file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferState {
    Queued,
    Running,
    Paused,
    Done,
    Failed,
    Cancelled,
    /// A remote publish may have happened. Do not retry automatically.
    Unconfirmed,
}
impl TransferState {
    /// A transfer in one of these states still occupies the queue and may be
    /// cancelled; the others are final and a late cancel changes nothing.
    pub fn active(self) -> bool {
        matches!(self, Self::Queued | Self::Running | Self::Paused)
    }
}
/// One conflict of a three-version save view: the base range both sides
/// changed plus the lines each side holds for it. Index pairs are half-open
/// ranges of `str::lines()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConflictBlock {
    pub base: (u32, u32),
    pub local: (u32, u32),
    pub remote: (u32, u32),
}
/// The server text a save refused over, with the conflicts against the draft.
/// `truncated` means the texts were too large to compare: no partial list is
/// ever sent, so an empty `blocks` with `truncated` set is "unknown", not "none".
#[derive(Debug)]
pub struct ConflictView {
    pub remote: SecretText,
    pub blocks: Vec<ConflictBlock>,
    pub truncated: bool,
}
pub enum EditorReply {
    /// The server text, with the encoding the file is stored in. The editor shows
    /// it and uses it as the default encoding of the next save.
    Opened {
        text: SecretText,
        encoding: EditorEncoding,
    },
    Checked {
        unchanged: bool,
        conflict: Option<Box<ConflictView>>,
    },
    RecoveryReady {
        path: PathBuf,
    },
    /// The server confirmed the atomic replace; `bytes` is the new length.
    Saved {
        bytes: u64,
        retained: bool,
    },
    Failed(String),
}
/// A single directory snapshot. Never expose legacy or unrelated names to the UI.
#[derive(Default)]
pub struct DraftInventory {
    pub protected: Vec<String>,
    pub legacy: usize,
    pub ignored: usize,
}

impl DraftInventory {
    pub const LIMIT: usize = 32;

    pub fn used(&self) -> usize {
        self.protected.len() + self.legacy
    }
}

/// Saved grants only. The revision is compared by allocation identity, not value.
#[derive(Clone, Default)]
pub struct DriveOverview {
    pub writable: usize,
    pub read_only: usize,
    pub files: usize,
    pub revision: std::sync::Arc<()>,
}

impl DriveOverview {
    pub fn any(&self) -> bool {
        self.writable != 0 || self.read_only != 0 || self.files != 0
    }
}

/// Counts only: loading the overview must not produce any item identities.
pub struct SecurityOverview {
    pub drives: DriveOverview,
    pub ssh_pins: usize,
    pub rdp_pins: usize,
    pub to_remote: usize,
    pub to_local: usize,
    /// The directory may be unavailable even if the book is readable.
    pub drafts_used: Option<usize>,
}

pub enum Event {
    RdpDrivesRevoked {
        request: u64,
        saved: bool,
    },
    RdpTextRevoked {
        request: u64,
        saved: bool,
    },
    SecurityOverview {
        request: u64,
        overview: Option<SecurityOverview>,
    },
    Mux {
        pane: PaneId,
        epoch: u64,
        reply: mux::Reply,
    },
    /// Host metrics state of one SSH pane; `Live` replaces the whole sample.
    Metrics {
        pane: PaneId,
        state: MetricsState,
    },
    Editor {
        pane: PaneId,
        doc: u64,
        reply: EditorReply,
    },
    Jump {
        pane: PaneId,
        step: JumpStep,
        gateway: String,
        target: String,
        fingerprint: Option<String>,
    },
    RdpScreen {
        pane: PaneId,
        screen: rdp::Screen,
    },
    /// A per-pane message from the running desktop that is not a stage change:
    /// a refused resize leaves the session open, so it must not rewrite `Stage`.
    RdpMessage {
        pane: PaneId,
        message: String,
    },
    /// Numbers measured from real frames of one RDP pane. Absent values stay absent:
    /// the UI must show "not measured" instead of a zero.
    RdpMetrics {
        pane: PaneId,
        reading: rdp::metrics::Reading,
    },
    /// Effective policy of this login. Monitor Ready is independent of text availability.
    RdpTextAccess {
        pane: PaneId,
        policy: rdp::clipboard::Policy,
        ready: bool,
    },
    /// Confirmed access for the current desktop of this pane, not a stored grant.
    /// A channel restarting its handshake withdraws the indication with `None`.
    RdpDriveAccess {
        pane: PaneId,
        access: Option<rdp::DriveAccess>,
    },
    /// What the drive channel of one profile's session actually did. The store's
    /// grant says what would be redirected; this says whether the server
    /// confirmed it. `folder` is the grant the session itself used, so a verdict
    /// can never be read as describing a later grant, and `state` carries the
    /// channel's own state name when it did not, so a refusal can be named
    /// instead of guessed.
    RdpDrive {
        profile: String,
        folder: PathBuf,
        state: Option<String>,
    },
    Interchange(interchange::ResultEvent),
    Snapshot(Snapshot),
    /// Persisted pane layout record, delivered once at startup before any session exists.
    Layout(String),
    /// One reply per SaveLayout, distinct from the initial restore record.
    LayoutSaved(bool),
    /// Saved forward rules, delivered at startup and after every save attempt. Empty is
    /// delivered too, so the UI knows the store was read.
    Forwards(String),
    /// No trusted snapshot: disable edits and automatic starts until restart.
    ForwardsUnavailable,
    /// Key list delivered on startup and after every save attempt. Empty is delivered too,
    /// so the UI never writes over a record it has not seen. `None` means the
    /// file exists but could not be read: the list is shown read-only.
    Keys(Option<String>),
    Notice(String),
    State {
        pane: PaneId,
        stage: Stage,
        message: String,
    },
    Trust {
        name_mismatch: bool,
        pane: PaneId,
        host: String,
        port: u16,
        fingerprint: String,
    },
    Password {
        pane: PaneId,
        label: String,
    },
    /// Server-supplied display strings only. Render as plain text; every answer is masked.
    Interactive {
        pane: PaneId,
        round: u64,
        title: String,
        instructions: String,
        fields: Vec<String>,
    },
    Bytes {
        pane: PaneId,
        bytes: Vec<u8>,
    },
    DirectoryError {
        pane: PaneId,
        request: u64,
        message: String,
    },
    Directory {
        pane: PaneId,
        request: u64,
        path: String,
        entries: Vec<Entry>,
    },
    TunnelStatus {
        pane: PaneId,
        ports: Option<(u16, u16)>,
    },
    /// The loopback SOCKS5 port of this pane, or `None` when it is stopped.
    SocksStatus {
        pane: PaneId,
        port: Option<u16>,
    },
    Transfer {
        pane: PaneId,
        message: String,
    },
    /// Stop displaying live transfer controls from a retired SSH connection.
    TransferChannelClosed(PaneId),
    /// Associates the queue id with the exact destination, not a possibly
    /// duplicated remote basename. This is not permission to read the file.
    #[cfg(windows)]
    DownloadTarget {
        pane: PaneId,
        transfer: u64,
        local: PathBuf,
    },
    /// One transfer of this pane changed state: queued, started, or final.
    /// `name` is the remote basename of a download and the local one of an
    /// upload. Only this event may put a transfer row on the pane.
    TransferUpdate {
        pane: PaneId,
        transfer: u64,
        kind: TransferKind,
        name: String,
        state: TransferState,
    },
    /// Bytes of one running transfer, as the transport reports the offset it
    /// has already written. `done` never exceeds `total`; a row must not read
    /// as complete until `TransferUpdate` says `Done`, so `done == total` here
    /// still means "publishing".
    TransferProgress {
        pane: PaneId,
        transfer: u64,
        done: u64,
        total: u64,
        per_second: u64,
        /// Whole seconds left; `None` while the rate is unknown.
        eta_secs: Option<u64>,
    },
    /// One confirmed entry was removed; `dir` is the listing that showed it.
    Deleted {
        pane: PaneId,
        dir: String,
        name: String,
    },
    /// The server confirmed the new permissions of one entry. `mode` is the
    /// value read back from the server, type bits included.
    ModeChanged {
        pane: PaneId,
        dir: String,
        name: String,
        mode: u32,
    },
    /// One listing comparison finished. `lines` covers names both sides
    /// reported; `skipped` counts entries that could not be compared at all
    /// (a name that is not UTF-8 on the local side, or a remote entry that is
    /// neither a file nor a directory), so the row count is never silently
    /// short.
    Compared {
        pane: PaneId,
        request: u64,
        path: String,
        local: String,
        lines: Vec<compare::Line>,
        skipped: usize,
    },
    /// The comparison could not read one of the two sides; nothing was changed.
    CompareFailed {
        pane: PaneId,
        request: u64,
        message: String,
    },
    /// One confirmed synchronisation finished. The counts are what the server
    /// confirmed; `refused` lists every confirmed name that stayed behind with
    /// its reason, so a partial upload is never presented as a full one.
    Synced {
        pane: PaneId,
        request: u64,
        path: String,
        report: sync::Report,
        refused: Vec<(String, sync::Refusal)>,
    },
    /// The confirmation could not be carried out at all (no connection, the
    /// local folder vanished); what was already published stays published and
    /// is reported by the counts of the failing step.
    SyncFailed {
        pane: PaneId,
        request: u64,
        message: String,
    },
    /// Protected names and aggregate counts. A failed read is not an empty profile.
    Drafts(Option<DraftInventory>),
    DraftRecovered(bool),
    /// A complete SSH list or a read failure. Only a revoke has an outcome.
    SshPins {
        rows: Option<Vec<pins::Pin>>,
        revoked: Option<bool>,
    },
    /// Record of every pinned RDP certificate, one row per pin as
    /// [`pins::parse`] reads it. `None` means the store exists but could not be
    /// read: the window shows that instead of an empty list, because "no pins"
    /// and "unreadable pins" need different answers from a person.
    RdpPins(Option<String>),
    /// A valid list exceeds the display budget. Never send a partial record.
    RdpPinsTooLarge,
    /// The folder grant the store holds for one RDP profile. `root` is what the
    /// store kept, never what a window proposed: after a refused write the
    /// event repeats the unchanged value and says why in `error`.
    RdpShare {
        request: u64,
        profile: String,
        root: Option<PathBuf>,
        error: Option<String>,
    },
    /// A confirmed read-only folder is distinct from a normal writable share.
    RdpReadOnlyFolder {
        request: u64,
        profile: String,
        root: PathBuf,
        error: Option<String>,
    },
    /// The persisted permission is for a single file, even if it is now missing.
    RdpFileShare {
        request: u64,
        profile: String,
        path: PathBuf,
        error: Option<String>,
    },
    /// No authoritative value could be read, even after an attempted change.
    RdpShareUnavailable {
        request: u64,
        profile: String,
        error: String,
    },
}
pub mod command_queue;
pub mod compare;
pub mod diagnostics;
pub mod hdrop;
pub mod interchange;
pub mod keys;
pub mod manual_macro;
pub mod mode;
pub mod mux;
pub mod palette;
pub mod pins;
pub mod rdp;
pub mod sync;
pub mod terminal_replies;

// Even non-secret terminal keystrokes/output may contain a password. Log only the kind.
impl fmt::Debug for Command {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Interchange(_) => "Interchange",
            Self::SaveMacro { .. } => "SaveMacro",
            Self::DeleteMacro(_) => "DeleteMacro",
            Self::PlayMacro { .. } => "PlayMacro",
            Self::SaveSettings(_) => "SaveSettings",
            Self::SaveLayout(_) => "SaveLayout",
            Self::SaveForwards(_) => "SaveForwards",
            Self::SaveKeys(_) => "SaveKeys",
            Self::SaveProfile { .. } => "SaveProfile",
            Self::SaveGroup { .. } => "SaveGroup",
            Self::AddDynamicGroup(_) => "AddDynamicGroup",
            Self::RemoveDynamicGroup(_) => "RemoveDynamicGroup",
            Self::SetFavorite { .. } => "SetFavorite",
            Self::DeleteProfile(_) => "DeleteProfile",
            Self::AddFolder(_) => "AddFolder",
            Self::SetFolderTags { .. } => "SetFolderTags",
            Self::RenameFolder { .. } => "RenameFolder",
            Self::DeleteFolder { .. } => "DeleteFolder",
            Self::MoveProfile { .. } => "MoveProfile",
            Self::MoveFolder { .. } => "MoveFolder",
            Self::DuplicateProfile(_) => "DuplicateProfile",
            Self::DuplicateFolder(_) => "DuplicateFolder",
            Self::CreateAccount { .. } => "CreateAccount",
            Self::EditAccount { .. } => "EditAccount",
            Self::DeleteAccount(_) => "DeleteAccount",
            Self::PromoteProfile { .. } => "PromoteProfile",
            Self::OpenLocal { .. } => "OpenLocal",
            Self::Connect { .. } => "Connect",
            Self::ConnectChecked { .. } => "ConnectChecked",
            Self::ConnectPrintOnce { .. } => "ConnectPrintOnce",
            Self::ConnectSoundOnce { .. } => "ConnectSoundOnce",
            Self::ConnectAgent { .. } => "ConnectAgent",
            Self::ConnectInteractive { .. } => "ConnectInteractive",
            Self::AnswerInteractive { .. } => "AnswerInteractive",
            Self::AnswerJump { .. } => "AnswerJump",
            Self::AnswerTrust { .. } => "AnswerTrust",
            Self::AnswerPassword { .. } => "AnswerPassword",
            Self::AnswerKeyFile { .. } => "AnswerKeyFile",
            Self::RdpInput { .. } => "RdpInput",
            Self::StopRdpText { .. } => "StopRdpText",
            Self::StopRdpDrive { .. } => "StopRdpDrive",
            Self::RdpResize { .. } => "RdpResize",
            Self::Mux { .. } => "Mux",
            Self::Input { .. } => "Input",
            Self::Resize { .. } => "Resize",
            Self::Close(_) => "Close",
            Self::LocalTunnel { .. } => "LocalTunnel",
            Self::SocksTunnel { .. } => "SocksTunnel",
            Self::WatchMetrics { .. } => "WatchMetrics",
            Self::ListDir { .. } => "ListDir",
            Self::Upload { .. } => "Upload",
            Self::SaveText { .. } => "SaveText",
            Self::OpenText { .. } => "OpenText",
            Self::CheckText { .. } => "CheckText",
            Self::ForgetText { .. } => "ForgetText",
            Self::Download { .. } => "Download",
            Self::CancelTransfer { .. } => "CancelTransfer",
            Self::PauseTransfer { .. } => "PauseTransfer",
            Self::Delete { .. } => "Delete",
            Self::Chmod { .. } => "Chmod",
            Self::CompareDirs { .. } => "CompareDirs",
            Self::SyncLocal { .. } => "SyncLocal",
            Self::ReadSecurityOverview { .. } => "ReadSecurityOverview",
            Self::RevokeRdpDrives { .. } => "RevokeRdpDrives",
            Self::RevokeRdpText { .. } => "RevokeRdpText",
            Self::ListDrafts => "ListDrafts",
            Self::RecoverDraft { .. } => "RecoverDraft",
            Self::ListSshPins => "ListSshPins",
            Self::ForgetSshPin(_) => "ForgetSshPin",
            Self::ListRdpPins => "ListRdpPins",
            Self::ForgetRdpPin { .. } => "ForgetRdpPin",
            Self::RdpShareStatus { .. } => "RdpShareStatus",
            Self::SetRdpShare { .. } => "SetRdpShare",
            Self::SetRdpReadOnlyFolder { .. } => "SetRdpReadOnlyFolder",
            Self::SetRdpFile { .. } => "SetRdpFile",
            Self::ClearRdpShare { .. } => "ClearRdpShare",
        })
    }
}
impl fmt::Debug for Event {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Interchange(_) => "Interchange",
            Self::Snapshot(_) => "Snapshot",
            Self::Layout(_) => "Layout",
            Self::LayoutSaved(_) => "LayoutSaved",
            Self::Forwards(_) => "Forwards",
            Self::ForwardsUnavailable => "ForwardsUnavailable",
            Self::Keys(_) => "Keys",
            Self::Notice(_) => "Notice",
            Self::State { .. } => "State",
            Self::Jump { .. } => "Jump",
            Self::Trust { .. } => "Trust",
            Self::Password { .. } => "Password",
            Self::Interactive { .. } => "Interactive",
            Self::RdpScreen { .. } => "RdpScreen",
            Self::RdpMessage { .. } => "RdpMessage",
            Self::RdpMetrics { .. } => "RdpMetrics",
            Self::RdpTextAccess { .. } => "RdpTextAccess",
            Self::RdpDriveAccess { .. } => "RdpDriveAccess",
            Self::RdpDrive { .. } => "RdpDrive",
            Self::Mux { .. } => "Mux",
            Self::Bytes { .. } => "Bytes",
            Self::Directory { .. } => "Directory",
            Self::DirectoryError { .. } => "DirectoryError",
            Self::Editor { .. } => "Editor",
            Self::TunnelStatus { .. } => "TunnelStatus",
            Self::SocksStatus { .. } => "SocksStatus",
            Self::Metrics { .. } => "Metrics",
            Self::Transfer { .. } => "Transfer",
            Self::TransferChannelClosed(_) => "TransferChannelClosed",
            #[cfg(windows)]
            Self::DownloadTarget { .. } => "DownloadTarget",
            Self::TransferUpdate { .. } => "TransferUpdate",
            Self::TransferProgress { .. } => "TransferProgress",
            Self::Deleted { .. } => "Deleted",
            Self::ModeChanged { .. } => "ModeChanged",
            Self::Compared { .. } => "Compared",
            Self::CompareFailed { .. } => "CompareFailed",
            Self::Synced { .. } => "Synced",
            Self::SyncFailed { .. } => "SyncFailed",
            Self::SecurityOverview { .. } => "SecurityOverview",
            Self::RdpDrivesRevoked { .. } => "RdpDrivesRevoked",
            Self::RdpTextRevoked { .. } => "RdpTextRevoked",
            Self::Drafts(_) => "Drafts",
            Self::DraftRecovered(_) => "DraftRecovered",
            Self::SshPins { .. } => "SshPins",
            Self::RdpPins(_) => "RdpPins",
            Self::RdpPinsTooLarge => "RdpPinsTooLarge",
            Self::RdpShare { .. } => "RdpShare",
            Self::RdpReadOnlyFolder { .. } => "RdpReadOnlyFolder",
            Self::RdpFileShare { .. } => "RdpFileShare",
            Self::RdpShareUnavailable { .. } => "RdpShareUnavailable",
        })
    }
}
