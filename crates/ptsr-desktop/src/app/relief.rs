use super::*;

/// Decoration only: the native egui button keeps its hit box, focus and accessibility.
pub(super) fn raised(label: &str) -> impl egui::Widget + '_ {
    move |ui: &mut Ui| {
        let response = ui.button(label);
        bevel(ui, &response);
        response
    }
}

pub(super) fn bevel(ui: &Ui, response: &egui::Response) {
    if !response.enabled() {
        return;
    }
    let r = response.rect.shrink(2.0);
    if r.width() < 10.0 || r.height() < 8.0 {
        return;
    }
    let light = egui::Color32::from_white_alpha(if ui.visuals().dark_mode { 42 } else { 165 });
    let shadow = egui::Color32::from_black_alpha(if ui.visuals().dark_mode { 100 } else { 48 });
    let (upper, lower) = if response.is_pointer_button_down_on() {
        (shadow, light)
    } else {
        (light, shadow)
    };
    for (y, color) in [(r.top(), upper), (r.bottom(), lower)] {
        ui.painter()
            .hline(r.left() + 2.0..=r.right() - 2.0, y, Stroke::new(1.0, color));
    }
}
