// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Picks a key file. Drawn by GoSync, because many small Linux and FreeBSD
//! desktops have no file dialog that a program could ask for.

use crate::icons::{self, Icon};
use crate::theme::*;
use crate::ui::ago;
use eframe::egui::*;
use std::path::PathBuf;
use std::time::SystemTime;

/// A line in the list.
struct Row {
    name: String,
    dir: bool,
    /// When the file was last changed.
    changed: Option<SystemTime>,
}

/// The open dialog.
pub struct Chooser {
    dir: PathBuf,
    rows: Vec<Row>,
    error: String,
    /// Folders with a button of their own.
    places: Vec<(&'static str, PathBuf)>,
}

/// What came of it so far.
pub enum Choice {
    /// Nothing yet.
    Open,
    /// The user does not want to choose.
    Closed,
    File(PathBuf),
}

impl Chooser {
    /// Starts in Downloads, where browsers put the file.
    pub fn new(downloads: Option<PathBuf>, home: Option<PathBuf>) -> Chooser {
        let places: Vec<_> = [("Downloads", downloads), ("Home", home)]
            .into_iter()
            .filter_map(|(n, p)| p.filter(|p| p.is_dir()).map(|p| (n, p)))
            .collect();
        let mut c = Chooser {
            dir: PathBuf::new(),
            rows: vec![],
            error: String::new(),
            places,
        };
        c.go(c.places.first().map_or(PathBuf::from("/"), |p| p.1.clone()));
        c
    }

    /// Opens a folder and lists what matters in it.
    fn go(&mut self, dir: PathBuf) {
        self.rows.clear();
        self.error.clear();
        match std::fs::read_dir(&dir) {
            Ok(list) => {
                for e in list.flatten() {
                    let name = e.file_name().to_string_lossy().into_owned();
                    // follows links, so that a linked folder can be opened
                    let Ok(m) = std::fs::metadata(e.path()) else {
                        continue;
                    };
                    let key = name.to_lowercase().ends_with(".json");
                    if !name.starts_with('.') && (m.is_dir() || key) {
                        self.rows.push(Row {
                            name,
                            dir: m.is_dir(),
                            changed: m.modified().ok(),
                        });
                    }
                }
            }
            Err(e) => self.error = format!("This folder cannot be opened: {e}"),
        }
        // Files first, the newest on top: that is what people came for.
        self.rows.sort_by(|a, b| {
            a.dir.cmp(&b.dir).then_with(|| {
                if a.dir {
                    a.name.to_lowercase().cmp(&b.name.to_lowercase())
                } else {
                    b.changed.cmp(&a.changed)
                }
            })
        });
        self.dir = dir;
    }

    /// Draws the dialog. Called on every frame while it is open.
    pub fn show(&mut self, ctx: &Context) -> Choice {
        let (mut choice, mut to) = (Choice::Open, None);
        let win = Modal::new(Id::unique("choose a file"))
            .frame(
                Frame::new()
                    .corner_radius(16)
                    .inner_margin(20)
                    .fill(ctx.global_style().visuals.window_fill),
            )
            .show(ctx, |ui| {
                let p = pal(ui);
                ui.set_width(580.0);
                ui.spacing_mut().item_spacing.y = 10.0;
                ui.label(
                    RichText::new("Choose the key file from Google")
                        .font(bold(19.0))
                        .color(p.text),
                );
                ui.horizontal(|ui| {
                    for (name, dir) in &self.places {
                        if ui.button(*name).clicked() {
                            to = Some(dir.clone())
                        }
                    }
                    if let Some(up) = self.dir.parent() {
                        if ui.button("Up one folder").clicked() {
                            to = Some(up.into())
                        }
                    }
                });
                ui.add(
                    Label::new(
                        RichText::new(self.dir.display().to_string())
                            .size(13.0)
                            .color(p.dim),
                    )
                    .truncate(),
                );
                ScrollArea::vertical()
                    .auto_shrink(false)
                    .max_height(300.0)
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        if !self.error.is_empty() {
                            dim(ui, &self.error);
                        } else if self.rows.is_empty() {
                            dim(
                                ui,
                                "There are no folders and no .json files here.",
                            );
                        }
                        for r in &self.rows {
                            if row(ui, r) {
                                let path = self.dir.join(&r.name);
                                if r.dir {
                                    to = Some(path)
                                } else {
                                    choice = Choice::File(path)
                                }
                            }
                        }
                    });
                if ui.button("Cancel").clicked() {
                    choice = Choice::Closed
                }
            });
        if win.should_close() && matches!(choice, Choice::Open) {
            choice = Choice::Closed
        }
        if let Some(d) = to {
            self.go(d)
        }
        choice
    }

    #[cfg(test)]
    pub fn dir(&self) -> &std::path::Path {
        &self.dir
    }
}

/// Draws one line. True if it was clicked.
fn row(ui: &mut Ui, r: &Row) -> bool {
    let p = pal(ui);
    let (rect, resp) = ui
        .allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::click());
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, &r.name));
    if resp.hovered() || resp.has_focus() {
        ui.painter().rect_filled(rect, 9.0, p.soft);
    }
    let note = r.changed.filter(|_| !r.dir).map_or(String::new(), |t| {
        ago(t.elapsed().map_or(0, |d| d.as_secs()))
    });
    let mid = rect.center().y;
    icons::draw(
        ui.painter(),
        pos2(rect.left() + 20.0, mid),
        18.0,
        if r.dir { Icon::Folder } else { Icon::File },
        if r.dir { p.dim } else { p.accent },
    );
    let note = ui.painter().text(
        pos2(rect.right() - 12.0, mid),
        Align2::RIGHT_CENTER,
        note,
        FontId::proportional(12.0),
        p.dim,
    );
    let text =
        WidgetText::from(RichText::new(&r.name).size(14.5).color(p.text));
    let text = text.into_galley(
        ui,
        Some(TextWrapMode::Truncate),
        note.left() - rect.left() - 52.0,
        FontId::proportional(14.5),
    );
    ui.painter().galley(
        pos2(rect.left() + 40.0, mid - text.size().y / 2.0),
        text,
        p.text,
    );
    resp.clicked()
}
