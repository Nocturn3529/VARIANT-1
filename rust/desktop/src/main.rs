#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]
mod accounts;
mod art;
mod automations;
#[cfg(target_os = "macos")]
mod browser;
mod console;
mod context;
mod continuity;
mod deck;
mod engine;
mod goals;
mod host;
mod library;
mod local_models;
mod local_server;
#[cfg(any(target_os = "windows", target_os = "linux", test))]
mod managed_browser;
mod messaging;
mod models;
mod mutation;
mod peers;
mod questions;
mod recipes;
mod review;
#[cfg(feature = "smoke")]
mod smoke;
#[cfg(target_os = "macos")]
mod speech;
mod tool_catalog;
mod transport;
mod ui;
mod voice;
mod widgets;
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
mod workbench;

use eframe::egui;

fn main() -> eframe::Result<()> {
    let config = host::Config::load()
        .map_err(|e| eframe::Error::AppCreation(std::io::Error::other(e).into()))?;
    let icon =
        eframe::icon_data::from_png_bytes(include_bytes!("../../../assets/branding/icon-mac.png"))
            .expect("bundled application icon");
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([1250., 790.])
        .with_min_inner_size([480., 400.])
        .with_icon(icon)
        .with_title("VARIANT-1")
        .with_app_id("variant1.native");
    if cfg!(target_os = "macos") {
        viewport = viewport
            .with_fullsize_content_view(true)
            .with_title_shown(false)
            .with_titlebar_shown(false);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "VARIANT-1",
        options,
        Box::new(move |cc| {
            let exit = cc.egui_ctx.clone();
            ctrlc::set_handler(move || exit.send_viewport_cmd(egui::ViewportCommand::Close))?;
            Ok(Box::new(ui::Desktop::new(&cc.egui_ctx, config)))
        }),
    )
}
