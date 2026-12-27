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
pub use gosync_service::questions::*;
use gosync_service::worker::{Cmd, FolderRow, Phase};
use std::path::{Path, PathBuf};

/// The wizard in the window.
#[derive(Default)]
pub struct Wizard {
    pub answers: Answers,
    pub step: Step,
    /// Opened from the summary, and goes back there.
    pub changing: bool,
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
) {
    ui.spacing_mut().item_spacing.y = 8.0;
    for (v, name, about) in all {
        if option(ui, *now == Some(*v), name, about).clicked() {
            *now = Some(*v)
        }
    }
}

/// The folder has something in it already.
fn has_files(folder: &Path) -> bool {
    std::fs::read_dir(folder).is_ok_and(|mut d| d.next().is_some())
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
                title(ui, step.question(), "");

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
        let p = pal(ui);
        ui.horizontal(|ui| {
            badge(ui, Icon::Warn, p.amber, 34.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Try again").clicked() {
                    self.w().send(Cmd::Sync)
                }
                let text = match phase {
                    Phase::Offline if error.is_empty() => {
                        "Google cannot be reached. GoSync tries again every 30 \
                            seconds."
                    }
                    Phase::SignedOut => {
                        "Google signed you out. Please sign out here and sign \
                            in again."
                    }
                    _ => error,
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
            to.is_absolute() && fits(self.ticked(rows).total(), free_space(&to))
        };
        match step {
            Step::Folders => folders(),
            Step::Place => place(),
            Step::Summary => {
                folders() && place() && self.wizard.answers.all().is_some()
            }
            s => self.wizard.answers.has(s),
        }
    }

    /// The page between the title and the buttons.
    fn question(&mut self, ui: &mut Ui, step: Step, rows: &[FolderRow]) {
        let a = &mut self.wizard.answers;
        let two_way = a.two_way == Some(true);
        match step {
            Step::Way => ask(ui, &mut a.two_way, WAYS),
            Step::Folders => self.which_folders(ui, rows),
            Step::Place => self.which_place(ui, rows),
            Step::Edited => ask(ui, &mut a.edited, &edited()),
            Step::DeletedHere => {
                dim(ui, "The file is still on Drive.");
                ask(ui, &mut a.deleted_here, &deleted_here())
            }
            Step::DeletedOnDrive => {
                dim(ui, "The file is still on this computer.");
                ask(ui, &mut a.deleted_on_drive, &deleted_on_drive(two_way))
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
        folder_tree(ui, rows, &mut draft, &mut self.open);
        self.draft = Some(draft).filter(|d| *d != Default::default());
        ui.add_space(6.0);
        if self.ticked(rows).nothing() {
            dim(ui, "Tick what you want to sync.")
        } else {
            self.how_much(ui, rows)
        }
        dim(
            ui,
            "Google Docs, Sheets and Slides stay online; they are not files \
                that can be copied.",
        );
    }

    /// What will be downloaded, in red if there is no room for it.
    fn how_much(&self, ui: &mut Ui, rows: &[FolderRow]) {
        let p = pal(ui);
        let free = free_space(Path::new(self.where_to.trim()));
        let need = self.ticked(rows).total();
        let (text, ink) = if fits(need, free) {
            (room(need, free), p.dim)
        } else {
            let text = room(need, free);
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
        self.how_much(ui, rows);
        if has_files(&to) {
            dim(
                ui,
                "This folder already has files in it. If one differs from \
                    Drive, it counts as edited on both, and your answer to \
                    that question decides.",
            );
        }
    }

    fn summary(&mut self, ui: &mut Ui, rows: &[FolderRow]) {
        let p = pal(ui);
        let answers = self.wizard.answers;
        ui.spacing_mut().item_spacing.y = 4.0;
        for s in answers.steps() {
            let text = match s {
                Step::Summary => continue,
                Step::Folders => self.ticked(rows).names(rows),
                Step::Place => self.where_to.trim().into(),
                s => answers.told(s),
            };
            ui.horizontal(|ui| {
                ui.allocate_ui_with_layout(
                    vec2(150.0, 28.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.set_min_width(150.0);
                        dim(ui, s.short())
                    },
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let b = ui.button("Change");
                    b.widget_info(|| {
                        let name = format!("Change {}", s.short());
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
            edited: Some(BothChanged::KeepBoth),
            deleted_here: Some(OneSide::DeleteToo),
            deleted_on_drive: Some(OneSide::DeleteToo),
        };
        let steps = self.wizard.answers.steps();
        self.wizard.step = steps[n.clamp(1, steps.len()) - 1];
    }
}
