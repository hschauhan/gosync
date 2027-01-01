// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The list of Drive folders with tick boxes.

use crate::icons::Icon;
use crate::theme::*;
use crate::ui::{count, size, DELETE, FREE, OFFLINE};
use eframe::egui::{vec2, Color32, Response, Role, Ui, WidgetInfo};
use gosync_core::Picks;
use gosync_service::cloud::Cloud;
pub use gosync_service::tree::*;
use gosync_service::worker::FolderRow;
use std::collections::HashSet;

/// Files on demand, for the rows of the tree.
pub struct Offline<'a> {
    /// Where the files and folders are that are always here.
    pub kept: &'a HashSet<String>,
    /// Something is being downloaded or removed already.
    pub busy: bool,
    /// Deleting on Drive is offered.
    pub two_way: bool,
    pub cloud: Cloud,
    /// What was chosen: `keep`, `unkeep` or `free`, and for which path.
    pub chosen: Option<(&'static str, String)>,
}

impl Offline<'_> {
    /// Always here because of a folder further up.
    fn above(&self, path: &str) -> bool {
        let up =
            |k: &String| k.is_empty() || path.starts_with(&format!("{k}/"));
        !path.is_empty() && self.kept.iter().any(up)
    }

    /// The same entries as in a file manager.
    fn menu(&mut self, ui: &mut Ui, path: &str) {
        let (own, above) = (self.kept.contains(path), self.above(path));
        if above {
            dim(ui, "The folder it is in is always available offline.");
        }
        ui.add_enabled_ui(!self.busy, |ui| {
            if !above {
                self.keep_or_free(ui, path, own)
            }
            let delete = self.two_way && !path.is_empty();
            if delete && ui.button(self.cloud.say(DELETE)).clicked() {
                self.chosen = Some(("ask-delete", path.into()));
                ui.close()
            }
        });
    }

    fn keep_or_free(&mut self, ui: &mut Ui, path: &str, own: bool) {
        let mut on = own;
        if ui.checkbox(&mut on, OFFLINE).clicked() {
            let how = if own { "unkeep" } else { "keep" };
            self.chosen = Some((how, path.into()));
            ui.close()
        }
        if !own && ui.button(FREE).clicked() {
            self.chosen = Some(("free", path.into()));
            ui.close()
        }
    }

    /// A row with the button for the menu at its end. A right click opens the
    /// menu too.
    fn row(
        &mut self,
        ui: &mut Ui,
        path: &str,
        name: &str,
        note: &str,
        add: impl FnOnce(&mut Ui, &str) -> Response,
    ) -> Response {
        let kept = self.kept.contains(path) || self.above(path);
        let note = match kept {
            true => format!("{note}, always offline"),
            false => note.to_string(),
        };
        let wide = ui.available_width() - 40.0;
        let r = ui.allocate_ui(vec2(wide, 36.0), |ui| add(ui, &note)).inner;
        r.context_menu(|ui| self.menu(ui, path));
        // Only the one under the mouse has a box around it.
        let quiet = &mut ui.visuals_mut().widgets.inactive;
        quiet.weak_bg_fill = Color32::TRANSPARENT;
        let dots = ui.menu_button("…", |ui| self.menu(ui, path)).response;
        dots.widget_info(|| {
            let name = format!("Menu for {name}");
            WidgetInfo::labeled(Role::Button, true, name)
        });
        r
    }
}

/// `open` holds the folders that show what is in them. `offline` is None if
/// files on demand are off.
pub fn folder_tree(
    ui: &mut Ui,
    rows: &[FolderRow],
    picks: &mut Picks,
    open: &mut HashSet<String>,
    mut offline: Option<Offline>,
) -> Option<(&'static str, String)> {
    let drive = rows.first()?;
    let c = Chosen::new(rows, picks);
    // In a short list everything starts open, and `open` holds the closed ones.
    let small = rows.len() <= 30;
    ui.spacing_mut().item_spacing.y = 2.0;
    // One row, with or without the menu.
    let mut line = |ui: &mut Ui, i: usize, icon, path: &str, name: &str| {
        let note = c.note(i);
        let tick =
            |ui: &mut Ui, note: &str| tick(ui, c.mark(i), icon, name, note);
        match &mut offline {
            // Nothing of it is here.
            Some(o) if c.mark(i) != Mark::Off => {
                ui.horizontal(|ui| o.row(ui, path, name, &note, tick)).inner
            }
            _ => tick(ui, &note),
        }
        .clicked()
    };
    if line(ui, 0, Icon::Cloud, "", "Everything") {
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
                if line(ui, i, Icon::Folder, &r.path, name) {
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
    offline.and_then(|o| o.chosen)
}
