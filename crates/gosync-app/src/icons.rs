// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Icons drawn as lines, so that they look the same on every system.

use eframe::egui::*;

/// Every icon in the program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Cloud,
    Folder,
    File,
    Person,
    Sliders,
    Down,
    Up,
    Move,
    Trash,
    Warn,
    Check,
    Pause,
    NoSignal,
    Question,
}

/// Draws on a 24 x 24 grid scaled to `size`.
pub fn draw(p: &Painter, centre: Pos2, size: f32, icon: Icon, ink: Color32) {
    let k = size / 24.0;
    let at = |x: f32, y: f32| centre + vec2(x - 12.0, y - 12.0) * k;
    let pen = Stroke::new((2.0 * k).max(1.3), ink);
    let line = |pts: &[(f32, f32)]| {
        let pts: Vec<Pos2> = pts.iter().map(|&(x, y)| at(x, y)).collect();
        for q in &pts {
            p.circle_filled(*q, pen.width / 2.0, ink);
        } // round ends and corners
        p.add(Shape::line(pts, pen));
    };
    let arc = |x: f32, y: f32, r: f32, from: f32, to: f32| {
        let n = 24;
        let pts: Vec<(f32, f32)> = (0..=n)
            .map(|i| {
                let a = (from + (to - from) * i as f32 / n as f32).to_radians();
                (x + r * a.cos(), y + r * a.sin())
            })
            .collect();
        let pts = pts.iter().map(|&(x, y)| at(x, y)).collect();
        p.add(Shape::line(pts, pen));
    };
    match icon {
        Icon::File => {
            line(&[
                (14.0, 3.0),
                (6.0, 3.0),
                (6.0, 21.0),
                (18.0, 21.0),
                (18.0, 7.0),
                (14.0, 3.0),
                (14.0, 7.0),
                (18.0, 7.0),
            ]);
        }
        Icon::Cloud => {
            line(&[(7.0, 19.0), (17.5, 19.0)]);
            arc(7.0, 14.5, 4.5, 90.0, 262.0);
            arc(11.8, 10.0, 5.8, 186.0, 338.0);
            arc(17.5, 14.0, 5.0, 272.0, 450.0);
        }
        Icon::Folder => line(&[
            (3.0, 19.0),
            (3.0, 5.0),
            (9.0, 5.0),
            (11.5, 8.0),
            (21.0, 8.0),
            (21.0, 19.0),
            (3.0, 19.0),
        ]),
        Icon::Person => {
            p.circle_stroke(at(12.0, 8.0), 4.0 * k, pen);
            arc(12.0, 21.0, 7.5, 180.0, 360.0);
        }
        Icon::Sliders => {
            for (y, x) in [(6.0, 15.5), (12.0, 8.0), (18.0, 14.0)] {
                line(&[(3.5, y), (x - 2.6, y)]);
                line(&[(x + 2.6, y), (20.5, y)]);
                p.circle_stroke(at(x, y), 2.5 * k, pen);
            }
        }
        Icon::Down => {
            line(&[(12.0, 4.5), (12.0, 19.0)]);
            line(&[(6.0, 13.0), (12.0, 19.0), (18.0, 13.0)])
        }
        Icon::Up => {
            line(&[(12.0, 19.5), (12.0, 5.0)]);
            line(&[(6.0, 11.0), (12.0, 5.0), (18.0, 11.0)])
        }
        Icon::Move => {
            line(&[(4.5, 12.0), (19.0, 12.0)]);
            line(&[(13.0, 6.0), (19.0, 12.0), (13.0, 18.0)])
        }
        Icon::Trash => {
            line(&[(4.0, 6.5), (20.0, 6.5)]);
            line(&[(9.0, 6.5), (9.0, 3.5), (15.0, 3.5), (15.0, 6.5)]);
            line(&[(6.0, 6.5), (7.0, 20.5), (17.0, 20.5), (18.0, 6.5)]);
        }
        Icon::Warn => {
            line(&[(12.0, 3.5), (21.5, 20.0), (2.5, 20.0), (12.0, 3.5)]);
            line(&[(12.0, 9.5), (12.0, 13.5)]);
            p.circle_filled(at(12.0, 16.8), 1.2 * k, ink);
        }
        Icon::Check => line(&[(4.5, 12.5), (10.0, 18.0), (19.5, 6.5)]),
        Icon::Pause => {
            line(&[(8.5, 5.5), (8.5, 18.5)]);
            line(&[(15.5, 5.5), (15.5, 18.5)])
        }
        Icon::NoSignal => {
            arc(12.0, 19.0, 5.5, 225.0, 315.0);
            arc(12.0, 19.0, 10.5, 225.0, 315.0);
            p.circle_filled(at(12.0, 19.0), 1.6 * k, ink);
            line(&[(4.0, 3.5), (20.0, 20.5)]);
        }
        Icon::Question => {
            arc(12.0, 8.5, 4.5, 180.0, 405.0);
            line(&[(15.1, 11.7), (12.0, 14.8), (12.0, 16.0)]);
            p.circle_filled(at(12.0, 20.0), 1.4 * k, ink);
        }
    }
}
