//! Native Portico workspace. The host owns transport, persistence and secrets at rest.
mod app;
mod editor;
mod exchange;
mod find;
mod forms;
mod metrics_view;
mod picker;
mod rdp_view;
mod state;
mod terminal;
mod tools;
mod ui_fonts;
mod vt;
pub use app::{PorticoApp, run};

fn rgb(c: u32) -> eframe::egui::Color32 {
    eframe::egui::Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
}
