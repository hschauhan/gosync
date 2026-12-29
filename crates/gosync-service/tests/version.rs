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
            assert_eq!(text, format!("{name} {}\n", gosync_service::VERSION));
        }
    }
    // no settings, no socket, no log
    assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
}

/// Whoever looks at the README, the changelog or the program must find the
/// same version. After a release, all three move on together.
#[test]
fn everything_names_the_same_version() {
    let version = env!("CARGO_PKG_VERSION");
    let readme = include_str!("../../../README.md").replace('\n', " ");
    let log = include_str!("../../../CHANGELOG.md");
    let mut heads = log.lines().filter_map(|l| l.strip_prefix("## "));
    let first = heads.next().expect("the changelog is empty");
    let (name, when) = first.split_once(" (").expect("a date");
    assert_eq!(name, version, "the first entry of the changelog");

    let coming = when == "not released yet)";
    let newest = if coming {
        let last = heads.next().expect("a released version");
        assert!(!last.contains("not released"), "{last}");
        last.split_once(" (").expect("a date").0
    } else {
        version
    };
    let newest = format!("The newest release is **{newest}**.");
    assert!(readme.contains(&newest), "the README lacks: {newest}");
    let next = format!("`master` is the coming **{version}**");
    assert_eq!(readme.contains(&next), coming, "in the README: {next}");
    assert_eq!(readme.contains("`master` is the coming"), coming);

    assert!(gosync_service::VERSION.starts_with(version));
    assert_eq!(gosync_service::VERSION.contains("not released"), coming);
}

/// Every program can say which commit it was built from.
#[test]
fn the_version_names_the_commit() {
    let git = |args: &[&str]| {
        let out = Command::new("git").args(args).output().ok()?;
        let text = String::from_utf8(out.stdout).ok()?;
        out.status.success().then(|| text.trim().to_string())
    };
    let packed = include_str!("../../../COMMIT").trim();
    let id = if git(&["ls-files", "--error-unmatch", "build.rs"]).is_some() {
        // Not filled in here, only in a packed copy.
        assert_eq!(packed, "$Format:%H$");
        git(&["rev-parse", "HEAD"]).unwrap()
    } else {
        packed.to_string()
    };
    if id.starts_with('$') {
        return; // copied without git
    }
    let version = gosync_service::VERSION;
    assert!(version.ends_with(&format!(" ({})", &id[..8])), "{version}");
}
