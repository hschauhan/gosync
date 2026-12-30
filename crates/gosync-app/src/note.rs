// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Notifications on the desktop.

use eframe::egui::Color32;
use gosync_service::worker::Note;

/// Shows a notification on the desktop.
pub fn tell(note: Note, text: &str) {
    let mut n = notify_rust::Notification::new();
    let title = match note {
        Note::Deletion => "Delete all of these?",
        Note::Conflict => "Two versions kept",
        Note::Files => "Files on demand",
    };
    n.summary(title).appname("GoSync").body(text);
    // Windows and macOS show the icon of the installed app by themselves.
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let colour = match note {
            Note::Deletion => Color32::from_rgb(0xDC, 0x26, 0x26),
            Note::Conflict => Color32::from_rgb(0xD9, 0x77, 0x06),
            Note::Files => Color32::from_rgb(0x2B, 0x7D, 0xE9),
        };
        let px = crate::art::Cloud::load().alert(96, colour);
        if let Ok(i) = notify_rust::Image::from_rgba(96, 96, px) {
            n.image_data(i);
        }
    }
    let _ = n.show();
}
