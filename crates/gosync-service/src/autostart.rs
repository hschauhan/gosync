// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Whether gosyncd starts with the computer. On Linux, systemd does it for
//! each user; the package brings the service. On FreeBSD, root switches it on.

use crate::settings::Env;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const RC: &str = "/usr/local/etc/rc.d/gosyncd";
const NO_SERVICE: &str =
    "This GoSync has no service. Start it after each restart with: gosync start";

/// The gosyncd that belongs to this program.
pub fn gosyncd() -> PathBuf {
    std::env::current_exe()
        .unwrap_or_default()
        .with_file_name("gosyncd")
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

/// The service does not start while this file exists.
fn off(env: &Env) -> PathBuf {
    env.config.join("no-autostart")
}

/// Has systemd start it. False if that is not how it is done here.
pub fn start(env: &Env) -> bool {
    !off(env).exists()
        && systemd()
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

/// Has it start before anybody signs in. Else, what is missing for that.
fn linger() -> Result<(), String> {
    if lingers() {
        return Ok(());
    }
    let _ = ask("loginctl", &["enable-linger", "--no-ask-password"]);
    if lingers() {
        return Ok(());
    }
    Err(format!(
        "GoSync starts when you sign in. To let it start with the computer \
            already, run:\n  sudo loginctl enable-linger {}",
        user()
    ))
}

const ON: &str = "GoSync starts with this computer.";

/// What root has to do on FreeBSD.
fn for_root(on: bool) -> String {
    if on {
        format!(
            "To let GoSync start with this computer, run as root:\n  sysrc \
                gosyncd_enable=YES gosyncd_user={}",
            user()
        )
    } else {
        "So that GoSync no longer starts with this computer, run as root:\n  \
            sysrc gosyncd_enable=NO"
            .into()
    }
}

/// The user on FreeBSD for whom it is switched on.
fn rc_user() -> Option<String> {
    let of = |name| ask("sysrc", &["-n", name]);
    of("gosyncd_enable")
        .filter(|t| t.eq_ignore_ascii_case("yes"))
        .and_then(|_| of("gosyncd_user"))
}

/// The answer to `gosync autostart`.
pub fn now(env: &Env) -> String {
    if systemd() {
        return if off(env).exists() {
            "GoSync does not start with this computer. Change it with: gosync \
                autostart on"
                .into()
        } else if lingers() {
            ON.into()
        } else {
            "GoSync starts when you sign in. To let it start with the computer \
                already: gosync autostart on"
                .into()
        };
    }
    if Path::new(RC).exists() {
        return if rc_user() == Some(user()) {
            ON.into()
        } else {
            for_root(true)
        };
    }
    NO_SERVICE.into()
}

/// `gosync autostart on` and `off`. What is running now goes on.
pub fn set(env: &Env, on: bool) -> Result<String, String> {
    if systemd() {
        let file = off(env);
        if on {
            match std::fs::remove_file(&file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    return Err(format!("{}: {e}", file.display()))
                }
                _ => {}
            }
            return Ok(linger().err().unwrap_or(ON.into()));
        }
        std::fs::create_dir_all(&env.config)
            .and_then(|_| std::fs::write(&file, ""))
            .map_err(|e| format!("{}: {e}", file.display()))?;
        return Ok("GoSync no longer starts with this computer.".into());
    }
    if Path::new(RC).exists() {
        return Ok(for_root(on));
    }
    Err(NO_SERVICE.into())
}

/// After the first setup: it starts with the computer from now on. None if
/// there is nothing to say.
pub fn after_setup(env: &Env) -> Option<String> {
    if off(env).exists() {
        None
    } else if systemd() {
        Some(
            linger().err().unwrap_or(format!(
                "\n{ON} To change that: gosync autostart off"
            )),
        )
    } else if Path::new(RC).exists() && rc_user() != Some(user()) {
        Some(format!("\n{}", for_root(true)))
    } else {
        None
    }
}
