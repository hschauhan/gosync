//! The window: a sidebar and four pages.

use crate::art::Cloud;
use crate::demo::{DemoOp, OPS};
use crate::icons::{self, Icon};
use crate::theme::*;
use crate::tray::{Look, Tray, TrayEvent};
use crate::worker::{describe, Cmd, Phase, View, Worker};
use eframe::egui::{self, *};
use gosync_core::{Action, Deletes, Mode};
use std::collections::HashSet;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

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
    pub worker: Worker,
    pub page: Page,
    events: Receiver<TrayEvent>,
    tray: Option<Tray>,
    /// What the tray icon shows, to change it only when needed.
    look: Option<Look>,
    logo: Option<TextureHandle>,
    /// Folder choice not applied yet.
    draft: Option<HashSet<String>>,
    /// Closing the window now really ends the program.
    quitting: bool,
    /// Frames left in which to hide the window: eframe always shows it after
    /// the first.
    pub hide_frames: u8,
}

fn ago(t: Instant) -> String {
    match t.elapsed().as_secs() {
        0..=9 => "just now".into(),
        s @ 10..=59 => format!("{s} seconds ago"),
        s @ 60..=119 => format!("{} minute ago", s / 60),
        s @ 120..=3599 => format!("{} minutes ago", s / 60),
        s @ 3600..=7199 => format!("{} hour ago", s / 3600),
        s => format!("{} hours ago", s / 3600),
    }
}

fn size(b: u64) -> String {
    match b {
        0..=999_999 => format!("{:.0} KB", b as f64 / 1e3),
        1_000_000..=999_999_999 => format!("{:.1} MB", b as f64 / 1e6),
        _ => format!("{:.1} GB", b as f64 / 1e9),
    }
}

fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// Headline and explanation for the state we are in.
fn headline(v: &View) -> (String, String) {
    let last = v.synced_at.map_or("Not synced yet".into(), |t| {
        format!("Last synced {}", ago(t))
    });
    match v.phase {
        Phase::Syncing => match &v.progress {
            Some((done, total, now)) => (
                format!("Syncing {} of {total}", (done + 1).min(*total)),
                now.clone(),
            ),
            None => (
                "Looking for changes".into(),
                "Comparing this computer with Drive".into(),
            ),
        },
        Phase::Paused => {
            ("Paused".into(), "Nothing is synced until you resume".into())
        }
        Phase::Offline => (
            "No connection".into(),
            "GoSync tries again every 30 seconds".into(),
        ),
        Phase::Stuck => ("Sync has stopped".into(), v.error.clone()),
        Phase::Idle if !v.held.is_empty() => {
            ("Waiting for your decision".into(), last)
        }
        Phase::Idle if v.synced_at.is_none() => ("Getting ready".into(), last),
        Phase::Idle if !v.issues.is_empty() => (
            format!(
                "Synced, except {}",
                count(v.issues.len(), "item", "items")
            ),
            last,
        ),
        Phase::Idle if v.not_sent > 0 => (
            "Up to date with Drive".into(),
            format!(
                "{} here not sent (download only)",
                count(v.not_sent, "change", "changes")
            ),
        ),
        Phase::Idle => (
            "Everything is up to date".into(),
            format!("{last}, {}", count(v.files, "file", "files")),
        ),
    }
}

impl Gui {
    pub fn new(worker: Worker, events: Receiver<TrayEvent>) -> Gui {
        Gui {
            worker,
            page: Page::Status,
            events,
            tray: None,
            look: None,
            logo: None,
            draft: None,
            quitting: false,
            hide_frames: 0,
        }
    }

    /// Adds the tray icon, if this desktop has a tray.
    pub fn with_tray(mut self, tray: Option<Tray>) -> Gui {
        self.tray = tray;
        self
    }

    /// Opens the synced folder in the file manager.
    fn open_folder(&self) {
        let _ = open::that_detached(self.worker.view().folder.clone());
    }

    /// Draws one frame: the welcome, the first choices, or the sidebar and a
    /// page.
    pub fn draw(&mut self, ui: &mut Ui) {
        let p = pal(ui);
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

    /// The logo, the pages, and who is signed in.
    fn sidebar(&mut self, ui: &mut Ui) {
        let p = pal(ui);
        let logo = self
            .logo
            .get_or_insert_with(|| {
                ui.ctx().load_texture(
                    "logo",
                    Cloud::load().image(96),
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
        ui.spacing_mut().item_spacing.y = 4.0;
        let alerts = {
            let v = self.worker.view();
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
                    ui.label(
                        RichText::new("DEMO").font(bold(11.0)).color(p.accent),
                    )
                });
        });
    }

    /// The large coloured card: the state, how far it is, and the main buttons.
    fn hero(&mut self, ui: &mut Ui) {
        let c = Color32::from_rgb;
        let (phase, waiting, progress, (head, sub)) = {
            let v = self.worker.view();
            (
                v.phase,
                !v.held.is_empty(),
                v.progress.as_ref().map(|p| p.0 as f32 / p.1.max(1) as f32),
                headline(&v),
            )
        };
        let (from, to) = match phase {
            Phase::Paused | Phase::Offline => {
                (c(0x4B, 0x55, 0x63), c(0x6B, 0x72, 0x80))
            }
            Phase::Stuck => (c(0x99, 0x1B, 0x1B), c(0xC5, 0x30, 0x30)),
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
                ring(ui, at, 38.0, progress);
                let text = progress
                    .map_or(String::new(), |p| format!("{:.0}%", p * 100.0));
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
                    Phase::Stuck => Icon::Warn,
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
                if self.worker.paused() {
                    if on_colour(ui, "Resume", true).clicked() {
                        self.worker.pause(false)
                    }
                } else {
                    if phase != Phase::Syncing
                        && on_colour(ui, "Sync now", true).clicked()
                    {
                        self.worker.sync_now()
                    }
                    if on_colour(ui, "Pause", phase == Phase::Syncing).clicked()
                    {
                        self.worker.pause(true)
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
        self.hero(ui);
        let held = self.worker.view().held.clone();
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
                        self.worker.send(Cmd::Deletes(Deletes::Restore))
                    }
                    if ui
                        .button(RichText::new("Delete them").color(p.red))
                        .clicked()
                    {
                        self.worker.send(Cmd::Deletes(Deletes::Allow))
                    }
                    dim(ui, "Deleted items go to the trash");
                });
            });
        }
        let issues = self.worker.view().issues.clone();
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
        card(ui, |ui| {
            heading(ui, "Try it out");
            dim(
                ui,
                "These buttons act like someone using Drive. You can also \
                    change files in the folder yourself, then press Sync \
                    now.",
            );
            let offline = self.worker.view().offline_demo;
            ui.horizontal_wrapped(|ui| {
                for (op, name) in OPS {
                    let name = if *op == DemoOp::Connection && offline {
                        "Reconnect"
                    } else {
                        name
                    };
                    if ui.button(name).clicked() {
                        self.worker.send(Cmd::Demo(*op))
                    }
                }
            });
        });
        card(ui, |ui| {
            heading(ui, "Recent activity");
            let v = self.worker.view();
            if v.events.is_empty() {
                dim(
                    ui,
                    "Files that are copied, moved or deleted show up here.",
                );
            }
            ui.spacing_mut().item_spacing.y = 7.0;
            for e in v.events.iter().take(40) {
                let Some((sign, what, path)) = describe(&e.what) else {
                    continue;
                };
                let colour = match sign {
                    Icon::Down => p.green,
                    Icon::Up => p.blue,
                    Icon::Trash => p.red,
                    Icon::Warn => p.amber,
                    _ => p.accent,
                };
                let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
                ui.horizontal(|ui| {
                    badge(ui, sign, colour, 34.0);
                    let w = ui.available_width() - 120.0;
                    ui.allocate_ui_with_layout(
                        vec2(w, 34.0),
                        Layout::top_down(Align::LEFT),
                        |ui| {
                            ui.set_width(w);
                            ui.spacing_mut().item_spacing.y = 0.0;
                            ui.add(
                                Label::new(RichText::new(name).color(p.text))
                                    .truncate(),
                            );
                            let place = if dir.is_empty() {
                                what.to_string()
                            } else {
                                format!("{what} · {}", dir.replace('/', " › "))
                            };
                            ui.add(
                                Label::new(
                                    RichText::new(place)
                                        .size(12.0)
                                        .color(p.dim),
                                )
                                .truncate(),
                            );
                        },
                    );
                    ui.with_layout(
                        Layout::right_to_left(Align::Center),
                        |ui| {
                            ui.label(
                                RichText::new(ago(e.at))
                                    .size(12.0)
                                    .color(p.dim),
                            );
                        },
                    );
                });
            }
        });
    }

    /// The page with the folder tree. Nothing changes before "Apply".
    fn folders(&mut self, ui: &mut Ui) {
        title(
            ui,
            "What to sync?",
            "Unticked folders stop syncing. Copies already on this computer \
                are kept.",
        );
        let (folders, now) = {
            let v = self.worker.view();
            (v.folders.clone(), v.excluded.clone())
        };
        let mut draft = self.draft.take().unwrap_or_else(|| now.clone());
        card(ui, |ui| {
            if folders.is_empty() {
                dim(
                    ui,
                    "Your Drive folders show up here after the first sync.",
                );
            }
            ui.spacing_mut().item_spacing.y = 2.0;
            let mut off: Option<String> = None;
            for (id, path) in &folders {
                if off.as_ref().is_some_and(|o| !path.starts_with(o)) {
                    off = None
                }
                let depth = path.matches('/').count();
                let name = path.rsplit('/').next().unwrap_or(path);
                ui.horizontal(|ui| {
                    ui.add_space(depth as f32 * 26.0);
                    let mut on = off.is_none() && !draft.contains(id);
                    let c =
                        tick(ui, &mut on, off.is_none(), Icon::Folder, name);
                    if c.changed() {
                        if on {
                            draft.remove(id);
                        } else {
                            draft.insert(id.clone());
                        }
                    }
                });
                if off.is_none() && draft.contains(id) {
                    off = Some(format!("{path}/"))
                }
            }
        });
        let changed = draft != now;
        ui.horizontal(|ui| {
            ui.add_enabled_ui(changed, |ui| {
                if primary(ui, "Apply").clicked() {
                    self.worker.send(Cmd::Exclude(draft.clone()))
                }
                if ui.button("Undo").clicked() {
                    draft = now.clone()
                }
            });
            if !folders.is_empty() && !changed {
                dim(ui, "New Drive folders are synced automatically")
            }
        });
        if draft != now {
            self.draft = Some(draft)
        }
    }

    /// The page about the Google account.
    fn account(&mut self, ui: &mut Ui) {
        let p = pal(ui);
        title(ui, "Account", "");
        let used = self.worker.view().used;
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
                ui.painter().text(
                    r.center(),
                    Align2::CENTER_CENTER,
                    "D",
                    bold(26.0),
                    Color32::WHITE,
                );
                ui.add_space(6.0);
                ui.vertical(|ui| {
                    ui.add_space(8.0);
                    ui.spacing_mut().item_spacing.y = 1.0;
                    ui.label(
                        RichText::new("Demo account")
                            .font(bold(18.0))
                            .color(p.text),
                    );
                    dim(ui, "Not connected to Google");
                });
            });
        });
        card(ui, |ui| {
            const TOTAL: u64 = 15_000_000_000;
            heading(ui, "Drive storage");
            let (r, _) = ui.allocate_exact_size(
                vec2(ui.available_width(), 12.0),
                Sense::hover(),
            );
            ui.painter().rect_filled(r, 6.0, p.line);
            let w = (r.width() * used as f32 / TOTAL as f32).max(12.0);
            ui.painter().rect_filled(
                Rect::from_min_size(r.min, vec2(w, 12.0)),
                6.0,
                ORANGE,
            );
            dim(ui, format!("{} of {} used", size(used), size(TOTAL)));
        });
        card(ui, |ui| {
            heading(ui, "Google account");
            dim(
                ui,
                "Signing in with Google is the next part to be built. Until \
                    then everything here is made up, and nothing leaves \
                    this computer.",
            );
        });
    }

    /// The page with the settings. Every change counts at once.
    fn settings(&mut self, ui: &mut Ui) {
        let p = pal(ui);
        title(ui, "Settings", "");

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
            let mut two = self.worker.view().two_way;
            row(
                ui,
                "Direction",
                "Download only never changes anything on Drive.",
                |ui| {
                    if segments(
                        ui,
                        &mut two,
                        &[(false, "Download only"), (true, "Both ways")],
                    ) {
                        self.worker.send(Cmd::Mode(if two {
                            Mode::TwoWay
                        } else {
                            Mode::DownloadOnly
                        }));
                    }
                },
            );
            line(ui);
            let mut every = self.worker.view().every_min;
            row(
                ui,
                "Check for changes",
                "Drive and this computer are compared this often.",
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
            let was =
                std::mem::replace(&mut self.worker.view().every_min, every);
            if was != every {
                self.worker.send(Cmd::Sync)
            }
            line(ui);
            let folder = self.worker.view().folder.display().to_string();
            row(ui, "Folder on this computer", &folder, |ui| {
                if ui.button("Open").clicked() {
                    self.open_folder()
                }
            });
        });
        card(ui, |ui| {
            let mut notify = self.worker.view().notify;
            row(
                ui,
                "Notifications",
                "When both sides changed a file, or a lot would be deleted.",
                |ui| {
                    switch(ui, &mut notify, "Notifications");
                },
            );
            self.worker.view().notify = notify;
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
            heading(ui, &format!("GoSync {}", env!("CARGO_PKG_VERSION")));
            dim(
                ui,
                "By Himanshu Chauhan and Alain Robillard. Free software, GPL \
                    version 2 or later.",
            );
            ui.hyperlink_to(
                RichText::new("GoSync on GitHub").color(p.accent),
                "https://github.com/hschauhan/GoSync",
            );
        });
    }
}

impl eframe::App for Gui {
    /// Also runs while the window is hidden.
    fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        let look = {
            let v = self.worker.view();
            let (head, sub) = headline(&v);
            let text = if v.phase == Phase::Syncing {
                head
            } else {
                format!("{head}\n{sub}")
            };
            Look {
                phase: v.phase,
                attention: !v.held.is_empty() || !v.issues.is_empty(),
                text,
            }
        };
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
                    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(ViewportCommand::Focus);
                }
                TrayEvent::OpenFolder => self.open_folder(),
                TrayEvent::Sync => self.worker.sync_now(),
                TrayEvent::Pause => self.worker.pause(!self.worker.paused()),
                TrayEvent::Quit => {
                    self.quitting = true;
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            }
        }
        // Closing the window keeps GoSync in the tray, if there is one.
        if ctx.input(|i| i.viewport().close_requested())
            && !self.quitting
            && self.tray.is_some()
        {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
        }
        ctx.request_repaint_after(Duration::from_secs(10)); // "2 minutes ago"
    }

    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        self.draw(ui);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{demo, theme};
    use egui_kittest::{kittest::Queryable, Harness};
    use std::sync::Arc;

    struct App {
        h: Harness<'static, Gui>,
        _dir: tempfile::TempDir,
    }

    /// The real window contents, worker and demo Drive, without a screen.
    fn app() -> App {
        let dir = tempfile::tempdir().unwrap();
        let drive = demo::drive();
        drive.d().delay = Duration::from_millis(1);
        let worker =
            Worker::start(drive, dir.path().to_path_buf(), Arc::new(|| {}));
        let gui = Gui::new(worker, std::sync::mpsc::channel().1);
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
                    g.draw(ui)
                },
                gui,
            );
        let mut a = App { h, _dir: dir };
        a.wait("first sync", |v| v.synced_at.is_some());
        a
    }

    impl App {
        fn wait(&mut self, what: &str, ok: impl Fn(&View) -> bool) {
            let start = Instant::now();
            loop {
                {
                    let v = self.h.state().worker.view();
                    if v.phase != Phase::Syncing && ok(&v) {
                        break;
                    }
                }
                assert!(
                    start.elapsed().as_secs() < 20,
                    "waited too long: {what}"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            self.h.run_steps(3);
        }

        fn click(&mut self, label: &str) {
            self.h.get_by_label(label).click();
            self.h.run_steps(3);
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
            walk(&self.h.state().worker.view().folder.clone())
        }
    }

    #[test]
    fn first_sync_then_every_page_opens() {
        let mut a = app();
        assert!(a.sees("Everything is up to date") && a.sees("Budget.xlsx"));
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
        assert!(a.sees("Waiting for your decision"));
        assert_eq!(a.files(), 24);
        a.click("Bring them back");
        a.wait("answer", |v| v.held.is_empty());
        assert_eq!((a.files(), a.h.state().worker.view().files), (24, 24));
    }

    #[test]
    fn large_deletion_can_be_allowed() {
        let mut a = app();
        a.click("Delete a lot");
        a.wait("question", |v| !v.held.is_empty());
        a.click("Delete them");
        a.wait("answer", |v| v.held.is_empty());
        assert!(a.files() < 24);
        assert_eq!(a.files(), a.h.state().worker.view().files);
    }

    #[test]
    fn unticked_folder_stops_syncing() {
        let mut a = app();
        a.click("What to sync?");
        a.click("Photos");
        assert!(
            a.h.state().worker.view().excluded.is_empty(),
            "nothing changes before Apply"
        );
        a.click("Apply");
        a.wait("choice", |v| v.excluded.len() == 1);
        assert_eq!(a.files(), 24);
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
        assert!(a.sees("Changed on both sides"));
        a.click("Lose connection");
        a.wait("offline", |v| v.phase == Phase::Offline);
        assert!(a.sees("No connection"));
        a.click("Reconnect");
        a.wait("online", |v| v.phase == Phase::Idle);
        a.click("Pause");
        assert!(a.sees("Nothing is synced until you resume"));
        a.click("Add files on Drive");
        std::thread::sleep(Duration::from_millis(100));
        let before = a.files();
        a.click("Resume");
        a.wait("resumed", |v| v.files > 30);
        assert_eq!(a.files(), before + 12);
    }

    #[test]
    fn download_only_is_passed_on() {
        let mut a = app();
        let folder = a.h.state().worker.view().folder.clone();
        a.click("Settings");
        a.click("Download only");
        a.wait("mode", |v| !v.two_way);
        std::fs::write(folder.join("mine.txt"), "mine").unwrap();
        a.click("Status");
        a.click("Sync now");
        a.wait("not sent", |v| v.not_sent == 1);
        assert!(a.sees("1 change here not sent"));
        assert_eq!(a.h.state().worker.view().files, 24);
    }
}
