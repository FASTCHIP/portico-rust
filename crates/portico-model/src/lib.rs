//! Shared display projections and user-initiated commands. No credential reading, sockets or UI here.
use serde::{Deserialize, Serialize};
mod forward;
mod journal;
mod session_icon;
pub use forward::{ForwardError, ForwardKind, ForwardList, ForwardRule};
pub use journal::SessionJournal;
pub use session_icon::SessionIcon;
use std::fmt;
use std::path::PathBuf;
use zeroize::Zeroizing;

/// One identity for the CLI, the desktop and the Windows package manifest.
pub fn build_label() -> String {
    format!(
        "Portico Rust {} ({})",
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
    pub id: String,
    pub host: String,
    pub port: u16,
    pub username: String,
}
impl GatewayRef {
    pub fn from_profile(p: &ProfileMeta) -> Box<Self> {
        Box::new(Self {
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
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    #[serde(default)]
    pub macros: Vec<manual_macro::MacroMeta>,
    pub profiles: Vec<ProfileMeta>,
    pub accounts: Vec<AccountMeta>,
    pub folders: Vec<String>,
    pub settings: Settings,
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
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JumpStep {
    GatewayKey,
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
pub enum Command {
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
    /// Write the draft back over the source. The text never appears in logs.
    SaveText {
        pane: PaneId,
        doc: u64,
        text: SecretText,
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
    SaveProfile {
        draft: ProfileDraft,
        password: PasswordChange,
    },
    /// Save several edited drafts in one all-or-nothing store transaction.
    /// Used by the group-edit dialog; passwords are kept, never replaced.
    SaveGroup {
        drafts: Vec<ProfileDraft>,
    },
    DeleteProfile(String),
    AddFolder(String),
    /// Rename the last segment of an existing folder; child folders and profiles follow.
    RenameFolder {
        path: String,
        name: String,
    },
    /// Remove a folder subtree, including the profiles stored in it, in one transaction.
    DeleteFolder {
        path: String,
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
    DeleteAccount(String),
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
    AnswerPassword {
        pane: PaneId,
        answer: SecretText,
    },
    AnswerKeyFile {
        pane: PaneId,
        path: PathBuf,
        passphrase: Option<SecretText>,
    },
    RdpInput {
        pane: PaneId,
        events: Vec<rdp::Input>,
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
    /// Delete one entry the user confirmed in a listing. `is_dir` is what the
    /// row showed; the transport refuses when the entry is no longer that type.
    Delete {
        pane: PaneId,
        dir: String,
        name: String,
        is_dir: bool,
    },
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
    Opened(SecretText),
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
pub enum Event {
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
    Interchange(interchange::ResultEvent),
    Snapshot(Snapshot),
    /// Persisted pane layout record, delivered once at startup before any session exists.
    Layout(String),
    /// Persisted saved forward rules, delivered once at startup. Empty is
    /// delivered too, so the UI knows the store was read.
    Forwards(String),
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
    /// One confirmed entry was removed; `dir` is the listing that showed it.
    Deleted {
        pane: PaneId,
        dir: String,
        name: String,
    },
}
pub mod command_queue;
pub mod interchange;
pub mod manual_macro;
pub mod palette;
pub mod rdp;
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
            Self::SaveProfile { .. } => "SaveProfile",
            Self::SaveGroup { .. } => "SaveGroup",
            Self::DeleteProfile(_) => "DeleteProfile",
            Self::AddFolder(_) => "AddFolder",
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
            Self::ConnectInteractive { .. } => "ConnectInteractive",
            Self::AnswerInteractive { .. } => "AnswerInteractive",
            Self::AnswerJump { .. } => "AnswerJump",
            Self::AnswerTrust { .. } => "AnswerTrust",
            Self::AnswerPassword { .. } => "AnswerPassword",
            Self::AnswerKeyFile { .. } => "AnswerKeyFile",
            Self::RdpInput { .. } => "RdpInput",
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
            Self::Delete { .. } => "Delete",
        })
    }
}
impl fmt::Debug for Event {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Interchange(_) => "Interchange",
            Self::Snapshot(_) => "Snapshot",
            Self::Layout(_) => "Layout",
            Self::Forwards(_) => "Forwards",
            Self::Notice(_) => "Notice",
            Self::State { .. } => "State",
            Self::Jump { .. } => "Jump",
            Self::Trust { .. } => "Trust",
            Self::Password { .. } => "Password",
            Self::Interactive { .. } => "Interactive",
            Self::RdpScreen { .. } => "RdpScreen",
            Self::Bytes { .. } => "Bytes",
            Self::Directory { .. } => "Directory",
            Self::DirectoryError { .. } => "DirectoryError",
            Self::Editor { .. } => "Editor",
            Self::TunnelStatus { .. } => "TunnelStatus",
            Self::SocksStatus { .. } => "SocksStatus",
            Self::Metrics { .. } => "Metrics",
            Self::Transfer { .. } => "Transfer",
            Self::Deleted { .. } => "Deleted",
        })
    }
}
