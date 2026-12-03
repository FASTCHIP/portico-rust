use super::*;
use egui::{CursorIcon, PointerButton, Rect};

const GRIP: f32 = 9.0;
const MIN_SIDEBAR: f32 = 180.0;
const MAX_SIDEBAR: f32 = 900.0;
const MIN_WORK: f32 = 255.0;

pub(super) struct Drag {
    grab: f32,
    width: f32,
}

impl PorticoApp {
    pub(super) fn split_sidebar(&mut self, ui: &mut Ui, body: Rect, s: &Settings) -> (Rect, Rect) {
        let gap = GRIP.min(body.width());
        let max = (body.width() - MIN_WORK - gap).clamp(0.0, MAX_SIDEBAR);
        let min = MIN_SIDEBAR.min(max);
        let enabled = ui.is_enabled() && self.ws.ready && !self.ws.offline && max > min;
        if !enabled {
            self.sidebar_drag = None;
        }
        let mut width = self
            .sidebar_drag
            .as_ref()
            .map_or(f32::from(s.sidebar_width), |d| d.width)
            .clamp(min, max);
        let strip = |width: f32| {
            Rect::from_min_size(
                body.min + egui::vec2(width, 0.0),
                egui::vec2(gap, body.height()),
            )
        };
        let grip = ui.interact(
            strip(width),
            ui.make_persistent_id("sidebar-width-grip"),
            if enabled {
                Sense::drag()
            } else {
                Sense::hover()
            },
        );
        let primary = PointerButton::Primary;
        if enabled
            && grip.drag_started_by(primary)
            && let Some(origin) = ui.input(|i| i.pointer.press_origin())
        {
            self.sidebar_drag = Some(Drag {
                grab: origin.x - body.left() - width,
                width,
            });
        }
        if let Some(d) = &mut self.sidebar_drag
            && let Some(pos) = ui.input(|i| i.pointer.interact_pos())
        {
            width = (pos.x - body.left() - d.grab).clamp(min, max);
            d.width = width;
        }
        if grip.drag_stopped_by(primary) && self.sidebar_drag.take().is_some() {
            let new_width = width.round() as u16;
            if new_width != s.sidebar_width {
                let mut next = s.clone();
                next.sidebar_width = new_width;
                self.ws.settings(next);
            }
        } else if !ui.input(|i| i.pointer.primary_down()) {
            self.sidebar_drag = None;
        }
        let handle = strip(width);
        let p = s.theme.palette();
        let hot = enabled && (grip.hovered() || grip.dragged());
        if enabled {
            grip.on_hover_and_drag_cursor(CursorIcon::ResizeHorizontal)
                .on_hover_text(s.language.text(
                    "Перетащите, чтобы изменить ширину панели",
                    "Drag to resize the sidebar",
                ));
        }
        let pen = ui.painter();
        pen.rect_filled(handle, 0.0, rgb(if hot { p.hover } else { p.toolbar_bg }));
        pen.vline(
            handle.left(),
            handle.y_range(),
            Stroke::new(1.0, rgb(p.border)),
        );
        let c = handle.center();
        for y in [-5.0, 0.0, 5.0] {
            pen.circle_filled(
                c + egui::vec2(0.0, y),
                1.5,
                rgb(if hot { p.accent } else { p.muted }),
            );
        }
        (
            Rect::from_min_max(body.min, egui::pos2(handle.left(), body.bottom())),
            Rect::from_min_max(egui::pos2(handle.right(), body.top()), body.max),
        )
    }
}
