// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Google Drive and OneDrive in one window. What belongs to one drive is a
//! `Side`. The window always shows one of them, and the other one waits in
//! `Gui::other`. Everything here is about more than one drive.

use crate::chooser::Chooser;
use crate::theme::*;
use crate::transfer::Speed;
use crate::tray::Look;
use crate::ui::Gui;
use crate::welcome::{DriveOff, Signing};
use crate::wizard::Wizard;
use eframe::egui::*;
use gosync_service::cloud::Cloud;
use gosync_service::mirror::Far;
use gosync_service::settings::Env;
use gosync_service::worker::{Phase, Worker};
use std::collections::{HashMap, HashSet};
use std::mem::swap;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Instant;

/// Both, in the order of the window.
pub const BOTH: [Cloud; 2] = [Cloud::Google, Cloud::OneDrive];

/// The drive that is not shown now. The fields are explained in `Gui`.
pub struct Side {
    env: Env,
    worker: Option<Worker>,
    far: Option<Far>,
    signing: Option<Signing>,
    drive_off: Option<DriveOff>,
    chooser: Option<Chooser>,
    syncing: (bool, Option<Instant>),
    answered: usize,
    said: usize,
    where_to: String,
    open: HashSet<String>,
    closing: Option<JoinHandle<()>>,
    confirm_out: bool,
    read: Option<usize>,
    noted: Option<usize>,
    speed: Speed,
    speeds: HashMap<String, Speed>,
    portrait: Option<(Arc<Vec<u8>>, Option<TextureHandle>)>,
    draft: Option<gosync_core::Picks>,
    wizard: Wizard,
}

impl Side {
    fn new(env: Env, far: Option<Far>) -> Side {
        Side {
            env,
            worker: None,
            far,
            signing: None,
            drive_off: None,
            chooser: None,
            syncing: (false, None),
            answered: 0,
            said: 0,
            where_to: String::new(),
            open: HashSet::new(),
            closing: None,
            confirm_out: false,
            read: None,
            noted: None,
            speed: Speed::default(),
            speeds: Default::default(),
            portrait: None,
            draft: None,
            wizard: Default::default(),
        }
    }

    /// Something that only the user can answer, and that is not seen here.
    fn asks(&self) -> bool {
        let Some(w) = &self.worker else { return false };
        let v = w.view();
        v.question.as_ref().is_some_and(|q| q.asked != self.said)
    }
}

impl Drop for Side {
    fn drop(&mut self) {
        self.worker = None;
        if let Some(c) = self.closing.take() {
            let _ = c.join();
        }
    }
}

/// How urgent a state is, for the one icon in the tray.
fn weight(p: Phase) -> u8 {
    match p {
        Phase::SignedOut | Phase::Stuck => 6,
        Phase::Syncing => 5,
        Phase::Offline => 4,
        Phase::Setup => 3,
        Phase::Idle => 2,
        Phase::Paused => 1,
    }
}

/// One icon for both drives.
pub fn together(a: Look, b: Look) -> Look {
    let text = BOTH
        .iter()
        .zip([&a, &b])
        .map(|(c, l)| {
            let first = l.text.lines().next().unwrap_or_default();
            format!("{}: {first}", c.name())
        })
        .collect::<Vec<_>>()
        .join("\n");
    Look {
        phase: if weight(a.phase) >= weight(b.phase) {
            a.phase
        } else {
            b.phase
        },
        attention: a.attention || b.attention,
        text,
        both: true,
    }
}

impl Gui {
    /// Connects to the part of gosyncd for OneDrive, if there is one.
    pub fn connect_other(&mut self) {
        let env = self.env.of(Cloud::OneDrive);
        if env.app.is_some() || env.load_account().is_some() {
            let far = Far::new(env.clone(), self.wake.clone());
            self.other = Some(Side::new(env, Some(far)))
        }
    }

    /// For pictures: as if this were Google Drive, and OneDrive in use too, or
    /// about to be.
    #[cfg(debug_assertions)]
    pub fn show_both(&mut self, used: bool) {
        use gosync_service::scene::Scene;
        let mut o = Side::new(self.env.of(Cloud::OneDrive), None);
        if used {
            let w = Worker::scene(Scene::Done);
            {
                let mut v = w.view();
                v.cloud = Cloud::OneDrive;
                v.folder = "/home/john/OneDrive".into();
            }
            o.worker = Some(w)
        }
        self.other = Some(o)
    }

    /// Shows the other drive. The page stays.
    pub fn turn(&mut self) {
        let Some(o) = &mut self.other else { return };
        swap(&mut self.env, &mut o.env);
        swap(&mut self.worker, &mut o.worker);
        swap(&mut self.far, &mut o.far);
        swap(&mut self.signing, &mut o.signing);
        swap(&mut self.drive_off, &mut o.drive_off);
        swap(&mut self.chooser, &mut o.chooser);
        swap(&mut self.syncing, &mut o.syncing);
        swap(&mut self.answered, &mut o.answered);
        swap(&mut self.said, &mut o.said);
        swap(&mut self.where_to, &mut o.where_to);
        swap(&mut self.open, &mut o.open);
        swap(&mut self.closing, &mut o.closing);
        swap(&mut self.confirm_out, &mut o.confirm_out);
        swap(&mut self.read, &mut o.read);
        swap(&mut self.noted, &mut o.noted);
        swap(&mut self.speed, &mut o.speed);
        swap(&mut self.speeds, &mut o.speeds);
        swap(&mut self.portrait, &mut o.portrait);
        swap(&mut self.draft, &mut o.draft);
        swap(&mut self.wizard, &mut o.wizard);
    }

    /// Shows this drive.
    pub fn turn_to(&mut self, cloud: Cloud) {
        if self.env.cloud != cloud {
            self.turn()
        }
    }

    /// Does something with each of the drives in use.
    pub fn each(&mut self, mut f: impl FnMut(&mut Gui)) {
        if self.worker.is_some() {
            f(self)
        }
        if self.both() || (self.other_used() && self.worker.is_none()) {
            self.turn();
            f(self);
            self.turn()
        }
    }

    /// Somebody is signed in to the drive that is not shown.
    pub fn other_used(&self) -> bool {
        self.other.as_ref().is_some_and(|o| o.worker.is_some())
    }

    /// Somebody is signed in to both.
    pub fn both(&self) -> bool {
        self.worker.is_some() && self.other_used()
    }

    /// Catches up with the other drive, and decides which one is shown.
    pub fn follow_other(&mut self, ctx: &Context) {
        if self.other.is_none() {
            return;
        }
        self.turn();
        self.follow_side(ctx, false);
        self.turn();
        // A question of the other drive cannot wait behind this one.
        let asks = self.other.as_ref().is_some_and(|o| o.asks());
        let busy = self.signing.is_some()
            || self.closing.is_some()
            || self.next.is_some();
        let left = self.worker.is_none() && !self.adding && self.other_used();
        if (asks || left) && !busy {
            self.turn();
            self.adding = false
        }
    }

    /// Two tabs at the top of the sidebar, if both drives are in use.
    pub fn drive_tabs(&mut self, ui: &mut Ui) {
        if !self.both() {
            return;
        }
        let p = pal(ui);
        let (all, _) = ui.allocate_exact_size(
            vec2(ui.available_width(), 34.0),
            Sense::hover(),
        );
        ui.painter().rect_filled(all, 10.0, p.line);
        let (left, right) = all.split_left_right_at_fraction(0.56);
        let now = self.env.cloud;
        let mut to = None;
        for (c, r) in BOTH.into_iter().zip([left, right]) {
            let r = r.shrink(3.0);
            let on = c == now;
            let resp =
                ui.interact(r, ui.scope_id().with(c.name()), Sense::click());
            resp.widget_info(|| {
                WidgetInfo::selected(Role::Tab, true, on, c.name())
            });
            if on {
                ui.painter().rect_filled(r, 8.0, p.card);
            }
            if resp.has_focus() {
                let line = Stroke::new(1.5, p.accent);
                ui.painter().rect_stroke(r, 8.0, line, StrokeKind::Inside);
            }
            let ink = if on { p.accent } else { p.text };
            ui.painter().text(
                r.center(),
                Align2::CENTER_CENTER,
                c.name(),
                bold(12.5),
                ink,
            );
            // Something to look at on the other side.
            if !on && self.other.as_ref().is_some_and(|o| o.needs_a_look()) {
                ui.painter().circle_filled(
                    r.right_top() + vec2(-5.0, 5.0),
                    4.0,
                    Color32::from_rgb(0xB9, 0x1C, 0x1C),
                );
            }
            if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() && !on {
                to = Some(c)
            }
        }
        if to.is_some() {
            self.next = to
        }
        ui.add_space(8.0);
    }

    /// In the sidebar: the way to the second drive, while there is only one.
    pub fn add_button(&mut self, ui: &mut Ui) {
        let Some(o) = &self.other else { return };
        if o.worker.is_some() || o.closing.is_some() {
            return;
        }
        let cloud = o.env.cloud;
        if ui.button(format!("Add {}", cloud.name())).clicked() {
            self.adding = true;
            self.problem.clear();
            self.next = Some(cloud)
        }
    }

    /// While the second drive is added: the way back to the first one.
    pub fn back_button(&mut self, ui: &mut Ui) {
        let Some(o) = self.other.as_ref().filter(|o| o.worker.is_some()) else {
            return;
        };
        let cloud = o.env.cloud;
        if ui.button(format!("Back to {}", cloud.name())).clicked() {
            (self.signing, self.drive_off) = (None, None);
            (self.adding, self.own_key) = (false, false);
            self.problem.clear();
            self.next = Some(cloud)
        }
    }
}

impl Side {
    fn needs_a_look(&self) -> bool {
        self.worker.as_ref().is_some_and(|w| {
            let v = w.view();
            !v.held.is_empty()
                || !v.issues.is_empty()
                || matches!(
                    v.phase,
                    Phase::SignedOut | Phase::Stuck | Phase::Setup
                )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_icon_for_two() {
        let look = |phase, attention, text: &str| Look {
            phase,
            attention,
            text: text.into(),
            both: false,
        };
        let l = together(
            look(Phase::Idle, false, "Up to date\n2 minutes ago"),
            look(Phase::SignedOut, true, "Please sign in again"),
        );
        assert_eq!(l.phase, Phase::SignedOut);
        assert!(l.attention && l.both);
        assert_eq!(
            l.text,
            "Google Drive: Up to date\nOneDrive: Please sign in again"
        );
        // Only if both are stopped, it shows that.
        let (a, b) =
            (look(Phase::Paused, false, ""), look(Phase::Idle, false, ""));
        assert_eq!(together(a.clone(), b).phase, Phase::Idle);
        assert_eq!(together(a.clone(), a).phase, Phase::Paused);
    }
}
