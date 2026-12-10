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
mod syntax;
const MAX: usize = 256 * 1024;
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
        }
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
                self.draft = Some(Draft::from_text(s.expose()));
                self.notice.clear();
            }
            EditorReply::Checked { unchanged } if self.draft.is_some() => {
                self.notice = if unchanged {
                    l.text(
                        "На момент проверки файл не изменился.",
                        "Source unchanged at time of check.",
                    )
                } else {
                    l.text(
                        "Конфликт: файл изменён или удалён. Сохраните локальную копию.",
                        "Conflict: source changed or was deleted. Save a local copy.",
                    )
                }
                .into();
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
