// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Finds out what this version calls itself: "1.0.0-alpha.3", or before its
//! release "1.0.0-alpha.3, not released, 1a2b3c4". The changelog knows whether
//! it is released, and git knows the commit.

use std::process::Command;

const CHANGELOG: &str = "../../CHANGELOG.md";

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    let text = text.trim();
    (out.status.success() && !text.is_empty()).then(|| text.to_string())
}

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed={CHANGELOG}");
    let mut name = std::env::var("CARGO_PKG_VERSION").unwrap();
    let log = std::fs::read_to_string(CHANGELOG).unwrap_or_default();
    if log.contains(&format!("\n## {name} (not released yet)\n")) {
        name += ", not released";
        // It changes with each commit and each change of the branch.
        if let Some(log) = git(&["rev-parse", "--git-path", "logs/HEAD"]) {
            if std::path::Path::new(&log).exists() {
                println!("cargo::rerun-if-changed={log}");
            }
        }
        // Without git, or in a copy without its history, there is no commit.
        // The code may also lie inside somebody else's repository.
        if git(&["ls-files", "--error-unmatch", "build.rs"]).is_some() {
            if let Some(commit) = git(&["rev-parse", "--short=7", "HEAD"]) {
                name += &format!(", {commit}");
            }
        }
    }
    println!("cargo::rustc-env=GOSYNC_VERSION={name}");
}
