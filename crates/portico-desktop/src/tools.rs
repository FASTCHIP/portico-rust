//! Explicit commands and user-authored macros. No terminal stream feeds a draft.
use crate::{
    forms::{Dialog, DialogAction, ForwardsEdit, field},
    state::{Split, Workspace},
};
use eframe::egui::{self, Button, Ui};
use portico_model::{
    Command, ForwardKind, ForwardRule, Language, PaneId, SecretText, Stage,
    manual_macro::{MAX_BODY, MAX_STEPS, MacroMeta, valid_step},
};
use zeroize::Zeroizing;
#[derive(Default)]
pub(crate) struct Draft {
    name: String,
    step: Zeroizing<String>,
    steps: Zeroizing<Vec<String>>,
}
pub(crate) enum Tool {
    Tunnel {
        pane: PaneId,
        port: String,
        /// Preferred loopback port of a saved rule; empty means "a free port".
        local: String,
    },
    Line {
        pane: PaneId,
        text: Zeroizing<String>,
    },
    Book {
        pane: PaneId,
        selected: Option<String>,
    },
    New {
        pane: PaneId,
        draft: Draft,
    },
    Run {
        pane: PaneId,
        entry: MacroMeta,
    },
    Delete {
        pane: PaneId,
        entry: MacroMeta,
    },
    Layout {
        owner: PaneId,
        split: Split,
    },
    /// Read-only connection report for one pane. Every number states its source;
    /// what the client cannot measure is reported as unavailable, never as zero.
    Diagnostics {
        pane: PaneId,
    },
}
impl Tool {
    pub fn book(pane: PaneId) -> Self {
        Self::Book {
            pane,
            selected: None,
        }
    }
    pub fn line(pane: PaneId) -> Self {
        Self::Line {
            pane,
            text: Zeroizing::default(),
        }
    }
    pub fn pane(&self) -> PaneId {
        match self {
            Self::Tunnel { pane, .. }
            | Self::Line { pane, .. }
            | Self::Book { pane, .. }
            | Self::New { pane, .. }
            | Self::Run { pane, .. }
            | Self::Delete { pane, .. } => *pane,
            Self::Layout { owner, .. } => *owner,
            Self::Diagnostics { pane } => *pane,
        }
    }
    fn open(self) -> DialogAction {
        DialogAction::Open(Dialog::Tools(self))
    }
    pub fn draw(&mut self, ui: &mut Ui, l: Language, ws: &Workspace) -> DialogAction {
        let t = |a, b| l.text(a, b);
        let pane = self.pane();
        if let Self::Layout { owner, split } = self {
            let Some(group) = ws.group(*owner) else {
                return DialogAction::Close;
            };
            ui.heading(split.label(l));
            let shrink = split.count() < group.panes.len();
            if shrink {
                ui.label(format!(
                    "{}: {}",
                    t("Будут закрыты крайние панели", "Trailing panes to close"),
                    group.panes.len() - split.count()
                ));
            } else if let Some(p) = &group.target {
                ui.label(format!(
                    "{}: {}@{}:{} (+{})",
                    t("Новые отдельные соединения", "New separate connections"),
                    p.username,
                    p.host,
                    p.port,
                    split.count() - group.panes.len()
                ));
                if p.protocol == portico_model::Protocol::Telnet {
                    ui.strong(t(
                        "Telnet передаёт всё открытым текстом.",
                        "Telnet sends all data in clear text.",
                    ));
                }
            }
            if ui
                .button(t("Применить раскладку", "Apply layout"))
                .clicked()
            {
                return DialogAction::Split {
                    owner: *owner,
                    split: *split,
                };
            }
            return DialogAction::Stay;
        }
        if let Self::Diagnostics { pane } = self {
            ui.heading(t("Диагностика соединения", "Connection diagnostics"));
            let Some(tab) = ws.tab(*pane) else {
                return DialogAction::Close;
            };
            let protocol = tab.protocol.map(crate::forms::protocol_name).unwrap_or("—");
            let name = if tab.title.is_empty() {
                t("Локальный терминал", "Local terminal")
            } else {
                tab.title.as_str()
            };
            egui::Grid::new("diagnostics-facts")
                .num_columns(2)
                .spacing([14.0, 6.0])
                .show(ui, |ui| {
                    ui.label(t("Сеанс", "Session"));
                    ui.label(name);
                    ui.end_row();
                    ui.label(t("Протокол", "Protocol"));
                    ui.label(protocol);
                    ui.end_row();
                    ui.label(t("Состояние", "State"));
                    ui.label(crate::state::stage_name(l, tab.stage));
                    ui.end_row();
                });
            ui.separator();
            match &tab.content {
                crate::state::Content::Terminal(term) => {
                    ui.label(format!(
                        "{}: {} {}",
                        t(
                            "Вывод, полученный этой панелью",
                            "Output received by this pane"
                        ),
                        term.received_bytes,
                        t("Б", "B")
                    ));
                    ui.label(format!(
                        "{}: {} {}",
                        t("Ввод, отправленный в канал", "Input handed to the channel"),
                        term.sent_bytes,
                        t("Б", "B")
                    ));
                    ui.small(t(
                        "Источник — счётчики этого окна. SFTP, туннели и служебный обмен сюда не входят; это не скорость сети и не нагрузка сервера.",
                        "Source: this window's own counters. SFTP, tunnels and connection setup are excluded; this is not network speed or server load.",
                    ));
                }
                crate::state::Content::Desktop(_) => {
                    ui.label(format!(
                        "{}: {}",
                        t("Кадры и задержка", "Frames and latency"),
                        t(
                            "недоступно — клиент не измеряет канал",
                            "unavailable — the client does not measure the channel"
                        )
                    ));
                    ui.label(format!(
                        "{}: {}",
                        t("Нагрузка удалённого сервера", "Remote server load"),
                        t(
                            "недоступно — не запрашивается",
                            "unavailable — not requested"
                        )
                    ));
                    ui.small(t(
                        "Эти значения не подменяются нулём и не берутся из профиля качества.",
                        "These values are not replaced by zero and not taken from the quality profile.",
                    ));
                }
                crate::state::Content::Empty => {
                    ui.label(t(
                        "Панель восстановлена из сохранённой раскладки; сеанс не открыт.",
                        "Pane restored from the saved layout; no session is open.",
                    ));
                }
            }
            return DialogAction::Stay;
        }
        let Some(tab) = ws
            .tab(pane)
            .filter(|tab| tab.protocol != Some(portico_model::Protocol::Rdp))
        else {
            return DialogAction::Close;
        };
        let target = if tab.title.is_empty() {
            t("Локальный терминал", "Local terminal")
        } else {
            tab.title.as_str()
        };
        let slot = ws
            .group(pane)
            .and_then(|g| g.panes.iter().position(|p| *p == pane))
            .map_or(0, |i| i + 1);
        let live = ws.active == Some(pane) && tab.stage == Stage::Connected && !ws.offline;
        ui.small(format!(
            "{}: {target} · {} {slot}",
            t("Назначение", "Destination"),
            t("Панель", "Pane")
        ));
        match self {
            Self::Layout { .. } => unreachable!(),
            Self::Diagnostics { .. } => unreachable!(),
            Self::Tunnel { port, local, .. } => {
                let mut edit: Option<ForwardsEdit> = None;
                let mut start: Option<Command> = None;
                ui.heading(t("Локальный SSH-туннель", "Local SSH tunnel"));
                ui.label(t("Доступен локальным программам этого компьютера. Назначение — только 127.0.0.1 на выбранном SSH-сервере. Один клиент одновременно.","Available to programs on this computer. Destination is 127.0.0.1 on the selected SSH server only. One client at a time."));
                if let Some((l, r)) = tab.sftp.tunnel_ports {
                    ui.monospace(format!("127.0.0.1:{l} → 127.0.0.1:{r}"));
                    if ui
                        .add_enabled(live, Button::new(t("Остановить туннель", "Stop tunnel")))
                        .clicked()
                    {
                        return DialogAction::Send(Command::LocalTunnel {
                            pane,
                            remote_port: None,
                            local_port: None,
                        });
                    }
                } else {
                    egui::Grid::new("tunnel-port").show(ui, |ui| {
                        field(ui, t("Порт на сервере", "Port on server"), port)
                    });
                    let p = port.parse::<u16>().ok().filter(|x| *x != 0);
                    if ui
                        .add_enabled(
                            live && p.is_some() && tab.connected_ssh(),
                            Button::new(t("Запустить туннель", "Start tunnel")),
                        )
                        .clicked()
                    {
                        return DialogAction::Send(Command::LocalTunnel {
                            pane,
                            remote_port: p,
                            local_port: None,
                        });
                    }
                }
                ui.separator();
                ui.heading(t("Сохранённые правила", "Saved rules"));
                if ws.forwards_pending {
                    ui.small(t("Сохранение правил…", "Saving rules…"));
                } else if !ws.forwards.loaded() {
                    ui.small(t(
                        "Хранилище ещё не вернуло список: изменения недоступны.",
                        "The store has not delivered the list yet: edits are unavailable.",
                    ));
                } else if !ws.forwards.readable() {
                    ui.strong(t(
                        "Файл правил изменился или не читается. Изменения и автозапуск отключены. Проверьте файл и перезапустите приложение.",
                        "The rules file changed or is unreadable. Editing and auto-start are disabled. Check the file and restart the app.",
                    ));
                } else {
                    if ws.forwards.list().is_empty() {
                        ui.small(t(
                            "Сохранённых правил нет. Правило запоминает локальный порт и порт на сервере.",
                            "No saved rules. A rule remembers the loopback port and the server port.",
                        ));
                    }
                    egui::ScrollArea::vertical()
                        .id_salt(("tunnel-saved-rules", pane))
                        .max_height(180.0)
                        .show(ui, |ui| {
                            for rule in ws.forwards.list().iter() {
                                ui.push_id(&rule.id, |ui| {
                                    ui.horizontal(|ui| {
                                        let address = match rule.kind {
                                            ForwardKind::Local => {
                                                format!(
                                                    "127.0.0.1:{} → 127.0.0.1:{}",
                                                    rule.local_port, rule.remote_port
                                                )
                                            }
                                            ForwardKind::Socks => "SOCKS5 127.0.0.1".to_string(),
                                        };
                                        ui.label(format!("{} · {address}", rule.name));
                                        let mut auto = rule.auto_start;
                                        if ui
                                            .checkbox(&mut auto, t("Автозапуск", "Auto-start"))
                                            .changed()
                                        {
                                            edit = Some(ForwardsEdit::ToggleAuto(rule.id.clone()));
                                        }
                                        if ui
                                            .add_enabled(
                                                live && tab.connected_ssh(),
                                                Button::new(t("Запустить", "Start")),
                                            )
                                            .clicked()
                                        {
                                            start = ws.forwards.start(&rule.id, pane);
                                        }
                                        if ui.button(t("Удалить", "Delete")).clicked() {
                                            edit = Some(ForwardsEdit::Remove(rule.id.clone()));
                                        }
                                    });
                                });
                            }
                        });
                    egui::Grid::new("tunnel-save-rule").show(ui, |ui| {
                        field(ui, t("Локальный порт правила", "Rule loopback port"), local);
                        field(ui, t("Порт на сервере", "Port on server"), port);
                    });
                    let lp = local.parse::<u16>().ok().filter(|x| *x != 0);
                    let rp = port.parse::<u16>().ok().filter(|x| *x != 0);
                    if ui
                        .add_enabled(
                            lp.is_some() && rp.is_some(),
                            Button::new(t("Сохранить правило", "Save rule")),
                        )
                        .clicked()
                        && let (Some(lp), Some(rp)) = (lp, rp)
                    {
                        let name = format!("{lp}->{rp}");
                        let id = ws.forwards.suggest_id(&name);
                        edit = ForwardRule::new(
                            &id,
                            ForwardKind::Local,
                            &name,
                            false,
                            lp,
                            rp,
                            "127.0.0.1",
                        )
                        .ok()
                        .map(ForwardsEdit::Add);
                    }
                }
                ui.separator();
                ui.heading(t("SOCKS5 через этот SSH", "SOCKS5 over this SSH"));
                ui.label(t("Слушает только 127.0.0.1 этого компьютера. Клиент выбирает любой адрес; имена разрешает SSH-сервер.", "Listens on this computer's 127.0.0.1 only. The client picks any destination; the SSH server resolves names."));
                if let Some(port) = tab.sftp.socks_port {
                    ui.monospace(format!("socks5://127.0.0.1:{port}"));
                    if ui
                        .add_enabled(live, Button::new(t("Остановить SOCKS5", "Stop SOCKS5")))
                        .clicked()
                    {
                        return DialogAction::Send(Command::SocksTunnel {
                            pane,
                            enable: false,
                        });
                    }
                } else if ui
                    .add_enabled(
                        live && tab.connected_ssh(),
                        Button::new(t("Запустить SOCKS5", "Start SOCKS5")),
                    )
                    .clicked()
                {
                    return DialogAction::Send(Command::SocksTunnel { pane, enable: true });
                }
                // A start request outranks a list edit in the same frame: the
                // rule list is written by the store, the command is not.
                if let Some(command) = start {
                    return DialogAction::Send(command);
                }
                if let Some(edit) = edit {
                    return DialogAction::Forwards(edit);
                }
            }

            Self::Line { text, .. } => {
                ui.heading(t("Отправить строку", "Send a line"));
                ui.label(t(
                    "Строка и Enter — только в выбранную панель. Не для ввода пароля.",
                    "Send this line and Enter to the selected pane only. Not a password field.",
                ));
                egui::Grid::new("direct-line").show(ui, |ui| {
                    field(ui, t("Строка терминала", "Terminal line"), text)
                });
                if ui
                    .add_enabled(
                        live && valid_step(text),
                        Button::new(t("Отправить один раз", "Send once")),
                    )
                    .clicked()
                {
                    let mut bytes = std::mem::take(&mut **text).into_bytes();
                    bytes.push(b'\r');
                    return DialogAction::Send(Command::Input { pane, bytes });
                }
            }
            Self::Book { selected, .. } => {
                ui.heading(t("Макросы терминала", "Terminal macros"));
                ui.label(t("Только явно добавленные команды. Ввод терминала и пароли из книги не записываются.","Only explicitly added commands are saved. Terminal input and account passwords are not recorded."));
                if ui.button(t("Новый макрос", "New macro")).clicked() {
                    return Self::New {
                        pane,
                        draft: Draft::default(),
                    }
                    .open();
                }
                egui::ScrollArea::vertical()
                    .max_height(190.)
                    .show(ui, |ui| {
                        for m in &ws.snapshot.macros {
                            ui.push_id(&m.id, |ui| {
                                if ui
                                    .selectable_label(selected.as_ref() == Some(&m.id), &m.name)
                                    .clicked()
                                {
                                    *selected = Some(m.id.clone());
                                }
                            });
                        }
                    });
                if ws.snapshot.macros.is_empty() {
                    ui.small(t("Нет сохранённых макросов.", "No saved macros."));
                }
                let row = ws
                    .snapshot
                    .macros
                    .iter()
                    .find(|r| Some(&r.id) == selected.as_ref());
                if ui
                    .add_enabled(
                        live && row.is_some(),
                        Button::new(t("Выполнить…", "Run macro…")),
                    )
                    .clicked()
                    && let Some(m) = row
                {
                    return Self::Run {
                        pane,
                        entry: m.clone(),
                    }
                    .open();
                }
                if ui
                    .add_enabled(row.is_some(), Button::new(t("Удалить…", "Delete macro…")))
                    .clicked()
                    && let Some(m) = row
                {
                    return Self::Delete {
                        pane,
                        entry: m.clone(),
                    }
                    .open();
                }
            }
            Self::New { draft, .. } => return draft.ui(ui, l),
            Self::Run { entry, .. } => {
                ui.heading(t("Выполнить макрос?", "Run this macro?"));
                ui.strong(&entry.name);
                ui.label(format!("{}: {}", t("Строк", "Lines"), entry.steps));
                ui.label(t(
                    "Команды будут введены с Enter только в указанную панель.",
                    "Each line will be submitted with Enter to this pane only.",
                ));
                if ui
                    .add_enabled(live, Button::new(t("Выполнить один раз", "Run once")))
                    .clicked()
                {
                    return DialogAction::Send(Command::PlayMacro {
                        pane,
                        id: entry.id.clone(),
                    });
                }
            }
            Self::Delete { entry, .. } => {
                ui.heading(t("Удалить макрос?", "Delete this macro?"));
                ui.strong(&entry.name);
                if ui.button(t("Удалить макрос", "Delete macro")).clicked() {
                    return DialogAction::Send(Command::DeleteMacro(entry.id.clone()));
                }
            }
        }
        DialogAction::Stay
    }
}
impl Draft {
    fn ui(&mut self, ui: &mut Ui, l: Language) -> DialogAction {
        let t = |a, b| l.text(a, b);
        ui.heading(t("Новый макрос", "New macro"));
        ui.label(t("Добавьте команды по одной. Не вводите пароли или токены. Сохранение не выполняет команды.","Add commands one at a time. Never enter passwords or tokens. Saving does not execute any commands."));
        egui::Grid::new("manual-steps")
            .num_columns(2)
            .show(ui, |ui| {
                field(ui, t("Имя макроса", "Macro name"), &mut self.name);
                field(ui, t("Команда шага", "Step command"), &mut self.step);
            });
        let used: usize = self.steps.iter().map(|s| s.len() + 1).sum();
        let can = valid_step(&self.step)
            && self.steps.len() < MAX_STEPS
            && used + self.step.len() <= MAX_BODY;
        if ui
            .add_enabled(can, Button::new(t("Добавить шаг", "Add step")))
            .clicked()
        {
            self.steps.push(std::mem::take(&mut *self.step));
        }
        egui::ScrollArea::vertical()
            .max_height(124.)
            .show(ui, |ui| {
                for (i, s) in self.steps.iter().enumerate() {
                    ui.label(format!("{}. {s}", i + 1));
                }
            });
        if !self.steps.is_empty()
            && ui
                .button(t("Убрать последний шаг", "Remove last step"))
                .clicked()
            && let Some(s) = self.steps.pop()
        {
            drop(Zeroizing::new(s));
        }
        if ui
            .add_enabled(
                !self.name.trim().is_empty() && !self.steps.is_empty() && self.step.is_empty(),
                Button::new(t("Сохранить макрос", "Save macro")),
            )
            .clicked()
        {
            return DialogAction::Send(Command::SaveMacro {
                name: std::mem::take(&mut self.name),
                body: SecretText::new(self.steps.join("\n")),
            });
        }
        DialogAction::Stay
    }
}
