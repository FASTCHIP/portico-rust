//! One bounded editor. The original lives on the owning SFTP worker; only a
//! user-selected, previously nonexistent LOCAL file can be published here.
use crate::picker::Selection;
use eframe::egui;
use portico_model::{EditorReply, Language, PaneId, SecretText};
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, TryRecvError},
};
use zeroize::Zeroizing;
mod find_replace;
mod history;
mod merge_view;
mod syntax;
const MAX: usize = 256 * 1024;
/// Bounded draft history: at most this many versions, each at most `MAX` bytes.
const HISTORY_VERSIONS: usize = 20;
struct Draft {
    body: Zeroizing<String>,
    bom: bool,
    crlf: bool,
}
impl Draft {
    fn from_text(src: &str) -> Self {
        let body = src.strip_prefix('\u{feff}').unwrap_or(src);
        let crlf = body.contains("\r\n") && !body.replace("\r\n", "").contains(['\n', '\r']);
        Self {
            body: Zeroizing::new(if crlf {
                body.replace("\r\n", "\n")
            } else {
                body.to_owned()
            }),
            bom: src.len() != body.len(),
            crlf,
        }
    }
    fn encode(&self) -> Zeroizing<String> {
        let mut s = Zeroizing::new(String::new());
        if self.bom {
            s.push('\u{feff}');
        }
        for c in self.body.chars() {
            if c == '\n' && self.crlf {
                s.push('\r');
            }
            s.push(c);
        }
        s
    }
}
/// The draft's own line ending and BOM normalisation, so a comparison and the
/// draft use the same line structure: CRLF becomes LF and the BOM is dropped.
fn normalized(text: &str) -> Zeroizing<String> {
    Draft::from_text(text).body
}
fn save_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::path::Component;
    #[cfg(windows)]
    if !matches!(path.components().next(),Some(Component::Prefix(p)) if matches!(p.kind(),std::path::Prefix::Disk(_)))
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    if !path.is_absolute()
        || bytes.len() > MAX
        || path.components().any(|c| match c {
            Component::ParentDir => true,
            Component::Normal(s) => s.to_string_lossy().contains(':'),
            _ => false,
        })
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let mut f = tempfile::Builder::new()
        .prefix(".portico-draft-")
        .tempfile_in(dir)?;
    f.write_all(bytes)?;
    f.as_file().sync_all()?;
    f.persist_noclobber(path).map_err(|e| e.error)?;
    Ok(())
}
pub(crate) enum Action {
    Stay,
    Check,
    /// Write the encoded draft back over the remote source.
    Save,
    Close,
}
pub(crate) struct Editor {
    pub pane: PaneId,
    pub doc: u64,
    pub hidden: bool,
    maximized: bool,
    raise: bool,
    pub(crate) path: String,
    draft: Option<Draft>,
    pending: bool,
    dirty: bool,
    remote_saving: bool,
    recovery: Option<PathBuf>,
    discard: bool,
    notice: String,
    store_notice: String,
    picker: Selection,
    writing: Option<Receiver<io::Result<PathBuf>>>,
    mode: syntax::Mode,
    picked_mode: bool,
    /// The text as opened from the server, for the base column of a conflict.
    opened: Option<Zeroizing<String>>,
    /// Three-version view of the last refused save, cleared by any new check.
    merge: Option<merge_view::MergeView>,
    /// Bounded versions of this draft; `None` until the first version is kept.
    history: Option<history::DraftHistory>,
}
impl Editor {
    pub fn new(pane: PaneId, doc: u64, path: String) -> Self {
        Self {
            pane,
            doc,
            hidden: false,
            maximized: false,
            raise: false,
            path,
            draft: None,
            pending: true,
            dirty: false,
            remote_saving: false,
            recovery: None,
            discard: false,
            notice: String::new(),
            store_notice: String::new(),
            picker: Selection::default(),
            writing: None,
            mode: syntax::Mode::Text,
            picked_mode: false,
            opened: None,
            merge: None,
            history: None,
        }
    }
    /// Keep the current draft as a version; the history is created on first use.
    /// Refused silently when there is no draft yet or the text is unchanged.
    fn remember(&mut self, reason: history::Reason) {
        let Some(draft) = self.draft.as_ref() else {
            return;
        };
        let kept = self
            .history
            .get_or_insert_with(|| history::DraftHistory::new(HISTORY_VERSIONS, MAX));
        kept.record(&draft.body, reason);
    }
    /// Syntax mode in effect, for window tests and status.
    #[cfg(test)]
    pub fn mode(&self) -> syntax::Mode {
        self.mode
    }
    /// The exact bytes to send back: BOM, line endings and final newline as edited.
    pub fn body(&self) -> Option<SecretText> {
        self.draft
            .as_ref()
            .map(|d| SecretText::new(d.encode().to_string()))
    }
    pub fn bring_back(&mut self) {
        self.hidden = false;
        self.raise = true;
    }
    pub fn guard_hidden_close(&mut self, ctx: &egui::Context) {
        if (self.dirty || self.remote_saving || self.writing.is_some())
            && ctx.input(|i| i.viewport().close_requested())
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.bring_back();
            self.discard = !self.remote_saving && self.writing.is_none();
        }
    }
    pub fn receive(&mut self, reply: EditorReply, l: Language) {
        if !self.pending {
            return;
        }
        match reply {
            EditorReply::Opened(s) if self.draft.is_none() => {
                if !self.picked_mode {
                    self.mode = syntax::detect(&self.path, s.expose());
                }
                self.opened = Some(normalized(s.expose()));
                self.draft = Some(Draft::from_text(s.expose()));
                self.notice.clear();
                self.remember(history::Reason::Opened);
            }
            EditorReply::Checked {
                unchanged,
                conflict,
            } if self.draft.is_some() => {
                self.merge = None;
                if unchanged {
                    self.notice = l
                        .text(
                            "На момент проверки файл не изменился.",
                            "Source unchanged at time of check.",
                        )
                        .into();
                } else {
                    let truncated = conflict.as_ref().is_some_and(|c| c.truncated);
                    self.notice = if truncated {
                        l.text(
                            "Конфликт: файл изменён или удалён. Слишком много строк для сравнения, сохраните локальную копию.",
                            "Conflict: source changed or was deleted. Too many lines to compare, save a local copy.",
                        )
                    } else {
                        l.text(
                            "Конфликт: файл изменён или удалён. Сравните три версии ниже.",
                            "Conflict: source changed or was deleted. Compare the three versions below.",
                        )
                    }
                    .into();
                    self.merge = match (conflict, self.opened.as_deref(), self.draft.as_ref()) {
                        (Some(view), Some(base), Some(draft)) if !view.truncated => {
                            merge_view::MergeView::new(
                                base,
                                &draft.body,
                                &normalized(view.remote.expose()),
                                view.blocks.clone(),
                            )
                        }
                        _ => None,
                    };
                }
            }
            EditorReply::RecoveryReady { path } if self.remote_saving => {
                self.recovery = Some(path);
                return;
            }
            EditorReply::Saved { bytes, retained }
                if self.remote_saving && self.draft.is_some() =>
            {
                if !retained {
                    self.recovery = None;
                }
                self.dirty = false;
                self.discard = false;
                self.notice = format!(
                    "{}: {bytes} {}",
                    l.text("Записано на сервер", "Written to server"),
                    l.text("байт", "bytes")
                );
                self.remember(history::Reason::Saved);
            }
            EditorReply::Failed(m) => self.notice = m,
            _ => return,
        }
        self.pending = false;
        self.remote_saving = false;
    }
    pub fn show(&mut self, ctx: &egui::Context, l: Language, connected: bool) -> Action {
        let t = |a, b| l.text(a, b);
        let mut action = Action::Stay;
        if !connected && self.remote_saving {
            self.pending = false;
            self.remote_saving = false;
            self.notice = t(
                "Соединение прервано. Проверьте файл перед повторной записью.",
                "Disconnected. Check the file before saving again.",
            )
            .into();
        }
        let writing = self.writing.is_some() || self.remote_saving;
        if (writing || self.dirty) && ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.discard = !writing;
        }
        if let Some(rx) = &self.writing {
            let done = match rx.try_recv() {
                Ok(r) => Some(r),
                Err(TryRecvError::Disconnected) => Some(Err(io::ErrorKind::BrokenPipe.into())),
                Err(TryRecvError::Empty) => None,
            };
            if let Some(done) = done {
                self.writing = None;
                match done {
                    Ok(p) => {
                        self.dirty = false;
                        self.store_notice = format!(
                            "{}: {}",
                            t("Локальная копия сохранена", "Local copy saved"),
                            p.display()
                        );
                    }
                    Err(e) => {
                        self.store_notice = if e.kind() == io::ErrorKind::AlreadyExists {
                            t(
                                "Файл уже существует. Выберите новое имя.",
                                "File already exists. Choose a new name.",
                            )
                        } else {
                            t("Локальная копия не сохранена.", "Local copy was not saved.")
                        }
                        .into()
                    }
                }
            }
        }
        if !ctx.embed_viewports() {
            let id = egui::ViewportId::from_hash_of(("native-sftp-editor", self.pane, self.doc));
            let title = format!("{} — {}", t("Редактор SFTP", "SFTP editor"), self.path);
            let builder = egui::ViewportBuilder::default()
                .with_icon(crate::app_icon())
                .with_title(title)
                .with_inner_size([840., 700.])
                .with_min_inner_size([490., 400.])
                .with_decorations(true)
                .with_maximize_button(true)
                .with_minimize_button(true)
                .with_close_button(true)
                .with_resizable(true)
                .with_taskbar(true);
            return ctx.show_viewport_immediate(id, builder, |ui, _| {
                let c = ui.ctx().clone();
                if self.raise {
                    c.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    c.send_viewport_cmd(egui::ViewportCommand::Focus);
                    self.raise = false;
                }
                if c.input(|i| i.viewport().close_requested()) {
                    if !writing && !self.dirty {
                        return Action::Close;
                    }
                    c.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                    self.discard = !writing;
                }
                let large = c.input(|i| i.viewport().maximized.unwrap_or(false));
                egui::Frame::central_panel(ui.style())
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("editor-native-page")
                            .show(ui, |ui| {
                                ui.push_id(("editor-document", self.pane, self.doc), |ui| {
                                    self.controls(ui, l, connected, writing, large, true)
                                })
                                .inner
                            })
                    })
                    .inner
                    .inner
            });
        }
        let large = self.maximized;
        let window = egui::Window::new(t("Редактор SFTP", "SFTP editor"))
            .id(egui::Id::new(("sftp-editor", self.doc, large)))
            .default_width(510.)
            .resizable(true)
            .collapsible(false);
        let window = if large {
            window
                .fixed_rect(ctx.content_rect().shrink(8.))
                .movable(false)
        } else {
            window
        };
        window.show(ctx, |ui| {
            action = self.controls(ui, l, connected, writing, large, false)
        });
        action
    }
    /// Move the chosen sides of the conflict view into the draft and drop the
    /// view. True when a view was applied; the server file is never touched.
    pub fn apply_merge(&mut self) -> bool {
        let Some(merged) = self.merge.as_ref().map(merge_view::MergeView::merged) else {
            return false;
        };
        let Some(draft) = self.draft.as_mut() else {
            return false;
        };
        draft.body = Zeroizing::new(merged);
        self.dirty = true;
        self.merge = None;
        self.remember(history::Reason::MergeApplied);
        true
    }
    fn controls(
        &mut self,
        ui: &mut egui::Ui,
        l: Language,
        connected: bool,
        writing: bool,
        large: bool,
        native: bool,
    ) -> Action {
        let t = |a, b| l.text(a, b);
        let mut action = Action::Stay;
        let ctx = ui.ctx().clone();
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    !writing,
                    egui::Button::new(t("Свернуть к терминалу", "Minimize to terminal")),
                )
                .clicked()
            {
                if native {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                } else {
                    self.hidden = true;
                }
            }
            if ui
                .button(if large {
                    t("Вернуть размер", "Restore size")
                } else {
                    t("Развернуть редактор", "Maximize editor")
                })
                .clicked()
            {
                if native {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!large));
                } else {
                    self.maximized = !large;
                }
            }
        });
        if native {
            let full = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
            let key = ctx.input_mut(|i| {
                i.consume_key(egui::Modifiers::NONE, egui::Key::F11)
                    || (full && i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
            });
            if ui
                .button(if full {
                    t("Выйти из полного экрана (F11)", "Exit full screen (F11)")
                } else {
                    t("На полный экран (F11)", "Full screen (F11)")
                })
                .clicked()
                || key
            {
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(!full));
            }
        }
        let title = ui.add(
            egui::Label::new(format!("SFTP: {}", self.path)).sense(if native {
                egui::Sense::click_and_drag()
            } else {
                egui::Sense::hover()
            }),
        );
        if native && title.drag_started() {
            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }

        ui.horizontal(|ui| {
            let label = ui.label(t("Синтаксис:", "Syntax:")).id;
            egui::ComboBox::from_id_salt(("syntax", self.doc))
                .selected_text(self.mode.label())
                .show_ui(ui, |ui| {
                    for mode in syntax::Mode::ALL {
                        if ui
                            .selectable_label(self.mode == mode, mode.label())
                            .clicked()
                            && self.mode != mode
                        {
                            self.mode = mode;
                            self.picked_mode = true;
                        }
                    }
                })
                .response
                .labelled_by(label);
        });
        ui.small(t(
            "Ctrl+S записывает файл на сервер; локальная копия — отдельной кнопкой.",
            "Ctrl+S writes the file to the server; a local copy has its own button.",
        ));
        ui.small(t("В Windows черновик шифруется для вашей учётной записи в editor-recovery. Восстановление: portico --recover-draft <файл.dpapi> <новый файл>. Без защиты запись не начинается.","Before upload, Windows encrypts the draft in editor-recovery for this user. Restore with portico --recover-draft <draft.dpapi> <new file>. It is kept on failure."));
        if let Some(p) = &self.recovery {
            ui.label(format!(
                "{}: {}",
                t("Аварийная копия", "Recovery copy"),
                p.display()
            ));
        }
        if !connected {
            ui.label(t("Соединение закрыто.", "Disconnected."));
        } else if self.remote_saving {
            ui.label(t("Запись на сервер…", "Writing to server…"));
        } else if self.pending {
            ui.label(t("Чтение с сервера…", "Reading from server…"));
        }
        if !self.notice.is_empty() {
            ui.label(&self.notice);
        }
        let mut apply_merge = false;
        let mut hide_merge = false;
        if let Some(view) = self.merge.as_mut() {
            let (taken, total) = view.summary();
            ui.separator();
            ui.label(
                egui::RichText::new(format!(
                    "{} {taken} / {total}",
                    t("Из сервера взято", "Taken from server")
                ))
                .strong(),
            );
            ui.horizontal_wrapped(|ui| {
                if ui.button(t("Всё из сервера", "All from server")).clicked() {
                    view.choose_all(merge_view::Side::Remote);
                }
                if ui.button(t("Всё локально", "All local")).clicked() {
                    view.choose_all(merge_view::Side::Local);
                }
                if ui
                    .button(t("Скрыть сравнение", "Hide comparison"))
                    .clicked()
                {
                    hide_merge = true;
                }
            });
            let height = (ctx.content_rect().height() * 0.45).clamp(120., 360.);
            egui::ScrollArea::vertical()
                .id_salt("editor-merge-scroll")
                .max_height(height)
                .show(ui, |ui| {
                    for i in 0..view.blocks().len() {
                        ui.push_id(("editor-merge-block", i), |ui| {
                            let choice = view.choice(i);
                            ui.horizontal_wrapped(|ui| {
                                ui.label(egui::RichText::new(format!(
                                    "{} {}",
                                    t("Блок", "Block"),
                                    i + 1
                                )));
                                if ui
                                    .selectable_label(
                                        choice == merge_view::Side::Local,
                                        t("Локально", "Local"),
                                    )
                                    .clicked()
                                {
                                    view.choose(i, merge_view::Side::Local);
                                }
                                if ui
                                    .selectable_label(
                                        choice == merge_view::Side::Remote,
                                        t("Из сервера", "From server"),
                                    )
                                    .clicked()
                                {
                                    view.choose(i, merge_view::Side::Remote);
                                }
                            });
                            let columns = [
                                (t("Было", "Base"), view.base_lines(i)),
                                (t("Мой черновик", "My draft"), view.local_lines(i)),
                                (t("На сервере", "On the server"), view.remote_lines(i)),
                            ];
                            ui.columns(3, |cols| {
                                for (n, (title, lines)) in columns.iter().enumerate() {
                                    let shown = lines.len().min(40);
                                    let mut text = lines[..shown].join("\n");
                                    if lines.len() > shown {
                                        text.push_str(&format!(
                                            "\n[+] {}",
                                            format_args!(
                                                "{} {}",
                                                lines.len() - shown,
                                                t("строк", "lines")
                                            )
                                        ));
                                    }
                                    cols[n].label(egui::RichText::new(*title).small().strong());
                                    cols[n].label(egui::RichText::new(text).monospace());
                                }
                            });
                        });
                    }
                });
            if ui
                .button(t(
                    "Применить выбранное к черновику",
                    "Apply the chosen sides to the draft",
                ))
                .clicked()
            {
                apply_merge = true;
            }
        }
        if hide_merge {
            self.merge = None;
        }
        if apply_merge && self.apply_merge() {
            self.store_notice = t(
                "Выбранные стороны перенесены в черновик. Файл на сервере не изменён.",
                "The chosen sides are in the draft. The server file is unchanged.",
            )
            .into();
        }
        let mut undo_history = false;
        let mut redo_history = false;
        let mut restore_from_history: Option<usize> = None;
        let mut keep_version = false;
        if let Some(kept) = self.history.as_ref() {
            let current = kept.position();
            let len = kept.len();
            let rows = kept.versions();
            ui.separator();
            ui.collapsing(
                t("История черновика", "Draft history"),
                |ui| {
                    ui.horizontal_wrapped(|ui| {
                        let can_undo = current.is_some_and(|pos| pos > 0);
                        if ui
                            .add_enabled(can_undo, egui::Button::new(t("Отменить", "Undo")))
                            .clicked()
                        {
                            undo_history = true;
                        }
                        let can_redo = current.is_some_and(|pos| pos + 1 < len);
                        if ui
                            .add_enabled(can_redo, egui::Button::new(t("Повторить", "Redo")))
                            .clicked()
                        {
                            redo_history = true;
                        }
                        if ui
                            .button(t("Запомнить версию", "Keep this version"))
                            .clicked()
                        {
                            keep_version = true;
                        }
                    });
                    egui::ScrollArea::vertical()
                        .id_salt("editor-history-scroll")
                        .max_height(160.)
                        .show(ui, |ui| {
                            for (i, row) in rows.iter().enumerate() {
                                ui.push_id(("editor-history-row", i), |ui| {
                                    ui.horizontal_wrapped(|ui| {
                                        let reason = match row.reason {
                                            history::Reason::Opened => t("открыт", "opened"),
                                            history::Reason::Saved => t("сохранён", "saved"),
                                            history::Reason::MergeApplied => t("слияние", "merged"),
                                            history::Reason::Manual => t("вручную", "manual"),
                                        };
                                        ui.label(format!(
                                            "{} {} · {} {} · {reason}",
                                            t("Версия", "Version"),
                                            i + 1,
                                            row.bytes,
                                            t("байт", "bytes")
                                        ));
                                        if current == Some(i) {
                                            ui.label(
                                                egui::RichText::new(t("текущая", "current"))
                                                    .strong(),
                                            );
                                        }
                                        if ui.small_button(t("Восстановить", "Restore")).clicked()
                                        {
                                            restore_from_history = Some(i);
                                        }
                                    });
                                });
                            }
                        });
                },
            );
        }
        if keep_version {
            self.remember(history::Reason::Manual);
        }
        let moved = if undo_history {
            self.history.as_mut().and_then(history::DraftHistory::undo)
        } else if redo_history {
            self.history.as_mut().and_then(history::DraftHistory::redo)
        } else if let Some(index) = restore_from_history {
            self.history.as_mut().and_then(|kept| kept.restore(index))
        } else {
            None
        }
        .map(str::to_owned);
        if let Some(text) = moved {
            if let Some(draft) = self.draft.as_mut() {
                draft.body = Zeroizing::new(text);
            }
            self.dirty = true;
            self.merge = None;
            self.store_notice = t(
                "Текст взят из истории черновика. Файл на сервере не изменён.",
                "Text taken from the draft history. The server file is unchanged.",
            )
            .into();
        }
        if let Some(d) = &mut self.draft {
            let enabled = !writing;
            let lab = ui.label(t("Текст файла", "File text")).id;
            let data = &mut *d.body;
            let mut changed = false;
            egui::ScrollArea::vertical()
                .max_height(if native {
                    (ctx.content_rect().height() - 330.).max(120.)
                } else {
                    (ctx.content_rect().height() * if large { 0.57 } else { 0.32 }).max(64.)
                })
                .id_salt("editor-text-scroll")
                .show(ui, |ui| {
                    let mode = self.mode;
                    let mut layouter = |ui: &egui::Ui, buf: &dyn egui::TextBuffer, wrap: f32| {
                        ui.fonts_mut(|f| f.layout_job(syntax::job(ui, mode, buf.as_str(), wrap)))
                    };
                    let resp = ui
                        .add_enabled(
                            enabled,
                            egui::TextEdit::multiline(data)
                                .lock_focus(true)
                                .desired_rows(if native {
                                    ((ctx.content_rect().height() - 330.)
                                        / ui.text_style_height(&egui::TextStyle::Monospace))
                                    .clamp(7., 100.) as usize
                                } else if large {
                                    24
                                } else {
                                    6
                                })
                                .desired_width(f32::INFINITY)
                                .char_limit(MAX)
                                .layouter(&mut layouter),
                        )
                        .labelled_by(lab);
                    changed = resp.changed();
                    if enabled {
                        use egui::accesskit::{Action, ActionData};
                        ui.input_mut(|i| {
                            i.consume_accesskit_action_requests(resp.id, |a| {
                                if a.action != Action::SetValue {
                                    return false;
                                }
                                if let Some(ActionData::Value(v)) = &a.data
                                    && v.len() <= MAX
                                    && !v
                                        .chars()
                                        .any(|c| c.is_control() && !matches!(c, '\n' | '\t' | '\r'))
                                    && v.as_ref() != data
                                {
                                    *data = v.to_string();
                                    changed = true;
                                }
                                true
                            })
                        });
                        ui.ctx()
                            .accesskit_node_builder(resp.id, |n| n.add_action(Action::SetValue));
                    }
                });
            if changed {
                self.dirty = true;
                self.discard = false;
                self.store_notice.clear();
            }
            if ui
                .add_enabled(
                    connected && !self.pending && enabled,
                    egui::Button::new(t("Проверить оригинал", "Check source")),
                )
                .clicked()
            {
                self.pending = true;
                self.notice.clear();
                action = Action::Check;
            }
            let ready = connected && !self.pending && enabled;
            if ui
                .add_enabled(
                    ready,
                    egui::Button::new(t("Записать на сервер", "Write to server")),
                )
                .clicked()
                || (ready
                    && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::S)))
            {
                self.pending = true;
                self.notice.clear();
                self.remote_saving = true;
                self.discard = false;
                action = Action::Save;
            }
            self.picker.ui(ui, l, Some("draft.txt"), enabled);
            let save = ui
                .add_enabled(
                    enabled && self.picker.path().is_some(),
                    egui::Button::new(t("Сохранить локальную копию", "Save local copy")),
                )
                .clicked();
            if save && enabled {
                if let Some(path) = self.picker.path() {
                    let bytes = d.encode();
                    let (tx, rx) = mpsc::channel();
                    if std::thread::Builder::new()
                        .name("local-editor-save".into())
                        .spawn(move || {
                            let _ = tx.send(save_new(&path, bytes.as_bytes()).map(|()| path));
                        })
                        .is_ok()
                    {
                        self.writing = Some(rx);
                    } else {
                        self.store_notice =
                            t("Не удалось начать запись.", "Could not start save.").into();
                    }
                } else {
                    self.store_notice =
                        t("Выберите новый локальный файл.", "Choose a new local file.").into();
                }
            }
        }
        if !self.store_notice.is_empty() {
            ui.label(&self.store_notice);
        }
        if self.discard {
            ui.label(t(
                "Остались несохранённые правки.",
                "There are unsaved edits.",
            ));
            if ui
                .button(t("Продолжить редактирование", "Keep editing"))
                .clicked()
            {
                self.discard = false;
            }
            if ui
                .button(t("Закрыть без сохранения", "Discard and close"))
                .clicked()
            {
                action = Action::Close;
            }
        } else if ui
            .add_enabled(
                !writing,
                egui::Button::new(t("Закрыть редактор", "Close editor")),
            )
            .clicked()
        {
            if self.dirty {
                self.discard = true;
            } else {
                action = Action::Close;
            }
        }
        action
    }
}
#[cfg(test)]
mod tests;
