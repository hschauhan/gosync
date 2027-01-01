// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Whether gosyncd syncs or waits. gosyncd itself always runs; `gosync stop`,
//! `start` and `autostart` turn this switch.

use crate::cloud::Cloud;
use crate::settings::Env;
use serde::{Deserialize, Serialize};
use std::io;
use std::process::{Command, Stdio};

/// Kept apart from the settings: it belongs to the computer, and stays after
/// signing out.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Switch {
    /// Sync after a restart of the computer, without being asked.
    pub autostart: bool,
    /// The user has stopped it, or it waits after a restart.
    pub stopped: bool,
    /// The start of the computer for which `stopped` counts.
    boot: String,
}

impl Default for Switch {
    fn default() -> Self {
        Switch {
            autostart: true,
            stopped: false,
            boot: String::new(),
        }
    }
}

impl Switch {
    /// As it was left. If the computer was restarted since, `autostart`
    /// decides.
    pub fn load(env: &Env) -> Switch {
        let mut s = env.load_switch().unwrap_or_default();
        // That is one choice for the computer, whatever it syncs with.
        if let Some(first) = env.of(Cloud::Google).load_switch() {
            s.autostart = first.autostart
        }
        s.at(boot())
    }

    fn at(mut self, boot: String) -> Switch {
        if self.boot != boot || boot.is_empty() {
            self.stopped = !self.autostart
        }
        self.boot = boot;
        self
    }

    pub fn save(&self, env: &Env) -> io::Result<()> {
        env.save_switch(self)
    }
}

/// Different after each start of the computer. Empty if it is not known.
fn boot() -> String {
    if cfg!(target_os = "linux") {
        return std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
            .unwrap_or_default()
            .trim()
            .into();
    }
    let name = if cfg!(target_os = "macos") {
        "kern.bootsessionuuid"
    } else {
        "kern.boot_id"
    };
    // Raw: FreeBSD does not show this one as text.
    Command::new("/sbin/sysctl")
        .args(["-b", name])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map(|o| o.stdout.iter().map(|b| format!("{b:02x}")).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_restart_of_the_computer() {
        let left = |autostart, stopped| Switch {
            autostart,
            stopped,
            boot: "one".into(),
        };
        // gosyncd alone was restarted: nothing changes
        for (a, s) in [(true, true), (false, false)] {
            assert_eq!(left(a, s).at("one".into()), left(a, s));
        }
        // the computer was
        assert!(!left(true, true).at("two".into()).stopped);
        assert!(left(false, false).at("two".into()).stopped);
        // not known: as after a restart
        assert!(left(false, false).at(String::new()).stopped);
        // and here it is known
        assert!(boot().len() >= 16, "{}", boot());
        assert_eq!(boot(), boot());
    }
}
