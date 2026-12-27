// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! GoSync keeps a folder on this computer and a Google Drive in step.
//!
//! This is the program itself: it reads the command line and opens the window.
//! The syncing is done by the crate `gosync_core`, and `gosync_google` talks to
//! Google.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod art;
mod browser;
mod chooser;
#[cfg(unix)]
mod control;
#[cfg(any(test, debug_assertions))]
mod demo;
mod drives;
#[cfg(unix)]
mod headless;
mod icons;
#[cfg(all(unix, not(target_os = "macos")))]
mod needs;
#[cfg(debug_assertions)]
mod scene;
#[cfg(test)]
#[path = "../../gosync-google/tests/server/mod.rs"]
mod server;
mod settings;
mod theme;
mod transfer;
mod tray;
mod tree;
mod ui;
mod usage;
mod welcome;
mod wizard;
mod worker;

use eframe::egui;
use std::sync::mpsc::channel;
use std::sync::{Arc, OnceLock};

pub const USAGE: &str = "usage: gosync [--hidden]              the window
  --hidden    start in the tray
  --version   which version this is

without a window:
  gosync login [--key FILE]             sign in, with a browser on any computer
  gosync setup                          choose what to sync, and how
  gosync --headless                     sync until stopped
  gosync status [--watch | --json]      what is going on
  gosync pause | resume | sync | stop
  gosync folders [add | remove PATH]    show or change what is synced
  gosync limit [down | up SPEED]        slow it down: 500K, 2M or off
  gosync limit files NUMBER             downloads at the same time, 1 to 10
  gosync deletions [allow | restore]    a large deletion that waits for you
  gosync log                            the latest changes
  gosync logout                         sign out; synced files stay";

/// For example "1.0.0-alpha.3", or "1.0.0-alpha.3, not released, 1a2b3c4".
/// See build.rs.
pub const VERSION: &str = env!("GOSYNC_VERSION");

/// The demo is for testing GoSync, so only debug builds have it.
const DEMO: bool = cfg!(debug_assertions);

/// Opens the window, or does what the command line says.
fn main() -> eframe::Result {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args == ["--version"] {
        println!("GoSync {VERSION}");
        return Ok(());
    }
    #[cfg(unix)]
    if let Some(code) = headless::command(&args) {
        std::process::exit(code)
    }
    if let Some(bad) = args
        .iter()
        .find(|a| *a != "--hidden" && !(DEMO && *a == "--demo"))
    {
        eprintln!("gosync: unknown option {bad}\n{USAGE}");
        std::process::exit(2);
    }
    let on = |name: &str| args.iter().any(|a| a == name);
    let (hidden, demo) = (on("--hidden"), DEMO && on("--demo"));
    let env = settings::Env::real();
    // The demo touches nothing real, so it may run next to the real thing.
    let _lock = match if demo { Ok(None) } else { env.lock() } {
        Ok(None) if !demo => {
            // Started again, for example from the menu: show the window that is
            // there already.
            #[cfg(unix)]
            if control::call(&env, &["show"])
                .is_ok_and(|a| a.get("error").is_none())
            {
                return Ok(());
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
    #[cfg(unix)]
    let control = if demo {
        None
    } else {
        control::Control::open(&env, true)
            .map_err(|e| eprintln!("gosync: {e}"))
            .ok()
    };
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
            #[cfg(unix)]
            if let Some(c) = &control {
                let (open, quit) = (on.clone(), on.clone());
                *c.show.lock().unwrap() =
                    Some(Box::new(move || open(tray::TrayEvent::Open)));
                *c.quit.lock().unwrap() =
                    Some(Box::new(move || quit(tray::TrayEvent::Quit)));
            }
            let tray = tray::Tray::new(look, on, hidden);
            // without a tray there would be no way in
            let hide = hidden && tray.is_some();
            let saved = env.load_settings();
            if let Some(t) =
                settings::THEMES.iter().find(|t| t.1 == saved.theme)
            {
                cc.egui_ctx.set_theme(t.0)
            }
            let mut gui = ui::Gui::new(env, wake, recv).with_tray(tray);
            #[cfg(unix)]
            {
                gui.control = control;
            }
            #[cfg(any(test, debug_assertions))]
            if demo {
                gui.start_demo(false)
            }
            if !demo {
                gui.resume()
            }
            gui.hide_frames = if hide { 3 } else { 0 };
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
