//! One embedded atlas for tree rows, the home page and the session editor.
use eframe::egui::{
    self, Button, ColorImage, Context, Id, Image, Rect, TextureHandle, TextureOptions, Ui, pos2,
    vec2,
};
use portico_model::{Language, Protocol, SessionIcon};

fn texture(ctx: &Context) -> TextureHandle {
    let id = Id::new("portico-session-icon-atlas-v1");
    if let Some(t) = ctx.data(|d| d.get_temp::<TextureHandle>(id)) {
        return t;
    }
    let pixels = image::load_from_memory_with_format(
        include_bytes!("../assets/session-icons.png"),
        image::ImageFormat::Png,
    )
    .expect("embedded session icon PNG")
    .to_rgba8();
    let img = ColorImage::from_rgba_unmultiplied(
        [pixels.width() as usize, pixels.height() as usize],
        pixels.as_raw(),
    );
    let t = ctx.load_texture("Portico session icons", img, TextureOptions::LINEAR);
    ctx.data_mut(|d| d.insert_temp(id, t.clone()));
    t
}
fn uv(icon: SessionIcon) -> Rect {
    let i = icon as usize;
    let x = (i % 6) as f32;
    let y = (i / 6) as f32;
    Rect::from_min_max(pos2(x / 6., y / 4.), pos2((x + 1.) / 6., (y + 1.) / 4.))
}
fn image(ui: &Ui, icon: SessionIcon, size: f32) -> Image<'static> {
    Image::new((texture(ui.ctx()).id(), vec2(size, size))).uv(uv(icon))
}
pub(crate) fn row<'a>(
    ui: &Ui,
    icon: Option<SessionIcon>,
    proto: Protocol,
    name: &'a str,
) -> Button<'a> {
    Button::new((
        image(
            ui,
            icon.unwrap_or_else(|| SessionIcon::automatic(proto)),
            21.,
        ),
        name,
    ))
    .gap(4.)
    .min_size(vec2(0., 24.))
    .truncate()
}
pub(crate) fn picker(
    ui: &mut Ui,
    lang: Language,
    protocol: Protocol,
    value: &mut Option<SessionIcon>,
) {
    let auto = lang.text("По протоколу", "By protocol");
    let icon = value.unwrap_or_else(|| SessionIcon::automatic(protocol));
    ui.horizontal(|ui| {
        ui.add(image(ui, icon, 24.));
        ui.menu_button(value.map_or(auto, |v| v.name(lang)), |ui| {
            if ui.selectable_label(value.is_none(), auto).clicked() {
                *value = None;
                ui.close();
            }
            ui.separator();
            egui::Grid::new("session-icon-palette")
                .num_columns(6)
                .spacing([3., 3.])
                .show(ui, |ui| {
                    for (i, candidate) in SessionIcon::ALL.into_iter().enumerate() {
                        let name = candidate.name(lang);
                        let r = ui
                            .add_sized(
                                [33., 33.],
                                Button::new(image(ui, candidate, 25.).alt_text(name))
                                    .selected(*value == Some(candidate)),
                            )
                            .on_hover_text(name);
                        ui.ctx()
                            .accesskit_node_builder(r.id, |node| node.set_label(name));
                        if r.clicked() {
                            *value = Some(candidate);
                            ui.close();
                        }
                        if i % 6 == 5 {
                            ui.end_row();
                        }
                    }
                });
        });
    });
}
