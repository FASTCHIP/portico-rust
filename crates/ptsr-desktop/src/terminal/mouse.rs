//! Local gestures; never transmit mouse events or clipboard contents to another pane.
use super::SshInput;
use crate::vt::Terminal;
use eframe::egui::{self, Event, MouseWheelUnit, PointerButton, Pos2, Rect, Response};
use zeroize::Zeroizing;
type Cell = (u16, u16);
const MAX: usize = 1024 * 1024 - 12;
fn line_count(text: &str) -> usize {
    let mut breaks = 0usize;
    let mut after_cr = false;
    for c in text.chars() {
        match c {
            '\r' => {
                breaks += 1;
                after_cr = true;
            }
            '\n' if after_cr => after_cr = false,
            '\n' => {
                breaks += 1;
                after_cr = false;
            }
            _ => after_cr = false,
        }
    }
    breaks + usize::from(!text.is_empty())
}

fn preview(text: &str) -> String {
    let mut chars = text.chars();
    let mut result: String = chars
        .by_ref()
        .take(160)
        .flat_map(char::escape_debug)
        .collect();
    if chars.next().is_some() {
        result.push('…');
    }
    result
}

struct PendingPaste {
    text: Zeroizing<String>,
    lines: usize,
    special: bool,
}

#[derive(Default)]
pub(crate) struct SshMouse {
    reveal: bool,
    delta: i16,
    wheel: f32,
    range: Option<(Cell, Cell)>,
    held: bool,
    down: Cell,
    extend: bool,
    stamp: (u64, usize),
    pending: Option<PendingPaste>,
    notice: Option<&'static str>,
}
impl SshMouse {
    pub fn size(&self, base: u8) -> u8 {
        (i16::from(base) + self.delta).clamp(8, 48) as u8
    }
    pub fn deactivate(&mut self) {
        self.range = None;
        self.held = false;
        self.reveal = false;
        self.pending = None;
        self.notice = None;
        self.wheel = 0.;
    }
    pub fn selected(&self, cell: Cell) -> bool {
        self.range
            .is_some_and(|(a, b)| a.min(b) <= cell && cell <= a.max(b) && (a != b || self.extend))
    }
    fn rotate(&mut self, base: u8, d: f32, unit: MouseWheelUnit) {
        self.wheel += match unit {
            MouseWheelUnit::Point => d / 48.,
            MouseWheelUnit::Line => d,
            MouseWheelUnit::Page => d.signum(),
        };
        let steps = self.wheel.trunc().clamp(-40., 40.);
        self.wheel -= self.wheel.trunc();
        self.delta = (i16::from(self.size(base)) + steps as i16).clamp(8, 48) - i16::from(base);
    }
    fn copy_range(&self, term: &Terminal) -> Option<String> {
        let (a, b) = self.range?;
        let (mut first, last) = (a.min(b), a.max(b));
        let screen = term.screen();
        if screen
            .cell(first.0, first.1)
            .is_some_and(|c| c.is_wide_continuation())
        {
            first.1 = first.1.saturating_sub(1);
        }
        let end = last.1
            + if screen.cell(last.0, last.1).is_some_and(|c| c.is_wide()) {
                2
            } else {
                1
            };
        let s = screen.contents_between(first.0, first.1, last.0, end.min(screen.size().1.get()));
        (!s.is_empty()).then_some(s)
    }
    pub(super) fn awaiting_confirmation(&self) -> bool {
        self.pending.is_some() || self.notice.is_some()
    }
    pub(super) fn paste(
        &mut self,
        text: String,
        bracketed: bool,
        ssh: SshInput<'_>,
        out: &mut Vec<u8>,
    ) {
        let lang = ssh.language;
        let text = Zeroizing::new(text);
        if text.is_empty() {
            return;
        }
        if text.len() > MAX
            || text
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        {
            self.notice = Some(lang.text(
                "Слишком большой текст или управляющие символы.",
                "Text is too large or contains control characters.",
            ));
        } else {
            let special = text.contains(['\n', '\r', '\t']);
            if ssh.confirm_all_pastes || special {
                self.reveal = false;
                self.pending = Some(PendingPaste {
                    lines: line_count(&text),
                    special,
                    text,
                });
            } else {
                encode(&text, bracketed, out);
            }
        }
    }
    #[allow(clippy::too_many_arguments)]
    pub fn handle(
        &mut self,
        r: &Response,
        rect: Rect,
        cell_size: (f32, f32),
        term: &Terminal,
        ssh: SshInput<'_>,
        copy_on_select: bool,
        base: u8,
        out: &mut Vec<u8>,
    ) -> bool {
        let lang = ssh.language;
        let destination = ssh.destination;
        let ctx = &r.ctx;
        let stamp = (term.revision(), term.scroll);
        if self.stamp != stamp {
            self.held = false;
            self.range = None;
            self.stamp = stamp;
        }
        if !ctx.input(|i| i.focused) {
            self.deactivate();
            return false;
        }
        if self.awaiting_confirmation() {
            let mut yes = false;
            let mut cancel = false;
            let modal = egui::Modal::new(r.id.with("ssh-paste-confirm")).show(ctx, |ui| {
                if let Some(n) = self.notice {
                    ui.label(n);
                } else if let Some(paste) = &self.pending {
                    ui.set_max_width(360.0);
                    ui.strong(format!("SSH · {}", preview(destination)));
                    ui.label(format!("{}: {}", lang.text("Строк", "Lines"), paste.lines));
                    ui.checkbox(
                        &mut self.reveal,
                        lang.text("Показать начало текста", "Show preview"),
                    );
                    if self.reveal {
                        egui::ScrollArea::vertical().max_height(72.).show(ui, |ui| {
                            ui.add(
                                egui::Label::new(preview(&paste.text))
                                    .wrap()
                                    .selectable(false),
                            );
                        });
                    }
                    ui.label(if paste.special {
                        lang.text(
                            "В буфере переносы строк или табуляция. Вставить в этот SSH-терминал?",
                            "Clipboard contains line breaks or tabs. Paste into this SSH terminal?",
                        )
                    } else {
                        lang.text(
                            "Вставить текст в этот SSH-терминал?",
                            "Paste text into this SSH terminal?",
                        )
                    });
                }
                ui.horizontal(|ui| {
                    cancel = ui.button(lang.text("Отмена", "Cancel")).clicked();
                    if self.pending.is_some() {
                        yes = ui
                            .button(lang.text("Вставить текст", "Paste text"))
                            .clicked();
                    }
                });
            });
            if yes || cancel || modal.should_close() {
                if yes && let Some(s) = self.pending.take() {
                    encode(&s.text, term.screen().bracketed_paste(), out);
                }
                self.reveal = false;
                self.pending = None;
                self.notice = None;
                r.request_focus();
            }
            return true;
        }
        let hover = r.contains_pointer();
        let (rows, cols) = term.screen().size();
        let point = |pos: Pos2| {
            (
                ((pos.y - rect.min.y) / cell_size.1)
                    .floor()
                    .clamp(0., f32::from(rows.get() - 1)) as u16,
                ((pos.x - rect.min.x) / cell_size.0)
                    .floor()
                    .clamp(0., f32::from(cols.get() - 1)) as u16,
            )
        };
        let mut copied = None;
        let old_size = self.size(base);
        ctx.input(|i| {
            for ev in &i.events {
                match *ev {
                    Event::MouseWheel {
                        unit,
                        delta,
                        modifiers,
                        ..
                    } if hover && modifiers.ctrl && !modifiers.alt && delta.y != 0. => {
                        self.rotate(base, delta.y, unit);
                    }
                    Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed: true,
                        modifiers,
                    } if hover && rect.contains(pos) => {
                        let at = point(pos);
                        let old = self.range.map(|(a, _)| a);
                        let a = if modifiers.shift {
                            old.unwrap_or(at)
                        } else {
                            at
                        };
                        self.range = Some((a, at));
                        self.held = true;
                        self.down = at;
                        self.extend = modifiers.shift;
                    }
                    Event::PointerMoved(pos) if self.held => {
                        if let Some((a, b)) = &mut self.range {
                            *b = point(pos);
                            if *b != self.down {
                                *a = self.down;
                            }
                        }
                    }
                    Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed: false,
                        ..
                    } if self.held => {
                        self.held = false;
                        if let Some((a, b)) = &mut self.range {
                            *b = point(pos);
                            if *b != self.down {
                                *a = self.down;
                            }
                            if copy_on_select && (*a != *b || self.extend) {
                                copied = self.copy_range(term);
                            }
                        }
                    }
                    Event::PointerGone => {
                        self.held = false;
                    }
                    _ => {}
                }
            }
        });
        if self.size(base) != old_size {
            ctx.request_repaint();
        }
        if let Some(s) = copied {
            ctx.copy_text(s);
        }
        if hover && r.clicked_by(PointerButton::Secondary) {
            match read_clipboard() {
                Ok(s) => self.paste(s, term.screen().bracketed_paste(), ssh, out),
                Err(arboard::Error::ContentNotAvailable) => {}
                Err(_) => {
                    self.notice = Some(lang.text(
                        "Не удалось прочитать буфер обмена.",
                        "Could not read the clipboard.",
                    ))
                }
            };
            return true;
        }
        false
    }
}
#[cfg(not(test))]
fn read_clipboard() -> Result<String, arboard::Error> {
    arboard::Clipboard::new().and_then(|mut c| c.get_text())
}
#[cfg(test)]
use tests::read_clipboard;
#[cfg(test)]
mod tests;
fn encode(text: &str, bracketed: bool, out: &mut Vec<u8>) {
    if bracketed {
        out.extend_from_slice(b"\x1b[200~");
    }
    out.extend_from_slice(text.as_bytes());
    if bracketed {
        out.extend_from_slice(b"\x1b[201~");
    }
}
