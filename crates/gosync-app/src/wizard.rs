// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The first run: one question at a time, and a summary before anything is
//! downloaded. `gosync setup` asks the same in a terminal.

use crate::icons::Icon;
use crate::theme::*;
use crate::tree::{folder_tree, Chosen};
use crate::ui::Gui;
use crate::welcome::{free_space, no_warranty};
use eframe::egui::*;
use gosync_core::Picks;
#[cfg(debug_assertions)]
use gosync_core::{BothChanged, OneSide};
use gosync_service::cloud::Cloud;
use gosync_service::place::{meaning, Place};
pub use gosync_service::questions::*;
use gosync_service::worker::{can_show, Cmd, FolderRow, Phase};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Nobody looks into a folder while its name is still being typed.
const TYPING: Duration = Duration::from_millis(400);

/// The wizard in the window.
#[derive(Default)]
pub struct Wizard {
    pub answers: Answers,
    pub step: Step,
    /// Opened from the summary, and goes back there.
    pub changing: bool,
    /// What was typed last, and since when it is like that.
    typed: (PathBuf, Option<Instant>),
    /// The folder that gosyncd was asked about, and when.
    asked: Option<(PathBuf, Instant)>,
    /// The folder with files in it that the user has to decide about.
    full: Option<Place>,
}

/// What the buttons at the bottom did.
enum Press {
    Back,
    Next,
    SignOut,
}

/// One answer below the other, each with what it means.
fn ask<T: Copy + PartialEq>(
    ui: &mut Ui,
    now: &mut Option<T>,
    all: &[Choice<T>],
    cloud: Cloud,
) {
    ui.spacing_mut().item_spacing.y = 8.0;
    for (v, name, about) in all {
        if option(ui, *now == Some(*v), &cloud.say(name), &cloud.say(about))
            .clicked()
        {
            *now = Some(*v)
        }
    }
}

impl Gui {
    /// Signed in for the first time: a dialog in the middle of the window.
    pub fn wizard(&mut self, ui: &mut Ui) {
        let p = pal(ui);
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
        if self.where_to.is_empty() {
            self.where_to = folder.display().to_string()
        }
        self.look_inside(ui);
        let cloud = self.cloud();
        let steps = self.wizard.answers.steps();
        let step = self.wizard.step;
        let at = steps.iter().position(|s| *s == step).unwrap_or(0);

        let all = ui.max_rect().shrink(24.0);
        let dialog = Rect::from_center_size(
            all.center(),
            vec2(all.width().min(640.0), all.height().min(560.0)),
        );
        ui.painter().rect(
            dialog,
            16.0,
            p.card,
            Stroke::new(1.0, p.line),
            StrokeKind::Inside,
        );
        let inside = UiBuilder::new().max_rect(dialog.shrink(22.0));
        let press = ui
            .scope_builder(inside, |ui| {
                ui.horizontal(|ui| {
                    let text = format!("Step {} of {}", at + 1, steps.len());
                    ui.label(
                        RichText::new(text).font(bold(13.0)).color(p.accent),
                    );
                    ui.with_layout(
                        Layout::right_to_left(Align::Center),
                        |ui| dim(ui, &email),
                    );
                });
                title(ui, &cloud.say(step.question()), "");

                // The buttons stay where they are, whatever is above them.
                let high = 46.0;
                let room = ui.available_rect_before_wrap();
                let (page, foot) =
                    room.split_top_bottom_at_y(room.bottom() - high);
                ui.scope_builder(UiBuilder::new().max_rect(page), |ui| {
                    ScrollArea::vertical()
                        .id_salt(("wizard", at))
                        .auto_shrink(false)
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 10.0;
                            self.trouble(ui, phase, &error);
                            self.question(ui, step, &rows)
                        });
                });
                let ready = self.answered(step, &rows);
                let out = step == Step::Way || phase == Phase::SignedOut;
                let foot = UiBuilder::new()
                    .max_rect(foot.with_min_y(foot.top() + 12.0));
                ui.scope_builder(foot, |ui| self.buttons(ui, ready, out))
                    .inner
            })
            .inner;
        match press {
            Some(Press::SignOut) => self.sign_out(),
            Some(Press::Back) => self.wizard.step = steps[at.saturating_sub(1)],
            Some(Press::Next) if step == Step::Summary => self.begin(),
            Some(Press::Next) if self.wizard.changing => {
                self.wizard.step = self.wizard.answers.after_change();
                self.wizard.changing = self.wizard.step != Step::Summary
            }
            Some(Press::Next) => {
                // The answer may just have removed a step further on, but
                // never one before this.
                let steps = self.wizard.answers.steps();
                self.wizard.step =
                    steps.get(at + 1).copied().unwrap_or(Step::Summary)
            }
            None => {}
        }
        if step != Step::Place && self.wizard.step == Step::Place {
            self.wizard.asked = None // it may have changed since
        }
    }

    /// Asks gosyncd what is in the folder that was typed, and takes note of
    /// the answer.
    fn look_inside(&mut self, ui: &Ui) {
        let to = PathBuf::from(self.where_to.trim());
        let w = &mut self.wizard;
        if w.typed.0 != to {
            // Whoever agreed did so for the folder before.
            let first = w.typed.0.as_os_str().is_empty();
            w.typed = (to.clone(), (!first).then(Instant::now));
            w.answers.keep = None
        }
        let still = w.typed.1.map_or(TYPING, |t| t.elapsed());
        // Without an answer for so long, gosyncd has been started again.
        let asked = w.asked.as_ref().is_some_and(|(p, t)| {
            *p == to && t.elapsed() < Duration::from_secs(6)
        });
        let found = self.found();
        let w = &mut self.wizard;
        w.answers.taken = found.as_ref().is_some_and(|p| p.taken);
        let again = w.asked.is_none();
        if let Some(p) = found {
            if p.taken {
                w.full = Some(p)
            }
            if !again {
                return;
            }
        }
        if !to.is_absolute() || asked {
            return;
        }
        if still < TYPING {
            ui.ctx().request_repaint_after(TYPING - still);
            return;
        }
        w.asked = Some((to.clone(), Instant::now()));
        self.w().send(Cmd::Place(to));
        ui.ctx().request_repaint_after(Duration::from_secs(7))
    }

    /// What is in the folder that was typed. None: not known yet.
    pub fn found(&self) -> Option<Place> {
        let to = Path::new(self.where_to.trim());
        self.w().view().place.clone().filter(|p| p.folder == to)
    }

    /// Back on the left of Next, both at the right.
    fn buttons(
        &mut self,
        ui: &mut Ui,
        ready: bool,
        out: bool,
    ) -> Option<Press> {
        let mut press = None;
        let step = self.wizard.step;
        ui.horizontal(|ui| {
            if out
                && ui
                    .button("Sign out")
                    .on_hover_text("To use another account or another key")
                    .clicked()
            {
                press = Some(Press::SignOut)
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let text = match step {
                    Step::Summary => "Start",
                    _ if self.wizard.changing => "Done",
                    _ => "Next",
                };
                ui.add_enabled_ui(ready, |ui| {
                    if primary(ui, text).clicked() {
                        press = Some(Press::Next)
                    }
                });
                if step != Step::Way
                    && !self.wizard.changing
                    && ui.button("Back").clicked()
                {
                    press = Some(Press::Back)
                }
            });
        });
        press
    }

    /// Why the list of files does not come.
    fn trouble(&mut self, ui: &mut Ui, phase: Phase, error: &str) {
        let bad =
            matches!(phase, Phase::Offline | Phase::Stuck | Phase::SignedOut);
        if error.is_empty() && !bad {
            return;
        }
        let (p, cloud) = (pal(ui), self.cloud());
        ui.horizontal(|ui| {
            badge(ui, Icon::Warn, p.amber, 34.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Try again").clicked() {
                    self.w().send(Cmd::Sync)
                }
                let text = match phase {
                    Phase::Offline if error.is_empty() => cloud.say(
                        "Google cannot be reached. GoSync tries again every \
                            30 seconds.",
                    ),
                    Phase::SignedOut => cloud.say(
                        "Google signed you out. Please sign out here and sign \
                            in again.",
                    ),
                    _ => error.into(),
                };
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.add(Label::new(text).wrap())
                });
            });
        });
    }

    /// The folders that are ticked.
    fn ticked(&self, rows: &[FolderRow]) -> Chosen {
        Chosen::new(rows, self.draft.as_ref().unwrap_or(&Picks::default()))
    }

    /// Whether the user can go on from this step.
    fn answered(&self, step: Step, rows: &[FolderRow]) -> bool {
        let folders = || !rows.is_empty() && !self.ticked(rows).nothing();
        let place = || {
            let to = PathBuf::from(self.where_to.trim());
            to.is_absolute()
                && self.found().is_some()
                && self.wizard.answers.has(Step::Place)
                && self.has_room(rows)
        };
        // Asked again each time, for the user may do something about it.
        let files = || {
            let a = &self.wizard.answers;
            a.has(Step::Files) && (!a.demand() || can_show().is_ok())
        };
        match step {
            Step::Files => files(),
            Step::Folders => folders(),
            // At the end, Start says what is wrong, for it may have changed.
            Step::Place => {
                place() && self.found().is_some_and(|p| p.trouble.is_empty())
            }
            Step::Summary => {
                files()
                    && folders()
                    && place()
                    && self.wizard.answers.all().is_some()
            }
            s => self.wizard.answers.has(s),
        }
    }

    /// The page between the title and the buttons.
    fn question(&mut self, ui: &mut Ui, step: Step, rows: &[FolderRow]) {
        let cloud = self.cloud();
        let a = &mut self.wizard.answers;
        let two_way = a.two_way == Some(true);
        match step {
            Step::Way => ask(ui, &mut a.two_way, WAYS, cloud),
            Step::Files => {
                ask(ui, &mut a.on_demand, FILES, cloud);
                if !a.demand() {
                    return;
                }
                if let Err(why) = can_show() {
                    ui.add_space(4.0);
                    // To be copied into a terminal.
                    ui.add(Label::new(why).wrap().selectable(true));
                    ui.ctx().request_repaint_after(Duration::from_secs(1))
                }
            }
            Step::Folders => self.which_folders(ui, rows),
            Step::Place => self.which_place(ui, rows),
            Step::Edited => ask(ui, &mut a.edited, &edited(), cloud),
            Step::DeletedHere => {
                dim(ui, cloud.say("The file is still on Drive."));
                ask(ui, &mut a.deleted_here, &deleted_here(), cloud)
            }
            Step::DeletedOnDrive => {
                dim(ui, "The file is still on this computer.");
                let all = deleted_on_drive(two_way);
                ask(ui, &mut a.deleted_on_drive, &all, cloud)
            }
            Step::Summary => self.summary(ui, rows),
        }
    }

    fn which_folders(&mut self, ui: &mut Ui, rows: &[FolderRow]) {
        if rows.is_empty() {
            ui.horizontal(|ui| {
                ui.add(Spinner::new().size(24.0).color(ORANGE));
                dim(
                    ui,
                    "Reading the list of your files. This can take a minute \
                        for a large Drive.",
                );
            });
            return;
        }
        let mut draft = self.draft.take().unwrap_or_default();
        folder_tree(ui, rows, &mut draft, &mut self.open, None);
        self.draft = Some(draft).filter(|d| *d != Default::default());
        ui.add_space(6.0);
        if self.ticked(rows).nothing() {
            dim(ui, "Tick what you want to sync.")
        } else {
            self.how_much(ui, rows)
        }
        dim(
            ui,
            match self.cloud() {
                Cloud::Google => {
                    "Google Docs, Sheets and Slides stay online; they are not \
                        files that can be copied."
                }
                Cloud::OneDrive => {
                    "Notebooks of OneNote stay online; they are not files \
                        that can be copied."
                }
            },
        );
    }

    /// Files on demand need no room in advance.
    fn has_room(&self, rows: &[FolderRow]) -> bool {
        let free = free_space(Path::new(self.where_to.trim()));
        self.wizard.answers.demand() || fits(self.ticked(rows).total(), free)
    }

    /// What will be downloaded, in red if there is no room for it.
    fn how_much(&self, ui: &mut Ui, rows: &[FolderRow]) {
        let p = pal(ui);
        let free = free_space(Path::new(self.where_to.trim()));
        let need = self.ticked(rows).total();
        let text = room(need, free, self.wizard.answers.demand(), self.cloud());
        let (text, ink) = if self.has_room(rows) {
            (text, p.dim)
        } else {
            (format!("{text}. Choose less, or another disk."), p.red)
        };
        ui.label(RichText::new(text).color(ink));
    }

    fn which_place(&mut self, ui: &mut Ui, rows: &[FolderRow]) {
        let p = pal(ui);
        let label = ui.label("Your files go into this folder:").id;
        ui.add(
            TextEdit::singleline(&mut self.where_to)
                .desired_width(f32::INFINITY)
                .margin(Margin::symmetric(10, 8))
                .background_color(p.soft),
        )
        .labelled_by(label);
        let to = PathBuf::from(self.where_to.trim());
        if !to.is_absolute() {
            dim(ui, "Please type a full path, starting with /.");
            return;
        }
        if let Some(why) = self.found().map(|p| p.trouble) {
            if !why.is_empty() {
                ui.label(RichText::new(why).color(p.red));
                return;
            }
        }
        self.how_much(ui, rows);
        // Both choices stay, so that a wrong click can be taken back.
        let full = self.wizard.full.clone();
        if let Some(p) = full.filter(|p| p.folder == to || p.other == to) {
            self.already(ui, &p, to == p.other)
        }
    }

    /// There are files in the folder: keep them, or go somewhere else?
    fn already(&mut self, ui: &mut Ui, full: &Place, elsewhere: bool) {
        let (email, cloud) = {
            let v = self.w().view();
            (v.about.email.clone(), v.cloud)
        };
        let a = &mut self.wizard.answers;
        let two_way = a.two_way == Some(true);
        let mut to = None;
        card(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            ui.horizontal(|ui| {
                badge(ui, Icon::Warn, pal(ui).amber, 34.0);
                let holds = full.holds();
                heading(ui, &format!("This folder already has {holds}"))
            });
            dim(ui, meaning(two_way, &email, cloud));
            let here = full.folder.display().to_string();
            let name = "Use this folder and keep its files";
            if option(ui, a.keeps(), name, &here).clicked() {
                to = Some((full.folder.clone(), Some(two_way)))
            }
            let other = full.other.display().to_string();
            if option(ui, elsewhere, "Use a new folder", &other).clicked() {
                to = Some((full.other.clone(), None))
            }
        });
        if let Some((folder, keep)) = to {
            self.where_to = folder.display().to_string();
            // Chosen, not typed: nothing to wait for.
            self.wizard.typed = (folder, None);
            self.wizard.answers.keep = keep
        }
    }

    fn summary(&mut self, ui: &mut Ui, rows: &[FolderRow]) {
        let p = pal(ui);
        let (answers, cloud) = (self.wizard.answers, self.cloud());
        ui.spacing_mut().item_spacing.y = 4.0;
        for s in answers.steps() {
            let text = match s {
                Step::Summary => continue,
                Step::Folders => self.ticked(rows).names(rows),
                Step::Place => match self.found().filter(|p| p.taken) {
                    Some(p) => {
                        let to = p.folder.display();
                        format!("{to} (already has {})", p.number())
                    }
                    None => self.where_to.trim().into(),
                },
                s => cloud.say(&answers.told(s)),
            };
            ui.horizontal(|ui| {
                ui.allocate_ui_with_layout(
                    vec2(150.0, 28.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.set_min_width(150.0);
                        dim(ui, cloud.say(s.short()))
                    },
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let b = ui.button("Change");
                    b.widget_info(|| {
                        let name = format!("Change {}", cloud.say(s.short()));
                        WidgetInfo::labeled(Role::Button, true, name)
                    });
                    if b.clicked() {
                        self.wizard.step = s;
                        self.wizard.changing = true;
                    }
                    ui.with_layout(
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            let text = RichText::new(text)
                                .font(bold(14.0))
                                .color(p.text);
                            ui.add(Label::new(text).truncate())
                        },
                    );
                });
            });
        }
        ui.add_space(8.0);
        self.how_much(ui, rows);
        dim(
            ui,
            "Nothing is downloaded until you press Start. You can change all \
                of this later in Settings, except the folder on this computer.",
        );
        ui.add_space(6.0);
        no_warranty(ui);
    }

    /// Start was pressed.
    fn begin(&mut self) {
        let Some((two_way, rules)) = self.wizard.answers.all() else {
            return;
        };
        // The answers stay until the folder has been made: that can fail.
        let picks = self.draft.clone().unwrap_or_default();
        self.w().send(Cmd::Start {
            picks,
            folder: PathBuf::from(self.where_to.trim()),
            two_way,
            rules,
            on_demand: self.wizard.answers.on_demand,
            keep: self.wizard.answers.keeps(),
        });
    }

    /// It did start: the answers are in the settings now.
    pub fn end_wizard(&mut self) {
        if self.wizard.step == Step::Summary {
            self.wizard = Wizard::default();
            self.draft = None;
            self.where_to.clear();
        }
    }

    /// For pictures: this step, with everything before it answered.
    #[cfg(debug_assertions)]
    pub fn show_step(&mut self, n: usize) {
        self.w().view().ready = false;
        self.wizard.answers = Answers {
            two_way: Some(true),
            on_demand: Some(false),
            edited: Some(BothChanged::KeepBoth),
            deleted_here: Some(OneSide::DeleteToo),
            deleted_on_drive: Some(OneSide::DeleteToo),
            ..Default::default()
        };
        let steps = self.wizard.answers.steps();
        self.wizard.step = steps[n.clamp(1, steps.len()) - 1];
    }
}
