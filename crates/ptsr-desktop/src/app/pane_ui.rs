use super::*;
use crate::{state::Split, tools::Tool};
impl PtsrApp {
    pub(super) fn open_find(&mut self) {
        if let Some(id) = self.ws.active
            && let Some(term) = self.ws.tab_mut(id).and_then(Tab::term_mut)
        {
            let f = term.find.get_or_insert_with(Default::default);
            f.autofocus = true;
            self.focus_terminal = false;
        }
    }
    pub(super) fn work_area(&mut self, ui: &mut Ui, active: PaneId, s: &Settings, blocked: bool) {
        if self
            .ws
            .tab(active)
            .is_some_and(|tab| tab.protocol == Some(Protocol::Rdp))
        {
            self.rdp_area(ui, active, s.language, blocked);
            return;
        }
        let Some(g) = self.ws.group(active) else {
            return;
        };
        let owner = g.id;
        let mode = g.split;
        let panes = g.panes.clone();
        let lang = s.language;
        let p = s.theme.palette();
        let t = |a, b| lang.text(a, b);
        let mut change = None;
        ui.horizontal_wrapped(|ui| {
            ui.small(t("Раскладка:", "Layout:"));
            for m in [Split::One, Split::Columns, Split::Rows, Split::Grid] {
                if ui.selectable_label(m == mode, m.label(lang)).clicked() && m != mode {
                    change = Some(m);
                }
            }
            if ui
                .add(raised(t("Найти", "Find")))
                .on_hover_text("Ctrl+Shift+F")
                .clicked()
            {
                self.open_find();
            }
            let live = self
                .ws
                .active_tab()
                .is_some_and(|t| t.stage == Stage::Connected);
            if ui
                .add_enabled(live, raised(t("Строка…", "Send line…")))
                .clicked()
            {
                self.dialog = Some(Dialog::Tools(Tool::line(active)));
            }
            if let Some(tab) = self.ws.tab_mut(active).filter(|t| t.connected_ssh()) {
                let label = if tab.mux.token != 0 {
                    t("● Фоновые сеансы", "● Background sessions")
                } else {
                    t("Фоновые сеансы", "Background sessions")
                };
                if ui
                    .add_enabled(!blocked, egui::Button::new(label).selected(tab.mux.visible))
                    .clicked()
                {
                    tab.mux.visible = !tab.mux.visible;
                    if tab.mux.visible && tab.mux.token == 0 {
                        self.ws
                            .mux_request(active, ptsr_model::mux::Request::Refresh);
                    }
                }
            }
            if self.ws.active_tab().is_some_and(Tab::connected_ssh)
                && ui.add(raised(t("Туннель…", "Tunnel…"))).clicked()
            {
                self.dialog = Some(Dialog::Tools(Tool::Tunnel {
                    pane: active,
                    port: String::new(),
                    local: String::new(),
                }));
            }
            if ui
                .add_enabled(
                    self.ws.active_tab().is_some(),
                    raised(t("Диагностика", "Diagnostics")),
                )
                .clicked()
            {
                self.dialog = Some(Dialog::Tools(Tool::Diagnostics { pane: active }));
            }
            if ui
                .add_enabled(
                    self.ws.ready && !self.ws.offline,
                    raised(t("Макросы", "Macros")),
                )
                .clicked()
            {
                self.dialog = Some(Dialog::Tools(Tool::book(active)));
            }
        });
        if let Some(mode) = change {
            if self.ws.needs_confirmation(owner, mode) {
                self.dialog = Some(Dialog::Tools(Tool::Layout { owner, split: mode }));
            } else {
                self.ws.change_layout(owner, mode, false);
            }
            ui.ctx().request_repaint();
        }
        let blocked = blocked || self.dialog.is_some();
        let mux_focus = self.mux_bar(ui, active, lang, blocked);
        let obstructed = blocked || mux_focus;
        // A search panel owns its whole input frame, including the frame that dismisses it.
        // Otherwise Escape + queued text can reach the newly focused terminal together.
        let searching = self.ws.tab(active).is_some_and(Tab::is_searching);
        if !obstructed && searching {
            self.search_bar(ui, active, lang);
        }
        let available = ui.available_rect_before_wrap();
        let (nx, ny) = mode.dimensions();
        let size = available.size() / Vec2::new(nx as f32, ny as f32);
        let mut pick = None;
        for (i, id) in panes.iter().copied().enumerate() {
            let pos = available.min + Vec2::new((i % nx) as f32 * size.x, (i / nx) as f32 * size.y);
            let rect = egui::Rect::from_min_size(pos, size).shrink(1.0);
            if rect.width() < 12. || rect.height() < 12. {
                continue;
            }
            let mut sub = ui.new_child(
                UiBuilder::new()
                    .id_salt(("terminal-cell", id))
                    .max_rect(rect.shrink(2.0))
                    .layout(Layout::top_down(Align::Min)),
            );
            sub.set_clip_rect(rect.intersect(ui.clip_rect()));
            let border = if active == id { p.accent } else { p.border };
            ui.painter().rect_stroke(
                rect,
                2.,
                Stroke::new(1.0, rgb(border)),
                egui::StrokeKind::Inside,
            );
            if sub
                .selectable_label(id == active, format!("{} {}", t("Панель", "Pane"), i + 1))
                .clicked()
            {
                pick = Some(id);
            }
            if self.terminal(&mut sub, id, s, obstructed || searching, id == active) {
                pick = Some(id);
            }
        }
        if !obstructed && let Some(id) = pick {
            self.ws.focus(id);
            self.focus_terminal = true;
            self.sync_files();
            ui.ctx().request_repaint();
        }
        self.link_sizes
            .retain(|pane, _| self.ws.tab(*pane).is_some());
    }
    fn rdp_area(&mut self, ui: &mut Ui, pane: PaneId, lang: Language, blocked: bool) {
        let t = |a, b| lang.text(a, b);
        let can_reconnect = !self.ws.offline && !blocked;
        if self
            .ws
            .tab(pane)
            .is_some_and(|tab| matches!(tab.content, crate::state::Content::Empty))
        {
            let settings = self.ws.snapshot.settings.clone();
            self.restored_pane(ui, pane, &settings, blocked);
            return;
        }
        let Some(tab) = self.ws.tab_mut(pane) else {
            return;
        };
        let crate::state::Content::Desktop(desktop) = &mut tab.content else {
            return;
        };
        let connected = tab.stage == Stage::Connected;
        let mut reconnect = false;
        let mut stop_text = false;
        let mut stop_drive = false;
        ui.horizontal_wrapped(|ui| {
            ui.strong(format!("RDP · {}", stage_name(lang, tab.stage)));
            if desktop.print_controls(ui, lang, blocked) {
                self.dialog = Some(Dialog::SavePrint {
                    pane,
                    selection: Default::default(),
                    failed: false,
                });
            }
            if connected {
                if let Some(meter) = desktop.sound.as_ref().and_then(std::sync::Weak::upgrade)
                    && let Some((frames, left, right)) = meter.reading()
                {
                    if frames == 0 {
                        ui.small(t("Звук: ожидание PCM", "Sound: waiting for PCM"));
                    } else {
                        let state = if left == 0 && right == 0 {
                            t("Звук: тишина", "Sound: silence")
                        } else {
                            t("Звук: есть сигнал", "Sound: signal received")
                        };
                        let format = t("48000 Гц · стерео · кадров", "48000 Hz · stereo · frames");
                        let peak = t("пики", "peaks");
                        ui.small(format!(
                            "{state} · {format}: {frames} · {peak} L/R: {left}/{right}"
                        ));
                    }
                }
                if let Some(label) = desktop.text_access_label(lang) {
                    ui.strong(label);
                    if desktop.text_access().is_some_and(|(policy, _)| policy.advertised()) {
                        stop_text = ui.add_enabled(!blocked, Button::new(t("Остановить обмен текстом", "Stop text sharing")))
                            .on_hover_text(t("Только в этой панели, включая автовосстановление. Профиль не изменится.", "Only in this pane, including automatic retries. The profile will not change."))
                            .clicked();
                    }
                }
                if let Some(access) = desktop.drive_access() {
                    use ptsr_model::rdp::{DriveAccess, RDP_SHARE_DOS_NAME};
                    let mode = match access {
                        DriveAccess::WritableFolder => {
                            t("папка, чтение и запись", "folder, read and write")
                        }
                        DriveAccess::ReadOnlyFolder => {
                            t("папка, только чтение", "folder, read only")
                        }
                        DriveAccess::SingleFile => {
                            t("один файл, только чтение", "one file, read only")
                        }
                    };
                    ui.strong(format!(
                        "{} {RDP_SHARE_DOS_NAME} {mode}",
                        t("Сейчас", "Now")
                    ));
                    stop_drive = ui.add_enabled(!blocked, Button::new(t("Отключить P:", "Disconnect P:")))
                        .on_hover_text(t("Прекратить доступ к файлам только в этой панели, включая автовосстановление. Профиль не изменится.", "Stop file access only in this pane, including automatic retries. The profile will not change."))
                        .clicked();
                }
                ui.checkbox(
                    &mut desktop.shrink_only,
                    t("Без увеличения", "Don't upscale"),
                );
                ui.small(t(
                    "Щёлкните изображение для ввода",
                    "Click the image to send input",
                ));
            } else if matches!(tab.stage, Stage::Closed | Stage::Failed) {
                reconnect = ui
                    .add_enabled(
                        can_reconnect,
                        Button::new(t("Подключиться снова", "Reconnect")),
                    )
                    .clicked();
            }
        });
        if !tab.message.is_empty() {
            if tab.stage == Stage::Failed {
                crate::forms::warning(ui, &tab.message);
            } else {
                ui.label(&tab.message);
            }
        }
        let mut lost_resize = false;
        if connected {
            let shown = desktop.show(ui, pane, lang, !blocked);
            if stop_text {
                self.ws.send(Command::StopRdpText { pane });
            }
            if stop_drive {
                self.ws.send(Command::StopRdpDrive { pane });
            }
            self.ws.send_rdp(pane, shown.inputs);
            if let Some((width, height)) = shown.resize {
                // The size still has to be handed to the worker; do that after
                // this borrow of the pane ends, because a pane without a live
                // session keeps it and must forget the request instead.
                lost_resize = !self.ws.send_rdp_resize(pane, width, height);
            }
        } else if reconnect {
            self.ws.reconnect_rdp(pane);
            ui.ctx().request_repaint();
        }
        if lost_resize
            && let Some(tab) = self.ws.tab_mut(pane)
            && let crate::state::Content::Desktop(desktop) = &mut tab.content
        {
            // Nothing was asked: the same viewport may ask again after a reconnect.
            desktop.resize_lost();
        }
    }

    fn search_bar(&mut self, ui: &mut Ui, pane: PaneId, lang: Language) {
        let Some(term) = self.ws.tab_mut(pane).and_then(Tab::term_mut) else {
            return;
        };
        let Some(mut f) = term.find.take() else {
            return;
        };
        let t = |a, b| lang.text(a, b);
        let rev = term.revision();
        let finished = f.advance(term.screen_mut(), rev, 64);
        let mut jump = finished;
        let mut close = false;
        egui::Grid::new(("find-query", pane))
            .num_columns(2)
            .show(ui, |ui| {
                let field =
                    crate::forms::field(ui, t("Текст для поиска", "Search text"), &mut f.query);
                if f.autofocus {
                    field.request_focus();
                    f.autofocus = false;
                }
                if field.changed() {
                    f.clear();
                }
            });
        ui.horizontal_wrapped(|ui| {
            // consume_key(NONE, Enter) also matches Shift+Enter and Alt+Enter.
            let (enter, prev) = ui.input_mut(|input| {
                let (mut enter, mut prev) = (false, false);
                input.events.retain(|event| {
                    let egui::Event::Key {
                        key: Key::Enter,
                        pressed: true,
                        modifiers,
                        ..
                    } = event
                    else {
                        return true;
                    };
                    if *modifiers == egui::Modifiers::SHIFT {
                        prev = true;
                    } else if *modifiers == egui::Modifiers::NONE {
                        enter = true;
                    } else {
                        return true;
                    }
                    false
                });
                (enter, prev)
            });
            // An unchanged query on this revision already has a scan or results.
            let can_start = f.permitted() && !f.busy() && !f.done();
            if ui
                .add_enabled(can_start, Button::new(t("Искать", "Search")))
                .clicked()
                || ((enter || prev) && can_start)
            {
                f.start(term.screen(), rev);
            }
            let available = f.done() && !f.hits.is_empty();
            let back = ui
                .add_enabled(available, Button::new(t("Назад", "Previous match")))
                .clicked();
            let forward = ui
                .add_enabled(available, Button::new(t("Вперёд", "Next match")))
                .clicked();
            // Resolve one direction per frame. An explicit click wins over Enter.
            let (back, forward) = if back || forward {
                (back, forward)
            } else {
                (prev, enter)
            };
            if available && back != forward {
                f.step(back);
                jump = true;
            }
            if f.done() {
                let n = f.hits.len();
                ui.label(format!(
                    "{}: {}/{}{}",
                    t("Совпадение", "Match"),
                    if n == 0 { 0 } else { f.index + 1 },
                    n,
                    if f.capped { "+" } else { "" }
                ));
            } else if f.busy() {
                ui.spinner();
            }
            close = ui.button(t("Закрыть поиск", "Close search")).clicked()
                || ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape));
        });
        if jump && let Some(h) = f.active() {
            term.scroll_to(h.start.0);
        }
        if close {
            term.scroll = 0;
            term.apply_scroll();
            self.focus_terminal = true;
        } else {
            if f.busy() {
                ui.ctx().request_repaint();
            }
            term.find = Some(f);
        }
    }
}
