// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Before the first sync: signing in, and the user's own key.

use crate::art::Logo;
use crate::chooser::{Choice, Chooser};
use crate::icons::Icon;
use crate::theme::*;
use crate::ui::{ago, Gui};
use eframe::egui::*;
use gosync_google::ClientKey;
pub use gosync_service::account::*;
use gosync_service::cloud::Cloud;
use gosync_service::link::Link;
use gosync_service::worker::Cmd;
use serde_json::json;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// Where Google lets people make a key of their own.
const PERSONAL: &str =
    "https://console.cloud.google.com/auth/overview/personal";

/// What gosyncd tells during a sign-in.
enum News {
    /// Signed in, but Drive has to be switched on, on this page.
    Enable(String),
    /// Finished. The view with this number is the one after it.
    Done(usize),
    No(String),
}

/// A sign-in going on in the browser. gosyncd waits for its answer.
pub struct Signing {
    cloud: Cloud,
    line: Arc<Line>,
    /// The link, in case no browser opened.
    url: Arc<Mutex<String>>,
    news: Receiver<News>,
    /// It worked, and the view is on its way.
    done: Option<usize>,
}

/// The connection for a sign-in. When it closes, gosyncd gives up waiting.
#[derive(Default)]
struct Line {
    over: AtomicBool,
    stream: Mutex<Option<UnixStream>>,
}

impl Line {
    fn close(&self) {
        self.over.store(true, Relaxed);
        if let Some(s) = &*self.stream.lock().unwrap() {
            let _ = s.shutdown(Shutdown::Both);
        }
    }
}

impl Drop for Signing {
    /// Forgetting about a sign-in also ends it.
    fn drop(&mut self) {
        self.line.close()
    }
}

/// Signed in, and waiting for the user to switch on Drive.
pub struct DriveOff {
    page: String,
    /// The user has opened the page with the "Enable" button.
    opened: bool,
}

/// A key file from Google. They all have similar names, so the user must see
/// what is inside.
#[derive(Clone)]
pub struct KeyFile {
    path: PathBuf,
    id: String,
    project: String,
    changed: Option<SystemTime>,
}

/// The key files in a folder, the newest first and each key only once.
fn key_files(dir: &Path) -> Vec<KeyFile> {
    let mut all: Vec<KeyFile> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.starts_with("client_secret") && n.ends_with(".json")
        })
        .filter_map(|e| {
            let path = e.path();
            let key = read_key(&path.display().to_string()).ok()?;
            let text = std::fs::read_to_string(&path).ok()?;
            let inside: serde_json::Value = serde_json::from_str(&text).ok()?;
            Some(KeyFile {
                id: key.id,
                project: inside["installed"]["project_id"]
                    .as_str()
                    .unwrap_or("this key")
                    .into(),
                changed: e.metadata().and_then(|m| m.modified()).ok(),
                path,
            })
        })
        .collect();
    all.sort_by_key(|k| std::cmp::Reverse(k.changed));
    let mut seen = std::collections::HashSet::new();
    all.retain(|k| seen.insert(k.id.clone()));
    all
}

/// That there is no warranty, and the licence, in a small box at the bottom of
/// the page, or after its end if the page is longer than the window.
pub fn disclaimer(ui: &mut Ui) {
    // The height is known from the last frame.
    let id = Id::unique("disclaimer");
    let high = ui.data(|d| d.get_temp::<f32>(id)).unwrap_or(120.0);
    let free = ui.clip_rect().bottom() - ui.cursor().top() - high - 28.0;
    ui.add_space(free.max(0.0));

    let top = ui.cursor().top();
    card(ui, no_warranty);
    let high = ui.min_rect().bottom() - top;
    ui.data_mut(|d| d.insert_temp(id, high));
}

/// The words of the disclaimer.
pub fn no_warranty(ui: &mut Ui) {
    let link = "https://github.com/hschauhan/gosync#no-warranty-and-license";
    let p = pal(ui);
    let grey = TextFormat::simple(FontId::proportional(12.0), p.dim);
    let mut text = text::LayoutJob::default();
    text.append("NO WARRANTY.", 0.0, TextFormat::simple(bold(12.0), p.red));
    // Goes away by itself with the first version that is no alpha.
    let what = if env!("CARGO_PKG_VERSION").contains("alpha") {
        " This is alpha software, provided"
    } else {
        " This software is provided"
    };
    text.append(what, 0.0, grey.clone());
    text.append(
        " \"as is\", without warranty of any kind. To the extent permitted by \
            law, the developers are not liable for any damages, including \
            loss of data.",
        0.0,
        grey,
    );
    ui.spacing_mut().item_spacing.y = 4.0;
    ui.label(text);
    ui.hyperlink_to(
        RichText::new("License: MIT or Apache 2.0")
            .size(12.0)
            .color(p.dim)
            .underline(),
        link,
    );
}

/// What to do now, in large letters. Signing in has three such steps.
fn next_step(ui: &mut Ui, number: u8, text: &str) {
    let p = pal(ui);
    ui.spacing_mut().item_spacing.y = 10.0;
    ui.label(
        RichText::new(format!("Step {number} of 3"))
            .font(bold(13.0))
            .color(p.accent),
    );
    ui.label(RichText::new(text).font(bold(24.0)).color(p.text));
}

/// The number of something to click, in a circle.
fn number(ui: &mut Ui, n: &str) {
    let p = pal(ui);
    let (r, _) = ui.allocate_exact_size(Vec2::splat(26.0), Sense::hover());
    ui.painter().circle_filled(r.center(), 13.0, p.soft);
    ui.painter().text(
        r.center(),
        Align2::CENTER_CENTER,
        n,
        bold(14.0),
        p.accent,
    );
}

/// GoSync is waiting for something that happens in the browser.
fn waiting(ui: &mut Ui, text: &str) {
    ui.horizontal(|ui| {
        ui.add(Spinner::new().size(18.0).color(ORANGE));
        dim(ui, text);
    });
}

/// gosyncd writes for the end of a line in a terminal.
fn first_large(text: &str) -> String {
    let mut c = text.chars();
    c.next()
        .map_or(String::new(), |f| f.to_uppercase().chain(c).collect())
}

impl Gui {
    /// The name of the user's own key, if there is one.
    pub fn key(&self) -> Option<String> {
        self.far.as_ref()?.out().beside.key.clone()
    }

    fn can_sign_in(&self) -> bool {
        self.far
            .as_ref()
            .is_some_and(|f| f.out().beside.can_sign_in)
    }

    /// Asks gosyncd to sign in, and opens the browser. The answer is picked up
    /// by `poll_sign_in`. Without a key, gosyncd takes the one it has.
    pub fn begin_sign_in(&mut self, key: Option<ClientKey>) {
        self.begin_with(Cloud::Google, json!(key))
    }

    /// `how`: see `gosync_service::daemon::Daemon::login`.
    fn begin_with(&mut self, cloud: Cloud, how: serde_json::Value) {
        self.signing = None; // an old one is given up first
        let (send, news) = channel();
        let (line, url) = (
            Arc::new(Line::default()),
            Arc::new(Mutex::new(String::new())),
        );
        let (env, wake, l, u, browser) = (
            self.env.clone(),
            self.wake.clone(),
            line.clone(),
            url.clone(),
            self.browser(),
        );
        std::thread::spawn(move || {
            let talk = || -> std::io::Result<News> {
                let mut to = Link::open(&env)?;
                *l.stream.lock().unwrap() = Some(to.patient()?);
                if l.over.load(Relaxed) {
                    return Ok(News::No(String::new()));
                }
                to.ask(&["login"], how)?;
                loop {
                    let v = to.next()?;
                    if let Some(link) = v["link"].as_str() {
                        *u.lock().unwrap() = link.into();
                        env.browse(&browser, link)
                    } else if let Some(page) = v["enable"].as_str() {
                        let _ = send.send(News::Enable(page.into()));
                    } else if let Some(e) = v["error"].as_str() {
                        return Ok(News::No(e.into()));
                    } else if let Some(n) = v["done"]["turn"].as_u64() {
                        return Ok(News::Done(n as usize));
                    }
                    wake()
                }
            };
            let end = talk().unwrap_or_else(|e| {
                News::No(format!("GoSync in the background is gone: {e}"))
            });
            let _ = send.send(end);
            wake();
        });
        self.problem.clear();
        self.drive_off = None;
        self.signing = Some(Signing {
            cloud,
            line,
            url,
            news,
            done: None,
        });
    }

    /// The name of the browser the user has chosen, or nothing.
    fn browser(&self) -> String {
        self.far
            .as_ref()
            .map_or(String::new(), |f| f.out().beside.browser.clone())
    }

    /// Opens a link in the browser the user has chosen.
    fn browse(&self, url: &str) {
        self.env.browse(&self.browser(), url)
    }

    /// One button for each browser. A click opens `url` there, and the next
    /// links too. True if one was clicked.
    fn browser_buttons(&mut self, ui: &mut Ui, url: &str) -> bool {
        if self.env.browsers.len() < 2 || url.is_empty() {
            return false;
        }
        let mut chosen = None;
        ui.horizontal_wrapped(|ui| {
            dim(ui, "Wrong browser? Use");
            for b in &self.env.browsers {
                if ui.button(&b.name).clicked() {
                    chosen = Some(b.name.clone())
                }
            }
        });
        let Some(name) = chosen else { return false };
        if let Some(f) = &self.far {
            let mut o = f.out();
            o.beside.browser = name.clone();
            let theme = o.beside.theme.clone();
            f.handle().send(Cmd::Looks {
                theme,
                browser: name,
            })
        }
        self.browse(url);
        true
    }

    /// Whether there is a button for OneDrive.
    fn can_onedrive(&self) -> bool {
        self.far
            .as_ref()
            .is_some_and(|f| f.out().beside.can_onedrive)
    }

    /// Ends a sign-in that is going on, and asks for a key.
    fn another_key(&mut self) {
        self.signing = None;
        self.drive_off = None;
        self.problem.clear();
        self.key_files = None;
        self.own_key = true
    }

    /// Sign in with whatever key there is, or ask for one.
    pub fn sign_in_button(&mut self, cloud: Cloud) {
        // Each drive signs in at its own part of gosyncd.
        self.turn_to(cloud);
        if cloud == Cloud::OneDrive {
            self.begin_with(cloud, json!(null))
        } else if self.can_sign_in() {
            self.begin_sign_in(None)
        } else {
            self.own_key = true
        }
    }

    /// Looks for news from the sign-in. Called on every frame.
    pub fn poll_sign_in(&mut self, ctx: &Context) {
        let Some(s) = &mut self.signing else { return };
        if let Some(turn) = s.done {
            let there = self
                .far
                .as_ref()
                .is_none_or(|f| f.out().beside.turn >= turn);
            if there {
                (self.signing, self.drive_off) = (None, None)
            }
            return;
        }
        let Ok(news) = s.news.try_recv() else { return };
        // The browser is in front now, but the story goes on here.
        self.visible = true;
        crate::ui::to_front(ctx);
        ctx.send_viewport_cmd(ViewportCommand::RequestUserAttention(
            UserAttentionType::Informational,
        ));
        match news {
            News::Enable(page) => {
                self.drive_off = Some(DriveOff {
                    page,
                    opened: false,
                })
            }
            News::Done(turn) => {
                s.done = Some(turn);
                ctx.request_repaint()
            }
            News::No(e) => {
                (self.signing, self.drive_off) = (None, None);
                self.problem = first_large(&e)
            }
        }
    }

    /// For pictures: as if Drive were not switched on yet.
    #[cfg(debug_assertions)]
    pub fn show_step_three(&mut self, opened: bool) {
        let id = "1-a.apps.googleusercontent.com".to_string();
        self.drive_off = Some(DriveOff {
            page: ClientKey { id, secret: None }.drive_page(),
            opened,
        })
    }

    /// Asks the user to switch on Drive for the key.
    fn drive_off_card(&mut self, ui: &mut Ui) {
        let Some(d) = &self.drive_off else { return };
        let (page, opened) = (d.page.clone(), d.opened);
        let (mut stop, mut other, mut open) = (false, false, false);
        card(ui, |ui| {
            if opened {
                next_step(ui, 3, "Click \"Enable\" on Google's page");
                waiting(ui, "Waiting for Google. This can take a few minutes.");
                self.browser_buttons(ui, &page);
            } else {
                next_step(ui, 3, "Switch on Google Drive");
                ui.label("Open Google's page and click \"Enable\" there.");
                open = primary(ui, "Open Google's page").clicked();
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if opened {
                    open = ui.button("Open the page again").clicked()
                }
                other = ui.button("Use another key").clicked();
                stop = ui.button("Cancel").clicked();
            });
        });
        if open {
            self.browse(&page);
            if let Some(d) = &mut self.drive_off {
                d.opened = true
            }
        }
        if stop {
            (self.signing, self.drive_off) = (None, None)
        }
        if other {
            self.another_key()
        }
    }

    /// The card shown while the browser is open. True if there is one.
    pub fn signing_card(&mut self, ui: &mut Ui) -> bool {
        if self.drive_off.is_some() {
            self.drive_off_card(ui);
            return true;
        }
        let Some(s) = &self.signing else { return false };
        let url = s.url.lock().unwrap().clone();
        let (mut stop, mut other) = (false, false);
        // Keys are for Google only. So nobody gets to OneDrive in three steps.
        let (cloud, own) = (s.cloud, s.cloud == Cloud::Google);
        card(ui, |ui| {
            let text = cloud.say("Sign in on Google's page");
            if own {
                next_step(ui, 2, &text)
            } else {
                heading(ui, &text)
            }
            let text = "Waiting for you to sign in and allow Google Drive.";
            waiting(ui, &cloud.say(text));
            self.browser_buttons(ui, &url);
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                other = own && ui.button("Use another key").clicked();
                if self.env.browsers.is_empty()
                    && ui
                        .button("Copy the link")
                        .on_hover_text("If no browser opened")
                        .clicked()
                {
                    ui.ctx().copy_text(url)
                }
                stop = ui.button("Cancel").clicked();
            });
        });
        if stop {
            self.signing = None
        }
        if other {
            self.another_key()
        }
        true
    }

    /// The last problem, until the user presses OK.
    pub fn problem_card(&mut self, ui: &mut Ui) {
        if self.problem.is_empty() {
            return;
        }
        let p = pal(ui);
        let mut done = false;
        card(ui, |ui| {
            ui.horizontal(|ui| {
                badge(ui, Icon::Warn, p.amber, 34.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    done = ui.button("OK").clicked();
                    ui.with_layout(
                        Layout::left_to_right(Align::Center),
                        |ui| ui.add(Label::new(&self.problem).wrap()),
                    );
                });
            })
        });
        if done {
            self.problem.clear()
        }
    }

    /// The very first page.
    pub fn welcome(&mut self, ui: &mut Ui) {
        let second = self.other_used();
        // Without a drive, this page is for both. Google has a key.
        if !second && self.signing.is_none() && self.closing.is_none() {
            self.turn_to(Cloud::Google)
        }
        let cloud = self.env.cloud;
        let (google, onedrive) = match second {
            true => (cloud == Cloud::Google, cloud == Cloud::OneDrive),
            false => (true, self.other.is_some() && self.can_onedrive()),
        };
        ui.spacing_mut().item_spacing.y = 14.0;
        self.back_button(ui);
        let (r, _) = ui.allocate_exact_size(
            vec2(ui.available_width(), 110.0),
            Sense::hover(),
        );
        gradient(
            ui.painter(),
            r,
            20.0,
            Color32::from_rgb(0xB8, 0x3A, 0x08),
            Color32::from_rgb(0xE8, 0x6A, 0x22),
        );
        let logo = self
            .big_logo
            .get_or_insert_with(|| {
                ui.ctx().load_texture(
                    "big",
                    Logo::load().image(256),
                    TextureOptions::LINEAR,
                )
            })
            .id();
        let at = r.left_center() + vec2(60.0, 0.0);
        ui.painter().circle_filled(
            at,
            40.0,
            Color32::from_rgb(0xFF, 0xF4, 0xEC),
        );
        ui.painter().image(
            logo,
            Rect::from_center_size(at, Vec2::splat(62.0)),
            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
            Color32::WHITE,
        );
        let mut text =
            ui.new_child(UiBuilder::new().max_rect(Rect::from_min_max(
                pos2(r.left() + 120.0, r.top() + 26.0),
                r.right_bottom() - vec2(20.0, 12.0),
            )));
        text.label(
            RichText::new(match (google, onedrive) {
                (true, true) => {
                    "Your Google Drive or OneDrive, on this computer"
                }
                (true, false) => "Your Google Drive, on this computer",
                _ => "Your OneDrive, on this computer",
            })
            .font(bold(19.0))
            .color(Color32::WHITE),
        );
        text.label(
            RichText::new(
                "After signing in, you choose what to sync and how. Nothing \
                    is downloaded before that.",
            )
            .size(13.0)
            .color(Color32::WHITE),
        );

        self.problem_card(ui);
        if self.signing_card(ui) {
            return;
        }
        let key = google && self.can_sign_in();
        let mut other = false;
        card(ui, |ui| {
            ui.vertical_centered(|ui| {
                if self.closing.is_some() {
                    ui.spinner();
                    dim(ui, "Finishing the last transfer");
                } else {
                    if google && primary(ui, "Sign in with Google").clicked() {
                        self.sign_in_button(Cloud::Google);
                    }
                    if onedrive
                        && primary(ui, "Sign in with Microsoft").clicked()
                    {
                        self.sign_in_button(Cloud::OneDrive);
                    }
                }
                #[cfg(any(test, debug_assertions))]
                if ui.button("Try the demo").clicked() {
                    self.start_demo(false)
                }
                // without a key, signing in asks for one anyway
                if key {
                    other = ui.button("Use another key").clicked()
                }
            });
        });
        if other {
            self.another_key()
        }
        disclaimer(ui);
    }

    /// The key files in the downloads. A new one is seen within two seconds.
    fn key_files(&mut self) -> Vec<KeyFile> {
        let fresh = Duration::from_secs(if cfg!(test) { 0 } else { 2 });
        match &self.key_files {
            Some((at, files)) if at.elapsed() < fresh => files.clone(),
            _ => {
                let dir = self.env.downloads.as_deref();
                let files = dir.map(key_files).unwrap_or_default();
                self.key_files = Some((Instant::now(), files.clone()));
                files
            }
        }
    }

    /// Opens the dialog for the key file.
    pub fn choose_file(&mut self) {
        self.chooser =
            Some(Chooser::new(self.env.downloads.clone(), dirs::home_dir()));
    }

    /// Explains how to get a key from Google, and takes it.
    pub fn own_key_page(&mut self, ui: &mut Ui) {
        let p = pal(ui);
        let mut found = ui.input(|i| {
            i.raw
                .dropped_files
                .first()
                .map(|f| f.path().display().to_string())
        });
        self.problem_card(ui);
        card(ui, |ui| {
            next_step(ui, 1, "Get your free key from Google");
            ui.label("On Google's page, click:");
            for (n, text) in [
                ("1", "Desktop app"),
                ("2", "Accept the terms, then Continue"),
                ("3", "Download JSON"),
            ] {
                ui.horizontal(|ui| {
                    number(ui, n);
                    ui.label(
                        RichText::new(text).font(bold(16.0)).color(p.text),
                    );
                });
            }
            dim(ui, "Use the Google account whose Drive you want to sync.");
            let mut asked = if self.key_wanted.is_some() {
                waiting(ui, "Waiting for the download");
                self.browser_buttons(ui, PERSONAL)
            } else {
                false
            };
            let again = self.key_wanted.is_some();
            let open = if again {
                ui.button("Open the page again")
            } else {
                primary(ui, "Open Google's page")
            };
            if open.clicked() {
                self.browse(PERSONAL);
                asked = true
            }
            if asked {
                self.key_wanted = Some(SystemTime::now())
            }
        });
        let files = self.key_files();
        // just made and downloaded: no need to ask
        if let Some(k) = files.first().filter(|k| {
            matches!((k.changed, self.key_wanted), (Some(c), Some(w)) if c >= w)
        }) {
            found = Some(k.path.display().to_string())
        }
        card(ui, |ui| {
            heading(ui, "Do you have a key already?");
            let used = self.key();
            for k in files.iter().take(6) {
                ui.horizontal(|ui| {
                    if ui.button(format!("Use {}", k.project)).clicked() {
                        found = Some(k.path.display().to_string())
                    }
                    let age = k
                        .changed
                        .and_then(|t| t.elapsed().ok())
                        .map_or(String::new(), |a| ago(a.as_secs()));
                    let last = if used.as_ref() == Some(&k.id) {
                        ", used last time"
                    } else {
                        ""
                    };
                    dim(ui, format!("downloaded {age}{last}"));
                });
            }
            if ui.button("Choose a file").clicked() {
                self.choose_file();
            }
        });
        if ui.button("Back").clicked() {
            (self.own_key, self.key_wanted) = (false, None)
        }
        match self.chooser.as_mut().map(|c| c.show(ui.ctx())) {
            Some(Choice::Closed) => self.chooser = None,
            Some(Choice::File(f)) => {
                self.chooser = None;
                found = Some(f.display().to_string())
            }
            _ => {}
        }
        // a download may arrive
        ui.ctx().request_repaint_after(Duration::from_secs(2));
        if let Some(text) = found {
            match read_key(&text) {
                Ok(k) => {
                    self.chooser = None;
                    (self.own_key, self.key_wanted) = (false, None);
                    // the browser is in front: the story goes on there
                    self.begin_sign_in(Some(k));
                }
                Err(e) => self.problem = e,
            }
        }
    }
}
