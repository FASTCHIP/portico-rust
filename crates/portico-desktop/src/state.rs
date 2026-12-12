use crate::app::CommandSink;
use portico_model::{
    Command, Entry, Event, Language, PaneId, ProfileMeta, Protocol, Settings, Snapshot, Stage,
    command_queue::{MAX_PANES, MAX_RDP_INPUT, RDP_INPUT_CANCELLED, SubmitError},
    interchange::{Operation, ResultEvent},
};
use std::{
    collections::{HashMap, VecDeque},
    sync::mpsc::{Receiver, TryRecvError},
    time::{Duration, Instant},
};

mod forwards;
mod history;
mod interactive;
mod layout;
mod panes;
mod selection;
mod tree;
pub(crate) use forwards::SavedForwards;
pub(crate) use history::{Durations, human_duration};
pub(crate) use panes::{Group, Split};
pub(crate) use selection::ClickMods;

/// How many last-known session durations the Home view keeps.
const DURATION_LIMIT: usize = 8;

/// A connection that has not been closed yet: which profile it belongs to and
/// how long it has been open. Only a session that reached `Connected` is timed,
/// so a failed attempt never shows up as a "duration".
struct SessionStart {
    profile: String,
    since: Instant,
    connected: bool,
}

pub(crate) struct Tab {
    pub id: PaneId,
    pub title: String,
    pub protocol: Option<Protocol>,
    pub stage: Stage,
    pub message: String,
    pub content: Content,
    pub sftp: Sftp,
    pub metrics: Option<portico_model::MetricsState>,
    /// Content-free session journal; `Some` only after explicit consent.
    pub journal: Option<portico_model::SessionJournal>,
    /// This pane's terminal appearance: the saved settings as a base plus the
    /// deviations the user set for this session only.
    pub style: portico_terminal::style::SessionStyle,
    interactive: Option<interactive::Login>,
}

/// Saved settings are the base appearance of every new session. A value the
/// interface no longer offers is replaced by the default size, never clamped,
/// so a session never renders a font the user cannot choose.
fn base_appearance(settings: &Settings) -> portico_terminal::style::Appearance {
    use portico_terminal::style::{Appearance, FONT_SIZES, Theme};
    let theme = match settings.theme {
        portico_model::Theme::Light => Theme::Light,
        portico_model::Theme::Dark => Theme::Dark,
        portico_model::Theme::BlackGreen => Theme::BlackGreen,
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
    fn new_style(settings: &Settings) -> portico_terminal::style::SessionStyle {
        portico_terminal::style::SessionStyle::new(base_appearance(settings))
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
        self.journal = portico_model::SessionJournal::open(path, consent, limit_entries)?;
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
    pub path: String,
    pub address: String,
    pub entries: Vec<Entry>,
    pub pending: Option<u64>,
    pub deadline: Option<Instant>,
    pub list_error: String,
    pub message: String,
    /// (directory, optional basename); no selection means upload to the root view.
    pub selection: Option<(String, Option<String>)>,
    pub branches: std::collections::BTreeMap<String, Vec<Entry>>,
    pub branch_pending: Option<(u64, String, Instant)>,
}

pub(crate) enum Challenge {
    Jump {
        pane: PaneId,
        step: portico_model::JumpStep,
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
    /// Open connections that are still timing, keyed by pane.
    sessions: HashMap<PaneId, SessionStart>,
    pub notice: String,
    pub challenges: VecDeque<Challenge>,
    pub geometry: (u16, u16),
    /// Last layout record handed to the backend; skips redundant writes.
    layout_saved: String,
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
            sessions: HashMap::new(),
            notice: String::new(),
            challenges: VecDeque::new(),
            geometry: (80, 24),
            layout_saved: String::new(),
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
            .expect("Portico ID space exhausted");
        self.next_id
    }
    pub fn send(&mut self, command: Command) -> bool {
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
        for tab in &mut self.tabs {
            tab.clear_interactive_prompt();
            if !tab.ended() {
                tab.stage = Stage::Failed;
                tab.sftp = Sftp::default();
                if let Content::Desktop(view) = &mut tab.content {
                    *view = Default::default();
                }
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
        self.open_with_mode(profile, false);
    }
    fn open_with_mode(&mut self, profile: Option<ProfileMeta>, interactive: bool) {
        let Some(pane) = self.spawn_pane(profile.as_ref(), interactive) else {
            return;
        };
        if let Some(p) = &profile {
            history::push_recent(&mut self.recent, &p.id, 8);
            self.sessions.insert(
                pane,
                SessionStart {
                    profile: p.id.clone(),
                    since: Instant::now(),
                    connected: false,
                },
            );
        }
        self.groups.push(Group {
            id: pane,
            panes: vec![pane],
            split: Split::One,
            focus: pane,
            target: profile,
            interactive,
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
    pub fn send_rdp(&mut self, pane: PaneId, events: Vec<portico_model::rdp::Input>) {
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
    pub fn reconnect_rdp(&mut self, pane: PaneId) {
        if self.offline
            || self.active != Some(pane)
            || !self
                .tab(pane)
                .is_some_and(|t| t.ended() && t.protocol == Some(Protocol::Rdp))
        {
            return;
        }
        let Some(target) = self.group(pane).and_then(|g| g.target.as_ref()) else {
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
        self.open(Some(profile));
        if self.active != Some(pane) {
            self.close(pane);
        }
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
    fn spawn_pane(&mut self, profile: Option<&ProfileMeta>, interactive: bool) -> Option<PaneId> {
        if self.tabs.len() >= MAX_PANES {
            self.notice = self
                .snapshot
                .settings
                .language
                .text("Достигнут предел открытых панелей.", "Too many open panes.")
                .into();
            return None;
        }
        let pane = self.id();
        let (cols, rows) = self.geometry;
        let command = match profile {
            Some(p) if interactive => Command::ConnectInteractive {
                pane,
                target: p.clone(),
                cols,
                rows,
            },
            Some(p) => Command::ConnectChecked {
                pane,
                target: p.clone(),
                cols,
                rows,
            },
            None => Command::OpenLocal { pane, cols, rows },
        };
        if !self.send(command) {
            return None;
        }
        self.tabs.push(Tab {
            id: pane,
            stage: Stage::Connecting,
            title: profile.map(|p| p.name.clone()).unwrap_or_default(),
            protocol: profile.map(|p| p.protocol),
            message: String::new(),
            content: if profile.is_some_and(|p| p.protocol == Protocol::Rdp) {
                Content::Desktop(Default::default())
            } else {
                Content::Terminal(Box::new(crate::vt::Terminal::new(
                    cols,
                    rows,
                    self.snapshot.settings.history,
                )))
            },
            sftp: Sftp::default(),
            metrics: None,
            journal: None,
            style: Tab::new_style(&self.snapshot.settings),
            interactive: interactive.then(interactive::Login::default),
        });
        Some(pane)
    }
    pub fn close(&mut self, pane: PaneId) {
        let Some(index) = self.tabs.iter().position(|tab| tab.id == pane) else {
            return;
        };
        let mut tab = self.tabs.remove(index);
        // A closing pane ends its journal with a normalized reason; the model
        // writes `X disconnect` and closes the file.
        tab.stop_journal("disconnect");
        if let Some(session) = self.sessions.remove(&pane)
            && session.connected
        {
            // Only a session that actually connected has a duration worth showing.
            self.durations.record(
                &session.profile,
                session.since.elapsed().as_millis(),
                DURATION_LIMIT,
            );
        }
        self.challenges.retain(|c| c.pane() != pane);
        if !tab.ended() {
            self.send(Command::Close(pane));
        }
        let mut fallback = None;
        if let Some(g) = self.groups.iter_mut().find(|g| g.panes.contains(&pane)) {
            g.panes.retain(|id| *id != pane);
            if g.focus == pane
                && let Some(id) = g.panes.first()
            {
                g.focus = *id;
            }
            fallback = g.panes.first().map(|_| g.focus);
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
        let result = match edit {
            ForwardsEdit::Add(rule) => self.forwards.add(rule).map_err(|message| {
                format!(
                    "{}: {message}",
                    language.text("Правило не сохранено", "Saved rule refused")
                )
            }),
            ForwardsEdit::Remove(id) => {
                if self.forwards.remove(&id) {
                    Ok(())
                } else {
                    Err(format!(
                        "{}: {id}",
                        language.text("Правило не найдено", "Saved rule not found")
                    ))
                }
            }
            ForwardsEdit::ToggleAuto(id) => {
                let next = self.forwards.list().get(&id).map(|rule| !rule.auto_start);
                match next {
                    Some(on) if self.forwards.set_auto_start(&id, on) => Ok(()),
                    _ => Err(format!(
                        "{}: {id}",
                        language.text("Правило не найдено", "Saved rule not found")
                    )),
                }
            }
        };
        if let Err(message) = result {
            self.notice = message;
            return;
        }
        if let Some(text) = self.forwards.text()
            && !self.send(Command::SaveForwards(text))
        {
            self.notice = language
                .text(
                    "Канал к хранилищу закрыт: список туннелей не сохранён.",
                    "The store channel is closed: the tunnel list was not saved.",
                )
                .into();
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
            tab.sftp.entries.clear();
            tab.sftp.clear_tree();
            tab.sftp.message.clear();
        }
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
        if self.editors.len() >= portico_model::MAX_EDITOR_DOCUMENTS {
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
                self.layout_ready = true;
                self.restore_layout(&text);
            }
            // The saved forward rules arrive once at startup, empty included: a
            // list this process has not seen is never overwritten by a click.
            Event::Forwards(text) => self.forwards = SavedForwards::load(&text),
            Event::Snapshot(snapshot) => {
                self.book_epoch = self.book_epoch.wrapping_add(1);
                self.snapshot = snapshot;
                self.ready = true;
                // Deleted rows leave the multi-selection; a profile that vanished
                // must never stay in a batch that is about to be saved.
                let ids: Vec<String> = self
                    .snapshot
                    .profiles
                    .iter()
                    .map(|p| p.id.clone())
                    .collect();
                self.selection.retain(|id| ids.iter().any(|v| v == id));
                if self.profile().is_none() {
                    self.unpick();
                }
                self.recent
                    .retain(|id| self.snapshot.profiles.iter().any(|p| &p.id == id));
                let ids: Vec<&str> = self
                    .snapshot
                    .profiles
                    .iter()
                    .map(|p| p.id.as_str())
                    .collect();
                self.durations.retain(|id| ids.contains(&id));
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
                            || matches!(stage, Stage::Closed | Stage::Failed | Stage::Connected))
                }) {
                    tab.stage = stage;
                    tab.message = message;
                    reached_connected = stage == Stage::Connected;
                    if tab.ended() || tab.stage == Stage::Connected {
                        tab.clear_interactive_prompt();
                        self.challenges.retain(|c| c.pane() != pane);
                    }
                    if let Some(tab) = self.tab_mut(pane).filter(|tab| tab.ended()) {
                        tab.sftp = Sftp::default();
                        tab.metrics = Some(portico_model::MetricsState::Ended);
                        if let Content::Desktop(view) = &mut tab.content {
                            *view = Default::default();
                        }
                    }
                }
                if reached_connected && let Some(session) = self.sessions.get_mut(&pane) {
                    // Timing starts at the first real connection, not at the
                    // request: a refused attempt teaches nothing about a session.
                    session.connected = true;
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
            Event::Bytes { pane, bytes } => {
                if let Some(tab) = self
                    .tab_mut(pane)
                    .filter(|tab| tab.interactive.is_none() || tab.stage == Stage::Connected)
                {
                    let live = !tab.ended();
                    if let Some(journal) = tab.journal.as_mut() {
                        journal.output(bytes.len());
                    }
                    let Some(term) = tab.term_mut() else {
                        return;
                    };
                    let answer = term.process(&bytes);
                    if live && !answer.is_empty() {
                        self.send(Command::Input {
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
            Event::TunnelStatus { pane, ports } => {
                if let Some(tab) = self.tab_mut(pane).filter(|t| t.connected_ssh()) {
                    tab.sftp.tunnel_ports = ports;
                }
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
    use std::sync::mpsc::channel;

    #[test]
    fn session_style_takes_saved_settings_as_its_base_without_clamping() {
        let mut settings = Settings {
            font_size: 16,
            theme: portico_model::Theme::Dark,
            copy_on_select: false,
            ..Settings::default()
        };
        let base = base_appearance(&settings);
        assert_eq!(base.font_size, 16);
        assert_eq!(base.theme, portico_terminal::style::Theme::Dark);
        assert!(!base.copy_on_select);
        assert_eq!(base.cursor, portico_terminal::style::CursorShape::Block);
        // A size the interface no longer offers falls back to the default, and
        // the setting itself is not rewritten behind the user's back.
        settings.font_size = 13;
        assert_eq!(base_appearance(&settings).font_size, 14);
        assert_eq!(settings.font_size, 13);
        settings.font_size = 0;
        assert_eq!(base_appearance(&settings).font_size, 14);
        // Every offered size is passed through unchanged.
        for size in portico_terminal::style::FONT_SIZES {
            settings.font_size = size;
            assert_eq!(base_appearance(&settings).font_size, size);
        }
        settings.theme = portico_model::Theme::BlackGreen;
        assert_eq!(
            base_appearance(&settings).theme,
            portico_terminal::style::Theme::BlackGreen
        );
        settings.theme = portico_model::Theme::Light;
        assert_eq!(
            base_appearance(&settings).theme,
            portico_terminal::style::Theme::Light
        );
    }

    #[test]
    fn per_session_style_overrides_leave_the_saved_settings_alone() {
        let settings = Settings::default();
        let mut style = Tab::new_style(&settings);
        assert_eq!(style.resolved().font_size, settings.font_size);
        style.set_font_size(20).expect("20 is offered");
        style.set_cursor(portico_terminal::style::CursorShape::Beam);
        assert_eq!(style.resolved().font_size, 20);
        assert_eq!(
            style.resolved().cursor,
            portico_terminal::style::CursorShape::Beam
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
        use portico_model::Theme;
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
        let dir =
            std::env::temp_dir().join(format!("portico-journal-{}-{name}", std::process::id()));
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
            text, "portico-journal;1\nS\nO 15\nI 10\n",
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
        assert_eq!(text, "portico-journal;1\nS\nO 1\nX disconnect\n");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
