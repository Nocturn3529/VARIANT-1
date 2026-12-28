#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]
mod accounts;
mod art;
mod automations;
#[cfg(target_os = "macos")]
mod browser;
mod comparison;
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
#[cfg(target_os = "macos")]
mod login;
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
mod startup;
mod tool_catalog;
mod transport;
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
mod tray;
mod ui;
mod voice;
mod widgets;
#[cfg(windows)]
mod windows_browser;
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
mod workbench;

use eframe::egui;

fn main() -> eframe::Result<()> {
    if comparison::requested(std::env::args_os().skip(1))
        .map_err(|e| eframe::Error::AppCreation(e.into()))?
    {
        return comparison::open();
    }
    let config = startup::check(host::Config::load(), startup::Phase::Configuration)
        .map_err(|e| eframe::Error::AppCreation(std::io::Error::other(e).into()))?;
    let Some(owner) = startup::check(config.acquire_window(), startup::Phase::Window)
        .map_err(|e| eframe::Error::AppCreation(std::io::Error::other(e).into()))?
    else {
        return Ok(());
    };
    let activation = host::activation::Focus::new(owner.clone());
    let icon =
        eframe::icon_data::from_png_bytes(include_bytes!("../../../assets/branding/icon-mac.png"))
            .expect("bundled application icon");
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([1200., 760.])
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
    let result = eframe::run_native(
        "VARIANT-1",
        options,
        Box::new(move |cc| {
            #[cfg(target_os = "macos")]
            ui::install_quit().map_err(std::io::Error::other)?;
            let exit = cc.egui_ctx.clone();
            let signal = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let stop = signal.clone();
            ctrlc::set_handler(move || {
                stop.store(true, std::sync::atomic::Ordering::Release);
                exit.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Close);
            })?;
            Ok(Box::new(ui::Desktop::new(
                &cc.egui_ctx,
                config,
                activation,
                signal,
            )))
        }),
    );
    drop(owner);
    result
}
