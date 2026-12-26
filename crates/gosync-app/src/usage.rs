// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The storage bar: what fills the Drive, in the colours GoSync has always
//! used.

use crate::theme::*;
use crate::ui::size;
use eframe::egui::*;
use gosync_google::About;

/// Bytes in each of `GROUPS`: on Drive, and the part of it that is on this
/// computer too.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Usage {
    pub all: [u64; 5],
    pub here: [u64; 5],
}

impl Usage {
    /// Counts a file.
    pub fn add(&mut self, name: &str, bytes: u64, here: bool) {
        let g = group(name);
        self.all[g] += bytes;
        if here {
            self.here[g] += bytes
        }
    }

    /// A file, or a part of it, that was on Drive only.
    pub fn arrived(&mut self, name: &str, bytes: u64) {
        let g = group(name);
        self.here[g] = (self.here[g] + bytes).min(self.all[g]);
    }

    /// Bytes in all files on Drive.
    pub fn files(&self) -> u64 {
        self.all.iter().sum()
    }
}

/// The groups, in the order of the bar.
const GROUPS: [(&str, Color32); 5] = [
    ("Videos", Color32::from_rgb(0x1B, 0xB4, 0x3A)),
    ("Photos", Color32::from_rgb(0xFF, 0x55, 0x00)),
    ("Documents", Color32::from_rgb(0x99, 0x1F, 0xA8)),
    ("Audio", Color32::from_rgb(0xF7, 0xCF, 0x1D)),
    ("Others", Color32::from_rgb(0xF4, 0xA9, 0xB4)),
];
/// Not files on Drive, but in the same storage.
const OUTSIDE: &str = "Outside Drive";
const ELSEWHERE: Color32 = Color32::from_rgb(0x8A, 0x93, 0x9E);

/// The place in `GROUPS` for a file, by the end of its name.
pub fn group(name: &str) -> usize {
    let ext = name
        .rsplit_once('.')
        .map_or(String::new(), |e| e.1.to_ascii_lowercase());
    match ext.as_str() {
        "mp4" | "mov" | "mkv" | "avi" | "webm" | "m4v" | "mpg" | "mpeg"
        | "3gp" | "3g2" | "wmv" | "flv" | "mts" | "m2ts" | "vob" | "ogv"
        | "divx" | "rmvb" => 0,
        "jpg" | "jpeg" | "png" | "heic" | "heif" | "gif" | "webp" | "bmp"
        | "tif" | "tiff" | "svg" | "avif" | "ico" | "psd" | "xcf" | "ai"
        | "dng" | "raw" | "cr2" | "cr3" | "nef" | "arw" | "orf" | "rw2"
        | "raf" => 1,
        "pdf" | "doc" | "docx" | "odt" | "rtf" | "txt" | "md" | "tex"
        | "xls" | "xlsx" | "ods" | "csv" | "ppt" | "pptx" | "odp" | "key"
        | "pages" | "numbers" | "epub" | "mobi" | "djvu" | "ps" | "html"
        | "htm" | "vcf" | "ics" | "eml" => 2,
        "mp3" | "flac" | "wav" | "m4a" | "aac" | "ogg" | "oga" | "opus"
        | "wma" | "aif" | "aiff" | "amr" | "ape" | "mid" | "midi" => 3,
        _ => 4,
    }
}

/// The bar with its legend.
pub fn storage_card(ui: &mut Ui, about: &About, usage: &Usage) {
    let p = pal(ui);
    let files = usage.files();
    let used = about.used.max(files);
    // Without a limit the bar shows how the used part is made up.
    let total = about.limit.unwrap_or(used).max(used).max(1);
    let mut parts: Vec<(&str, Color32, u64, u64)> = GROUPS
        .iter()
        .enumerate()
        .map(|(i, g)| (g.0, g.1, usage.all[i], usage.here[i]))
        .collect();
    parts.push((OUTSIDE, ELSEWHERE, used - files, used - files));
    parts.retain(|x| x.2 > 0);
    card(ui, |ui| {
        ui.horizontal(|ui| {
            heading(ui, "Drive storage");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                match about.limit {
                    Some(limit) => dim(
                        ui,
                        format!("{} of {} used", size(used), size(limit)),
                    ),
                    None => dim(ui, format!("{} used", size(used))),
                }
            });
        });
        let (r, _) = ui.allocate_exact_size(
            vec2(ui.available_width(), 24.0),
            Sense::hover(),
        );
        ui.painter().rect_filled(r, 8.0, p.line);
        let (mut x, last) = (r.left(), parts.len().saturating_sub(1));
        for (i, (name, ink, n, here)) in parts.iter().enumerate() {
            // Small groups stay visible.
            let w = (r.width() * (*n as f64 / total as f64) as f32)
                .max(4.0)
                .min(r.right() - x);
            let seg =
                Rect::from_min_size(pos2(x, r.top()), vec2(w, r.height()));
            let full = i == last && seg.right() > r.right() - 1.0;
            let (a, b) = (if i == 0 { 8 } else { 0 }, if full { 8 } else { 0 });
            // A thin gap keeps neighbours apart, also for people who cannot
            // tell the colours apart.
            let shape = if full {
                seg
            } else {
                seg.with_max_x((seg.right() - 2.0).max(seg.left() + 2.0))
            };
            let round = CornerRadius {
                nw: a,
                sw: a,
                ne: b,
                se: b,
            };
            ui.painter()
                .rect_filled(shape, round, ink.gamma_multiply(0.35));
            // The part that is on this computer too is drawn in full colour.
            let solid = shape.with_max_x(
                shape.left()
                    + shape.width() * (*here as f64 / *n as f64) as f32,
            );
            ui.painter()
                .with_clip_rect(solid.intersect(ui.clip_rect()))
                .rect_filled(shape, round, *ink);
            let share = *n as f64 * 100.0 / total as f64;
            ui.interact(seg, ui.scope_id().with(*name), Sense::hover())
                .on_hover_ui(|ui| {
                    ui.label(format!("{name}: {}, {share:.1}%", size(*n)));
                    if *name != OUTSIDE {
                        ui.label(format!(
                            "{} of it on this computer",
                            size(*here)
                        ));
                    }
                });
            x += w;
        }
        // The legend, three to a line.
        let free = about
            .limit
            .map(|l| ("Free", p.line, l.saturating_sub(used), 0));
        let legend: Vec<_> = parts.iter().copied().chain(free).collect();
        for line in legend.chunks(3) {
            ui.columns(3, |cols| {
                for (ui, (name, ink, n, _)) in cols.iter_mut().zip(line) {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let (d, _) = ui.allocate_exact_size(
                            Vec2::splat(13.0),
                            Sense::hover(),
                        );
                        ui.painter().rect(
                            d,
                            4.0,
                            *ink,
                            Stroke::new(1.0, p.dim.gamma_multiply(0.4)),
                            StrokeKind::Inside,
                        );
                        let l = ui.label(
                            RichText::new(*name).size(13.5).color(p.text),
                        );
                        if *name == OUTSIDE {
                            l.on_hover_text(
                                "Mostly Google Photos and Gmail. They share \
                                    this storage with Drive.",
                            );
                        }
                        ui.add(
                            Label::new(
                                RichText::new(size(*n)).size(13.5).color(p.dim),
                            )
                            .truncate(),
                        );
                    });
                }
            });
        }
        if files > 0 {
            let here: u64 = usage.here.iter().sum();
            dim(
                ui,
                format!(
                    "Solid: also on this computer ({}). Pale: only on Drive \
                        ({}).",
                    size(here),
                    size(files - here)
                ),
            );
        }
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn downloads_fill_the_bar() {
        let mut u = super::Usage::default();
        u.add("a.mp4", 100, false);
        u.add("b.jpg", 10, true);
        u.arrived("x/a.mp4", 40);
        assert_eq!((u.files(), u.here[0], u.here[1]), (110, 40, 10));
        u.arrived("x/a.mp4", 90);
        assert_eq!(u.here[0], 100, "never more than there is");
    }

    #[test]
    fn groups() {
        let g = |n: &str| super::GROUPS[super::group(n)].0;
        assert_eq!(
            [
                g("a.MP4"),
                g("b.tar.gz"),
                g("c.jpeg"),
                g("d.pdf"),
                g("e.flac"),
                g("mp3")
            ],
            ["Videos", "Others", "Photos", "Documents", "Audio", "Others"]
        );
    }
}
