// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Whether gosyncd starts with the computer. On Linux, systemd does it for
//! each user; the package brings the service. On FreeBSD, the gosyncd that runs
//! as root does it, see `master`.

use crate::master;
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

/// Has the system start it. False if that is not how it is done here.
pub fn start(env: &Env) -> bool {
    if !cfg!(any(test, feature = "pretend")) && master::call() {
        return true;
    }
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

/// What an administrator does on FreeBSD, once for all users.
const FOR_ROOT: &str = "GoSync does not start with this computer yet. An \
    administrator switches that on, once for all users:\n  sysrc \
    gosyncd_enable=YES\n  service gosyncd start";

const OFF: &str =
    "GoSync does not start with this computer. Change it with: gosync \
        autostart on";

/// The answer to `gosync autostart`.
pub fn now(env: &Env) -> String {
    if systemd() {
        return if off(env).exists() {
            OFF.into()
        } else if lingers() {
            ON.into()
        } else {
            "GoSync starts when you sign in. To let it start with the computer \
                already: gosync autostart on"
                .into()
        };
    }
    if Path::new(RC).exists() {
        return if off(env).exists() {
            OFF
        } else if master::call() {
            ON
        } else {
            FOR_ROOT
        }
        .into();
    }
    NO_SERVICE.into()
}

/// `gosync autostart on` and `off`. What is running now goes on.
pub fn set(env: &Env, on: bool) -> Result<String, String> {
    let systemd = systemd();
    if !systemd && !Path::new(RC).exists() {
        return Err(NO_SERVICE.into());
    }
    let file = off(env);
    let failed = |e| format!("{}: {e}", file.display());
    if !on {
        std::fs::create_dir_all(&env.config)
            .and_then(|_| std::fs::write(&file, ""))
            .map_err(failed)?;
        return Ok("GoSync no longer starts with this computer.".into());
    }
    match std::fs::remove_file(&file) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(failed(e))
        }
        _ => {}
    }
    Ok(if systemd {
        linger().err().unwrap_or(ON.into())
    } else {
        now(env)
    })
}

/// After the first setup: it starts with the computer from now on. None if
/// there is nothing to say.
pub fn after_setup(env: &Env) -> Option<String> {
    if off(env).exists() {
        return None;
    }
    let text = if systemd() {
        linger().err().unwrap_or(ON.into())
    } else if Path::new(RC).exists() {
        now(env)
    } else {
        return None;
    };
    Some(if text == ON {
        format!("\n{ON} To change that: gosync autostart off")
    } else {
        format!("\n{text}")
    })
}

/// Whether gosyncd has something to do for this user when the computer starts.
pub fn wanted(env: &Env) -> bool {
    !off(env).exists() && env.load_account().is_some()
}
