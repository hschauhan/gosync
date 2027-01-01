// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The tray icon. Linux and FreeBSD use the desktop's D-Bus tray; Windows and
//! macOS their own.

use crate::art::Logo;
use gosync_service::cloud::Cloud;
use gosync_service::worker::Phase;
use std::sync::Arc;

/// What was clicked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayEvent {
    Open,
    OpenFolder,
    /// Of this drive only.
    OpenOne(Cloud),
    Sync,
    Pause,
    Quit,
}

/// Hears about clicks. Called on a thread of the tray.
pub type OnEvent = Arc<dyn Fn(TrayEvent) + Send + Sync>;

/// What the icon shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Look {
    pub phase: Phase,
    /// GoSync waits for a decision, or something went wrong.
    pub attention: bool,
    /// For the tooltip.
    pub text: String,
    /// Two drives are in use.
    pub both: bool,
}

/// The menu, from top to bottom.
const MENU: &[(TrayEvent, &str)] = &[
    (TrayEvent::Open, "Open GoSync"),
    (TrayEvent::OpenFolder, "Open the synced folder"),
    (TrayEvent::Sync, "Sync now"),
    (TrayEvent::Pause, "Stop syncing"),
    (TrayEvent::Quit, "Close GoSync"),
];

/// Instead of "Open the synced folder", if there are two.
#[cfg(all(unix, not(target_os = "macos")))]
const OPEN: &[(TrayEvent, &str)] = &[
    (
        TrayEvent::OpenOne(Cloud::Google),
        "Open the folder of Google Drive",
    ),
    (
        TrayEvent::OpenOne(Cloud::OneDrive),
        "Open the folder of OneDrive",
    ),
];

/// "Stop syncing" turns into "Start syncing". "Close GoSync" only takes the icon
/// away: gosyncd goes on.
fn label(e: TrayEvent, name: &str, phase: Phase) -> &str {
    if e == TrayEvent::Pause && phase == Phase::Paused {
        "Start syncing"
    } else {
        name
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod imp {
    use super::*;
    use ksni::blocking::{Handle, TrayMethods};
    use ksni::menu::StandardItem;

    /// The icon as the desktop asks for it.
    struct Item {
        cloud: Logo,
        look: Look,
        on: OnEvent,
    }

    impl ksni::Tray for Item {
        fn id(&self) -> String {
            "gosync".into()
        }

        fn title(&self) -> String {
            "GoSync".into()
        }

        fn activate(&mut self, _: i32, _: i32) {
            (self.on)(TrayEvent::Open)
        }

        fn tool_tip(&self) -> ksni::ToolTip {
            ksni::ToolTip {
                title: "GoSync".into(),
                description: self.look.text.clone(),
                ..Default::default()
            }
        }

        /// In several sizes. The panel takes the one that fits best.
        fn icon_pixmap(&self) -> Vec<ksni::Icon> {
            [24, 48, 64]
                .map(|size| {
                    let mut data = self.cloud.badge(
                        size,
                        self.look.phase,
                        self.look.attention,
                    );
                    // RGBA to ARGB
                    data.chunks_exact_mut(4).for_each(|p| p.rotate_right(1));
                    ksni::Icon {
                        width: size as i32,
                        height: size as i32,
                        data,
                    }
                })
                .into()
        }

        fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
            // With two drives, each has an entry for its folder.
            let own = match self.look.both {
                true => OPEN,
                false => &MENU[1..2],
            };
            [&MENU[..1], own, &MENU[2..]]
                .concat()
                .into_iter()
                .map(|(e, name)| {
                    StandardItem {
                        label: label(e, name, self.look.phase).into(),
                        activate: Box::new(move |t: &mut Self| (t.on)(e)),
                        ..Default::default()
                    }
                    .into()
                })
                .collect()
        }
    }

    /// Takes the icon away when dropped.
    pub struct Tray(Handle<Item>);

    impl Tray {
        /// None if this desktop has no tray. With `early` the icon appears once
        /// the panel is ready.
        pub fn new(look: Look, on: OnEvent, early: bool) -> Option<Tray> {
            Item {
                cloud: Logo::tray(),
                look,
                on,
            }
            .assume_sni_available(early)
            .spawn()
            .ok()
            .map(Tray)
        }

        /// Shows a new state.
        pub fn set(&self, look: &Look) {
            let look = look.clone();
            self.0.update(move |t| t.look = look);
        }
    }
}

#[cfg(any(windows, target_os = "macos"))]
mod imp {
    use super::*;
    use tray_icon::menu::{Menu, MenuEvent, MenuItem};
    use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

    /// Takes the icon away when dropped.
    pub struct Tray {
        icon: TrayIcon,
        pause: Option<MenuItem>,
        cloud: Logo,
    }

    impl Tray {
        pub fn new(look: Look, on: OnEvent, early: bool) -> Option<Tray> {
            let menu = Menu::new();
            let mut pause = None;
            let mut ids = vec![];
            for &(e, name) in MENU {
                let item = MenuItem::new(name, true, None);
                menu.append(&item).ok()?;
                ids.push((item.id().clone(), e));
                if e == TrayEvent::Pause {
                    pause = Some(item)
                }
            }
            MenuEvent::set_event_handler(Some(move |m: MenuEvent| {
                if let Some((_, e)) = ids.iter().find(|(id, _)| *id == m.id) {
                    on(*e)
                }
            }));
            let icon = TrayIconBuilder::new()
                .with_menu(Box::new(menu))
                .build()
                .ok()?;
            let t = Tray {
                icon,
                pause,
                cloud: Logo::tray(),
            };
            t.set(&look);
            Some(t)
        }

        pub fn set(&self, look: &Look) {
            let px = self.cloud.badge(32, look.phase, look.attention);
            let _ = self.icon.set_icon(Icon::from_rgba(px, 32, 32).ok());
            let _ = self
                .icon
                .set_tooltip(Some(format!("GoSync: {}", look.text)));
            if let Some(p) = &self.pause {
                p.set_text(label(TrayEvent::Pause, "Stop syncing", look.phase))
            }
        }
    }
}

pub use imp::Tray;
