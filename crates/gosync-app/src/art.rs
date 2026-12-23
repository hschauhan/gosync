//! The GoSync cloud, cut from the original icon, in any size and with a status
//! dot.

use crate::worker::Phase;
use eframe::egui::{Color32, ColorImage};

const ICON: &[u8] = include_bytes!("../../../assets/GoSyncIcon.png");

/// The original icon, as pixels.
pub struct Cloud {
    /// RGBA, one byte each.
    px: Vec<u8>,
    /// Width in pixels.
    w: usize,
}

impl Cloud {
    /// Unpacks the icon that is built into the program.
    pub fn load() -> Cloud {
        let i = eframe::icon_data::from_png_bytes(ICON)
            .expect("the icon is part of the program");
        Cloud {
            px: i.rgba,
            w: i.width as usize,
        }
    }

    /// The cloud without the lettering below it, on a transparent square.
    pub fn rgba(&self, size: usize) -> Vec<u8> {
        let (w, top) = (self.w, 14 * self.w / 512);
        let (h, pad) = (392 * w / 512, 60 * w / 512);
        let mut out = vec![0; size * size * 4];
        // Every new pixel is the average of the ones it covers, weighted by how
        // solid they are. Otherwise the edges would get a dark rim.
        for y in 0..size {
            for x in 0..size {
                let (x0, x1) =
                    (x * w / size, ((x + 1) * w / size).max(x * w / size + 1));
                let (y0, y1) =
                    (y * w / size, ((y + 1) * w / size).max(y * w / size + 1));
                let (mut sum, mut n) = ([0u32; 4], 0);
                for sy in y0..y1 {
                    for sx in x0..x1 {
                        n += 1;
                        if sy < pad || sy - pad >= h - top {
                            continue;
                        }
                        let p =
                            &self.px[((sy - pad + top) * w + sx) * 4..][..4];
                        let a = p[3] as u32;
                        for c in 0..3 {
                            sum[c] += p[c] as u32 * a
                        }
                        sum[3] += a;
                    }
                }
                let o = &mut out[(y * size + x) * 4..][..4];
                for c in 0..3 {
                    o[c] = (sum[c] / sum[3].max(1)) as u8
                }
                o[3] = (sum[3] / n) as u8;
            }
        }
        out
    }

    /// The same, for the window.
    pub fn image(&self, size: usize) -> ColorImage {
        ColorImage::from_rgba_unmultiplied([size, size], &self.rgba(size))
    }

    /// For the tray: a coloured dot in the corner tells the state.
    pub fn badge(&self, size: usize, phase: Phase, attention: bool) -> Vec<u8> {
        let dot = match phase {
            _ if attention => {
                return self.alert(size, Color32::from_rgb(0xDC, 0x26, 0x26))
            }
            Phase::Idle | Phase::Setup => return self.rgba(size),
            Phase::Syncing => Color32::from_rgb(0x25, 0x63, 0xEB),
            Phase::Paused | Phase::Offline => {
                Color32::from_rgb(0x6B, 0x72, 0x80)
            }
            Phase::Stuck | Phase::SignedOut => {
                return self.alert(size, Color32::from_rgb(0xDC, 0x26, 0x26))
            }
        };
        self.dotted(size, dot, false)
    }

    /// The cloud with an exclamation mark, also used in notifications.
    pub fn alert(&self, size: usize, colour: Color32) -> Vec<u8> {
        self.dotted(size, colour, true)
    }

    /// The cloud with a dot in the lower right corner, with a white rim.
    fn dotted(&self, size: usize, dot: Color32, mark: bool) -> Vec<u8> {
        let mut px = self.rgba(size);
        let (r, s) =
            (size as f32 * if mark { 0.25 } else { 0.21 }, size as f32);
        for y in 0..size {
            for x in 0..size {
                let (dx, dy) = (
                    (x as f32 + 0.5 - (s - r - 1.0)) / r,
                    (y as f32 + 0.5 - (s - r - 1.0)) / r,
                );
                let d = (dx * dx + dy * dy).sqrt() * r;
                // The two parts of the exclamation mark, cut out of the dot.
                let bang = mark
                    && dx.abs() < 0.13
                    && ((-0.5..0.12).contains(&dy)
                        || (0.28..0.52).contains(&dy));
                let o = &mut px[(y * size + x) * 4..][..4];
                if d < r * 0.82 && !bang {
                    o.copy_from_slice(&[dot.r(), dot.g(), dot.b(), 255]);
                } else if d < r {
                    o.copy_from_slice(&[255, 255, 255, 255]);
                }
            }
        }
        px
    }
}
