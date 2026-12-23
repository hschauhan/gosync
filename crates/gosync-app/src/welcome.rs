//! Before the first sync: signing in, the user's own key, and choosing folders.

use crate::art::Cloud;
use crate::chooser::{Choice, Chooser};
use crate::icons::{self, Icon};
use crate::settings::SignedIn;
use crate::theme::*;
use crate::ui::{count, size, Gui};
use crate::worker::{Cmd, FolderRow, Phase, Worker};
use eframe::egui::*;
use gosync_core::remote::RemoteError;
use gosync_google::{
    sign_in, Account, ClientKey, Google, SignInError, DRIVE_OFF,
};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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

enum Answer {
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

/// Asks Google whose Drive it is.
fn look(account: Account, ep: gosync_google::Endpoints) -> Answer {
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
fn read_key(text: &str) -> Result<ClientKey, String> {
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

/// The key file that was downloaded last. Google names them all alike.
fn newest_key_file(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.starts_with("client_secret") && n.ends_with(".json")
        })
        .max_by_key(|e| e.metadata().and_then(|m| m.modified()).ok())
        .map(|e| e.path())
}

/// Room on the disk that will hold `folder`, which may not exist yet.
fn free_space(folder: &Path) -> Option<u64> {
    folder
        .ancestors()
        .find(|p| p.is_dir())
        .and_then(|p| fs4::available_space(p).ok())
}

/// Bytes in all folders that are ticked.
pub fn chosen(rows: &[FolderRow], excluded: &HashSet<String>) -> u64 {
    let (mut sum, mut off) = (0, None::<String>);
    for r in rows {
        if off.as_ref().is_some_and(|o| !r.path.starts_with(o)) {
            off = None
        }
        if off.is_none() && excluded.contains(&r.id) {
            off = Some(format!("{}/", r.path))
        }
        if off.is_none() {
            sum += r.own_bytes
        }
    }
    sum
}

/// Folders with tick boxes. `open` holds the ones that show what is in them.
pub fn folder_tree(
    ui: &mut Ui,
    rows: &[FolderRow],
    excluded: &mut HashSet<String>,
    open: &mut HashSet<String>,
) {
    let small = rows.len() <= 30;
    ui.spacing_mut().item_spacing.y = 2.0;
    let (mut off, mut closed) = (None::<String>, None::<String>);
    for r in rows.iter().skip(1) {
        if off.as_ref().is_some_and(|o| !r.path.starts_with(o)) {
            off = None
        }
        if closed.as_ref().is_some_and(|c| !r.path.starts_with(c)) {
            closed = None
        }
        if closed.is_none() {
            let (depth, name) = (
                r.path.matches('/').count(),
                r.path.rsplit('/').next().unwrap_or(&r.path),
            );
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                ui.add_space(depth as f32 * 24.0);
                // In a short list everything starts open, and `open` holds the
                // closed ones.
                let is_open = open.contains(&r.id) != small;
                if arrow(ui, r.has_folders, is_open, name)
                    && !open.remove(&r.id)
                {
                    open.insert(r.id.clone());
                }
                let mut on = off.is_none() && !excluded.contains(&r.id);
                let note = format!(
                    "{}, {}",
                    count(r.files, "file", "files"),
                    size(r.bytes)
                );
                if tick(ui, &mut on, off.is_none(), Icon::Folder, name, &note)
                    .changed()
                {
                    if on {
                        excluded.remove(&r.id);
                    } else {
                        excluded.insert(r.id.clone());
                    }
                }
                if r.has_folders && !is_open {
                    closed = Some(format!("{}/", r.path))
                }
            });
        }
        if off.is_none() && excluded.contains(&r.id) {
            off = Some(format!("{}/", r.path))
        }
    }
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
        let (env, wake, c, u) = (
            self.env.clone(),
            self.wake.clone(),
            cancel.clone(),
            url.clone(),
        );
        std::thread::spawn(move || {
            let result = sign_in(
                &key,
                &env.google,
                |to| {
                    *u.lock().unwrap() = to.into();
                    (env.open)(to);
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
        let mut stop = false;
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
                    (self.env.open)(&page)
                }
                if ui.button("Copy the link").clicked() {
                    ui.ctx().copy_text(page.clone())
                }
                stop = ui.button("Cancel").clicked();
            });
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
    }

    /// The card shown while the browser is open. True if there is one.
    pub fn signing_card(&mut self, ui: &mut Ui) -> bool {
        if self.drive_off.is_some() {
            self.drive_off_card(ui);
            return true;
        }
        let Some(s) = &self.signing else { return false };
        let url = s.url.lock().unwrap().clone();
        let mut stop = false;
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
            ui.horizontal(|ui| {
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
        let p = pal(ui);
        ui.spacing_mut().item_spacing.y = 14.0;
        if self.own_key {
            return self.own_key_page(ui);
        }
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
        let has_key = self.app_key().is_some();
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
                if ui.button("Try the demo").clicked() {
                    self.start_demo(false)
                }
            });
        });
        let text = if has_key {
            "Use a different Google key"
        } else {
            "Use my own Google key"
        };
        if ui
            .add(Button::new(RichText::new(text).color(p.accent)).frame(false))
            .clicked()
        {
            self.own_key = true
        }
        disclaimer(ui);
    }

    /// Opens the dialog for the key file.
    pub fn choose_file(&mut self) {
        self.chooser =
            Some(Chooser::new(self.env.downloads.clone(), dirs::home_dir()));
    }

    /// Explains how to get a key from Google, and takes it.
    fn own_key_page(&mut self, ui: &mut Ui) {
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
                "This copy of GoSync has no key of its own yet, so it needs \
                    one from you. It is free, and you only do this once."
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
                "Use the Google account whose Drive you want to sync. If \
                    Google asks for a type, choose \"Desktop app\". Then \
                    download the key file (.json).",
            );
            if ui.button("Open Google's page").clicked() {
                (self.env.open)(PERSONAL)
            }
        });
        card(ui, |ui| {
            step(
                ui,
                "2",
                "Load the key file",
                "Choose the file you downloaded, or drop it on this window. \
                    Your browser then opens for the sign-in.",
            );
            let ready = self.env.downloads.as_deref().and_then(newest_key_file);
            ui.horizontal_wrapped(|ui| {
                if let Some(f) = &ready {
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
                    primary(ui, "Choose a file")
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
            self.own_key = false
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
                    self.own_key = false;
                    self.begin_sign_in(k);
                }
                Err(e) => self.problem = e,
            }
        }
    }

    /// Signed in for the first time: what to sync, and where to.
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
            &format!(
                "Signed in as {email}. Nothing is downloaded until you press \
                    Start."
            ),
        );
        if !error.is_empty()
            || matches!(phase, Phase::Offline | Phase::Stuck | Phase::SignedOut)
        {
            card(ui, |ui| {
                ui.horizontal(|ui| {
                    badge(ui, Icon::Warn, p.amber, 34.0);
                    ui.label(match phase {
                        Phase::Offline => {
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
            if ui.button("Sign out").clicked() {
                self.sign_out()
            }
            return;
        }
        if self.where_to.is_empty() {
            self.where_to = folder.display().to_string()
        }
        let mut draft = self.draft.take().unwrap_or_default();
        card(ui, |ui| {
            if rows[0].own_bytes > 0 || rows[0].files > 0 {
                ui.horizontal(|ui| {
                    let (r, _) = ui
                        .allocate_exact_size(vec2(26.0, 26.0), Sense::hover());
                    icons::draw(
                        ui.painter(),
                        r.center(),
                        15.0,
                        Icon::Check,
                        p.accent,
                    );
                    dim(
                        ui,
                        format!(
                            "Always included: {} outside any folder, {}",
                            count(rows[0].files, "file", "files"),
                            size(rows[0].own_bytes)
                        ),
                    );
                });
            }
            folder_tree(ui, &rows, &mut draft, &mut self.open);
        });
        let to = PathBuf::from(self.where_to.trim());
        let (need, free) = (chosen(&rows, &draft), free_space(&to));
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
                    "This folder already has files in it. They stay; if one \
                        differs from Drive, you get both versions.",
                );
            }
            ui.horizontal(|ui| {
                ui.add_enabled_ui(fits && to.is_absolute(), |ui| {
                    start = primary(ui, "Start").clicked()
                });
                if ui.button("Sign out").clicked() {
                    self.sign_out()
                }
                let text = format!(
                    "{} to sync, {} free on this disk",
                    size(need),
                    free.map_or("?".into(), size)
                );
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
        if start && self.worker.is_some() {
            self.w().send(Cmd::Start {
                excluded: std::mem::take(&mut draft),
                folder: to,
            });
            self.where_to.clear();
        }
        self.draft = Some(draft).filter(|d| !d.is_empty());
    }
}
