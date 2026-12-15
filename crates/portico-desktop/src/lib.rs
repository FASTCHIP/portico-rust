//! Native Portico workspace. The host owns transport, persistence and secrets at rest.
mod app;
fn app_icon() -> std::sync::Arc<eframe::egui::IconData> {
    static ICON: std::sync::OnceLock<std::sync::Arc<eframe::egui::IconData>> =
        std::sync::OnceLock::new();
    ICON.get_or_init(|| {
        eframe::icon_data::from_png_bytes(include_bytes!("../assets/portico.png"))
            .expect("embedded Portico icon")
            .into()
    })
    .clone()
}
mod editor;
mod exchange;
#[cfg(windows)]
mod explorer;
mod find;
mod forms;
mod metrics_view;
mod picker;
mod rdp_file;
mod rdp_resize;
mod rdp_view;
mod session_icons;
mod state;
mod terminal;
mod tools;
mod ui_fonts;
mod vt;
pub use app::{PorticoApp, run, run_with};

fn rgb(c: u32) -> eframe::egui::Color32 {
    eframe::egui::Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
}
