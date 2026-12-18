#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod extractor;

use app::ExtratorApp;
use eframe::egui;

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Extrator de Frames")
            .with_inner_size([820.0, 720.0])
            .with_min_inner_size([540.0, 500.0]),
        ..Default::default()
    };

    eframe::run_native(
        "Extrator de Frames",
        options,
        Box::new(|cc| Ok(Box::new(ExtratorApp::new(cc)))),
    )
}
