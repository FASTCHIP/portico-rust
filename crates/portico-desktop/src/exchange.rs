//! Explicit metadata-only file interchange; a preview is a frozen receipt, never a connection.
use crate::picker::Selection;
use eframe::egui::{self, Button, ComboBox, Id, RichText, ScrollArea};
use portico_model::{
    Language, Protocol,
    interchange::{Destination, Operation, ResultEvent, Row, Source},
};
use std::path::PathBuf;
#[derive(Copy, Clone, PartialEq, Eq)]
pub(crate) enum Direction {
    Import,
    Export,
}
struct Choices {
    request: u64,
    rows: Vec<Row>,
    selected: Vec<bool>,
    folders: usize,
    include_folders: bool,
    skipped: usize,
}
enum Phase {
    ChooseFile,
    Loading(u64),
    Review(Choices),
    Writing(u64),
    Added(usize),
    Exported,
}
struct Form {
    direction: Direction,
    file: Selection,
    source: Source,
    destination: Destination,
    phase: Phase,
    error: Option<String>,
}
enum Action {
    None,
    Start(PathBuf),
    Apply,
    Close,
}
#[derive(Default)]
pub(crate) struct Exchange {
    seq: u64,
    form: Option<Form>,
}
impl Exchange {
    pub fn opened(&self) -> bool {
        self.form.is_some()
    }
    pub fn open(&mut self, dir: Direction) {
        if self.form.is_none() {
            self.form = Some(Form {
                direction: dir,
                file: Selection::default(),
                source: Source::default(),
                destination: Destination::default(),
                phase: Phase::ChooseFile,
                error: None,
            });
        }
    }
    pub fn disconnected(&mut self) {
        self.form = None;
    }
    pub fn receive(&mut self, reply: ResultEvent) {
        let Some(f) = &mut self.form else {
            return;
        };
        let id = reply.request();
        match (&f.phase, f.direction, reply) {
            (
                Phase::Loading(n),
                Direction::Import,
                ResultEvent::Preview {
                    rows,
                    folders,
                    skipped,
                    ..
                },
            ) if *n == id => {
                f.phase = Phase::Review(Choices {
                    request: id,
                    selected: vec![false; rows.len()],
                    rows,
                    folders,
                    skipped,
                    include_folders: false,
                });
                f.error = None;
            }
            (Phase::Writing(n), Direction::Import, ResultEvent::Applied { added, .. })
                if *n == id =>
            {
                f.phase = Phase::Added(added)
            }
            (Phase::Writing(n), Direction::Export, ResultEvent::Exported { .. }) if *n == id => {
                f.phase = Phase::Exported
            }
            (Phase::Loading(n) | Phase::Writing(n), _, ResultEvent::Rejected { message, .. })
                if *n == id =>
            {
                f.phase = Phase::ChooseFile;
                f.error = Some(message);
            }
            _ => (), // A cancelled, duplicated or superseded response is never presented in a different sheet.
        }
    }
    fn action(&mut self, a: Action) -> Option<Operation> {
        let f = self.form.as_mut()?;
        match a {
            Action::Start(path) if matches!(f.phase, Phase::ChooseFile) => {
                let next = self.seq.checked_add(1)?;
                self.seq = next;
                f.error = None;
                match f.direction {
                    Direction::Import => {
                        f.phase = Phase::Loading(next);
                        Some(Operation::Preview {
                            request: next,
                            path,
                            format: f.source,
                        })
                    }
                    Direction::Export => {
                        f.phase = Phase::Writing(next);
                        Some(Operation::Export {
                            request: next,
                            path,
                            format: f.destination,
                        })
                    }
                }
            }
            Action::Apply => {
                let Phase::Review(c) = &f.phase else {
                    return None;
                };
                let selected: Vec<_> = c
                    .selected
                    .iter()
                    .enumerate()
                    .filter_map(|(i, b)| b.then_some(i))
                    .collect();
                if selected.is_empty() && !(c.folders > 0 && c.include_folders) {
                    return None;
                }
                let op = Operation::Apply {
                    request: c.request,
                    selected,
                    include_folders: c.include_folders,
                };
                f.phase = Phase::Writing(c.request);
                Some(op)
            }
            Action::Close if !matches!(f.phase, Phase::Writing(_)) => {
                let cancel = match &f.phase {
                    Phase::Loading(n) => Some(*n),
                    Phase::Review(c) => Some(c.request),
                    _ => None,
                };
                self.form = None;
                cancel.map(|request| Operation::Cancel { request })
            }
            _ => None,
        }
    }
    pub fn ui(&mut self, ctx: &egui::Context, lang: Language) -> Option<Operation> {
        let form = self.form.as_mut()?;
        let width = (ctx.content_rect().width() - 48.0).clamp(280.0, 640.0);
        let result = egui::Modal::new(Id::new("portico-interchange")).show(ctx, |ui| {
            ui.set_min_width(width.min(460.0));
            ui.set_max_width(width);
            form.draw(ui, lang)
        });
        let action = if result.should_close() {
            Action::Close
        } else {
            result.inner
        };
        self.action(action)
    }
}

impl Form {
    fn draw(&mut self, ui: &mut egui::Ui, lang: Language) -> Action {
        let t = |a, b| lang.text(a, b);
        ui.heading(match self.direction {
            Direction::Import => t("Импорт подключений", "Import sessions"),
            Direction::Export => t("Экспорт подключений", "Export sessions"),
        });
        ui.label(t(
            "Только метаданные. Пароли, ключи и отпечатки доверенных серверов не переносятся.",
            "Metadata only. Passwords, keys and trusted host fingerprints are not transferred.",
        ));
        ui.separator();
        let mut action = Action::None;
        match &mut self.phase {
            Phase::ChooseFile => action = self.choose_file(ui, lang),
            Phase::Loading(_) => {
                ui.spinner();
                ui.label(t("Чтение выбранного файла…", "Reading the selected file…"));
            }
            Phase::Review(choices) => action = choices.draw(ui, lang),
            Phase::Writing(_) => {
                ui.spinner();
                ui.label(t("Сохранение…", "Saving…"));
            }
            Phase::Added(n) => {
                ui.strong(format!("{}: {n}", t("Добавлено", "Added")));
            }
            Phase::Exported => {
                ui.strong(t("Метаданные экспортированы", "Metadata exported"));
            }
        }
        if !matches!(self.phase, Phase::Writing(_)) {
            let finished = matches!(self.phase, Phase::Added(_) | Phase::Exported);
            let label = if finished {
                t("Готово", "Done")
            } else {
                t("Отмена", "Cancel")
            };
            if ui.button(label).clicked() {
                return Action::Close;
            }
        }
        action
    }

    fn choose_file(&mut self, ui: &mut egui::Ui, lang: Language) -> Action {
        let t = |a, b| lang.text(a, b);
        let importing = self.direction == Direction::Import;
        if let Some(message) = &self.error {
            ui.strong(if importing {
                t("Ошибка импорта", "Import failed")
            } else {
                t("Ошибка экспорта", "Export failed")
            });
            crate::forms::warning(ui, message);
        }
        ui.horizontal(|ui| {
            ui.label(t("Формат файла", "File format"));
            match self.direction {
                Direction::Import => select_format(
                    ui,
                    "import-format",
                    &mut self.source,
                    &[
                        (Source::NativeJson, "Portico Rust JSON"),
                        (
                            Source::PorticoJson,
                            t("Portico JSON (совместимость)", "Portico JSON (legacy)"),
                        ),
                        (Source::MobaBookmarks, "MobaXterm Bookmarks (.ini)"),
                        (Source::PuttyReg, "PuTTY (.reg)"),
                    ],
                ),
                Direction::Export => select_format(
                    ui,
                    "export-format",
                    &mut self.destination,
                    &[
                        (Destination::NativeJson, "Portico Rust JSON"),
                        (
                            Destination::PorticoJson,
                            t("Portico JSON (совместимость)", "Portico JSON (legacy)"),
                        ),
                    ],
                ),
            }
        });
        if !importing && self.destination == Destination::PorticoJson {
            ui.label(t("Формат совместимости не переносит значки, разрешение, глубину цвета, эффекты и строгую проверку имени RDP. Для переноса в Portico Rust выберите Portico Rust JSON.","Legacy format omits icons, resolution, color depth, effects and strict RDP name checking. Use Portico Rust JSON to retain these settings."));
        }
        let label = if importing {
            ui.small(t(
                "Будет прочитан только выбранный файл. Соединения открываться не будут.",
                "Only the chosen file is read. No connections will be opened.",
            ));
            t("Предпросмотр файла", "Preview file")
        } else {
            ui.small(t(
                "Выберите новое имя файла. Существующий экспорт не будет перезаписан.",
                "Choose a new file name. An existing export will not be overwritten.",
            ));
            t("Сохранить в новый файл", "Save new file")
        };
        self.file.ui(
            ui,
            lang,
            (!importing).then_some("Portico-sessions.json"),
            true,
        );
        let path = self.file.path();
        if ui.add_enabled(path.is_some(), Button::new(label)).clicked()
            && let Some(path) = path
        {
            return Action::Start(path);
        }
        Action::None
    }
}

fn select_format<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    id: &str,
    selected: &mut T,
    choices: &[(T, &str)],
) {
    let title = choices
        .iter()
        .find(|(v, _)| v == selected)
        .map(|p| p.1)
        .unwrap_or("—");
    ComboBox::from_id_salt(id)
        .selected_text(title)
        .show_ui(ui, |ui| {
            for &(value, label) in choices {
                ui.selectable_value(selected, value, label);
            }
        });
}

impl Choices {
    fn draw(&mut self, ui: &mut egui::Ui, lang: Language) -> Action {
        let t = |a, b| lang.text(a, b);
        ui.label(format!(
            "{}: {} · {}: {}",
            t("Подключения", "Sessions"),
            self.rows.len(),
            t("Пропущено", "Skipped"),
            self.skipped
        ));
        ui.horizontal(|ui| {
            if ui.button(t("Выбрать все", "Select all")).clicked() {
                self.selected.fill(true);
            }
            if ui.button(t("Снять выбор", "Clear selection")).clicked() {
                self.selected.fill(false);
            }
        });
        let row_height = ui.spacing().interact_size.y.max(24.0);
        ScrollArea::vertical().max_height(240.0).show_rows(
            ui,
            row_height,
            self.rows.len(),
            |ui, range| {
                for i in range {
                    let r = &self.rows[i];
                    let proto = match r.protocol {
                        Protocol::Ssh => "SSH",
                        Protocol::Telnet => "Telnet",
                        Protocol::Rdp => "RDP",
                    };
                    ui.push_id((self.request, i), |ui| {
                        let detail = format!(
                            "{proto}   {}@{}:{}   {}",
                            r.username, r.host, r.port, r.folder
                        );
                        ui.horizontal(|ui| {
                            ui.checkbox(&mut self.selected[i], &r.name);
                            ui.add(egui::Label::new(RichText::new(&detail).weak()).truncate())
                                .on_hover_text(&detail);
                        });
                    });
                }
            },
        );
        if self.folders > 0 {
            ui.checkbox(
                &mut self.include_folders,
                format!(
                    "{} ({})",
                    t(
                        "Также импортировать список папок",
                        "Also import the folder list"
                    ),
                    self.folders
                ),
            );
        }
        let can_apply = self.selected.contains(&true) || (self.include_folders && self.folders > 0);
        if ui
            .add_enabled(
                can_apply,
                Button::new(t("Импортировать выбранные", "Import selected")),
            )
            .clicked()
        {
            Action::Apply
        } else {
            Action::None
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn row(n: &str) -> Row {
        Row {
            name: n.into(),
            folder: "Папка".into(),
            protocol: Protocol::Ssh,
            host: "127.0.0.1".into(),
            port: 22,
            username: "qa".into(),
        }
    }
    #[test]
    fn cancelled_preview_never_selects_or_applies_in_another_sheet() {
        let mut x = Exchange::default();
        x.open(Direction::Import);
        let Some(Operation::Preview { request: first, .. }) = x.action(Action::Start("one".into()))
        else {
            panic!()
        };
        assert!(
            matches!(x.action(Action::Close),Some(Operation::Cancel{request}) if request==first)
        );
        x.open(Direction::Import);
        let Some(Operation::Preview { request, .. }) = x.action(Action::Start("two".into())) else {
            panic!()
        };
        x.receive(ResultEvent::Preview {
            request: first,
            rows: vec![row("stale")],
            folders: 1,
            skipped: 0,
        });
        assert!(matches!(x.form.as_ref().unwrap().phase, Phase::Loading(_)));
        x.receive(ResultEvent::Preview {
            request,
            rows: vec![row("Keep"), row("Discard")],
            folders: 2,
            skipped: 1,
        });
        assert!(x.action(Action::Apply).is_none());
        let Phase::Review(c) = &mut x.form.as_mut().unwrap().phase else {
            panic!()
        };
        c.selected[0] = true;
        assert!(
            matches!(x.action(Action::Apply),Some(Operation::Apply{request:r,selected,include_folders:false}) if r==request && selected==[0])
        );
        assert!(x.action(Action::Apply).is_none());
        x.receive(ResultEvent::Exported { request });
        assert!(matches!(x.form.as_ref().unwrap().phase, Phase::Writing(_)));
        x.receive(ResultEvent::Applied { request, added: 1 });
        assert!(matches!(x.form.as_ref().unwrap().phase, Phase::Added(1)));
    }
    #[test]
    fn failed_export_is_retryable_and_late_success_does_not_replace_error() {
        let mut x = Exchange::default();
        x.open(Direction::Export);
        let Some(Operation::Export {
            request,
            format: Destination::NativeJson,
            ..
        }) = x.action(Action::Start("target".into()))
        else {
            panic!()
        };
        x.receive(ResultEvent::Rejected {
            request,
            message: "exists".into(),
        });
        x.receive(ResultEvent::Exported { request });
        let f = x.form.as_ref().unwrap();
        assert!(matches!(f.phase, Phase::ChooseFile));
        assert_eq!(f.error.as_deref(), Some("exists"));
        let Some(Operation::Export { request: r, .. }) = x.action(Action::Start("fresh".into()))
        else {
            panic!()
        };
        assert!(r > request);
    }
}
