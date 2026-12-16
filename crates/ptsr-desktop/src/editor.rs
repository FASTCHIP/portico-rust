//! One bounded editor. The original lives on the owning SFTP worker; only a
//! user-selected, previously nonexistent LOCAL file can be published here.
use crate::picker::Selection;
use eframe::egui;
use ptsr_model::{EditorEncoding, EditorReply, Language, PaneId, SecretText};
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, TryRecvError},
};
use zeroize::Zeroizing;
mod find_replace;
mod gutter;
mod history;
mod marks;
mod merge_view;
mod regex;
mod search_bar;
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
    // The recovery copy is UTF-8 even when the server uses Windows-1251.
    fn fits(&self, body: &str, insert: &str) -> bool {
        let bytes = body.len() + insert.len() + if self.bom { 3 } else { 0 };
        bytes <= MAX
            && (!self.crlf
                || body.matches('\n').count() + insert.matches('\n').count() <= MAX - bytes)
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
// TextEdit deletes the selection before inserting, and char_limit silently
// clips the insertion. Stage edits lazily so a refusal restores the entire
// pre-input draft before egui records its undo state, even for a paste.
struct DraftInput<'a> {
    draft: &'a Draft,
    staged: Option<Zeroizing<String>>,
    rejected: bool,
}
impl egui::TextBuffer for DraftInput<'_> {
    fn is_mutable(&self) -> bool {
        true
    }
    fn as_str(&self) -> &str {
        self.staged.as_ref().unwrap_or(&self.draft.body)
    }
    fn insert_text(&mut self, text: &str, at: egui::text::CharIndex) -> usize {
        if self.rejected || !self.draft.fits(self.as_str(), text) {
            self.staged = None;
            self.rejected = true;
            return 0;
        }
        self.staged
            .get_or_insert_with(|| self.draft.body.clone())
            .insert_text(text, at)
    }
    fn delete_char_range(&mut self, range: std::ops::Range<egui::text::CharIndex>) {
        if !self.rejected && !range.is_empty() {
            self.staged
                .get_or_insert_with(|| self.draft.body.clone())
                .delete_char_range(range);
        }
    }
    fn type_id(&self) -> std::any::TypeId {
        std::any::TypeId::of::<DraftInput<'static>>()
    }
}

/// The draft's own line ending and BOM normalisation, so a comparison and the
/// draft use the same line structure: CRLF becomes LF and the BOM is dropped.
fn normalized(text: &str) -> Zeroizing<String> {
    Draft::from_text(text).body
}
/// Display name of a document encoding. The same spelling is used in both
/// languages, so it is never translated.
fn encoding_name(encoding: EditorEncoding) -> &'static str {
    match encoding {
        EditorEncoding::Utf8 => "UTF-8",
        EditorEncoding::Cp1251 => "Windows-1251",
    }
}
fn save_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    save_new_bounded(path, bytes, MAX)
}

/// Only publish a complete new file; never follow or replace a destination.
pub(crate) fn save_new_bounded(path: &Path, bytes: &[u8], limit: usize) -> io::Result<()> {
    use std::path::Component;
    #[cfg(windows)]
    if !matches!(path.components().next(),Some(Component::Prefix(p)) if matches!(p.kind(),std::path::Prefix::Disk(_)))
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    if !path.is_absolute()
        || !crate::forms::has_file_leaf(path)
        || bytes.len() > limit
        || path.components().any(|c| match c {
            Component::ParentDir => true,
            Component::Normal(s) => s.to_string_lossy().contains(':'),
            _ => false,
        })
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    if !crate::state::plain_folder(dir)? {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut f = tempfile::Builder::new()
        .prefix(".ptsr-draft-")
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
    /// A check's conflict ranges refer to the draft as sent, not later edits.
    check_stale: bool,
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
    /// Encoding the draft would be written back as; starts as the encoding the
    /// file was opened with and can be changed in the editor.
    encoding: EditorEncoding,
    /// Encoding the server file had when it was opened, for the transcode hint.
    opened_encoding: EditorEncoding,
    /// The text as opened from the server, for the base column of a conflict.
    opened: Option<Zeroizing<String>>,
    /// Three-version view of the last refused save, cleared by any new check.
    merge: Option<merge_view::MergeView>,
    /// Bounded versions of this draft; `None` until the first version is kept.
    history: Option<history::DraftHistory>,
    /// Lines that differ from the version this draft was opened from.
    marks: marks::EditMarks,
    /// Paint the line-number gutter next to the text; off shows plain text.
    numbers: bool,
    search: search_bar::Search,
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
            check_stale: false,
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
            encoding: EditorEncoding::Utf8,
            opened_encoding: EditorEncoding::Utf8,
            opened: None,
            merge: None,
            history: None,
            marks: marks::EditMarks::default(),
            numbers: true,
            search: search_bar::Search::default(),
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
        if kept.record(&draft.body, reason) {
            self.search.forget_undo();
        }
    }
    fn draft_changed(&mut self) {
        self.check_stale = self.pending && !self.remote_saving;
        self.merge = None;
        self.dirty = true;
        self.discard = false;
    }
    fn current_version_kept(&self) -> bool {
        matches!((&self.draft, &self.history), (Some(draft), Some(kept))
            if kept.current_text() == Some(draft.body.as_str()))
    }
    /// Recompute the edit marks of the draft against the opened version; called
    /// only when the text or the base changed, never on every frame.
    fn refresh_marks(&mut self) {
        let fresh = match (self.opened.as_deref(), self.draft.as_ref()) {
            (Some(base), Some(draft)) => marks::EditMarks::between(base, &draft.body),
            _ => marks::EditMarks::default(),
        };
        self.marks = fresh;
    }
    /// One status line naming the changed lines, bounded to six ranges.
    fn marks_line(&self, l: Language, count: usize) -> String {
        let ranges = self.marks.ranges();
        let mut shown: Vec<String> = ranges
            .iter()
            .take(6)
            .map(|&(a, b)| {
                if a == b {
                    a.to_string()
                } else {
                    format!("{a}–{b}")
                }
            })
            .collect();
        if count > shown.len() {
            shown.push(format!(
                "+{} {}",
                count - shown.len(),
                l.text("ещё", "more")
            ));
        }
        // Ranges are inclusive and disjoint. The suffix counts hidden ranges,
        // but the total includes every marked line, even in those ranges.
        let lines: u64 = ranges.iter().map(|&(a, b)| u64::from(b - a) + 1).sum();
        format!(
            "{} {} · {}",
            l.text("Отмеченные строки:", "Marked lines:"),
            lines,
            shown.join(", ")
        )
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
    /// Encoding the next save writes. Named once here so the command and the UI
    /// cannot disagree about what the file will contain.
    pub fn save_encoding(&self) -> EditorEncoding {
        self.encoding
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
            EditorReply::Opened { text, encoding } if self.draft.is_none() => {
                if !self.picked_mode {
                    self.mode = syntax::detect(&self.path, text.expose());
                }
                self.encoding = encoding;
                self.opened_encoding = encoding;
                self.opened = Some(normalized(text.expose()));
                self.draft = Some(Draft::from_text(text.expose()));
                self.notice.clear();
                self.remember(history::Reason::Opened);
            }
            // A check result is not an acknowledgement of a write in flight.
            EditorReply::Checked { .. } if self.remote_saving => return,
            EditorReply::Checked { .. } if self.check_stale => {
                self.merge = None;
                self.notice = l
                    .text(
                        "Черновик изменён — повторите проверку.",
                        "Draft changed — please re-check.",
                    )
                    .into();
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
                    self.merge = match (conflict, self.opened.as_deref(), self.draft.as_ref()) {
                        (Some(view), Some(base), Some(draft)) if !truncated => {
                            merge_view::MergeView::new(
                                base,
                                &draft.body,
                                &normalized(view.remote.expose()),
                                view.blocks.clone(),
                            )
                        }
                        _ => None,
                    };
                    self.notice = if truncated {
                        l.text(
                            "Конфликт: файл изменён или удалён. Слишком много строк для сравнения, сохраните локальную копию.",
                            "Conflict: source changed or was deleted. Too many lines to compare, save a local copy.",
                        )
                    } else if self.merge.is_some() {
                        l.text(
                            "Конфликт: файл изменён или удалён.",
                            "Conflict: source changed or was deleted.",
                        )
                    } else {
                        l.text(
                            "Конфликт: файл изменён или удалён. Сравнение недоступно. Сохраните локальную копию.",
                            "Conflict: source changed or was deleted. Comparison unavailable. Save a local copy.",
                        )
                    }
                    .into();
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
                // The server file now holds the bytes we wrote, so the encoding
                // the next save starts from is the one this save used.
                self.opened_encoding = self.encoding;
                // The transport advances its comparison snapshot on the same
                // acknowledgement. Keep the normalized base in sync with it.
                self.opened = self.draft.as_ref().map(|draft| draft.body.clone());
                self.merge = None;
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
        self.check_stale = false;
        self.remote_saving = false;
        self.refresh_marks();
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
        } else if !connected && self.pending && self.draft.is_some() {
            // A read-only check no longer owns the draft's editing controls.
            self.pending = false;
            self.check_stale = false;
            self.notice = t(
                "Соединение прервано. Проверка файла не завершена.",
                "Disconnected. File check interrupted.",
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
            let title = format!(
                "{} — {}",
                t("PTSR Editor · Редактор SFTP", "PTSR Editor · SFTP editor"),
                self.path
            );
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
        let window = egui::Window::new(t(
            "PTSR Editor · Редактор SFTP",
            "PTSR Editor · SFTP editor",
        ))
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
        if self.remote_saving || self.writing.is_some() {
            return false;
        }
        let (Some(view), Some(draft)) = (&mut self.merge, &mut self.draft) else {
            return false;
        };
        let merged = Zeroizing::new(view.merged());
        // Each input can fit independently while their combination does not.
        if !draft.fits(&merged, "") {
            view.over_limit = true;
            return false;
        }
        // Keeping our side still requires a save decision, but it doesn't
        // invalidate a comparison of the very same draft or its undo state.
        if draft.body == merged {
            self.merge = None;
            self.dirty = true;
            self.discard = false;
            return true;
        }
        // Undo should return to the local draft, even without a manual bookmark.
        // Record only after validation; an unchanged or refused merge keeps redo.
        if let Some(kept) = &mut self.history {
            kept.record(&draft.body, history::Reason::BeforeMerge);
        }
        draft.body = merged;
        self.search.invalidate();
        self.draft_changed();
        self.remember(history::Reason::MergeApplied);
        self.refresh_marks();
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
            let key = ctx.input_mut(|input| {
                let mut toggle = false;
                input.events.retain(|event| {
                    let hit = matches!(event,
                        egui::Event::Key { key, pressed: true, repeat: false, modifiers, .. }
                            if *modifiers == egui::Modifiers::NONE
                                && (*key == egui::Key::F11 || (full && *key == egui::Key::Escape))
                    );
                    toggle |= hit;
                    !hit
                });
                toggle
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
            ui.checkbox(&mut self.numbers, t("Номера строк", "Line numbers"));
            ui.separator();
            ui.label(t("Кодировка:", "Encoding:"));
            if writing {
                ui.disable();
            }
            for enc in [EditorEncoding::Utf8, EditorEncoding::Cp1251] {
                if ui
                    .selectable_label(self.encoding == enc, encoding_name(enc))
                    .clicked()
                {
                    self.encoding = enc;
                }
            }
        });
        if self.encoding != self.opened_encoding {
            ui.label(format!(
                "{} {} → {}",
                t(
                    "Следующая запись перекодирует файл:",
                    "The next write transcodes the file:"
                ),
                encoding_name(self.opened_encoding),
                encoding_name(self.encoding)
            ));
        }
        let body_id = egui::Id::new(("sftp-document-body", self.pane, self.doc));
        self.search_ui(ui, l, body_id, writing, native);
        ui.small(t(
            "Ctrl+S записывает файл на сервер; локальная копия — отдельной кнопкой.",
            "Ctrl+S writes the file to the server; a local copy has its own button.",
        ));
        ui.small(t("В Windows черновик шифруется для вашей учётной записи в editor-recovery. Восстановление: ptsr --recover-draft <файл.dpapi> <новый файл>. Без защиты запись не начинается.","Before upload, Windows encrypts the draft in editor-recovery for this user. Restore with ptsr --recover-draft <draft.dpapi> <new file>. It is kept on failure."));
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
            ui.label(t(
                "Сравните три версии ниже.",
                "Compare the three versions below.",
            ));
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
                .add_enabled(
                    !writing,
                    egui::Button::new(t(
                        "Применить выбранное к черновику",
                        "Apply the chosen sides to the draft",
                    )),
                )
                .clicked()
            {
                apply_merge = true;
            }
            if view.over_limit {
                ui.colored_label(ui.visuals().error_fg_color, t(
                    "Результат превышает лимит 256 КиБ. Черновик не изменён. Выберите другие блоки.",
                    "The result exceeds the limit of 256 KiB. Draft unchanged. Choose different blocks.",
                ));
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
                    if writing {
                        ui.disable();
                    }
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
                                            history::Reason::BeforeMerge => {
                                                t("до слияния", "before merge")
                                            }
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
        let navigating = undo_history || redo_history || restore_from_history.is_some();
        // Never shift the indexes of rows being restored, or move the draft
        // while a save is awaiting acknowledgement. Compare text only on demand:
        // dirty is relative to the server, not to the current history entry.
        let moved = if writing {
            None
        } else if keep_version {
            self.remember(history::Reason::Manual);
            self.store_notice = if self.current_version_kept() {
                t(
                    "Версия есть в истории черновика.",
                    "Version kept in draft history.",
                )
            } else {
                t(
                    "Версия не помещается в историю.",
                    "Version exceeds the history limit.",
                )
            }
            .into();
            None
        } else if navigating && !self.current_version_kept() {
            self.store_notice = t(
                "Сначала нажмите «Запомнить версию», чтобы не потерять правки.",
                "Click “Keep this version” first to avoid losing your edits.",
            )
            .into();
            None
        } else if undo_history {
            self.history.as_mut().and_then(history::DraftHistory::undo)
        } else if redo_history {
            self.history.as_mut().and_then(history::DraftHistory::redo)
        } else if let Some(index) = restore_from_history {
            self.history.as_mut().and_then(|kept| kept.restore(index))
        } else {
            None
        }
        // Moving the history cursor is not an edit when the text is identical.
        .filter(|text| {
            self.draft
                .as_ref()
                .is_some_and(|d| d.body.as_str() != *text)
        })
        .map(str::to_owned);
        if let Some(text) = moved {
            self.search.invalidate();
            if let Some(draft) = self.draft.as_mut() {
                draft.body = Zeroizing::new(text);
            }
            self.draft_changed();
            self.refresh_marks();
            self.store_notice = t(
                "Текст взят из истории черновика. Файл на сервере не изменён.",
                "Text taken from the draft history. The server file is unchanged.",
            )
            .into();
        }
        if let Some(count) = self.marks.summary() {
            ui.label(egui::RichText::new(self.marks_line(l, count)).small());
        }
        let mut marks_changed = false;
        if let Some(d) = &mut self.draft {
            let enabled = !writing;
            let lab = ui.label(t("Текст файла", "File text")).id;
            use egui::TextBuffer as _;
            let reveal = self.search.selection(&ctx, body_id, &d.body);
            let selected = self.search.hit();
            let mut input = DraftInput {
                draft: d,
                staged: None,
                rejected: false,
            };
            let marks = &self.marks;
            let mark_bg = ui.visuals().selection.bg_fill.gamma_multiply(0.35);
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
                        let mut job = syntax::job(ui, mode, buf.as_str(), wrap);
                        syntax::paint_lines(&mut job, marks, mark_bg);
                        search_bar::paint(&mut job, selected);
                        ui.fonts_mut(|f| f.layout_job(job))
                    };
                    let resp = {
                        let numbers = self.numbers;
                        let total = gutter::line_count(input.as_str());
                        let font = egui::TextStyle::Monospace.resolve(ui.style());
                        let char_w = ui.fonts_mut(|f| f.glyph_width(&font, '0'));
                        let lead = if numbers && char_w.is_finite() && char_w > 0.0 {
                            (char_w * gutter::gutter_chars(total, 0) as f32 + 8.0)
                                .clamp(8.0, 118.0)
                                .round() as i8
                        } else {
                            4
                        };
                        let edit = egui::TextEdit::multiline(&mut input)
                            .id(body_id)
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
                            .margin(egui::Margin {
                                left: lead,
                                right: 4,
                                top: 2,
                                bottom: 2,
                            })
                            .layouter(&mut layouter);
                        let out = ui.add_enabled_ui(enabled, |ui| edit.show(ui)).inner;
                        if let Some(cursor) = reveal {
                            let rect = out
                                .galley
                                .pos_from_cursor(cursor)
                                .translate(out.galley_pos.to_vec2());
                            ui.scroll_to_rect(rect.expand(3.), Some(egui::Align::Center));
                        }
                        if numbers && lead > 4 {
                            gutter::paint(
                                ui,
                                out.galley_pos,
                                &out.galley,
                                // The gutter lives in the margin, outside the text clip.
                                out.response.response.rect.intersect(ui.clip_rect()),
                                total,
                            );
                        }
                        out.response.response.labelled_by(lab)
                    };
                    if enabled {
                        use egui::accesskit::{Action, ActionData};
                        ui.input_mut(|i| {
                            i.consume_accesskit_action_requests(resp.id, |a| {
                                if a.action != Action::SetValue {
                                    return false;
                                }
                                if let Some(ActionData::Value(v)) = &a.data
                                    && v.as_ref() != input.as_str()
                                    && !v
                                        .chars()
                                        .any(|c| c.is_control() && !matches!(c, '\n' | '\t' | '\r'))
                                {
                                    input.replace_with(v);
                                }
                                true
                            })
                        });
                        ui.ctx()
                            .accesskit_node_builder(resp.id, |n| n.add_action(Action::SetValue));
                    }
                });
            let rejected = input.rejected;
            if rejected {
                self.store_notice = t(
                    "Правка отклонена: текст превысит 256 КиБ. Черновик не изменён.",
                    "Edit rejected: text would exceed 256 KiB. Draft unchanged.",
                )
                .into();
            } else if let Some(body) = input.staged {
                d.body = body;
                self.search.invalidate();
                self.draft_changed();
                self.store_notice.clear();
                marks_changed = true;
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
            let clicked = ui
                .add_enabled(
                    ready,
                    egui::Button::new(t("Записать на сервер", "Write to server")),
                )
                .clicked();
            // Consume the shortcut even when the button was clicked this frame.
            let shortcut = ready && ui.input_mut(|i| {
                let before = i.events.len();
                i.events.retain(|event| !matches!(event,
                    egui::Event::Key {key: egui::Key::S, pressed: true, repeat: false, modifiers, ..}
                        if modifiers.matches_exact(egui::Modifiers::COMMAND)
                ));
                i.events.len() != before
            });
            if !rejected && (clicked || shortcut) {
                // A simultaneous minimize must not hide the outcome of this save.
                self.hidden = false;
                self.pending = true;
                self.notice.clear();
                self.remote_saving = true;
                self.discard = false;
                action = Action::Save;
            }
            // A shortcut may have started the remote save in this very frame.
            let local_enabled = enabled && !self.remote_saving && !rejected;
            self.picker.ui(ui, l, Some("draft.txt"), local_enabled);
            let save = ui
                .add_enabled(
                    local_enabled && self.picker.path().is_some(),
                    egui::Button::new(t("Сохранить локальную копию", "Save local copy")),
                )
                .clicked();
            if save
                && local_enabled
                && let Some(d) = &self.draft
            {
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
                        self.discard = false;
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
        if marks_changed {
            self.refresh_marks();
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
                !writing && !self.remote_saving && self.writing.is_none(),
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
mod encoding_tests;
#[cfg(test)]
mod search_tests;
#[cfg(test)]
mod tests;
