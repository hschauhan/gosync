// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The dialog boxes before something is deleted on Drive, and before many files
//! are freed.

use crate::theme::*;
use eframe::egui::*;
use gosync_service::words::{count, months, size};
use gosync_service::worker::Question;

/// So many names are shown. The rest is counted.
const NAMES: usize = 6;

/// Draws the dialog box. None as long as nobody has answered.
pub fn show(ctx: &Context, q: &Question) -> Option<bool> {
    let mut answer = None;
    let deletes = q.how == "delete";
    let sum = format!("{}, {}", count(q.files, "file", "files"), size(q.bytes));
    let (title, about, yes) = if deletes {
        (
            q.cloud.say("Delete from Google Drive?"),
            q.cloud.say(
                "This deletes here and on Drive. It goes to Drive's trash, \
                    where Google keeps it for 30 days.",
            ),
            "Delete",
        )
    } else {
        (
            "Free up space now?".to_string(),
            format!(
                "Not opened for {}. {}",
                months(q.months),
                q.cloud.say(
                    "They stay on Drive, and come back when you open them."
                )
            ),
            "Free up",
        )
    };
    let win = Modal::new(Id::unique("question"))
        .frame(
            Frame::new()
                .corner_radius(16)
                .inner_margin(20)
                .fill(ctx.global_style().visuals.window_fill),
        )
        .show(ctx, |ui| {
            let p = pal(ui);
            ui.set_width(440.0);
            ui.spacing_mut().item_spacing.y = 10.0;
            ui.label(RichText::new(title).font(bold(19.0)).color(p.text));
            for n in q.names.iter().take(NAMES) {
                ui.add(Label::new(n).wrap());
            }
            if q.names.len() > NAMES {
                dim(ui, format!("and {} more", q.names.len() - NAMES))
            }
            ui.label(RichText::new(sum).color(p.text));
            dim(ui, about);
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let no = ui.button("Cancel");
                // Enter by accident deletes nothing.
                if ui.memory(|m| m.focused().is_none()) {
                    no.request_focus()
                }
                if no.clicked() {
                    answer = Some(false)
                }
                if primary(ui, yes).clicked() {
                    answer = Some(true)
                }
            });
        });
    if win.should_close() && answer.is_none() {
        answer = Some(false)
    }
    answer
}
