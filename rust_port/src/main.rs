#![windows_subsystem = "windows"]

use std::sync::Arc;

use ets2_toolset::app::ToolsetApp;
use ets2_toolset::png_loader;

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([1360.0, 880.0])
            .with_min_inner_size([900.0, 600.0])
            .with_title("ETS2 Toolset")
            .with_decorations(false)
            .with_resizable(true)
            .with_icon(Arc::new(png_loader::app_icon())),
        ..Default::default()
    };
    eframe::run_native(
        "ETS2 Toolset",
        options,
        Box::new(|cc| Ok(Box::new(ToolsetApp::new(cc)))),
    )
}
