// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The window: a sidebar and four pages.

use crate::art::Logo;
use crate::icons::{self, Icon};
use crate::sides::{together, Side, BOTH};
use crate::theme::*;
use crate::to_send::{self, Answer};
use crate::transfer::{
    self, activity_row, current_row, limit_words, overall, sign_colour,
    summary, Speed,
};
use crate::tray::{Look, Tray, TrayEvent};
use crate::tree::{folder_tree, Offline};
use crate::welcome::{DriveOff, Signing};
use eframe::egui::{self, *};
use gosync_core::{Action, Deletes, Mode};
use gosync_service::cloud::Cloud;
#[cfg(any(test, debug_assertions))]
use gosync_service::demo::{DemoOp, OPS};
use gosync_service::mirror::Far;
use gosync_service::settings::{Env, MONTHS, MOST_LANES};
pub use gosync_service::words::*;
use gosync_service::worker::{describe, Cmd, Phase, Wake, Worker};
use std::collections::HashSet;
#[cfg(any(test, debug_assertions))]
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A button that has just moved to another place does not count yet.
const STEADY: Duration = Duration::from_millis(500);

/// The pages in the sidebar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Status,
    Folders,
    Account,
    Settings,
}

/// The sidebar, from top to bottom.
const PAGES: &[(Page, Icon, &str)] = &[
    (Page::Status, Icon::Cloud, "Status"),
    (Page::Folders, Icon::Folder, "What to sync?"),
    (Page::Account, Icon::Person, "Account"),
    (Page::Settings, Icon::Sliders, "Settings"),
];

/// The window and everything it remembers between two frames.
pub struct Gui {
    /// None until the user has signed in or started the demo.
    pub worker: Option<Worker>,
    /// The connection to gosyncd, which does the work. None in the demo.
    pub far: Option<Far>,
    /// The drive that is not shown now, if this GoSync can have two.
    pub other: Option<Side>,
    /// The user is about to sign in to a second drive.
    pub adding: bool,
    /// The drive to show from the next picture on. Not in the middle of one.
    pub next: Option<Cloud>,
    /// Where files and services are.
    pub env: Env,
    /// Draws the window again when a thread has news.
    pub wake: Wake,
    /// A sign-in that is waiting for the browser.
    pub signing: Option<Signing>,
    /// Signed in, but Google Drive is not switched on for the key.
    pub drive_off: Option<DriveOff>,
    /// The dialog for the key file, while it is open.
    pub chooser: Option<crate::chooser::Chooser>,
    /// Whether it was syncing in the last picture, and since when. The buttons
    /// stand at other places then.
    pub syncing: (bool, Option<Instant>),
    /// The last question about sending that was answered here.
    pub answered: usize,
    /// The last of the other questions.
    pub said: usize,
    /// Shown in a card until the user presses OK.
    pub problem: String,
    /// On the page for the user's own Google key.
    pub own_key: bool,
    /// When Google's page for making a key was opened. A key file that is newer
    /// is taken without asking.
    pub key_wanted: Option<std::time::SystemTime>,
    /// The key files in the downloads, and when they were last looked for.
    pub key_files: Option<(Instant, Vec<crate::welcome::KeyFile>)>,
    /// The folder typed in before the first sync.
    pub where_to: String,
    /// Folders opened (or closed) in the tree.
    pub open: HashSet<String>,
    pub big_logo: Option<TextureHandle>,
    /// gosyncd is signing out.
    pub closing: Option<JoinHandle<()>>,
    /// The folder of the demo, while that is running.
    #[cfg(any(test, debug_assertions))]
    pub demo_home: Option<PathBuf>,
    /// Asking whether the user really wants to sign out.
    pub confirm_out: bool,
    /// The colours as gosyncd knows them. None: not heard yet.
    theme: Option<String>,
    /// What came out of a download or making room, up to this one, was read.
    pub read: Option<usize>,
    /// The notifications that were shown already.
    pub noted: Option<usize>,
    pub page: Page,
    events: Receiver<TrayEvent>,
    tray: Option<Tray>,
    /// Closing the window leaves the icon in the tray.
    stays: bool,
    /// On Wayland a program cannot hide its window. It has to close it, and to
    /// make a new one later. See `background`.
    pub no_hiding: bool,
    /// What the tray icon shows, to change it only when needed.
    look: Option<Look>,
    logo: Option<TextureHandle>,
    /// Of all transfers together.
    pub speed: Speed,
    /// Of each file that is on its way.
    pub speeds: std::collections::HashMap<String, Speed>,
    /// The profile picture, as a file and ready to draw.
    pub portrait: Option<(Arc<Vec<u8>>, Option<TextureHandle>)>,
    /// Ticks that have been changed but not applied yet.
    pub draft: Option<gosync_core::Picks>,
    /// The questions before the first sync.
    pub wizard: crate::wizard::Wizard,
    /// Closing the window now really ends the program.
    quitting: bool,
    /// Not only an icon in the tray.
    pub visible: bool,
    /// Frames left in which to hide the window: eframe always shows it after
    /// the first.
    pub hide_frames: u8,
}

/// Of the box with the recent activity, for a window of this height.
fn activity_height(window: f32) -> f32 {
    (window * 0.55).clamp(300.0, 560.0)
}

impl Gui {
    /// An empty window. `resume` or `start_demo` brings it to life.
    pub fn new(env: Env, wake: Wake, events: Receiver<TrayEvent>) -> Gui {
        Gui {
            worker: None,
            far: None,
            other: None,
            adding: false,
            next: None,
            env,
            wake,
            signing: None,
            drive_off: None,
            chooser: None,
            answered: 0,
            said: 0,
            syncing: (false, None),
            problem: String::new(),
            own_key: false,
            key_files: None,
            key_wanted: None,
            where_to: String::new(),
            open: HashSet::new(),
            big_logo: None,
            closing: None,
            #[cfg(any(test, debug_assertions))]
            demo_home: None,
            confirm_out: false,
            theme: None,
            read: None,
            noted: None,
            page: Page::Status,
            events,
            tray: None,
            stays: false,
            no_hiding: false,
            look: None,
            logo: None,
            draft: None,
            wizard: Default::default(),
            speed: Speed::default(),
            speeds: Default::default(),
            portrait: None,
            quitting: false,
            visible: true,
            hide_frames: 0,
        }
    }

    /// Connects to gosyncd, and starts it if it is not running.
    pub fn connect(&mut self) {
        self.far = Some(Far::new(self.env.clone(), self.wake.clone()));
        self.connect_other()
    }

    /// Starts the pretend Drive, in a temporary folder.
    #[cfg(any(test, debug_assertions))]
    pub fn start_demo(&mut self, quick: bool) {
        let home = std::env::temp_dir()
            .join(format!("gosync-demo-{}", std::process::id()));
        let drive = gosync_service::demo::drive();
        if quick {
            drive.d().delay = Duration::from_millis(1)
        }
        self.worker =
            Some(Worker::demo(drive, home.clone(), self.wake.clone()));
        self.demo_home = Some(home);
        self.page = Page::Status;
    }

    /// Ends the demo and removes its files.
    #[cfg(any(test, debug_assertions))]
    pub fn leave_demo(&mut self) {
        if let Some(home) = self.demo_home.take() {
            self.worker = None;
            // only the demo's own made-up files
            let _ = std::fs::remove_dir_all(home);
        }
    }

    /// Forgets the account. The synced files stay where they are.
    pub fn sign_out(&mut self) {
        let Some(far) = &self.far else { return };
        let (leave, wake) = (far.sign_out(&self.env), self.wake.clone());
        self.closing = Some(std::thread::spawn(move || {
            leave(); // waits until a transfer has been broken off
            wake();
        }));
        self.page = Page::Status;
        self.nobody()
    }

    /// Nobody is signed in any more: back to the first page.
    fn nobody(&mut self) {
        self.worker = None;
        self.draft = None;
        self.wizard = Default::default();
        self.where_to.clear();
        self.noted = None;
        self.confirm_out = false
    }

    /// The worker, on pages that are only shown when there is one.
    pub fn w(&self) -> &Worker {
        self.worker
            .as_ref()
            .expect("only pages with a worker ask for it")
    }

    /// Catches up with what gosyncd has told. Also runs while the window is
    /// hidden.
    pub fn follow(&mut self, ctx: &egui::Context) {
        self.follow_side(ctx, true);
        self.follow_other(ctx)
    }

    /// The same for one of the drives. `shown`: it is the one in the window.
    pub fn follow_side(&mut self, ctx: &egui::Context, shown: bool) {
        if self.closing.as_ref().is_some_and(|c| c.is_finished()) {
            self.closing = None
        }
        self.notify();
        let Some(far) = &self.far else { return };
        let mut o = far.out();
        if !o.problem.is_empty() {
            self.problem = std::mem::take(&mut o.problem)
        }
        if std::mem::take(&mut o.open) {
            self.visible = true;
            to_front(ctx)
        }
        if o.outdated && !self.quitting {
            crate::HIDDEN.store(!self.visible, Relaxed);
            crate::START_AGAIN.store(true, Relaxed);
            self.quitting = true;
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        // One window has one set of colours. gosyncd keeps them for both.
        if o.seen && shown {
            // Changed here, or by another window before this one.
            let now = ctx.options(|o| o.theme_preference);
            let name =
                THEMES.iter().find(|t| t.0 == now).map_or("system", |t| t.1);
            if self.theme.as_ref() != Some(&o.beside.theme) {
                let t = THEMES.iter().find(|t| t.1 == o.beside.theme);
                ctx.set_theme(t.map_or(ThemePreference::System, |t| t.0));
                self.theme = Some(o.beside.theme.clone())
            } else if self.theme.as_deref() != Some(name) {
                self.theme = Some(name.into());
                o.beside.theme = name.into();
                far.handle().send(Cmd::Looks {
                    theme: name.into(),
                    browser: o.beside.browser.clone(),
                })
            }
        }
        #[cfg(any(test, debug_assertions))]
        if self.demo_home.is_some() {
            return;
        }
        let signed = o.signed && self.closing.is_none();
        drop(o);
        if signed && self.worker.is_none() {
            self.worker = Some(Worker::far(far.handle()));
            if shown {
                self.adding = false
            }
        } else if !signed && self.worker.is_some() {
            if shown {
                self.page = Page::Status
            }
            self.nobody()
        }
    }

    /// Shows a notification on the desktop, once.
    fn notify(&mut self) {
        let Some(w) = &self.worker else { return };
        let note = w.view().note.clone();
        let n = note.as_ref().map_or(0, |n| n.0);
        // The first look only counts: those were shown before, or are too old.
        if let Some((_, kind, text)) =
            note.filter(|_| self.noted.is_some_and(|m| n > m))
        {
            let text = match self.both() {
                true => format!("{}: {text}", self.env.cloud.name()),
                false => text,
            };
            if !cfg!(test) {
                crate::note::tell(kind, &text)
            }
        }
        let first = self.noted.is_none() && self.far.is_some();
        // Before gosyncd has told anything, there is nothing to count.
        if !first || self.far.as_ref().is_some_and(|f| f.out().seen) {
            self.noted = Some(n)
        }
    }

    /// Adds the tray icon, if this desktop has a tray.
    pub fn with_tray(mut self, tray: Option<Tray>) -> Gui {
        self.stays = tray.is_some();
        self.tray = tray;
        self
    }

    /// The window is closed, and only the icon in the tray is left.
    pub fn only_tray(&self) -> bool {
        self.stays && !self.visible && !self.quitting
    }

    /// The program was asked to end, and not only its window.
    pub fn ends(&self) -> bool {
        self.quitting
    }

    /// Without a window, until somebody wants to see it again, or the end.
    /// `woken` hears whenever there is something to do.
    pub fn background(&mut self, woken: &Receiver<()>) {
        let ctx = egui::Context::default();
        while self.only_tray() {
            self.step(&ctx);
            if self.only_tray() {
                let _ = woken.recv_timeout(Duration::from_secs(10));
            }
        }
        // What belonged to the old window.
        (self.logo, self.big_logo, self.portrait) = (None, None, None);
        self.theme = None
    }

    /// Opens the synced folder in the file manager.
    fn open_folder(&self) {
        let _ = open::that_detached(self.w().view().folder.clone());
    }

    /// Draws one frame: the welcome, the first choices, or the sidebar and a
    /// page.
    pub fn draw(&mut self, ui: &mut Ui) {
        self.pages(ui);
        self.ask_to_send(ui.ctx());
        self.ask(ui.ctx());
        if let Some(c) = self.next.take() {
            self.turn_to(c);
            ui.ctx().request_repaint()
        }
        // eframe leaves links alone unless it brings its own way to open them.
        ui.ctx().output_mut(|o| {
            o.commands.retain(|c| match c {
                OutputCommand::OpenUrl(link) => {
                    (self.env.open)(&link.url);
                    false
                }
                _ => true,
            })
        });
    }

    fn pages(&mut self, ui: &mut Ui) {
        self.poll_sign_in(ui.ctx());
        let p = pal(ui);
        if self.far.is_some() && !self.is_demo() {
            let (lost, seen) = {
                let o = self.far.as_ref().expect("just checked").out();
                (o.lost.clone(), o.seen)
            };
            if lost.is_some() || !seen {
                CentralPanel::default()
                    .frame(Frame::new().fill(p.back).inner_margin(26))
                    .show(ui, |ui| self.no_gosyncd(ui, lost));
                return;
            }
        }
        let ready = self.worker.as_ref().map(|w| w.view().ready);
        if ready == Some(false) && !self.own_key {
            CentralPanel::default()
                .frame(Frame::new().fill(p.back))
                .show(ui, |ui| {
                    if self.other_used() {
                        let at = ui.max_rect().min + vec2(14.0, 12.0);
                        let room = Rect::from_min_size(at, vec2(300.0, 30.0));
                        let room = UiBuilder::new().max_rect(room);
                        ui.scope_builder(room, |ui| self.back_button(ui));
                    }
                    if self.worker.is_some() {
                        self.wizard(ui)
                    }
                });
            return;
        }
        if ready == Some(true) {
            self.end_wizard()
        }
        if ready.is_none() || self.own_key {
            CentralPanel::default()
                .frame(Frame::new().fill(p.back))
                .show(ui, |ui| {
                    ScrollArea::vertical()
                        .id_salt("start")
                        .auto_shrink(false)
                        .show(ui, |ui| {
                            let side = ((ui.available_width() - 720.0) / 2.0)
                                .max(26.0);
                            Frame::new()
                                .inner_margin(Margin::symmetric(side as i8, 28))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    if self.own_key {
                                        self.own_key_page(ui)
                                    } else {
                                        self.welcome(ui)
                                    }
                                });
                        });
                });
            return;
        }
        Panel::left("side")
            .exact_size(204.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(Frame::new().fill(p.side).inner_margin(14))
            .show(ui, |ui| self.sidebar(ui));
        CentralPanel::default()
            .frame(Frame::new().fill(p.back))
            .show(ui, |ui| {
                ScrollArea::vertical()
                    .id_salt(self.page as u8)
                    .auto_shrink(false)
                    .show(ui, |ui| {
                        Frame::new()
                            .inner_margin(Margin::symmetric(26, 22))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.spacing_mut().item_spacing.y = 12.0;
                                match self.page {
                                    Page::Status => self.status(ui),
                                    Page::Folders => self.folders(ui),
                                    Page::Account => self.account(ui),
                                    Page::Settings => self.settings(ui),
                                }
                            });
                    });
            });
    }

    fn is_demo(&self) -> bool {
        #[cfg(any(test, debug_assertions))]
        return self.demo_home.is_some();
        #[cfg(not(any(test, debug_assertions)))]
        false
    }

    /// There is nothing to show without gosyncd.
    fn no_gosyncd(&mut self, ui: &mut Ui, why: Option<String>) {
        let Some(why) = why else {
            ui.centered_and_justified(|ui| ui.spinner());
            return;
        };
        card(ui, |ui| {
            heading(ui, "GoSync is not running in the background");
            dim(ui, why);
            dim(ui, "Nothing is synced until it runs again.");
            if primary(ui, "Start it").clicked() {
                // There is one gosyncd for both drives.
                for _ in BOTH {
                    if let Some(f) = &self.far {
                        f.start()
                    }
                    self.turn()
                }
            }
        });
    }

    /// The logo, the pages, and who is signed in.
    fn sidebar(&mut self, ui: &mut Ui) {
        let p = pal(ui);
        let logo = self
            .logo
            .get_or_insert_with(|| {
                ui.ctx().load_texture(
                    "logo",
                    Logo::load().image(96),
                    TextureOptions::LINEAR,
                )
            })
            .id();
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.image((logo, vec2(46.0, 46.0)));
            ui.label(RichText::new("GoSync").font(bold(22.0)).color(p.text));
        });
        ui.add_space(14.0);
        self.drive_tabs(ui);
        ui.spacing_mut().item_spacing.y = 4.0;
        let alerts = {
            let v = self.w().view();
            v.issues.len() + v.held.len().min(1)
        };
        for (page, icon, name) in PAGES {
            // Drawn by hand. `widget_info` tells screen readers what it is.
            let (r, resp) = ui.allocate_exact_size(
                vec2(ui.available_width(), 40.0),
                Sense::click(),
            );
            resp.widget_info(|| {
                WidgetInfo::selected(Role::Tab, true, self.page == *page, *name)
            });
            let on = self.page == *page;
            let fill = if on {
                p.soft
            } else if resp.hovered() {
                p.line.gamma_multiply(0.6)
            } else {
                Color32::TRANSPARENT
            };
            ui.painter().rect_filled(r, 10.0, fill);
            if resp.has_focus() {
                ui.painter().rect_stroke(
                    r,
                    10.0,
                    Stroke::new(1.5, p.accent),
                    StrokeKind::Inside,
                );
            }
            let ink = if on { p.accent } else { p.text };
            icons::draw(
                ui.painter(),
                r.left_center() + vec2(22.0, 0.0),
                19.0,
                *icon,
                ink,
            );
            let font = if on {
                bold(14.5)
            } else {
                FontId::proportional(14.5)
            };
            ui.painter().text(
                r.left_center() + vec2(42.0, 0.0),
                Align2::LEFT_CENTER,
                name,
                font,
                ink,
            );
            // A red dot with the number of things to look at.
            if *page == Page::Status && alerts > 0 {
                let c = r.right_center() - vec2(18.0, 0.0);
                ui.painter().circle_filled(
                    c,
                    10.0,
                    Color32::from_rgb(0xB9, 0x1C, 0x1C),
                );
                ui.painter().text(
                    c,
                    Align2::CENTER_CENTER,
                    alerts,
                    bold(11.0),
                    Color32::WHITE,
                );
            }
            if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                self.page = *page;
            }
        }
        ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
            #[cfg(any(test, debug_assertions))]
            if self.demo_home.is_some() {
                return self.demo_corner(ui);
            }
            let other = self.other_version();
            version_line(ui, other.as_deref());
            ui.add_space(6.0);
            let email = self.w().view().about.email.clone();
            ui.add(
                Label::new(
                    RichText::new(&email).font(bold(13.0)).color(p.text),
                )
                .truncate(),
            )
            .on_hover_text(&email);
            ui.label(RichText::new("Signed in as").size(12.0).color(p.dim));
            ui.add_space(8.0);
            self.add_button(ui);
        });
    }

    /// The version of a gosyncd that an update has not reached.
    fn other_version(&self) -> Option<String> {
        self.far.as_ref()?.out().other.clone()
    }

    /// Says in the sidebar that this is only the demo.
    #[cfg(any(test, debug_assertions))]
    fn demo_corner(&mut self, ui: &mut Ui) {
        let p = pal(ui);
        if ui.button("Leave the demo").clicked() {
            return self.leave_demo();
        }
        ui.label(
            RichText::new("Pretend Drive, made-up files")
                .size(12.0)
                .color(p.dim),
        );
        Frame::new()
            .fill(p.accent.gamma_multiply(0.16))
            .corner_radius(6)
            .inner_margin(Margin::symmetric(8, 2))
            .show(ui, |ui| {
                ui.label(RichText::new("DEMO").font(bold(11.0)).color(p.accent))
            });
    }

    /// The large coloured card: the state, how far it is, and the main buttons.
    fn hero(&mut self, ui: &mut Ui) {
        let c = Color32::from_rgb;
        let (phase, waiting, progress, (head, mut sub), step) = {
            let v = self.w().view();
            (
                v.phase,
                !v.held.is_empty(),
                v.progress.as_ref().map(overall),
                headline(&v),
                v.progress.clone(),
            )
        };
        if let Some(s) = &step {
            sub = self.cloud().say(&summary(s, &self.speed))
        }
        let (from, to) = match phase {
            Phase::Paused | Phase::Offline => {
                (c(0x4B, 0x55, 0x63), c(0x6B, 0x72, 0x80))
            }
            Phase::Stuck | Phase::SignedOut => {
                (c(0x99, 0x1B, 0x1B), c(0xC5, 0x30, 0x30))
            }
            _ => (c(0xB8, 0x3A, 0x08), c(0xE8, 0x6A, 0x22)),
        };
        let (r, _) = ui.allocate_exact_size(
            vec2(ui.available_width(), 148.0),
            Sense::hover(),
        );
        gradient(ui.painter(), r, 18.0, from, to);
        // soft clouds in the corner
        let art = ui.painter().with_clip_rect(r);
        for (x, y, s) in [(-78.0, 16.0, 50.0), (-146.0, 30.0, 40.0)] {
            art.circle_filled(
                r.right_bottom() + vec2(x, y),
                s,
                Color32::from_white_alpha(16),
            );
        }
        let at = r.left_center() + vec2(68.0, 0.0);
        match phase {
            Phase::Syncing => {
                ring(
                    ui,
                    at,
                    38.0,
                    6.0,
                    progress,
                    Color32::from_white_alpha(55),
                    Color32::WHITE,
                );
                let text = progress.map_or(String::new(), transfer::percent);
                ui.painter().text(
                    at,
                    Align2::CENTER_CENTER,
                    text,
                    bold(17.0),
                    Color32::WHITE,
                );
            }
            _ => {
                ui.painter().circle_filled(
                    at,
                    41.0,
                    Color32::from_white_alpha(38),
                );
                let sign = match phase {
                    Phase::Paused => Icon::Pause,
                    Phase::Offline => Icon::NoSignal,
                    Phase::Stuck | Phase::SignedOut => Icon::Warn,
                    _ if waiting => Icon::Question,
                    _ => Icon::Check,
                };
                icons::draw(ui.painter(), at, 42.0, sign, Color32::WHITE);
            }
        }
        let text = Rect::from_min_max(
            pos2(r.left() + 132.0, r.top() + 26.0),
            r.right_bottom() - vec2(20.0, 12.0),
        );
        let mut inner = ui.new_child(UiBuilder::new().max_rect(text));
        {
            let ui = &mut inner;
            ui.spacing_mut().item_spacing.y = 3.0;
            ui.add(
                Label::new(
                    RichText::new(head).font(bold(22.0)).color(Color32::WHITE),
                )
                .truncate(),
            );
            ui.add(
                Label::new(
                    RichText::new(sub).color(Color32::from_white_alpha(235)),
                )
                .truncate(),
            );
            ui.add_space(9.0);
            ui.horizontal(|ui| {
                if phase == Phase::SignedOut {
                    if on_colour(ui, "Sign in", true).clicked() {
                        self.sign_in_button(self.cloud())
                    }
                    let key = self.cloud() == Cloud::Google;
                    if key && on_colour(ui, "Use another key", false).clicked()
                    {
                        self.own_key = true
                    }
                } else if self.w().paused() {
                    if on_colour(ui, "Start syncing", true).clicked() {
                        self.w().pause(false)
                    }
                } else {
                    if phase != Phase::Syncing
                        && on_colour(ui, "Sync now", true).clicked()
                    {
                        self.w().sync_now()
                    }
                    // It takes the place of "Sync now" when a sync starts by
                    // itself. A click that was meant for that one must not stop
                    // everything.
                    let now = phase == Phase::Syncing;
                    if self.syncing.0 != now {
                        self.syncing = (now, Some(Instant::now()))
                    }
                    let steady =
                        self.syncing.1.is_none_or(|t| t.elapsed() >= STEADY);
                    if on_colour(ui, "Stop syncing", now).clicked() && steady {
                        self.w().pause(true)
                    }
                }
                if on_colour(ui, "Open folder", false).clicked() {
                    self.open_folder()
                }
            });
        }
    }

    /// The first page.
    fn status(&mut self, ui: &mut Ui) {
        let p = pal(ui);
        // Of the pass, and files on demand that somebody has opened.
        let (rows, traffic) = {
            let v = self.w().view();
            let of_pass = v.progress.iter().flat_map(|s| s.rows.clone());
            let rows: Vec<_> = of_pass.chain(v.arriving.clone()).collect();
            (rows, v.traffic.load(Relaxed))
        };
        if !rows.is_empty() {
            let now = Instant::now();
            self.speed.add(now, traffic);
            self.speeds
                .retain(|path, _| rows.iter().any(|r| r.path == *path));
            for r in &rows {
                self.speeds
                    .entry(r.path.clone())
                    .or_default()
                    .add(now, r.moved())
            }
            ui.ctx().request_repaint_after(Duration::from_millis(250));
        }
        self.hero(ui);
        self.signing_card(ui);
        self.problem_card(ui);
        // A large deletion waits for an answer.
        let held = self.w().view().held.clone();
        if !held.is_empty() {
            card(ui, |ui| {
                let here = held
                    .iter()
                    .filter(|a| matches!(a, Action::TrashLocal { .. }))
                    .count();
                let gone_from = if here == held.len() {
                    "Drive"
                } else if here == 0 {
                    "this computer"
                } else {
                    "one side"
                };
                ui.horizontal(|ui| {
                    badge(ui, Icon::Trash, p.red, 40.0);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        heading(
                            ui,
                            &format!(
                                "Delete {}?",
                                count(held.len(), "item", "items")
                            ),
                        );
                        dim(
                            ui,
                            format!(
                                "They are gone from {gone_from}. That is a lot \
                                    at once, so GoSync is asking first."
                            ),
                        );
                    });
                });
                CollapsingHeader::new("Show them").show(ui, |ui| {
                    ScrollArea::vertical().max_height(120.0).show(ui, |ui| {
                        for a in &held {
                            if let Some((_, _, path)) = describe(a) {
                                dim(ui, path)
                            }
                        }
                    });
                });
                ui.horizontal(|ui| {
                    if primary(ui, "Bring them back").clicked() {
                        self.w().send(Cmd::Deletes(Deletes::Restore))
                    }
                    if ui
                        .button(RichText::new("Delete them").color(p.red))
                        .clicked()
                    {
                        self.w().send(Cmd::Deletes(Deletes::Allow))
                    }
                    dim(ui, "Deleted items go to the trash");
                });
            });
        }
        let issues = self.w().view().issues.clone();
        if !issues.is_empty() {
            card(ui, |ui| {
                heading(ui, "Could not be synced");
                for i in &issues {
                    ui.horizontal_wrapped(|ui| {
                        badge(ui, Icon::Warn, p.amber, 26.0);
                        ui.label(i);
                    });
                }
            });
        }
        // Buttons that play the other side, only in the demo.
        #[cfg(any(test, debug_assertions))]
        if self.demo_home.is_some() {
            card(ui, |ui| {
                heading(ui, "Try it out");
                dim(
                    ui,
                    "These buttons act like someone using Drive. You can also \
                        change files in the folder yourself, then press \
                        Sync now.",
                );
                let offline = self.w().view().offline_demo;
                ui.horizontal_wrapped(|ui| {
                    for (op, name) in OPS {
                        let name = if *op == DemoOp::Connection && offline {
                            "Reconnect"
                        } else {
                            name
                        };
                        if ui.button(name).clicked() {
                            self.w().send(Cmd::Demo(*op))
                        }
                    }
                });
            })
        }
        let (about, usage) = {
            let v = self.w().view();
            (v.about.clone(), v.usage_now())
        };
        crate::usage::storage_card(ui, &about, &usage, self.cloud());
        card(ui, |ui| {
            heading(ui, "Recent activity");
            let v = self.w().view();
            if v.events.is_empty() && rows.is_empty() {
                dim(
                    ui,
                    "Files that are copied, moved or deleted show up here.",
                );
            }
            ui.spacing_mut().item_spacing.y = 7.0;
            if v.events.is_empty() && rows.is_empty() {
                return;
            }
            // Always the same size, however much happens. What is on its way
            // stays on top; the rest scrolls.
            let high = activity_height(ui.ctx().content_rect().height());
            ui.allocate_ui(vec2(ui.available_width(), high), |ui| {
                ui.set_min_height(high);
                for r in &rows {
                    current_row(ui, r, self.speeds.get(&r.path), v.cloud)
                }
                ScrollArea::vertical()
                    .id_salt("activity")
                    .max_height(ui.available_height())
                    .auto_shrink(false)
                    .show(ui, |ui| {
                        for e in &v.events {
                            let Some((sign, what, path)) = describe(&e.what)
                            else {
                                continue;
                            };
                            activity_row(
                                ui,
                                |ui| {
                                    badge(ui, sign, sign_colour(&p, sign), 34.0)
                                },
                                path,
                                &v.cloud.say(what),
                                false,
                                |ui| {
                                    ui.add_space(9.0);
                                    ui.label(
                                        RichText::new(ago(e
                                            .at
                                            .elapsed()
                                            .as_secs()))
                                        .size(12.0)
                                        .color(p.dim),
                                    );
                                },
                            );
                        }
                    });
            });
        });
    }

    /// The page with the folder tree. Nothing changes before "Apply".
    fn folders(&mut self, ui: &mut Ui) {
        title(
            ui,
            "What to sync?",
            "Tick a folder, or only some of the folders in it. Unticked ones \
                stop syncing; copies already on this computer are kept.",
        );
        let (folders, now, on_demand, kept, busy) = {
            let v = self.w().view();
            let on_demand = v.on_demand;
            let kept = v.kept_paths.clone();
            let busy = v.handling.is_some();
            (v.folders.clone(), v.picks.clone(), on_demand, kept, busy)
        };
        self.files_card(ui);
        let mut chosen = None;
        let mut draft = self.draft.take().unwrap_or_else(|| now.clone());
        card(ui, |ui| {
            if folders.len() < 2 {
                dim(
                    ui,
                    self.cloud().say(
                        "Your Drive folders show up here after the first \
                            sync.",
                    ),
                );
            }
            let (two_way, cloud) = {
                let v = self.w().view();
                (v.two_way, v.cloud)
            };
            let offline = on_demand.then_some(Offline {
                kept: &kept,
                busy,
                two_way,
                cloud,
                chosen: None,
            });
            let open = &mut self.open;
            chosen = folder_tree(ui, &folders, &mut draft, open, offline);
        });
        if let Some((how, path)) = chosen {
            let path = self.w().view().folder.join(path);
            self.w().files(how, vec![path])
        }
        let changed = draft != now;
        ui.horizontal(|ui| {
            ui.add_enabled_ui(changed, |ui| {
                if primary(ui, "Apply").clicked() {
                    self.w().send(Cmd::Pick(draft.clone()))
                }
                if ui.button("Undo").clicked() {
                    draft = now.clone()
                }
            });
            if !folders.is_empty() && !changed {
                dim(ui, "New folders inside a ticked folder are synced too")
            }
        });
        if draft != now {
            self.draft = Some(draft)
        }
    }

    /// How far a download or making room is, and what came out of it.
    fn files_card(&mut self, ui: &mut Ui) {
        let (now, done) = {
            let v = self.w().view();
            (v.handling.clone(), v.handled.clone())
        };
        let done = done.filter(|d| self.read != Some(d.0));
        if now.is_none() && done.is_none() {
            return;
        }
        card(ui, |ui| {
            if let Some((how, far)) = now {
                let what = match how.as_str() {
                    "free" => "Making room",
                    "unused" => "Making room",
                    "delete" => "Deleting",
                    "fetch" | "keep" => "Downloading",
                    _ => "One moment",
                };
                heading(ui, what);
                if far.of > 0 {
                    dim(
                        ui,
                        format!(
                            "{} of {}, {} of {}",
                            far.files,
                            count(far.of, "file", "files"),
                            size(far.bytes),
                            size(far.of_bytes)
                        ),
                    )
                }
            } else if let Some((n, done)) = done {
                ui.horizontal(|ui| {
                    let right = Layout::right_to_left(Align::Center);
                    ui.with_layout(right, |ui| {
                        if ui.button("OK").clicked() {
                            self.read = Some(n)
                        }
                        let left = Layout::left_to_right(Align::Center);
                        ui.with_layout(left, |ui| {
                            ui.add(Label::new(&done.text).wrap())
                        });
                    });
                });
                for (path, why) in done.skipped.iter().take(5) {
                    dim(ui, format!("Not done: {path}: {why}"))
                }
                if done.skipped.len() > 5 {
                    let more = done.skipped.len() - 5;
                    dim(ui, format!("and {}", count(more, "more", "more")))
                }
            }
        });
    }

    /// The profile picture, decoded once.
    fn portrait(
        &mut self,
        ctx: &egui::Context,
        file: &Arc<Vec<u8>>,
    ) -> Option<TextureId> {
        if file.is_empty() {
            return None;
        }
        if !self
            .portrait
            .as_ref()
            .is_some_and(|(f, _)| Arc::ptr_eq(f, file))
        {
            let mut reader =
                image::ImageReader::new(std::io::Cursor::new(&file[..]))
                    .with_guessed_format()
                    .ok()?;
            // The picture comes from outside, so do not trust its size.
            let mut limits = image::Limits::default();
            (limits.max_image_width, limits.max_image_height) =
                (Some(2000), Some(2000));
            reader.limits(limits);
            let texture = reader.decode().ok().map(|i| {
                let i = i.to_rgba8();
                let picture = ColorImage::from_rgba_unmultiplied(
                    [i.width() as usize, i.height() as usize],
                    i.as_raw(),
                );
                ctx.load_texture(
                    "portrait",
                    picture,
                    TextureOptions::LINEAR
                        .with_mipmap_mode(Some(TextureFilter::Linear)),
                )
            });
            self.portrait = Some((file.clone(), texture));
        }
        self.portrait.as_ref()?.1.as_ref().map(TextureHandle::id)
    }

    /// Whose drive it is.
    pub fn cloud(&self) -> Cloud {
        self.worker
            .as_ref()
            .map_or(self.env.cloud, |w| w.view().cloud)
    }

    /// The page about the account.
    fn account(&mut self, ui: &mut Ui) {
        let p = pal(ui);
        title(ui, "Account", "");
        self.signing_card(ui);
        self.problem_card(ui);
        let (about, usage, demo) = {
            let v = self.w().view();
            (v.about.clone(), v.usage_now(), v.is_demo())
        };
        card(ui, |ui| {
            ui.horizontal(|ui| {
                let (r, _) =
                    ui.allocate_exact_size(vec2(60.0, 60.0), Sense::hover());
                gradient(
                    ui.painter(),
                    r,
                    29.9,
                    Color32::from_rgb(0xB8, 0x3A, 0x08),
                    Color32::from_rgb(0xE8, 0x6A, 0x22),
                );
                if let Some(t) = self.portrait(ui.ctx(), &about.picture) {
                    Image::new((t, r.size())).corner_radius(30).paint_at(ui, r);
                } else {
                    let first = about
                        .name
                        .chars()
                        .next()
                        .unwrap_or('G')
                        .to_uppercase()
                        .to_string();
                    ui.painter().text(
                        r.center(),
                        Align2::CENTER_CENTER,
                        first,
                        bold(26.0),
                        Color32::WHITE,
                    );
                }
                ui.add_space(6.0);
                ui.vertical(|ui| {
                    ui.add_space(8.0);
                    ui.spacing_mut().item_spacing.y = 1.0;
                    ui.label(
                        RichText::new(&about.name)
                            .font(bold(18.0))
                            .color(p.text),
                    );
                    if demo {
                        dim(ui, "Not connected to Google")
                    } else {
                        ui.label(
                            RichText::new(&about.email)
                                .font(bold(15.0))
                                .color(p.text),
                        );
                    }
                });
            });
        });
        crate::usage::storage_card(ui, &about, &usage, self.cloud());
        let mut leave = false;
        let cloud = self.cloud();
        card(ui, |ui| {
            if demo {
                heading(ui, "Use your own Drive");
                dim(
                    ui,
                    "Everything in the demo is made up, and nothing leaves \
                        this computer.",
                );
                leave = primary(ui, "Leave the demo").clicked();
            } else if self.confirm_out {
                heading(ui, "Sign out?");
                dim(
                    ui,
                    cloud.say(
                        "Syncing stops. Your files stay on this computer and \
                            on Drive.",
                    ),
                );
                ui.horizontal(|ui| {
                    if primary(ui, "Yes, sign out").clicked() {
                        (leave, self.confirm_out) = (true, false)
                    }
                    if ui.button("Stay signed in").clicked() {
                        self.confirm_out = false
                    }
                });
            } else {
                heading(ui, &cloud.say("Google account"));
                dim(
                    ui,
                    "The sign-in is stored on this computer, readable only by \
                        you.",
                );
                if ui.button("Sign out").clicked() {
                    self.confirm_out = true
                }
            }
        });
        if leave {
            #[cfg(any(test, debug_assertions))]
            if demo {
                return self.leave_demo();
            }
            self.sign_out()
        }
    }

    /// The page with the settings. Every change counts at once.
    fn settings(&mut self, ui: &mut Ui) {
        let p = pal(ui);
        title(ui, "Settings", "");
        let cloud = self.cloud();

        /// A setting: its name, an explanation, and something to click.
        fn row(
            ui: &mut Ui,
            name: &str,
            about: &str,
            add: impl FnOnce(&mut Ui),
        ) {
            ui.horizontal(|ui| {
                let w = (ui.available_width() - 260.0).max(120.0);
                ui.allocate_ui_with_layout(
                    vec2(w, 44.0),
                    Layout::top_down(Align::LEFT),
                    |ui| {
                        ui.set_width(w);
                        ui.spacing_mut().item_spacing.y = 1.0;
                        heading(ui, name);
                        dim(ui, about);
                    },
                );
                ui.with_layout(Layout::right_to_left(Align::Center), add);
            });
        }
        let line = |ui: &mut Ui| {
            let (r, _) = ui.allocate_exact_size(
                vec2(ui.available_width(), 1.0),
                Sense::hover(),
            );
            ui.painter().rect_filled(r, 0.0, p.line);
        };
        card(ui, |ui| {
            let mut two = self.w().view().two_way;
            row(
                ui,
                "Direction",
                &cloud.say("Download only never changes anything on Drive."),
                |ui| {
                    if segments(
                        ui,
                        &mut two,
                        &[(false, "Download only"), (true, "Both ways")],
                    ) {
                        self.w().send(Cmd::Mode(if two {
                            Mode::TwoWay
                        } else {
                            Mode::DownloadOnly
                        }));
                    }
                },
            );
            line(ui);
            let mut every = self.w().view().every_min;
            row(
                ui,
                "Check for changes",
                &cloud.say("Drive and this computer are compared this often."),
                |ui| {
                    let name = |m: u64| {
                        if m == 60 {
                            "Every hour".into()
                        } else if m == 1 {
                            "Every minute".into()
                        } else {
                            format!("Every {m} minutes")
                        }
                    };
                    ComboBox::from_id_salt("every")
                        .width(160.0)
                        .selected_text(name(every))
                        .show_ui(ui, |ui| {
                            for m in [1, 5, 15, 30, 60] {
                                ui.selectable_value(&mut every, m, name(m));
                            }
                        });
                },
            );
            let was = self.w().view().every_min;
            if was != every {
                self.w().send(Cmd::Every(every))
            }
            line(ui);
            let folder = self.w().view().folder.display().to_string();
            row(ui, "Folder on this computer", &folder, |ui| {
                if ui.button("Open").clicked() {
                    self.open_folder()
                }
            });
            line(ui);
            let (mut on, leaving, trouble) = {
                let v = self.w().view();
                (v.on_demand, v.leaving, v.demand_trouble.clone())
            };
            let about = if leaving {
                "Downloading what is missing. Then it is off."
            } else {
                "See all files, and download them when you open them. Saves \
                    space on this computer."
            };
            row(ui, "Files on demand", about, |ui| {
                if switch(ui, &mut on, "Files on demand").clicked() {
                    self.w().send(Cmd::OnDemand(on))
                }
            });
            if !trouble.is_empty() {
                ui.add(Label::new(trouble).wrap().selectable(true));
            }
            if !on {
                return;
            }
            line(ui);
            let was = self.w().view().free_after;
            let mut after = was;
            let words = |n| match n {
                0 => months(n),
                n => format!("Not opened for {}", months(n)),
            };
            row(
                ui,
                "Free up space by itself",
                &cloud.say(
                    "Files that nobody opened for a while stay on Drive only. \
                        It counts since files on demand are on.",
                ),
                |ui| {
                    let list = ComboBox::from_id_salt("free after")
                        .width(200.0)
                        .selected_text(words(after))
                        .show_ui(ui, |ui| {
                            for n in MONTHS {
                                ui.selectable_value(&mut after, n, words(n));
                            }
                        });
                    list.response.widget_info(|| {
                        let name = "When to free up space";
                        WidgetInfo::labeled(Role::ComboBox, true, name)
                    });
                },
            );
            if after != was {
                self.w().send(Cmd::FreeAfter(after))
            }
            if after > 0 {
                let busy = self.w().view().handling.is_some();
                ui.add_enabled_ui(!busy, |ui| {
                    if ui.button("Free up space now…").clicked() {
                        self.w().files("ask-unused", vec![])
                    }
                });
                self.files_card(ui)
            }
        });
        card(ui, |ui| {
            /// The limits to choose from, in thousands of bytes a second.
            const LIMITS: [u64; 12] = [
                0, 100, 250, 500, 1_000, 2_000, 3_000, 5_000, 10_000, 20_000,
                50_000, 100_000,
            ];

            // A change counts at once.
            let pace = self.w().view().pace.clone();
            let mut lanes = pace.lanes.get();
            let was = (lanes, pace.limits.down.get(), pace.limits.up.get());
            let (mut down, mut up) = (was.1, was.2);
            row(
                ui,
                "Downloads at the same time",
                "Uploads get up to half as many beside them.",
                |ui| {
                    let list = ComboBox::from_id_salt("lanes")
                        .width(160.0)
                        .height(600.0) // all of them without scrolling
                        .selected_text(lanes.to_string())
                        .show_ui(ui, |ui| {
                            for n in 1..=MOST_LANES {
                                let words = n.to_string();
                                ui.selectable_value(&mut lanes, n, words);
                            }
                        });
                    list.response.widget_info(|| {
                        let name = "Number of downloads";
                        WidgetInfo::labeled(Role::ComboBox, true, name)
                    });
                },
            );
            for (name, about, rate) in [
                ("Download limit", "For all downloads together.", &mut down),
                ("Upload limit", "For all uploads together.", &mut up),
            ] {
                line(ui);
                row(ui, name, about, |ui| {
                    let list = ComboBox::from_id_salt(name)
                        .width(160.0)
                        .height(600.0) // all of them without scrolling
                        .selected_text(limit_words(*rate))
                        .show_ui(ui, |ui| {
                            for r in LIMITS.map(|r| r * 1000) {
                                let words = limit_words(r);
                                ui.selectable_value(rate, r, words);
                            }
                        });
                    list.response.widget_info(|| {
                        WidgetInfo::labeled(Role::ComboBox, true, name)
                    });
                });
            }
            if (lanes, down, up) != was {
                self.w().send(Cmd::Pace { lanes, down, up })
            }
        });
        card(ui, |ui| {
            use crate::welcome::{
                DELETED_HERE, DELETED_ON_DRIVE, EDITED_ON_BOTH,
            };

            /// A list to choose one thing from.
            fn choice<T: Copy + PartialEq>(
                ui: &mut Ui,
                name: &str,
                now: &mut T,
                all: &[(T, &str)],
                cloud: Cloud,
            ) {
                let text = all.iter().find(|a| a.0 == *now).map_or("", |a| a.1);
                ComboBox::from_id_salt(name)
                    .width(220.0)
                    .selected_text(cloud.say(text))
                    .show_ui(ui, |ui| {
                        for (v, text) in all {
                            ui.selectable_value(now, *v, cloud.say(text));
                        }
                    });
            }
            let was = self.w().view().rules;
            let mut r = was;
            heading(ui, &cloud.say("When this computer and Drive differ"));
            dim(
                ui,
                cloud.say(
                    "Replaced and deleted files go to GoSync's trash, Drive's \
                        trash or Drive's version history. A file edited on \
                        one side is never deleted because of the other. A \
                        large deletion always asks first.",
                ),
            );
            line(ui);
            row(
                ui,
                "Edited on both",
                &cloud.say("The same file was edited here and on Drive."),
                |ui| {
                    let all = EDITED_ON_BOTH;
                    choice(ui, "both", &mut r.both_changed, all, cloud)
                },
            );
            line(ui);
            row(
                ui,
                "Deleted on this computer",
                &cloud.say("The file is still on Drive."),
                |ui| {
                    if self.w().view().on_demand {
                        ui.label(cloud.say("It stays on Drive"));
                    } else {
                        let all = DELETED_HERE;
                        choice(ui, "here", &mut r.deleted_here, all, cloud)
                    }
                },
            );
            line(ui);
            row(
                ui,
                &cloud.say("Deleted on Drive"),
                "The file is still on this computer.",
                |ui| {
                    choice(
                        ui,
                        "there",
                        &mut r.deleted_on_drive,
                        DELETED_ON_DRIVE,
                        cloud,
                    )
                },
            );
            if r != was {
                self.w().send(Cmd::Rules(r))
            }
        });
        card(ui, |ui| {
            let was = self.w().view().notify;
            let mut notify = was;
            row(
                ui,
                "Notifications",
                "When both sides changed a file, or a lot would be deleted.",
                |ui| {
                    switch(ui, &mut notify, "Notifications");
                },
            );
            if notify != was {
                self.w().send(Cmd::Notify(notify))
            }
            line(ui);
            let mut theme = ui.ctx().options(|o| o.theme_preference);
            row(
                ui,
                "Appearance",
                "System follows your desktop, where it says.",
                |ui| {
                    if segments(
                        ui,
                        &mut theme,
                        &[
                            (ThemePreference::System, "System"),
                            (ThemePreference::Light, "Light"),
                            (ThemePreference::Dark, "Dark"),
                        ],
                    ) {
                        ui.ctx().set_theme(theme);
                    }
                },
            );
        });
        card(ui, |ui| {
            heading(ui, &format!("GoSync {}", gosync_service::VERSION));
            dim(ui, "By Himanshu Chauhan. Free software: MIT or Apache 2.0.");
            ui.hyperlink_to(
                RichText::new("GoSync on GitHub").color(p.accent),
                "https://github.com/hschauhan/GoSync",
            );
        });
        crate::welcome::disclaimer(ui);
    }
}

/// The version below the account. A click copies it, for a report. `other` is
/// the version of gosyncd, if an update has not reached it.
fn version_line(ui: &mut Ui, other: Option<&str>) {
    let p = pal(ui);
    let all = format!("GoSync {}", gosync_service::VERSION);
    // Without the commit. "not released" does not fit beside it.
    let short = all.split(" (").next().unwrap_or(&all).replace(", ", "\n");
    let (name, color) = match other {
        Some(_) => ("Restart needed", p.accent),
        None => (short.as_str(), p.dim),
    };
    let what = match other {
        Some(o) => gosync_service::commands::version(o),
        None => format!("{all}\nClick to copy"),
    };
    let text = RichText::new(name).size(12.0).color(color);
    let line = Label::new(text).wrap().sense(Sense::click());
    let line = ui.add(line).on_hover_cursor(CursorIcon::PointingHand);
    let copied = line.id.with("copied");
    if line.clicked() {
        ui.ctx().copy_text(match other {
            Some(o) => format!("{all}, running: {o}"),
            None => all,
        });
        ui.data_mut(|d| d.insert_temp(copied, true));
    }
    if !line.hovered() {
        ui.data_mut(|d| d.remove::<bool>(copied));
    }
    let done = ui.data(|d| d.get_temp::<bool>(copied)).unwrap_or(false);
    line.on_hover_text(if done { "Copied" } else { &what });
}

/// Brings the window to the front, wherever it is.
pub fn to_front(ctx: &egui::Context) {
    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
    ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
    ctx.send_viewport_cmd(ViewportCommand::Focus);
}

impl Gui {
    /// What the icon in the tray says about the drive that is shown.
    fn look(&self) -> Look {
        let lost = self.far.as_ref().is_some_and(|f| f.out().lost.is_some());
        // The tray icon shows the same state as the window.
        if lost {
            Look {
                both: false,
                phase: Phase::Offline,
                attention: false,
                text: "Not running in the background".into(),
            }
        } else if self.worker.is_none() {
            Look {
                both: false,
                phase: Phase::Setup,
                attention: false,
                text: "Not signed in".into(),
            }
        } else {
            let v = self.w().view();
            let (head, sub) = headline(&v);
            let text = if v.phase == Phase::Syncing {
                head
            } else {
                format!("{head}\n{sub}")
            };
            Look {
                both: false,
                phase: v.phase,
                attention: !v.held.is_empty() || !v.issues.is_empty(),
                text,
            }
        }
    }

    /// The same for all drives in use.
    fn tray_look(&mut self) -> Look {
        let look = self.look();
        // One icon for both drives, in the order of the window.
        if self.both() {
            self.turn();
            let other = self.look();
            self.turn();
            if self.env.cloud == BOTH[0] {
                together(look, other)
            } else {
                together(other, look)
            }
        } else {
            look
        }
    }

    /// What has to be done all the time, also while the window is hidden.
    pub fn step(&mut self, ctx: &egui::Context) {
        self.follow(ctx);
        let look = self.tray_look();
        if self.look.as_ref() != Some(&look) {
            if let Some(t) = &self.tray {
                t.set(&look)
            }
            self.look = Some(look);
        }
        if self.hide_frames > 0 {
            self.hide_frames -= 1;
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
            ctx.request_repaint();
        }
        while let Ok(e) = self.events.try_recv() {
            match e {
                TrayEvent::Open => {
                    self.visible = true;
                    to_front(ctx)
                }
                TrayEvent::OpenFolder => self.each(|g| g.open_folder()),
                TrayEvent::OpenOne(c) => self.each(|g| {
                    if g.env.cloud == c {
                        g.open_folder()
                    }
                }),
                TrayEvent::Sync => self.each(|g| g.w().sync_now()),
                TrayEvent::Pause => {
                    // "Start" is only offered if everything is stopped.
                    let mut all = true;
                    self.each(|g| all &= g.w().paused());
                    self.each(|g| g.w().pause(!all))
                }
                TrayEvent::Quit => {
                    self.quitting = true;
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            }
        }
        // Closing the window keeps GoSync in the tray, if there is one.
        if ctx.input(|i| i.viewport().close_requested())
            && !self.quitting
            && self.stays
        {
            self.visible = false;
            if !self.no_hiding {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                ctx.send_viewport_cmd(ViewportCommand::Visible(false));
            }
        }
        ctx.request_repaint_after(Duration::from_secs(10)); // "2 minutes ago"
    }
}

impl Gui {
    /// The question before something is deleted on Drive or freed.
    fn ask(&mut self, ctx: &Context) {
        let Some(w) = &self.worker else { return };
        let Some(q) = w.view().question.clone() else {
            return;
        };
        if self.said == q.asked {
            return;
        }
        let Some(yes) = crate::question::show(ctx, &q) else {
            return;
        };
        let how = if yes { q.how.as_str() } else { "no" };
        w.files(how, q.paths);
        self.said = q.asked
    }

    /// The question before changes from here are sent, while it is open.
    fn ask_to_send(&mut self, ctx: &Context) {
        let Some(w) = &self.worker else { return };
        let Some(q) = w.view().to_send.clone() else {
            return;
        };
        if q.asked == self.answered {
            return;
        }
        match to_send::show(ctx, &q, self.cloud()) {
            Answer::Open => return,
            Answer::Stay => w.send(Cmd::Mode(Mode::DownloadOnly)),
            Answer::Send => w.send(Cmd::Send(q.seen)),
        }
        // If something else has come up, it is asked again.
        self.answered = q.asked
    }
}

impl Drop for Gui {
    /// Waits until a transfer has been broken off properly.
    fn drop(&mut self) {
        #[cfg(any(test, debug_assertions))]
        self.leave_demo();
        self.worker = None;
        if let Some(c) = self.closing.take() {
            let _ = c.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server;
    use crate::theme;
    use egui_kittest::{kittest::Queryable, Harness};
    use gosync_service::worker::View;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    struct App {
        h: Harness<'static, Gui>,
        dir: tempfile::TempDir,
    }

    /// The real window contents, worker and demo Drive, without a screen.
    fn app() -> App {
        app_with(gosync_service::demo::quick())
    }

    fn app_with(drive: gosync_core::pretend::Fake) -> App {
        let dir = tempfile::tempdir().unwrap();
        let mut gui = Gui::new(
            env(dir.path(), Default::default()),
            Arc::new(|| {}),
            std::sync::mpsc::channel().1,
        );
        gui.worker = Some(Worker::demo(
            drive,
            dir.path().join("demo"),
            Arc::new(|| {}),
        ));
        gui.demo_home = Some(dir.path().join("demo"));
        let mut a = show(gui, dir);
        a.wait("first sync", |v| v.synced_at.is_some());
        a
    }

    fn env(dir: &std::path::Path, google: gosync_google::Endpoints) -> Env {
        Env {
            cloud: Cloud::Google,
            google,
            microsoft: Default::default(),
            app: None,
            open: Arc::new(|_| {}),
            open_in: Arc::new(|_, _| true),
            browsers: vec![],
            config: dir.join("config"),
            data: dir.join("data"),
            folder: dir.join("Google Drive"),
            downloads: Some(dir.join("Downloads")),
        }
    }

    /// gosyncd, on a thread of the test. Ends when it is dropped.
    struct Service(Arc<AtomicBool>, Option<JoinHandle<()>>);

    impl Service {
        fn start(e: &Env) -> Service {
            let (stop, env) = (Arc::new(AtomicBool::new(false)), e.clone());
            let s = stop.clone();
            let t = std::thread::spawn(move || {
                gosync_service::daemon::run(&env, false, &s, |_| {}).unwrap()
            });
            Service(stop, Some(t))
        }
    }

    impl Drop for Service {
        fn drop(&mut self) {
            self.0.store(true, Relaxed);
            let _ = self.1.take().unwrap().join();
        }
    }

    /// A window that is connected to it.
    fn connected(e: &Env, dir: tempfile::TempDir) -> App {
        let begin = Instant::now();
        while gosync_service::link::call(e, &["status"]).is_err() {
            assert!(begin.elapsed().as_secs() < 10, "no gosyncd");
            std::thread::sleep(Duration::from_millis(5));
        }
        let mut g =
            Gui::new(e.clone(), Arc::new(|| {}), std::sync::mpsc::channel().1);
        g.connect();
        let mut a = show(g, dir);
        a.until("gosyncd", |g| g.far.as_ref().unwrap().out().seen);
        a
    }

    fn show(gui: Gui, dir: tempfile::TempDir) -> App {
        let mut ready = false;
        let h = Harness::builder()
            .with_size(vec2(860.0, 1400.0))
            .build_ui_state(
                move |ui, g: &mut Gui| {
                    if !ready {
                        theme::setup(ui.ctx());
                        ready = true;
                        return; // fonts are there from the next frame on
                    }
                    g.follow(ui.ctx());
                    g.draw(ui)
                },
                gui,
            );
        let mut a = App { h, dir };
        a.h.run_steps(3);
        a
    }

    impl App {
        fn wait(&mut self, what: &str, ok: impl Fn(&View) -> bool) {
            let start = Instant::now();
            loop {
                {
                    let v = self.h.state().w().view();
                    if v.phase != Phase::Syncing && ok(&v) {
                        break;
                    }
                }
                if start.elapsed().as_secs() >= 20 {
                    let v = self.h.state().w().view();
                    let (h, d) = headline(&v);
                    panic!(
                        "waited too long: {what}: {h}. {d}. two_way {} \
                            not_sent {} files {} fresh {} {:?} {:?}",
                        v.two_way,
                        v.not_sent,
                        v.files,
                        v.fresh,
                        v.to_send,
                        v.issues
                    );
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            self.h.run_steps(3);
        }

        /// Draws until this is true. A sync may start or end at any time, and
        /// the window changes with it.
        fn draw_until(&mut self, what: &str, ok: impl Fn(&App) -> bool) {
            let start = Instant::now();
            while !ok(self) {
                assert!(
                    start.elapsed().as_secs() < 20,
                    "waited too long: {what}"
                );
                std::thread::sleep(Duration::from_millis(5));
                self.h.run_steps(1);
            }
        }

        /// Clicks on it as soon as it is there.
        fn click(&mut self, label: &str) {
            self.draw_until(label, |a| a.h.query_by_label(label).is_some());
            self.h.get_by_label(label).click();
            self.h.run_steps(3);
        }

        fn shows(&mut self, label: &str) {
            self.draw_until(label, |a| a.sees(label))
        }

        fn sees(&self, label: &str) -> bool {
            self.h.query_all_by_label_contains(label).next().is_some()
        }

        fn files(&self) -> usize {
            fn walk(d: &std::path::Path) -> usize {
                std::fs::read_dir(d)
                    .unwrap()
                    .map(|e| e.unwrap())
                    .filter(|e| e.file_name() != ".gosync")
                    .map(|e| {
                        if e.path().is_dir() {
                            walk(&e.path())
                        } else {
                            1
                        }
                    })
                    .sum()
            }
            walk(&self.h.state().w().view().folder.clone())
        }
    }

    /// Draws only the version, clicks on it, and returns what was copied.
    fn click_version(other: Option<&'static str>, name: &str) -> String {
        let mut h = Harness::new_ui(move |ui| super::version_line(ui, other));
        h.get_by_label(name).click();
        let mut copied = vec![];
        for _ in 0..3 {
            h.step();
            copied.extend(
                h.output().platform_output.commands.iter().filter_map(|c| {
                    match c {
                        OutputCommand::CopyText(t) => Some(t.clone()),
                        _ => None,
                    }
                }),
            )
        }
        assert_eq!(copied.len(), 1, "{copied:?}");
        copied.remove(0)
    }

    #[test]
    fn the_version_is_below_the_account() {
        let all = format!("GoSync {}", gosync_service::VERSION);
        let short = all.split(" (").next().unwrap().replace(", ", "\n");
        assert!(short.contains(env!("CARGO_PKG_VERSION")));
        assert_eq!(click_version(None, &short), all);
        assert_eq!(
            click_version(Some("1.0.0-alpha.3"), "Restart needed"),
            format!("{all}, running: 1.0.0-alpha.3")
        );
        // In the real window, and below the account.
        let mut a = app();
        a.h.state_mut().demo_home = None;
        a.shows("Signed in as");
        let y = |l: &str| a.h.get_by_label(l).rect().top();
        assert!(y(&short) > y("Signed in as"));
    }

    #[test]
    fn first_sync_then_every_page_opens() {
        let mut a = app();
        a.shows("Everything is up to date");
        a.shows("Budget.xlsx");
        assert_eq!(a.files(), 24);
        for (page, text) in [
            ("What to sync?", "Lisbon"),
            ("Account", "Demo account"),
            ("Settings", "Direction"),
            ("Status", "Recent activity"),
        ] {
            a.click(page);
            assert!(a.sees(text), "{page}");
        }
    }

    #[test]
    fn large_deletion_asks_and_can_be_undone() {
        let mut a = app();
        a.click("Delete a lot");
        a.wait("question", |v| !v.held.is_empty());
        a.shows("Waiting for your decision");
        assert_eq!(a.files(), 24);
        a.click("Bring them back");
        a.wait("answer", |v| v.held.is_empty());
        assert_eq!((a.files(), a.h.state().w().view().files), (24, 24));
    }

    /// What the window is told to do when somebody closes it.
    fn close(gui: &mut Gui) -> Vec<ViewportCommand> {
        use egui::{ViewportEvent, ViewportId};
        let mut raw = egui::RawInput::default();
        let root = raw.viewports.entry(ViewportId::ROOT).or_default();
        root.events.push(ViewportEvent::Close);
        let ctx = Context::default();
        let mut out = ctx.run_ui(raw, |ui| gui.step(ui.ctx()));
        out.textures_delta.clear();
        out.viewport_output
            .remove(&ViewportId::ROOT)
            .unwrap()
            .commands
    }

    #[test]
    fn closing_leaves_the_icon_in_the_tray() {
        let dir = tempfile::tempdir().unwrap();
        let (click, clicks) = std::sync::mpsc::channel();
        let env = env(dir.path(), Default::default());
        let mut g = Gui::new(env, Arc::new(|| {}), clicks);
        let refused = |c: &[_]| c.contains(&ViewportCommand::CancelClose);
        // Without a tray it closes, and that is the end.
        assert!(!refused(&close(&mut g)) && !g.only_tray());
        g.stays = true;
        let c = close(&mut g);
        assert!(refused(&c) && c.contains(&ViewportCommand::Visible(false)));
        // On Wayland it cannot be hidden, so it must not refuse to close.
        (g.no_hiding, g.visible) = (true, true);
        assert!(!refused(&close(&mut g)));
        assert!(g.only_tray() && !g.ends());
        // Then it waits for a click.
        let (ring, woken) = std::sync::mpsc::sync_channel(1);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            click.send(TrayEvent::Open).unwrap();
            ring.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(600));
            click.send(TrayEvent::Quit).unwrap();
            ring.send(()).unwrap();
        });
        let begin = Instant::now();
        g.background(&woken);
        assert!(g.visible && !g.ends());
        assert!(begin.elapsed() >= Duration::from_millis(300));
        close(&mut g);
        g.background(&woken);
        assert!(g.ends() && !g.visible);
        assert!(begin.elapsed() < Duration::from_secs(8));
    }

    #[test]
    fn large_deletion_can_be_allowed() {
        let mut a = app();
        a.click("Delete a lot");
        a.wait("question", |v| !v.held.is_empty());
        a.click("Delete them");
        a.wait("answer", |v| v.held.is_empty());
        assert!(a.files() < 24);
        assert_eq!(a.files(), a.h.state().w().view().files);
    }

    #[test]
    fn unticked_folder_stops_syncing() {
        let mut a = app();
        a.click("What to sync?");
        a.click("Photos");
        assert!(
            a.h.state().w().view().picks.off.is_empty(),
            "nothing changes before Apply"
        );
        a.click("Apply");
        a.wait("choice", |v| v.picks.off.len() == 1);
        assert_eq!(a.files(), 24);
    }

    /// "Resume" from a terminal, and a short pause, both in the middle of a
    /// pass: the card must go on saying what is really happening.
    #[test]
    fn resume_in_the_middle_of_a_sync_keeps_the_state() {
        let mut a = app();
        let slow = gosync_service::demo::quick();
        slow.d().delay = Duration::from_millis(500);
        let home = a.dir.path().join("slow");
        a.h.state_mut().worker =
            Some(Worker::demo(slow.clone(), home, Arc::new(|| {})));
        let start = Instant::now();
        while a.h.state().w().view().progress.is_none() {
            assert!(start.elapsed().as_secs() < 20, "no transfer began");
            std::thread::sleep(Duration::from_millis(5));
        }

        a.h.state().w().pause(false);
        a.h.run_steps(3);
        assert!(a.h.state().w().view().phase == Phase::Syncing);
        assert!(a.h.query_by_label("Sync now").is_none(), "nothing to start");
        assert!(!a.sees("Getting ready"));

        a.h.state().w().pause(true);
        assert!(a.h.state().w().view().phase == Phase::Paused);
        a.h.state().w().pause(false);
        assert!(a.h.state().w().view().phase == Phase::Syncing);

        // "Resume" also asks for one more pass, which may just be running when
        // the window is drawn.
        slow.d().delay = Duration::from_millis(1);
        let start = Instant::now();
        while !a.sees("Everything is up to date") {
            assert!(start.elapsed().as_secs() < 20, "waited too long");
            a.wait("the end", |v| v.synced_at.is_some());
        }
    }

    #[test]
    fn conflict_connection_and_pause() {
        let mut a = app();
        a.click("Edit on both sides");
        a.wait("conflict", |v| {
            v.events
                .iter()
                .any(|e| matches!(e.what, Action::KeepBoth { .. }))
        });
        a.shows("Changed on both sides");
        a.click("Lose connection");
        a.wait("offline", |v| v.phase == Phase::Offline);
        a.shows("No connection");
        a.click("Reconnect");
        a.wait("online", |v| v.phase == Phase::Idle);
        a.h.run_steps(1);
        std::thread::sleep(STEADY);
        a.click("Stop syncing");
        a.shows("Nothing is synced until you start it");
        a.click("Add files on Drive");
        std::thread::sleep(Duration::from_millis(100));
        let before = a.files();
        a.click("Start syncing");
        a.wait("resumed", |v| v.files > 30);
        assert_eq!(a.files(), before + 12);
    }

    #[test]
    fn limits_can_be_set_in_the_settings() {
        let mut a = app();
        a.click("Settings");
        a.shows("Downloads at the same time");
        for name in ["Download limit", "Upload limit"] {
            a.h.get_by_role_and_label(Role::ComboBox, name).click();
            a.h.run_steps(3);
            a.click("2 MB/s");
        }
        let list = "Number of downloads";
        a.h.get_by_role_and_label(Role::ComboBox, list).click();
        a.h.run_steps(3);
        a.click("7");
        let v = a.h.state().w().view();
        let limits = &v.pace.limits;
        assert_eq!(
            (limits.down.get(), limits.up.get()),
            (2_000_000, 2_000_000)
        );

        // what is chosen is what will be saved, and comes back after a start
        let mut s = gosync_service::settings::Settings::default();
        v.keep(&mut s);
        assert_eq!(
            (s.lanes, s.limit_down, s.limit_up),
            (7, 2_000_000, 2_000_000)
        );
    }

    #[test]
    fn files_on_demand_from_switch_to_menu() {
        let mut a = app();
        let real = |a: &App| {
            let shown = a.h.state().w().view().folder.clone();
            gosync_service::demand::hidden(&shown)
        };
        // Off: no menu.
        a.click("What to sync?");
        a.shows("Photos");
        assert!(!a.sees("Menu for"));
        a.click("Settings");
        a.h.get_by_role_and_label(Role::Switch, "Files on demand")
            .click();
        a.h.run_steps(3);
        a.wait("it is on", |v| v.on_demand && v.shown);
        a.click("What to sync?");
        let file = real(&a).join("Photos/Lisbon/Tram.jpg");
        let is_mark =
            |f: &std::path::Path| f.symlink_metadata().unwrap().is_symlink();
        let is_mark_there = |f: &std::path::Path| f.symlink_metadata().is_ok();
        assert!(file.exists() && !is_mark(&file));

        a.click("Menu for Photos");
        a.click(FREE);
        a.shows("Freed: 11 files");
        assert!(is_mark(&file));
        assert!(!is_mark(&real(&a).join("Documents/Notes.txt")));
        a.click("OK");
        a.draw_until("read", |a| !a.sees("Freed"));

        a.click("Menu for Photos");
        a.click(OFFLINE);
        a.shows("From now on it stays here");
        assert!(!is_mark(&file));
        a.wait("kept", |v| v.kept_paths.contains("Photos"));
        a.click("OK");
        // What is in it can only be changed there, and it cannot be freed.
        a.click("Menu for Lisbon");
        a.shows("The folder it is in is always");
        assert!(!a.sees(FREE));
        a.h.key_press(Key::Escape);
        a.h.run_steps(3);
        a.click("Menu for Photos");
        assert!(!a.sees(FREE));
        a.click(OFFLINE);
        a.shows("It is still here");
        a.wait("no longer", |v| {
            v.keep.is_empty() && v.kept_paths.is_empty()
        });

        a.click("OK");

        // On Drive only after a yes.
        a.click("Menu for Lisbon");
        a.click(DELETE);
        a.shows("Delete from Google Drive?");
        a.shows("Photos/Lisbon");
        a.click("Cancel");
        a.wait("no question", |v| v.question.is_none());
        a.draw_until("closed", |a| !a.sees("Delete from Google Drive?"));
        assert!(file.exists());
        a.click("Menu for Lisbon");
        a.click(DELETE);
        a.shows("Delete from Google Drive?");
        a.click("Delete");
        a.shows("Deleted: ");
        assert!(!file.exists() && !is_mark_there(&file));
        a.click("OK");

        a.click("Settings");
        a.shows("It stays on Drive");
        a.click("When to free up space");
        a.click("Not opened for 3 months");
        a.wait("chosen", |v| v.free_after == 3);
        a.click("Free up space now…");
        a.shows("Every file was opened");
        a.click("OK");
        a.h.get_by_role_and_label(Role::Switch, "Files on demand")
            .click();
        a.h.run_steps(3);
        a.wait("it is off", |v| !v.on_demand && !v.leaving && !v.shown);
        assert!(!real(&a).exists());
    }

    #[test]
    fn download_only_is_passed_on() {
        let mut a = app();
        let folder = a.h.state().w().view().folder.clone();
        a.click("Settings");
        a.click("Download only");
        a.wait("mode", |v| !v.two_way);
        std::fs::write(folder.join("mine.txt"), "mine").unwrap();
        a.click("Status");
        a.click("Sync now");
        a.wait("not sent", |v| v.not_sent == 1);
        a.shows("1 change here not sent");
        assert_eq!(a.h.state().w().view().files, 24);
    }

    /// A sync starts by itself just when somebody clicks on "Sync now", and
    /// another button is there now. That click must not stop anything (#78).
    #[test]
    fn a_button_that_moves_away_stops_nothing() {
        let mut a = app();
        a.until("the button", |g| {
            let v = g.w().view();
            v.phase == Phase::Idle && v.synced_at.is_some()
        });
        a.h.state().w().view().phase = Phase::Idle;
        a.h.run_steps(1);
        let at = a.h.get_by_label("Sync now").rect().center();
        // True: the other button was there all the time. A sync of its own may
        // end just now, and then this was no test.
        let press = |a: &mut App| {
            a.h.state().w().view().phase = Phase::Syncing;
            a.h.run_steps(1);
            let mut hit = true;
            for pressed in [true, false] {
                a.h.event(Event::PointerMoved(at));
                a.h.event(Event::PointerButton {
                    pos: at,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                });
                a.h.state().w().view().phase = Phase::Syncing;
                a.h.run_steps(1);
                hit &= a.h.state().syncing.0;
            }
            hit
        };
        assert!(!a.sees("Start syncing"));
        // On a busy computer the click may come later than it should.
        let quick = (0..20).any(|_| {
            a.h.state().w().pause(false);
            a.h.state().w().view().phase = Phase::Idle;
            a.h.run_steps(1);
            if a.h.state().syncing.0 {
                return false; // a real sync came in between
            }
            let begin = Instant::now();
            press(&mut a) && begin.elapsed() < STEADY
        });
        assert!(quick, "this computer is too slow for the test");
        assert!(!a.h.state().w().paused(), "stopped by accident");
        // Whoever really wants that can do it a moment later.
        let stopped = (0..20).any(|_| {
            // The button counts from the moment it is drawn.
            a.h.state().w().view().phase = Phase::Syncing;
            a.h.run_steps(1);
            std::thread::sleep(STEADY);
            a.h.state().w().view().phase = Phase::Syncing;
            a.click("Stop syncing");
            a.h.state().w().paused()
        });
        assert!(stopped, "it cannot be stopped any more");
    }

    /// Changes from here, made while it only downloads, are not sent without a
    /// clear yes to exactly these.
    #[test]
    fn both_ways_asks_before_it_sends() {
        let drive = gosync_service::demo::quick();
        let mut a = app_with(drive.clone());
        let folder = a.h.state().w().view().folder.clone();
        let tree = || drive.d().tree();
        let writes = || drive.d().writes;
        let files: Vec<String> = tree()
            .into_iter()
            .filter(|(p, text)| text.is_some() && folder.join(p).is_file())
            .map(|(p, _)| p)
            .collect();
        let (edited, deleted) = (&files[0], &files[1]);
        a.click("Settings");
        a.click("Download only");
        a.wait("download only", |v| !v.two_way);
        // Nothing to send: no question.
        a.click("Both ways");
        a.wait("no question", |v| v.two_way && v.to_send.is_none());
        a.click("Download only");
        a.wait("download only", |v| !v.two_way);
        let (before, sent) = (tree(), writes());

        std::fs::create_dir_all(folder.join("New/Inner")).unwrap();
        std::fs::write(folder.join("New/Inner/a.txt"), "mine").unwrap();
        std::fs::write(folder.join(edited), "edited here").unwrap();
        std::fs::remove_file(folder.join(deleted)).unwrap();
        let ask = |a: &mut App| {
            a.click("Both ways");
            a.wait("the question", |v| v.to_send.is_some());
            a.h.run_steps(3);
            a.shows("Change to both ways?");
        };
        // Enter, Escape and the button all leave everything as it is.
        for way in ["Enter", "Escape", "button"] {
            ask(&mut a);
            assert!(
                a.sees("1 new file")
                    && a.sees("1 changed file")
                    && a.sees("1 deleted here"),
                "{way}"
            );
            match way {
                "Enter" => a.h.key_press(Key::Enter),
                "Escape" => a.h.key_press(Key::Escape),
                _ => a.h.get_by_label("Stay with Download only").click(),
            }
            a.h.run_steps(3);
            a.wait(way, |v| v.to_send.is_none() && !v.two_way);
            a.h.run_steps(3);
            assert!(!a.sees("Change to both ways?"), "{way}");
        }
        a.h.state().w().sync_now();
        a.wait("not sent", |v| v.not_sent > 0);
        assert_eq!((tree(), writes()), (before.clone(), sent));

        // The list opens, and names the files.
        ask(&mut a);
        a.click("Show the files");
        a.h.run_steps(20);
        assert!(a.sees("New/Inner/a.txt") && a.sees(deleted));
        // Something else is written while the question is open. The old answer
        // does not count for that.
        let old = a.h.state().w().view().to_send.clone().unwrap().seen;
        std::fs::write(folder.join("late.txt"), "late").unwrap();
        a.h.state().w().send(Cmd::Send(old));
        a.wait("asked again", |v| {
            v.to_send
                .as_ref()
                .is_some_and(|q| q.changed && q.seen != old)
        });
        a.h.run_steps(3);
        assert!(a.sees("Something has changed") && a.sees("2 new files"));
        assert_eq!((tree(), writes()), (before.clone(), sent));

        a.click("Send them");
        a.wait("sent", |v| v.two_way && v.not_sent == 0 && !v.fresh);
        a.until("on Drive", |_| tree().contains_key("late.txt"));
        a.until("deleted", |_| !tree().contains_key(deleted));
        let mut want = before;
        want.remove(deleted);
        want.insert(edited.clone(), Some("edited here".into()));
        want.insert("New".into(), None);
        want.insert("New/Inner".into(), None);
        want.insert("New/Inner/a.txt".into(), Some("mine".into()));
        want.insert("late.txt".into(), Some("late".into()));
        a.until("exactly that", |_| tree() == want);
    }

    /// A sign-in page that says yes at once.
    fn google() -> (server::Server, Arc<dyn Fn(&str) + Send + Sync>) {
        let s = server::Server::start();
        let me = s.clone();
        (
            s,
            Arc::new(move |url: &str| {
                if !url.contains("/consent?") {
                    return;
                }
                let q = server::pairs(url.split_once('?').unwrap().1);
                me.code("good", &q["code_challenge"], &q["redirect_uri"]);
                std::thread::spawn(move || {
                    use std::io::{Read, Write};
                    let mut c = std::net::TcpStream::connect(
                        q["redirect_uri"].strip_prefix("http://").unwrap(),
                    )
                    .unwrap();
                    write!(
                        c,
                        "GET /?state={}&code=good HTTP/1.1\r\n\r\n",
                        q["state"]
                    )
                    .unwrap();
                    let _ = c.read_to_string(&mut String::new());
                });
            }),
        )
    }

    impl App {
        /// One question: there is no way on without an answer.
        fn step(&mut self, question: &str, answer: &str) {
            assert!(self.sees(question), "{question}");
            self.click("Next");
            assert!(self.sees(question), "went on without an answer");
            self.click(answer);
            self.click("Next");
            assert!(!self.sees(question), "{question}");
        }

        /// All questions before the first sync, up to the summary. `tick` are
        /// clicks in the list of folders.
        fn answer(&mut self, direction: &str, tick: &[&str]) {
            self.step("How should GoSync work?", direction);
            self.step(
                "Where should your files be?",
                "Keep everything on this computer",
            );
            assert!(self.sees("Which folders?"));
            for t in tick {
                self.click(t)
            }
            self.click("Next");
            assert!(self.sees("Where on this computer?"));
            self.until("the folder", |g| g.found().is_some());
            self.click("Next");
            self.step("edited here and on Drive?", "Keep both versions");
            if direction == "Both ways" {
                self.step("delete a file on this", "Delete it on Drive too");
            }
            self.step("is deleted on Drive?", "Delete it here too");
            assert!(self.sees("Ready to start"));
            assert!(!self.h.state().w().view().ready, "started too early");
        }

        fn until(&mut self, what: &str, ok: impl Fn(&Gui) -> bool) {
            let start = Instant::now();
            while !ok(self.h.state()) {
                assert!(
                    start.elapsed().as_secs() < 20,
                    "waited too long: {what}: {}",
                    self.h.state().problem
                );
                std::thread::sleep(Duration::from_millis(5));
                self.h.run_steps(1);
            }
            self.h.run_steps(3);
        }
    }

    #[test]
    fn from_welcome_to_synced_and_back() {
        let (s, open) = google();
        {
            let mut d = s.drive.d();
            let (a, b) = (d.mkdir("root", "Keep"), d.mkdir("root", "Skip"));
            let c = d.mkdir(&b, "Inner");
            d.add(&a, "a.txt", "aaa");
            d.add(&c, "b.txt", "bbb");
            d.add("root", "c.txt", "ccc");
        }
        let dir = tempfile::tempdir().unwrap();
        let mut e = env(dir.path(), s.endpoints());
        e.open = open;
        std::fs::create_dir(dir.path().join("Downloads")).unwrap();
        let _service = Service::start(&e);
        let mut a = connected(&e, dir);
        a.shows("NO WARRANTY");
        a.click("Sign in with Google"); // no key in this build: the guide opens
        a.shows("Get your free key from Google");
        std::fs::write(
            a.dir.path().join("Downloads/client_secret_1.json"),
            r#"{"installed": {
                "client_id": "x.apps.googleusercontent.com",
                "client_secret": "y"
            }}"#,
        )
        .unwrap();
        a.h.run_steps(2);
        s.state.lock().unwrap().drive_off = true;
        a.click("Choose a file");
        a.click("Up one folder");
        assert_eq!(a.h.state().chooser.as_ref().unwrap().dir(), a.dir.path());
        a.click("Cancel");
        a.shows("Use this key");
        a.click("Choose a file");
        a.click("client_secret_1.json");
        a.until("Drive is off", |g| g.drive_off.is_some());
        a.shows("Switch on Google Drive");
        a.click("Open Google's page");
        a.h.run_steps(5);
        assert!(a.sees("Click \"Enable\" on Google's page"));
        // no second sign-in, no click
        s.state.lock().unwrap().drive_off = false;
        a.until("folders", |g| {
            g.worker.is_some() && !g.w().view().folders.is_empty()
        });
        a.shows("test@example.com");
        // only a folder inside an unticked one
        a.answer("Download only", &["Everything", "Inner"]);
        assert!(a.sees("Step 7 of 7") && a.sees("NO WARRANTY"));
        assert!(a.sees("Skip/Inner") && !a.sees("Deleted here"));
        // nothing ticked: no way on
        a.click("Change Folders");
        a.click("Inner");
        a.shows("Tick what you want to sync");
        a.click("Done");
        a.shows("Which folders?");
        a.click("Inner");
        a.click("Done");
        // both ways brings one more question, and back again
        a.click("Change Works");
        a.click("Both ways");
        a.click("Done");
        a.shows("If you delete a file on this computer?");
        a.click("Done");
        a.shows("If you delete a file on this computer?");
        a.click("Bring it back");
        a.click("Done");
        assert!(a.sees("Step 8 of 8") && a.sees("Both ways"));
        a.click("Back");
        a.shows("If a file is deleted on Drive?");
        a.click("Next");
        a.click("Change Works");
        a.click("Download only");
        a.click("Done");
        assert!(!e.folder.exists(), "nothing happens before Start");
        // a folder that cannot be made: the answers are still there
        let bad = a.dir.path().join("Downloads/client_secret_1.json/in");
        a.h.state_mut().where_to = bad.display().to_string();
        a.until("a look", |g| g.found().is_some());
        a.click("Start");
        a.until("the error", |g| !g.w().view().error.is_empty());
        assert!(a.sees("Ready to start") && a.sees("Skip/Inner"));
        a.h.state_mut().where_to = e.folder.display().to_string();
        a.until("a look", |g| g.found().is_some());
        a.click("Start");
        a.wait("sync", |v| v.synced_at.is_some());
        let names = |d: &std::path::Path| {
            let mut n: Vec<_> = std::fs::read_dir(d)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            n.sort();
            n
        };
        assert_eq!(
            (names(&e.folder), names(&e.folder.join("Skip"))),
            (vec![".gosync".into(), "Skip".into()], vec!["Inner".into()])
        );
        a.click("What to sync?");
        a.click("Everything");
        a.click("Skip");
        a.click("Apply");
        let keep = e.folder.join("Keep/a.txt");
        a.until("the rest", |g| {
            keep.exists() && g.w().view().phase == Phase::Idle
        });
        assert_eq!(names(&e.folder), [".gosync", "Keep", "Skip", "c.txt"]);
        a.click("Status");
        // download only until told otherwise
        std::fs::write(e.folder.join("mine.txt"), "mine").unwrap();
        a.click("Sync now");
        a.wait("not sent", |v| v.not_sent == 1);
        assert_eq!(s.drive.d().writes, 0);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for f in ["account.json", "key.json", "settings.json"] {
                assert_eq!(
                    std::fs::metadata(e.config.join(f))
                        .unwrap()
                        .permissions()
                        .mode()
                        & 0o777,
                    0o600,
                    "{f}"
                );
            }
        }
        // gosyncd goes on without the window, and the next one shows it all
        let dir = a.dir;
        drop(a.h);
        assert!(names(&e.folder).contains(&"mine.txt".to_string()));
        let mut a = connected(&e, dir);
        a.wait("resumed", |v| v.synced_at.is_some());
        assert_eq!(
            names(&e.folder),
            [".gosync", "Keep", "Skip", "c.txt", "mine.txt"]
        );
        a.click("Settings");
        a.click("Both ways");
        a.wait("the question", |v| v.to_send.is_some());
        a.h.run_steps(3);
        assert!(a.sees("1 new file") && !a.sees("deleted here"));
        assert_eq!(s.drive.d().writes, 0);
        a.click("Send them");
        a.wait("both ways", |v| {
            v.two_way && v.not_sent == 0 && v.files == 4
        });
        assert!(s.drive.d().tree().contains_key("mine.txt"));
        a.click("Account");
        a.click("Sign out");
        a.click("Yes, sign out");
        a.until("signed out", |g| g.closing.is_none());
        assert_eq!(a.h.state().problem, "");
        a.shows("Your Google Drive, on this computer");
        assert!(
            s.state.lock().unwrap().revoked
                && e.load_account().is_none()
                && !e.record("test@example.com").exists()
        );
        assert_eq!(names(&e.folder).len(), 5, "the files stay");
        assert!(!e.load_settings().ready && !e.load_settings().two_way);
    }

    /// Somebody with Google Drive adds OneDrive, uses both, and leaves one.
    #[test]
    fn a_second_drive() {
        let (g, _) = google();
        g.drive.d().add("root", "g.txt", "google");
        let (_, open) = google();
        let s = crate::server_onedrive::Server::start();
        s.drive.d().add("root", "m.txt", "microsoft");
        let dir = tempfile::tempdir().unwrap();
        let mut e = env(dir.path(), g.endpoints());
        let me = s.clone();
        e.open = Arc::new(move |url: &str| {
            let q = server::pairs(url.split_once('?').unwrap().1);
            me.code("good", &q["code_challenge"], &q["redirect_uri"]);
            open(&url.replace("localhost", "127.0.0.1"))
        });
        e.microsoft = s.endpoints();
        e.app = Some(gosync_onedrive::AppId("x".into()));
        let key = gosync_google::ClientKey {
            id: "x".into(),
            secret: None,
        };
        let who = gosync_service::settings::SignedIn {
            account: gosync_google::Account {
                key,
                refresh_token: "refresh-1".into(),
            }
            .into(),
            email: "test@example.com".into(),
            name: "John Doe".into(),
        };
        e.save_account(&who).unwrap();
        e.save_settings(&gosync_service::settings::Settings {
            folder: e.folder.clone(),
            two_way: true,
            ready: true,
            theme: "dark".into(),
            ..Default::default()
        })
        .unwrap();
        std::fs::create_dir(&e.folder).unwrap();
        let two = e.of(Cloud::OneDrive);
        let _service = Service::start(&e);
        let mut a = connected(&e, dir);
        a.wait("google", |v| v.ready && v.files == 1);
        assert!(!a.sees("OneDrive\n") && a.sees("Add OneDrive"));

        // There, and back again
        a.click("Add OneDrive");
        a.shows("Your OneDrive, on this computer");
        assert!(a.sees("Sign in with Microsoft"));
        assert!(!a.sees("Sign in with Google") && !a.sees("another key"));
        a.click("Back to Google Drive");
        a.shows("Signed in as");
        assert_eq!(a.h.state().env.cloud, Cloud::Google);

        a.click("Add OneDrive");
        a.click("Sign in with Microsoft");
        a.until("folders", |g| {
            g.env.cloud == Cloud::OneDrive
                && g.worker.is_some()
                && !g.w().view().folders.is_empty()
        });
        a.shows("How should GoSync work?");
        // In the middle of the questions, the first drive is not far.
        assert!(a.h.state().where_to.ends_with("/OneDrive"));
        a.click("Back to Google Drive");
        a.shows("Signed in as");
        assert_eq!(a.h.state().where_to, "", "that was for the other one");
        a.click("OneDrive");
        a.step("How should GoSync work?", "Both ways");
        a.step(
            "Where should your files be?",
            "Keep everything on this computer",
        );
        a.click("Next");
        a.shows("Where on this computer?");
        // Never into the folder of the other one
        let inside = e.folder.join("x").display().to_string();
        a.h.state_mut().where_to = inside;
        a.until("it is refused", |g| {
            g.found().is_some_and(|p| !p.trouble.is_empty())
        });
        a.h.run_steps(2);
        assert!(a.sees("is used for Google Drive"));
        a.click("Next");
        assert!(a.sees("Where on this computer?"));
        a.h.state_mut().where_to = two.folder.display().to_string();
        a.until("it is free", |g| {
            g.found().is_some_and(|p| p.trouble.is_empty())
        });
        a.click("Next");
        a.step("edited here and on OneDrive?", "Keep both versions");
        a.step("delete a file on this", "Delete it on OneDrive too");
        a.step("is deleted on OneDrive?", "Delete it here too");
        a.click("Start");
        a.wait("onedrive", |v| v.ready && v.files == 1);
        assert!(two.folder.join("m.txt").exists());
        assert!(!two.folder.join("g.txt").exists());
        assert!(!e.folder.join("m.txt").exists());
        // The colours belong to the window, not to a drive.
        assert_eq!(a.h.state().theme.as_deref(), Some("dark"));

        // From one to the other, each with its own account
        a.shows("john@example.org");
        a.click("Google Drive");
        a.h.run_steps(2);
        assert!(a.sees("test@example.com") && !a.sees("john@example.org"));
        let l = a.h.state_mut().tray_look();
        assert!(l.both && l.text.contains("\nOneDrive: "), "{}", l.text);

        // A question about the other drive is not left waiting.
        let gone = two.folder.join("m.txt").display().to_string();
        gosync_service::link::call_with(
            &two,
            &["menu", "ask-delete"],
            serde_json::json!({ "paths": [gone] }),
        )
        .unwrap();
        a.until("the question", |g| g.env.cloud == Cloud::OneDrive);
        a.h.run_steps(3);
        a.click("Cancel");
        assert!(s.drive.d().tree().contains_key("m.txt"));

        // Without the second one, the first is there again.
        a.click("Account");
        a.click("Sign out");
        a.click("Yes, sign out");
        a.until("the first", |g| g.env.cloud == Cloud::Google && !g.both());
        a.shows("test@example.com");
        assert!(two.load_account().is_none() && e.load_account().is_some());
        assert!(two.folder.join("m.txt").exists());
        assert!(a.sees("Add OneDrive"));
        assert_eq!(g.drive.d().trashed() + s.drive.d().trashed(), 0);
    }

    /// From the first page to the sign-out, with Microsoft. Google is not
    /// mentioned on the way.
    #[test]
    fn from_welcome_to_synced_with_onedrive() {
        let (_, open) = google();
        let s = crate::server_onedrive::Server::start();
        {
            let mut d = s.drive.d();
            let a = d.mkdir("root", "Keep");
            d.add(&a, "a.txt", "aaa");
            d.add("root", "c.txt", "ccc");
        }
        let dir = tempfile::tempdir().unwrap();
        let mut e = env(dir.path(), Default::default());
        let me = s.clone();
        e.open = Arc::new(move |url: &str| {
            let q = server::pairs(url.split_once('?').unwrap().1);
            me.code("good", &q["code_challenge"], &q["redirect_uri"]);
            // The browser finds 127.0.0.1 behind that name.
            open(&url.replace("localhost", "127.0.0.1"))
        });
        {
            let _service = Service::start(&e);
            let mut a = connected(&e, dir);
            a.shows("Sign in with Google");
            assert!(!a.sees("Microsoft"), "this copy cannot do it");
        }
        let dir = tempfile::tempdir().unwrap();
        (e.config, e.data) = (dir.path().join("c"), dir.path().join("d"));
        e.folder = dir.path().join("Google Drive");
        e.microsoft = s.endpoints();
        e.app = Some(gosync_onedrive::AppId("x".into()));
        let _service = Service::start(&e);
        let mut a = connected(&e, dir);
        a.shows("Your Google Drive or OneDrive, on this computer");
        a.click("Sign in with Microsoft");
        a.until("folders", |g| {
            g.worker.is_some() && !g.w().view().folders.is_empty()
        });
        fn no_google(a: &App, page: &str) {
            for word in ["Google", " on Drive", "Drive's trash"] {
                let found = a.h.query_all_by_label_contains(word).count();
                // Only the way to have both mentions it.
                let add = a.h.query_by_label("Add Google Drive").is_some();
                let most = (add && word == "Google") as usize;
                assert!(found <= most, "{page}: {word}")
            }
        }
        a.shows("john@example.org");
        a.step("How should GoSync work?", "Both ways");
        a.step(
            "Where should your files be?",
            "Keep everything on this computer",
        );
        a.shows("Notebooks of OneNote stay online");
        no_google(&a, "folders");
        a.click("Next");
        a.shows("Where on this computer?");
        assert!(a.h.state().where_to.ends_with("/OneDrive"));
        a.click("Next");
        no_google(&a, "edited");
        a.step("edited here and on OneDrive?", "Keep both versions");
        no_google(&a, "deleted here");
        a.step("delete a file on this", "Delete it on OneDrive too");
        no_google(&a, "deleted there");
        a.step("is deleted on OneDrive?", "Delete it here too");
        no_google(&a, "summary");
        a.click("Start");
        a.wait("synced", |v| v.ready && v.files == 2);
        let top = e.folder.with_file_name("OneDrive");
        assert_eq!(std::fs::read(top.join("Keep/a.txt")).unwrap(), b"aaa");
        for page in ["Status", "What to sync?", "Settings", "Account"] {
            a.click(page);
            no_google(&a, page)
        }
        a.shows("Microsoft account");
        a.click("Sign out");
        a.click("Yes, sign out");
        a.until("signed out", |g| g.closing.is_none());
        a.shows("Sign in with Microsoft");
        assert!(e.load_account().is_none() && top.join("c.txt").exists());
    }

    /// Signed in, but nothing chosen yet.
    fn signed_in(e: &Env) {
        e.save_account(&gosync_service::settings::SignedIn {
            account: gosync_google::Account {
                key: gosync_google::ClientKey {
                    id: "x".into(),
                    secret: None,
                },
                refresh_token: "refresh-1".into(),
            }
            .into(),
            name: "John Doe".into(),
            email: "john.doe@example.com".into(),
        })
        .unwrap();
    }

    /// Files on demand from the first minute: nothing is downloaded, not even
    /// if they cannot be shown.
    #[cfg(unix)]
    #[test]
    fn files_on_demand_from_the_setup() {
        use gosync_service::demand::{hidden, pretend::NOT_ALLOWED};
        use std::os::unix::fs::PermissionsExt;
        let (s, _) = google();
        {
            let mut d = s.drive.d();
            let a = d.mkdir("root", "Keep");
            d.add(&a, "a.txt", "aaa");
            d.add("root", "c.txt", "ccc");
        }
        s.state.lock().unwrap().token_uses = u32::MAX;
        let dir = tempfile::tempdir().unwrap();
        let mut e = env(dir.path(), s.endpoints());
        let place = dir.path().join("place");
        e.folder = place.join("Google Drive");
        std::fs::create_dir_all(&e.folder).unwrap();
        signed_in(&e);
        let _service = Service::start(&e);
        let mut a = connected(&e, dir);
        a.until("folders", |g| {
            g.worker.is_some() && !g.w().view().folders.is_empty()
        });
        a.step("How should GoSync work?", "Both ways");
        // Not allowed yet: it says what to do, and there is no way on.
        NOT_ALLOWED.set(true);
        a.click("Download when I open them");
        a.shows("has to allow this once");
        a.click("Next");
        a.shows("Where should your files be?");
        NOT_ALLOWED.set(false);
        a.h.run_steps(3);
        assert!(!a.sees("has to allow this once"));
        a.click("Next");
        a.click("Next");
        a.until("the folder", |g| g.found().is_some());
        a.click("Next");
        a.step("edited here and on Drive?", "Keep both versions");
        a.step("is deleted on Drive?", "Delete it here too");
        assert!(a.sees("Step 7 of 7") && a.sees("downloaded only when"));
        assert!(a.sees("Download when I open") && !a.sees("Deleted here"));

        // The folder cannot be moved away: it waits, and downloads nothing.
        let allow = |mode| {
            let p = std::fs::Permissions::from_mode(mode);
            std::fs::set_permissions(&place, p).unwrap()
        };
        allow(0o500);
        a.click("Start");
        a.wait("stuck", |v| v.ready && v.phase == Phase::Stuck);
        std::thread::sleep(Duration::from_millis(300));
        {
            let g = a.h.state();
            let v = g.w().view();
            assert!(v.on_demand && v.synced_at.is_none());
            assert!(v.error.contains("Google Drive"), "{}", v.error);
        }
        let here = e.folder.join("c.txt").symlink_metadata().is_ok();
        allow(0o700);
        assert_eq!((here, s.drive.d().sent), (false, 0));

        a.wait("sync", |v| v.synced_at.is_some());
        let real = hidden(&e.folder);
        for f in ["c.txt", "Keep/a.txt"] {
            let mark = gosync_core::local::Mark::read(&real.join(f));
            assert!(mark.is_some(), "{f} was downloaded");
        }
        let sent = s.drive.d().sent;
        assert_eq!((sent, s.drive.d().writes), (0, 0));
        let rule = e.load_settings().rules.deleted_here;
        assert_eq!(rule, gosync_core::OneSide::BringBack);
        assert_eq!(e.load_settings().on_demand, Some(true));
    }

    /// Files are there already: nobody gets past that without a decision.
    #[test]
    fn a_folder_with_files_needs_a_decision() {
        let (s, _) = google();
        s.drive.d().add("root", "same.txt", "same");
        s.state.lock().unwrap().token_uses = u32::MAX;
        let dir = tempfile::tempdir().unwrap();
        let e = env(dir.path(), s.endpoints());
        std::fs::create_dir(&e.folder).unwrap();
        std::fs::write(e.folder.join("same.txt"), "same").unwrap();
        std::fs::write(e.folder.join("mine.txt"), "mine").unwrap();
        signed_in(&e);
        let _service = Service::start(&e);
        let mut a = connected(&e, dir);
        a.until("folders", |g| {
            g.worker.is_some() && !g.w().view().folders.is_empty()
        });
        a.step("How should GoSync work?", "Download only");
        a.step(
            "Where should your files be?",
            "Keep everything on this computer",
        );
        a.click("Next");
        a.until("a look", |g| g.found().is_some());
        a.shows("This folder already has 2 files");
        a.shows("Files that are only here stay here");
        a.click("Next");
        assert!(a.sees("Where on this computer?"), "nothing was decided");
        // somewhere else, and back again
        a.click("Use a new folder");
        a.until("the other", |g| g.found().is_some_and(|p| !p.taken));
        assert!(a.h.state().where_to.ends_with(" 2"));
        a.click("Use this folder and keep its files");
        a.until("the first", |g| g.found().is_some_and(|p| p.taken));
        a.click("Next");
        a.step("edited here and on Drive?", "Keep both versions");
        a.step("is deleted on Drive?", "Delete it here too");
        a.shows("(already has 2 files)");
        // both ways means something else for these files: asked again
        a.click("Change Works");
        a.click("Both ways");
        a.click("Done");
        a.shows("will be uploaded to");
        a.click("Done");
        assert!(a.sees("Where on this computer?"), "agreed to less");
        a.click("Use this folder and keep its files");
        a.click("Done");
        a.click("Bring it back");
        a.click("Done");
        a.shows("Ready to start");
        assert_eq!(s.drive.d().writes, 0, "nothing happens before Start");
        a.click("Start");
        a.wait("sync", |v| v.synced_at.is_some() && v.files == 2);
        // the same file was not sent again
        assert_eq!(s.drive.d().tree().len(), 2);
        assert_eq!(s.drive.d().writes, 1);
    }

    /// The terminal and the window are two views of the same thing. And a
    /// gosyncd that ends is no reason to close the window.
    #[test]
    fn beside_a_terminal_and_without_gosyncd() {
        use gosync_service::link::call;
        use gosync_service::settings::SignedIn;
        let (s, _) = google();
        s.drive.d().add("root", "c.txt", "ccc");
        s.state.lock().unwrap().token_uses = u32::MAX;
        let dir = tempfile::tempdir().unwrap();
        let e = env(dir.path(), s.endpoints());
        let who = |email: &str| SignedIn {
            account: gosync_google::Account {
                key: gosync_google::ClientKey {
                    id: "x".into(),
                    secret: None,
                },
                refresh_token: "refresh-1".into(),
            }
            .into(),
            email: email.into(),
            name: "Test".into(),
        };
        e.save_account(&who("test@example.com")).unwrap();
        let mut set = gosync_service::settings::Settings {
            ready: true,
            folder: e.folder.clone(),
            theme: "dark".into(),
            ..Default::default()
        };
        std::fs::create_dir(&e.folder).unwrap();
        e.save_settings(&set).unwrap();
        let service = Service::start(&e);
        let mut a = connected(&e, dir);
        a.until("signed in", |g| g.worker.is_some());
        a.wait("sync", |v| v.synced_at.is_some());
        assert!(
            a.h.ctx.options(|o| o.theme_preference) == ThemePreference::Dark
        );

        // from the terminal to the window
        call(&e, &["stop"]).unwrap();
        a.until("stopped", |g| g.w().paused());
        assert!(a.sees("Stopped") && a.sees("Start syncing"));
        call(&e, &["limit", "down", "2M"]).unwrap();
        a.until("the limit", |g| {
            g.w().view().pace.limits.down.get() == 2_000_000
        });
        // and back
        a.click("Start syncing");
        a.until("syncing", |_| {
            call(&e, &["status"]).unwrap()["state"] == "idle"
        });
        a.h.state().w().send(Cmd::Pace {
            lanes: 7,
            down: 0,
            up: 5000,
        });
        a.h.state().w().send(Cmd::Every(30));
        a.h.state().w().send(Cmd::Notify(false));
        a.h.ctx.set_theme(ThemePreference::Light);
        a.until("the settings on the disk", |_| {
            let s = e.load_settings();
            (s.lanes, s.limit_down, s.limit_up) == (7, 0, 5000)
                && (s.every_min, s.notify) == (30, false)
                && s.theme == "light"
        });
        set = e.load_settings();
        assert!(set.ready && set.folder == e.folder);
        // called to the front from the menu
        assert_eq!(call(&e, &["show"]).unwrap(), "ok");

        // gosyncd ends, and nobody starts it behind the back of the user
        drop(service);
        a.until("the news", |g| g.far.as_ref().unwrap().out().lost.is_some());
        a.shows("GoSync is not running in the background");
        let _service = Service::start(&e);
        a.until("it again", |g| g.far.as_ref().unwrap().out().lost.is_none());
        a.wait("sync again", |v| v.synced_at.is_some());
        a.shows("Everything is up to date");

        // signed out in the terminal
        call(&e, &["logout"]).unwrap();
        a.until("signed out", |g| g.worker.is_none());
        a.shows("Your Google Drive, on this computer");
    }

    #[test]
    fn links_open_in_the_browser() {
        let dir = tempfile::tempdir().unwrap();
        let mut e = env(dir.path(), Default::default());
        let opened = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let log = opened.clone();
        e.open = Arc::new(move |url| log.lock().unwrap().push(url.into()));
        let mut a = show(
            Gui::new(e, Arc::new(|| {}), std::sync::mpsc::channel().1),
            dir,
        );
        a.shows("NO WARRANTY");
        a.click("License: MIT or Apache 2.0");
        let opened = opened.lock().unwrap();
        assert_eq!(
            *opened,
            ["https://github.com/hschauhan/gosync#no-warranty-and-license"]
        );
    }

    /// No key yet: after Google's page was opened, a new file in the downloads
    /// is enough.
    #[test]
    fn a_new_key_is_picked_up_by_itself() {
        let (s, open) = google();
        s.drive.d().add("root", "c.txt", "ccc");
        let dir = tempfile::tempdir().unwrap();
        let mut e = env(dir.path(), s.endpoints());
        e.open = open;
        let downloads = dir.path().join("Downloads");
        std::fs::create_dir(&downloads).unwrap();
        let key = |name: &str| {
            let text = format!(
                r#"{{"installed": {{
                    "client_id": "{name}.apps.googleusercontent.com",
                    "client_secret": "y"
                }}}}"#
            );
            (downloads.join(format!("client_secret_{name}.json")), text)
        };
        let (file, text) = key("old");
        std::fs::write(&file, text).unwrap();
        let before = std::time::SystemTime::now() - Duration::from_secs(60);
        let f = std::fs::File::options().write(true).open(&file).unwrap();
        f.set_modified(before).unwrap();
        let _service = Service::start(&e);
        let mut a = connected(&e, dir);
        a.click("Sign in with Google");
        assert!(!a.sees("Waiting for the download"));
        a.click("Open Google's page");
        a.h.run_steps(5);
        assert!(a.sees("Waiting for the download"), "took an old key");
        // Linux writes times that are some milliseconds old. Nobody downloads
        // a key that fast.
        std::thread::sleep(Duration::from_millis(50));
        // half of the file is not taken
        let (file, text) = key("new");
        std::fs::write(&file, &text[..30]).unwrap();
        a.h.run_steps(5);
        a.shows("Waiting for the download");
        assert_eq!(a.h.state().problem, "");
        std::fs::write(&file, text).unwrap();
        a.until("folders", |g| {
            g.worker.is_some() && !g.w().view().folders.is_empty()
        });
        assert!(e.load_key().unwrap().id.starts_with("new."));
    }

    /// Two keys, and a browser that is signed in to Google as somebody else:
    /// everything can be put right by clicking.
    #[test]
    fn a_wrong_key_and_a_wrong_browser() {
        use std::sync::Mutex;
        let (s, good) = google();
        s.drive.d().add("root", "c.txt", "ccc");
        let dir = tempfile::tempdir().unwrap();
        let mut e = env(dir.path(), s.endpoints());
        let opened = Arc::new(Mutex::new(Vec::<String>::new()));
        // the default browser never gets anywhere
        let log = opened.clone();
        e.open = Arc::new(move |url| {
            log.lock().unwrap().push(format!("default {url}"))
        });
        let log = opened.clone();
        e.open_in = Arc::new(move |b, url| {
            log.lock().unwrap().push(format!("{} {url}", b.name));
            if url.contains("client_id=right") {
                good(url)
            }
            true
        });
        e.browsers = ["Chrome", "Firefox"]
            .map(gosync_service::browser::Browser::named)
            .to_vec();
        let last = |what: &str| {
            let all = opened.lock().unwrap();
            let last = all.last().unwrap();
            assert!(last.starts_with(what), "{last} is not {what}");
            assert!(last.contains("select_account"), "{last}");
        };
        let downloads = dir.path().join("Downloads");
        std::fs::create_dir(&downloads).unwrap();
        for (n, name) in ["right", "wrong"].iter().enumerate() {
            let f = downloads.join(format!("client_secret_{name}.json"));
            std::fs::write(
                &f,
                format!(
                    r#"{{"installed": {{
                        "client_id": "{name}.apps.googleusercontent.com",
                        "project_id": "{name}-project",
                        "client_secret": "y"
                    }}}}"#
                ),
            )
            .unwrap();
            let at = std::time::SystemTime::now()
                - Duration::from_secs(1000 - 500 * n as u64);
            let f = std::fs::File::options().write(true).open(&f).unwrap();
            f.set_modified(at).unwrap();
        }
        let _service = Service::start(&e);
        let mut a = connected(&e, dir);
        a.click("Sign in with Google");
        a.shows("Use right-project");
        a.click("Use wrong-project");
        a.until("the browser", |_| !opened.lock().unwrap().is_empty());
        last("default ");
        a.shows("Sign in on Google's page");

        // out of the sign-in and to the other key
        a.click("Use another key");
        assert!(a.h.state().signing.is_none());
        a.until("the key", |g| g.key().is_some());
        a.shows("used last time");
        let before = opened.lock().unwrap().len();
        a.click("Use right-project");
        a.until("the browser again", |_| {
            opened.lock().unwrap().len() > before
        });
        last("default ");
        a.h.run_steps(3);
        a.click("Firefox");
        last("Firefox ");
        a.until("folders", |g| {
            g.worker.is_some() && !g.w().view().folders.is_empty()
        });
        assert_eq!(e.load_key().unwrap().id.split('.').next(), Some("right"));

        // the wrong account: out again, and the browser is still known
        a.click("Sign out");
        a.until("signed out", |g| g.closing.is_none());
        s.state.lock().unwrap().revoked = false;
        assert_eq!(e.load_settings().browser, "Firefox");
        a.click("Sign in with Google");
        a.until("in again", |g| {
            g.worker.is_some() && !g.w().view().folders.is_empty()
        });
        last("Firefox ");
        a.answer("Download only", &[]);
        a.click("Start");
        a.wait("sync", |v| v.synced_at.is_some());

        // Google ends the sign-in later: another key is one click away
        a.h.state().w().view().phase = Phase::SignedOut;
        a.h.run_steps(3);
        a.click("Use another key");
        a.shows("Get your free key from Google");
        a.click("Back");
        a.shows("Account");
    }

    #[test]
    fn signed_out_by_google_and_in_again() {
        let (s, open) = google();
        s.drive.d().add("root", "c.txt", "ccc");
        s.state.lock().unwrap().token_uses = 25;
        let dir = tempfile::tempdir().unwrap();
        let mut e = env(dir.path(), s.endpoints());
        e.open = open;
        e.save_key(&gosync_google::ClientKey {
            id: "x".into(),
            secret: None,
        })
        .unwrap();
        let _service = Service::start(&e);
        let mut a = connected(&e, dir);
        a.click("Sign in with Google");
        a.until("folders", |g| {
            g.worker.is_some() && !g.w().view().folders.is_empty()
        });
        a.answer("Both ways", &[]);
        a.click("Start");
        a.wait("sync", |v| v.synced_at.is_some() && v.two_way);
        s.state.lock().unwrap().revoked = true;
        for _ in 0..12 {
            if a.h.state().w().view().phase == Phase::SignedOut {
                break;
            }
            a.h.state().w().sync_now();
            std::thread::sleep(Duration::from_millis(150))
        }
        a.h.run_steps(3);
        a.shows("Please sign in again");
        s.state.lock().unwrap().revoked = false;
        s.state.lock().unwrap().token_uses = u32::MAX;
        a.click("Sign in");
        a.until("back", |g| {
            g.signing.is_none() && g.w().view().synced_at.is_some()
        });
        assert!(
            a.sees("Up to date with Drive")
                || a.sees("Everything is up to date")
        );
    }

    #[test]
    fn the_activity_box_keeps_its_size() {
        let high = |n: usize| {
            let mut h = Harness::builder()
                .with_size(vec2(600.0, 700.0))
                .build_ui(move |ui| {
                    let high = activity_height(700.0);
                    let r = ui.allocate_ui(vec2(500.0, high), |ui| {
                        ui.set_min_height(high);
                        ScrollArea::vertical()
                            .max_height(ui.available_height())
                            .auto_shrink(false)
                            .show(ui, |ui| {
                                for i in 0..n {
                                    ui.label(format!("row {i}"));
                                }
                            });
                    });
                    ui.label(format!(
                        "size {}",
                        r.response.rect.height().round()
                    ));
                });
            h.run_steps(3);
            (0..2000)
                .find(|s| h.query_by_label(&format!("size {s}")).is_some())
                .unwrap()
        };
        assert_eq!(high(1), high(200));
        assert!(
            activity_height(400.0) >= 300.0 && activity_height(3000.0) <= 560.0
        );
    }

    #[test]
    fn says_what_it_is_waiting_for() {
        let ago = |s| gosync_core::Look {
            asking: Instant::now().checked_sub(Duration::from_secs(s)),
            files: 0,
            bytes: 0,
        };
        let read = |files, bytes| gosync_core::Look {
            asking: None,
            files,
            bytes,
        };
        assert_eq!(looking(ago(0), Cloud::Google).0, "Looking for changes");
        assert_eq!(
            looking(ago(10), Cloud::Google),
            (
                "Waiting for Google".into(),
                "Asked for the list of your files 10 seconds ago".into()
            )
        );
        assert_eq!(
            looking(ago(45), Cloud::Google).1,
            "No complete answer for 45 seconds. GoSync keeps trying"
        );
        assert_eq!(
            looking(ago(180), Cloud::Google).1,
            "No complete answer for 3 minutes. GoSync keeps trying"
        );
        assert_eq!(looking(read(0, 0), Cloud::Google).0, "Looking for changes");
        assert_eq!(
            looking(read(1200, 3_400_000_000), Cloud::Google),
            (
                "Checking files on this computer".into(),
                "1200 files read, 3.4 GB".into()
            )
        );
    }

    #[test]
    fn only_one_at_a_time() {
        let dir = tempfile::tempdir().unwrap();
        let e = env(dir.path(), Default::default());
        let first = e.lock().unwrap();
        assert!(first.is_some() && e.lock().unwrap().is_none());
        drop(first);
        assert!(e.lock().unwrap().is_some());
    }
}
