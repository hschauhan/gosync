// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The programs tell their version, and start nothing for it.

#![cfg(unix)]

use std::process::Command;

#[test]
fn both_programs_tell_their_version() {
    let home = tempfile::tempdir().unwrap();
    for (name, program) in [
        ("gosync", env!("CARGO_BIN_EXE_gosync")),
        ("gosyncd", env!("CARGO_BIN_EXE_gosyncd")),
    ] {
        for option in ["--version", "-V"] {
            let out = Command::new(program)
                .arg(option)
                .env("HOME", home.path())
                .env_remove("XDG_CONFIG_HOME")
                .env_remove("XDG_DATA_HOME")
                .output()
                .unwrap();
            let text = String::from_utf8(out.stdout).unwrap();
            assert!(out.status.success(), "{name} {option}");
            assert_eq!(text, format!("{name} {}\n", env!("CARGO_PKG_VERSION")));
        }
    }
    // no settings, no socket, no log
    assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
}
