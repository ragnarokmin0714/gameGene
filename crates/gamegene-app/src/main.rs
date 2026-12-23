//! GameGene desktop entry point — window setup only; the UI lives in the lib.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use eframe::egui;
use gamegene_app::{icon, GameGeneApp, DEFAULT_WINDOW, MIN_WINDOW};
use gamegene_core::constants::APP_NAME;

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size(DEFAULT_WINDOW)
            .with_min_inner_size(MIN_WINDOW)
            .with_title(format!("{APP_NAME} v{}", env!("CARGO_PKG_VERSION")))
            .with_icon(icon::icon_data()),
        follow_system_theme: true,
        ..Default::default()
    };

    eframe::run_native(
        APP_NAME,
        options,
        Box::new(|cc| Ok(Box::new(GameGeneApp::new(cc)))),
    )
}
