// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! GoSync keeps a folder on this computer and a Google Drive in step.
//!
//! This is the window and the tray icon. It is a front end: gosyncd does the
//! work, and goes on without it. See `gosync_service::mirror`.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(not(unix))]
compile_error!("GoSync needs gosyncd, which exists only for Unix so far.");

mod art;
mod chooser;
mod icons;
#[cfg(all(unix, not(target_os = "macos")))]
mod needs;
mod note;
#[cfg(test)]
#[path = "../../gosync-google/tests/server/mod.rs"]
mod server;
mod theme;
mod to_send;
mod transfer;
mod tray;
mod tree;
mod ui;
mod usage;
mod welcome;
mod wizard;

use eframe::egui;
#[cfg(debug_assertions)]
use gosync_service::demo;
#[cfg(debug_assertions)]
use gosync_service::scene;
use gosync_service::{link, settings, worker};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::channel;
use std::sync::{Arc, OnceLock};

use gosync_service::USAGE;
/// For example "1.0.0-alpha.3", or "1.0.0-alpha.3, not released, 1a2b3c4".
/// See build.rs.
pub const VERSION: &str = env!("GOSYNC_VERSION");

/// The demo is for testing GoSync, so only debug builds have it.
const DEMO: bool = cfg!(debug_assertions);

/// This program was replaced by a new version: start that one at the end.
pub static START_AGAIN: AtomicBool = AtomicBool::new(false);
/// There was only the icon in the tray at the end.
pub static HIDDEN: AtomicBool = AtomicBool::new(false);

/// Opens the window, or does what the command line says.
fn main() -> eframe::Result {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(bad) = args
        .iter()
        .find(|a| *a != "--hidden" && !(DEMO && *a == "--demo"))
    {
        eprintln!("gosync: unknown option {bad}\n{USAGE}");
        std::process::exit(2);
    }
    let on = |name: &str| args.iter().any(|a| a == name);
    let (hidden, demo) = (on("--hidden"), DEMO && on("--demo"));
    let program = std::env::current_exe();
    let env = settings::Env::real();
    // The demo touches nothing real, so it may run next to the real thing.
    let lock = match if demo { Ok(None) } else { env.window_lock() } {
        Ok(None) if !demo => {
            // Started again, for example from the menu: show the window that is
            // there already. That one may still be connecting.
            for _ in 0..30 {
                if link::call(&env, &["show"])
                    .is_ok_and(|a| a.get("error").is_none())
                {
                    return Ok(());
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            let text =
                "GoSync is already running. Look for the cloud in the tray.";
            eprintln!("{text}");
            let _ = notify_rust::Notification::new()
                .summary("GoSync")
                .appname("GoSync")
                .body(text)
                .show();
            std::process::exit(1);
        }
        Ok(lock) => lock,
        Err(e) => {
            eprintln!("gosync: {}: {e}", env.data.display());
            std::process::exit(1);
        }
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    if let Some(text) = needs::missing() {
        needs::say(&text);
        std::process::exit(1);
    }
    let cloud = art::Cloud::load();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("GoSync")
            .with_app_id("gosync")
            .with_visible(!hidden)
            .with_inner_size([860.0, 640.0])
            .with_min_inner_size([700.0, 460.0])
            .with_icon(egui::IconData {
                rgba: cloud.rgba(128),
                width: 128,
                height: 128,
            }),
        ..Default::default()
    };
    let end = eframe::run_native(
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
            let on: tray::OnEvent = Arc::new(move |e| {
                let _ = send.send(e);
                poke();
            });
            let tray = tray::Tray::new(look, on, hidden);
            // without a tray there would be no way in
            let hide = hidden && tray.is_some();
            let mut gui = ui::Gui::new(env, wake, recv).with_tray(tray);
            #[cfg(any(test, debug_assertions))]
            if demo {
                gui.start_demo(false)
            }
            if !demo {
                gui.connect()
            }
            gui.hide_frames = if hide { 3 } else { 0 };
            gui.visible = !hide;
            if hidden && !hide {
                cc.egui_ctx
                    .send_viewport_cmd(egui::ViewportCommand::Visible(true))
            }
            // For pictures, for example GOSYNC_SHOW="settings dark"
            #[cfg(debug_assertions)]
            for word in std::env::var("GOSYNC_SHOW")
                .unwrap_or_default()
                .split_whitespace()
            {
                #[cfg(debug_assertions)]
                if let Some(s) = scene::Scene::parse(word) {
                    gui.leave_demo();
                    gui.worker = Some(worker::Worker::scene(s));
                }
                if let Some(n) = word.strip_prefix("step") {
                    gui.show_step(n.parse().unwrap_or(1))
                }
                if let Some(folder) = word.strip_prefix("in:") {
                    gui.where_to = folder.into()
                }
                match word {
                    "folders" => gui.page = ui::Page::Folders,
                    "account" => gui.page = ui::Page::Account,
                    "settings" => gui.page = ui::Page::Settings,
                    "key" => gui.own_key = true,
                    "choose" => gui.choose_file(),
                    "enable" => gui.show_step_three(false),
                    "enabling" => gui.show_step_three(true),
                    "signin" => gui.sign_in_button(),
                    // with --demo: looks like the real thing
                    "real" => gui.demo_home = None,
                    "dark" => cc.egui_ctx.set_theme(egui::Theme::Dark),
                    "light" => cc.egui_ctx.set_theme(egui::Theme::Light),
                    "delete" => gui
                        .w()
                        .send(worker::Cmd::Demo(demo::DemoOp::DeleteMany)),
                    "conflict" => {
                        gui.w().send(worker::Cmd::Demo(demo::DemoOp::Conflict))
                    }
                    "offline" => gui
                        .w()
                        .send(worker::Cmd::Demo(demo::DemoOp::Connection)),
                    _ => {}
                }
            }
            Ok(Box::new(gui))
        }),
    );
    #[cfg(all(unix, not(target_os = "macos")))]
    if let Err(e) = &end {
        needs::say(&needs::failed(&e.to_string()));
        std::process::exit(1);
    }
    if let (true, Ok(program)) = (START_AGAIN.load(Relaxed), program) {
        use std::os::unix::process::CommandExt;
        drop(lock);
        let mut c = std::process::Command::new(program);
        if HIDDEN.load(Relaxed) {
            c.arg("--hidden");
        }
        let e = c.exec();
        eprintln!("gosync: the new version does not start: {e}")
    }
    end
}

#[cfg(test)]
mod tests {
    /// Whoever looks at the README, the changelog or the program must find the
    /// same version. After a release, all three move on together.
    #[test]
    fn everything_names_the_same_version() {
        let version = env!("CARGO_PKG_VERSION");
        let readme = include_str!("../../../README.md").replace('\n', " ");
        let log = include_str!("../../../CHANGELOG.md");
        let mut heads = log.lines().filter_map(|l| l.strip_prefix("## "));
        let first = heads.next().expect("the changelog is empty");
        let (name, when) = first.split_once(" (").expect("a date");
        assert_eq!(name, version, "the first entry of the changelog");

        let coming = when == "not released yet)";
        let newest = if coming {
            let last = heads.next().expect("a released version");
            assert!(!last.contains("not released"), "{last}");
            last.split_once(" (").expect("a date").0
        } else {
            version
        };
        let newest = format!("The newest release is **{newest}**.");
        assert!(readme.contains(&newest), "the README lacks: {newest}");
        let next = format!("`master` is the coming **{version}**");
        assert_eq!(readme.contains(&next), coming, "in the README: {next}");
        assert_eq!(readme.contains("`master` is the coming"), coming);

        assert!(super::VERSION.starts_with(version));
        assert_eq!(super::VERSION.contains("not released"), coming);
    }
}
