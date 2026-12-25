//! Before the first sync: signing in, the user's own key, and choosing folders.

use crate::art::Cloud;
use crate::chooser::{Choice, Chooser};
use crate::icons::Icon;
use crate::settings::SignedIn;
use crate::theme::*;
use crate::tree::{folder_tree, Chosen};
use crate::ui::{ago, size, Gui};
use crate::worker::{Cmd, Phase, Worker};
use eframe::egui::*;
use gosync_core::remote::RemoteError;
use gosync_core::{BothChanged, OneSide, Rules};
use gosync_google::{
    sign_in, Account, ClientKey, Google, SignInError, DRIVE_OFF,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// Where Google lets people make a key of their own.
const PERSONAL: &str =
    "https://console.cloud.google.com/auth/overview/personal";
/// How often to look whether Drive has been switched on for the key.
const LOOK_AGAIN: Duration =
    Duration::from_secs(if cfg!(test) { 0 } else { 10 });

/// A sign-in going on in the browser.
pub struct Signing {
    /// Set to give up waiting.
    cancel: Arc<AtomicBool>,
    /// The link, in case no browser opened.
    url: Arc<Mutex<String>>,
    answer: Receiver<Answer>,
}

/// What came of a sign-in.
pub enum Answer {
    Yes(SignedIn),
    /// Signed in, but Google Drive is not switched on for the key.
    DriveOff(Account),
    /// It did not work. An empty text: the user cancelled it.
    No(String),
}

/// Signed in, and waiting for the user to switch on Drive.
pub struct DriveOff {
    account: Account,
    /// When Google was last asked whether Drive is on.
    looked: Instant,
    answer: Option<Receiver<Answer>>,
}

/// The choices, in the same words everywhere.
pub const EDITED_ON_BOTH: &[(BothChanged, &str)] = &[
    (BothChanged::KeepBoth, "Keep both versions"),
    (BothChanged::Newest, "Keep the newer one"),
    (BothChanged::Drive, "Keep Drive's"),
    (BothChanged::Here, "Keep this computer's"),
];
pub const DELETED_HERE: &[(OneSide, &str)] = &[
    (OneSide::DeleteToo, "Delete it on Drive too"),
    (OneSide::BringBack, "Bring it back"),
];
pub const DELETED_ON_DRIVE: &[(OneSide, &str)] = &[
    (OneSide::DeleteToo, "Delete it here too"),
    (OneSide::BringBack, "Bring it back"),
];

/// What the user must decide before the first sync. Nothing is chosen for them.
#[derive(Clone, Copy, Default)]
pub struct Answers {
    two_way: Option<bool>,
    edited: Option<BothChanged>,
    deleted_here: Option<OneSide>,
    deleted_on_drive: Option<OneSide>,
}

impl Answers {
    /// Everything together, once all questions are answered.
    fn all(&self) -> Option<(bool, Rules)> {
        Some((
            self.two_way?,
            Rules {
                both_changed: self.edited?,
                deleted_here: self.deleted_here?,
                deleted_on_drive: self.deleted_on_drive?,
            },
        ))
    }
}

/// Asks Google whose Drive it is.
pub fn look(account: Account, ep: gosync_google::Endpoints) -> Answer {
    match Google::new(account.clone(), ep).about() {
        Ok(about) => Answer::Yes(SignedIn::new(account, &about)),
        Err(RemoteError::Other(e)) if e == DRIVE_OFF => {
            Answer::DriveOff(account)
        }
        Err(e) => Answer::No(e.to_string()),
    }
}

impl Drop for Signing {
    /// Forgetting about a sign-in also ends it.
    fn drop(&mut self) {
        self.cancel.store(true, Relaxed)
    }
}

/// Text or the path of a file, as typed, pasted or dropped.
pub fn read_key(text: &str) -> Result<ClientKey, String> {
    let t = text.trim().trim_matches('"');
    let path = t.strip_prefix("file://").unwrap_or(t);
    if !t.starts_with('{') && Path::new(path).is_file() {
        let is_small = std::fs::metadata(path).is_ok_and(|m| m.len() < 100_000);
        let inside = if is_small {
            std::fs::read_to_string(path).ok()
        } else {
            None
        };
        return ClientKey::parse(
            &inside.ok_or("This is not a key file from Google")?,
        );
    }
    ClientKey::parse(t)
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
                    .unwrap_or("without a name")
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

/// The first part of a client ID, enough to find it on Google's page.
fn short_id(id: &str) -> String {
    let start = id.split('.').next().unwrap_or_default();
    match start.char_indices().nth(22) {
        Some((end, _)) => format!("{}…", &start[..end]),
        None => start.into(),
    }
}

/// Room on the disk that will hold `folder`, which may not exist yet.
pub fn free_space(folder: &Path) -> Option<u64> {
    folder
        .ancestors()
        .find(|p| p.is_dir())
        .and_then(|p| fs4::available_space(p).ok())
}

/// What the licence says about warranty, in plain words and hard to miss.
pub fn disclaimer(ui: &mut Ui) {
    let p = pal(ui);
    let glow = p
        .card
        .lerp_to_gamma(Color32::from_rgb(0xF5, 0x9E, 0x0B), 0.14);
    let link = "https://www.gnu.org/licenses/old-licenses/gpl-2.0.html";
    let frame = Frame::new()
        .fill(glow)
        .stroke(Stroke::new(2.0, p.amber))
        .corner_radius(14)
        .inner_margin(18);
    frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_top(|ui| {
            badge(ui, Icon::Warn, p.amber, 56.0);
            ui.add_space(6.0);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 5.0;
                ui.label(
                    RichText::new("No warranty. Use at your own risk.")
                        .font(bold(20.0))
                        .color(p.text),
                );
                ui.label(
                    RichText::new(
                        "GoSync is free software, provided \"as is\", without \
                            warranty of any kind. As far as the law allows, \
                            the authors are not responsible for any damage \
                            from using it, including lost or damaged files.",
                    )
                    .color(p.text),
                );
                ui.label(
                    RichText::new(
                        "Syncing is not a backup. Keep a separate copy of \
                            files you cannot lose.",
                    )
                    .font(bold(14.0))
                    .color(p.text),
                );
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    dim(ui, "Full terms:");
                    ui.hyperlink_to(
                        RichText::new(
                            "GNU General Public License, version 2 or later",
                        )
                        .size(13.0)
                        .color(p.accent),
                        link,
                    );
                });
            });
        });
    });
}

impl Gui {
    /// The user's own key goes before the one built into the program.
    fn app_key(&self) -> Option<ClientKey> {
        self.env.load_key().or_else(ClientKey::builtin)
    }

    /// Opens the browser. The answer is picked up by `poll_sign_in`.
    pub fn begin_sign_in(&mut self, key: ClientKey) {
        let (send, answer) = channel();
        let (cancel, url) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(Mutex::new(String::new())),
        );
        let (env, wake, c, u, browser) = (
            self.env.clone(),
            self.wake.clone(),
            cancel.clone(),
            url.clone(),
            self.browser(),
        );
        std::thread::spawn(move || {
            let result = sign_in(
                &key,
                &env.google,
                |to| {
                    *u.lock().unwrap() = to.into();
                    env.browse(&browser, to);
                },
                &c,
            );
            let result = match result {
                Ok(account) => look(account, env.google.clone()),
                Err(SignInError::Cancelled) => Answer::No(String::new()),
                Err(e) => Answer::No(e.to_string()),
            };
            let _ = send.send(result);
            wake();
        });
        self.problem.clear();
        self.drive_off = None;
        self.signing = Some(Signing {
            cancel,
            url,
            answer,
        });
    }

    /// The name of the browser the user has chosen, or nothing.
    fn browser(&self) -> String {
        match &self.saved {
            Some(s) => s.browser.clone(),
            None => self.env.load_settings().browser,
        }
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
        dim(
            ui,
            "Not the right browser? Click the one you use for Google:",
        );
        ui.horizontal_wrapped(|ui| {
            for b in &self.env.browsers {
                if ui.button(&b.name).clicked() {
                    chosen = Some(b.name.clone())
                }
            }
        });
        let Some(name) = chosen else { return false };
        let mut s = self
            .saved
            .clone()
            .unwrap_or_else(|| self.env.load_settings());
        s.browser = name;
        if let Err(e) = self.env.save_settings(&s) {
            self.problem = format!("The settings could not be saved: {e}")
        }
        self.saved = Some(s);
        self.browse(url);
        true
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
    pub fn sign_in_button(&mut self) {
        match self.app_key() {
            Some(k) => self.begin_sign_in(k),
            None => self.own_key = true,
        }
    }

    /// Remembers the sign-in and starts to work with it.
    fn signed_in(&mut self, who: SignedIn) {
        if let Some(before) = self.who.as_ref().filter(|b| b.email != who.email)
        {
            self.problem = format!(
                "You signed in as {}, but this folder belongs to {}. To change \
                    accounts, sign out first.",
                who.email, before.email
            );
            return;
        }
        if let Err(e) = self.env.save_account(&who) {
            self.problem = format!("The sign-in could not be saved: {e}");
            return;
        }
        // ends an old one before the new one opens the same record
        self.worker = None;
        self.worker = Some(Worker::google(
            &self.env,
            &who,
            &self.env.load_settings(),
            self.wake.clone(),
        ));
        self.who = Some(who);
    }

    /// Looks for news from the browser. Called on every frame.
    pub fn poll_sign_in(&mut self, ctx: &Context) {
        if self.closing.as_ref().is_some_and(|c| c.is_finished()) {
            self.closing = None
        }
        let mut news = None;
        if let Some(a) =
            self.signing.as_ref().and_then(|s| s.answer.try_recv().ok())
        {
            self.signing = None;
            // The browser is in front now, but the story goes on here.
            ctx.send_viewport_cmd(ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(ViewportCommand::Focus);
            ctx.send_viewport_cmd(ViewportCommand::RequestUserAttention(
                UserAttentionType::Informational,
            ));
            news = Some(a);
        } else if let Some(d) = &mut self.drive_off {
            if let Some(a) = d.answer.as_ref().and_then(|a| a.try_recv().ok()) {
                // A lost connection is no reason to start over.
                news = Some(if let Answer::No(_) = a {
                    Answer::DriveOff(d.account.clone())
                } else {
                    a
                });
            } else if d.answer.is_none() && d.looked.elapsed() >= LOOK_AGAIN {
                let (send, answer) = channel();
                let (account, ep, wake) = (
                    d.account.clone(),
                    self.env.google.clone(),
                    self.wake.clone(),
                );
                std::thread::spawn(move || {
                    let _ = send.send(look(account, ep));
                    wake();
                });
                d.answer = Some(answer);
            }
            ctx.request_repaint_after(Duration::from_secs(1));
        }
        match news {
            Some(Answer::Yes(who)) => {
                self.drive_off = None;
                self.signed_in(who)
            }
            Some(Answer::DriveOff(account)) => {
                self.drive_off = Some(DriveOff {
                    account,
                    looked: Instant::now(),
                    answer: None,
                })
            }
            Some(Answer::No(e)) => self.problem = e,
            None => {}
        }
    }

    /// Asks the user to switch on Drive for the key.
    fn drive_off_card(&mut self, ui: &mut Ui) {
        let Some(d) = &self.drive_off else { return };
        let (page, p) = (d.account.key.drive_page(), pal(ui));
        let (mut stop, mut other) = (false, false);
        card(ui, |ui| {
            ui.horizontal(|ui| {
                badge(ui, Icon::Cloud, p.accent, 48.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    ui.label(
                        RichText::new("One more step: switch on Google Drive")
                            .font(bold(20.0))
                            .color(p.text),
                    );
                    ui.label(
                        "You are signed in, but your key may not use Google \
                            Drive yet. Open Google's page and press \
                            \"Enable\".",
                    );
                });
            });
            ui.horizontal(|ui| {
                if primary(ui, "Open Google's page").clicked() {
                    self.browse(&page)
                }
                other = ui.button("Use another key").clicked();
                stop = ui.button("Cancel").clicked();
            });
            self.browser_buttons(ui, &page);
            ui.horizontal(|ui| {
                ui.add(Spinner::new().size(18.0).color(ORANGE));
                dim(
                    ui,
                    "GoSync goes on by itself as soon as Drive is on. Google \
                        can take a few minutes.",
                );
            });
        });
        if stop {
            self.drive_off = None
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
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.add(Spinner::new().size(26.0).color(ORANGE));
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    heading(ui, "Continue in your browser");
                    dim(
                        ui,
                        "Choose your Google account and tick the box for \
                            Google Drive. GoSync never sees your password.",
                    );
                });
            });
            self.browser_buttons(ui, &url);
            ui.horizontal(|ui| {
                other = ui
                    .button("Use another key")
                    .on_hover_text("If Google shows an error for this one")
                    .clicked();
                if ui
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
        ui.spacing_mut().item_spacing.y = 14.0;
        let (r, _) = ui.allocate_exact_size(
            vec2(ui.available_width(), 196.0),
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
                    Cloud::load().image(256),
                    TextureOptions::LINEAR,
                )
            })
            .id();
        let at = r.left_center() + vec2(104.0, 0.0);
        ui.painter().circle_filled(
            at,
            72.0,
            Color32::from_rgb(0xFF, 0xF4, 0xEC),
        );
        ui.painter().image(
            logo,
            Rect::from_center_size(at, Vec2::splat(112.0)),
            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
            Color32::WHITE,
        );
        let mut text =
            ui.new_child(UiBuilder::new().max_rect(Rect::from_min_max(
                pos2(r.left() + 208.0, r.top() + 48.0),
                r.right_bottom() - vec2(24.0, 20.0),
            )));
        text.label(
            RichText::new("Your Google Drive, on this computer")
                .font(bold(25.0))
                .color(Color32::WHITE),
        );
        text.label(
            RichText::new(
                "GoSync starts by only downloading. Nothing on Drive changes \
                    unless you turn that on later.",
            )
            .size(15.0)
            .color(Color32::WHITE),
        );

        self.problem_card(ui);
        if self.signing_card(ui) {
            return;
        }
        let key = self.app_key();
        let mut other = false;
        card(ui, |ui| {
            heading(ui, "Sign in");
            dim(
                ui,
                "Your browser opens Google's own sign-in page. After that you \
                    choose which folders to sync.",
            );
            ui.horizontal(|ui| {
                if self.closing.is_some() {
                    ui.spinner();
                    dim(ui, "Finishing the last transfer");
                } else if primary(ui, "Sign in with Google").clicked() {
                    self.sign_in_button();
                }
                #[cfg(any(test, debug_assertions))]
                if ui.button("Try the demo").clicked() {
                    self.start_demo(false)
                }
                // without a key, signing in asks for one anyway
                if key.is_some() {
                    other = ui.button("Use another key").clicked()
                }
            });
            if let Some(k) = &key {
                dim(ui, &format!("With the key {}", short_id(&k.id)))
            }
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
        title(
            ui,
            "Your own Google key",
            if ClientKey::builtin().is_none() {
                "Google wants a key for every app. Yours is free, takes a \
                    minute, and you only do this once."
            } else {
                "GoSync then uses your key instead of its own."
            },
        );
        self.problem_card(ui);
        let step = |ui: &mut Ui, n: &str, head: &str, text: &str| {
            ui.horizontal(|ui| {
                let (r, _) =
                    ui.allocate_exact_size(Vec2::splat(34.0), Sense::hover());
                ui.painter().circle_filled(r.center(), 17.0, p.soft);
                ui.painter().text(
                    r.center(),
                    Align2::CENTER_CENTER,
                    n,
                    bold(16.0),
                    p.accent,
                );
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    heading(ui, head);
                    dim(ui, text);
                });
            });
        };
        card(ui, |ui| {
            step(
                ui,
                "1",
                "Make a key",
                "On Google's page: choose \"Desktop app\", accept the terms, \
                    press \"Continue\", then \"Download JSON\". Be signed in \
                    there with the account whose Drive you want to sync: \
                    the key works only with that one.",
            );
            let mut asked = primary(ui, "Open Google's page").clicked();
            if asked {
                self.browse(PERSONAL)
            }
            asked |= self.browser_buttons(ui, PERSONAL);
            if asked {
                self.key_wanted = Some(SystemTime::now())
            }
        });
        card(ui, |ui| {
            step(
                ui,
                "2",
                "Sign in with it",
                "GoSync goes on by itself as soon as the file is in your \
                    downloads, and opens the sign-in. If you have a key file \
                    already, choose it here or drop it on this window.",
            );
            let files = self.key_files();
            if let Some(since) = self.key_wanted {
                ui.horizontal(|ui| {
                    ui.add(Spinner::new().size(18.0).color(ORANGE));
                    dim(ui, "Waiting for the key file");
                });
                // just made and downloaded: no need to ask
                if let Some(k) = files.first().filter(|k| {
                    k.changed.is_some_and(|changed| changed >= since)
                }) {
                    found = Some(k.path.display().to_string())
                }
            }
            let ready = files.first().map(|k| k.path.clone());
            if files.len() > 1 {
                dim(ui, "There are several in your downloads. Which one?");
                let used = self.env.load_key().map(|k| k.id);
                for k in files.iter().take(6) {
                    ui.horizontal(|ui| {
                        let name = format!("Use {}", k.project);
                        if ui.button(name).clicked() {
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
                        dim(ui, &format!("{}, {age}{last}", short_id(&k.id)));
                    });
                }
            }
            ui.horizontal_wrapped(|ui| {
                if let (Some(f), 1) = (&ready, files.len()) {
                    if primary(ui, "Use the key file in Downloads")
                        .on_hover_text(f.display().to_string())
                        .clicked()
                    {
                        found = Some(f.display().to_string());
                    }
                }
                let clicked = if ready.is_some() {
                    ui.button("Choose a file")
                } else {
                    ui.button("Choose a file")
                }
                .clicked();
                if clicked {
                    self.choose_file();
                }
            });
            let label = ui
                .label(
                    RichText::new("Or paste the client ID")
                        .size(12.0)
                        .color(p.dim),
                )
                .id;
            ui.horizontal(|ui| {
                let edit = TextEdit::singleline(&mut self.key_text)
                    .hint_text("something.apps.googleusercontent.com")
                    .desired_width(ui.available_width() - 110.0)
                    .margin(Margin::symmetric(10, 8))
                    .background_color(p.soft);
                ui.add(edit).labelled_by(label);
                if ui.button("Use this").clicked() {
                    found = Some(self.key_text.clone())
                }
            });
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
            match read_key(&text).and_then(|k| {
                self.env.save_key(&k).map(|()| k).map_err(|e| e.to_string())
            }) {
                Ok(k) => {
                    self.key_text.clear();
                    self.chooser = None;
                    (self.own_key, self.key_wanted) = (false, None);
                    // the browser is in front: the story goes on there
                    self.begin_sign_in(k);
                }
                Err(e) => self.problem = e,
            }
        }
    }

    /// Signed in for the first time: what to sync, how, and where to.
    pub fn setup(&mut self, ui: &mut Ui) {
        let p = pal(ui);
        ui.spacing_mut().item_spacing.y = 14.0;
        let (phase, rows, email, error, folder) = {
            let v = self.w().view();
            (
                v.phase,
                v.folders.clone(),
                v.about.email.clone(),
                v.error.clone(),
                v.folder.clone(),
            )
        };
        title(
            ui,
            "What do you want to sync?",
            "Nothing is downloaded until you press Start.",
        );
        let mut out = false;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            dim(ui, "Signed in as");
            ui.label(RichText::new(&email).font(bold(16.0)).color(p.text));
            ui.add_space(8.0);
            out = ui
                .button("Sign out")
                .on_hover_text("To use another account or another key")
                .clicked();
        });
        if out {
            return self.sign_out();
        }
        if !error.is_empty()
            || matches!(phase, Phase::Offline | Phase::Stuck | Phase::SignedOut)
        {
            card(ui, |ui| {
                ui.horizontal(|ui| {
                    badge(ui, Icon::Warn, p.amber, 34.0);
                    ui.label(match phase {
                        Phase::Offline if error.is_empty() => {
                            "Google cannot be reached. GoSync tries again \
                                every 30 seconds."
                        }
                        Phase::SignedOut => {
                            "Google signed you out. Please sign in again."
                        }
                        _ => &error,
                    });
                    if ui.button("Try again").clicked() {
                        self.w().send(Cmd::Sync)
                    }
                })
            });
        }
        if rows.is_empty() {
            card(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.add(Spinner::new().size(24.0).color(ORANGE));
                    dim(
                        ui,
                        "Reading the list of your files. This can take a \
                            minute for a large Drive.",
                    );
                })
            });
            return;
        }
        if self.where_to.is_empty() {
            self.where_to = folder.display().to_string()
        }
        let mut draft = self.draft.take().unwrap_or_default();
        card(ui, |ui| {
            folder_tree(ui, &rows, &mut draft, &mut self.open);
        });
        card(ui, |ui| {
            let a = &mut self.answers;

            /// A question with a few answers side by side.
            fn ask<T: Copy + PartialEq>(
                ui: &mut Ui,
                what: &str,
                about: &str,
                now: &mut Option<T>,
                all: &[(T, &str)],
            ) {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 5.0;
                    heading(ui, what);
                    dim(ui, about);
                    let all: Vec<_> =
                        all.iter().map(|(v, name)| (Some(*v), *name)).collect();
                    ui.horizontal(|ui| segments(ui, now, &all));
                });
            }
            ask(
                ui,
                "Which way should files go?",
                "Download only never changes anything on Drive.",
                &mut a.two_way,
                &[(false, "Download only"), (true, "Both ways")],
            );
            ask(
                ui,
                "If a file was edited here and on Drive?",
                "The version that is replaced goes to GoSync's trash or \
                    Drive's version history.",
                &mut a.edited,
                EDITED_ON_BOTH,
            );
            let about = if a.two_way == Some(false) {
                "Only used if you switch to Both ways later."
            } else {
                "The file is still on Drive."
            };
            ask(
                ui,
                "If you delete a file on this computer?",
                about,
                &mut a.deleted_here,
                DELETED_HERE,
            );
            ask(
                ui,
                "If a file is deleted on Drive?",
                "The file is still on this computer.",
                &mut a.deleted_on_drive,
                DELETED_ON_DRIVE,
            );
            dim(ui, "You can change all of this later in Settings.");
        });
        let answers = self.answers.all();
        let to = PathBuf::from(self.where_to.trim());
        let (choice, free) = (Chosen::new(&rows, &draft), free_space(&to));
        let need = choice.total();
        // Leaves some room, like the engine does.
        let fits = free.is_none_or(|f| f > need.saturating_add(500_000_000));
        let mut start = false;
        disclaimer(ui);
        card(ui, |ui| {
            let label = ui
                .label(
                    RichText::new("Folder on this computer")
                        .font(bold(15.0))
                        .color(p.text),
                )
                .id;
            ui.add(
                TextEdit::singleline(&mut self.where_to)
                    .desired_width(f32::INFINITY)
                    .margin(Margin::symmetric(10, 8))
                    .background_color(p.soft),
            )
            .labelled_by(label);
            if std::fs::read_dir(&to).is_ok_and(|mut d| d.next().is_some()) {
                dim(
                    ui,
                    "This folder already has files in it. If one differs from \
                        Drive, it counts as edited on both, and your answer \
                        above decides.",
                );
            }
            ui.horizontal(|ui| {
                ui.add_enabled_ui(
                    fits && !choice.nothing()
                        && answers.is_some()
                        && to.is_absolute(),
                    |ui| start = primary(ui, "Start").clicked(),
                );
                let text = if choice.nothing() {
                    "Tick what you want to sync".into()
                } else if fits && answers.is_none() {
                    "Please answer the questions above".into()
                } else {
                    format!(
                        "{} to sync, {} free on this disk",
                        size(need),
                        free.map_or("?".into(), size)
                    )
                };
                ui.label(
                    RichText::new(if fits {
                        text
                    } else {
                        format!("{text}. Please untick some folders")
                    })
                    .color(if fits {
                        p.dim
                    } else {
                        p.red
                    }),
                );
            });
            dim(
                ui,
                "Google Docs, Sheets and Slides stay online; they are not \
                    files that can be copied.",
            );
        });
        if let (true, true, Some((two_way, rules))) =
            (start, self.worker.is_some(), answers)
        {
            self.w().send(Cmd::Start {
                picks: std::mem::take(&mut draft),
                folder: to,
                two_way,
                rules,
            });
            self.answers = Answers::default();
            self.where_to.clear();
        }
        self.draft = Some(draft).filter(|d| *d != Default::default());
    }
}
