// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What is being copied right now, how fast, and how long it will take.

use crate::icons::Icon;
use crate::theme::*;
use crate::ui::size;
use eframe::egui::*;
pub use gosync_service::transfer::*;
use gosync_service::worker::Row;

/// The first rows under "Recent activity": the files that are on their way,
/// each with a ring around its arrow that fills up. Once done, they become
/// ordinary rows.
pub fn current_row(ui: &mut Ui, s: &Row, speed: Option<&Speed>) {
    let p = pal(ui);
    let (size_all, moved) = (s.size, s.moved());
    // Turns while there is nothing to measure: at the start, and while the
    // finished file is checked.
    let part = Some(moved as f32 / size_all.max(1) as f32)
        .filter(|_| moved > 0 && moved < size_all);
    let what = match s.icon {
        _ if size_all > 0 && moved == size_all => {
            "Checking that it is complete"
        }
        Icon::Down => "Downloading",
        Icon::Up => "Uploading",
        _ => s.words,
    };
    activity_row(
        ui,
        |ui| progress_badge(ui, s.icon, sign_colour(&p, s.icon), 34.0, part),
        &s.path,
        what,
        true,
        |ui| {
            if size_all == 0 {
                return;
            }
            ui.label(
                RichText::new(format!("{} of {}", size(moved), size(size_all)))
                    .size(12.0)
                    .color(p.text),
            );
            if let Some(r) = speed.and_then(Speed::get).filter(|r| *r >= 1000.0)
            {
                ui.label(
                    RichText::new(format!("{}/s", size(r as u64)))
                        .font(bold(12.0))
                        .color(p.accent),
                );
            }
        },
    );
}

/// The colour for what happened to a file.
pub fn sign_colour(p: &Pal, sign: Icon) -> Color32 {
    match sign {
        Icon::Down => p.green,
        Icon::Up => p.blue,
        Icon::Trash => p.red,
        Icon::Warn => p.amber,
        _ => p.accent,
    }
}

/// A badge, a file with its folder, and something on the right.
pub fn activity_row(
    ui: &mut Ui,
    sign: impl FnOnce(&mut Ui),
    path: &str,
    what: &str,
    strong: bool,
    right: impl FnOnce(&mut Ui),
) {
    let p = pal(ui);
    let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
    ui.horizontal(|ui| {
        sign(ui);
        let w = ui.available_width() - 150.0;
        ui.allocate_ui_with_layout(
            vec2(w, 34.0),
            Layout::top_down(Align::LEFT),
            |ui| {
                ui.set_width(w);
                ui.spacing_mut().item_spacing.y = 0.0;
                let name = RichText::new(name).color(p.text);
                ui.add(
                    Label::new(if strong {
                        name.font(bold(15.0))
                    } else {
                        name
                    })
                    .truncate(),
                );
                let place = if dir.is_empty() {
                    what.to_string()
                } else {
                    format!("{what} · {}", dir.replace('/', " › "))
                };
                ui.add(
                    Label::new(RichText::new(place).size(12.0).color(p.dim))
                        .truncate(),
                );
            },
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.with_layout(Layout::top_down(Align::RIGHT), |ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                right(ui);
            });
        });
    });
}
