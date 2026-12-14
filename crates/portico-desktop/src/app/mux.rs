//! Native toolbar for the active SSH pane. Never dispatch into the shell.
use super::*;
use crate::state::mux::Panel;
use portico_model::mux::{Engine, Package, Request, valid_name};
fn draw(ui: &mut Ui, m: &mut Panel, lang: Language, server: &str) -> (Option<Request>, bool) {
    let t = |ru, en| lang.text(ru, en);
    let mut action = None;
    let mut focused = false;
    ui.horizontal_wrapped(|ui| {
        if m.token != 0 {
            ui.strong(&m.label);
            if m.readonly {
                ui.label(t("Только просмотр", "Read only"));
            }
            if !m.installer
                && ui
                    .add_enabled(!m.busy, raised(t("Открепить", "Detach")))
                    .on_hover_text(t(
                        "Вернуться в обычный SSH, не завершая процесс",
                        "Return to shell without stopping the job",
                    ))
                    .clicked()
            {
                action = Some(Request::Detach);
            }
        } else {
            ui.strong(t("Обычный SSH", "SSH shell"));
        }
        if m.busy {
            ui.spinner();
            ui.small(t("Запрос к серверу…", "Waiting for server…"));
        } else if !m.installer
            && ui
                .add_enabled(m.epoch != 0, raised(t("Обновить список", "Refresh list")))
                .clicked()
        {
            action = Some(Request::Refresh);
        }
        if !m.status.is_empty() {
            ui.small(&m.status);
        }
    });
    if m.installer {
        ui.small(t("Отдельный терминал установки. Пароль вводите только в приглашении sudo. Не закрывайте до завершения.","Installation terminal. Only enter the password at the sudo prompt. Wait for completion."));
        return (action, false);
    }
    if m.busy {
        return (action, true);
    }
    let Some(inv) = m.inventory.as_ref() else {
        return (action, false);
    };
    if m.confirm.is_some() {
        let command = match m.confirm.as_ref() {
            Some(Request::Install {
                engine,
                package,
                root,
            }) => format!(
                "{}{} install {}",
                if *root { "" } else { "sudo " },
                if *package == Package::Apt {
                    "apt-get"
                } else {
                    "dnf"
                },
                engine.label()
            ),
            Some(Request::Deploy { arch }) => {
                format!("Portico Tools · Linux {arch} · SFTP → ~/.portico-tools-3.8a/")
            }
            _ => return (None, false),
        };
        ui.group(|ui|{
            ui.strong(format!("{}: {} · {}",t("Установка","Install"),server,inv.account));
            ui.monospace(command);
            ui.label(if matches!(m.confirm,Some(Request::Install{..})){t("Изменит системные пакеты. Подтвердите действие для этого сервера.","Changes system packages. Confirm for this server.")}else{t("Проверка подписи и SHA-256. Только профиль пользователя, без sudo. Не обходите запреты администратора.","Verify signature and SHA-256. User directory only; no sudo. Respect the server policy.")});
            ui.horizontal_wrapped(|ui|{
                if ui.add(raised(t("Установить","Install"))).clicked(){action=m.confirm.take();}
                if ui.button(t("Отмена","Cancel")).clicked(){m.confirm=None;}
            });
        });
        return (action, true);
    }
    if !inv.engines.is_empty() {
        if m.token == 0
            && let Some(target) = &m.recent
            && !target.occupied
            && inv.rows.contains(target)
            && ui
                .button(format!(
                    "{}: {} · {}",
                    t("Вернуться", "Return"),
                    target.engine.label(),
                    target.label
                ))
                .clicked()
        {
            action = Some(Request::Attach(target.clone()));
        }
        ui.horizontal_wrapped(|ui| {
            ui.label(t("Новый сеанс", "New session"));
            for &e in &inv.engines {
                if ui
                    .selectable_label(m.engine == Some(e), e.label())
                    .clicked()
                {
                    m.engine = Some(e);
                }
            }
            let name = ui.add(
                egui::TextEdit::singleline(&mut m.name)
                    .id_salt("mux-name")
                    .desired_width(132.)
                    .char_limit(64)
                    .hint_text(t("Имя", "Name")),
            );
            focused = name.has_focus() || name.lost_focus();
            let valid = valid_name(&m.name)
                && !inv
                    .rows
                    .iter()
                    .any(|r| Some(r.engine) == m.engine && r.label == m.name);
            if ui
                .add_enabled(valid, raised(t("Создать", "Create")))
                .clicked()
                && let Some(engine) = m.engine
            {
                action = Some(Request::Create {
                    engine,
                    name: m.name.clone(),
                });
            }
            if !valid && !m.name.is_empty() {
                ui.small(t(
                    "Свободное имя: буквы, цифры, - и _",
                    "Unique name: letters, digits, - and _",
                ));
            }
        });
        if m.token == 0 {
            ui.small(t("Сначала создайте сеанс, затем запускайте команду. Уже запущенный процесс не переносится.","Start the session before the command. Existing processes are not moved."));
        }
        if !inv.rows.is_empty() {
            egui::ScrollArea::horizontal()
                .id_salt("session-list")
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        for target in &inv.rows {
                            let name = format!("{} · {}", target.engine.label(), target.label);
                            let here = m.token != 0 && m.label == name;
                            let reserved = target.occupied && target.engine == Engine::Screen;
                            let prefix = if here {
                                "● "
                            } else if reserved {
                                t("Занят · ", "Busy · ")
                            } else if target.occupied {
                                t("Просмотр · ", "View · ")
                            } else {
                                ""
                            };
                            let text = format!("{prefix}{name}");
                            let hint = if reserved {
                                t(
                                    "Другой клиент подключён. Перехвата не будет.",
                                    "Already in use. No forced detach.",
                                )
                            } else {
                                t("Открыть существующий сеанс", "Return to existing session")
                            };
                            if ui
                                .push_id((target.engine.label(), &target.id), |ui| {
                                    ui.add_enabled(
                                        !here && !reserved,
                                        egui::Button::new(text).selected(here),
                                    )
                                    .on_hover_text(hint)
                                    .clicked()
                                })
                                .inner
                            {
                                action = Some(Request::Attach(target.clone()));
                            }
                        }
                    });
                });
        } else if m.token == 0 {
            ui.small(t("Нет открытых сеансов", "No open sessions"));
        }
    } else {
        ui.label(t(
            "На сервере не найдены tmux и screen.",
            "No tmux or screen on this server.",
        ));
    }
    if inv.warning {
        ui.small(t(
            "Не все списки удалось получить. Обновите после проверки прав.",
            "Some session lists are unavailable. Check permissions and refresh.",
        ));
    }
    if m.token == 0 {
        ui.horizontal_wrapped(|ui| {
            if inv.package != Package::None {
                for engine in [Engine::Tmux, Engine::Screen] {
                    if !inv.engines.contains(&engine)
                        && ui
                            .button(format!(
                                "{} {} · {}",
                                t("Установить", "Install"),
                                engine.label(),
                                if inv.package == Package::Apt {
                                    "APT"
                                } else {
                                    "DNF"
                                }
                            ))
                            .clicked()
                    {
                        m.confirm = Some(Request::Install {
                            engine,
                            package: inv.package,
                            root: inv.root,
                        });
                    }
                }
            }
            if !inv.engines.contains(&Engine::Portable) && !inv.engines.contains(&Engine::Tmux) {
                if ui
                    .add_enabled(
                        inv.tools,
                        raised(t("Из Portico Tools", "From Portico Tools")),
                    )
                    .clicked()
                {
                    m.confirm = Some(Request::Deploy {
                        arch: inv.arch.clone(),
                    });
                }
                if !inv.tools {
                    ui.small(if inv.arch.is_empty() {
                        t(
                            "Нужен Linux x86_64 или ARM64",
                            "Requires Linux x86_64 or ARM64",
                        )
                    } else {
                        t(
                            "Распакуйте подписанную папку Portico-Tools рядом с EXE.",
                            "Extract signed Portico-Tools beside the executable.",
                        )
                    });
                }
            }
        });
    }
    (action, focused || m.confirm.is_some())
}
impl PorticoApp {
    pub(super) fn mux_bar(
        &mut self,
        ui: &mut Ui,
        pane: PaneId,
        lang: Language,
        blocked: bool,
    ) -> bool {
        let Some(tab) = self.ws.tab_mut(pane).filter(|t| t.connected_ssh()) else {
            return false;
        };
        if !tab.mux.visible {
            return false;
        }
        let m = &mut tab.mux;
        let server = m.server.clone();
        let (action, capture) = ui
            .push_id(("mux", pane), |ui| {
                ui.add_enabled_ui(!blocked, |ui| draw(ui, m, lang, &server))
                    .inner
            })
            .inner;
        ui.separator();
        if let Some(action) = action {
            self.ws.mux_request(pane, action);
            self.focus_terminal = true;
            return true;
        }
        capture
    }
}
