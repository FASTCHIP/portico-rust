use crate::app::CommandSink;
use portico_model::{
    Command, Entry, Event, Language, PaneId, ProfileMeta, Protocol, Settings, Snapshot, Stage,
    command_queue::{MAX_PANES, MAX_RDP_INPUT, RDP_INPUT_CANCELLED, SubmitError},
    interchange::{Operation, ResultEvent},
};
use std::{
    collections::VecDeque,
    sync::mpsc::{Receiver, TryRecvError},
    time::{Duration, Instant},
};

mod interactive;
mod panes;
mod tree;
pub(crate) use panes::{Group, Split};

pub(crate) struct Tab {
    pub id: PaneId,
    pub title: String,
    pub protocol: Option<Protocol>,
    pub stage: Stage,
    pub message: String,
    pub content: Content,
    pub sftp: Sftp,
    pub metrics: Option<portico_model::MetricsState>,
    interactive: Option<interactive::Login>,
}

pub(crate) enum Content {
    Terminal(Box<crate::vt::Terminal>),
    Desktop(crate::rdp_view::Desktop),
}

impl Tab {
    pub fn term_mut(&mut self) -> Option<&mut crate::vt::Terminal> {
        match &mut self.content {
            Content::Terminal(term) => Some(term),
            Content::Desktop(_) => None,
        }
    }
    pub fn is_searching(&self) -> bool {
        matches!(&self.content, Content::Terminal(term) if term.find.is_some())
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
    pub ready: bool,
    pub offline: bool,
    pub tabs: Vec<Tab>,
    pub groups: Vec<Group>,
    pub active: Option<PaneId>,
    pub selected: Option<String>,
    pub recent: Vec<String>,
    pub notice: String,
    pub challenges: VecDeque<Challenge>,
    pub geometry: (u16, u16),
    next_id: u64,
}

impl Workspace {
    pub fn new(tx: impl Into<CommandSink>, rx: Receiver<Event>) -> Self {
        Self {
            tx: tx.into(),
            rx,
            editors: Vec::new(),
            exchange: crate::exchange::Exchange::default(),
            snapshot: Snapshot::default(),
            ready: false,
            offline: false,
            tabs: vec![],
            groups: vec![],
            active: None,
            selected: None,
            recent: vec![],
            notice: String::new(),
            challenges: VecDeque::new(),
            geometry: (80, 24),
            next_id: 0,
        }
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
                    && let Some(term) = self.tab_mut(pane).and_then(Tab::term_mut)
                {
                    term.count_input(len);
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
            self.recent.retain(|id| id != &p.id);
            self.recent.insert(0, p.id.clone());
            self.recent.truncate(8);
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
    }
    pub fn set_active(&mut self, next: Option<PaneId>) {
        if self.active != next {
            if let Some(previous) = self.active {
                self.release_rdp(previous);
            }
            self.active = next;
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
            interactive: interactive.then(interactive::Login::default),
        });
        Some(pane)
    }
    pub fn close(&mut self, pane: PaneId) {
        let Some(index) = self.tabs.iter().position(|tab| tab.id == pane) else {
            return;
        };
        let tab = self.tabs.remove(index);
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
    }
    pub fn settings(&mut self, settings: Settings) {
        if self.send(Command::SaveSettings(settings.clone())) {
            self.snapshot.settings = settings;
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
            Event::Snapshot(snapshot) => {
                self.snapshot = snapshot;
                self.ready = true;
                if self.profile().is_none() {
                    self.selected = None;
                }
                self.recent
                    .retain(|id| self.snapshot.profiles.iter().any(|p| &p.id == id));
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
                if let Some(tab) = self.tab_mut(pane).filter(|tab| {
                    !tab.ended()
                        && (tab.stage != Stage::Connected
                            || matches!(stage, Stage::Closed | Stage::Failed | Stage::Connected))
                }) {
                    tab.stage = stage;
                    tab.message = message;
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
}
