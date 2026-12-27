// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Whether gosyncd starts with the computer. On Linux, systemd does it for
//! each user; the package brings the service. On FreeBSD, the gosyncd that runs
//! as root does it, see `master`. Whether it then syncs or waits is up to the
//! `switch`.

use crate::master;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

const RC: &str = "/usr/local/etc/rc.d/gosyncd";
const NO_SERVICE: &str = "This GoSync has no service. After a restart of the \
    computer, run: gosync start";

/// The gosyncd that belongs to this program. A program that runs for long asks
/// at its start: after an update, the system does not know the name any more.
pub fn gosyncd() -> PathBuf {
    static AT: OnceLock<PathBuf> = OnceLock::new();
    AT.get_or_init(|| {
        std::env::current_exe()
            .unwrap_or_default()
            .with_file_name("gosyncd")
    })
    .clone()
}

/// What a program prints. None if it is missing or fails.
fn ask(program: &str, args: &[&str]) -> Option<String> {
    let o = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&o.stdout).trim().to_string();
    o.status.success().then_some(text)
}

/// systemd has a service for exactly this gosyncd, and not for another one.
fn systemd() -> bool {
    let show = ["--user", "show", "-pExecStart", "gosyncd.service"];
    let path = format!("path={} ;", gosyncd().display());
    cfg!(target_os = "linux")
        && ask("systemctl", &show).is_some_and(|t| t.contains(&path))
}

/// Has the system start it. False if that is not how it is done here.
pub fn start() -> bool {
    if master::call() {
        return true;
    }
    systemd()
        && ask("systemctl", &["--user", "start", "gosyncd.service"]).is_some()
}

/// It starts even if this user does not sign in after a restart.
fn lingers() -> bool {
    let me = user();
    ask("loginctl", &["show-user", &me, "-pLinger", "--value"])
        .is_some_and(|t| t == "yes")
}

fn user() -> String {
    ask("id", &["-un"]).unwrap_or_default()
}

/// Not everywhere may users do that themselves.
fn at_sign_in() -> String {
    format!(
        "GoSync starts when you sign in. To let it start with the computer \
            already, run:\n  sudo loginctl enable-linger {}",
        user()
    )
}

const ON: &str = "GoSync starts with this computer.";

/// What an administrator does on FreeBSD, once for all users.
const FOR_ROOT: &str = "GoSync does not start with this computer yet. An \
    administrator switches that on, once for all users:\n  sysrc \
    gosyncd_enable=YES\n  service gosyncd start";

const OFF: &str =
    "GoSync does not sync after a restart of this computer until you run: \
        gosync start\nTo change that: gosync autostart on";

/// Whether it starts with the computer. Else, what is missing for that.
fn placed() -> Result<(), String> {
    if systemd() {
        return if lingers() { Ok(()) } else { Err(at_sign_in()) };
    }
    if !Path::new(RC).exists() {
        return Err(NO_SERVICE.into());
    }
    if master::call() {
        Ok(())
    } else {
        Err(FOR_ROOT.into())
    }
}

/// Does what a user may do so that it starts with the computer.
pub fn arrange() {
    if systemd() && !lingers() {
        let _ = ask("loginctl", &["enable-linger", "--no-ask-password"]);
    }
}

/// The answer to `gosync autostart`.
pub fn now(on: bool) -> String {
    if !on {
        return OFF.into();
    }
    placed().err().unwrap_or(ON.into())
}

/// What to say after the choices are made. None if there is no service.
pub fn after_setup() -> Option<String> {
    match placed() {
        Ok(()) => Some(format!("{ON} To change that: gosync autostart off")),
        Err(e) if e == NO_SERVICE => None,
        Err(e) => Some(e),
    }
}
