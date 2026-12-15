//! One search toolbar per editor. No filesystem, clipboard or command access.
use super::{Editor, Language, Zeroizing, egui, find_replace, history};
use egui::text::{CCursor, CCursorRange};
use egui::{Id, Key, Modifiers};

const FIELD_CHARS: usize = 4096;

#[derive(Clone, Copy)]
enum Update {
    One,
    All,
    Undo,
}
#[derive(Clone, Copy)]
enum Feedback {
    Count(usize),
    TooLarge,
    Invalid,
    Undone,
    /// The regular expression uses syntax this engine refuses.
    BadPattern,
    /// The regular expression was stopped by its step budget.
    Expensive,
}

impl Feedback {
    fn is_search_error(&self) -> bool {
        matches!(self, Self::BadPattern | Self::Expensive)
    }
}

pub(super) struct Search {
    query: find_replace::Query,
    replacement: Zeroizing<String>,
    hits: Vec<(usize, usize)>,
    current: usize,
    stale: bool,
    jump: bool,
    feedback: Option<Feedback>,
    undo: bool,
    #[cfg(test)]
    pub(super) buttons: Vec<(&'static str, egui::Rect)>,
}
impl Default for Search {
    fn default() -> Self {
        let mut query = find_replace::Query::new("");
        query.case_sensitive = false;
        Self {
            query,
            replacement: Zeroizing::new(String::new()),
            hits: Vec::new(),
            current: 0,
            stale: false,
            jump: false,
            feedback: None,
            undo: false,
            #[cfg(test)]
            buttons: Vec::new(),
        }
    }
}

fn select(ctx: &egui::Context, id: Id, from: usize, to: usize) {
    let mut state = egui::TextEdit::load_state(ctx, id).unwrap_or_default();
    state.cursor.set_char_range(Some(CCursorRange::two(
        CCursor::new(from),
        CCursor::new(to),
    )));
    state.store(ctx, id);
}
impl Search {
    pub(super) fn forget_undo(&mut self) {
        self.undo = false;
    }
    pub(super) fn invalidate(&mut self) {
        self.stale = true;
        self.jump = false;
        self.undo = false;
        self.feedback = None;
    }
    fn refresh(&mut self, text: &str, from: usize, jump: bool) {
        match self.query.search(text) {
            Ok(hits) => {
                self.hits = hits;
                if self
                    .feedback
                    .as_ref()
                    .is_some_and(Feedback::is_search_error)
                {
                    self.feedback = None;
                }
            }
            Err(super::regex::Error::Budget) => {
                self.hits.clear();
                self.feedback = Some(Feedback::Expensive);
            }
            Err(super::regex::Error::Syntax) => {
                self.hits.clear();
                self.feedback = Some(Feedback::BadPattern);
            }
        }
        self.current = self.hits.partition_point(|&(a, _)| a < from);
        if self.current == self.hits.len() {
            self.current = 0;
        }
        self.jump = jump && !self.hits.is_empty();
        self.stale = false;
    }
    fn move_by(&mut self, back: bool) {
        let count = self.hits.len();
        if count == 0 {
            return;
        }
        self.current = if back {
            (self.current + count - 1) % count
        } else {
            (self.current + 1) % count
        };
        self.jump = true;
        self.feedback = None;
    }
    pub(super) fn hit(&self) -> Option<(usize, usize)> {
        self.hits.get(self.current).copied()
    }
    pub(super) fn selection(&mut self, ctx: &egui::Context, id: Id, text: &str) -> Option<CCursor> {
        if !std::mem::take(&mut self.jump) {
            return None;
        }
        let (start, end) = self.hit()?;
        let from = text.get(..start)?.chars().count();
        let to = from + text.get(start..end)?.chars().count();
        select(ctx, id, from, to);
        Some(CCursor::new(from))
    }
    fn toolbar(
        &mut self,
        ui: &mut egui::Ui,
        l: Language,
        text: &str,
        body: Id,
        editable: bool,
        native: bool,
    ) -> Option<Update> {
        let t = |ru, en| l.text(ru, en);
        let find = body.with("find");
        let replace = body.with("replace");
        // egui clears focus at the start of a plain Escape frame. Only
        // reclaim events for the field that actually owned the previous frame.
        let (focused, last_field) = ui.memory(|m| {
            (
                m.focused(),
                [find, replace]
                    .into_iter()
                    .find(|&id| m.had_focus_last_frame(id)),
            )
        });
        let dismissed = focused.is_none()
            && last_field.is_some()
            && ui.input(|i| {
                i.events.iter().any(|e| {
                    matches!(e, egui::Event::Key { key: Key::Escape, pressed: true, modifiers, .. }
                        if *modifiers == Modifiers::NONE)
                })
            });
        let in_find = focused == Some(find) || (dismissed && last_field == Some(find));
        let in_replace = focused == Some(replace) || (dismissed && last_field == Some(replace));
        let own = native
            || in_find
            || in_replace
            || focused == Some(body)
            || ui.rect_contains_pointer(ui.max_rect());
        let mut back = false;
        let mut forward = false;
        let mut change = None;
        let mut changed = false;
        let mut focus = None;
        if own {
            ui.input_mut(|input| {
                let mut replace_one = false;
                input.events.retain(|event| {
                    let egui::Event::Key {
                        key,
                        pressed: true,
                        modifiers,
                        repeat,
                        ..
                    } = event
                    else {
                        return true;
                    };
                    if matches!(key, Key::F | Key::H) && modifiers.matches_exact(Modifiers::COMMAND)
                    {
                        // Consume repeats without reselecting text. Replace wins a simultaneous pair.
                        if !repeat && (*key == Key::H || focus.is_none()) {
                            focus = Some(if *key == Key::H { replace } else { find });
                        }
                        return false;
                    }
                    // TextEdit maps even Ctrl+Alt+H and Ctrl+Shift+H to Backspace.
                    if *key == Key::H
                        && modifiers.ctrl
                        && (focused == Some(body) || in_find || in_replace)
                    {
                        return false;
                    }
                    let enter = *key == Key::Enter && (in_find || in_replace);
                    if !enter && *key != Key::F3 {
                        return true;
                    }
                    if modifiers.matches_exact(Modifiers::SHIFT) {
                        back = true;
                    } else if modifiers.matches_exact(Modifiers::NONE) {
                        if enter && in_replace {
                            replace_one |= !repeat;
                        } else {
                            forward = true;
                        }
                    } else {
                        // A single-line field would surrender focus on Alt+Enter.
                        return !enter || !modifiers.alt || modifiers.ctrl || modifiers.command;
                    }
                    false
                });
                // Dismissal or a focus shortcut wins in either event order.
                if (in_find || in_replace) && input.consume_key(Modifiers::NONE, Key::Escape) {
                    focus = Some(body);
                }
                if replace_one && focus.is_none() && !back && !forward {
                    change = Some(Update::One);
                }
            });
        }
        if let Some(id) = focus {
            if focused == Some(body)
                && id != body
                && let Some(range) =
                    egui::TextEdit::load_state(ui.ctx(), body).and_then(|s| s.cursor.char_range())
                && !range.is_empty()
            {
                let selected = range.slice_str(text);
                if selected.chars().take(FIELD_CHARS + 1).count() <= FIELD_CHARS
                    && !selected.contains(['\n', '\r'])
                    && !selected.is_empty()
                {
                    self.query.text = selected.to_owned();
                    changed = true;
                }
            }
            ui.memory_mut(|m| m.request_focus(id));
            if id != body {
                let len = if id == find {
                    self.query.text.chars().count()
                } else {
                    self.replacement.chars().count()
                };
                select(ui.ctx(), id, 0, len);
            }
        }
        let w = (ui.available_width() - 311.).clamp(112., 390.);
        #[cfg(test)]
        self.buttons.clear();
        ui.horizontal_wrapped(|ui| {
            let lab = ui.label(t("Поиск", "Find")).id;
            let field = ui.add(
                egui::TextEdit::singleline(&mut self.query.text)
                    .id(find)
                    .hint_text(t("Найти…  Ctrl+F", "Find…  Ctrl+F"))
                    .char_limit(FIELD_CHARS)
                    .desired_width(w),
            );
            changed |= field.changed();
            let field = field.labelled_by(lab);
            if focus == Some(find) {
                field.scroll_to_me(None);
            }
            let prev = ui
                .button("↑")
                .on_hover_text(t("Назад · Shift+F3", "Previous · Shift+F3"));
            let next = ui
                .button("↓")
                .on_hover_text(t("Далее · F3 или Enter", "Next · F3 or Enter"));
            let (prev, next) = (prev.clicked(), next.clicked());
            if prev || next {
                // Don't apply a pending Enter to the newly selected match.
                change = None;
                (back, forward) = (prev, next);
            }
            changed |= ui
                .toggle_value(&mut self.query.case_sensitive, "Aa")
                .on_hover_text(t("Учитывать регистр", "Match case"))
                .changed();
            changed |= ui
                .toggle_value(&mut self.query.whole_word, t("Слово", "Word"))
                .on_hover_text(t("Только целые слова", "Whole words only"))
                .changed();
            let regex_toggle = ui
                .toggle_value(&mut self.query.regex, ".*")
                .on_hover_text(t(
                    "Регулярное выражение: . [a-z] [^…] \\d \\w \\s * + ? ^ $",
                    "Regular expression: . [a-z] [^…] \\d \\w \\s * + ? ^ $",
                ));
            #[cfg(test)]
            self.buttons.push(("regex", regex_toggle.rect));
            changed |= regex_toggle.changed();
            if ui
                .small_button("×")
                .on_hover_text(t("Очистить поиск", "Clear search"))
                .clicked()
            {
                self.query.text.clear();
                changed = true;
            }
            if changed {
                self.feedback = None;
                self.refresh(text, 0, true);
            } else if self.stale {
                self.refresh(text, self.hit().map_or(0, |h| h.0), false);
            }
            if back != forward {
                self.move_by(back);
            }
            if !self.query.text.is_empty()
                && !self
                    .feedback
                    .as_ref()
                    .is_some_and(Feedback::is_search_error)
            {
                if self.hits.is_empty() {
                    ui.small(t("Не найдено", "No matches"));
                } else {
                    ui.monospace(format!("{}/{}", self.current + 1, self.hits.len()));
                }
            }
        });
        let ready = editable && self.hit().is_some();
        ui.horizontal_wrapped(|ui| {
            let lab = ui.label(t("Замена", "Replace")).id;
            let field = ui.add(
                egui::TextEdit::singleline(&mut *self.replacement)
                    .id(replace)
                    .hint_text(t("Заменить на…  Ctrl+H", "Replace with…  Ctrl+H"))
                    .char_limit(FIELD_CHARS)
                    .desired_width(w),
            );
            let field = field.labelled_by(lab);
            if field.changed() {
                self.feedback = self.feedback.filter(Feedback::is_search_error);
            }
            if focus == Some(replace) {
                field.scroll_to_me(None);
            }
            let one = ui.add_enabled(ready, egui::Button::new(t("Заменить", "Replace")));
            let all = ui.add_enabled(ready, egui::Button::new(t("Заменить всё", "Replace all")));
            #[cfg(test)]
            self.buttons.extend([("one", one.rect), ("all", all.rect)]);
            if one.clicked() {
                change = Some(Update::One);
            }
            if all.clicked() {
                change = Some(Update::All);
            }
            if editable && self.undo {
                let undo = ui.button(t("Отменить замену", "Undo replace"));
                #[cfg(test)]
                self.buttons.push(("undo", undo.rect));
                if undo.clicked() {
                    change = Some(Update::Undo);
                }
            }
        });
        change.filter(|what| editable && (ready || matches!(what, Update::Undo)))
    }
}

impl Editor {
    pub(super) fn search_ui(
        &mut self,
        ui: &mut egui::Ui,
        l: Language,
        id: Id,
        writing: bool,
        native: bool,
    ) {
        let Some(draft) = self.draft.as_ref() else {
            return;
        };
        ui.separator();
        let editable = !writing && !self.pending;
        if let Some(action) = self
            .search
            .toolbar(ui, l, &draft.body, id, editable, native)
        {
            self.update_matches(action);
            ui.ctx().request_repaint();
        }
        if let Some(message) = self.search.feedback {
            ui.small(match message {
                Feedback::Count(n) => format!(
                    "{}: {n} · {}",
                    l.text("Заменено", "Replaced"),
                    l.text("только в черновике", "draft only")
                ),
                Feedback::TooLarge => l
                    .text(
                        "Превышен лимит 256 КиБ. Текст не изменён.",
                        "Exceeds 256 KiB. No changes made.",
                    )
                    .to_string(),
                Feedback::Invalid => l
                    .text(
                        "Недопустимый символ в замене.",
                        "Invalid character in replacement.",
                    )
                    .to_string(),
                Feedback::Undone => l
                    .text("Замена отменена.", "Replacement undone.")
                    .to_string(),
                Feedback::BadPattern => l
                    .text(
                        "Шаблон не поддерживается. Разрешены . [ ] ^ $ * + ? \\d \\w \\s.",
                        "Unsupported pattern. Allowed: . [ ] ^ $ * + ? \\d \\w \\s.",
                    )
                    .to_string(),
                Feedback::Expensive => l
                    .text(
                        "Шаблон слишком сложный: поиск остановлен по лимиту.",
                        "Pattern too expensive: search stopped at its limit.",
                    )
                    .to_string(),
            });
        }
    }
    fn update_matches(&mut self, what: Update) {
        if self.pending || self.remote_saving || self.writing.is_some() {
            return;
        }
        let Some(d) = self.draft.as_ref() else {
            return;
        };
        let (text, from, feedback) = if matches!(what, Update::Undo) {
            if !self.search.undo {
                return;
            }
            let Some(kept) = self.history.as_mut() else {
                return;
            };
            // For a large edit the pre-edit text is the current (and possibly
            // only) snapshot. Never step past it to an unrelated version.
            let prev = if kept.current_text() == Some(d.body.as_str()) {
                kept.undo()
            } else {
                kept.current_text()
            };
            let Some(prev) = prev else { return };
            (Zeroizing::new(prev.to_owned()), 0, Feedback::Undone)
        } else {
            if self.search.stale {
                self.search.refresh(&d.body, 0, false);
            }
            let Some((at, _)) = self.search.hit() else {
                return;
            };
            let hits = if matches!(what, Update::All) {
                &self.search.hits[..]
            } else {
                &self.search.hits[self.search.current..=self.search.current]
            };
            let replacement = self.search.replacement.as_str();
            if replacement.chars().any(|c| c.is_control() && c != '\t') {
                self.search.feedback = Some(Feedback::Invalid);
                return;
            }
            let Some(value) = find_replace::replaced(&d.body, hits, replacement, d.bom, d.crlf)
            else {
                self.search.feedback = Some(Feedback::TooLarge);
                return;
            };
            if value == *d.body {
                // Replace All, чья замена совпадает с найденным текстом, ничего
                // не меняет: двигать текущее совпадение нельзя, иначе подсветка
                // «прыгает» при нуле замен. Для одной замены прежний сдвиг к
                // следующему совпадению остаётся.
                if !matches!(what, Update::All) {
                    self.search.move_by(false);
                }
                self.search.feedback = Some(Feedback::Count(0));
                return;
            }
            let start = if matches!(what, Update::All) {
                0
            } else {
                at + replacement.len()
            };
            // Matches may already have the requested spelling, e.g. when
            // normalising case. Only report slices that actually changed.
            let changed = hits
                .iter()
                .filter(|&&(a, b)| &d.body[a..b] != replacement)
                .count();
            (Zeroizing::new(value), start, Feedback::Count(changed))
        };
        // When the pair cannot fit, keep the old draft, not a duplicate of
        // the new text already in the editor. A subsequent Keep may evict it.
        let replacing = !matches!(what, Update::Undo);
        let keep_both = d.body.len().saturating_add(text.len()) <= super::MAX;
        if replacing {
            self.remember(history::Reason::Manual);
        }
        let can_undo = replacing && self.current_version_kept();
        let Some(d) = self.draft.as_mut() else {
            return;
        };
        d.body = text;
        // A failed search in the updated draft takes priority over the count.
        self.search.feedback = Some(feedback);
        self.search.refresh(&d.body, from, true);
        if replacing && (keep_both || !can_undo) {
            self.remember(history::Reason::Manual);
        }
        self.draft_changed();
        self.store_notice.clear();
        self.refresh_marks();
        self.search.undo = can_undo;
    }
}

/// The selected hit stays visible while focus is in the search or replacement
/// field. Split only intersecting syntax spans; never reformat the source.
pub(super) fn paint(job: &mut egui::text::LayoutJob, hit: Option<(usize, usize)>) {
    use egui::text::{ByteIndex, LayoutSection};
    let Some((start, end)) = hit else {
        return;
    };
    if start >= end || job.text.get(start..end).is_none() {
        return;
    }
    let mut output = Vec::with_capacity(job.sections.len() + 2);
    for section in job.sections.drain(..) {
        let (a, b) = (section.byte_range.start.0, section.byte_range.end.0);
        if a >= end || b <= start {
            output.push(section);
            continue;
        }
        for (lo, hi, active) in [
            (a, start.min(b), false),
            (a.max(start), b.min(end), true),
            (a.max(end), b, false),
        ] {
            if lo >= hi {
                continue;
            }
            let mut format = section.format.clone();
            if active {
                format.background = egui::Color32::from_rgb(255, 199, 71);
                format.color = egui::Color32::from_rgb(24, 22, 18);
            }
            output.push(LayoutSection {
                leading_space: if lo == a { section.leading_space } else { 0. },
                byte_range: ByteIndex(lo)..ByteIndex(hi),
                format,
            });
        }
    }
    job.sections = output;
}
