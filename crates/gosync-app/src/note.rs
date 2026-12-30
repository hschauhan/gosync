// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Notifications on the desktop.

use eframe::egui::Color32;
use gosync_service::worker::Note;

/// Shows a notification on the desktop. On a thread of its own: a desktop that
/// does not answer, or a mistake in the library, must not stop the window.
pub fn tell(note: Note, text: &str) {
    let text = text.to_string();
    std::thread::spawn(move || {
        if let Err(e) = send(note, &text) {
            eprintln!("gosync: no notification: {e}")
        }
    });
}

fn send(note: Note, text: &str) -> notify_rust::error::Result<()> {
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
        // The library asks the desktop for its version when it sends the first
        // picture. By then it is waiting for something else already, and
        // panics. So it asks here, and remembers the answer.
        let _ = *notify_rust::SPEC_VERSION;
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
    n.show().map(|_| ())
}

#[cfg(all(test, unix, not(target_os = "macos")))]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};

    const BUS: &str = "GOSYNC_TEST_BUS";

    /// Runs alone in a program, on a bus that belongs to the test.
    #[test]
    #[ignore = "started by the test below"]
    fn child() {
        if std::env::var_os(BUS).is_some() {
            // Nobody shows notifications there, so an error is fine.
            assert!(send(Note::Files, "Freed: 1 file").is_err());
            println!("still alive")
        }
    }

    #[test]
    fn a_picture_does_not_stop_the_window() {
        // It can start no programs, so nothing shows up on the real desktop.
        let dir = tempfile::tempdir().unwrap();
        let conf = dir.path().join("bus.conf");
        let text = format!(
            "<busconfig><type>session</type>\
            <listen>unix:tmpdir={}</listen><policy context=\"default\">\
            <allow send_destination=\"*\" eavesdrop=\"true\"/>\
            <allow eavesdrop=\"true\"/><allow own=\"*\"/>\
            </policy></busconfig>",
            dir.path().display()
        );
        std::fs::write(&conf, text).unwrap();
        let bus = Command::new("dbus-daemon")
            .arg("--config-file")
            .arg(&conf)
            .args(["--nofork", "--print-address"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        let Ok(mut bus) = bus else {
            eprintln!("not tested: there is no dbus-daemon");
            return;
        };
        let mut at = String::new();
        let mut out = BufReader::new(bus.stdout.take().unwrap());
        out.read_line(&mut at).unwrap();
        let done = Command::new(std::env::current_exe().unwrap())
            .args(["note::tests::child", "--exact", "--ignored"])
            .arg("--nocapture")
            .env("DBUS_SESSION_BUS_ADDRESS", at.trim())
            .env(BUS, "1")
            .output();
        let _ = bus.kill();
        let _ = bus.wait();
        let done = done.unwrap();
        let text = String::from_utf8_lossy(&done.stdout);
        assert!(
            done.status.success() && text.contains("still alive"),
            "{text}{}",
            String::from_utf8_lossy(&done.stderr)
        );
    }
}
