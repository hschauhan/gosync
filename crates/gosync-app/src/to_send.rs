// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The dialog box before the change from "Download only" to "Both ways".

use crate::icons::Icon;
use crate::theme::*;
use eframe::egui::*;
use gosync_core::Sends;
use gosync_service::cloud::Cloud;
use gosync_service::to_send::ToSend;

/// What the user has decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// Nothing yet.
    Open,
    /// Everything stays as it is.
    Stay,
    /// Send what the list shows.
    Send,
}

/// Draws the dialog box. Called on every frame while the question is open.
pub fn show(ctx: &Context, q: &ToSend, cloud: Cloud) -> Answer {
    let mut answer = Answer::Open;
    let win = Modal::new(Id::unique("change to both ways"))
        .frame(
            Frame::new()
                .corner_radius(16)
                .inner_margin(20)
                .fill(ctx.global_style().visuals.window_fill),
        )
        .show(ctx, |ui| {
            let p = pal(ui);
            ui.set_width(480.0);
            ui.spacing_mut().item_spacing.y = 10.0;
            ui.label(
                RichText::new("Change to both ways?")
                    .font(bold(19.0))
                    .color(p.text),
            );
            if q.trouble.is_empty() {
                dim(
                    ui,
                    cloud.say(
                        "From now on, changes here also go to Google Drive.",
                    ),
                );
                about(ui, q, cloud)
            } else {
                dim(ui, "Changes here cannot be listed, so nothing is sent.");
                ui.label(&q.trouble);
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let stay = ui.button("Stay with Download only");
                // Enter by accident sends nothing.
                if ui.memory(|m| m.focused().is_none()) {
                    stay.request_focus()
                }
                if stay.clicked() {
                    answer = Answer::Stay
                }
                let yes = if q.lines.is_empty() {
                    "Change to both ways"
                } else {
                    "Send them"
                };
                if q.trouble.is_empty() && primary(ui, yes).clicked() {
                    answer = Answer::Send
                }
            });
        });
    if win.should_close() && answer == Answer::Open {
        answer = Answer::Stay
    }
    answer
}

/// The summary, and the paths below it.
fn about(ui: &mut Ui, q: &ToSend, cloud: Cloud) {
    let p = pal(ui);
    ui.label(if q.lines.is_empty() {
        "There is nothing to send any more."
    } else if q.changed {
        "Something has changed since you looked. Now it is:"
    } else {
        "These changes were made while it only downloaded:"
    });
    for l in &q.lines {
        if l.what.is_none() {
            ui.add_space(-8.0) // close to the line it belongs to
        }
        ui.horizontal(|ui| {
            let Some(what) = l.what else {
                ui.add_space(34.0);
                dim(ui, cloud.say(&l.text));
                return;
            };
            let (icon, colour) = match what {
                Sends::Deleted => (Icon::Trash, p.red),
                Sends::Moved => (Icon::Move, p.accent),
                Sends::Folder => (Icon::Folder, p.accent),
                Sends::New | Sends::Changed => (Icon::Up, p.accent),
            };
            badge(ui, icon, colour, 26.0);
            ui.label(cloud.say(&l.text));
            if !l.note.is_empty() {
                dim(ui, cloud.say(&l.note))
            }
        });
    }
    if q.paths.is_empty() {
        return;
    }
    CollapsingHeader::new("Show the files").show(ui, |ui| {
        ScrollArea::vertical()
            .auto_shrink([false, true])
            .max_height(180.0)
            .show(ui, |ui| {
                for (what, path) in &q.paths {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(path);
                        dim(ui, what)
                    });
                }
                if q.more > 0 {
                    dim(ui, format!("and {} more", q.more))
                }
            });
    });
}
