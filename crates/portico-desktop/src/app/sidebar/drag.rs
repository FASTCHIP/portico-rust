use super::*;
use egui::{CursorIcon, DragAndDrop, LayerId, Order, PointerButton, scroll_area::ScrollAreaOutput};

impl PorticoApp {
    pub(super) fn tree_drag(
        &mut self,
        ui: &Ui,
        lang: Language,
        p: Palette,
        nav: &TreeNav,
        heading: Rect,
        scroll: ScrollAreaOutput<()>,
    ) {
        let ctx = ui.ctx();
        let Some(drag) = DragAndDrop::payload::<DragNode>(ctx) else {
            return;
        };
        // Pulling a remote file out has its own drop target (the local pane) and
        // never moves anything in the connection tree.
        if matches!(drag.as_ref(), DragNode::RemoteFile { .. }) {
            return;
        }
        if !self.ws.ready
            || self.ws.offline
            || !ui.is_enabled()
            || !ui.memory(|m| m.is_above_modal_layer(ui.layer_id()))
        {
            return;
        }
        let (Some(pos), down, released, dt) = ui.input(|i| {
            (
                i.pointer.hover_pos(),
                i.pointer.primary_down(),
                i.pointer.button_released(PointerButton::Primary),
                i.stable_dt.min(0.05),
            )
        }) else {
            return;
        };
        let area = scroll.inner_rect.intersect(ui.clip_rect());
        let heading = Rect::from_x_y_ranges(area.x_range(), heading.y_range());
        // Row y coordinates come from this frame, including its scroll offset. Never let a clipped row steal a drop.
        let target = if area.contains(pos) {
            nav.iter()
                .find(|(_, r, _)| r.y_range().contains(pos.y))
                .map(|(_, r, item)| {
                    let folder = match item {
                        TreeItem::Folder(path) => path,
                        TreeItem::Profile { folder, .. } => folder,
                    };
                    (
                        folder.as_str(),
                        Rect::from_x_y_ranges(area.x_range(), r.y_range()).intersect(area),
                    )
                })
                .or_else(|| {
                    let end = nav.last().map_or(area.top(), |(_, r, _)| r.bottom());
                    (pos.y >= end).then_some((
                        "",
                        Rect::from_min_max(egui::pos2(area.left(), end.max(area.top())), area.max),
                    ))
                })
        } else if heading.contains(pos) {
            Some(("", heading))
        } else {
            None
        };
        let (name, src) = match drag.as_ref() {
            // Already returned above: a remote file row never moves tree nodes.
            DragNode::RemoteFile { .. } => return,
            DragNode::Profile(id) => {
                let Some(p) = self.ws.snapshot.profiles.iter().find(|p| &p.id == id) else {
                    return;
                };
                (p.name.as_str(), p.folder.as_str())
            }
            DragNode::Folder(path) => (
                path.rsplit('/').next().unwrap_or(path),
                path.rsplit_once('/').map_or("", |(s, _)| s),
            ),
        };
        let ok =
            target.is_some_and(|(to, _)| {
                to != src
                    && match drag.as_ref() {
                        DragNode::RemoteFile { .. } => false,
                        DragNode::Profile(id) => !self.ws.snapshot.profiles.iter().any(|other| {
                            &other.id != id && other.folder == to && other.name == name
                        }),
                        DragNode::Folder(path) => {
                            let new = if to.is_empty() {
                                name.to_owned()
                            } else {
                                format!("{to}/{name}")
                            };
                            !folder_within(to, path)
                                && !nav
                                    .iter()
                                    .any(|(_, _, i)| matches!(i,TreeItem::Folder(f) if f==&new))
                                && !self
                                    .ws
                                    .snapshot
                                    .folders
                                    .iter()
                                    .any(|f| folder_within(f, &new))
                                && !self
                                    .ws
                                    .snapshot
                                    .profiles
                                    .iter()
                                    .any(|p| folder_within(&p.folder, &new))
                        }
                    }
            });
        if released {
            DragAndDrop::clear_payload(ctx);
            if ok && let Some((to, _)) = target {
                match drag.as_ref() {
                    DragNode::RemoteFile { .. } => {}
                    DragNode::Profile(id) => self.drop_profile(id, to, lang),
                    DragNode::Folder(path) => self.drop_folder(path, to, lang),
                }
            }
            return;
        }
        if !down {
            return;
        }
        if area.contains(pos) {
            let band = 36.0_f32.min(area.height() / 3.);
            if band > 0. {
                let up = (1. - (pos.y - area.top()) / band).clamp(0., 1.);
                let dn = (1. - (area.bottom() - pos.y) / band).clamp(0., 1.);
                let mut state = scroll.state;
                let max = (scroll.content_size.y - area.height()).max(0.);
                let next = (state.offset.y + (dn - up) * 720. * dt).clamp(0., max);
                if (next - state.offset.y).abs() > 0.01 {
                    state.offset.y = next;
                    state.store(ctx, scroll.id);
                    ctx.request_repaint();
                }
            }
        }
        if ok && let Some((_, r)) = target {
            let painter = ui.painter();
            let accent = rgb(p.accent);
            painter.rect_filled(r, 2., accent.gamma_multiply(0.16));
            painter.rect_stroke(r, 2., Stroke::new(1.5, accent), StrokeKind::Inside);
            painter.vline(r.left() + 2., r.y_range(), Stroke::new(3., accent));
        }
        ctx.set_cursor_icon(if ok {
            CursorIcon::Grabbing
        } else {
            CursorIcon::NotAllowed
        });
        let dest = match target {
            Some((to, _)) if ok => format!(
                "→ {}",
                if to.is_empty() {
                    lang.text("Корень", "Root")
                } else {
                    to
                }
            ),
            Some((to, _)) if to == src => lang
                .text("Уже в этой папке", "Already in this folder")
                .to_owned(),
            _ => lang
                .text("Перенос невозможен", "Cannot move here")
                .to_owned(),
        };
        let pen = ctx.layer_painter(LayerId::new(
            Order::Tooltip,
            egui::Id::new("session-tree-drag-preview"),
        ));
        let bounds = ctx.content_rect();
        let gal = pen.layout(
            format!("{name}\n{dest}"),
            FontId::proportional(14.),
            rgb(p.text),
            260.0_f32.min(bounds.width() - 18.).max(40.),
        );
        let size = gal.size() + egui::vec2(16., 10.);
        let x = (pos.x + 15.)
            .min(bounds.right() - size.x)
            .max(bounds.left());
        let y = if pos.y + 18. + size.y > bounds.bottom() {
            pos.y - size.y - 8.
        } else {
            pos.y + 18.
        };
        let r = Rect::from_min_size(egui::pos2(x, y.max(bounds.top())), size);
        pen.rect_filled(r, 4., rgb(p.panel));
        pen.rect_stroke(r, 4., Stroke::new(1., rgb(p.accent)), StrokeKind::Inside);
        pen.galley(r.min + egui::vec2(8., 5.), gal, rgb(p.text));
    }
}
