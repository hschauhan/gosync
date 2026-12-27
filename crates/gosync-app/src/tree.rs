// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The list of Drive folders with tick boxes.

use crate::icons::Icon;
use crate::theme::*;
use crate::ui::{count, size};
use eframe::egui::Ui;
use gosync_core::Picks;
pub use gosync_service::tree::*;
use gosync_service::worker::FolderRow;
use std::collections::HashSet;

/// `open` holds the folders that show what is in them.
pub fn folder_tree(
    ui: &mut Ui,
    rows: &[FolderRow],
    picks: &mut Picks,
    open: &mut HashSet<String>,
) {
    let Some(drive) = rows.first() else { return };
    let c = Chosen::new(rows, picks);
    // In a short list everything starts open, and `open` holds the closed ones.
    let small = rows.len() <= 30;
    ui.spacing_mut().item_spacing.y = 2.0;
    if tick(ui, c.mark(0), Icon::Cloud, "Everything", &c.note(0)).clicked() {
        c.set(0, c.mark(0) != Mark::On, rows, picks)
    }
    ui.separator();
    let was_open: Vec<bool> =
        rows.iter().map(|r| open.contains(&r.id) != small).collect();
    let mut row = |ui: &mut Ui,
                   depth: usize,
                   arrow_for: Option<(&FolderRow, bool)>,
                   add: &mut dyn FnMut(&mut Ui)| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.add_space(depth as f32 * 24.0);
            let (r, is_open) = arrow_for.map_or((drive, false), |a| a);
            let name = r.path.rsplit('/').next().unwrap_or("");
            if arrow(ui, arrow_for.is_some(), is_open, name)
                && !open.remove(&r.id)
            {
                open.insert(r.id.clone());
            }
            add(ui);
        });
    };
    let mut shown = vec![false; rows.len()];
    for (i, r) in rows.iter().enumerate().skip(1) {
        let up = c.up[i];
        shown[i] = up == 0 || shown[up] && was_open[up];
        if !shown[i] {
            continue;
        }
        let name = r.path.rsplit('/').next().unwrap_or(&r.path);
        row(
            ui,
            r.path.matches('/').count(),
            r.has_folders.then_some((r, was_open[i])),
            &mut |ui| {
                if tick(ui, c.mark(i), Icon::Folder, name, &c.note(i)).clicked()
                {
                    c.set(i, c.mark(i) != Mark::On, rows, picks)
                }
            },
        );
    }
    if drive.own_files > 0 {
        let note = format!(
            "{}, {}",
            count(drive.own_files, "file", "files"),
            size(drive.own_bytes)
        );
        row(ui, 0, None, &mut |ui| {
            let mark = if c.on[0] { Mark::On } else { Mark::Off };
            if tick(ui, mark, Icon::File, "Files outside any folder", &note)
                .clicked()
            {
                c.set_loose(!c.on[0], rows, picks)
            }
        });
    }
}
