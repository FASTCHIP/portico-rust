mod dialogs;
mod interactive;
#[cfg(test)]
mod lane_tests;
mod mux;
#[cfg(test)]
mod mux_tests;
mod pane_ui;
mod relief;
mod sidebar;
mod splitter;
pub(crate) mod tags;
pub(crate) use tags::parse_tags;
#[cfg(test)]
mod tree_drag_tests;
mod visible;
use relief::raised;

use crate::{
    forms::{Dialog, ProfileForm, Secret},
    rgb,
    state::{Tab, Workspace, stage_name},
};
use eframe::egui::{
    self, Align, Button, CornerRadius, Frame, Key, Layout, RichText, ScrollArea, Sense, Stroke, Ui,
    UiBuilder, Vec2,
};
use ptsr_model::{
    Command, Event, Language, PaneId, ProfileMeta, Protocol, Settings, Stage, Theme,
    command_queue::{CommandSender, SubmitError},
    palette::Palette,
};
use std::{
    collections::{BTreeMap, HashSet},
    sync::mpsc::{Receiver, Sender},
    time::Duration,
};

/// Direct sink for the startup-error window and standalone fixtures, or the
/// bounded controller sender. The direct sink is never forwarded to a controller.
pub enum CommandSink {
    Controller(CommandSender),
    Standalone(Sender<Command>),
}
impl From<CommandSender> for CommandSink {
    fn from(tx: CommandSender) -> Self {
        Self::Controller(tx)
    }
}
impl From<Sender<Command>> for CommandSink {
    fn from(tx: Sender<Command>) -> Self {
        Self::Standalone(tx)
    }
}
impl CommandSink {
    pub(crate) fn send(&self, command: Command) -> Result<(), SubmitError> {
        match self {
            Self::Controller(tx) => tx.send(command),
            Self::Standalone(tx) => tx.send(command).map_err(|_| SubmitError::Disconnected),
        }
    }
}

/// Start the native window on the caller's UI thread. The host supplies the initial snapshot.
pub fn run(command_tx: impl Into<CommandSink>, event_rx: Receiver<Event>) -> eframe::Result<()> {
    run_with(command_tx, event_rx, None)
}

/// Starts the workspace with an optional directory for session journals.
///
/// The host passes its private profile directory; without one the Journal
/// button still opens the consent dialog but recording stays unavailable, so a
/// caller that only has a command sink never writes files.
pub fn run_with(
    command_tx: impl Into<CommandSink>,
    event_rx: Receiver<Event>,
    journal_dir: Option<std::path::PathBuf>,
) -> eframe::Result<()> {
    let command_tx = command_tx.into();
    eframe::run_native(
        "PTSR",
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_icon(crate::app_icon())
                .with_inner_size([1120.0, 720.0])
                .with_min_inner_size([650.0, 420.0]),
            renderer: eframe::Renderer::Glow,
            ..Default::default()
        },
        Box::new(move |_| {
            Ok(Box::new(PtsrApp::new_with_journal(
                command_tx,
                event_rx,
                journal_dir.clone(),
            )))
        }),
    )
}

/// An independent view with no transport or persistent UI storage of its own.
pub struct PtsrApp {
    ws: Workspace,
    sidebar: bool,
    sidebar_drag: Option<splitter::Drag>,
    files: bool,
    // A reconnect can replace the transport between frames without changing panes.
    observed_ssh: Option<(PaneId, u64)>,
    watching: Option<(PaneId, u64)>,
    query: String,
    favorites_only: bool,
    active_group: Option<ptsr_model::DynamicGroup>,
    group_draft: Option<ptsr_model::DynamicGroup>,
    book_index: sidebar::TreeIndex,
    folded: HashSet<String>,
    folder: String,
    dialog: Option<Dialog>,
    challenge_secret: Secret,
    challenge_pane: Option<PaneId>,
    challenge_key: Option<dialogs::LoginKey>,
    shown_interactive: Option<(PaneId, u64)>,
    focus_terminal: bool,
    link_sizes: BTreeMap<PaneId, (u16, u16)>,
    /// A Ctrl/Shift row click waits for the frame's full row order before the
    /// range is resolved, so a Shift-click covers exactly the drawn rows.
    pending_click: Option<(String, crate::state::ClickMods)>,
}
impl PtsrApp {
    pub fn new(command_tx: impl Into<CommandSink>, event_rx: Receiver<Event>) -> Self {
        Self::new_with_journal(command_tx, event_rx, None)
    }

    /// Builds the window and hands the host's private journal directory to the
    /// workspace; `None` keeps session recording unavailable.
    pub fn new_with_journal(
        command_tx: impl Into<CommandSink>,
        event_rx: Receiver<Event>,
        journal_dir: Option<std::path::PathBuf>,
    ) -> Self {
        let mut ws = Workspace::new(command_tx, event_rx);
        ws.set_journal_dir(journal_dir);
        Self {
            ws,
            sidebar: true,
            sidebar_drag: None,
            files: false,
            observed_ssh: None,
            watching: None,
            query: String::new(),
            favorites_only: false,
            active_group: None,
            group_draft: None,
            book_index: Default::default(),
            folded: HashSet::new(),
            folder: String::new(),
            dialog: None,
            challenge_secret: Secret::default(),
            challenge_pane: None,
            challenge_key: None,
            shown_interactive: None,
            focus_terminal: false,
            link_sizes: BTreeMap::new(),
            pending_click: None,
        }
    }
    /// Render a frame into an egui root UI (also usable by renderer-independent tests).
    pub fn show(&mut self, ui: &mut Ui) {
        self.ws.poll();
        // Persist the arrangement only when it changed; no-op on a quiet frame.
        self.ws.sync_layout();
        for ed in &mut self.ws.editors {
            ed.guard_hidden_close(ui.ctx());
        }
        // Keep only non-sensitive folder drafts available for copying or
        // cancelling. Their submit buttons require a live session list.
        if self.ws.offline
            && !matches!(
                self.dialog,
                Some(
                    Dialog::About
                        | Dialog::Folder(_)
                        | Dialog::FolderTags { .. }
                        | Dialog::RenameFolder { .. }
                )
            )
        {
            self.dialog = None;
        }
        ui.ctx().request_repaint_after(Duration::from_millis(32));
        let settings = self.ws.snapshot.settings.clone();
        appearance(ui.ctx(), &settings);
        let p = settings.theme.palette();
        let lang = settings.language;
        let style = visual(settings.theme, p);
        let theme = match settings.theme {
            Theme::Light => egui::Theme::Light,
            Theme::Dark | Theme::BlackGreen => egui::Theme::Dark,
        };
        ui.ctx().set_theme(theme);
        ui.ctx().set_style_of(theme, style.clone());
        ui.set_style(style);
        let previous = self.ws.active;
        let embedded = ui.ctx().embed_viewports();
        let blocked = (embedded && self.ws.editors.iter().any(|ed| !ed.hidden))
            || self.dialog.is_some()
            || self.ws.exchange.opened()
            || !self.ws.challenges.is_empty();
        let last_interactive = self.shown_interactive.take();
        let interactive = self.ws.active_interactive();
        // Hold text from a visible round away from the rest of the window, even
        // if a click changes tabs or opens another dialog in this same frame.
        let mut prompt_text = last_interactive
            .map(|_| Self::take_prompt_text(ui))
            .unwrap_or_default();
        let graphical = self
            .ws
            .active_tab()
            .is_some_and(|tab| tab.protocol == Some(Protocol::Rdp));
        if !blocked && interactive.is_none() && last_interactive.is_none() && !graphical {
            // Use the modifiers at keydown, not those left at the end of the frame.
            let (mut local, mut find) = (false, false);
            ui.input_mut(|i| {
                i.events.retain(|event| {
                    let egui::Event::Key {
                        key,
                        pressed: true,
                        repeat: false,
                        modifiers,
                        ..
                    } = event
                    else {
                        return true;
                    };
                    if !modifiers.ctrl || !modifiers.shift || modifiers.alt || modifiers.mac_cmd {
                        return true;
                    }
                    match key {
                        Key::T => local = true,
                        Key::F => find = true,
                        _ => return true,
                    }
                    false
                })
            });
            if local {
                self.ws.local();
            }
            if find {
                self.open_find();
            }
        }
        // Never intercept readline Ctrl+K, remote RDP input, authentication or editor prompts.
        if !blocked && self.ws.active.is_none() && last_interactive.is_none() && interactive.is_none()
            && ui.input_mut(|i| {
                let pressed=i.events.iter().any(|e| matches!(e,egui::Event::Key { key:Key::K,pressed:true,repeat:false,modifiers,.. } if modifiers.ctrl && !modifiers.shift && !modifiers.alt && !modifiers.mac_cmd));
                pressed && i.consume_key(egui::Modifiers::CTRL, Key::K)
            }) {
            self.sidebar = true;
            self.files = false;
            ui.memory_mut(|m|m.request_focus(egui::Id::new("session-filter")));
        }
        ui.scope(|ui| {
            if blocked {
                ui.disable();
            }
            self.sync_files();
            self.top(ui, lang, p);
            let (body, _) = ui.allocate_exact_size(
                Vec2::new(
                    ui.available_width(),
                    (ui.available_height() - if self.watching.is_some() { 52.0 } else { 25.0 })
                        .max(0.0),
                ),
                Sense::hover(),
            );
            ui.painter().rect_filled(body, 0.0, rgb(p.panel));
            let mut work = body;
            if self.sidebar {
                let (left, right) = self.split_sidebar(ui, body, &settings);
                work = right;
                let mut left_ui = ui.new_child(
                    UiBuilder::new()
                        .id_salt("sidebar")
                        .max_rect(left)
                        .layout(Layout::top_down(Align::Min)),
                );
                left_ui.set_clip_rect(left.intersect(ui.clip_rect()));
                self.sidebar_ui(&mut left_ui, lang, p);
            } else {
                self.sidebar_drag = None;
            }
            let mut content = ui.new_child(
                UiBuilder::new()
                    .id_salt("workspace")
                    .max_rect(work)
                    .layout(Layout::top_down(Align::Min)),
            );
            content.set_clip_rect(work.intersect(ui.clip_rect()));
            self.tabs(&mut content, lang, p);
            if self.ws.active != previous {
                self.focus_terminal = true;
                self.sync_files();
                ui.ctx().request_repaint();
            }
            let blocked = blocked
                || (embedded && self.ws.editors.iter().any(|ed| !ed.hidden))
                || self.dialog.is_some()
                || self.ws.exchange.opened();
            if let Some(id) = self.ws.active {
                if !blocked && let Some(key) = self.ws.active_interactive() {
                    if last_interactive == Some(key) {
                        content.input_mut(|i| i.events.append(&mut prompt_text));
                    }
                    if self.interactive_login_ui(
                        &mut content,
                        lang,
                        key,
                        last_interactive != Some(key),
                    ) {
                        self.shown_interactive = Some(key);
                    }
                    if last_interactive == Some(key) {
                        Self::take_prompt_text(&content);
                    }
                } else {
                    let block_input = blocked || last_interactive.is_some();
                    if block_input {
                        self.ws.release_rdp(id);
                    }
                    self.work_area(&mut content, id, &settings, block_input);
                }
            } else {
                self.home(&mut content, lang, p);
            }
            self.status(ui, lang, p);
        });
        if !self.ws.challenges.is_empty() {
            self.challenge(ui.ctx(), lang);
        } else {
            if self.challenge_pane.take().is_some() {
                self.challenge_secret = Secret::default();
                self.challenge_key = None;
            }
            if (!embedded || self.ws.editors.iter().all(|ed| ed.hidden))
                && self.ws.exchange.opened()
            {
                if let Some(op) = self.ws.exchange.ui(ui.ctx(), lang) {
                    self.ws.send(Command::Interchange(op));
                }
            } else {
                self.modal(ui.ctx(), lang);
            }
        }
        if !embedded || self.ws.challenges.is_empty() {
            for mut ed in std::mem::take(&mut self.ws.editors) {
                if ed.hidden {
                    self.ws.editors.push(ed);
                    continue;
                }
                let connected =
                    !self.ws.offline && self.ws.tab(ed.pane).is_some_and(Tab::connected_ssh);
                match ed.show(ui.ctx(), lang, connected) {
                    crate::editor::Action::Close => {
                        if connected {
                            self.ws.send(Command::ForgetText {
                                pane: ed.pane,
                                doc: ed.doc,
                            });
                        }
                    }
                    act => {
                        if matches!(act, crate::editor::Action::Check) {
                            let sent = ed.body().is_some_and(|text| {
                                self.ws.send(Command::CheckText {
                                    pane: ed.pane,
                                    doc: ed.doc,
                                    text,
                                })
                            });
                            if !sent {
                                ed.receive(
                                    ptsr_model::EditorReply::Failed(self.ws.notice.clone()),
                                    lang,
                                );
                            }
                        }
                        if matches!(act, crate::editor::Action::Save) {
                            let encoding = ed.save_encoding();
                            let sent = ed.body().is_some_and(|text| {
                                self.ws.send(Command::SaveText {
                                    pane: ed.pane,
                                    doc: ed.doc,
                                    text,
                                    encoding,
                                })
                            });
                            if !sent {
                                ed.receive(
                                    ptsr_model::EditorReply::Failed(self.ws.notice.clone()),
                                    lang,
                                );
                            }
                        }
                        self.ws.editors.push(ed);
                    }
                }
            }
        }
    }
    fn take_prompt_text(ui: &Ui) -> Vec<egui::Event> {
        ui.input_mut(|i| {
            i.events
                .extract_if(.., |event| {
                    matches!(
                        event,
                        egui::Event::Text(_)
                            | egui::Event::Paste(_)
                            | egui::Event::Ime(_)
                            | egui::Event::Key {
                                key: Key::Backspace,
                                ..
                            }
                    )
                })
                .collect()
        })
    }
    fn sync_files(&mut self) {
        let ssh = self
            .ws
            .active_tab()
            .filter(|tab| tab.connected_ssh())
            .map(|tab| (tab.id, tab.ssh_generation));
        if self.observed_ssh != ssh {
            self.observed_ssh = ssh;
            self.files = ssh.is_some();
            if let Some((pane, _)) = ssh {
                self.sidebar = true;
                if self
                    .ws
                    .tab(pane)
                    .is_some_and(|tab| tab.sftp.address.is_empty() && !tab.sftp.address_draft)
                {
                    self.ws.list(pane, ".".into());
                }
            }
        }
        let next = ssh.filter(|_| self.ws.snapshot.settings.ssh_metrics && !self.ws.offline);
        if self.watching != next {
            if let Some((old, generation)) = self.watching
                && self
                    .ws
                    .tab(old)
                    .is_some_and(|tab| tab.connected_ssh() && tab.ssh_generation == generation)
            {
                if !self.ws.send(Command::WatchMetrics {
                    pane: old,
                    enable: false,
                }) {
                    return;
                }
                if let Some(t) = self.ws.tab_mut(old) {
                    t.metrics = None;
                }
            }
            self.watching = None;
            if let Some((pane, _)) = next
                && self.ws.send(Command::WatchMetrics { pane, enable: true })
            {
                self.watching = next;
                if let Some(tab) = self.ws.tab_mut(pane) {
                    tab.metrics = Some(ptsr_model::MetricsState::Opening);
                }
            }
        }
    }
    fn connect_selected(&mut self) {
        if self.ws.offline {
            return;
        }
        match self.ws.profile().cloned() {
            Some(p) if p.protocol == Protocol::Telnet => self.dialog = Some(Dialog::Telnet(p)),
            Some(_) => {
                self.ws.connect();
                self.focus_terminal = true;
            }
            _ => {}
        }
    }
    fn pick_profile(&mut self, id: &str, activate: bool) {
        self.ws.pick(id);
        if activate {
            self.connect_selected();
        }
    }
    fn set_theme(&mut self) {
        let mut s = self.ws.snapshot.settings.clone();
        s.theme = match s.theme {
            Theme::Light => Theme::Dark,
            Theme::Dark => Theme::BlackGreen,
            Theme::BlackGreen => Theme::Light,
        };
        self.ws.settings(s);
    }
    fn set_language(&mut self) {
        let mut s = self.ws.snapshot.settings.clone();
        s.language = if s.language == Language::Ru {
            Language::En
        } else {
            Language::Ru
        };
        self.ws.settings(s);
    }
    fn title(tab: &Tab, lang: Language) -> &str {
        if tab.protocol.is_none() {
            lang.text("Локальный терминал", "Local terminal")
        } else {
            &tab.title
        }
    }
    fn top(&mut self, ui: &mut Ui, lang: Language, p: Palette) {
        let t = |a, b| lang.text(a, b);
        let can_edit = self.ws.ready && !self.ws.offline;
        panel(ui, p.toolbar_bg, p.border, 4, |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui.add(raised(t("Сессии", "Sessions"))).clicked() {
                    self.sidebar = true;
                    self.files = false;
                }
                if ui
                    .add_enabled(can_edit, raised(t("Новая сессия", "New session")))
                    .clicked()
                {
                    self.new_profile();
                }
                if ui
                    .add_enabled(can_edit, raised(t("Импорт", "Import")))
                    .clicked()
                {
                    self.ws.exchange.open(crate::exchange::Direction::Import);
                }
                if ui
                    .add_enabled(can_edit, raised(t("Экспорт", "Export")))
                    .clicked()
                {
                    self.ws.exchange.open(crate::exchange::Direction::Export);
                }
                if ui
                    .add(raised(t("Боковая панель", "View sidebar")))
                    .clicked()
                {
                    self.sidebar = !self.sidebar;
                }
                if ui
                    .add_enabled(can_edit, raised(t("Учётные записи", "Accounts")))
                    .clicked()
                {
                    self.dialog = Some(Dialog::Accounts);
                }
                if ui
                    .add_enabled(can_edit, raised(t("Ключи…", "Keys…")))
                    .clicked()
                {
                    self.dialog = Some(Dialog::Keys(crate::forms::KeysForm::default()));
                }
                if ui
                    .add_enabled(can_edit, raised(t("Сертификаты RDP…", "RDP certificates…")))
                    .on_hover_text(t(
                        "Список закреплённых сертификатов серверов RDP и отзыв закрепления",
                        "Pinned RDP server certificates and revocation",
                    ))
                    .clicked()
                    && self.ws.pins_load()
                {
                    self.dialog = Some(Dialog::Trust(crate::forms::TrustForm::default()));
                }
                if ui
                    .add_enabled(can_edit, raised(t("Отпечатки SSH…", "SSH fingerprints…")))
                    .clicked()
                    && self.ws.ssh_pins_load()
                {
                    self.dialog = Some(Dialog::Trust(crate::forms::TrustForm {
                        ssh: true,
                        ..Default::default()
                    }));
                }
                if ui
                    .add_enabled(can_edit, raised(t("Черновики…", "Drafts…")))
                    .clicked()
                    && self.ws.load_drafts()
                {
                    self.dialog = Some(Dialog::Drafts);
                }
                if ui
                    .add_enabled(can_edit, raised(t("Язык: Русский", "Language: English")))
                    .clicked()
                {
                    self.set_language();
                }
                if ui.add(raised(t("О приложении", "About"))).clicked() {
                    self.dialog = Some(Dialog::About);
                }
            });
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(!self.ws.offline, raised(t("▣ Терминал", "▣ Terminal")))
                    .on_hover_text("Ctrl+Shift+T")
                    .clicked()
                {
                    self.ws.local();
                    self.focus_terminal = true;
                }
                if ui
                    .add_enabled(
                        !self.ws.offline && self.ws.profile().is_some(),
                        raised(t("▷ Подключить", "▷ Connect")),
                    )
                    .on_disabled_hover_text(t(
                        "Выберите сохранённую сессию SSH, Telnet или RDP.",
                        "Select a saved SSH, Telnet, or RDP session.",
                    ))
                    .clicked()
                {
                    self.connect_selected();
                }
                if ui
                    .add_enabled(
                        !self.ws.offline
                            && self
                                .ws
                                .profile()
                                .is_some_and(|p| p.protocol == Protocol::Ssh),
                        raised(t("SSH: интерактивный вход", "SSH: interactive login")),
                    )
                    .clicked()
                {
                    self.ws.connect_interactive();
                    self.focus_terminal = true;
                }
                if ui
                    .add_enabled(
                        !self.ws.offline
                            && self.ws.profile().is_some_and(|p| p.protocol == Protocol::Ssh),
                        raised(t("SSH: агент", "SSH: agent")),
                    )
                    .on_hover_text(t(
                        "Один ключ в локальном SSH-агенте. Без проброса и перехода на пароль.",
                        "Requires one key in the local SSH agent. No forwarding or password fallback.",
                    ))
                    .clicked()
                {
                    self.ws.connect_agent();
                    self.focus_terminal = true;
                }
                if let Some(target) = self.ws.profile().filter(|p| p.protocol == Protocol::Rdp)
                    && ui
                        .add_enabled(
                            !self.ws.offline,
                            raised(t("RDP: принять задание печати", "RDP: receive print job")),
                        )
                        .clicked()
                {
                    self.dialog = Some(Dialog::PrintOnce(target.clone()));
                }
                if let Some(target) = self.ws.profile().filter(|p| p.protocol == Protocol::Rdp)
                    && ui.add_enabled(!self.ws.offline, raised(t("RDP: проверить звук", "RDP: check sound"))).clicked()
                {
                    self.dialog = Some(Dialog::SoundOnce(target.clone()));
                }
                if ui
                    .add_enabled(can_edit, raised(t("Настройки", "Settings")))
                    .clicked()
                {
                    self.dialog = Some(Dialog::Settings(self.ws.snapshot.settings.clone()));
                }
                if ui
                    .add_enabled(can_edit, raised(t("Безопасность…", "Security…")))
                    .clicked()
                {
                    self.ws.load_security();
                    self.dialog = Some(Dialog::Security(Default::default()));
                }
                if self.ws.active_tab().is_some_and(Tab::connected_ssh)
                    && ui.add(raised("SFTP")).clicked()
                {
                    self.sidebar = true;
                    self.files = !self.files;
                }
            });
        });
    }
    fn new_profile(&mut self) {
        self.dialog = Some(Dialog::Profile(ProfileForm::new(None, self.folder.clone())));
    }
    fn tabs(&mut self, ui: &mut Ui, lang: Language, p: Palette) {
        let mut close = None;
        panel(ui, p.bg, p.border, 3, |ui| {
            ScrollArea::horizontal().id_salt("tabs").show(ui, |ui| {
                ui.horizontal(|ui| {
                    if tab_button(
                        ui,
                        lang.text("⌂ Главная", "⌂ Home"),
                        self.ws.active.is_none(),
                        self.ws.snapshot.settings.theme,
                    )
                    .clicked()
                    {
                        self.ws.set_active(None);
                    }
                    let selected_group = self
                        .ws
                        .active
                        .and_then(|id| self.ws.group(id))
                        .map(|g| g.id);
                    let mut focus = None;
                    for group in &self.ws.groups {
                        let Some(tab) = self.ws.tab(group.panes[0]) else {
                            continue;
                        };
                        ui.push_id(group.id, |ui| {
                            if tab_button(
                                ui,
                                Self::title(tab, lang),
                                selected_group == Some(group.id),
                                self.ws.snapshot.settings.theme,
                            )
                            .on_hover_text(stage_name(lang, tab.stage))
                            .clicked()
                            {
                                focus = Some(group.focus);
                            }
                            if ui
                                .small_button("×")
                                .on_hover_text(
                                    lang.text(
                                        "Закрыть вкладку и её панели",
                                        "Close tab and its panes",
                                    ),
                                )
                                .clicked()
                            {
                                close = Some(group.id);
                            }
                        });
                    }
                    if let Some(id) = focus {
                        self.ws.focus(id);
                    }
                    if ui
                        .add_enabled(!self.ws.offline, Button::new("+"))
                        .on_hover_text(lang.text("Локальный терминал", "Local terminal"))
                        .clicked()
                    {
                        self.ws.local();
                    }
                })
            });
        });
        if let Some(id) = close {
            self.ws.close_group(id);
            self.link_sizes
                .retain(|pane, _| self.ws.tab(*pane).is_some());
        }
    }
    fn terminal(
        &mut self,
        ui: &mut Ui,
        id: PaneId,
        s: &Settings,
        blocked: bool,
        active: bool,
    ) -> bool {
        let restored = self
            .ws
            .tab(id)
            .is_some_and(|tab| matches!(tab.content, crate::state::Content::Empty));
        if restored {
            self.restored_pane(ui, id, s, blocked);
            return false;
        }
        let Some(tab) = self.ws.tab_mut(id) else {
            return false;
        };
        let connected = tab.stage == Stage::Connected;
        if !connected {
            ui.horizontal_wrapped(|ui| {
                ui.strong(stage_name(s.language, tab.stage));
                if !tab.message.is_empty() {
                    if tab.stage == Stage::Failed {
                        crate::forms::warning(ui, &tab.message);
                    } else {
                        ui.label(&tab.message);
                    }
                }
            });
            ui.separator();
        }
        let destination = tab.connected_ssh().then(|| tab.title.clone());
        let style_menu = connected && active;
        if style_menu {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.menu_button("Aa", |ui| session_style_menu(ui, tab, s.language));
            });
        }
        let appearance = tab.style.resolved();
        let ssh = destination
            .as_deref()
            .map(|destination| crate::terminal::SshInput {
                language: s.language,
                destination,
                confirm_all_pastes: s.confirm_all_ssh_pastes,
            });
        let focus = self.focus_terminal && connected && !blocked && active;
        if focus {
            self.focus_terminal = false;
        }
        let action = ui
            .push_id(id, |ui| {
                tab.term_mut().expect("terminal pane").show(
                    ui,
                    session_palette(appearance.theme),
                    appearance,
                    ssh,
                    active && connected && !blocked,
                    focus,
                )
            })
            .inner;
        if active {
            self.ws.geometry = action.geometry;
        }
        if connected
            && self.link_sizes.get(&id) != Some(&action.geometry)
            && self.ws.send(Command::Resize {
                pane: id,
                cols: action.geometry.0,
                rows: action.geometry.1,
            })
        {
            self.link_sizes.insert(id, action.geometry);
        }
        if active && connected && !blocked && !action.input.is_empty() {
            self.ws.send(Command::Input {
                pane: id,
                bytes: action.input,
            });
        }
        action.clicked
    }
    /// A restored pane holds no session. It shows what would be opened and offers the
    /// only path to a connection, so a restart never dials a host by itself.
    fn restored_pane(&mut self, ui: &mut Ui, id: PaneId, s: &Settings, blocked: bool) {
        let lang = s.language;
        let t = |a, b| lang.text(a, b);
        let (title, protocol) = match self.ws.tab(id) {
            Some(tab) => (tab.title.clone(), tab.protocol),
            None => (String::new(), None),
        };
        ui.horizontal_wrapped(|ui| {
            ui.strong(t("Панель восстановлена", "Restored pane"));
            if let Some(protocol) = protocol {
                ui.small(crate::forms::protocol_name(protocol));
            }
        });
        if !title.is_empty() {
            ui.label(&title);
        }
        ui.small(t(
            "Сеанс не открыт: подключение начинается только по нажатию.",
            "No session is open: the connection starts only when you click.",
        ));
        ui.separator();
        let enabled = !self.ws.offline && !blocked;
        if ui
            .add_enabled(enabled, Button::new(t("Подключиться", "Connect")))
            .clicked()
        {
            self.ws.focus(id);
            if let Some(profile) = self.ws.connect_pane(id) {
                self.dialog = Some(Dialog::RestoredTelnet { pane: id, profile });
            } else {
                self.focus_terminal = true;
            }
            ui.ctx().request_repaint();
        }
    }
    fn home(&mut self, ui: &mut Ui, lang: Language, p: Palette) {
        let t = |a, b| lang.text(a, b);
        let edit = self.ws.ready && !self.ws.offline;
        ScrollArea::vertical().id_salt("home").show(ui, |ui| {
            Frame::new()
                .inner_margin(egui::Margin::symmetric(38, 30))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let logo = ui
                            .ctx()
                            .data_mut(|d| {
                                d.get_temp::<egui::TextureHandle>(egui::Id::new("ptsr-logo"))
                            })
                            .unwrap_or_else(|| {
                                let icon = crate::app_icon();
                                let texture = ui.ctx().load_texture(
                                    "ptsr",
                                    egui::ColorImage::from_rgba_unmultiplied(
                                        [icon.width as usize, icon.height as usize],
                                        &icon.rgba,
                                    ),
                                    Default::default(),
                                );
                                ui.ctx().data_mut(|d| {
                                    d.insert_temp(egui::Id::new("ptsr-logo"), texture.clone())
                                });
                                texture
                            });
                        ui.image((logo.id(), egui::vec2(44., 44.)));
                        ui.label(RichText::new("PTSR").size(30.).strong());
                    });
                    ui.label(
                        RichText::new(t(
                            "ПТСР · Персональный Терминал Сессий и Ресурсов",
                            "Personal Terminal for Sessions and Resources",
                        ))
                        .color(rgb(p.muted)),
                    );
                    ui.label(t(
                        "PTSR — всё под контролем. Почти.",
                        "Keep calm and reconnect.",
                    ));
                    ui.add_space(21.0);
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add_enabled(
                                !self.ws.offline,
                                Button::new(t("▣ Локальный терминал", "▣ Start local terminal"))
                                    .min_size([155.0, 34.0].into()),
                            )
                            .clicked()
                        {
                            self.ws.local();
                        }
                        if ui
                            .add_enabled(
                                edit,
                                Button::new(t("Новая сессия", "New session"))
                                    .min_size([105.0, 34.0].into()),
                            )
                            .clicked()
                        {
                            self.new_profile();
                        }
                        if ui
                            .add_enabled(
                                edit,
                                Button::new(t("Сменить тему", "Switch theme"))
                                    .min_size([105.0, 34.0].into()),
                            )
                            .clicked()
                        {
                            self.set_theme();
                        }
                    });
                    ui.add_space(20.0);
                    if !self.ws.recent.is_empty() {
                        ui.strong(t("Недавние сессии", "Recent sessions"));
                        for id in self.ws.recent.clone() {
                            if let Some(row) = self
                                .ws
                                .snapshot
                                .profiles
                                .iter()
                                .find(|p| p.id == id)
                                .cloned()
                            {
                                self.home_row(ui, &row, lang);
                            }
                        }
                        ui.add_space(12.0);
                    }
                    ui.strong(t("Сохранённые сессии", "Saved sessions"));
                    if self.ws.snapshot.profiles.is_empty() {
                        ui.label(t(
                            "Создайте сессию через «Новая сессия»",
                            "Create a session with ‘New session’",
                        ));
                    }
                    visible::rows(ui, self.ws.snapshot.profiles.len(), None, |ui, index| {
                        let row = self.ws.snapshot.profiles[index].clone();
                        self.home_row(ui, &row, lang);
                    });
                });
        });
    }
    fn home_row(&mut self, ui: &mut Ui, p: &ProfileMeta, lang: Language) {
        let mut label = format!("{}    {}@{}:{}", p.name, p.username, p.host, p.port);
        if let Some(ms) = self.ws.durations.get(&p.id) {
            // Last-known session length, from the moment the session connected.
            label.push_str("    ");
            label.push_str(&crate::state::human_duration(ms, lang));
        }
        if ui
            .add_enabled(
                !self.ws.offline,
                crate::session_icons::row(ui, p.icon, p.protocol, &label).frame(false),
            )
            .on_disabled_hover_text(lang.text("Служба отключена", "Backend disconnected"))
            .clicked()
        {
            self.pick_profile(&p.id, true);
        }
    }
    fn status(&mut self, ui: &mut Ui, lang: Language, p: Palette) {
        let t = |a, b| lang.text(a, b);
        panel(ui, p.toolbar_bg, p.border, 2, |ui| {
            let mut retry = None;
            if self.ws.snapshot.settings.ssh_metrics
                && let Some(tab) = self
                    .ws
                    .active_tab()
                    .filter(|t| t.protocol == Some(Protocol::Ssh))
                && let Some(state) = &tab.metrics
            {
                use crate::metrics_view as m;
                ui.horizontal(|ui| {
                    let label = if let Some(msg) = m::message(state, lang) {
                        format!("SSH · {msg}")
                    } else {
                        format!(
                            "CPU {}  ·  RAM {}  ·  {} / {}  ·  {} {}",
                            m::cpu(state),
                            m::memory(state, lang),
                            t("Диск", "Disk"),
                            m::disk(state),
                            t("В работе", "Uptime"),
                            m::uptime(state, lang)
                        )
                    };
                    ui.small(label).on_hover_text(m::detail(state, lang));
                    if tab.connected_ssh()
                        && matches!(
                            state,
                            ptsr_model::MetricsState::Timeout
                                | ptsr_model::MetricsState::Unavailable
                                | ptsr_model::MetricsState::Sftp
                        )
                        && ui
                            .small_button(t("Повторить опрос", "Retry metrics"))
                            .clicked()
                    {
                        retry = Some(tab.id);
                    }
                });
            }
            if let Some(pane) = retry
                && self.ws.send(Command::WatchMetrics { pane, enable: true })
                && let Some(tab) = self.ws.tab_mut(pane)
            {
                tab.metrics = Some(ptsr_model::MetricsState::Opening);
            }
            ui.horizontal(|ui| {
                if let Some(tab) = self.ws.active_tab() {
                    ui.label(Self::title(tab, lang));
                    ui.small(stage_name(lang, tab.stage));
                    if tab.connected_ssh() && let crate::state::Content::Terminal(term)=&tab.content {ui.small(format!("{}: {} {} · {}: {} {}",t("Вывод","Output"),term.received_bytes,t("Б","B"),t("Ввод","Input"),term.sent_bytes,t("Б","B"))).on_hover_text(t("Локальные счётчики байтов этой панели терминала: вывод получен от сервера, ввод отправлен в канал SSH. Без SFTP и туннелей; это не скорость сети и не нагрузка сервера.","Local byte counters of this terminal pane: output received from the server, input handed to the SSH channel. Excludes SFTP and tunnels; not network speed or server load."));}
                    if tab.connected_ssh() {
                        // Recording is opt-in: this button only opens the consent dialog.
                        let recording = tab.journal.is_some();
                        let label = if recording {
                            t("● журнал", "● journal")
                        } else {
                            t("Журнал", "Journal")
                        };
                        if ui.small_button(label).on_hover_text(t("Журнал сеанса: только факты, без содержимого терминала. Отдельный файл в каталоге профиля.","Session journal: facts only, no terminal content. A separate file inside the profile directory.")).clicked() {
                            self.dialog = Some(Dialog::Journal {
                                pane: tab.id,
                                generation: tab.ssh_generation,
                                consent: false,
                            });
                        }
                    }
                } else {
                    ui.label(if self.ws.ready {
                        "PTSR"
                    } else {
                        t("Ожидание данных…", "Waiting for profiles…")
                    });
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add_enabled(
                            self.ws.ready && !self.ws.offline,
                            raised(t("Тема", "Theme")),
                        )
                        .clicked()
                    {
                        self.set_theme();
                    }
                    if self.ws.editors.len()==1 {let ed=&mut self.ws.editors[0];if (ed.hidden || !ui.ctx().embed_viewports()) && ui.button(t("Вернуться в редактор SFTP","Resume SFTP editor")).clicked(){ed.bring_back();self.focus_terminal=false;}} else if !self.ws.editors.is_empty(){ui.menu_button(format!("{} ({})",t("Окна редактора","Editor windows"),self.ws.editors.len()),|ui|{for ed in &mut self.ws.editors{if ui.button(format!("{} · {}",ed.pane,ed.path)).clicked(){ed.bring_back();ui.close();}}});}
                    if !self.ws.notice.is_empty() {
                        ui.add(egui::Label::new(&self.ws.notice).truncate())
                            .on_hover_text(&self.ws.notice);
                    }
                });
            })
        });
    }
}
impl Drop for PtsrApp {
    fn drop(&mut self) {
        while let Some(pane) = self.ws.tabs.last().map(|tab| tab.id) {
            self.ws.close(pane);
        }
    }
}

impl eframe::App for PtsrApp {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.show(ui);
    }
}
fn tab_button(ui: &mut Ui, label: &str, active: bool, theme: Theme) -> egui::Response {
    let p = theme.palette();
    let mut button = Button::new(label)
        .fill(rgb(if active { p.tab_active } else { p.tab_inactive }))
        .min_size([65.0, 23.0].into())
        .corner_radius(CornerRadius {
            nw: 5,
            ne: 5,
            sw: 0,
            se: 0,
        });
    if theme == Theme::BlackGreen {
        // Keep egui's state-dependent stroke; selection must survive focus moving away.
        button = button.selected(active);
    } else {
        button = button.stroke(Stroke::new(1.0, rgb(p.border)));
    }
    let response = ui.add(button);
    relief::bevel(ui, &response);
    if theme == Theme::BlackGreen && active {
        let rect = response.rect.shrink(3.0);
        ui.painter().line_segment(
            [rect.left_bottom(), rect.right_bottom()],
            Stroke::new(2.0, rgb(p.accent)),
        );
    }
    response
}
/// Per-session theme: terminal colours follow the pane, so one session can be
/// dark on a light application without changing the saved settings.
fn session_palette(theme: ptsr_terminal::style::Theme) -> Palette {
    use ptsr_terminal::style::Theme as T;
    match theme {
        T::Light => ptsr_model::palette::LIGHT,
        T::Dark => ptsr_model::palette::DARK,
        T::BlackGreen => ptsr_model::palette::BLACK_GREEN,
    }
}

/// The per-session style menu. Every item writes only to this pane's
/// `SessionStyle`; the saved settings stay untouched.
fn session_style_menu(ui: &mut Ui, tab: &mut Tab, l: Language) {
    use ptsr_terminal::style::{CursorBlink, CursorShape, FONT_SIZES, Theme as T};
    let appearance = tab.style.resolved();
    ui.label(l.text("Размер шрифта", "Font size"));
    ui.horizontal(|ui| {
        for size in FONT_SIZES {
            if ui
                .selectable_label(appearance.font_size == size, size.to_string())
                .clicked()
            {
                let _ = tab.style.set_font_size(size);
                ui.close();
            }
        }
    });
    ui.separator();
    ui.label(l.text("Курсор", "Cursor"));
    for (shape, ru, en) in [
        (CursorShape::Block, "Блок", "Block"),
        (CursorShape::Beam, "Луч", "Beam"),
        (CursorShape::Underline, "Подчёркивание", "Underline"),
    ] {
        if ui
            .selectable_label(appearance.cursor == shape, l.text(ru, en))
            .clicked()
        {
            tab.style.set_cursor(shape);
            ui.close();
        }
    }
    ui.separator();
    ui.label(l.text("Мигание", "Blink"));
    for (blink, ru, en) in [
        (CursorBlink::On, "Включено", "On"),
        (CursorBlink::Off, "Выключено", "Off"),
    ] {
        if ui
            .selectable_label(appearance.blink == blink, l.text(ru, en))
            .clicked()
        {
            tab.style.set_blink(blink);
            ui.close();
        }
    }
    ui.separator();
    ui.label(l.text("Тема сессии", "Session theme"));
    for (theme, ru, en) in [
        (T::Light, "Светлая", "Light"),
        (T::Dark, "Тёмная", "Dark"),
        (T::BlackGreen, "Чёрно-зелёная", "Black-green"),
    ] {
        if ui
            .selectable_label(appearance.theme == theme, l.text(ru, en))
            .clicked()
        {
            tab.style.set_theme(theme);
            ui.close();
        }
    }
}

fn panel<R>(ui: &mut Ui, fill: u32, border: u32, pad: i8, add: impl FnOnce(&mut Ui) -> R) -> R {
    Frame::new()
        .fill(rgb(fill))
        .stroke(Stroke::new(1.0, rgb(border)))
        .inner_margin(pad)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            add(ui)
        })
        .inner
}
/// Apply display-wide appearance before layout. The zoom is absolute and set
/// only when it differs, so it cannot compound across frames. Fonts and zoom do
/// not touch transport state, so a live terminal keeps its connection, ANSI
/// palette and saved `font_size`.
fn appearance(ctx: &egui::Context, settings: &Settings) {
    crate::ui_fonts::apply(ctx, settings.ui_font_weight);
    let zoom = f32::from(settings.ui_scale_percent) / 100.0;
    if (ctx.zoom_factor() - zoom).abs() > 1e-4 {
        ctx.set_zoom_factor(zoom);
    }
}
fn visual(theme: Theme, p: Palette) -> egui::Style {
    let mut v = if theme == Theme::Light {
        egui::Visuals::light()
    } else {
        egui::Visuals::dark()
    };
    v.override_text_color = Some(rgb(p.text));
    v.weak_text_color = Some(rgb(p.muted));
    v.panel_fill = rgb(p.panel);
    v.window_fill = rgb(p.panel);
    v.extreme_bg_color = rgb(p.panel);
    v.faint_bg_color = rgb(p.bg);
    v.window_stroke = Stroke::new(1.0, rgb(p.border));
    v.selection.bg_fill = rgb(p.accent).gamma_multiply(0.25);
    v.selection.stroke = Stroke::new(1.0, rgb(p.accent));
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, rgb(p.border));
    for (widget, color) in [
        (
            &mut v.widgets.inactive,
            match theme {
                Theme::Light => 0xe9edf1,
                Theme::Dark => 0x393b3e,
                Theme::BlackGreen => 0x0c190f,
            },
        ),
        (&mut v.widgets.hovered, p.hover),
        (&mut v.widgets.active, p.tab_active),
        (&mut v.widgets.open, p.tab_active),
    ] {
        widget.corner_radius = CornerRadius::same(3);
        widget.bg_fill = rgb(color);
        widget.weak_bg_fill = rgb(color);
        widget.bg_stroke = Stroke::new(1.0, rgb(p.border));
        widget.fg_stroke = Stroke::new(1.0, rgb(p.text));
    }
    if theme == Theme::BlackGreen {
        v.widgets.hovered.bg_stroke = Stroke::new(1.0, rgb(p.accent));
        let emphasized = Stroke::new(2.0, rgb(0xc0ffd2));
        v.widgets.active.bg_stroke = emphasized;
        v.widgets.open.bg_stroke = emphasized;
    }
    let mut style = egui::Style {
        visuals: v,
        ..Default::default()
    };
    style.spacing.item_spacing = Vec2::new(4.0, 2.0);
    style.spacing.interact_size.y = 22.0;
    style
}

#[cfg(test)]
mod contrast_tests;
#[cfg(test)]
mod icon_tests;
#[cfg(test)]
mod rdp_pins_tests;
#[cfg(test)]
mod rdp_tests;
#[cfg(test)]
mod splitter_tests;
#[cfg(test)]
mod tests;
