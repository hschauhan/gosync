// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Finds out what this version calls itself: "1.0.0-alpha.4 (1a2b3c4d)", or
//! before its release "1.0.0-alpha.4, not released (1a2b3c4d)". The changelog
//! knows whether it is released, and git knows the commit.

use std::process::Command;

const CHANGELOG: &str = "../../CHANGELOG.md";

/// Git writes the commit into it when it packs the source, see .gitattributes.
/// So a package that is built from an archive knows it, too.
const PACKED: &str = "../../COMMIT";

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    let text = text.trim();
    (out.status.success() && !text.is_empty()).then(|| text.to_string())
}

/// The first 8 characters of the commit. None in a copy without its history.
fn commit() -> Option<String> {
    // It changes with each commit and each change of the branch.
    if let Some(log) = git(&["rev-parse", "--git-path", "logs/HEAD"]) {
        if std::path::Path::new(&log).exists() {
            println!("cargo::rerun-if-changed={log}");
        }
    }
    println!("cargo::rerun-if-changed={PACKED}");
    let packed = std::fs::read_to_string(PACKED).unwrap_or_default();
    // The code may also lie inside somebody else's repository.
    let id = if git(&["ls-files", "--error-unmatch", "build.rs"]).is_some() {
        git(&["rev-parse", "HEAD"])?
    } else {
        packed.trim().to_string()
    };
    let good = id.len() >= 8 && id.bytes().all(|b| b.is_ascii_hexdigit());
    good.then(|| id[..8].to_string())
}

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed={CHANGELOG}");
    let mut name = std::env::var("CARGO_PKG_VERSION").unwrap();
    let log = std::fs::read_to_string(CHANGELOG).unwrap_or_default();
    if log.contains(&format!("\n## {name} (not released yet)\n")) {
        name += ", not released"
    }
    if let Some(c) = commit() {
        name += &format!(" ({c})")
    }
    println!("cargo::rustc-env=GOSYNC_VERSION={name}");
}
