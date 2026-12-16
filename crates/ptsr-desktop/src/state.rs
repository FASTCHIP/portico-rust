use crate::app::CommandSink;
use ptsr_model::{
    Command, Entry, Event, Language, PaneId, ProfileMeta, Protocol, Settings, Snapshot, SshLogin,
    Stage,
    command_queue::{MAX_PANES, MAX_RDP_INPUT, RDP_INPUT_CANCELLED, SubmitError},
    interchange::{Operation, ResultEvent},
};
use std::{
    collections::{HashMap, VecDeque},
    sync::mpsc::{Receiver, TryRecvError},
    time::{Duration, Instant},
};

pub(crate) enum RdpOnce {
    Print,
    Sound,
}

mod forwards;
mod history;
mod interactive;
pub(crate) mod keys;
mod layout;
mod local;
pub(crate) mod mux;
mod panes;
mod pins;
mod selection;
mod share;
mod tree;
pub(crate) use forwards::SavedForwards;
pub(crate) use history::{Durations, human_duration};
pub(crate) use keys::{KeyEdit, SavedKeys, short_fingerprint};
#[cfg(all(test, any(unix, windows)))]
pub(crate) use local::linked_test_folder;
pub(crate) use local::{LocalPane, child as local_child, has_windows_path_alias, plain_folder};
pub(crate) use panes::{Group, Split};
pub(crate) use pins::PinnedCerts;
pub(crate) use selection::ClickMods;
pub(crate) use share::{DriveOutcome, RdpDrive, RdpShare};

/// How many last-known session durations the Home view keeps.
const DURATION_LIMIT: usize = ptsr_model::RECENT_LIMIT;

/// A connection that has not been closed yet: which profile it belongs to and
/// how long it has been open. Only a session that reached `Connected` is timed,
/// so a failed attempt never shows up as a "duration".
struct SessionStart {
    profile: String,
    since: Option<Instant>,
}

pub(crate) struct Tab {
    pub id: PaneId,
    pub title: String,
    pub protocol: Option<Protocol>,
    pub stage: Stage,
    pub message: String,
    pub content: Content,
    pub sftp: Sftp,
    pub mux: mux::Panel,
    pub metrics: Option<ptsr_model::MetricsState>,
    /// Changes when SSH retires a transport but reuses this pane for a retry.
    pub ssh_generation: u64,
    /// Content-free session journal; `Some` only after explicit consent.
    pub journal: Option<ptsr_model::SessionJournal>,
    /// This pane's terminal appearance: the saved settings as a base plus the
    /// deviations the user set for this session only.
    pub style: ptsr_terminal::style::SessionStyle,
    interactive: Option<interactive::Login>,
}

/// Saved settings are the base appearance of every new session. A value the
/// interface no longer offers is replaced by the default size, never clamped,
/// so a session never renders a font the user cannot choose.
fn base_appearance(settings: &Settings) -> ptsr_terminal::style::Appearance {
    use ptsr_terminal::style::{Appearance, FONT_SIZES, Theme};
    let theme = match settings.theme {
        ptsr_model::Theme::Light => Theme::Light,
        ptsr_model::Theme::Dark => Theme::Dark,
        ptsr_model::Theme::BlackGreen => Theme::BlackGreen,
    };
    let font_size = if FONT_SIZES.contains(&settings.font_size) {
        settings.font_size
    } else {
        Appearance::default().font_size
    };
    Appearance {
        font_size,
        theme,
        copy_on_select: settings.copy_on_select,
        ..Appearance::default()
    }
}

pub(crate) enum Content {
    Terminal(Box<crate::vt::Terminal>),
    Desktop(crate::rdp_view::Desktop),
    /// A pane restored from a saved layout: it holds no session and renders a
    /// placeholder plus an explicit Connect button until the user asks for one.
    Empty,
}

impl Tab {
    /// The appearance a new or restored pane starts from. Restored panes hold no
    /// session, so they take the current settings as their base.
    fn new_style(settings: &Settings) -> ptsr_terminal::style::SessionStyle {
        ptsr_terminal::style::SessionStyle::new(base_appearance(settings))
    }
    pub fn term_mut(&mut self) -> Option<&mut crate::vt::Terminal> {
        match &mut self.content {
            Content::Terminal(term) => Some(term),
            Content::Desktop(_) | Content::Empty => None,
        }
    }
    pub fn is_searching(&self) -> bool {
        matches!(&self.content, Content::Terminal(term) if term.find.is_some())
    }

    /// Starts a content-free journal for this pane.
    ///
    /// A file is created only when the user consented and `limit_entries` is
    /// non-zero; otherwise `Open(None)` leaves the pane without a journal.
    /// Returns `Ok(false)` when the pane is already recording.
    pub fn start_journal(
        &mut self,
        path: &std::path::Path,
        consent: bool,
        limit_entries: usize,
    ) -> std::io::Result<bool> {
        if self.journal.is_some() {
            return Ok(false);
        }
        self.journal = ptsr_model::SessionJournal::open(path, consent, limit_entries)?;
        Ok(self.journal.is_some())
    }

    /// Closes the journal, if any, with a normalized reason.
    pub fn stop_journal(&mut self, reason: &str) {
        if let Some(journal) = self.journal.as_mut() {
            journal.stop(reason);
            self.journal = None;
        }
    }

    pub fn connected_ssh(&self) -> bool {
        self.stage == Stage::Connected && self.protocol == Some(Protocol::Ssh)
    }
    pub fn can_authenticate(&self) -> bool {
        matches!(self.protocol, Some(Protocol::Ssh | Protocol::Rdp))
            && matches!(self.stage, Stage::Connecting | Stage::Authenticating)
    }
    pub fn ended(&self) -> bool {
        matches!(self.stage, Stage::Closed | Stage::Failed)
    }
}

#[derive(Default)]
pub(crate) struct Sftp {
    pub tunnel_ports: Option<(u16, u16)>,
    /// Loopback SOCKS5 port while the pane's proxy runs.
    pub socks_port: Option<u16>,
    /// Transfers of this pane, oldest first.
    pub transfers: Vec<TransferRow>,
    #[cfg(windows)]
    pub export: Option<crate::explorer::Export>,
    /// The local folder shown beside the remote listing. It belongs to the tab,
    /// not to the server, so a session restart keeps it.
    pub local: LocalPane,
    pub path: String,
    pub address: String,
    /// A blank user edit isn't a new session asking for its initial listing.
    pub address_draft: bool,
    pub entries: Vec<Entry>,
    pub pending: Option<u64>,
    pub deadline: Option<Instant>,
    pub list_error: String,
    pub message: String,
    /// (directory, optional basename); no selection means upload to the root view.
    pub selection: Option<(String, Option<String>)>,
    pub branches: std::collections::BTreeMap<String, Vec<Entry>>,
    pub branch_pending: Option<(u64, String, Instant)>,
    /// Result of the last comparison of the remote folder with the local one.
    /// It describes the folder it compared, so navigating away drops it.
    pub compare: Option<CompareView>,
    /// Request id of a comparison in flight; the button stays disabled and a
    /// second request would only duplicate a read of both folders.
    pub compare_pending: Option<u64>,
    /// Request id of a confirmed synchronisation in flight. A count of rows
    /// that is older than the request it belongs to never reaches the pane.
    pub sync_pending: Option<u64>,
    /// What the last started synchronisation covered: the folder it compared
    /// and the names the person confirmed. Kept only to answer late events.
    pub sync_target: Option<(String, usize)>,
}

/// One finished comparison as the pane shows it: verdicts already in display
/// order, plus a count of entries the comparison could not look at at all.
#[derive(Clone, Default)]
pub(crate) struct CompareView {
    /// The confirmation dialog is valid only for this exact comparison.
    pub request: u64,
    /// The remote folder the comparison read.
    pub path: String,
    /// The local folder it read.
    pub local: String,
    /// Names that were neither a file nor a directory, or were not valid
    /// UTF-8: counted so the row list is never silently short.
    pub skipped: usize,
    pub lines: Vec<ptsr_model::compare::Line>,
    /// The checkbox state; it only filters what is drawn, never the counts.
    pub only_conflicts: bool,
}

impl CompareView {
    pub fn count(&self, verdict: ptsr_model::compare::Verdict) -> usize {
        self.lines.iter().filter(|l| l.verdict == verdict).count()
    }
    /// Names that exist on both sides and cannot be treated as equal. These
    /// are the rows a sync must refuse instead of uploading over.
    pub fn conflicts(&self) -> usize {
        self.lines
            .iter()
            .filter(|l| l.verdict.is_conflict())
            .count()
    }
    /// What the row list currently holds, given the filter.
    pub fn visible(&self) -> impl Iterator<Item = &ptsr_model::compare::Line> {
        self.lines
            .iter()
            .filter(move |l| !self.only_conflicts || l.verdict.is_conflict())
    }
}

/// One row of the pane's transfer list. It exists only because the lane
/// published it: the UI never invents a row or a state.
#[derive(Clone)]
pub(crate) struct TransferRow {
    pub id: u64,
    pub kind: ptsr_model::TransferKind,
    pub name: String,
    pub state: ptsr_model::TransferState,
    /// Last byte count the lane reported for this row; `None` until the
    /// transport has announced a size.
    pub progress: Option<TransferProgress>,
}

/// Bytes and rate of one running transfer, as reported by the transport.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct TransferProgress {
    pub done: u64,
    pub total: u64,
    pub per_second: u64,
    pub eta_secs: Option<u64>,
}

impl Sftp {
    /// Stop accepting responses and drops for the old address, even before Enter.
    pub fn edit_address(&mut self) {
        self.address_draft = true;
        self.pending = None;
        self.deadline = None;
        self.list_error.clear();
        self.path.clear();
        self.entries.clear();
        self.clear_tree();
        self.invalidate_comparison();
    }

    /// `path` still names the previous directory during navigation and after
    /// a failed read. Never use it as the current listing in those states.
    pub fn listing_ready(&self) -> bool {
        self.pending.is_none() && self.list_error.is_empty() && !self.path.is_empty()
    }

    /// Do not compare a directory while a sync is publishing its entries.
    /// Remote paths use '/' even on Windows. Do not resolve '..' through a
    /// possible server-side symlink: wait for completion when in doubt.
    pub fn comparison_ready(&self) -> bool {
        fn parts(path: &str) -> impl Iterator<Item = &str> {
            path.split('/').filter(|s| !s.is_empty() && *s != ".")
        }
        self.listing_ready()
            && self.compare_pending.is_none()
            && (self.sync_pending.is_none()
                || self.sync_target.as_ref().is_some_and(|(target, _)| {
                    target.starts_with('/')
                        && self.path.starts_with('/')
                        && !parts(target).chain(parts(&self.path)).any(|s| s == "..")
                        && !parts(target).eq(parts(&self.path))
                }))
    }

    /// Shared by the sidebar, the confirmation and the final dispatch. A newer
    /// comparison may offer the same name from another local folder.
    pub fn sync_offer(&self, request: u64) -> Option<&CompareView> {
        let view = self.compare.as_ref()?;
        (self.listing_ready()
            && self.compare_pending.is_none()
            && self.sync_pending.is_none()
            && view.request == request
            && view.path == self.path)
            .then_some(view)
    }

    /// A snapshot belongs to both folders. Ignore outstanding reads too, but
    /// keep tracking any upload the user already confirmed.
    pub fn invalidate_comparison(&mut self) {
        self.compare = None;
        self.compare_pending = None;
    }

    /// Forgets everything the server owned and keeps the local folder: the
    /// rows of a dead session must not stay, but a chosen local directory does
    /// not depend on it.
    pub fn reset_remote(&mut self) {
        let local = std::mem::take(&mut self.local);
        *self = Self {
            local,
            ..Self::default()
        };
    }
    fn retire_transfers(&mut self) {
        use ptsr_model::TransferState::*;
        #[cfg(windows)]
        {
            self.export = None;
        }
        for row in &mut self.transfers {
            if row.state.active()
                && let Some(p) = row.progress.as_mut()
            {
                p.per_second = 0;
                p.eta_secs = None;
            }
            row.state = match row.state {
                Queued | Paused => Cancelled,
                Running => Unconfirmed,
                done => done,
            };
        }
    }
    /// Applies one lane event. A repeated id updates its row in place, so the
    /// list never reorders between "queued" and "running"; finished rows are
    /// dropped from the front once the list is longer than the queue limit.
    pub fn apply_transfer(
        &mut self,
        id: u64,
        kind: ptsr_model::TransferKind,
        name: String,
        state: ptsr_model::TransferState,
    ) {
        if let Some(row) = self.transfers.iter_mut().find(|r| r.id == id) {
            use ptsr_model::TransferState::{Paused, Queued, Running};
            // A final result is immutable, even if a duplicate notification
            // arrives late. Running never moves back to waiting.
            if !row.state.active()
                || row.kind != kind
                || (matches!(row.state, Running | Paused) && state == Queued)
            {
                return;
            }
            row.state = state;
            if let Some(p) = row.progress.as_mut()
                && state != Running
            {
                p.eta_secs = None;
                if state != ptsr_model::TransferState::Done {
                    p.per_second = 0;
                }
            }
            if !name.is_empty() {
                row.name = name;
            }
        } else {
            // A retired id must not evict a newer row, nor can a terminal
            // event with no corresponding start create a phantom transfer.
            if !state.active()
                || state == ptsr_model::TransferState::Paused
                || id == 0
                || self.transfers.last().is_some_and(|last| last.id >= id)
            {
                return;
            }
            self.transfers.push(TransferRow {
                id,
                kind,
                name,
                state,
                progress: None,
            });
        }
        const MAX_ROWS: usize = 16;
        while self.transfers.len() > MAX_ROWS {
            match self.transfers.iter().position(|r| !r.state.active()) {
                Some(pos) => {
                    self.transfers.remove(pos);
                }
                // Only active rows left: keep them, the lane refuses more than
                // eight anyway.
                None => break,
            }
        }
    }
    /// Applies one progress sample. A finished row is immutable, so a late
    /// sample can neither revive a cancelled row nor rewrite a done one, and
    /// the byte count never moves backwards.
    pub fn apply_progress(&mut self, id: u64, progress: TransferProgress) {
        let Some(row) = self
            .transfers
            .iter_mut()
            .find(|r| r.id == id && r.state == ptsr_model::TransferState::Running)
        else {
            return;
        };
        let done = if progress.total == 0 {
            progress.done
        } else {
            progress.done.min(progress.total)
        };
        if row.progress.is_some_and(|current| {
            current.done > done || (current.total != 0 && current.total != progress.total)
        }) {
            return;
        }
        let eta_secs = if progress.per_second == 0 || done >= progress.total {
            None
        } else {
            progress.eta_secs
        };
        row.progress = Some(TransferProgress {
            done,
            eta_secs,
            ..progress
        });
    }
}

/// One line under a transfer row: percent, bytes on the destination, speed and
/// time left. `done == total` must not read as complete while the row is still
/// active: the server may not have confirmed publication yet.
pub(crate) fn progress_label(
    progress: &TransferProgress,
    state: ptsr_model::TransferState,
    lang: ptsr_model::Language,
) -> String {
    let done = state == ptsr_model::TransferState::Done;
    // Only a running or finished row has a meaningful rate: a cancelled,
    // failed, queued or lost-link row stopped sending progress, so its last
    // numbers would sit there looking like a transfer that is still moving.
    let moving = matches!(
        state,
        ptsr_model::TransferState::Running | ptsr_model::TransferState::Done
    );
    let mut parts: Vec<String> = Vec::new();
    if progress.total > 0 {
        let mut percent = u64::try_from(
            u128::from(progress.done.min(progress.total)) * 100 / u128::from(progress.total),
        )
        .unwrap_or(100);
        // 100% only when the lane confirmed the file is published.
        if !done {
            percent = percent.min(99);
        }
        parts.push(format!("{percent}%"));
    }
    let bytes = if progress.total > 0 {
        format!(
            "{} {} {}",
            compact_size(progress.done, lang),
            lang.text("из", "of"),
            compact_size(progress.total, lang)
        )
    } else {
        compact_size(progress.done, lang)
    };
    parts.push(bytes);
    if moving && progress.per_second > 0 {
        parts.push(format!(
            "{}/{}",
            compact_size(progress.per_second, lang),
            lang.text("с", "s")
        ));
        if !done
            && progress.done < progress.total
            && let Some(left) = progress.eta_secs.filter(|left| *left > 0)
        {
            parts.push(format!("~{}", compact_eta(left, lang)));
        }
    }
    parts.join(" · ")
}

/// Binary size with one decimal below ten units: `512 Б`, `1.5 КиБ`, `24 КиБ`.
pub(crate) fn compact_size(bytes: u64, lang: ptsr_model::Language) -> String {
    let (scale, unit) = if bytes >= 1 << 30 {
        (1u64 << 30, lang.text("ГиБ", "GiB"))
    } else if bytes >= 1 << 20 {
        (1u64 << 20, lang.text("МиБ", "MiB"))
    } else if bytes >= 1 << 10 {
        (1u64 << 10, lang.text("КиБ", "KiB"))
    } else {
        (1, lang.text("Б", "B"))
    };
    let whole = bytes / scale;
    if scale == 1 || whole >= 10 {
        return format!("{whole} {unit}");
    }
    // One decimal, rounded to nearest, without a trailing `.0`.
    let tenths = ((bytes % scale) * 10 + scale / 2) / scale;
    if tenths == 10 {
        return format!("{} {unit}", whole + 1);
    }
    if tenths == 0 {
        format!("{whole} {unit}")
    } else {
        format!("{whole}.{tenths} {unit}")
    }
}

/// Whole seconds as `8 с`, `2 мин` or `1 ч`, rounded up so a short wait never
/// reads as `0 с`.
fn compact_eta(seconds: u64, lang: ptsr_model::Language) -> String {
    if seconds >= 3600 {
        format!("{} {}", seconds.div_ceil(3600), lang.text("ч", "h"))
    } else if seconds >= 60 {
        format!("{} {}", seconds.div_ceil(60), lang.text("мин", "min"))
    } else {
        format!("{} {}", seconds.max(1), lang.text("с", "s"))
    }
}

pub(crate) enum Challenge {
    Jump {
        pane: PaneId,
        step: ptsr_model::JumpStep,
        gateway: String,
        target: String,
        fingerprint: Option<String>,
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
}
impl Challenge {
    pub fn pane(&self) -> PaneId {
        match self {
            Self::Jump { pane, .. } | Self::Trust { pane, .. } | Self::Password { pane, .. } => {
                *pane
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SecurityChange {
    Text,
    Drives,
}

pub(crate) enum SecurityState {
    Loading(u64),
    Unavailable,
    Ready {
        data: ptsr_model::SecurityOverview,
        targets: Vec<ptsr_model::ProfileMeta>,
        confirming: Option<SecurityChange>,
        stale: bool,
    },
    Saving(u64),
    Revoked(SecurityChange),
    Refused,
}

pub(crate) enum DraftList {
    Loading,
    Unavailable,
    Ready(ptsr_model::DraftInventory),
}

pub(crate) struct Workspace {
    tx: CommandSink,
    rx: Receiver<Event>,
    pub editors: Vec<crate::editor::Editor>,
    pub exchange: crate::exchange::Exchange,
    pub snapshot: Snapshot,
    pub book_epoch: u64,
    pub ready: bool,
    pub offline: bool,
    pub tabs: Vec<Tab>,
    pub groups: Vec<Group>,
    pub active: Option<PaneId>,
    pub selected: Option<String>,
    /// Ordered multi-row selection for the sidebar (Ctrl/Shift click). `selected`
    /// stays the active row so every single-row action keeps working.
    pub selection: selection::Selection,
    pub recent: Vec<String>,
    /// Last-known session duration per profile, shown on Home.
    pub durations: Durations,
    /// Saved SSH forward rules from the profile store, edited in the tunnel
    /// dialog. Nothing is written until the store has delivered its record.
    pub forwards: SavedForwards,
    pub forwards_pending: bool,
    /// Saved SSH key descriptions from the profile store, edited in the key
    /// manager. The record never holds key bytes; nothing is written until the
    /// store has delivered it.
    pub keys: SavedKeys,
    /// Pinned RDP certificates as the store last described them. A record is
    /// requested when the window opens; nothing is written until the person
    /// confirms one revoke.
    pub pins: PinnedCerts,
    pub ssh_pins: PinnedCerts,
    pub ssh_revoked: Option<bool>,
    ssh_pins_pending: bool,
    pub security: SecurityState,
    pub drafts: DraftList,
    // Both read and revoke return an untagged RdpPins event.
    pins_pending: bool,
    /// The folder grant of the RDP profile currently open in the details window.
    /// Requested when the "Local folder" page opens; the login path reads the
    /// same store row, so what is shown here is what a session would redirect.
    pub share: RdpShare,
    /// The measured drive-channel outcome of the last session, per profile. The
    /// grant page shows it next to the folder, because a chosen folder is not
    /// the same thing as a channel the server confirmed.
    pub drive: RdpDrive,
    /// Open connections that are still timing, keyed by pane.
    sessions: HashMap<PaneId, SessionStart>,
    pub notice: String,
    pub challenges: VecDeque<Challenge>,
    pub geometry: (u16, u16),
    /// Last confirmed record, distinct from the one awaiting a reply.
    layout_saved: String,
    layout_pending: Option<String>,
    /// Set by every structural change; the UI frame flushes it through `sync_layout`.
    layout_dirty: bool,
    /// The backend has reported its stored layout. Until then a write could
    /// clobber a record we never read, so nothing is persisted.
    layout_ready: bool,
    /// The saved arrangement is applied at most once per process.
    restored: bool,
    next_id: u64,
    /// Where session journals may be written; `None` disables recording
    /// entirely (for example when the caller has no private directory).
    journal_dir: Option<std::path::PathBuf>,
}

/// Upper bound on journal records for one pane: a runaway session stops itself
/// instead of filling the disk.
const JOURNAL_LIMIT: usize = 4096;

impl Workspace {
    pub fn new(tx: impl Into<CommandSink>, rx: Receiver<Event>) -> Self {
        Self {
            tx: tx.into(),
            rx,
            editors: Vec::new(),
            exchange: crate::exchange::Exchange::default(),
            snapshot: Snapshot::default(),
            book_epoch: 0,
            ready: false,
            offline: false,
            tabs: vec![],
            groups: vec![],
            active: None,
            selected: None,
            selection: selection::Selection::default(),
            recent: vec![],
            durations: Durations::default(),
            forwards: SavedForwards::default(),
            forwards_pending: false,
            keys: SavedKeys::default(),
            pins: PinnedCerts::default(),
            ssh_pins: PinnedCerts::default(),
            ssh_revoked: None,
            ssh_pins_pending: false,
            security: SecurityState::Unavailable,
            drafts: DraftList::Unavailable,
            pins_pending: false,
            share: RdpShare::default(),
            drive: RdpDrive::default(),
            sessions: HashMap::new(),
            notice: String::new(),
            challenges: VecDeque::new(),
            geometry: (80, 24),
            layout_saved: String::new(),
            layout_pending: None,
            layout_dirty: false,
            layout_ready: false,
            restored: false,
            next_id: 0,
            journal_dir: None,
        }
    }

    /// Enables session recording into `dir`. The directory itself is created on
    /// the first journal, so a workspace without recording consent (or without
    /// a private profile directory) never touches the filesystem.
    pub fn set_journal_dir(&mut self, dir: Option<std::path::PathBuf>) {
        self.journal_dir = dir;
    }

    /// Whether this workspace may record a session at all.
    pub fn can_record(&self) -> bool {
        self.journal_dir.is_some()
    }

    /// Starts a content-free journal for `pane`.
    ///
    /// Consent is the caller's: this method is only reachable from the
    /// consent dialog, and the model refuses to create a file without it.
    /// The file name carries the pane and the Unix time, so an existing
    /// journal is never overwritten.
    pub fn start_journal(&mut self, pane: PaneId) -> Result<(), String> {
        let Some(dir) = self.journal_dir.clone() else {
            return Err("Журнал недоступен: нет каталога профиля".into());
        };
        if !self.tab(pane).is_some_and(|tab| tab.connected_ssh()) {
            return Err("Журнал доступен только для активного SSH-терминала".into());
        }
        std::fs::create_dir_all(&dir).map_err(|e| format!("Каталог журнала: {e}"))?;
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let path = dir.join(format!("pane-{pane}-{secs}.journal"));
        let Some(tab) = self.tab_mut(pane) else {
            return Ok(());
        };
        match tab.start_journal(&path, true, JOURNAL_LIMIT) {
            Ok(true) => {
                if let Some(journal) = tab.journal.as_mut() {
                    journal.started();
                }
                Ok(())
            }
            Ok(false) => Err("Запись этой панели уже идёт".into()),
            Err(e) => Err(format!("Журнал не создан: {e}")),
        }
    }

    /// Stops recording for `pane`; the reason is normalized by the model, so
    /// free text never reaches the file.
    pub fn stop_journal(&mut self, pane: PaneId, reason: &str) {
        if let Some(tab) = self.tab_mut(pane) {
            tab.stop_journal(reason);
        }
    }

    /// Whether `pane` is recording right now.
    pub fn recording(&self, pane: PaneId) -> bool {
        self.tab(pane).is_some_and(|tab| tab.journal.is_some())
    }
    fn id(&mut self) -> u64 {
        self.next_id = self
            .next_id
            .checked_add(1)
            .expect("PTSR ID space exhausted");
        self.next_id
    }
    pub fn send(&mut self, command: Command) -> bool {
        let Some(command) = self.route_mux_input(command) else {
            return false;
        };
        if let Command::Resize { pane, cols, rows } = &command
            && let Some(tab) = self.tab_mut(*pane)
            && tab.mux.token != 0
        {
            let epoch = tab.mux.epoch;
            let token = tab.mux.token;
            if let Some(t) = tab.mux.shell.as_mut() {
                t.resize(*cols, *rows);
            }
            if !self.send(Command::Mux {
                pane: *pane,
                epoch,
                request: ptsr_model::mux::Request::Resize {
                    token,
                    cols: *cols,
                    rows: *rows,
                },
            }) {
                return false;
            }
        }
        let interactive_answer = matches!(&command, Command::AnswerInteractive { .. });
        let auth = match &command {
            Command::AnswerJump { pane, .. }
            | Command::AnswerTrust { pane, .. }
            | Command::AnswerPassword { pane, .. }
            | Command::AnswerInteractive { pane, .. }
            | Command::AnswerKeyFile { pane, .. } => Some(*pane),
            _ => None,
        };
        let request = match &command {
            Command::Interchange(
                Operation::Preview { request, .. }
                | Operation::Apply { request, .. }
                | Operation::Export { request, .. },
            ) => Some(*request),
            _ => None,
        };
        let lang = self.snapshot.settings.language;
        let input = match &command {
            Command::Input { pane, bytes } => Some((*pane, bytes.len())),
            _ => None,
        };
        match self.tx.send(command) {
            Ok(()) => {
                if let Some((pane, len)) = input
                    && let Some(tab) = self.tab_mut(pane)
                {
                    // The journal counts bytes, never their content: `input`
                    // takes a length only, so terminal text cannot reach it.
                    if let Some(journal) = tab.journal.as_mut() {
                        journal.input(len);
                    }
                    if let Some(term) = tab.term_mut() {
                        term.count_input(len);
                    }
                }
                return true;
            }
            Err(SubmitError::Disconnected) => self.backend_closed(),
            Err(SubmitError::Busy) => {
                self.notice = lang
                    .text(
                        "Служба занята. Повторите действие.",
                        "Backend busy. Try again.",
                    )
                    .into();
                if let Some(request) = request {
                    // This operation never reached the backend; don't leave a modal waiting.
                    self.exchange.receive(ResultEvent::Rejected {
                        request,
                        message: self.notice.clone(),
                    });
                }
                if let Some(pane) = auth {
                    self.cancel_consumed_answer(pane);
                }
            }
            Err(SubmitError::RdpCancelled(pane)) => {
                let message = lang
                    .text(RDP_INPUT_CANCELLED.0, RDP_INPUT_CANCELLED.1)
                    .to_owned();
                self.notice.clone_from(&message);
                self.event(Event::State {
                    pane,
                    stage: Stage::Failed,
                    message,
                });
            }
            Err(SubmitError::InvalidInput) => {
                if let Some(pane) = auth.filter(|_| interactive_answer) {
                    self.notice = lang
                        .text(
                            "Ответ SSH отклонён: недопустимый формат или размер. Для повтора выберите «SSH: интерактивный вход».",
                            "SSH answer rejected: invalid format or size. To retry, choose ‘SSH: interactive login’.",
                        )
                        .into();
                    self.cancel_consumed_answer(pane);
                } else {
                    self.notice = lang
                        .text("Слишком большой ввод.", "Input too large.")
                        .into();
                }
            }
            Err(SubmitError::PaneClosed) => {}
        }
        false
    }
    fn cancel_consumed_answer(&mut self, pane: PaneId) {
        // The dialog consumed its answer; the mailbox reserves capacity for Close.
        if self.tx.send(Command::Close(pane)).is_err() {
            self.backend_closed();
        } else {
            self.event(Event::State {
                pane,
                stage: Stage::Closed,
                message: self.notice.clone(),
            });
        }
    }
    fn backend_closed(&mut self) {
        self.offline = true;
        self.exchange.disconnected();
        self.challenges.clear();
        for index in 0..self.tabs.len() {
            let tab = &mut self.tabs[index];
            tab.clear_interactive_prompt();
            if !tab.ended() {
                tab.stage = Stage::Failed;
                tab.stop_journal("disconnect");
                tab.sftp.reset_remote();
                if let Content::Desktop(view) = &mut tab.content {
                    *view = Default::default();
                }
                let pane = tab.id;
                self.finish_session(pane);
            }
        }
        self.notice = self
            .snapshot
            .settings
            .language
            .text("Служба отключена.", "Backend disconnected.")
            .into();
    }
    pub fn poll(&mut self) {
        for _ in 0..256 {
            match self.rx.try_recv() {
                Ok(event) => self.event(event),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.backend_closed();
                    break;
                }
            }
        }
        self.expire_lists(Instant::now());
        self.expire_share(Instant::now());
    }
    /// The grant page has exactly one read, and its answer travels on the same
    /// bus as the rest of the window. When that answer never comes the page must
    /// not stay on "Reading the grant…" with every control disabled for the rest
    /// of the session: the request is turned into an answered one that names the
    /// reason, the folder still in effect stays visible, and `Refresh` — which is
    /// enabled again once the page has an answer — asks the store anew.
    pub(crate) fn expire_share(&mut self, now: Instant) -> bool {
        let lang = self.snapshot.settings.language;
        let reason = lang.text(
            "Нет ответа от хранилища. Нажмите «Обновить», чтобы проверить согласие.",
            "No response from the store. Select Refresh to check the grant.",
        );
        self.share.expire(now, reason)
    }
    fn expire_lists(&mut self, now: Instant) {
        let lang = self.snapshot.settings.language;
        for tab in &mut self.tabs {
            if tab
                .sftp
                .branch_pending
                .as_ref()
                .is_some_and(|(_, _, t)| now >= *t)
            {
                tab.sftp.branch_pending = None;
                tab.sftp.message = lang
                    .text(
                        "Папка не ответила. Раскройте её повторно.",
                        "Folder request timed out. Expand it again.",
                    )
                    .into();
            }
            if tab.sftp.deadline.is_some_and(|deadline| now >= deadline) {
                tab.sftp.pending = None;
                tab.sftp.deadline = None;
                tab.sftp.list_error = lang
                    .text(
                        "Сервер не ответил на запрос каталога. Повторите запрос.",
                        "The directory request timed out. Try again.",
                    )
                    .into();
            }
        }
    }
    pub fn tab(&self, id: PaneId) -> Option<&Tab> {
        self.tabs.iter().find(|t| t.id == id)
    }
    pub fn tab_mut(&mut self, id: PaneId) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }
    pub fn active_tab(&self) -> Option<&Tab> {
        self.active.and_then(|id| self.tab(id))
    }
    pub fn profile(&self) -> Option<&ProfileMeta> {
        self.snapshot
            .profiles
            .iter()
            .find(|p| Some(&p.id) == self.selected.as_ref())
    }
    pub fn pick(&mut self, id: &str) {
        self.selected = Some(id.to_owned());
        self.selection.click(&[], id, ClickMods::default());
    }
    /// Ctrl/Shift click over the row order drawn this frame. The active id follows
    /// the click so single-row actions (edit, delete) act on what was pressed.
    pub fn pick_click(&mut self, visible: &[String], id: &str, mods: ClickMods) {
        self.selection.click(visible, id, mods);
        self.selected = self.selection.active().map(str::to_owned);
    }
    /// Drop the whole row selection (folder pick, deletion, Escape).
    pub fn unpick(&mut self) {
        self.selected = None;
        self.selection.clear();
    }
    /// Saved connections covered by the multi-selection, in selection order.
    pub fn selected_profiles(&self) -> Vec<&ProfileMeta> {
        self.selection
            .ids()
            .iter()
            .filter_map(|id| self.snapshot.profiles.iter().find(|p| &p.id == id))
            .collect()
    }
    pub fn connect(&mut self) {
        if let Some(profile) = self
            .profile()
            .cloned()
            .filter(|p| matches!(p.protocol, Protocol::Ssh | Protocol::Rdp))
            && !self.offline
        {
            self.open(Some(profile));
        }
    }
    pub fn confirm_telnet(&mut self, approved: &ProfileMeta) {
        if !self.offline
            && approved.protocol == Protocol::Telnet
            && self
                .snapshot
                .profiles
                .iter()
                .any(|p| p.same_destination(approved))
        {
            // Confirm the displayed endpoint; the Telnet transport never receives credentials.
            self.open(Some(approved.clone()));
        }
    }
    pub fn local(&mut self) {
        if !self.offline {
            self.open(None);
        }
    }
    fn open(&mut self, profile: Option<ProfileMeta>) {
        self.open_with_mode(profile, SshLogin::Standard);
    }
    fn track_session(&mut self, pane: PaneId, profile: &ProfileMeta) {
        history::push_recent(&mut self.recent, &profile.id, DURATION_LIMIT);
        self.sessions.insert(
            pane,
            SessionStart {
                profile: profile.id.clone(),
                since: None,
            },
        );
    }
    fn open_with_mode(&mut self, profile: Option<ProfileMeta>, login: SshLogin) {
        self.open_session(profile, login, None);
    }
    pub fn confirm_rdp_once(&mut self, target: ProfileMeta, once: RdpOnce) {
        if self.offline || target.protocol != Protocol::Rdp || self.profile() != Some(&target) {
            self.notice = self
                .snapshot
                .settings
                .language
                .text(
                    "Назначение изменилось. Подключение отменено.",
                    "Destination changed. Connection cancelled.",
                )
                .into();
            return;
        }
        self.open_session(Some(target), SshLogin::Standard, Some(once));
    }
    fn open_session(
        &mut self,
        profile: Option<ProfileMeta>,
        login: SshLogin,
        once: Option<RdpOnce>,
    ) {
        let Some(pane) = self.spawn_pane(profile.as_ref(), login, once) else {
            return;
        };
        if let Some(target) = &profile {
            self.track_session(pane, target);
        }
        self.groups.push(Group {
            id: pane,
            panes: vec![pane],
            split: Split::One,
            focus: pane,
            target: profile,
            login,
        });
        self.set_active(Some(pane));
        self.layout_dirty = true;
    }
    pub fn set_active(&mut self, next: Option<PaneId>) {
        if self.active != next {
            if let Some(previous) = self.active {
                if let Some(term) = self.tab_mut(previous).and_then(Tab::term_mut) {
                    term.mouse.deactivate();
                }
                self.release_rdp(previous);
            }
            self.active = next;
            self.layout_dirty = true;
        }
    }
    pub fn release_rdp(&mut self, pane: PaneId) {
        if let Some(tab) = self.tab_mut(pane)
            && let Content::Desktop(view) = &mut tab.content
        {
            let events = view.release();
            self.send_rdp(pane, events);
        }
    }
    pub fn send_rdp(&mut self, pane: PaneId, events: Vec<ptsr_model::rdp::Input>) {
        if !self
            .tab(pane)
            .is_some_and(|tab| tab.protocol == Some(Protocol::Rdp) && tab.stage == Stage::Connected)
        {
            return;
        }
        // Bound each packet to the routing contract while preserving release order.
        for chunk in events.chunks(MAX_RDP_INPUT) {
            if !self.send(Command::RdpInput {
                pane,
                events: chunk.to_vec(),
            }) {
                break;
            }
        }
    }
    /// Ask a live session to switch the desktop size through Display Control.
    /// Returns whether the request was handed to the worker at all: a pane that
    /// is not connected has nowhere to send it, and the caller must forget the
    /// size instead of remembering it as asked.
    pub fn send_rdp_resize(&mut self, pane: PaneId, width: u16, height: u16) -> bool {
        if !self
            .tab(pane)
            .is_some_and(|tab| tab.protocol == Some(Protocol::Rdp) && tab.stage == Stage::Connected)
        {
            return false;
        }
        self.send(Command::RdpResize {
            pane,
            width,
            height,
        })
    }
    pub fn reconnect_rdp(&mut self, pane: PaneId) {
        if self.offline
            || self.active != Some(pane)
            || !self
                .tab(pane)
                .is_some_and(|t| t.ended() && t.protocol == Some(Protocol::Rdp))
        {
            return;
        }
        let Some(group_index) = self.groups.iter().position(|g| g.panes.contains(&pane)) else {
            return;
        };
        let Some(target) = self.groups[group_index].target.as_ref() else {
            return;
        };
        let Some(profile) = self
            .snapshot
            .profiles
            .iter()
            .find(|p| p.same_destination(target))
            .cloned()
        else {
            self.notice = self
                .snapshot
                .settings
                .language
                .text(
                    "Профиль RDP изменён или удалён. Выберите профиль в списке.",
                    "The RDP profile changed or was removed. Select the profile in the list.",
                )
                .into();
            return;
        };
        let Some(index) = self.tabs.iter().position(|t| t.id == pane) else {
            return;
        };
        let Some(replacement) = self.queue_tab(Some(&profile), SshLogin::Standard, None) else {
            return;
        };
        // Replace in place only after queue acceptance. Reconnecting a closed
        // desktop needs no extra slot, even in a full workspace.
        let fresh = replacement.id;
        self.set_active(Some(fresh));
        let previous = std::mem::replace(&mut self.tabs[index], replacement);
        self.retire_tab(previous);
        self.track_session(fresh, &profile);
        let group = &mut self.groups[group_index];
        for id in &mut group.panes {
            if *id == pane {
                *id = fresh;
            }
        }
        if group.id == pane {
            group.id = fresh;
        }
        group.focus = fresh;
        group.target = Some(profile);
    }
    pub fn cancel_rdp_login(&mut self, pane: PaneId) {
        if let Some(tab) = self
            .tab_mut(pane)
            .filter(|tab| tab.protocol == Some(Protocol::Rdp) && tab.can_authenticate())
        {
            tab.stage = Stage::Closed;
            self.send(Command::Close(pane));
        }
    }
    fn spawn_pane(
        &mut self,
        profile: Option<&ProfileMeta>,
        login: SshLogin,
        once: Option<RdpOnce>,
    ) -> Option<PaneId> {
        if self.tabs.len() >= MAX_PANES {
            self.notice = self
                .snapshot
                .settings
                .language
                .text("Достигнут предел открытых панелей.", "Too many open panes.")
                .into();
            return None;
        }
        let tab = self.queue_tab(profile, login, once)?;
        let pane = tab.id;
        self.tabs.push(tab);
        Some(pane)
    }
    fn queue_tab(
        &mut self,
        profile: Option<&ProfileMeta>,
        login: SshLogin,
        once: Option<RdpOnce>,
    ) -> Option<Tab> {
        let pane = self.id();
        let (cols, rows) = self.geometry;
        let mut print = None;
        let mut sound = None;
        let command = if let Some(once) = once {
            let target = profile.filter(|p| p.protocol == Protocol::Rdp)?.clone();
            match once {
                RdpOnce::Print => {
                    let (job, rx) = std::sync::mpsc::sync_channel(1);
                    print = Some(crate::rdp_view::PrintJob::Waiting(rx));
                    Command::ConnectPrintOnce {
                        pane,
                        target,
                        cols,
                        rows,
                        job,
                    }
                }
                RdpOnce::Sound => {
                    let feed = ptsr_model::rdp::SoundFeed::default();
                    sound = Some(feed.meter());
                    Command::ConnectSoundOnce {
                        pane,
                        target,
                        cols,
                        rows,
                        feed,
                    }
                }
            }
        } else {
            login.command(profile, pane, cols, rows)
        };
        if !self.send(command) {
            return None;
        }
        Some(Tab {
            id: pane,
            stage: Stage::Connecting,
            title: profile.map(|p| p.name.clone()).unwrap_or_default(),
            protocol: profile.map(|p| p.protocol),
            message: String::new(),
            content: if profile.is_some_and(|p| p.protocol == Protocol::Rdp) {
                let mut desktop = crate::rdp_view::Desktop::default();
                desktop.print = print;
                desktop.sound = sound;
                Content::Desktop(desktop)
            } else {
                Content::Terminal(Box::new(crate::vt::Terminal::new(
                    cols,
                    rows,
                    self.snapshot.settings.history,
                )))
            },
            sftp: Sftp::default(),
            mux: mux::Panel {
                server: profile
                    .map(|p| format!("{}@{}:{}", p.username, p.host, p.port))
                    .unwrap_or_default(),
                ..Default::default()
            },
            metrics: None,
            ssh_generation: 0,
            journal: None,
            style: Tab::new_style(&self.snapshot.settings),
            interactive: (login == SshLogin::Interactive).then(interactive::Login::default),
        })
    }
    // A disconnected tab can outlive the session and even its successor.
    fn finish_session(&mut self, pane: PaneId) {
        if let Some(session) = self.sessions.remove(&pane)
            && let Some(since) = session.since
        {
            self.durations.record(
                &session.profile,
                since.elapsed().as_millis(),
                DURATION_LIMIT,
            );
        }
    }
    fn retire_tab(&mut self, mut tab: Tab) {
        let pane = tab.id;
        tab.stop_journal("disconnect");
        self.finish_session(pane);
        self.challenges.retain(|c| c.pane() != pane);
        if !tab.ended() {
            self.send(Command::Close(pane));
        }
    }
    pub fn close(&mut self, pane: PaneId) {
        let Some(index) = self.tabs.iter().position(|tab| tab.id == pane) else {
            return;
        };
        let tab = self.tabs.remove(index);
        self.retire_tab(tab);
        let mut fallback = None;
        if let Some(g) = self.groups.iter_mut().find(|g| g.panes.contains(&pane)) {
            g.panes.retain(|id| *id != pane);
            if let Some(&first) = g.panes.first() {
                // Layout actions require a live owner, independent of keyboard focus.
                if g.id == pane {
                    g.id = first;
                }
                if g.focus == pane {
                    g.focus = first;
                }
                fallback = Some(g.focus);
            }
        }
        self.groups.retain(|g| !g.panes.is_empty());
        if self.active == Some(pane) {
            self.set_active(fallback.or_else(|| self.groups.last().map(|g| g.focus)));
        }
        self.layout_dirty = true;
    }
    pub fn settings(&mut self, settings: Settings) {
        if self.send(Command::SaveSettings(settings.clone())) {
            self.snapshot.settings = settings;
        }
    }
    /// Applies one edit of the saved tunnel rules and persists the new list.
    ///
    /// The order matters: an unreadable file is never rewritten, and a record
    /// the store has not delivered yet is never replaced by an empty list.
    pub fn forwards_edit(&mut self, edit: crate::forms::ForwardsEdit) {
        use crate::forms::ForwardsEdit;
        let language = self.snapshot.settings.language;
        if !self.forwards.loaded() {
            self.notice = language
                .text(
                    "Хранилище ещё не вернуло список туннелей; изменение не сохранено.",
                    "The store has not delivered the tunnel list yet; nothing was saved.",
                )
                .into();
            return;
        }
        if !self.forwards.readable() {
            self.notice = language
                .text(
                    "Файл сохранённых туннелей не читается: правила не изменяются и не перезаписываются.",
                    "The saved-tunnel file is unreadable: rules are neither changed nor rewritten.",
                )
                .into();
            return;
        }
        if self.forwards_pending {
            return;
        }
        // A connection can reach Connected before the store replies. Only
        // confirmed rules may participate in auto-start, even during a save.
        let mut candidate = self.forwards.clone();
        let missing = |id: &str| {
            format!(
                "{}: {id}",
                language.text("Правило не найдено", "Saved rule not found")
            )
        };
        let result = match edit {
            ForwardsEdit::Add(rule) => candidate.add(rule).map_err(|message| {
                format!(
                    "{}: {message}",
                    language.text("Правило не сохранено", "Saved rule refused")
                )
            }),
            ForwardsEdit::Remove(id) => candidate
                .remove(&id)
                .then_some(())
                .ok_or_else(|| missing(&id)),
            ForwardsEdit::ToggleAuto(id) => {
                let next = candidate.list().get(&id).map(|rule| !rule.auto_start);
                match next {
                    Some(on) if candidate.set_auto_start(&id, on) => Ok(()),
                    _ => Err(missing(&id)),
                }
            }
        };
        if let Err(message) = result {
            self.notice = message;
            return;
        }
        if let Some(text) = candidate.text() {
            // Legacy records can gain a final LF even on a simple toggle.
            let limit = ptsr_model::MAX_FORWARD_RECORD;
            if text.len() > limit {
                self.notice = format!(
                    "{}: {} / {limit} {}.",
                    language.text(
                        "Правила не сохранены: превышен размер списка",
                        "Rules not saved: list size exceeded"
                    ),
                    text.len(),
                    language.text("байт", "bytes")
                );
                return;
            }
            self.forwards_pending = self.send(Command::SaveForwards(text));
        }
    }
    /// Applies one edit of the saved key list and persists the new record.
    ///
    /// Same order as the tunnel dialog: a record the store has not delivered is
    /// never replaced, and an unreadable file is never rewritten. A key entry is
    /// a description only — no key bytes, no agent, no connection.
    pub fn keys_edit(&mut self, edit: KeyEdit) -> bool {
        let language = self.snapshot.settings.language;
        if !self.keys.loaded() {
            self.notice = language
                .text(
                    "Хранилище ещё не вернуло список ключей; изменение не сохранено.",
                    "The store has not delivered the key list yet; nothing was saved.",
                )
                .into();
            return false;
        }
        if !self.keys.readable() {
            self.notice = language
                .text(
                    "Файл сохранённых ключей не читается: записи не изменяются и не перезаписываются.",
                    "The saved-key file is unreadable: entries are neither changed nor rewritten.",
                )
                .into();
            return false;
        }
        let mut candidate = self.keys.clone();
        if let Err(message) = candidate.apply(edit) {
            self.notice = format!(
                "{}: {message}",
                language.text("Ключ не сохранён", "Key entry refused")
            );
            return false;
        }
        let Some(text) = candidate.text() else {
            return false;
        };
        if text.len() > ptsr_model::keys::MAX_KEY_RECORD {
            self.notice = language
                .text("Превышен размер списка ключей.", "Key list is too large.")
                .into();
            return false;
        }
        if !self.send(Command::SaveKeys(text)) {
            self.notice = language
                .text(
                    "Список ключей не отправлен на сохранение.",
                    "Key list was not sent to storage.",
                )
                .into();
            return false;
        }
        // Only Event::Keys may install the committed list. Never enqueue two
        // edits against the same snapshot while the store is still writing.
        self.keys = SavedKeys::default();
        true
    }
    pub fn load_security(&mut self) {
        // Each opening supersedes any read still in flight, even on queue refusal.
        let request = self.id();
        self.security = if self.send(Command::ReadSecurityOverview { request }) {
            SecurityState::Loading(request)
        } else {
            SecurityState::Unavailable
        };
    }

    pub fn revoke_rdp_drives(&mut self) {
        let SecurityState::Ready {
            data,
            confirming: Some(SecurityChange::Drives),
            ..
        } = &self.security
        else {
            return;
        };
        if !data.drives.any() {
            return;
        }
        let expected = data.drives.clone();
        let request = self.id();
        self.security = if self.send(Command::RevokeRdpDrives { request, expected }) {
            SecurityState::Saving(request)
        } else {
            SecurityState::Refused
        };
    }

    pub fn revoke_rdp_text(&mut self) {
        let SecurityState::Ready {
            targets,
            confirming: Some(SecurityChange::Text),
            stale: false,
            ..
        } = &mut self.security
        else {
            return;
        };
        if targets.is_empty() || !self.snapshot.sharing_rdp_text().eq(targets.iter()) {
            self.security = SecurityState::Refused;
            return;
        }
        let expected = std::mem::take(targets);
        let request = self.id();
        self.security = if self.send(Command::RevokeRdpText { request, expected }) {
            SecurityState::Saving(request)
        } else {
            SecurityState::Refused
        };
    }

    pub fn load_drafts(&mut self) -> bool {
        if matches!(self.drafts, DraftList::Loading) {
            return true;
        }
        if !self.send(Command::ListDrafts) {
            return false;
        }
        self.drafts = DraftList::Loading;
        true
    }

    pub fn ssh_pins_load(&mut self) -> bool {
        self.ssh_pins_pending || self.ssh_pins_request(None)
    }
    pub fn ssh_pins_request(&mut self, revoke: Option<ptsr_model::pins::Pin>) -> bool {
        let cmd = revoke.map_or(Command::ListSshPins, Command::ForgetSshPin);
        if self.ssh_pins_pending || !self.send(cmd) {
            return false;
        }
        self.ssh_pins_pending = true;
        self.ssh_pins = PinnedCerts::default();
        self.ssh_revoked = None;
        true
    }
    /// Ask the backend what is pinned. The answer arrives as `Event::RdpPins`;
    /// the rows on screen never come from anything else.
    pub fn pins_load(&mut self) -> bool {
        // Reopening while a reply is in flight joins the same read.
        self.pins_pending || self.pins_request(Command::ListRdpPins)
    }
    /// Propose one revoke. The store decides: a stale row, a missing row or a
    /// malformed fingerprint is refused and the refreshed list shows why.
    pub fn pins_forget(&mut self, host: String, port: u16, fingerprint: String) -> bool {
        self.pins_request(Command::ForgetRdpPin {
            host,
            port,
            fingerprint,
        })
    }
    fn pins_request(&mut self, command: Command) -> bool {
        if self.pins_pending || !self.send(command) {
            return false;
        }
        self.pins_pending = true;
        self.pins = PinnedCerts::default();
        true
    }
    /// Ask which folder this profile may redirect. The answer arrives as
    /// `Event::RdpShare`; until then the page shows that it is reading, not the
    /// previous profile's folder. A request for the profile whose answer is
    /// still out is refused instead of queued: the backend would answer both,
    /// and the older answer could then win over the newer one.
    pub fn share_load(&mut self, profile: String) -> bool {
        self.share_request(profile, |profile, request| Command::RdpShareStatus {
            request,
            profile,
        })
    }
    /// Propose the folder the person just picked. The store canonicalizes it and
    /// may refuse; the answer replaces what the page shows either way.
    pub fn share_set(&mut self, profile: String, root: std::path::PathBuf) -> bool {
        self.share_request(profile, |profile, request| Command::SetRdpShare {
            request,
            profile,
            root,
        })
    }
    pub fn share_read_only_folder(&mut self, profile: String, root: std::path::PathBuf) -> bool {
        self.share_request(profile, |profile, request| Command::SetRdpReadOnlyFolder {
            request,
            profile,
            root,
        })
    }
    /// Replace the profile grant with read-only access to one file.
    pub fn share_file(&mut self, profile: String, path: std::path::PathBuf) -> bool {
        self.share_request(profile, |profile, request| Command::SetRdpFile {
            profile,
            request,
            path,
        })
    }

    pub fn share_clear(&mut self, profile: String) -> bool {
        self.share_request(profile, |profile, request| Command::ClearRdpShare {
            request,
            profile,
        })
    }
    /// A rejected send must restore the previous expectation, including its ID.
    fn share_request(
        &mut self,
        profile: String,
        command: impl FnOnce(String, u64) -> Command,
    ) -> bool {
        let previous = self.share.clone();
        let request = self.id();
        if !self.share.begin(profile.clone(), request) {
            return false;
        }
        if self.send(command(profile, request)) {
            true
        } else {
            self.share = previous;
            false
        }
    }
    pub fn list(&mut self, pane: PaneId, path: String) {
        if !self.tab(pane).is_some_and(Tab::connected_ssh) || path.trim().is_empty() {
            return;
        }
        let request = self.id();
        if self.send(Command::ListDir {
            pane,
            request,
            path: path.clone(),
        }) && let Some(tab) = self.tab_mut(pane)
        {
            tab.sftp.pending = Some(request);
            tab.sftp.deadline = Some(Instant::now() + Duration::from_secs(30));
            tab.sftp.list_error.clear();
            tab.sftp.address = path;
            tab.sftp.address_draft = false;
            tab.sftp.entries.clear();
            tab.sftp.clear_tree();
            tab.sftp.message.clear();
            tab.sftp.invalidate_comparison();
        }
    }
    /// Starts one read-only comparison of the pane's remote folder with the
    /// local folder. Nothing is created, written or deleted on either side; a
    /// pane that is not connected, has no remote folder, or already has a
    /// comparison in flight refuses the request instead of queueing a duplicate.
    pub fn compare_dirs(&mut self, pane: PaneId, local: std::path::PathBuf) -> bool {
        let Some(tab) = self.tab(pane) else {
            return false;
        };
        if !tab.connected_ssh() || !tab.sftp.comparison_ready() {
            return false;
        }
        let path = tab.sftp.path.clone();
        let request = self.id();
        if !self.send(Command::CompareDirs {
            pane,
            request,
            path,
            local,
        }) {
            return false;
        }
        if let Some(tab) = self.tab_mut(pane) {
            tab.sftp.compare_pending = Some(request);
            tab.sftp.message.clear();
        }
        true
    }
    /// Sends the names the person confirmed after a comparison. Only a pane
    /// that is connected, has a finished comparison for the folder it shows
    /// and no synchronisation in flight may start one, and only names the
    /// comparison itself reported as existing only locally are accepted: a row
    /// the pane never showed cannot be sent, and a conflict row never is.
    pub fn sync_local(&mut self, pane: PaneId, comparison: u64, names: Vec<String>) -> bool {
        let Some(tab) = self.tab(pane) else {
            return false;
        };
        if !tab.connected_ssh() {
            return false;
        }
        let Some(view) = tab.sftp.sync_offer(comparison) else {
            return false;
        };
        // Consume each exact offer once, in selection order, without rescanning
        // the whole directory or cloning the comparison's strings.
        let mut offered: std::collections::HashSet<_> = view
            .lines
            .iter()
            .filter(|line| line.verdict == ptsr_model::compare::Verdict::OnlyLocal)
            .map(|line| line.name.as_str())
            .collect();
        let mut confirmed = names;
        confirmed.retain(|name| offered.remove(name.as_str()));
        if confirmed.is_empty() {
            return false;
        }
        let path = tab.sftp.path.clone();
        let local = std::path::PathBuf::from(view.local.clone());
        let count = confirmed.len();
        let request = self.id();
        if !self.send(Command::SyncLocal {
            pane,
            request,
            path: path.clone(),
            local,
            names: confirmed,
        }) {
            return false;
        }
        if let Some(tab) = self.tab_mut(pane) {
            tab.sftp.sync_pending = Some(request);
            tab.sftp.sync_target = Some((path, count));
            tab.sftp.message.clear();
        }
        true
    }
    pub fn open_editor(&mut self, pane: PaneId, path: String) {
        if let Some(ed) = self
            .editors
            .iter_mut()
            .find(|ed| ed.pane == pane && ed.path == path)
        {
            ed.bring_back();
            return;
        }
        if self.editors.len() >= ptsr_model::MAX_EDITOR_DOCUMENTS {
            self.notice = self
                .snapshot
                .settings
                .language
                .text(
                    "Открыто 8 редакторов. Закройте одно окно.",
                    "8 editors are open. Close one window.",
                )
                .into();
            return;
        }
        if !self.tab(pane).is_some_and(Tab::connected_ssh) {
            return;
        }
        let doc = self.id();
        if self.send(Command::OpenText {
            pane,
            doc,
            path: path.clone(),
        }) {
            self.editors
                .push(crate::editor::Editor::new(pane, doc, path));
        }
    }
    pub fn event(&mut self, event: Event) {
        match event {
            Event::Mux { pane, epoch, reply } => self.mux_event(pane, epoch, reply),
            Event::Editor { pane, doc, reply } => {
                if let Some(ed) = self
                    .editors
                    .iter_mut()
                    .find(|e| e.pane == pane && e.doc == doc)
                {
                    ed.receive(reply, self.snapshot.settings.language);
                }
            }
            Event::Interchange(result) => self.exchange.receive(result),
            Event::Layout(text) => {
                if !self.restored {
                    if !text.is_empty() && layout::decode(&text).is_none() {
                        self.restored = true;
                        self.notice = self
                            .snapshot
                            .settings
                            .language
                            .text(
                                "Неизвестный формат раскладки. Автосохранение раскладки отключено.",
                                "Unknown layout format. Layout autosave is disabled.",
                            )
                            .into();
                        return;
                    }
                    self.layout_ready = true;
                    self.layout_saved.clone_from(&text);
                    self.restore_layout(&text);
                }
            }
            Event::LayoutSaved(saved) => {
                // The controller replies in order. Never clear a newer edit here.
                if let Some(record) = self.layout_pending.take().filter(|_| saved) {
                    self.layout_saved = record;
                }
            }
            // Never install a proposed rule list before the store replies.
            Event::Forwards(text) => {
                self.forwards_pending = false;
                self.forwards = SavedForwards::load(&text);
            }
            Event::ForwardsUnavailable => {
                self.forwards_pending = false;
                self.forwards = SavedForwards::unavailable();
            }
            // The saved key descriptions arrive once at startup, empty included.
            Event::Keys(text) => self.keys = SavedKeys::load(text.as_deref()),
            Event::SecurityOverview { request, overview } => {
                if matches!(self.security, SecurityState::Loading(id) if id == request) {
                    self.security = overview.map_or(SecurityState::Unavailable, |data| {
                        // Freeze the book behind the counts, not a later selection at Confirm.
                        let targets: Vec<_> = self.snapshot.sharing_rdp_text().cloned().collect();
                        let stale = data.to_remote
                            != targets
                                .iter()
                                .filter(|p| p.rdp_options.clipboard.to_remote)
                                .count()
                            || data.to_local
                                != targets
                                    .iter()
                                    .filter(|p| p.rdp_options.clipboard.to_local)
                                    .count();
                        SecurityState::Ready {
                            data,
                            targets,
                            confirming: None,
                            stale,
                        }
                    });
                }
            }
            Event::RdpDrivesRevoked { request, saved } => {
                if matches!(self.security, SecurityState::Saving(id) if id == request) {
                    self.security = if saved {
                        SecurityState::Revoked(SecurityChange::Drives)
                    } else {
                        SecurityState::Refused
                    };
                }
            }
            Event::RdpTextRevoked { request, saved } => {
                if matches!(self.security, SecurityState::Saving(id) if id == request) {
                    self.security = if saved {
                        SecurityState::Revoked(SecurityChange::Text)
                    } else {
                        SecurityState::Refused
                    };
                }
            }
            Event::Drafts(rows) => {
                self.drafts = rows.map_or(DraftList::Unavailable, DraftList::Ready);
            }
            Event::DraftRecovered(saved) => {
                let lang = self.snapshot.settings.language;
                self.notice = if saved {
                    lang.text(
                        "Черновик сохранён в новом файле.",
                        "Draft saved to a new file.",
                    )
                } else {
                    lang.text(
                        "Черновик не сохранён. Проверьте копию и выберите новое имя файла.",
                        "Draft not saved. Check the copy and choose a new file name.",
                    )
                }
                .into();
            }
            // Pinned certificates arrive when the security window asks and again
            // after every revoke attempt, so the list is always the store's own.
            Event::SshPins { rows, revoked } => {
                self.ssh_pins_pending = false;
                self.ssh_pins = PinnedCerts::ssh(rows);
                self.ssh_revoked = revoked;
            }
            Event::RdpPinsTooLarge => {
                self.pins_pending = false;
                self.pins = PinnedCerts::oversized();
            }
            Event::RdpPins(text) => {
                self.pins_pending = false;
                self.pins = PinnedCerts::load(text.as_deref());
            }
            // The folder grant arrives only as the store's own answer; a write
            // that was refused comes back with the unchanged value and a reason.
            Event::RdpShare {
                request,
                profile,
                root,
                error,
            } => {
                self.share.accept(request, profile, root, error);
            }
            Event::RdpFileShare {
                request,
                profile,
                path,
                error,
            } => {
                if self.share.accept(request, profile, Some(path), error) {
                    self.share.access = Some(ptsr_model::rdp::DriveAccess::SingleFile);
                }
            }
            Event::RdpReadOnlyFolder {
                request,
                profile,
                root,
                error,
            } => {
                if self.share.accept(request, profile, Some(root), error) {
                    self.share.access = Some(ptsr_model::rdp::DriveAccess::ReadOnlyFolder);
                }
            }
            Event::RdpShareUnavailable {
                request,
                profile,
                error,
            } => {
                self.share.unavailable(request, &profile, error);
            }
            Event::Snapshot(snapshot) => {
                self.book_epoch = self.book_epoch.wrapping_add(1);
                // Only seed Home on startup. A later book edit must not roll
                // back newer durations or reorder tabs opened in this run.
                if !self.ready {
                    for (id, ms) in snapshot.recent.iter().rev() {
                        history::push_recent(&mut self.recent, id, DURATION_LIMIT);
                        self.durations.record(id, u128::from(*ms), DURATION_LIMIT);
                    }
                }
                if let SecurityState::Ready { targets, stale, .. } = &mut self.security {
                    *stale |= !snapshot.sharing_rdp_text().eq(targets.iter());
                }
                self.snapshot = snapshot;
                self.ready = true;
                // Deleted rows leave the multi-selection; a profile that vanished
                // must never stay in a batch that is about to be saved.
                let ids: std::collections::HashSet<&str> = self
                    .snapshot
                    .profiles
                    .iter()
                    .map(|p| p.id.as_str())
                    .collect();
                self.selection.retain(|id| ids.contains(id));
                self.selected = self.selection.active().map(str::to_owned);
                self.recent.retain(|id| ids.contains(id.as_str()));
                // A live tab may outlast its profile. Never attach its duration
                // to a new profile that happens to reuse the same ID.
                self.sessions
                    .retain(|_, start| ids.contains(start.profile.as_str()));
                self.durations.retain(|id| ids.contains(id));
            }
            Event::Metrics { pane, state } => {
                if let Some(tab) = self
                    .tab_mut(pane)
                    .filter(|tab| tab.connected_ssh() && tab.metrics.is_some())
                {
                    tab.metrics = Some(state);
                }
            }
            Event::Notice(message) => self.notice = message,
            Event::State {
                pane,
                stage,
                message,
            } => {
                let mut reached_connected = false;
                if let Some(tab) = self.tab_mut(pane).filter(|tab| {
                    !tab.ended()
                        && (tab.stage != Stage::Connected
                            // RDP publishes Connecting after the old session exits.
                            // SSH retires its transport via TransferChannelClosed.
                            || (tab.protocol == Some(Protocol::Rdp) && stage == Stage::Connecting)
                            || matches!(stage, Stage::Closed | Stage::Failed | Stage::Connected))
                }) {
                    if stage != Stage::Connected {
                        tab.mux_reset();
                    }
                    // The next Connected may be rendered before its RdpScreen arrives.
                    if stage == Stage::Connecting
                        && let Content::Desktop(view) = &mut tab.content
                    {
                        if tab.stage == Stage::Connected {
                            view.sound = None;
                        }
                        view.detach();
                    }
                    tab.stage = stage;
                    tab.message = message;
                    reached_connected = stage == Stage::Connected;
                    if tab.ended() || tab.stage == Stage::Connected {
                        tab.clear_interactive_prompt();
                        self.challenges.retain(|c| c.pane() != pane);
                    }
                    if let Some(tab) = self.tab_mut(pane).filter(|tab| tab.ended()) {
                        tab.stop_journal("disconnect");
                        tab.sftp.reset_remote();
                        tab.metrics = Some(ptsr_model::MetricsState::Ended);
                        if let Content::Desktop(view) = &mut tab.content {
                            *view = Default::default();
                        }
                        self.finish_session(pane);
                    }
                }
                if reached_connected && let Some(session) = self.sessions.get_mut(&pane) {
                    // Timing starts at the first real connection, not at the
                    // request: a refused attempt teaches nothing about a session.
                    session.since.get_or_insert_with(Instant::now);
                }
                if reached_connected {
                    // Saved rules marked for auto-start ride this connection.
                    // The transport runs one local tunnel and one SOCKS proxy
                    // per pane, so the list yields at most one command each.
                    for command in self.forwards.autostart(pane) {
                        self.send(command);
                    }
                }
            }
            Event::Jump {
                pane,
                step,
                gateway,
                target,
                fingerprint,
            } => {
                if self.tab(pane).is_some_and(Tab::can_authenticate)
                    && !self.challenges.iter().any(|c| c.pane() == pane)
                {
                    self.challenges.push_back(Challenge::Jump {
                        pane,
                        step,
                        gateway,
                        target,
                        fingerprint,
                    });
                }
            }
            Event::Trust {
                name_mismatch,
                pane,
                host,
                port,
                fingerprint,
            } => {
                if self.tab(pane).is_some_and(Tab::can_authenticate)
                    && !self
                        .challenges
                        .iter()
                        .any(|c| matches!(c, Challenge::Trust { pane: p, .. } if *p == pane))
                {
                    self.challenges.push_back(Challenge::Trust {
                        name_mismatch,
                        pane,
                        host,
                        port,
                        fingerprint,
                    });
                }
            }
            Event::Password { pane, label } => {
                if self
                    .tab(pane)
                    .is_some_and(|tab| tab.can_authenticate() && tab.interactive.is_none())
                    && !self.challenges.iter().any(|c| c.pane() == pane)
                {
                    self.challenges
                        .push_back(Challenge::Password { pane, label });
                }
            }
            Event::Interactive {
                pane,
                round,
                title,
                instructions,
                fields,
            } => {
                self.receive_interactive(pane, round, title, instructions, fields);
            }
            Event::RdpScreen { pane, screen } => {
                if let Some(tab) = self.tab_mut(pane).filter(|tab| !tab.ended())
                    && let Content::Desktop(view) = &mut tab.content
                {
                    view.attach(screen);
                }
            }
            // A refused resize keeps the session alive: report it on the pane
            // without touching `Stage`.
            Event::RdpMessage { pane, message } => {
                if let Some(tab) = self.tab_mut(pane).filter(|tab| !tab.ended()) {
                    tab.message = message;
                }
            }
            Event::RdpTextAccess {
                pane,
                policy,
                ready,
            } => {
                if let Some(tab) = self
                    .tab_mut(pane)
                    .filter(|tab| tab.stage == Stage::Connected)
                    && let Content::Desktop(view) = &mut tab.content
                {
                    view.set_text_access(policy, ready);
                }
            }
            Event::RdpDriveAccess { pane, access } => {
                if let Some(tab) = self
                    .tab_mut(pane)
                    .filter(|tab| tab.stage == Stage::Connected)
                    && let Content::Desktop(view) = &mut tab.content
                {
                    view.set_drive_access(access);
                }
            }
            // The drive channel's own verdict, keyed by profile so the grant page
            // can show it without asking the session again.
            Event::RdpDrive {
                profile,
                folder,
                state,
            } => self.drive.record(profile, folder, state),
            // Measured numbers of a live desktop: a later reading replaces an
            // older one, and an absent value never becomes a zero.
            Event::RdpMetrics { pane, reading } => {
                if let Some(tab) = self.tab_mut(pane).filter(|tab| !tab.ended())
                    && let Content::Desktop(view) = &mut tab.content
                {
                    view.measure(reading);
                }
            }
            Event::Bytes { pane, bytes } => {
                if let Some(tab) = self
                    .tab_mut(pane)
                    .filter(|tab| tab.interactive.is_none() || tab.stage == Stage::Connected)
                {
                    let live = !tab.ended();
                    if let Some(journal) = tab.journal.as_mut() {
                        journal.output(bytes.len());
                    }
                    let answer = if let Some(shell) = tab.mux.shell.as_mut() {
                        shell.process(&bytes)
                    } else if let Some(term) = tab.term_mut() {
                        term.process(&bytes)
                    } else {
                        return;
                    };
                    if live && !answer.is_empty() {
                        // A primary VT query must never be redirected to the visible client.
                        let _ = self.tx.send(Command::Input {
                            pane,
                            bytes: answer,
                        });
                    }
                }
            }
            Event::Directory {
                pane,
                request,
                path,
                entries,
            } => {
                let lang = self.snapshot.settings.language;
                if let Some(t) = self
                    .tab_mut(pane)
                    .filter(|t| t.connected_ssh() && t.sftp.waiting_branch(request))
                {
                    t.sftp.finish_branch(request, &path, entries, lang);
                    return;
                }
                if let Some(tab) = self
                    .tab_mut(pane)
                    .filter(|t| t.connected_ssh() && t.sftp.pending == Some(request))
                {
                    tab.sftp.pending = None;
                    tab.sftp.deadline = None;
                    tab.sftp.address.clone_from(&path);
                    tab.sftp.path = path;
                    tab.sftp.entries = entries;
                }
            }
            Event::DirectoryError {
                pane,
                request,
                message,
            } => {
                let lang = self.snapshot.settings.language;
                if let Some(t) = self
                    .tab_mut(pane)
                    .filter(|t| t.connected_ssh() && t.sftp.waiting_branch(request))
                {
                    t.sftp.branch_pending = None;
                    t.sftp.message = if message.is_empty() {
                        lang.text("Папка недоступна.", "Folder unavailable.").into()
                    } else {
                        message
                    };
                    return;
                }
                if let Some(tab) = self
                    .tab_mut(pane)
                    .filter(|t| t.connected_ssh() && t.sftp.pending == Some(request))
                {
                    tab.sftp.pending = None;
                    tab.sftp.deadline = None;
                    tab.sftp.list_error = if message.trim().is_empty() {
                        lang.text("Не удалось открыть каталог.", "Could not open directory.")
                            .into()
                    } else {
                        message
                    };
                }
            }
            Event::Compared {
                pane,
                request,
                path,
                local,
                mut lines,
                skipped,
            } => {
                let Some(tab) = self.tab_mut(pane) else {
                    return;
                };
                // A result for a request the pane is not waiting for describes
                // a folder it may have already left: dropping it is the only
                // honest option, because its names are no longer shown.
                if !tab.connected_ssh() || tab.sftp.compare_pending != Some(request) {
                    return;
                }
                tab.sftp.compare_pending = None;
                ptsr_model::compare::order(&mut lines);
                let keep_filter = tab
                    .sftp
                    .compare
                    .as_ref()
                    .is_some_and(|c| c.only_conflicts && c.path == path && c.local == local);
                tab.sftp.compare = Some(CompareView {
                    request,
                    path,
                    local,
                    skipped,
                    lines,
                    only_conflicts: keep_filter,
                });
            }
            Event::CompareFailed {
                pane,
                request,
                message,
            } => {
                let lang = self.snapshot.settings.language;
                let Some(tab) = self.tab_mut(pane) else {
                    return;
                };
                if tab.sftp.compare_pending != Some(request) {
                    return;
                }
                tab.sftp.compare_pending = None;
                // A failed refresh must not re-enable an earlier confirmation.
                tab.sftp.compare = None;
                tab.sftp.message = if message.trim().is_empty() {
                    lang.text("Сравнение не удалось.", "The comparison failed.")
                        .into()
                } else {
                    message
                };
            }
            Event::TunnelStatus { pane, ports } => {
                if let Some(tab) = self.tab_mut(pane).filter(|t| t.connected_ssh()) {
                    tab.sftp.tunnel_ports = ports;
                }
            }
            Event::Synced {
                pane,
                request,
                path,
                report,
                refused,
            } => {
                let lang = self.snapshot.settings.language;
                let Some(tab) = self.tab_mut(pane) else {
                    return;
                };
                // A count for a request this pane is not running describes a
                // confirmation that is already over: it must not overwrite the
                // answer of the run the person is actually waiting for.
                if tab.sftp.sync_pending != Some(request) {
                    return;
                }
                tab.sftp.sync_pending = None;
                tab.sftp.sync_target = None;
                let text = if refused.is_empty() {
                    format!(
                        "{}: {} {}, {} {}, {} {}",
                        lang.text("Синхронизировано", "Synchronised"),
                        report.files,
                        lang.text("файлов", "files"),
                        report.dirs,
                        lang.text("папок", "folders"),
                        report.bytes,
                        lang.text("байт", "bytes")
                    )
                } else {
                    // An empty file or directory still counts as a creation.
                    let outcome = if report.files == 0 && report.dirs == 0 {
                        lang.text("Не отправлено", "Not uploaded")
                    } else {
                        lang.text("Отправлено частично", "Partly uploaded")
                    };
                    let (name, reason) = (&refused[0].0, refused[0].1);
                    format!(
                        "{outcome}: {} {}, {} {}, {} {} · {} {} ({name}: {reason:?})",
                        report.files,
                        lang.text("файлов", "files"),
                        report.dirs,
                        lang.text("папок", "folders"),
                        report.bytes,
                        lang.text("байт", "bytes"),
                        refused.len(),
                        lang.text("отказов", "refused")
                    )
                };
                // The listing would otherwise still show the folder as it was
                // before the upload. A refresh replaces the comparison, because
                // its snapshot is now out of date by definition.
                if tab.sftp.listing_ready() && path == tab.sftp.path {
                    self.refresh_dir(pane, path);
                }
                if let Some(tab) = self.tab_mut(pane) {
                    tab.sftp.message = text;
                }
            }
            Event::SyncFailed {
                pane,
                request,
                message,
            } => {
                let lang = self.snapshot.settings.language;
                let Some(tab) = self.tab_mut(pane) else {
                    return;
                };
                if tab.sftp.sync_pending != Some(request) {
                    return;
                }
                tab.sftp.sync_pending = None;
                // A previous step (even just mkdir) may already have succeeded.
                // Retire this snapshot, never replay the write or undo navigation.
                if let Some((path, _)) = tab.sftp.sync_target.take()
                    && tab.sftp.listing_ready()
                    && tab.sftp.path == path
                {
                    self.refresh_dir(pane, path);
                }
                let Some(tab) = self.tab_mut(pane) else {
                    return;
                };
                tab.sftp.message = if message.trim().is_empty() {
                    lang.text("Синхронизация не удалась.", "The synchronisation failed.")
                        .into()
                } else {
                    message
                };
            }
            Event::SocksStatus { pane, port } => {
                if let Some(tab) = self.tab_mut(pane).filter(|t| t.connected_ssh()) {
                    tab.sftp.socks_port = port;
                }
            }
            Event::Transfer { pane, message } => {
                if let Some(tab) = self.tab_mut(pane).filter(|t| t.connected_ssh()) {
                    tab.sftp.message = message;
                }
            }
            #[cfg(windows)]
            Event::DownloadTarget {
                pane,
                transfer,
                local,
            } => {
                if let Some(tab) = self.tab_mut(pane).filter(|t| t.connected_ssh())
                    && let Some(export) = &mut tab.sftp.export
                {
                    export.bind(transfer, &local, &tab.sftp.transfers);
                }
            }
            Event::TransferChannelClosed(pane) => {
                if let Some(tab) = self.tab_mut(pane) {
                    tab.sftp.retire_transfers();
                    // The SSH worker retires the old transport before announcing
                    // a retry. Only then may this pane accept login prompts again.
                    if tab.connected_ssh() {
                        // A retry reuses the pane, not the user's recording consent.
                        tab.stop_journal("disconnect");
                        tab.ssh_generation = tab.ssh_generation.wrapping_add(1);
                        tab.metrics = None;
                        tab.stage = Stage::Connecting;
                        tab.message.clear();
                        tab.mux_reset();
                        // A new PTY can be connected before the next frame. Never
                        // carry an unfinished paste or selection into that session.
                        if let Some(term) = tab.term_mut() {
                            term.mouse.deactivate();
                        }
                        let history = std::mem::take(&mut tab.sftp.transfers);
                        tab.sftp.reset_remote();
                        tab.sftp.transfers = history;
                    }
                }
            }
            Event::TransferUpdate {
                pane,
                transfer,
                kind,
                name,
                state,
            } => {
                if let Some(tab) = self.tab_mut(pane).filter(|t| t.connected_ssh()) {
                    tab.sftp.apply_transfer(transfer, kind, name, state);
                }
            }
            Event::TransferProgress {
                pane,
                transfer,
                done,
                total,
                per_second,
                eta_secs,
            } => {
                if let Some(tab) = self.tab_mut(pane).filter(|t| t.connected_ssh()) {
                    tab.sftp.apply_progress(
                        transfer,
                        TransferProgress {
                            done,
                            total,
                            per_second,
                            eta_secs,
                        },
                    );
                }
            }
            Event::Deleted { pane, dir, name } => {
                let lang = self.snapshot.settings.language;
                let target = format!("{}/{}", dir.trim_end_matches('/'), name);
                if let Some(tab) = self.tab_mut(pane).filter(|t| t.connected_ssh()) {
                    tab.sftp.message = format!("{}: {name}", lang.text("Удалено", "Deleted"));
                    if tab.sftp.selection.as_ref().is_some_and(|(d, n)| {
                        (d == &dir && n.as_deref() == Some(name.as_str()))
                            || (d == &target && n.is_none())
                    }) {
                        tab.sftp.selection = None;
                    }
                }
                self.refresh_dir(pane, dir);
            }
            Event::ModeChanged {
                pane,
                dir,
                name,
                mode,
            } => {
                let lang = self.snapshot.settings.language;
                let shown = ptsr_model::mode::symbolic(mode);
                if let Some(tab) = self.tab_mut(pane).filter(|t| t.connected_ssh()) {
                    tab.sftp.message = format!(
                        "{} {shown} · {name} · {mode:03o}",
                        lang.text("Права", "Mode")
                    );
                }
                self.refresh_dir(pane, dir);
            }
        }
    }
}

pub(crate) fn stage_name(lang: Language, stage: Stage) -> &'static str {
    match stage {
        Stage::Connecting => lang.text("Подключение…", "Connecting…"),
        Stage::Authenticating => lang.text("Проверка учётных данных…", "Authenticating…"),
        Stage::Connected => lang.text("Подключено", "Connected"),
        Stage::Closed => lang.text("Закрыто", "Closed"),
        Stage::Failed => lang.text("Ошибка", "Failed"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ptsr_model::TransferState;
    use std::path::PathBuf;
    use std::sync::mpsc::channel;

    #[test]
    fn queue_ui_does_not_resurrect_evicted_or_unseen_final_rows() {
        use ptsr_model::{TransferKind::Download, TransferState::*};
        let mut s = Sftp::default();
        for id in 1..=17 {
            s.apply_transfer(id, Download, format!("file-{id}"), Queued);
            s.apply_transfer(id, Download, String::new(), Done);
        }
        assert_eq!(s.transfers.len(), 16);
        assert_eq!(s.transfers[0].id, 2);
        for (id, event) in [(1, Failed), (18, Cancelled), (1, Running), (1, Queued)] {
            s.apply_transfer(id, Download, "stale".into(), event);
        }
        assert_eq!(
            s.transfers.iter().map(|r| r.id).collect::<Vec<_>>(),
            (2..=17).collect::<Vec<_>>()
        );
    }

    #[test]
    fn queue_ui_never_moves_back_or_changes_a_terminal_result() {
        use ptsr_model::{TransferKind::Upload, TransferState::*};
        let mut s = Sftp::default();
        s.apply_transfer(10, Upload, "original".into(), Running);
        s.apply_transfer(10, Upload, "do not replace".into(), Queued);
        assert_eq!(s.transfers[0].state, Running);
        s.apply_transfer(10, Upload, String::new(), Cancelled);
        for event in [Queued, Running, Done, Failed] {
            s.apply_transfer(10, Upload, "stale".into(), event);
        }
        assert_eq!(s.transfers.len(), 1);
        assert_eq!(s.transfers[0].state, Cancelled);
        assert_eq!(s.transfers[0].name, "original");
    }

    #[test]
    fn queue_ui_closes_old_transfers_without_claiming_unconfirmed_results() {
        use ptsr_model::{TransferKind::Download, TransferState::*};
        let mut s = Sftp::default();
        for id in 1..=3 {
            s.apply_transfer(id, Download, id.to_string(), Queued);
        }
        s.apply_transfer(1, Download, String::new(), Done);
        s.apply_transfer(2, Download, String::new(), Running);
        s.retire_transfers();
        s.apply_transfer(2, Download, String::new(), Done);
        s.apply_transfer(4, Download, "new".into(), Queued);
        assert_eq!(
            s.transfers.iter().map(|r| r.state).collect::<Vec<_>>(),
            [Done, Unconfirmed, Cancelled, Queued]
        );
    }

    #[test]
    fn queue_ui_paused_row_is_active_until_confirmed_or_retired() {
        use ptsr_model::{TransferKind::Download, TransferState::*};
        let mut s = Sftp::default();
        s.apply_transfer(8, Download, "phantom".into(), Paused);
        assert!(s.transfers.is_empty());
        for state in [Queued, Running, Paused, Running, Paused] {
            s.apply_transfer(8, Download, "file".into(), state);
            assert_eq!(s.transfers[0].state, state);
            assert!(s.transfers[0].state.active());
        }
        s.retire_transfers();
        assert_eq!(s.transfers[0].state, Cancelled);
    }

    #[test]
    fn queue_ui_keeps_active_rows_and_panes_independent() {
        use ptsr_model::{TransferKind::Upload, TransferState::*};
        let mut a = Sftp::default();
        let mut b = Sftp::default();
        a.apply_transfer(1, Upload, "first".into(), Queued);
        b.apply_transfer(1, Upload, "second".into(), Running);
        for id in 2..=32 {
            a.apply_transfer(id, Upload, id.to_string(), Queued);
            a.apply_transfer(id, Upload, String::new(), Done);
        }
        assert_eq!(a.transfers.len(), 16);
        a.apply_transfer(1, Upload, String::new(), Cancelled);
        assert_eq!(a.transfers[0].state, Cancelled);
        assert_eq!(b.transfers[0].state, Running);
        assert_eq!(b.transfers[0].name, "second");
    }

    #[test]
    fn progress_ui_updates_only_the_active_row_and_never_moves_back() {
        use ptsr_model::{TransferKind::Upload, TransferState::*};
        let mut a = Sftp::default();
        let mut b = Sftp::default();
        a.apply_transfer(1, Upload, "same-name".into(), Running);
        b.apply_transfer(1, Upload, "same-name".into(), Running);
        let sample = |done, total| TransferProgress {
            done,
            total,
            per_second: 0,
            eta_secs: None,
        };
        a.apply_progress(1, sample(400, 1000));
        assert_eq!(a.transfers[0].progress, Some(sample(400, 1000)));
        assert_eq!(b.transfers[0].progress, None);
        // A repeated sample is not a step back; a smaller one is ignored.
        a.apply_progress(1, sample(400, 1000));
        a.apply_progress(1, sample(399, 1000));
        assert_eq!(a.transfers[0].progress.map(|p| p.done), Some(400));
        // The count is clamped to the announced size, never above it.
        a.apply_progress(1, sample(1200, 1000));
        assert_eq!(a.transfers[0].progress.map(|p| p.done), Some(1000));
        // A finished row is immutable: a late sample cannot revive it.
        a.apply_transfer(1, Upload, String::new(), Done);
        a.apply_progress(1, sample(500, 1000));
        assert_eq!(a.transfers[0].progress.map(|p| p.done), Some(1000));
        assert_eq!(a.transfers[0].state, Done);
        // An unknown row and an unknown size are both harmless.
        a.apply_progress(99, sample(1, 10));
        a.apply_transfer(2, Upload, "sized-later".into(), Running);
        a.apply_progress(2, sample(700, 0));
        assert_eq!(a.transfers[1].progress, Some(sample(700, 0)));
    }

    #[test]
    fn progress_frozen_during_pause_and_total_fixed_per_attempt() {
        use ptsr_model::{TransferKind::Download, TransferState::*};
        let mut s = Sftp::default();
        let sample = |done, total| TransferProgress {
            done,
            total,
            per_second: 200,
            eta_secs: Some(2),
        };
        s.apply_transfer(1, Download, "file".into(), Running);
        s.apply_progress(1, sample(200, 1000));
        s.apply_progress(1, sample(300, 600));
        assert_eq!(s.transfers[0].progress, Some(sample(200, 1000)));
        s.apply_transfer(1, Download, String::new(), Paused);
        s.apply_progress(1, sample(300, 1000));
        let p = s.transfers[0].progress.unwrap();
        assert_eq!((p.done, p.per_second, p.eta_secs), (200, 0, None));
        s.apply_transfer(1, Download, String::new(), Running);
        s.apply_progress(1, sample(1000, 1000));
        assert_eq!(s.transfers[0].progress.unwrap().eta_secs, None);
    }

    #[test]
    fn progress_label_never_reads_complete_before_publication() {
        let running = TransferProgress {
            done: 1000,
            total: 1000,
            per_second: 0,
            eta_secs: None,
        };
        let ru = progress_label(&running, TransferState::Running, Language::Ru);
        assert!(ru.starts_with("99%"), "{ru}");
        assert!(ru.contains("1000 Б из 1000 Б"), "{ru}");
        let done = progress_label(&running, TransferState::Done, Language::Ru);
        assert!(done.starts_with("100%"), "{done}");
        // No announced size: bytes only, no invented percent.
        let unknown = TransferProgress {
            done: 2400,
            total: 0,
            per_second: 0,
            eta_secs: None,
        };
        let label = progress_label(&unknown, TransferState::Running, Language::Ru);
        assert_eq!(label, "2.3 КиБ");
        // Zero speed is unknown, not "0 Б/с": no speed and no ETA.
        let stalled = TransferProgress {
            done: 1024,
            total: 4096,
            per_second: 0,
            eta_secs: Some(30),
        };
        assert_eq!(
            progress_label(&stalled, TransferState::Running, Language::En),
            "25% · 1 KiB of 4 KiB"
        );
    }

    #[test]
    fn progress_label_hides_rate_and_eta_once_the_row_can_no_longer_moved() {
        // A row that stopped keeps its last bytes, but the rate and the time
        // left describe a transfer that is no longer running: after a lost
        // link, a cancel or a failure they would read as "still going".
        let stale = TransferProgress {
            done: 4 << 20,
            total: 8 << 20,
            per_second: 1 << 20,
            eta_secs: Some(42),
        };
        for state in [
            TransferState::Cancelled,
            TransferState::Failed,
            TransferState::Unconfirmed,
        ] {
            let ru = progress_label(&stale, state, Language::Ru);
            assert!(!ru.contains("/с"), "{state:?} still shows a rate: {ru}");
            assert!(!ru.contains('~'), "{state:?} still shows an ETA: {ru}");
            assert!(ru.starts_with("50%"), "{state:?} lost the bytes: {ru}");
        }
        // A paused row can continue, so its announced size stays, but the
        // rate describes the past as well and must not look live either.
        let moving = progress_label(&stale, TransferState::Running, Language::Ru);
        assert!(moving.contains("/с"), "{moving}");
        assert!(moving.contains('~'), "{moving}");
    }

    #[test]
    fn progress_label_uses_binary_units_and_a_rounded_up_eta() {
        let speed = |per_second, eta_secs| TransferProgress {
            done: 4 << 20,
            total: 8 << 20,
            per_second,
            eta_secs,
        };
        assert_eq!(
            progress_label(&speed(1536, Some(59)), TransferState::Running, Language::Ru),
            "50% · 4 МиБ из 8 МиБ · 1.5 КиБ/с · ~59 с"
        );
        // A short wait never reads as zero seconds; minutes round up.
        assert_eq!(
            progress_label(
                &speed(1 << 20, Some(1)),
                TransferState::Running,
                Language::Ru
            ),
            "50% · 4 МиБ из 8 МиБ · 1 МиБ/с · ~1 с"
        );
        assert_eq!(
            progress_label(
                &speed(1 << 20, Some(61)),
                TransferState::Running,
                Language::En
            ),
            "50% · 4 MiB of 8 MiB · 1 MiB/s · ~2 min"
        );
        // A confirmed row reads 100% only because the bytes are complete.
        let full = TransferProgress {
            done: 8 << 20,
            total: 8 << 20,
            per_second: 1 << 20,
            eta_secs: Some(9_000),
        };
        assert_eq!(
            progress_label(&full, TransferState::Done, Language::En),
            "100% · 8 MiB of 8 MiB · 1 MiB/s"
        );
        // Two digits of whole units drop the fraction.
        let wide = TransferProgress {
            done: 24 << 10,
            total: 32 << 10,
            per_second: 3 << 20,
            eta_secs: Some(3),
        };
        assert_eq!(
            progress_label(&wide, TransferState::Running, Language::Ru),
            "75% · 24 КиБ из 32 КиБ · 3 МиБ/с · ~3 с"
        );
    }

    #[test]
    fn key_catalog_waits_for_confirmation_and_does_not_mutate_on_send_failure() {
        let (tx, rx) = channel();
        let (_events, bus) = channel();
        let mut ws = Workspace::new(tx, bus);
        let add = || {
            KeyEdit::Add(ptsr_model::keys::KeyEntry {
                id: 1,
                label: "Работа".into(),
                comment: "Первый".into(),
                algorithm: ptsr_model::keys::Algorithm::Ed25519,
                fingerprint: "A".repeat(43),
                path: "C:/Ключи/пример".into(),
            })
        };
        ws.keys_edit(add());
        assert!(rx.try_recv().is_err());
        ws.event(Event::Keys(None));
        ws.keys_edit(add());
        assert!(rx.try_recv().is_err());
        ws.event(Event::Keys(Some(String::new())));
        ws.keys_edit(add());
        let Command::SaveKeys(text) = rx.try_recv().unwrap() else {
            panic!("expected SaveKeys")
        };
        assert!(
            !ws.keys.loaded(),
            "an enqueued change is not a successful write"
        );
        ws.keys_edit(KeyEdit::Remove(1));
        assert!(rx.try_recv().is_err());
        ws.event(Event::Keys(Some(text)));
        assert_eq!(ws.keys.list().get(1).unwrap().label, "Работа");
        drop(rx);
        ws.keys_edit(KeyEdit::Remove(1));
        assert_eq!(ws.keys.list().len(), 1);
    }

    #[test]
    fn session_style_takes_saved_settings_as_its_base_without_clamping() {
        let mut settings = Settings {
            font_size: 16,
            theme: ptsr_model::Theme::Dark,
            copy_on_select: false,
            ..Settings::default()
        };
        let base = base_appearance(&settings);
        assert_eq!(base.font_size, 16);
        assert_eq!(base.theme, ptsr_terminal::style::Theme::Dark);
        assert!(!base.copy_on_select);
        assert_eq!(base.cursor, ptsr_terminal::style::CursorShape::Block);
        // A size the interface no longer offers falls back to the default, and
        // the setting itself is not rewritten behind the user's back.
        settings.font_size = 13;
        assert_eq!(base_appearance(&settings).font_size, 14);
        assert_eq!(settings.font_size, 13);
        settings.font_size = 0;
        assert_eq!(base_appearance(&settings).font_size, 14);
        // Every offered size is passed through unchanged.
        for size in ptsr_terminal::style::FONT_SIZES {
            settings.font_size = size;
            assert_eq!(base_appearance(&settings).font_size, size);
        }
        settings.theme = ptsr_model::Theme::BlackGreen;
        assert_eq!(
            base_appearance(&settings).theme,
            ptsr_terminal::style::Theme::BlackGreen
        );
        settings.theme = ptsr_model::Theme::Light;
        assert_eq!(
            base_appearance(&settings).theme,
            ptsr_terminal::style::Theme::Light
        );
    }

    #[test]
    fn per_session_style_overrides_leave_the_saved_settings_alone() {
        let settings = Settings::default();
        let mut style = Tab::new_style(&settings);
        assert_eq!(style.resolved().font_size, settings.font_size);
        style.set_font_size(20).expect("20 is offered");
        style.set_cursor(ptsr_terminal::style::CursorShape::Beam);
        assert_eq!(style.resolved().font_size, 20);
        assert_eq!(
            style.resolved().cursor,
            ptsr_terminal::style::CursorShape::Beam
        );
        // A size outside the offered set is refused, not clamped.
        assert!(style.set_font_size(13).is_err());
        assert_eq!(style.resolved().font_size, 20);
        assert_eq!(Settings::default().font_size, settings.font_size);
        style.reset();
        assert_eq!(style.resolved(), base_appearance(&settings));
    }

    #[test]
    fn lost_list_expires_and_late_ok_does_not_replace_retry() {
        let (command_tx, commands) = channel();
        let (_event_tx, event_rx) = channel();
        let mut ws = Workspace::new(command_tx, event_rx);
        ws.open(Some(ProfileMeta {
            icon: None,
            resolution: Default::default(),
            rdp_options: Default::default(),
            gateway: None,
            id: "test".into(),
            name: "Fixture".into(),
            folder: String::new(),
            protocol: Protocol::Ssh,
            host: "fixture.invalid".into(),
            port: 22,
            username: "qa".into(),
            has_password: false,
            tags: Vec::new(),
        }));
        let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
            panic!("expected SSH")
        };
        ws.event(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        });
        ws.list(pane, ".".into());
        let Command::ListDir {
            request: expired, ..
        } = commands.try_recv().unwrap()
        else {
            panic!("expected list")
        };
        let deadline = ws.tab(pane).unwrap().sftp.deadline.unwrap();
        ws.expire_lists(deadline);
        let sftp = &ws.tab(pane).unwrap().sftp;
        assert_eq!(sftp.pending, None);
        assert_eq!(sftp.address, ".");
        assert!(!sftp.list_error.is_empty());
        ws.list(pane, ".".into());
        let Command::ListDir { request: retry, .. } = commands.try_recv().unwrap() else {
            panic!("expected retry")
        };
        ws.event(Event::Directory {
            pane,
            request: expired,
            path: "/stale".into(),
            entries: vec![],
        });
        assert_eq!(ws.tab(pane).unwrap().sftp.pending, Some(retry));
        assert!(ws.tab(pane).unwrap().sftp.path.is_empty());
    }

    #[test]
    fn settings_cover_both_palettes_languages_and_backend_notice() {
        use ptsr_model::Theme;
        let (command_tx, commands) = channel();
        let (event_tx, event_rx) = channel();
        let mut ws = Workspace::new(command_tx, event_rx);
        assert_eq!(ws.snapshot.settings.language, Language::Ru);
        assert_eq!(ws.snapshot.settings.sidebar_width, 280);
        assert_eq!(Theme::Light.palette().panel, 0xffffff);
        assert_eq!(Theme::Dark.palette().panel, 0x1e1e1e);
        assert_eq!(stage_name(Language::Ru, Stage::Failed), "Ошибка");
        assert_eq!(stage_name(Language::En, Stage::Failed), "Failed");
        ws.settings(Settings {
            language: Language::En,
            theme: Theme::Dark,
            ..Settings::default()
        });
        assert!(
            matches!(commands.try_recv().unwrap(), Command::SaveSettings(s) if s.language == Language::En && s.theme == Theme::Dark)
        );
        assert_eq!(ws.snapshot.settings.theme, Theme::Dark);
        event_tx
            .send(Event::Notice("QA backend rejected an operation".into()))
            .unwrap();
        ws.poll();
        assert_eq!(ws.notice, "QA backend rejected an operation");
    }

    #[test]
    fn directory_is_gated_on_backend_and_correlated_by_pane_and_request() {
        let (command_tx, commands) = channel();
        let (event_tx, event_rx) = channel();
        let mut ws = Workspace::new(command_tx, event_rx);
        event_tx
            .send(Event::Snapshot(Snapshot {
                profiles: vec![ProfileMeta {
                    icon: None,
                    resolution: Default::default(),
                    rdp_options: Default::default(),
                    gateway: None,
                    id: "test".into(),
                    name: "Fixture".into(),
                    folder: String::new(),
                    protocol: Protocol::Ssh,
                    host: "fixture.invalid".into(),
                    port: 22,
                    username: "qa".into(),
                    has_password: false,
                    tags: Vec::new(),
                }],
                ..Default::default()
            }))
            .unwrap();
        ws.poll();
        ws.pick("test");
        assert!(commands.try_recv().is_err());
        ws.connect();
        let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
            panic!("expected a connect")
        };
        ws.list(pane, ".".into());
        assert!(commands.try_recv().is_err());
        ws.event(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        });
        ws.list(pane, "/one".into());
        ws.list(pane, "/two".into());
        let Command::ListDir { request: old, .. } = commands.try_recv().unwrap() else {
            panic!("expected an SFTP request")
        };
        let Command::ListDir { request, .. } = commands.try_recv().unwrap() else {
            panic!("expected an SFTP request")
        };
        ws.event(Event::Directory {
            pane,
            request: old,
            path: "/one".into(),
            entries: vec![],
        });
        ws.event(Event::Directory {
            pane: pane + 100,
            request,
            path: "/other".into(),
            entries: vec![],
        });
        assert_eq!(ws.tab(pane).unwrap().sftp.pending, Some(request));
        ws.event(Event::Directory {
            pane,
            request,
            path: "/two".into(),
            entries: vec![Entry {
                name: "report.txt".into(),
                is_dir: false,
                size: Some(12),
                mode: None,
            }],
        });
        assert_eq!(ws.tab(pane).unwrap().sftp.path, "/two");
        assert_eq!(ws.tab(pane).unwrap().sftp.entries[0].name, "report.txt");
        ws.event(Event::State {
            pane,
            stage: Stage::Closed,
            message: String::new(),
        });
        assert!(ws.tab(pane).unwrap().sftp.entries.is_empty());
    }

    #[test]
    fn local_conpty_replies_while_starting_only_for_the_owning_live_pane() {
        let (command_tx, commands) = channel();
        let (_event_tx, event_rx) = channel();
        let mut ws = Workspace::new(command_tx, event_rx);
        ws.local();
        let Command::OpenLocal { pane, .. } = commands.try_recv().unwrap() else {
            panic!("expected a local terminal")
        };
        assert_eq!(ws.tab(pane).unwrap().stage, Stage::Connecting);
        ws.event(Event::Bytes {
            pane,
            bytes: b"\x1b[3;9H\x1b[6".to_vec(),
        });
        assert!(commands.try_recv().is_err());
        ws.event(Event::Bytes {
            pane,
            bytes: b"n".to_vec(),
        });
        assert!(
            matches!(commands.try_recv().unwrap(), Command::Input { pane: p, bytes } if p == pane && bytes == b"\x1b[3;9R")
        );
        ws.close(pane);
        assert!(matches!(commands.try_recv().unwrap(), Command::Close(p) if p == pane));
        ws.event(Event::Bytes {
            pane,
            bytes: b"\x1b[6n".to_vec(),
        });
        assert!(commands.try_recv().is_err());
    }

    /// Isolated directory under the test TEMP; removed by the caller.
    fn journal_fixture(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("ptsr-journal-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn connected_ssh_pane(
        ws: &mut Workspace,
        commands: &std::sync::mpsc::Receiver<Command>,
    ) -> PaneId {
        ws.open(Some(ProfileMeta {
            icon: None,
            resolution: Default::default(),
            rdp_options: Default::default(),
            gateway: None,
            id: "rec".into(),
            name: "Recorder".into(),
            folder: String::new(),
            protocol: Protocol::Ssh,
            host: "fixture.invalid".into(),
            port: 22,
            username: "qa".into(),
            has_password: false,
            tags: Vec::new(),
        }));
        let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
            panic!("expected SSH")
        };
        ws.event(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        });
        pane
    }

    #[test]
    fn only_a_retired_ssh_connection_can_prompt_again() {
        let (tx, commands) = channel();
        let (_events, rx) = channel();
        let mut ws = Workspace::new(tx, rx);
        let pane = connected_ssh_pane(&mut ws, &commands);
        let retry = || Event::State {
            pane,
            stage: Stage::Connecting,
            message: "retry 1/3".into(),
        };
        let jump = || Event::Jump {
            pane,
            step: ptsr_model::JumpStep::ContinueToGateway,
            gateway: "A".into(),
            target: "B".into(),
            fingerprint: None,
        };
        ws.event(retry());
        ws.event(jump());
        assert!(ws.tab(pane).unwrap().connected_ssh());
        assert!(ws.challenges.is_empty());
        ws.event(Event::TransferChannelClosed(pane));
        ws.event(retry());
        ws.event(jump());
        let tab = ws.tab(pane).unwrap();
        assert_eq!(tab.stage, Stage::Connecting);
        assert_eq!(tab.message, "retry 1/3");
        assert_eq!(ws.challenges.len(), 1);
        ws.event(Event::State {
            pane,
            stage: Stage::Closed,
            message: String::new(),
        });
        ws.event(Event::TransferChannelClosed(pane));
        ws.event(retry());
        ws.event(jump());
        assert!(ws.tab(pane).unwrap().ended());
        assert!(ws.challenges.is_empty());
    }

    #[test]
    fn journal_stops_at_ssh_retirement_before_same_pane_retry() {
        let dir = journal_fixture("retry");
        let (tx, commands) = channel();
        let (_events, rx) = channel();
        let mut ws = Workspace::new(tx, rx);
        ws.set_journal_dir(Some(dir.clone()));
        let pane = connected_ssh_pane(&mut ws, &commands);
        let neighbor = connected_ssh_pane(&mut ws, &commands);
        ws.start_journal(pane).unwrap();
        let path = std::fs::read_dir(&dir)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        ws.start_journal(neighbor).unwrap();
        let state = |stage| Event::State {
            pane,
            stage,
            message: String::new(),
        };
        ws.event(state(Stage::Connecting));
        ws.event(state(Stage::Connected));
        assert!(ws.recording(pane));
        ws.event(Event::Bytes {
            pane,
            bytes: b"one".to_vec(),
        });
        ws.event(Event::TransferChannelClosed(pane));
        assert!(!ws.recording(pane));
        let expected = b"ptsr-journal;1\nS\nO 3\nX disconnect\n";
        assert_eq!(std::fs::read(&path).unwrap(), expected);
        ws.event(state(Stage::Connecting));
        ws.event(state(Stage::Connected));
        ws.event(Event::Bytes {
            pane,
            bytes: b"second".to_vec(),
        });
        ws.event(state(Stage::Closed));
        assert_eq!(std::fs::read(path).unwrap(), expected);
        assert!(ws.recording(neighbor));
        ws.stop_journal(neighbor, "user");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn without_consent_no_journal_file_and_no_byte_counts() {
        let dir = journal_fixture("no-consent");
        let (command_tx, commands) = channel();
        let (_event_tx, event_rx) = channel();
        let mut ws = Workspace::new(command_tx, event_rx);
        ws.set_journal_dir(Some(dir.clone()));
        let pane = connected_ssh_pane(&mut ws, &commands);

        // The model itself refuses without consent: no handle, no file.
        let tab = ws.tab_mut(pane).unwrap();
        let path = dir.join("refused.journal");
        assert!(!tab.start_journal(&path, false, 4096).unwrap());
        assert!(tab.journal.is_none());
        assert!(!path.exists());

        // A workspace without a directory cannot record either, and a click
        // that never happened leaves the pane silent.
        ws.event(Event::Bytes {
            pane,
            bytes: b"hello\r\n".to_vec(),
        });
        assert!(std::fs::read_dir(&dir).unwrap().next().is_none());
        assert!(!ws.recording(pane));

        ws.set_journal_dir(None);
        assert!(ws.start_journal(pane).is_err());
        assert!(!ws.recording(pane));
        assert!(std::fs::read_dir(&dir).unwrap().next().is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn consented_journal_records_counts_only_and_stops_once() {
        let dir = journal_fixture("consent");
        let (command_tx, commands) = channel();
        let (_event_tx, event_rx) = channel();
        let mut ws = Workspace::new(command_tx, event_rx);
        ws.set_journal_dir(Some(dir.clone()));
        let pane = connected_ssh_pane(&mut ws, &commands);
        ws.start_journal(pane).unwrap();
        assert!(ws.recording(pane));

        ws.event(Event::Bytes {
            pane,
            bytes: b"secret output\r\n".to_vec(),
        });
        ws.send(Command::Input {
            pane,
            bytes: b"typed text".to_vec(),
        });

        let files: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(files.len(), 1);
        let text = std::fs::read_to_string(&files[0]).unwrap();
        assert_eq!(
            text, "ptsr-journal;1\nS\nO 15\nI 10\n",
            "only counts, never content"
        );
        assert!(!text.contains("secret"));

        ws.stop_journal(pane, "user");
        assert!(!ws.recording(pane));
        let text = std::fs::read_to_string(&files[0]).unwrap();
        assert!(text.ends_with("X user\n"));
        // Records after the stop are impossible: the handle is gone.
        ws.event(Event::Bytes {
            pane,
            bytes: b"late".to_vec(),
        });
        assert_eq!(std::fs::read_to_string(&files[0]).unwrap(), text);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn compare_view_orders_by_verdict_and_drops_stale_answers() {
        use ptsr_model::compare::{Line, Verdict};
        let (command_tx, commands) = channel();
        let (_event_tx, event_rx) = channel();
        let mut ws = Workspace::new(command_tx, event_rx);
        let pane = connected_ssh_pane(&mut ws, &commands);
        ws.list(pane, "/mode".into());
        let Command::ListDir { request, .. } = commands.try_recv().unwrap() else {
            panic!("expected list")
        };
        ws.event(Event::Directory {
            pane,
            request,
            path: "/mode".into(),
            entries: vec![],
        });

        // The button starts one comparison and refuses a duplicate while it runs.
        assert!(ws.compare_dirs(pane, std::path::PathBuf::from("C:/qa/local")));
        let Command::CompareDirs {
            pane: asked,
            request: first,
            path,
            local,
        } = commands.try_recv().unwrap()
        else {
            panic!("expected compare")
        };
        assert_eq!((asked, path.as_str()), (pane, "/mode"));
        assert_eq!(local, std::path::PathBuf::from("C:/qa/local"));
        assert!(!ws.compare_dirs(pane, std::path::PathBuf::from("C:/qa/local")));
        assert_eq!(ws.tab(pane).unwrap().sftp.compare_pending, Some(first));

        let line = |name: &str, verdict: Verdict| Line {
            name: name.into(),
            verdict,
            local_size: Some(1),
            remote_size: Some(2),
        };
        // The lane answers in name order; the window shows verdict rank order.
        ws.event(Event::Compared {
            pane,
            request: first,
            path: "/mode".into(),
            local: "C:/qa/local".into(),
            lines: vec![
                line("same.txt", Verdict::Same),
                line("remote.txt", Verdict::OnlyRemote),
                line("big.txt", Verdict::SizeDiffers),
                line("new.txt", Verdict::OnlyLocal),
            ],
            skipped: 2,
        });
        let sftp = &ws.tab(pane).unwrap().sftp;
        assert_eq!(sftp.compare_pending, None);
        let view = sftp.compare.as_ref().expect("comparison shown");
        let names: Vec<&str> = view.lines.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["new.txt", "big.txt", "remote.txt", "same.txt"]);
        assert_eq!((view.conflicts(), view.skipped), (1, 2));
        assert_eq!(view.count(Verdict::OnlyRemote), 1);
        assert_eq!(view.count(Verdict::Same), 1);

        // A late answer for a request the pane is not waiting for changes nothing.
        ws.event(Event::Compared {
            pane,
            request: first,
            path: "/elsewhere".into(),
            local: "C:/qa/other".into(),
            lines: vec![line("stale.txt", Verdict::OnlyLocal)],
            skipped: 0,
        });
        let view = ws.tab(pane).unwrap().sftp.compare.as_ref().unwrap();
        assert_eq!(view.path, "/mode");
        assert_eq!(view.lines.len(), 4);

        // A refresh of the remote folder drops the comparison with it: the rows
        // described names that are no longer necessarily there.
        ws.list(pane, "/mode".into());
        let Command::ListDir { request, .. } = commands.try_recv().unwrap() else {
            panic!("expected list")
        };
        ws.event(Event::Directory {
            pane,
            request,
            path: "/mode".into(),
            entries: vec![],
        });
        assert!(ws.tab(pane).unwrap().sftp.compare.is_none());

        // A failure is a message, never a half-filled comparison.
        assert!(ws.compare_dirs(pane, std::path::PathBuf::from("C:/qa/local")));
        let Command::CompareDirs { request, .. } = commands.try_recv().unwrap() else {
            panic!("expected compare")
        };
        ws.event(Event::CompareFailed {
            pane,
            request,
            message: String::new(),
        });
        let sftp = &ws.tab(pane).unwrap().sftp;
        assert_eq!(sftp.compare_pending, None);
        assert!(sftp.compare.is_none());
        assert!(!sftp.message.is_empty());
    }

    #[test]
    fn repeat_comparison_keeps_the_chosen_filter_only_for_the_same_pair() {
        let (command_tx, commands) = channel();
        let (_event_tx, event_rx) = channel();
        let mut ws = Workspace::new(command_tx, event_rx);
        let pane = connected_ssh_pane(&mut ws, &commands);
        ws.tab_mut(pane).unwrap().sftp.path = "/mode".into();
        for (local, expected, chosen) in [
            ("a", false, false),
            ("a", false, true),
            ("a", true, true),
            ("b", false, false),
        ] {
            assert!(ws.compare_dirs(pane, local.into()));
            let Command::CompareDirs { request, path, .. } = commands.try_recv().unwrap() else {
                panic!("expected compare")
            };
            ws.event(Event::Compared {
                pane,
                request,
                path,
                local: local.into(),
                lines: vec![],
                skipped: 0,
            });
            let view = ws.tab_mut(pane).unwrap().sftp.compare.as_mut().unwrap();
            assert_eq!(view.only_conflicts, expected);
            view.only_conflicts = chosen;
        }
    }

    #[test]
    fn sync_cannot_reuse_a_confirmation_during_a_new_comparison() {
        let (command_tx, commands) = channel();
        let (_event_tx, event_rx) = channel();
        let mut ws = Workspace::new(command_tx, event_rx);
        let pane = connected_ssh_pane(&mut ws, &commands);
        ws.tab_mut(pane).unwrap().sftp.path = "/mode".into();
        let answer = |request, local: &str| Event::Compared {
            pane,
            request,
            path: "/mode".into(),
            local: local.into(),
            lines: vec![ptsr_model::compare::Line {
                name: "same.txt".into(),
                verdict: ptsr_model::compare::Verdict::OnlyLocal,
                local_size: Some(1),
                remote_size: None,
            }],
            skipped: 0,
        };
        assert!(ws.compare_dirs(pane, "old".into()));
        let Command::CompareDirs { request: old, .. } = commands.try_recv().unwrap() else {
            panic!("expected first comparison")
        };
        ws.event(answer(old, "old"));
        assert!(ws.compare_dirs(pane, "new".into()));
        let Command::CompareDirs { request: new, .. } = commands.try_recv().unwrap() else {
            panic!("expected second comparison")
        };
        assert!(!ws.sync_local(pane, old, vec!["same.txt".into()]));
        assert!(commands.try_recv().is_err());
        ws.event(Event::CompareFailed {
            pane,
            request: old,
            message: "stale".into(),
        });
        let sftp = &ws.tab(pane).unwrap().sftp;
        assert_eq!(sftp.compare_pending, Some(new));
        assert_eq!(sftp.compare.as_ref().unwrap().request, old);
        assert_ne!(sftp.message, "stale");
        ws.event(Event::CompareFailed {
            pane,
            request: new,
            message: "refresh failed".into(),
        });
        assert!(!ws.sync_local(pane, old, vec!["same.txt".into()]));
        assert!(commands.try_recv().is_err());
        let sftp = &ws.tab(pane).unwrap().sftp;
        assert!(sftp.compare.is_none());
        assert_eq!(sftp.message, "refresh failed");
        assert!(ws.compare_dirs(pane, "new".into()));
        let Command::CompareDirs { request: new, .. } = commands.try_recv().unwrap() else {
            panic!("expected a retry")
        };
        ws.event(answer(new, "new"));
        assert!(!ws.sync_local(pane, old, vec!["same.txt".into()]));
        assert!(commands.try_recv().is_err());
        assert!(ws.sync_local(pane, new, vec!["same.txt".into()]));
        let Command::SyncLocal { local, names, .. } = commands.try_recv().unwrap() else {
            panic!("expected a fresh confirmation")
        };
        assert_eq!(local, std::path::PathBuf::from("new"));
        assert_eq!(names, ["same.txt"]);
    }

    #[test]
    fn sync_selection_keeps_first_exact_occurrences_in_user_order() {
        use ptsr_model::compare::{Line, Verdict};
        let (tx, commands) = channel();
        let (_events, rx) = channel();
        let mut ws = Workspace::new(tx, rx);
        let pane = connected_ssh_pane(&mut ws, &commands);
        let remote = &mut ws.tab_mut(pane).unwrap().sftp;
        remote.path = "/files".into();
        let mut lines: Vec<_> = (0..4096)
            .map(|n| Line {
                name: format!("File-{n:04}"),
                verdict: Verdict::OnlyLocal,
                local_size: Some(1),
                remote_size: None,
            })
            .collect();
        lines[10].verdict = Verdict::Unverifiable;
        let expected: Vec<_> = lines
            .iter()
            .rev()
            .filter(|l| l.verdict == Verdict::OnlyLocal)
            .map(|l| l.name.clone())
            .collect();
        let mut selected = vec!["file-0001".into(), "absent".into(), "File-0010".into()];
        selected.extend(expected.iter().cloned());
        selected.extend(expected.iter().rev().cloned());
        remote.compare = Some(CompareView {
            request: 17,
            path: remote.path.clone(),
            lines,
            ..Default::default()
        });
        let started = Instant::now();
        assert!(ws.sync_local(pane, 17, selected));
        eprintln!("selection_us={}", started.elapsed().as_micros());
        let Command::SyncLocal { names, .. } = commands.try_recv().unwrap() else {
            panic!("expected sync")
        };
        assert_eq!(names, expected);
        assert!(commands.try_recv().is_err());
    }

    #[test]
    fn branch_refresh_retires_stale_replies_even_before_first_listing() {
        for pending in ["/a/sub", "/a"] {
            let (tx, commands) = channel();
            let (_events, rx) = channel();
            let mut ws = Workspace::new(tx, rx);
            let pane = connected_ssh_pane(&mut ws, &commands);
            let remote = &mut ws.tab_mut(pane).unwrap().sftp;
            remote.path = "/".into();
            if pending != "/a" {
                remote.branches.insert("/a".into(), vec![]);
                remote.selection = Some(("/a/sub".into(), Some("file".into())));
            }
            remote.branch_pending =
                Some((77, pending.into(), Instant::now() + Duration::from_secs(30)));
            ws.event(Event::Deleted {
                pane,
                dir: "/a".into(),
                name: "sub".into(),
            });
            ws.event(Event::Directory {
                pane,
                request: 77,
                path: pending.into(),
                entries: vec![],
            });
            let remote = &ws.tab(pane).unwrap().sftp;
            assert!(remote.branches.is_empty() && remote.selection.is_none());
            let Command::ListDir { request, path, .. } = commands.try_recv().unwrap() else {
                panic!("expected refresh")
            };
            assert_eq!(path, "/a");
            assert_ne!(request, 77);
            assert!(remote.waiting_branch(request));
            ws.event(Event::Directory {
                pane,
                request,
                path,
                entries: vec![],
            });
            assert!(ws.tab(pane).unwrap().sftp.branches.contains_key("/a"));
            assert!(commands.try_recv().is_err());
        }
    }

    #[test]
    fn branch_refresh_preserves_pending_prefix_sibling() {
        let (tx, commands) = channel();
        let (_events, rx) = channel();
        let mut ws = Workspace::new(tx, rx);
        let pane = connected_ssh_pane(&mut ws, &commands);
        let remote = &mut ws.tab_mut(pane).unwrap().sftp;
        remote.path = "/".into();
        remote.branches.insert("/a".into(), vec![]);
        remote.branches.insert("/a/sub".into(), vec![]);
        remote.selection = Some(("/ab".into(), None));
        remote.branch_pending = Some((77, "/ab".into(), Instant::now() + Duration::from_secs(30)));
        ws.event(Event::ModeChanged {
            pane,
            dir: "/a".into(),
            name: "sub".into(),
            mode: 0o700,
        });
        let remote = &ws.tab(pane).unwrap().sftp;
        assert!(remote.branches.is_empty());
        assert_eq!(remote.selection, Some(("/ab".into(), None)));
        assert!(remote.waiting_branch(77));
        assert!(commands.try_recv().is_err());
        ws.event(Event::Directory {
            pane,
            request: 77,
            path: "/ab".into(),
            entries: vec![],
        });
        assert!(ws.tab(pane).unwrap().sftp.branches.contains_key("/ab"));
    }

    #[test]
    fn sync_failure_retires_only_the_affected_root_without_replaying_writes() {
        for navigation in ["same", "pending", "other"] {
            let (tx, commands) = channel();
            let (_events, rx) = channel();
            let mut ws = Workspace::new(tx, rx);
            let pane = connected_ssh_pane(&mut ws, &commands);
            let tree = &mut ws.tab_mut(pane).unwrap().sftp;
            tree.path = "/files".into();
            tree.address = tree.path.clone();
            tree.compare = Some(CompareView {
                request: 42,
                path: tree.path.clone(),
                local: "local".into(),
                skipped: 0,
                lines: vec![ptsr_model::compare::Line {
                    name: "folder".into(),
                    verdict: ptsr_model::compare::Verdict::OnlyLocal,
                    local_size: None,
                    remote_size: None,
                }],
                only_conflicts: false,
            });
            assert!(ws.sync_local(pane, 42, vec!["folder".into()]));
            let Command::SyncLocal { request, .. } = commands.try_recv().unwrap() else {
                panic!("expected sync")
            };
            let failed = |request| Event::SyncFailed {
                pane,
                request,
                message: "partial".into(),
            };
            ws.event(failed(request.wrapping_sub(1)));
            let tree = &ws.tab(pane).unwrap().sftp;
            assert_eq!(tree.sync_pending, Some(request));
            assert!(tree.compare.is_some() && tree.message.is_empty());
            let listing = |request, path| Event::Directory {
                pane,
                request,
                path,
                entries: vec![Entry {
                    name: "folder".into(),
                    is_dir: true,
                    size: None,
                    mode: None,
                }],
            };
            if navigation != "same" {
                ws.list(pane, "/other".into());
                let Command::ListDir {
                    request: next,
                    path,
                    ..
                } = commands.try_recv().unwrap()
                else {
                    panic!("expected navigation")
                };
                if navigation == "other" {
                    ws.event(listing(next, path.clone()));
                }
                ws.event(failed(request));
                if navigation == "pending" {
                    ws.event(listing(next, path));
                }
                assert_eq!(ws.tab(pane).unwrap().sftp.path, "/other");
            } else {
                ws.event(failed(request));
                assert!(!ws.sync_local(pane, 42, vec!["folder".into()]));
                let Command::ListDir { request, path, .. } = commands.try_recv().unwrap() else {
                    panic!("expected refresh")
                };
                assert_eq!(path, "/files");
                ws.event(listing(request, path));
                let tree = &ws.tab(pane).unwrap().sftp;
                assert_eq!(tree.message, "partial");
                assert_eq!(tree.entries[0].name, "folder");
            }
            let tree = &ws.tab(pane).unwrap().sftp;
            assert!(tree.listing_ready() && tree.compare.is_none());
            assert!(tree.sync_pending.is_none() && tree.sync_target.is_none());
            assert!(commands.try_recv().is_err());
        }
    }

    #[test]
    fn root_refresh_retires_stale_targets_on_busy_and_allows_retry() {
        let (tx, commands) = channel();
        let (_events, rx) = channel();
        let mut ws = Workspace::new(tx, rx);
        let pane = connected_ssh_pane(&mut ws, &commands);
        let file = |name: &str| Entry {
            name: name.into(),
            is_dir: false,
            size: Some(1),
            mode: None,
        };
        for event in [
            Event::Deleted {
                pane,
                dir: "/files".into(),
                name: "old".into(),
            },
            Event::ModeChanged {
                pane,
                dir: "/files".into(),
                name: "old".into(),
                mode: 0o644,
            },
            Event::Synced {
                pane,
                request: 42,
                path: "/files".into(),
                report: Default::default(),
                refused: vec![],
            },
            Event::SyncFailed {
                pane,
                request: 42,
                message: " ".into(),
            },
        ] {
            let (bounded, _receiver) = ptsr_model::command_queue::channel(1);
            ws.tx = bounded.into();
            assert!(ws.send(Command::ListDir {
                pane,
                request: 77,
                path: "/files/sub".into()
            }));
            let remote = &mut ws.tab_mut(pane).unwrap().sftp;
            remote.path = "/files".into();
            remote.address = remote.path.clone();
            remote.entries = vec![file("old")];
            remote.branch_pending = Some((
                77,
                "/files/sub".into(),
                Instant::now() + Duration::from_secs(30),
            ));
            remote.selection = Some(("/files".into(), Some("other".into())));
            remote.compare = Some(CompareView {
                request: 8,
                path: remote.path.clone(),
                local: "local".into(),
                skipped: 0,
                lines: vec![],
                only_conflicts: false,
            });
            remote.sync_pending = Some(42);
            remote.sync_target = Some((remote.path.clone(), 1));
            let failed = matches!(event, Event::SyncFailed { .. });
            let synced = failed || matches!(event, Event::Synced { .. });
            ws.notice.clear();
            ws.event(event);
            if failed {
                assert!(!ws.tab(pane).unwrap().sftp.message.trim().is_empty());
            }
            assert!(!ws.notice.is_empty());
            ws.event(Event::Directory {
                pane,
                request: 77,
                path: "/files/sub".into(),
                entries: vec![file("late")],
            });
            let remote = &ws.tab(pane).unwrap().sftp;
            assert!(!remote.listing_ready() && remote.address_draft);
            assert!(
                remote.entries.is_empty()
                    && remote.branches.is_empty()
                    && remote.selection.is_none()
            );
            assert!(remote.compare.is_none() && remote.branch_pending.is_none());
            assert_eq!(remote.sync_pending, (!synced).then_some(42));
            assert_eq!(remote.address, "/files");
            let retry = remote.address.clone();
            let (tx, commands) = channel();
            ws.tx = tx.into();
            ws.list(pane, retry);
            let Command::ListDir { request, path, .. } = commands.try_recv().unwrap() else {
                panic!("expected retry")
            };
            assert_eq!(path, "/files");
            ws.event(Event::Directory {
                pane,
                request,
                path,
                entries: vec![file("fresh")],
            });
            let remote = &ws.tab(pane).unwrap().sftp;
            assert!(remote.listing_ready() && !remote.address_draft);
            assert_eq!(remote.entries[0].name, "fresh");
        }
    }

    #[test]
    fn branch_refresh_forgets_the_target_even_if_the_queue_is_full() {
        let (tx, commands) = channel();
        let (_events, rx) = channel();
        let mut ws = Workspace::new(tx, rx);
        let pane = connected_ssh_pane(&mut ws, &commands);
        let (bounded, _receiver) = ptsr_model::command_queue::channel(1);
        ws.tx = bounded.into();
        assert!(ws.send(Command::ListDir {
            pane,
            request: 77,
            path: "/a/sub".into()
        }));
        let remote = &mut ws.tab_mut(pane).unwrap().sftp;
        remote.path = "/".into();
        remote.branches.insert("/a".into(), vec![]);
        remote.selection = Some(("/a".into(), Some("gone".into())));
        remote.branch_pending = Some((
            77,
            "/a/sub".into(),
            Instant::now() + Duration::from_secs(30),
        ));
        ws.refresh_dir(pane, "/a".into());
        let remote = &ws.tab(pane).unwrap().sftp;
        assert!(
            remote.selection.is_none()
                && remote.branch_pending.is_none()
                && remote.branches.is_empty()
        );
        assert!(!ws.notice.is_empty());
        ws.event(Event::Directory {
            pane,
            request: 77,
            path: "/a/sub".into(),
            entries: vec![],
        });
        assert!(ws.tab(pane).unwrap().sftp.branches.is_empty());
    }

    #[test]
    fn late_sftp_completions_never_replace_a_new_listing_or_its_error() {
        for failed in [false, true] {
            let (tx, commands) = channel();
            let (_events, rx) = channel();
            let mut ws = Workspace::new(tx, rx);
            let pane = connected_ssh_pane(&mut ws, &commands);
            let remote = &mut ws.tab_mut(pane).unwrap().sftp;
            remote.path = "/old".into();
            remote.sync_pending = Some(42);
            ws.list(pane, "/new".into());
            let Command::ListDir { request, .. } = commands.try_recv().unwrap() else {
                panic!("expected a list request")
            };
            if failed {
                ws.event(Event::DirectoryError {
                    pane,
                    request,
                    message: "unavailable".into(),
                });
            }
            for event in [
                Event::Deleted {
                    pane,
                    dir: "/old".into(),
                    name: "a".into(),
                },
                Event::ModeChanged {
                    pane,
                    dir: "/old".into(),
                    name: "b".into(),
                    mode: 0o644,
                },
                Event::Synced {
                    pane,
                    request: 42,
                    path: "/old".into(),
                    report: Default::default(),
                    refused: vec![],
                },
            ] {
                ws.event(event);
                assert!(
                    commands.try_recv().is_err(),
                    "late refresh replaced navigation"
                );
                let remote = &ws.tab(pane).unwrap().sftp;
                assert_eq!(remote.address, "/new");
                assert_eq!(remote.pending, (!failed).then_some(request));
                assert_eq!(remote.list_error, if failed { "unavailable" } else { "" });
            }
            assert!(ws.tab(pane).unwrap().sftp.sync_pending.is_none());
        }
    }

    #[test]
    fn sync_refusals_distinguish_zero_creations_from_zero_bytes() {
        use ptsr_model::sync::{Refusal, Report};
        let (tx, commands) = channel();
        let (_events, rx) = channel();
        let mut ws = Workspace::new(tx, rx);
        let pane = connected_ssh_pane(&mut ws, &commands);
        for lang in [Language::Ru, Language::En] {
            ws.snapshot.settings.language = lang;
            for (files, dirs, count, ru, en) in [
                (0, 0, 2, "Не отправлено", "Not uploaded"),
                (1, 0, 1, "Отправлено частично", "Partly uploaded"),
                (0, 1, 1, "Отправлено частично", "Partly uploaded"),
                (1, 0, 0, "Синхронизировано", "Synchronised"),
                (0, 1, 0, "Синхронизировано", "Synchronised"),
            ] {
                let request = ws.id();
                let remote = &mut ws.tab_mut(pane).unwrap().sftp;
                remote.path = "/files".into();
                remote.sync_pending = Some(request);
                ws.event(Event::Synced {
                    pane,
                    request,
                    path: "/files".into(),
                    report: Report {
                        files,
                        dirs,
                        bytes: 0,
                        refused: count,
                    },
                    refused: (0..count)
                        .map(|i| (format!("item{i}"), Refusal::AppearedRemotely))
                        .collect(),
                });
                let remote = &ws.tab(pane).unwrap().sftp;
                assert!(remote.sync_pending.is_none());
                let Command::ListDir { request, path, .. } = commands.try_recv().unwrap() else {
                    panic!("expected a refresh")
                };
                assert_eq!(path, "/files");
                let msg = &remote.message;
                assert!(msg.starts_with(lang.text(ru, en)), "{msg}");
                assert_eq!(msg.contains("item0: AppearedRemotely"), count > 0);
                ws.event(Event::Directory {
                    pane,
                    request,
                    path,
                    entries: vec![],
                });
                assert!(ws.tab(pane).unwrap().sftp.listing_ready());
            }
        }
    }

    #[test]
    fn sync_sends_only_confirmed_local_names_and_drops_a_stale_answer() {
        use ptsr_model::compare::{Line, Verdict};
        let (command_tx, commands) = channel();
        let (_event_tx, event_rx) = channel();
        let mut ws = Workspace::new(command_tx, event_rx);
        let pane = connected_ssh_pane(&mut ws, &commands);
        ws.list(pane, "/mode".into());
        let Command::ListDir { request, .. } = commands.try_recv().unwrap() else {
            panic!("expected list")
        };
        ws.event(Event::Directory {
            pane,
            request,
            path: "/mode".into(),
            entries: vec![],
        });
        // Without a finished comparison there is nothing to confirm against.
        assert!(!ws.sync_local(pane, request, vec!["new.txt".into()]));
        assert!(ws.compare_dirs(pane, std::path::PathBuf::from("C:/qa/local")));
        let Command::CompareDirs { request, .. } = commands.try_recv().unwrap() else {
            panic!("expected compare")
        };
        let line = |name: &str, verdict: Verdict| Line {
            name: name.into(),
            verdict,
            local_size: Some(1),
            remote_size: Some(2),
        };
        ws.event(Event::Compared {
            pane,
            request,
            path: "/mode".into(),
            local: "C:/qa/local".into(),
            lines: vec![
                line("new.txt", Verdict::OnlyLocal),
                line("big.txt", Verdict::SizeDiffers),
                line("old.txt", Verdict::OnlyRemote),
            ],
            skipped: 0,
        });
        // A conflict row and a name the comparison never showed are not sent:
        // the dialog can only propose what the comparison reported.
        assert!(ws.sync_local(
            pane,
            request,
            vec!["new.txt".into(), "big.txt".into(), "ghost.txt".into()]
        ));
        let Command::SyncLocal {
            pane: asked,
            request: started,
            path,
            local,
            names,
        } = commands.try_recv().unwrap()
        else {
            panic!("expected sync")
        };
        assert_eq!((asked, path.as_str()), (pane, "/mode"));
        assert_eq!(local, std::path::PathBuf::from("C:/qa/local"));
        assert_eq!(names, ["new.txt"], "only the confirmed local name is sent");
        assert_eq!(ws.tab(pane).unwrap().sftp.sync_pending, Some(started));
        // A second confirmation while one runs would duplicate the upload.
        assert!(!ws.sync_local(pane, request, vec!["new.txt".into()]));

        // An answer for a request this pane is not running changes nothing.
        ws.event(Event::Synced {
            pane,
            request: started.wrapping_sub(1),
            path: "/mode".into(),
            report: ptsr_model::sync::Report {
                files: 9,
                ..Default::default()
            },
            refused: vec![],
        });
        let sftp = &ws.tab(pane).unwrap().sftp;
        assert_eq!(sftp.sync_pending, Some(started));
        assert!(sftp.message.is_empty());

        ws.event(Event::Synced {
            pane,
            request: started,
            path: "/mode".into(),
            report: ptsr_model::sync::Report {
                files: 1,
                dirs: 0,
                bytes: 12,
                refused: 1,
            },
            refused: vec![(
                "big.txt".into(),
                ptsr_model::sync::Refusal::AppearedRemotely,
            )],
        });
        // The folder is re-read: the listing still shows it as it was before.
        let Command::ListDir { request, .. } = commands.try_recv().unwrap() else {
            panic!("expected a refresh after the upload")
        };
        ws.event(Event::Directory {
            pane,
            request,
            path: "/mode".into(),
            entries: vec![],
        });
        let sftp = &ws.tab(pane).unwrap().sftp;
        assert_eq!(sftp.sync_pending, None);
        assert!(
            sftp.compare.is_none(),
            "the snapshot is stale after an upload"
        );
        assert!(
            sftp.message.contains("1") && sftp.message.contains("AppearedRemotely"),
            "a partial upload names its refusal: {}",
            sftp.message
        );
        // A failure after the answer is a message, never a silent success.
        ws.event(Event::SyncFailed {
            pane,
            request: started,
            message: String::new(),
        });
        assert!(ws.tab(pane).unwrap().sftp.sync_pending.is_none());
    }

    #[test]
    fn journal_end_marks_disconnect_once_before_closing_the_tab() {
        for stage in [Some(Stage::Closed), Some(Stage::Failed), None] {
            let dir = journal_fixture("ended");
            let (tx, commands) = channel();
            let (_events, rx) = channel();
            let mut ws = Workspace::new(tx, rx);
            ws.set_journal_dir(Some(dir.clone()));
            let pane = connected_ssh_pane(&mut ws, &commands);
            let neighbor = connected_ssh_pane(&mut ws, &commands);
            ws.start_journal(pane).unwrap();
            let file = std::fs::read_dir(&dir)
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path();
            ws.start_journal(neighbor).unwrap();
            if let Some(stage) = stage {
                ws.event(Event::State {
                    pane,
                    stage,
                    message: String::new(),
                });
                assert!(ws.recording(neighbor));
            } else {
                ws.backend_closed();
                assert!(!ws.recording(neighbor));
            }
            assert!(ws.tab(pane).unwrap().ended() && !ws.recording(pane));
            assert!(ws.start_journal(pane).is_err());
            let expected = "ptsr-journal;1\nS\nX disconnect\n";
            assert_eq!(std::fs::read_to_string(&file).unwrap(), expected);
            ws.event(Event::Bytes {
                pane,
                bytes: vec![1],
            });
            ws.close(pane);
            ws.close(neighbor);
            assert_eq!(std::fs::read_to_string(file).unwrap(), expected);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn closing_a_recording_pane_writes_the_disconnect_marker() {
        let dir = journal_fixture("close");
        let (command_tx, commands) = channel();
        let (_event_tx, event_rx) = channel();
        let mut ws = Workspace::new(command_tx, event_rx);
        ws.set_journal_dir(Some(dir.clone()));
        let pane = connected_ssh_pane(&mut ws, &commands);
        ws.start_journal(pane).unwrap();
        ws.event(Event::Bytes {
            pane,
            bytes: b"x".to_vec(),
        });
        ws.close(pane);
        let files: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        let text = std::fs::read_to_string(&files[0]).unwrap();
        assert_eq!(text, "ptsr-journal;1\nS\nO 1\nX disconnect\n");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A verdict describes the folder the session ran with. Once the store says
    /// that folder is gone, the page must not keep claiming a confirmed channel
    /// for a grant that no longer exists; a refusal, on the other hand, leaves
    /// the folder in effect and its verdict still describes it.
    #[test]
    fn revoking_the_folder_drops_the_verdict_but_a_refused_revoke_keeps_it() {
        let (command_tx, commands) = channel();
        let (_event_tx, event_rx) = channel();
        let mut ws = Workspace::new(command_tx, event_rx);
        ws.share_set("test".into(), PathBuf::from("C:/share"));
        assert!(matches!(
            commands.try_recv().unwrap(),
            Command::SetRdpShare { .. }
        ));
        assert!(
            !ws.share.describes("test"),
            "the answer is still on its way"
        );
        ws.event(Event::RdpShare {
            request: ws.share.pending_id().unwrap(),
            profile: "test".into(),
            root: Some(PathBuf::from("C:/share")),
            error: None,
        });
        ws.event(Event::RdpDrive {
            profile: "test".into(),
            folder: PathBuf::from("C:/share"),
            state: None,
        });
        assert_eq!(
            ws.drive.outcome("test", ws.share.root()),
            Some(&DriveOutcome::Attached)
        );

        // The store refuses this revoke: the folder stays, so does its verdict.
        ws.share_clear("test".into());
        assert!(matches!(
            commands.try_recv().unwrap(),
            Command::ClearRdpShare { .. }
        ));
        ws.event(Event::RdpShare {
            request: ws.share.pending_id().unwrap(),
            profile: "test".into(),
            root: Some(PathBuf::from("C:/share")),
            error: Some("profile is locked".into()),
        });
        assert_eq!(
            ws.drive.outcome("test", ws.share.root()),
            Some(&DriveOutcome::Attached),
            "the folder is still in effect, so the measurement still describes it"
        );

        // The next revoke is taken: no folder is left, so nothing may claim a channel.
        ws.share_clear("test".into());
        let _ = commands.try_recv();
        ws.event(Event::RdpShare {
            request: ws.share.pending_id().unwrap(),
            profile: "test".into(),
            root: None,
            error: None,
        });
        assert_eq!(ws.share.root(), None);
        assert_eq!(
            ws.drive.outcome("test", ws.share.root()),
            None,
            "a confirmed channel cannot outlive the folder it was measured with"
        );
    }

    /// Opening the page again is a read, not a new measurement: the verdict of a
    /// session that ran with exactly this folder must survive it. Only a folder
    /// that differs from the measured one hides the verdict.
    #[test]
    fn opening_the_page_again_keeps_the_verdict_of_the_same_folder() {
        let (command_tx, commands) = channel();
        let (_event_tx, event_rx) = channel();
        let mut ws = Workspace::new(command_tx, event_rx);
        ws.event(Event::RdpDrive {
            profile: "test".into(),
            folder: PathBuf::from("C:/share"),
            state: None,
        });
        ws.share_set("test".into(), PathBuf::from("C:/share"));
        let _ = commands.try_recv();
        ws.event(Event::RdpShare {
            request: ws.share.pending_id().unwrap(),
            profile: "test".into(),
            root: Some(PathBuf::from("C:/share")),
            error: None,
        });
        assert_eq!(
            ws.drive.outcome("test", ws.share.root()),
            Some(&DriveOutcome::Attached),
            "the session measured this very folder, so its verdict still stands"
        );

        ws.share_load("test".into());
        let _ = commands.try_recv();
        ws.event(Event::RdpShare {
            request: ws.share.pending_id().unwrap(),
            profile: "test".into(),
            root: Some(PathBuf::from("C:/share")),
            error: None,
        });
        assert_eq!(
            ws.drive.outcome("test", ws.share.root()),
            Some(&DriveOutcome::Attached),
            "re-reading the grant does not erase what the session measured"
        );

        ws.share_set("test".into(), PathBuf::from("C:/other"));
        let _ = commands.try_recv();
        ws.event(Event::RdpShare {
            request: ws.share.pending_id().unwrap(),
            profile: "test".into(),
            root: Some(PathBuf::from("C:/other")),
            error: None,
        });
        assert_eq!(
            ws.drive.outcome("test", ws.share.root()),
            None,
            "a folder that was never redirected has no verdict"
        );
    }

    #[test]
    fn another_profiles_verdict_survives_this_profiles_revoke() {
        let (command_tx, commands) = channel();
        let (_event_tx, event_rx) = channel();
        let mut ws = Workspace::new(command_tx, event_rx);
        ws.event(Event::RdpDrive {
            profile: "kept".into(),
            folder: PathBuf::from("C:/kept"),
            state: Some("wait-announce".into()),
        });
        ws.share_set("gone".into(), PathBuf::from("C:/gone"));
        let _ = commands.try_recv();
        ws.event(Event::RdpShare {
            request: ws.share.pending_id().unwrap(),
            profile: "gone".into(),
            root: Some(PathBuf::from("C:/gone")),
            error: None,
        });
        ws.event(Event::RdpDrive {
            profile: "gone".into(),
            folder: PathBuf::from("C:/gone"),
            state: None,
        });
        ws.share_clear("gone".into());
        let _ = commands.try_recv();
        ws.event(Event::RdpShare {
            request: ws.share.pending_id().unwrap(),
            profile: "gone".into(),
            root: None,
            error: None,
        });
        assert_eq!(
            ws.drive.outcome("kept", Some(&PathBuf::from("C:/kept"))),
            Some(&DriveOutcome::Unconfirmed("wait-announce".into())),
            "another profile still has its own grant"
        );
        assert_eq!(ws.drive.outcome("gone", ws.share.root()), None);
    }

    /// Two requests for one profile must never be in flight together: the
    /// backend answers them in whatever order it reaches them, and the older
    /// answer would then win — after another window revoked the folder, the
    /// page would keep showing a grant that no longer exists.
    #[test]
    fn a_second_request_waits_for_the_answer_of_the_only_one_in_flight() {
        let (command_tx, commands) = channel();
        let (_event_tx, event_rx) = channel();
        let mut ws = Workspace::new(command_tx, event_rx);
        assert!(ws.share_load("test".into()));
        assert!(matches!(
            commands.try_recv().unwrap(),
            Command::RdpShareStatus { .. }
        ));
        assert!(
            !ws.share_load("test".into()),
            "a refresh must wait for the read that is still out"
        );
        assert!(
            !ws.share_clear("test".into()),
            "a revoke must not race the read either"
        );
        assert!(
            commands.try_recv().is_err(),
            "no second command may leave the window while one answer is pending"
        );
        // The answer of the only request in flight is applied, even though the
        // store changed after the request left: it is the newest value this
        // window has asked about.
        ws.event(Event::RdpShare {
            request: ws.share.pending_id().unwrap(),
            profile: "test".into(),
            root: None,
            error: None,
        });
        assert_eq!(ws.share.root(), None);
        assert!(ws.share.describes("test"));
        // Only now may the waiting read go out, and its own answer is taken.
        assert!(
            ws.share_load("test".into()),
            "after the answer a read is allowed"
        );
        assert!(matches!(
            commands.try_recv().unwrap(),
            Command::RdpShareStatus { .. }
        ));
    }

    /// A read whose answer never arrives must not leave the page "Reading the
    /// grant…" with the picker, the revoke and the refresh disabled until the
    /// window is closed. The page deadline turns the record into an answer that
    /// keeps the folder still in effect, says why, and lets Refresh ask again.
    #[test]
    fn a_grant_read_that_never_answers_does_not_leave_the_page_reading() {
        let (command_tx, commands) = channel();
        let (_event_tx, event_rx) = channel();
        let mut ws = Workspace::new(command_tx, event_rx);
        assert!(ws.share_load("test".into()));
        assert!(matches!(
            commands.try_recv().unwrap(),
            Command::RdpShareStatus { .. }
        ));
        assert!(!ws.share.describes("test"), "the answer is still out");
        assert!(
            !ws.expire_share(Instant::now()),
            "a read inside its deadline keeps waiting"
        );
        assert!(!ws.share.describes("test"));

        let late = Instant::now() + share::ANSWER_LIMIT + std::time::Duration::from_secs(1);
        assert!(
            ws.expire_share(late),
            "the page stops reading at the deadline"
        );
        assert!(
            ws.share.describes("test"),
            "the page has an answer it can show instead of a spinner"
        );
        assert!(
            ws.share.error().is_some(),
            "the page says why the value may be old"
        );
        assert!(
            ws.share_load("test".into()),
            "Refresh is possible again: the dead request no longer blocks the slot"
        );
        assert!(matches!(
            commands.try_recv().unwrap(),
            Command::RdpShareStatus { .. }
        ));
    }

    #[test]
    fn expired_grant_answer_cannot_complete_a_retry_for_the_same_profile() {
        let (command_tx, commands) = channel();
        let (_event_tx, event_rx) = channel();
        let mut ws = Workspace::new(command_tx, event_rx);
        assert!(ws.share_clear("test".into()));
        let Command::ClearRdpShare { request: old, .. } = commands.try_recv().unwrap() else {
            panic!("expected a revoke")
        };
        assert!(ws.expire_share(Instant::now() + share::ANSWER_LIMIT));
        assert!(ws.share_load("test".into()));
        let Command::RdpShareStatus { request, .. } = commands.try_recv().unwrap() else {
            panic!("expected a refresh")
        };
        assert_ne!(request, old);
        ws.event(Event::RdpShareUnavailable {
            request: old,
            profile: "test".into(),
            error: "old read failure".into(),
        });
        ws.event(Event::RdpShare {
            request: old,
            profile: "test".into(),
            root: Some("old".into()),
            error: Some("late refusal".into()),
        });
        assert!(!ws.share.describes("test"), "late refusal consumed retry");
        assert_eq!(ws.share.error(), None);
        ws.event(Event::RdpShare {
            request,
            profile: "test".into(),
            root: Some("new".into()),
            error: None,
        });
        assert_eq!(ws.share.root(), Some(&PathBuf::from("new")));
    }

    /// A request for another profile is not a duplicate: the page left the
    /// first profile behind, so its answer must be dropped and this one sent.
    #[test]
    fn a_request_for_another_profile_is_still_sent() {
        let (command_tx, commands) = channel();
        let (_event_tx, event_rx) = channel();
        let mut ws = Workspace::new(command_tx, event_rx);
        assert!(ws.share_load("first".into()));
        let _ = commands.try_recv();
        assert!(ws.share_load("second".into()));
        assert!(matches!(
            commands.try_recv().unwrap(),
            Command::RdpShareStatus { .. }
        ));
        ws.event(Event::RdpShare {
            request: ws.share.pending_id().unwrap(),
            profile: "first".into(),
            root: Some(PathBuf::from("C:/first")),
            error: None,
        });
        assert_eq!(
            ws.share.root(),
            None,
            "an answer for the profile the page left behind is not shown"
        );
    }
}
