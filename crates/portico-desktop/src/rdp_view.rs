//! Embedded graphical surface. Never routes local clipboard or terminal events to RDP.
use eframe::egui::{
    self, Color32, Event, Key, Modifiers, PointerButton, Pos2, Rect, Response, Sense,
    TextureHandle, Ui, Vec2, WidgetInfo, WidgetType,
};
use portico_model::{
    Language, PaneId,
    rdp::{Button, Input, Screen},
};
use std::collections::BTreeSet;

#[derive(Default)]
pub(crate) struct Desktop {
    screen: Option<Screen>,
    image: Option<(TextureHandle, (u16, u16))>,
    input: Capture,
    pub shrink_only: bool,
}

impl Desktop {
    pub fn attach(&mut self, screen: Screen) {
        self.screen = Some(screen);
    }

    pub fn release(&mut self) -> Vec<Input> {
        self.input.release()
    }

    pub fn show(&mut self, ui: &mut Ui, pane: PaneId, lang: Language, enabled: bool) -> Vec<Input> {
        if let Some(frame) = self.screen.as_ref().and_then(Screen::take) {
            let size = (frame.width, frame.height);
            let image = egui::ColorImage::from_rgba_unmultiplied(
                [usize::from(size.0), usize::from(size.1)],
                &frame.rgba,
            );
            if let Some((texture, prior)) = &mut self.image {
                texture.set(image, egui::TextureOptions::LINEAR);
                *prior = size;
            } else {
                self.image = Some((
                    ui.ctx()
                        .load_texture("rdp-frame", image, egui::TextureOptions::LINEAR),
                    size,
                ));
            }
        }
        let bounds = ui.available_rect_before_wrap().intersect(ui.clip_rect());
        if !bounds.is_positive() {
            return self.release();
        }
        ui.painter().rect_filled(bounds, 0.0, Color32::BLACK);
        let Some((texture, size)) = &self.image else {
            ui.painter().text(
                bounds.center(),
                egui::Align2::CENTER_CENTER,
                lang.text("Ожидание изображения…", "Waiting for desktop image…"),
                egui::FontId::proportional(14.0),
                Color32::WHITE,
            );
            return self.release();
        };
        let rect = fit(
            bounds,
            *size,
            self.shrink_only
                .then(|| ui.ctx().pixels_per_point().recip()),
        );
        ui.painter().image(
            texture.id(),
            rect,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
        // AccessKit gives the Image node exactly the paint rectangle, not the letterboxed panel.
        let response = ui.interact(
            rect,
            ui.make_persistent_id(("rdp-image", pane)),
            Sense::click_and_drag(),
        );
        response.widget_info(|| {
            WidgetInfo::labeled(
                WidgetType::Image,
                enabled,
                lang.text("Удалённый рабочий стол", "RDP desktop"),
            )
        });
        if !enabled || !response.enabled() || egui::Popup::is_any_open(ui.ctx()) {
            response.surrender_focus();
            return self.release();
        }
        self.input.last.0 = self.input.last.0.min(size.0 - 1);
        self.input.last.1 = self.input.last.1.min(size.1 - 1);
        self.input.frame(&response, *size)
    }
}

fn fit(bounds: Rect, size: (u16, u16), limit: Option<f32>) -> Rect {
    let source = Vec2::new(f32::from(size.0), f32::from(size.1));
    let scale = (bounds.width() / source.x).min(bounds.height() / source.y);
    Rect::from_center_size(
        bounds.center(),
        source * scale.min(limit.unwrap_or(f32::INFINITY)),
    )
}

fn pixel(rect: Rect, size: (u16, u16), pos: Pos2, clamp: bool) -> Option<(u16, u16)> {
    if !clamp && !rect.contains(pos) {
        return None;
    }
    let d = (pos - rect.min) / rect.size();
    let axis = |value: f32, len: u16| {
        (value * f32::from(len))
            .floor()
            .clamp(0.0, f32::from(len - 1)) as u16
    };
    Some((axis(d.x, size.0), axis(d.y, size.1)))
}

#[derive(Default)]
struct Capture {
    active: bool,
    keys: BTreeSet<(u8, bool)>,
    modifiers: [bool; 3],
    buttons: [bool; 3],
    pointer: Option<Pos2>,
    last: (u16, u16),
}
const BUTTONS: [Button; 3] = [Button::Left, Button::Right, Button::Middle];
const MODIFIERS: [u8; 3] = [0x1d, 0x2a, 0x38]; // Ctrl, Shift, Alt (egui exposes aggregate state).

impl Capture {
    fn frame(&mut self, response: &Response, size: (u16, u16)) -> Vec<Input> {
        let mut out = Vec::new();
        let mut retain_focus = false;
        let was_active = self.active;
        let gained_focus = response.gained_focus();
        let has_focus = response.has_focus();
        response.ctx.input(|input| {
            if !input.focused
                || input
                    .events
                    .iter()
                    .any(|e| matches!(e, Event::WindowFocused(false)))
            {
                out = self.release();
                return;
            }
            if self.active && !has_focus {
                out = self.release();
            }
            for event in &input.events {
                self.event(response.rect, size, event, &mut out);
            }
            // Focus by UIA or Tab takes effect after the event that initiated it.
            if gained_focus && !self.active && !input.pointer.any_pressed() {
                self.active = true;
            }
            if self.active {
                self.sync_modifiers(input.modifiers, &mut out);
                retain_focus = true;
            }
        });
        if retain_focus {
            if !has_focus {
                response.request_focus();
            }
            // egui sets the focus filter only once focus survives a pass. Prime it
            // immediately so the first remote Tab or Escape cannot navigate locally.
            if !was_active {
                response
                    .ctx
                    .request_discard("Install RDP desktop focus filter");
            }
            response.ctx.memory_mut(|m| {
                m.set_focus_lock_filter(
                    response.id,
                    egui::EventFilter {
                        tab: true,
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        escape: true,
                    },
                )
            });
        } else {
            response.surrender_focus();
        }
        out
    }

    fn event(&mut self, rect: Rect, size: (u16, u16), event: &Event, out: &mut Vec<Input>) {
        match *event {
            Event::PointerMoved(pos) => {
                self.pointer = Some(pos);
                if self.active
                    && let Some((x, y)) = pixel(rect, size, pos, self.buttons.iter().any(|b| *b))
                {
                    // A burst of pointer events needs only its most recent move (preserve button/key ordering).
                    if matches!(out.last(), Some(Input::Move { .. })) {
                        out.pop();
                    }
                    self.last = (x, y);
                    out.push(Input::Move { x, y });
                }
            }
            Event::PointerGone => {
                self.pointer = None;
                self.release_buttons(out);
            }
            Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers,
            } => {
                self.pointer = Some(pos);
                let inside = pixel(rect, size, pos, false);
                if pressed && inside.is_none() {
                    out.extend(self.release());
                    return;
                }
                let index = match button {
                    PointerButton::Primary => 0,
                    PointerButton::Secondary => 1,
                    PointerButton::Middle => 2,
                    _ => return,
                };
                if pressed {
                    self.active = true;
                }
                if self.active && self.buttons[index] != pressed {
                    self.sync_modifiers(modifiers, out);
                    let (x, y) = pixel(rect, size, pos, true).expect("clamped position");
                    self.last = (x, y);
                    self.buttons[index] = pressed;
                    out.push(Input::Button {
                        which: BUTTONS[index],
                        down: pressed,
                        x,
                        y,
                    });
                }
            }
            Event::MouseWheel {
                unit,
                delta,
                modifiers,
                ..
            } if self.active => {
                if let Some((x, y)) = self.pointer.and_then(|pos| pixel(rect, size, pos, false)) {
                    self.sync_modifiers(modifiers, out);
                    self.last = (x, y);
                    let factor = match unit {
                        egui::MouseWheelUnit::Point => 3.0,
                        egui::MouseWheelUnit::Line | egui::MouseWheelUnit::Page => 120.0,
                    };
                    // egui follows the content; RDP's positive horizontal wheel is rightward.
                    for (horizontal, amount) in [(false, delta.y), (true, -delta.x)] {
                        let mut remaining = (factor * amount).round().clamp(-1920.0, 1920.0) as i16;
                        while remaining != 0 {
                            // Two notches fit in the signed 9-bit wire field without expansion.
                            let delta = remaining.clamp(-240, 240);
                            out.push(Input::Wheel {
                                horizontal,
                                delta,
                                x,
                                y,
                            });
                            remaining -= delta;
                        }
                    }
                }
            }
            Event::Key {
                key,
                physical_key,
                pressed,
                repeat,
                modifiers,
            } if self.active => {
                self.sync_modifiers(modifiers, out);
                if let Some(scan) = physical_key.and_then(scancode).or_else(|| scancode(key)) {
                    let send = if pressed {
                        if repeat {
                            self.keys.contains(&scan)
                        } else {
                            self.keys.insert(scan)
                        }
                    } else {
                        self.keys.remove(&scan)
                    };
                    if send {
                        out.push(Input::Key {
                            code: scan.0,
                            extended: scan.1,
                            down: pressed,
                        });
                    }
                }
            }
            // Physical scan codes let the remote keyboard layout decide text; never also emit Text,
            // Paste, Copy, Cut or IME payloads from the local UI.
            _ => {}
        }
    }

    fn sync_modifiers(&mut self, state: Modifiers, out: &mut Vec<Input>) {
        let next = [state.ctrl, state.shift, state.alt];
        for (i, code) in MODIFIERS.into_iter().enumerate() {
            if self.modifiers[i] != next[i] {
                out.push(Input::Key {
                    code,
                    extended: false,
                    down: next[i],
                });
            }
        }
        self.modifiers = next;
    }

    fn release_buttons(&mut self, out: &mut Vec<Input>) {
        let (x, y) = self.last;
        for (i, which) in BUTTONS.into_iter().enumerate() {
            if std::mem::take(&mut self.buttons[i]) {
                out.push(Input::Button {
                    which,
                    down: false,
                    x,
                    y,
                });
            }
        }
    }

    fn release(&mut self) -> Vec<Input> {
        let mut out = Vec::new();
        self.active = false;
        self.pointer = None;
        for (code, extended) in std::mem::take(&mut self.keys) {
            out.push(Input::Key {
                code,
                extended,
                down: false,
            });
        }
        self.release_buttons(&mut out);
        self.sync_modifiers(Modifiers::NONE, &mut out);
        out
    }
}

fn scancode(key: Key) -> Option<(u8, bool)> {
    use Key::*;
    let code = match key {
        Escape => 0x01,
        Num1 => 0x02,
        Num2 => 0x03,
        Num3 => 0x04,
        Num4 => 0x05,
        Num5 => 0x06,
        Num6 => 0x07,
        Num7 => 0x08,
        Num8 => 0x09,
        Num9 => 0x0a,
        Num0 => 0x0b,
        Minus => 0x0c,
        Equals | Plus => 0x0d,
        Backspace => 0x0e,
        Tab => 0x0f,
        Q => 0x10,
        W => 0x11,
        E => 0x12,
        R => 0x13,
        T => 0x14,
        Y => 0x15,
        U => 0x16,
        I => 0x17,
        O => 0x18,
        P => 0x19,
        OpenBracket | OpenCurlyBracket => 0x1a,
        CloseBracket | CloseCurlyBracket => 0x1b,
        Enter => 0x1c,
        A => 0x1e,
        S => 0x1f,
        D => 0x20,
        F => 0x21,
        G => 0x22,
        H => 0x23,
        J => 0x24,
        K => 0x25,
        L => 0x26,
        Semicolon | Colon => 0x27,
        Quote => 0x28,
        Backtick => 0x29,
        Backslash | Pipe => 0x2b,
        Z => 0x2c,
        X => 0x2d,
        C => 0x2e,
        V => 0x2f,
        B => 0x30,
        N => 0x31,
        M => 0x32,
        Comma => 0x33,
        Period => 0x34,
        Slash | Questionmark => 0x35,
        Space => 0x39,
        F1 => 0x3b,
        F2 => 0x3c,
        F3 => 0x3d,
        F4 => 0x3e,
        F5 => 0x3f,
        F6 => 0x40,
        F7 => 0x41,
        F8 => 0x42,
        F9 => 0x43,
        F10 => 0x44,
        F11 => 0x57,
        F12 => 0x58,
        Home => return Some((0x47, true)),
        ArrowUp => return Some((0x48, true)),
        PageUp => return Some((0x49, true)),
        ArrowLeft => return Some((0x4b, true)),
        ArrowRight => return Some((0x4d, true)),
        End => return Some((0x4f, true)),
        ArrowDown => return Some((0x50, true)),
        PageDown => return Some((0x51, true)),
        Insert => return Some((0x52, true)),
        Delete => return Some((0x53, true)),
        _ => return None,
    };
    Some((code, false))
}
