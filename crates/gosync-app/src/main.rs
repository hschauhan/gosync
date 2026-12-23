//! GoSync keeps a folder on this computer and a Google Drive in step.
//!
//! This is the program itself: it reads the command line and opens the window.
//! The syncing is done by the crate `gosync_core`, and `gosync_google` talks to
//! Google.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod art;
mod demo;
mod icons;
mod theme;
mod tray;
mod ui;
mod worker;

use eframe::egui;
use std::sync::mpsc::channel;
use std::sync::{Arc, OnceLock};

/// Opens the window, or does what the command line says.
fn main() -> eframe::Result {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(bad) = args.iter().find(|a| *a != "--hidden") {
        eprintln!(
            "gosync: unknown option {bad}\nusage: gosync [--hidden]   \
                (--hidden starts in the tray)"
        );
        std::process::exit(2);
    }
    let hidden = !args.is_empty();
    let home = std::env::temp_dir()
        .join(format!("gosync-demo-{}", std::process::id()));
    let cloud = art::Cloud::load();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("GoSync")
            .with_app_id("gosync")
            .with_inner_size([860.0, 640.0])
            .with_min_inner_size([700.0, 460.0])
            .with_icon(egui::IconData {
                rgba: cloud.rgba(128),
                width: 128,
                height: 128,
            }),
        ..Default::default()
    };
    let there = home.clone();
    let result = eframe::run_native(
        "GoSync",
        options,
        Box::new(move |cc| {
            theme::setup(&cc.egui_ctx);
            let ctx = Arc::new(OnceLock::new());
            let _ = ctx.set(cc.egui_ctx.clone());
            let wake: worker::Wake = Arc::new(move || {
                if let Some(c) = ctx.get() {
                    c.request_repaint()
                }
            });
            let (send, recv) = channel();
            let poke = wake.clone();
            let look = tray::Look {
                phase: worker::Phase::Idle,
                attention: false,
                text: String::new(),
            };
            let tray = tray::Tray::new(
                look,
                Arc::new(move |e| {
                    let _ = send.send(e);
                    poke();
                }),
            );
            let worker = worker::Worker::start(demo::drive(), there, wake);
            // without a tray there would be no way in
            let hide = hidden && tray.is_some();
            let mut gui = ui::Gui::new(worker, recv).with_tray(tray);
            gui.hide_frames = if hide { 3 } else { 0 };
            // For screenshots, for example GOSYNC_SHOW="settings dark"
            for word in std::env::var("GOSYNC_SHOW")
                .unwrap_or_default()
                .split_whitespace()
            {
                match word {
                    "folders" => gui.page = ui::Page::Folders,
                    "account" => gui.page = ui::Page::Account,
                    "settings" => gui.page = ui::Page::Settings,
                    "dark" => cc.egui_ctx.set_theme(egui::Theme::Dark),
                    "light" => cc.egui_ctx.set_theme(egui::Theme::Light),
                    "delete" => gui
                        .worker
                        .send(worker::Cmd::Demo(demo::DemoOp::DeleteMany)),
                    "conflict" => gui
                        .worker
                        .send(worker::Cmd::Demo(demo::DemoOp::Conflict)),
                    "offline" => gui
                        .worker
                        .send(worker::Cmd::Demo(demo::DemoOp::Connection)),
                    _ => {}
                }
            }
            Ok(Box::new(gui))
        }),
    );
    // Only the demo's own made-up files.
    let _ = std::fs::remove_dir_all(&home);
    result
}
