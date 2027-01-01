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
mod question;
#[cfg(test)]
#[path = "../../gosync-google/tests/server/mod.rs"]
mod server;
#[cfg(test)]
#[path = "../../gosync-onedrive/tests/server/mod.rs"]
mod server_onedrive;
mod sides;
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
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{channel, sync_channel};
use std::sync::{Arc, Mutex};

use gosync_service::USAGE;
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
    // Rings when there is something to do. A window has its own bell.
    let (ring, woken) = sync_channel(1);
    let shown: Arc<Mutex<Option<egui::Context>>> = Default::default();
    let bell = shown.clone();
    let wake: worker::Wake = Arc::new(move || {
        let _ = ring.try_send(());
        let window = bell.lock().unwrap().clone();
        if let Some(c) = window {
            c.request_repaint()
        }
    });
    let make = move || new_gui(env, wake, hidden, demo);
    let (mut make, gui) = (Some(make), Rc::new(RefCell::new(None)));
    let no_hiding = no_hiding();
    if hidden && no_hiding {
        // It would be seen. So there is none, until somebody wants it.
        let mut g = make.take().unwrap()();
        g.background(&woken);
        *gui.borrow_mut() = Some(g)
    }
    let end = loop {
        if gui.borrow().as_ref().is_some_and(|g| g.ends()) {
            break Ok(());
        }
        let (make, gui2, shown2) = (make.take(), gui.clone(), shown.clone());
        let end = eframe::run_native(
            "GoSync",
            options(!hidden || no_hiding),
            Box::new(move |cc| {
                let ctx = &cc.egui_ctx;
                theme::setup(ctx);
                *shown2.lock().unwrap() = Some(ctx.clone());
                if let Some(make) = make {
                    let gui = make();
                    if hidden && gui.visible {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(
                            true,
                        ))
                    }
                    #[cfg(debug_assertions)]
                    let gui = show_for_picture(gui, ctx);
                    *gui2.borrow_mut() = Some(gui)
                }
                Ok(Box::new(Window(gui2)))
            }),
        );
        *shown.lock().unwrap() = None;
        let mut gui = gui.borrow_mut();
        match gui.as_mut().filter(|g| end.is_ok() && g.only_tray()) {
            Some(g) => g.background(&woken),
            None => break end,
        }
    };
    drop(gui);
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

/// What is on the screen. The rest of it lives longer than that, if the window
/// is closed and only the icon in the tray stays.
struct Window(Rc<RefCell<Option<ui::Gui>>>);

impl eframe::App for Window {
    /// Also runs while the window is hidden.
    fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        if let Some(g) = &mut *self.0.borrow_mut() {
            g.step(ctx)
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        if let Some(g) = &mut *self.0.borrow_mut() {
            g.draw(ui)
        }
    }
}

fn options(visible: bool) -> eframe::NativeOptions {
    eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("GoSync")
            .with_app_id("gosync")
            .with_visible(visible)
            .with_inner_size([860.0, 640.0])
            .with_min_inner_size([700.0, 460.0])
            .with_icon(egui::IconData {
                rgba: art::Logo::load().rgba(128),
                width: 128,
                height: 128,
            }),
        ..Default::default()
    }
}

/// Whether the window will be one of Wayland, where a program cannot hide it.
/// winit decides in the same way.
fn no_hiding() -> bool {
    let set = |name| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    cfg!(all(unix, not(target_os = "macos")))
        && (set("WAYLAND_DISPLAY") || set("WAYLAND_SOCKET"))
}

/// The tray icon, and what the window shows. Connects to gosyncd.
fn new_gui(
    env: settings::Env,
    wake: worker::Wake,
    hidden: bool,
    demo: bool,
) -> ui::Gui {
    let (send, recv) = channel();
    let poke = wake.clone();
    let look = tray::Look {
        phase: worker::Phase::Idle,
        attention: false,
        text: String::new(),
        both: false,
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
    gui.no_hiding = no_hiding();
    gui.hide_frames = if hide && !gui.no_hiding { 3 } else { 0 };
    gui.visible = !hide;
    gui
}

/// For pictures, for example GOSYNC_SHOW="settings dark"
#[cfg(debug_assertions)]
fn show_for_picture(mut gui: ui::Gui, ctx: &egui::Context) -> ui::Gui {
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
            // Files on demand, with one folder that is always here.
            "demand" => {
                let mut v = gui.w().view();
                (v.on_demand, v.shown) = (true, true);
                let at = v.folders.iter().map(|f| f.path.clone());
                let one = at.skip(1).find(|p| !p.contains('/'));
                v.kept_paths = one.into_iter().collect()
            }
            "choose" => gui.choose_file(),
            "enable" => gui.show_step_three(false),
            "enabling" => gui.show_step_three(true),
            "signin" => gui.sign_in_button(Default::default()),
            // The same picture with the words for OneDrive.
            "onedrive" => {
                let mut v = gui.w().view();
                v.cloud = gosync_service::cloud::Cloud::OneDrive;
                v.folder = "/home/john/OneDrive".into();
            }
            "signin-onedrive" => {
                gui.sign_in_button(gosync_service::cloud::Cloud::OneDrive)
            }
            // Google Drive and OneDrive, and only the way there.
            "both" => gui.show_both(true),
            "one" => gui.show_both(false),
            "other" => gui.turn(),
            "adding" => {
                gui.show_both(false);
                gui.adding = true;
                gui.turn()
            }
            // with --demo: looks like the real thing
            "real" => gui.demo_home = None,
            "dark" => ctx.set_theme(egui::Theme::Dark),
            "light" => ctx.set_theme(egui::Theme::Light),
            "delete" => {
                gui.w().send(worker::Cmd::Demo(demo::DemoOp::DeleteMany))
            }
            "conflict" => {
                gui.w().send(worker::Cmd::Demo(demo::DemoOp::Conflict))
            }
            "offline" => {
                gui.w().send(worker::Cmd::Demo(demo::DemoOp::Connection))
            }
            _ => {}
        }
    }
    gui
}
