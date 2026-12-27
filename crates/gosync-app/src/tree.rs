// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The list of Drive folders with tick boxes.

use crate::icons::Icon;
use crate::theme::*;
use crate::ui::{count, size};
use crate::worker::FolderRow;
use eframe::egui::Ui;
use gosync_core::Picks;
use std::collections::{HashMap, HashSet};

/// What the ticks come down to, for every row. Row 0 is the Drive itself.
pub struct Chosen {
    /// The row of the folder above.
    up: Vec<usize>,
    /// The files directly in this folder are synced.
    on: Vec<bool>,
    /// Something below differs from the folder itself.
    mixed: Vec<bool>,
    /// Bytes that are synced, and all bytes, with everything below.
    bytes: Vec<(u64, u64)>,
    /// Files with everything below.
    files: Vec<usize>,
}

impl Chosen {
    /// Works out every row. A folder always comes after the one it is in, so
    /// one way down settles the ticks and one way up adds the sums.
    pub fn new(rows: &[FolderRow], picks: &Picks) -> Chosen {
        let n = rows.len();
        let mut c = Chosen {
            up: vec![0; n],
            on: vec![true; n],
            mixed: vec![false; n],
            bytes: rows.iter().map(|r| (0, r.own_bytes)).collect(),
            files: rows.iter().map(|r| r.own_files).collect(),
        };
        let mut at: HashMap<&str, usize> = HashMap::new();
        for (i, r) in rows.iter().enumerate() {
            c.up[i] = r
                .path
                .rsplit_once('/')
                .and_then(|(p, _)| at.get(p))
                .copied()
                .unwrap_or(0);
            c.on[i] = picks.wants(&r.id, i == 0 || c.on[c.up[i]]);
            if c.on[i] {
                c.bytes[i].0 = r.own_bytes
            }
            at.insert(&r.path, i);
        }
        for i in (1..n).rev() {
            let up = c.up[i];
            c.mixed[up] |= c.mixed[i] || c.on[i] != c.on[up];
            c.bytes[up] =
                (c.bytes[up].0 + c.bytes[i].0, c.bytes[up].1 + c.bytes[i].1);
            c.files[up] += c.files[i];
        }
        c
    }

    /// Bytes that are synced in all.
    pub fn total(&self) -> u64 {
        self.bytes.first().map_or(0, |b| b.0)
    }

    /// Whether nothing at all is ticked.
    pub fn nothing(&self) -> bool {
        self.mark(0) == Mark::Off
    }

    /// What is ticked, in a few words.
    pub fn names(&self, rows: &[FolderRow]) -> String {
        if self.mark(0) == Mark::On {
            return "Everything".into();
        }
        let mut all: Vec<String> = (1..rows.len())
            .filter(|&i| {
                self.on[i] && (self.up[i] == 0 || !self.on[self.up[i]])
            })
            .map(|i| {
                let part = if self.mixed[i] { " (in part)" } else { "" };
                format!("{}{part}", rows[i].path)
            })
            .collect();
        if self.on.first() == Some(&true) && rows[0].own_files > 0 {
            all.push("files outside any folder".into())
        }
        let more = all.len().saturating_sub(3);
        if more > 1 {
            all.truncate(3);
            all.push(format!("and {more} more"))
        }
        all.join(", ")
    }

    /// The tick box of a row.
    pub fn mark(&self, i: usize) -> Mark {
        match (self.mixed.get(i), self.on.get(i)) {
            (Some(true), _) => Mark::Part,
            (_, Some(false)) => Mark::Off,
            _ => Mark::On,
        }
    }

    /// The number of files and their size, for a row.
    pub fn note(&self, i: usize) -> String {
        let (some, all) = self.bytes[i];
        if self.mixed[i] {
            format!("{} of {}", size(some), size(all))
        } else {
            format!("{}, {}", count(self.files[i], "file", "files"), size(all))
        }
    }

    /// Ticks or unticks a folder with everything below it.
    fn set(&self, i: usize, on: bool, rows: &[FolderRow], picks: &mut Picks) {
        let mut below = vec![false; rows.len()];
        for j in i..rows.len() {
            below[j] = j == i || j > 0 && below[self.up[j]];
            if below[j] {
                picks.on.remove(&rows[j].id);
                picks.off.remove(&rows[j].id);
            }
        }
        // Only what differs from the folder above needs a mark of its own.
        let above = i == 0 || self.on[self.up[i]];
        if on != above {
            if on { &mut picks.on } else { &mut picks.off }
                .insert(rows[i].id.clone());
        }
    }

    /// Only the files that are in no folder. All folders stay as they are.
    fn set_loose(&self, on: bool, rows: &[FolderRow], picks: &mut Picks) {
        for (i, r) in rows.iter().enumerate() {
            if self.up[i] == 0 {
                picks.on.remove(&r.id);
                picks.off.remove(&r.id);
                if i > 0 && self.on[i] != on {
                    if self.on[i] {
                        &mut picks.on
                    } else {
                        &mut picks.off
                    }
                    .insert(r.id.clone());
                }
            }
        }
        if !on {
            picks.off.insert(rows[0].id.clone());
        }
    }
}

/// Ticks or unticks a folder by its path; "" is everything. False if there is
/// none.
pub fn pick(
    rows: &[FolderRow],
    picks: &mut Picks,
    path: &str,
    on: bool,
) -> bool {
    let i = rows.iter().position(|r| r.path == path).or_else(|| {
        rows.iter()
            .position(|r| r.path.to_lowercase() == path.to_lowercase())
    });
    if let Some(i) = i {
        Chosen::new(rows, picks).set(i, on, rows, picks)
    }
    i.is_some()
}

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

#[cfg(test)]
mod tests {
    use super::*;

    fn rows() -> Vec<FolderRow> {
        ["", "A", "A/x", "A/x/deep", "A/y", "A b", "B"]
            .iter()
            .map(|p| FolderRow {
                id: format!("#{p}"),
                path: p.to_string(),
                own_bytes: 1,
                own_files: 1,
                has_folders: false,
            })
            .collect()
    }

    fn on(rows: &[FolderRow], p: &Picks) -> String {
        let c = Chosen::new(rows, p);
        (0..rows.len())
            .map(|i| match c.mark(i) {
                Mark::On => '+',
                Mark::Part => '~',
                Mark::Off => '.',
            })
            .collect()
    }

    #[test]
    fn ticks() {
        let r = rows();
        let mut p = Picks::default();
        let click = |i: usize, p: &mut Picks| {
            let c = Chosen::new(&r, p);
            c.set(i, c.mark(i) != Mark::On, &r, p);
            on(&r, p)
        };
        assert_eq!(on(&r, &p), "+++++++");
        assert_eq!(click(0, &mut p), ".......");
        assert!(Chosen::new(&r, &p).nothing());
        assert_eq!(click(3, &mut p), "~~~+...");
        assert_eq!(Chosen::new(&r, &p).total(), 1);
        assert_eq!(click(2, &mut p), "~~++...");
        assert_eq!(click(1, &mut p), "~++++..");
        assert_eq!(click(4, &mut p), "~~++...");
        assert_eq!(click(0, &mut p), "+++++++");
        assert_eq!(p, Picks::default(), "no marks are left over");
        assert_eq!(click(1, &mut p), "~....++");
        // loose files alone
        let c = Chosen::new(&r, &p);
        c.set_loose(false, &r, &mut p);
        assert_eq!(on(&r, &p), "~....++");
        assert!(!Chosen::new(&r, &p).on[0]);
        let c = Chosen::new(&r, &p);
        c.set_loose(true, &r, &mut p);
        assert_eq!(
            p,
            Picks {
                off: ["#A".into()].into(),
                on: Default::default()
            }
        );
    }
}
