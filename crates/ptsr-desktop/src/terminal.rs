pub(crate) mod mouse;
use crate::vt::Terminal;
use eframe::egui::{self, Align2, Color32, Event, FontId, Key, Pos2, Rect, Sense, Stroke, Vec2};
use ptsr_model::palette::Palette;
use ptsr_terminal::style::{Appearance, CursorBlink, CursorShape};

#[derive(Clone, Copy)]
pub(crate) struct SshInput<'a> {
    pub language: ptsr_model::Language,
    pub destination: &'a str,
    pub confirm_all_pastes: bool,
}

pub(crate) struct TerminalAction {
    pub geometry: (u16, u16),
    pub input: Vec<u8>,
    pub clicked: bool,
}

impl Terminal {
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        palette: Palette,
        appearance: Appearance,
        ssh: Option<SshInput<'_>>,
        interactive: bool,
        focus_on_open: bool,
    ) -> TerminalAction {
        let size = self.mouse.size(appearance.font_size);
        let font = FontId::monospace(f32::from(size));
        let (w, h) = ui.fonts_mut(|f| {
            (
                f.glyph_width(&font, 'M').max(1.0),
                f.row_height(&font).max(1.0),
            )
        });
        let width = ui.available_width().max(1.0);
        let height = ui.available_height().max(1.0);
        let (rect, response) = ui.allocate_exact_size(
            Vec2::new(width, height),
            if ssh.is_some() {
                Sense::click_and_drag()
            } else {
                Sense::click()
            },
        );
        if interactive && (response.clicked() || response.secondary_clicked() || focus_on_open) {
            response.request_focus();
        }
        if interactive && response.has_focus() {
            ui.memory_mut(|mem| {
                mem.set_focus_lock_filter(
                    response.id,
                    egui::EventFilter {
                        tab: true,
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        escape: true,
                    },
                )
            });
        }
        // The surrounding panel uses the application theme, not this session's.
        ui.painter()
            .rect_filled(rect, 0.0, crate::rgb(palette.panel));
        let rect = rect.shrink(4.0);
        let cols = ((rect.width() / w) as u16).clamp(2, 500);
        let rows = ((rect.height() / h) as u16).clamp(2, 300);
        let mut input = Vec::new();
        self.resize(cols, rows);
        if response.hovered() {
            let wheel = ui.input(|i| {
                i.events
                    .iter()
                    .filter_map(|event| {
                        if let Event::MouseWheel {
                            unit,
                            delta,
                            modifiers,
                            ..
                        } = event
                        {
                            if modifiers.ctrl || modifiers.command || modifiers.shift {
                                return None;
                            }
                            Some(
                                delta.y
                                    * match unit {
                                        egui::MouseWheelUnit::Point => 1.0,
                                        egui::MouseWheelUnit::Line => h * 3.0,
                                        egui::MouseWheelUnit::Page => h * f32::from(rows),
                                    },
                            )
                        } else {
                            None
                        }
                    })
                    .sum::<f32>()
            });
            if wheel != 0.0 {
                let lines = (wheel.abs() / h).ceil() as usize;
                self.scroll = if wheel > 0.0 {
                    self.scroll.saturating_add(lines)
                } else {
                    self.scroll.saturating_sub(lines)
                };
            }
        }
        self.apply_scroll();
        let mut mouse = std::mem::take(&mut self.mouse);
        let using_dialog = if let Some(ssh) = ssh.filter(|_| interactive) {
            mouse.handle(
                &response,
                rect,
                (w, h),
                self,
                ssh,
                appearance.copy_on_select,
                appearance.font_size,
                &mut input,
            )
        } else {
            mouse.deactivate();
            false
        };
        self.mouse = mouse;
        if interactive && response.has_focus() && !using_dialog {
            let mode = self.screen().application_cursor();
            let bracketed = self.screen().bracketed_paste();
            ui.input(|i| {
                for event in &i.events {
                    if let Event::Paste(text) = event
                        && let Some(ssh) = ssh
                    {
                        self.mouse.paste(text.clone(), bracketed, ssh, &mut input);
                        if self.mouse.awaiting_confirmation() {
                            break;
                        }
                    } else if let Event::Paste(text) = event
                        && bracketed
                    {
                        input.extend_from_slice(b"\x1b[200~");
                        input.extend_from_slice(text.as_bytes());
                        input.extend_from_slice(b"\x1b[201~");
                    } else {
                        append_input(&mut input, event, mode);
                    }
                }
            });
            if !input.is_empty() {
                self.scroll = 0;
            }
        }
        self.apply_scroll();
        let screen = self.screen();
        let origin = screen.scrollback_len().saturating_sub(screen.scrollback());
        let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
        for row in 0..rows {
            for col in 0..cols {
                let Some(cell) = screen.cell(row, col) else {
                    continue;
                };
                if cell.is_wide_continuation() {
                    continue;
                }
                let pos = rect.min + Vec2::new(f32::from(col) * w, f32::from(row) * h);
                let mut fg = ansi(cell.fgcolor(), palette.text);
                let mut bg = ansi(cell.bgcolor(), palette.panel);
                if cell.inverse() {
                    std::mem::swap(&mut fg, &mut bg);
                }
                if let Some(active) = self
                    .find
                    .as_ref()
                    .and_then(|f| f.paint_hit(crate::find::Pos(origin + usize::from(row), col)))
                {
                    bg = if active {
                        Color32::from_rgb(255, 170, 60)
                    } else {
                        Color32::from_rgb(150, 205, 255)
                    };
                    fg = Color32::BLACK;
                }
                if ssh.is_some() && self.mouse.selected((row, col)) {
                    bg = Color32::from_rgb(90, 160, 230);
                    fg = Color32::BLACK;
                }
                let span = if cell.is_wide() { 2.0 * w } else { w };
                if bg != crate::rgb(palette.panel) {
                    painter.rect_filled(Rect::from_min_size(pos, Vec2::new(span, h)), 0.0, bg);
                }
                if cell.has_contents() {
                    painter.text(pos, Align2::LEFT_TOP, cell.contents(), font.clone(), fg);
                }
                if cell.underline() {
                    painter.hline(pos.x..=pos.x + span, pos.y + h - 1.0, Stroke::new(1.0, fg));
                }
            }
        }
        if interactive
            && !screen.hide_cursor()
            && self.scroll == 0
            && blink_visible(appearance.blink, ui.input(|i| i.time))
        {
            let (row, col) = screen.cursor_position();
            let pos = rect.min + Vec2::new(f32::from(col) * w, f32::from(row) * h);
            let (area, filled) = cursor_geometry(appearance.cursor, pos, w, h);
            let colour = crate::rgb(palette.text);
            if filled {
                // A block must not hide the glyph under it, so it is drawn as a
                // light wash; beam and underline are solid strokes.
                painter.rect_filled(
                    area,
                    0.0,
                    Color32::from_rgba_unmultiplied(colour.r(), colour.g(), colour.b(), 90),
                );
            } else {
                painter.rect_filled(area, 0.0, colour);
            }
            if appearance.blink == CursorBlink::On {
                // A blink has to be redrawn even when nothing else changes.
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(100));
            }
        }
        TerminalAction {
            clicked: response.clicked() || response.clicked_by(egui::PointerButton::Secondary),
            geometry: (cols, rows),
            input,
        }
    }
}

/// Where the cursor is painted for a shape, and whether it is a translucent
/// block rather than a solid stroke. Zero-based cell coordinates; the caller
/// adds the cell origin.
fn cursor_geometry(shape: CursorShape, pos: Pos2, w: f32, h: f32) -> (Rect, bool) {
    let w = w.max(1.0);
    let h = h.max(1.0);
    match shape {
        CursorShape::Block => (Rect::from_min_size(pos, Vec2::new(w, h)), true),
        CursorShape::Beam => (Rect::from_min_size(pos, Vec2::new(2.0f32.min(w), h)), false),
        CursorShape::Underline => (
            Rect::from_min_size(Pos2::new(pos.x, pos.y + h - 2.0), Vec2::new(w, 2.0)),
            false,
        ),
    }
}

/// Blink phase: off is always visible, on is visible for the first half of
/// every second, so the phase is deterministic and testable without a clock.
fn blink_visible(blink: CursorBlink, time_s: f64) -> bool {
    match blink {
        CursorBlink::Off => true,
        CursorBlink::On => (time_s * 2.0).rem_euclid(2.0) < 1.0,
    }
}

fn append_input(buf: &mut Vec<u8>, event: &Event, app_cursor: bool) {
    match event {
        Event::Text(text) | Event::Paste(text) => buf.extend_from_slice(text.as_bytes()),
        Event::Key {
            key,
            pressed: true,
            modifiers,
            ..
        } => {
            let ctrl = modifiers.ctrl && !modifiers.alt;
            let table = [
                Key::A,
                Key::B,
                Key::C,
                Key::D,
                Key::E,
                Key::F,
                Key::G,
                Key::H,
                Key::I,
                Key::J,
                Key::K,
                Key::L,
                Key::M,
                Key::N,
                Key::O,
                Key::P,
                Key::Q,
                Key::R,
                Key::S,
                Key::T,
                Key::U,
                Key::V,
                Key::W,
                Key::X,
                Key::Y,
                Key::Z,
            ];
            if ctrl && let Some(n) = table.iter().position(|k| k == key) {
                if !(modifiers.shift && matches!(key, Key::T | Key::V | Key::F)) {
                    buf.push((n + 1) as u8);
                }
                return;
            }
            let seq: &[u8] = match key {
                Key::Enter => b"\r",
                Key::Tab if modifiers.shift => b"\x1b[Z",
                Key::Tab => b"\t",
                Key::Backspace => b"\x7f",
                Key::Escape => b"\x1b",
                Key::ArrowUp => {
                    if app_cursor {
                        b"\x1bOA"
                    } else {
                        b"\x1b[A"
                    }
                }
                Key::ArrowDown => {
                    if app_cursor {
                        b"\x1bOB"
                    } else {
                        b"\x1b[B"
                    }
                }
                Key::ArrowRight => {
                    if app_cursor {
                        b"\x1bOC"
                    } else {
                        b"\x1b[C"
                    }
                }
                Key::ArrowLeft => {
                    if app_cursor {
                        b"\x1bOD"
                    } else {
                        b"\x1b[D"
                    }
                }
                Key::Home => b"\x1b[H",
                Key::End => b"\x1b[F",
                Key::Delete => b"\x1b[3~",
                Key::Insert => b"\x1b[2~",
                Key::PageUp => b"\x1b[5~",
                Key::PageDown => b"\x1b[6~",
                Key::F1 => b"\x1bOP",
                Key::F2 => b"\x1bOQ",
                Key::F3 => b"\x1bOR",
                Key::F4 => b"\x1bOS",
                Key::F5 => b"\x1b[15~",
                Key::F6 => b"\x1b[17~",
                Key::F7 => b"\x1b[18~",
                Key::F8 => b"\x1b[19~",
                Key::F9 => b"\x1b[20~",
                Key::F10 => b"\x1b[21~",
                Key::F11 => b"\x1b[23~",
                Key::F12 => b"\x1b[24~",
                _ => b"",
            };
            buf.extend_from_slice(seq);
        }
        _ => {}
    }
}
fn ansi(color: vt100::Color, default: u32) -> Color32 {
    const BASIC: [u32; 16] = [
        0x000000, 0xcd3131, 0x0dbc79, 0xe5e510, 0x2472c8, 0xbc3fbc, 0x11a8cd, 0xe5e5e5, 0x666666,
        0xf14c4c, 0x23d18b, 0xf5f543, 0x3b8eea, 0xd670d6, 0x29b8db, 0xffffff,
    ];
    match color {
        vt100::Color::Default => crate::rgb(default),
        vt100::Color::Rgb(r, g, b) => Color32::from_rgb(r, g, b),
        vt100::Color::Idx(i @ 0..=15) => crate::rgb(BASIC[usize::from(i)]),
        vt100::Color::Idx(i @ 16..=231) => {
            let n = i - 16;
            let x = [0, 95, 135, 175, 215, 255];
            Color32::from_rgb(
                x[usize::from(n / 36)],
                x[usize::from(n / 6 % 6)],
                x[usize::from(n % 6)],
            )
        }
        vt100::Color::Idx(i) => Color32::from_gray(8 + (i - 232) * 10),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_background_covers_blank_cells_before_ansi_backgrounds() {
        let mut term = Terminal::new(80, 24, 0);
        term.process(b"\x1b[41mX\x1b[0mY");
        let output = egui::Context::default().run_ui(Default::default(), |ui| {
            ui.set_max_size(Vec2::new(320., 160.));
            term.show(
                ui,
                ptsr_model::palette::BLACK_GREEN,
                Appearance {
                    theme: ptsr_terminal::style::Theme::BlackGreen,
                    ..Default::default()
                },
                None,
                false,
                false,
            );
        });
        let fills: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Rect(r) if r.fill != Color32::TRANSPARENT => Some((r.fill, r.rect)),
                _ => None,
            })
            .collect();
        let red = fills
            .iter()
            .position(|f| f.0 == crate::rgb(0xcd3131))
            .unwrap();
        assert!(fills[..red].iter().any(|(color, rect)| {
            *color == Color32::BLACK
                && rect.contains_rect(fills[red].1)
                && rect.width() >= 310.
                && rect.height() >= 150.
        }));
    }

    #[test]
    fn cursor_shapes_paint_different_areas_and_only_the_block_fills() {
        let pos = Pos2::new(10.0, 20.0);
        let (block, block_filled) = cursor_geometry(CursorShape::Block, pos, 8.0, 16.0);
        let (beam, beam_filled) = cursor_geometry(CursorShape::Beam, pos, 8.0, 16.0);
        let (underline, underline_filled) = cursor_geometry(CursorShape::Underline, pos, 8.0, 16.0);
        assert!(block_filled, "the block is a translucent fill");
        assert!(!beam_filled && !underline_filled, "strokes are solid");
        assert_eq!((block.width(), block.height()), (8.0, 16.0));
        assert_eq!(beam.width(), 2.0);
        assert_eq!(underline.height(), 2.0);
        // The underline sits on the bottom edge of the same cell.
        assert_eq!(underline.max.y, block.max.y);
        assert_ne!(block, beam);
        assert_ne!(beam, underline);
    }

    #[test]
    fn blink_off_is_steady_and_on_flips_each_half_second() {
        assert!(blink_visible(CursorBlink::Off, 0.0));
        assert!(blink_visible(CursorBlink::Off, 123.4));
        let visible = |t: f64| blink_visible(CursorBlink::On, t);
        assert!(visible(0.0));
        assert!(visible(0.4));
        assert!(!visible(0.5), "second half is dark");
        assert!(!visible(0.9));
        assert!(visible(1.0), "the phase repeats every second");
    }

    #[test]
    fn text_ctrl_and_application_cursor_encode_to_bytes() {
        let mut bytes = vec![];
        append_input(&mut bytes, &Event::Text("Я".into()), false);
        let key = |key, modifiers| Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        append_input(&mut bytes, &key(Key::Enter, egui::Modifiers::NONE), false);
        append_input(&mut bytes, &key(Key::ArrowUp, egui::Modifiers::NONE), true);
        append_input(&mut bytes, &key(Key::C, egui::Modifiers::CTRL), false);
        assert_eq!(bytes, b"\xd0\xaf\r\x1bOA\x03");
    }
}
