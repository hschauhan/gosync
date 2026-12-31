// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Colours, fonts and the small widgets that give GoSync its look.

use crate::icons::{self, Icon};
use eframe::egui::{self, *};
pub use gosync_service::tree::Mark;

/// The colour of the GoSync cloud.
pub const ORANGE: Color32 = Color32::from_rgb(0xE8, 0x55, 0x0C);

/// The colours of the light or the dark look.
pub struct Pal {
    /// Behind everything.
    pub back: Color32,
    /// The sidebar.
    pub side: Color32,
    /// Cards on the background.
    pub card: Color32,
    /// Thin lines and empty bars.
    pub line: Color32,
    /// Ordinary text.
    pub text: Color32,
    /// Less important text.
    pub dim: Color32,
    /// Links and what is selected.
    pub accent: Color32,
    /// A light background for selected things.
    pub soft: Color32,
    pub green: Color32,
    pub amber: Color32,
    pub red: Color32,
    pub blue: Color32,
}

/// The colours for the look in use.
pub fn pal(ui: &Ui) -> Pal {
    let c = Color32::from_rgb;
    if ui.visuals().dark_mode {
        Pal {
            back: c(0x19, 0x17, 0x16),
            side: c(0x12, 0x10, 0x0F),
            card: c(0x25, 0x22, 0x20),
            line: c(0x3A, 0x35, 0x31),
            text: c(0xF5, 0xF0, 0xEC),
            dim: c(0xAF, 0xA5, 0x9D),
            accent: c(0xFF, 0x8A, 0x4C),
            soft: c(0x43, 0x29, 0x1B),
            green: c(0x4A, 0xDE, 0x80),
            amber: c(0xFB, 0xBF, 0x24),
            red: c(0xF8, 0x71, 0x71),
            blue: c(0x60, 0xA5, 0xFA),
        }
    } else {
        Pal {
            back: c(0xFB, 0xF8, 0xF6),
            side: c(0xF3, 0xED, 0xE8),
            card: Color32::WHITE,
            line: c(0xE7, 0xDE, 0xD7),
            text: c(0x26, 0x20, 0x1C),
            dim: c(0x74, 0x69, 0x61),
            accent: c(0xC2, 0x41, 0x0C),
            soft: c(0xFD, 0xE6, 0xD8),
            green: c(0x15, 0x80, 0x3D),
            amber: c(0xB4, 0x53, 0x09),
            red: c(0xB9, 0x1C, 0x1C),
            blue: c(0x1D, 0x4E, 0xD8),
        }
    }
}

/// The bold font. egui has no bold of its own.
pub fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("bold".into()))
}

/// Fonts, colours and distances for the whole program.
pub fn setup(ctx: &Context) {
    let mut fonts = FontDefinitions::default();
    let mut add = |name: &str, data: &'static [u8]| {
        fonts.font_data.insert(
            name.into(),
            std::sync::Arc::new(FontData::from_static(data)),
        );
    };
    add(
        "noto",
        include_bytes!("../../../assets/fonts/NotoSans-Regular.ttf"),
    );
    add(
        "noto-bold",
        include_bytes!("../../../assets/fonts/NotoSans-Bold.ttf"),
    );
    // egui's own fonts stay as a reserve for signs that Noto Sans lacks.
    let others = fonts.families[&FontFamily::Proportional].clone();
    fonts
        .families
        .get_mut(&FontFamily::Proportional)
        .unwrap()
        .insert(0, "noto".into());
    let mut b = vec!["noto-bold".to_string()];
    b.extend(others);
    fonts.families.insert(FontFamily::Name("bold".into()), b);
    ctx.set_fonts(fonts);
    ctx.options_mut(|o| o.fallback_theme = Theme::Light);
    ctx.style_mut_of(Theme::Light, |s| {
        let c = Color32::from_rgb;
        let w = &mut s.visuals.widgets;
        (
            w.inactive.weak_bg_fill,
            w.hovered.weak_bg_fill,
            w.active.weak_bg_fill,
        ) = (
            c(0xF3, 0xEB, 0xE5),
            c(0xEA, 0xDD, 0xD3),
            c(0xE0, 0xCE, 0xC1),
        );
        w.open.weak_bg_fill = c(0xEA, 0xDD, 0xD3);
    });
    ctx.style_mut_of(Theme::Dark, |s| {
        let c = Color32::from_rgb;
        let w = &mut s.visuals.widgets;
        (
            w.inactive.weak_bg_fill,
            w.hovered.weak_bg_fill,
            w.active.weak_bg_fill,
        ) = (
            c(0x3A, 0x34, 0x30),
            c(0x4A, 0x42, 0x3C),
            c(0x55, 0x4B, 0x44),
        );
        w.open.weak_bg_fill = c(0x4A, 0x42, 0x3C);
    });
    ctx.all_styles_mut(|s| {
        s.text_styles
            .insert(TextStyle::Body, FontId::proportional(14.0));
        s.text_styles
            .insert(TextStyle::Button, FontId::proportional(14.0));
        s.text_styles
            .insert(TextStyle::Small, FontId::proportional(12.0));
        s.spacing.item_spacing = vec2(8.0, 8.0);
        s.spacing.button_padding = vec2(14.0, 7.0);
        s.spacing.interact_size.y = 32.0;
        s.interaction.selectable_labels = false;
        let v = &mut s.visuals;
        for w in [
            &mut v.widgets.noninteractive,
            &mut v.widgets.inactive,
            &mut v.widgets.hovered,
            &mut v.widgets.active,
            &mut v.widgets.open,
        ] {
            w.corner_radius = CornerRadius::same(8);
        }
        v.selection.bg_fill = ORANGE;
        v.selection.stroke = Stroke::new(1.0, Color32::WHITE);
    });
}

/// A box with round corners around some content.
pub fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let p = pal(ui);
    Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0, p.line))
        .corner_radius(14)
        .inner_margin(16)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

/// The title of a page, with an explanation if there is one.
pub fn title(ui: &mut Ui, text: &str, sub: &str) {
    let p = pal(ui);
    ui.label(RichText::new(text).font(bold(24.0)).color(p.text));
    if !sub.is_empty() {
        ui.label(RichText::new(sub).color(p.dim));
    }
    ui.add_space(6.0);
}

/// The title of a card.
pub fn heading(ui: &mut Ui, text: &str) {
    let p = pal(ui);
    ui.label(RichText::new(text).font(bold(15.0)).color(p.text));
}

/// Less important text.
pub fn dim(ui: &mut Ui, text: impl Into<String>) {
    let p = pal(ui);
    ui.label(RichText::new(text).color(p.dim).size(13.0));
}

/// The main button of a card.
pub fn primary(ui: &mut Ui, text: &str) -> Response {
    ui.add(
        Button::new(RichText::new(text).color(Color32::WHITE).font(bold(14.0)))
            .fill(Color32::from_rgb(0xC2, 0x41, 0x0C))
            .corner_radius(9),
    )
}

/// A button on the coloured status card.
pub fn on_colour(ui: &mut Ui, text: &str, strong: bool) -> Response {
    let (fill, ink) = if strong {
        (Color32::WHITE, Color32::from_rgb(0x7C, 0x2D, 0x12))
    } else {
        (Color32::from_white_alpha(45), Color32::WHITE)
    };
    ui.add(
        Button::new(RichText::new(text).color(ink).font(bold(14.0)))
            .fill(fill)
            .corner_radius(9)
            .min_size(vec2(104.0, 34.0)),
    )
}

/// An icon in a softly coloured circle.
pub fn badge(ui: &mut Ui, icon: Icon, colour: Color32, size: f32) {
    let (r, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    ui.painter().circle_filled(
        r.center(),
        size / 2.0,
        colour.gamma_multiply(0.16),
    );
    icons::draw(ui.painter(), r.center(), size * 0.5, icon, colour);
}

/// A badge with a round progress bar around its icon.
pub fn progress_badge(
    ui: &mut Ui,
    icon: Icon,
    colour: Color32,
    size: f32,
    part: Option<f32>,
) {
    let p = pal(ui);
    let (r, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    icons::draw(ui.painter(), r.center(), size * 0.5, icon, colour);
    ring(ui, r.center(), size / 2.0 - 1.5, 3.0, part, p.line, colour);
}

/// An on/off switch. `name` is for screen readers.
pub fn switch(ui: &mut Ui, on: &mut bool, name: &str) -> Response {
    let (r, mut resp) =
        ui.allocate_exact_size(vec2(44.0, 24.0), Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    resp.widget_info(|| WidgetInfo::selected(Role::Switch, true, *on, name));
    let t = ui.ctx().animate_bool_responsive(resp.id, *on);
    let p = pal(ui);
    ui.painter()
        .rect_filled(r, 12.0, p.line.lerp_to_gamma(ORANGE, t));
    if resp.has_focus() {
        ui.painter().rect_stroke(
            r.expand(2.0),
            14.0,
            Stroke::new(1.5, p.accent),
            StrokeKind::Outside,
        );
    }
    ui.painter().circle_filled(
        pos2(
            egui::lerp(r.left() + 12.0..=r.right() - 12.0, t),
            r.center().y,
        ),
        9.0,
        Color32::WHITE,
    );
    resp
}

/// One of several answers, of which only one can be chosen: its name, and below
/// it what it means. The whole box can be clicked.
pub fn option(ui: &mut Ui, on: bool, name: &str, about: &str) -> Response {
    let p = pal(ui);
    let wide = ui.available_width();
    let text = |text: &str, font, ink| {
        ui.painter().layout(text.into(), font, ink, wide - 60.0)
    };
    let name_text = text(name, bold(15.0), p.text);
    let about_text = text(about, FontId::proportional(13.0), p.dim);
    let (first, second) = (name_text.size().y, about_text.size().y);
    let (r, resp) = ui
        .allocate_exact_size(vec2(wide, first + second + 26.0), Sense::click());
    resp.widget_info(|| {
        WidgetInfo::selected(Role::RadioButton, true, on, name)
    });
    let bright = on || resp.hovered() || resp.has_focus();
    let line = if bright { ORANGE } else { p.line };
    let fill = if on { p.soft } else { p.back };
    let paint = ui.painter();
    let edge = Stroke::new(if on { 1.5 } else { 1.0 }, line);
    paint.rect(r, 11.0, fill, edge, StrokeKind::Inside);
    let dot = r.left_top() + vec2(24.0, 12.0 + first / 2.0);
    let ring = if on { ORANGE } else { p.dim };
    paint.circle_stroke(dot, 8.0, Stroke::new(1.5, ring));
    if on {
        paint.circle_filled(dot, 4.5, ORANGE);
    }
    let at = r.left_top() + vec2(46.0, 12.0);
    paint.galley(at, name_text, p.text);
    paint.galley(at + vec2(0.0, first + 2.0), about_text, p.dim);
    resp
}

/// A tick box with an icon and a name; the whole row can be clicked.
pub fn tick(
    ui: &mut Ui,
    mark: Mark,
    icon: Icon,
    name: &str,
    note: &str,
) -> Response {
    let (r, resp) = ui
        .allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::click());
    resp.widget_info(|| {
        WidgetInfo::selected(Role::CheckBox, true, mark == Mark::On, name)
    });
    let p = pal(ui);
    if resp.hovered() || resp.has_focus() {
        ui.painter()
            .rect_filled(r, 8.0, p.line.gamma_multiply(0.45));
    }
    let b = Rect::from_center_size(
        r.left_center() + vec2(18.0, 0.0),
        Vec2::splat(20.0),
    );
    match mark {
        Mark::On => {
            ui.painter().rect_filled(b, 6.0, ORANGE);
            icons::draw(
                ui.painter(),
                b.center(),
                15.0,
                Icon::Check,
                Color32::WHITE,
            );
        }
        Mark::Part => {
            ui.painter().rect_filled(b, 6.0, p.soft);
            ui.painter().rect_stroke(
                b,
                6.0,
                Stroke::new(1.5, ORANGE),
                StrokeKind::Inside,
            );
            ui.painter().rect_filled(
                Rect::from_center_size(b.center(), vec2(10.0, 3.0)),
                1.5,
                ORANGE,
            );
        }
        Mark::Off => {
            ui.painter().rect_stroke(
                b,
                6.0,
                Stroke::new(1.5, p.dim),
                StrokeKind::Inside,
            );
        }
    }
    let on = mark != Mark::Off;
    icons::draw(
        ui.painter(),
        r.left_center() + vec2(48.0, 0.0),
        19.0,
        icon,
        if on { p.accent } else { p.dim },
    );
    let note = ui.painter().text(
        r.right_center() - vec2(10.0, 0.0),
        Align2::RIGHT_CENTER,
        note,
        FontId::proportional(12.0),
        p.dim,
    );
    let text = WidgetText::from(RichText::new(name).size(14.5)).into_galley(
        ui,
        Some(TextWrapMode::Truncate),
        note.left() - r.left() - 80.0,
        FontId::proportional(14.5),
    );
    ui.painter().galley(
        r.left_center() + vec2(68.0, -text.size().y / 2.0),
        text,
        if on { p.text } else { p.dim },
    );
    resp
}

/// Shows or hides what is in a folder. Only takes up space if there is nothing
/// to show.
pub fn arrow(ui: &mut Ui, shown: bool, open: bool, name: &str) -> bool {
    let (r, resp) = ui.allocate_exact_size(
        vec2(24.0, 36.0),
        if shown {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    if !shown {
        return false;
    }
    resp.widget_info(|| {
        WidgetInfo::labeled(
            Role::Button,
            true,
            format!(
                "{} the folders in {name}",
                if open { "Hide" } else { "Show" }
            ),
        )
    });
    let p = pal(ui);
    let (c, ink) = (
        r.center(),
        if resp.hovered() || resp.has_focus() {
            p.accent
        } else {
            p.dim
        },
    );
    let pts = if open {
        [vec2(-5.0, -2.5), vec2(0.0, 2.5), vec2(5.0, -2.5)]
    } else {
        [vec2(-2.5, -5.0), vec2(2.5, 0.0), vec2(-2.5, 5.0)]
    };
    ui.painter().add(Shape::line(
        pts.iter().map(|v| c + *v).collect(),
        Stroke::new(1.8, ink),
    ));
    resp.clicked()
}

/// One choice out of a few, side by side.
pub fn segments<T: PartialEq + Copy>(
    ui: &mut Ui,
    now: &mut T,
    all: &[(T, &str)],
) -> bool {
    let p = pal(ui);
    let mut changed = false;
    Frame::new()
        .fill(p.back)
        .stroke(Stroke::new(1.0, p.line))
        .corner_radius(10)
        .inner_margin(3)
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            ui.spacing_mut().interact_size.y = 26.0;
            ui.spacing_mut().button_padding = vec2(12.0, 4.0);
            ui.horizontal(|ui| {
                let mut all: Vec<_> = all.iter().collect();
                if ui.layout().prefer_right_to_left() {
                    all.reverse()
                }
                for (v, name) in all {
                    let on = *now == *v;
                    let ink = if on { p.accent } else { p.dim };
                    let b = Button::new(RichText::new(*name).color(ink))
                        .fill(if on { p.soft } else { Color32::TRANSPARENT })
                        .corner_radius(8)
                        .selected(false);
                    let resp = ui.add(b);
                    if resp.clicked() && !on {
                        *now = *v;
                        changed = true;
                    }
                }
            });
        });
    changed
}

/// A rounded rectangle that fades from one colour to another.
pub fn gradient(
    painter: &Painter,
    r: Rect,
    radius: f32,
    from: Color32,
    to: Color32,
) {
    let mix = |p: Pos2| {
        let t = ((p.x - r.left()) / r.width() * 0.75
            + (p.y - r.top()) / r.height() * 0.25)
            .clamp(0.0, 1.0);
        from.lerp_to_gamma(to, t)
    };
    // A fan of triangles around the centre, each corner with its own colour.
    let mut mesh = Mesh::default();
    mesh.colored_vertex(r.center(), mix(r.center()));
    let corners = [
        (r.right() - radius, r.bottom() - radius),
        (r.left() + radius, r.bottom() - radius),
        (r.left() + radius, r.top() + radius),
        (r.right() - radius, r.top() + radius),
    ];
    let mut edge = vec![];
    for (i, c) in corners.iter().enumerate() {
        for s in 0..=12 {
            let a = (i as f32 + s as f32 / 12.0) * std::f32::consts::FRAC_PI_2;
            edge.push(pos2(c.0 + radius * a.cos(), c.1 + radius * a.sin()));
        }
    }
    let n = edge.len() as u32;
    for (i, e) in edge.iter().enumerate() {
        mesh.colored_vertex(*e, mix(*e));
        mesh.add_triangle(0, 1 + i as u32, 1 + (i as u32 + 1) % n);
    }
    painter.add(mesh);
    for (i, e) in edge.iter().enumerate() {
        let next = edge[(i + 1) % edge.len()];
        // smooths the edge
        painter.line_segment([*e, next], Stroke::new(1.2, mix(*e)));
    }
}

/// The time between two pictures of a ring that turns.
const TURNS: std::time::Duration = std::time::Duration::from_millis(66);

/// A ring that fills up; `part` None makes it spin.
/// A round progress bar; turns if `part` is not known.
pub fn ring(
    ui: &Ui,
    centre: Pos2,
    radius: f32,
    width: f32,
    part: Option<f32>,
    track: Color32,
    ink: Color32,
) {
    let painter = ui.painter();
    painter.circle_stroke(centre, radius, Stroke::new(width, track));
    let turn = std::f32::consts::TAU;
    let (start, len) = match part {
        Some(p) => (-turn / 4.0, p.clamp(0.0, 1.0) * turn),
        None => {
            // It may turn for hours. Without a graphics chip, the processor
            // draws every picture.
            ui.ctx().request_repaint_after(TURNS);
            ((ui.input(|i| i.time) * 4.0) as f32 % turn, turn / 4.0)
        }
    };
    if len > 0.0 {
        let pts = (0..=64)
            .map(|i| {
                centre + radius * Vec2::angled(start + len * i as f32 / 64.0)
            })
            .collect();
        painter.add(Shape::line(pts, Stroke::new(width, ink)));
    }
}

/// The themes and their names in the settings file.
pub const THEMES: &[(ThemePreference, &str)] = &[
    (ThemePreference::System, "system"),
    (ThemePreference::Light, "light"),
    (ThemePreference::Dark, "dark"),
];
