mod dialogs;
mod interactive;
mod pane_ui;
mod relief;
mod sidebar;
mod splitter;
#[cfg(test)]
mod tree_drag_tests;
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
use portico_model::{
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
    let command_tx = command_tx.into();
    eframe::run_native(
        "Portico",
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_icon(crate::app_icon())
                .with_inner_size([1120.0, 720.0])
                .with_min_inner_size([650.0, 420.0]),
            renderer: eframe::Renderer::Glow,
            ..Default::default()
        },
        Box::new(move |_| Ok(Box::new(PorticoApp::new(command_tx, event_rx)))),
    )
}

/// An independent view with no transport or persistent UI storage of its own.
pub struct PorticoApp {
    ws: Workspace,
    sidebar: bool,
    sidebar_drag: Option<splitter::Drag>,
    files: bool,
    observed_ssh: Option<PaneId>,
    watching: Option<PaneId>,
    query: String,
    folded: HashSet<String>,
    folder: String,
    dialog: Option<Dialog>,
    challenge_secret: Secret,
    challenge_pane: Option<PaneId>,
    challenge_key: Option<crate::picker::Selection>,
    shown_interactive: Option<(PaneId, u64)>,
    focus_terminal: bool,
    link_sizes: BTreeMap<PaneId, (u16, u16)>,
}

/// A shortcut belongs to the key-down event, not to the modifier snapshot at repaint time.
fn take_workspace_shortcut(ui: &Ui, key: Key) -> bool {
    ui.input_mut(|input| {
        let mut initial_press = false;
        input.events.retain(|event| match event {
            egui::Event::Key {
                key: k,
                pressed: true,
                repeat,
                modifiers,
                ..
            } if *k == key
                && modifiers.matches_exact(egui::Modifiers::CTRL | egui::Modifiers::SHIFT) =>
            {
                initial_press |= !repeat;
                false
            }
            _ => true,
        });
        initial_press
    })
}
impl PorticoApp {
    pub fn new(command_tx: impl Into<CommandSink>, event_rx: Receiver<Event>) -> Self {
        Self {
            ws: Workspace::new(command_tx, event_rx),
            sidebar: true,
            sidebar_drag: None,
            files: false,
            observed_ssh: None,
            watching: None,
            query: String::new(),
            folded: HashSet::new(),
            folder: String::new(),
            dialog: None,
            challenge_secret: Secret::default(),
            challenge_pane: None,
            challenge_key: None,
            shown_interactive: None,
            focus_terminal: false,
            link_sizes: BTreeMap::new(),
        }
    }
    /// Render a frame into an egui root UI (also usable by renderer-independent tests).
    pub fn show(&mut self, ui: &mut Ui) {
        self.ws.poll();
        for ed in &mut self.ws.editors {
            ed.guard_hidden_close(ui.ctx());
        }
        if self.ws.offline && !matches!(self.dialog, Some(Dialog::About)) {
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
        if !blocked && !graphical && interactive.is_none() && last_interactive.is_none() {
            if take_workspace_shortcut(ui, Key::T) {
                self.ws.local();
            }
            if take_workspace_shortcut(ui, Key::F) {
                self.open_find();
            }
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
                        if matches!(act, crate::editor::Action::Check)
                            && !self.ws.send(Command::CheckText {
                                pane: ed.pane,
                                doc: ed.doc,
                            })
                        {
                            ed.receive(
                                portico_model::EditorReply::Failed(self.ws.notice.clone()),
                                lang,
                            );
                        }
                        if matches!(act, crate::editor::Action::Save) {
                            let sent = ed.body().is_some_and(|text| {
                                self.ws.send(Command::SaveText {
                                    pane: ed.pane,
                                    doc: ed.doc,
                                    text,
                                })
                            });
                            if !sent {
                                ed.receive(
                                    portico_model::EditorReply::Failed(self.ws.notice.clone()),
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
            .map(|tab| tab.id);
        if self.observed_ssh != ssh {
            self.observed_ssh = ssh;
            self.files = ssh.is_some();
            if let Some(pane) = ssh {
                self.sidebar = true;
                if self
                    .ws
                    .tab(pane)
                    .is_some_and(|tab| tab.sftp.address.is_empty())
                {
                    self.ws.list(pane, ".".into());
                }
            }
        }
        let next = ssh.filter(|_| self.ws.snapshot.settings.ssh_metrics && !self.ws.offline);
        if self.watching != next {
            if let Some(old) = self.watching.take()
                && self.ws.tab(old).is_some_and(Tab::connected_ssh)
            {
                if !self.ws.send(Command::WatchMetrics {
                    pane: old,
                    enable: false,
                }) {
                    self.watching = Some(old);
                    return;
                }
                if let Some(t) = self.ws.tab_mut(old) {
                    t.metrics = None;
                }
            }
            if let Some(pane) = next
                && self.ws.send(Command::WatchMetrics { pane, enable: true })
            {
                self.watching = Some(pane);
                if let Some(tab) = self.ws.tab_mut(pane) {
                    tab.metrics = Some(portico_model::MetricsState::Opening);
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
                    .add_enabled(can_edit, raised(t("Настройки", "Settings")))
                    .clicked()
                {
                    self.dialog = Some(Dialog::Settings(self.ws.snapshot.settings.clone()));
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
        let ssh = tab.connected_ssh().then_some(s.language);
        let focus = self.focus_terminal && connected && !blocked && active;
        if focus {
            self.focus_terminal = false;
        }
        let action = ui
            .push_id(id, |ui| {
                tab.term_mut().expect("terminal pane").show(
                    ui,
                    s.theme.palette(),
                    s.font_size,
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
    fn home(&mut self, ui: &mut Ui, lang: Language, p: Palette) {
        let t = |a, b| lang.text(a, b);
        let edit = self.ws.ready && !self.ws.offline;
        ScrollArea::vertical().id_salt("home").show(ui, |ui| {
            Frame::new()
                .inner_margin(egui::Margin::symmetric(38, 30))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new("Portico")
                            .size(30.0)
                            .strong()
                            .color(rgb(p.accent)),
                    );
                    ui.label(
                        RichText::new(t(
                            "Терминал и рабочее пространство сессий",
                            "Terminal and session workspace",
                        ))
                        .color(rgb(p.muted)),
                    );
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
                    for row in self.ws.snapshot.profiles.clone() {
                        self.home_row(ui, &row, lang);
                    }
                });
        });
    }
    fn home_row(&mut self, ui: &mut Ui, p: &ProfileMeta, lang: Language) {
        if ui
            .add_enabled(
                !self.ws.offline,
                crate::session_icons::row(
                    ui,
                    p.icon,
                    p.protocol,
                    &format!("{}    {}@{}:{}", p.name, p.username, p.host, p.port),
                )
                .frame(false),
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
                            portico_model::MetricsState::Timeout
                                | portico_model::MetricsState::Unavailable
                                | portico_model::MetricsState::Sftp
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
                tab.metrics = Some(portico_model::MetricsState::Opening);
            }
            ui.horizontal(|ui| {
                if let Some(tab) = self.ws.active_tab() {
                    ui.label(Self::title(tab, lang));
                    ui.small(stage_name(lang, tab.stage));
                    if tab.connected_ssh() && let crate::state::Content::Terminal(term)=&tab.content {ui.small(format!("{}: {} {} · {}: {} {}",t("Вывод","Output"),term.received_bytes,t("Б","B"),t("Ввод","Input"),term.sent_bytes,t("Б","B"))).on_hover_text(t("Локальные счётчики байтов этой панели терминала: вывод получен от сервера, ввод отправлен в канал SSH. Без SFTP и туннелей; это не скорость сети и не нагрузка сервера.","Local byte counters of this terminal pane: output received from the server, input handed to the SSH channel. Excludes SFTP and tunnels; not network speed or server load."));}
                } else {
                    ui.label(if self.ws.ready {
                        "Portico"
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
impl Drop for PorticoApp {
    fn drop(&mut self) {
        while let Some(pane) = self.ws.tabs.last().map(|tab| tab.id) {
            self.ws.close(pane);
        }
    }
}

impl eframe::App for PorticoApp {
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
mod plain_fields_tests;
#[cfg(test)]
mod rdp_tests;
#[cfg(test)]
mod splitter_tests;
#[cfg(test)]
mod tests;
