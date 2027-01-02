// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Numbers, times and the state of GoSync in words, the same in every front end.

use crate::transfer;
use crate::worker::{Phase, View};

/// How long ago something was, in words.
pub fn ago(secs: u64) -> String {
    match secs {
        0..=9 => "just now".into(),
        s @ 10..=59 => format!("{s} seconds ago"),
        s @ 60..=119 => format!("{} minute ago", s / 60),
        s @ 120..=3599 => format!("{} minutes ago", s / 60),
        s @ 3600..=7199 => format!("{} hour ago", s / 3600),
        s @ 7200..=172_799 => format!("{} hours ago", s / 3600),
        s => format!("{} days ago", s / 86_400),
    }
}

/// A size in the units that Google uses: 1 MB is a million bytes.
pub fn size(b: u64) -> String {
    match b {
        0..=999_999 => format!("{:.0} KB", b as f64 / 1e3),
        1_000_000..=999_999_999 => format!("{:.1} MB", b as f64 / 1e6),
        1_000_000_000..=999_999_999_999 => format!("{:.1} GB", b as f64 / 1e9),
        _ => format!("{:.1} TB", b as f64 / 1e12),
    }
}

/// "1 file", "2 files"
pub fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// After how many months without use files are freed.
pub fn months(n: u32) -> String {
    match n {
        0 => "Never".into(),
        12 => "1 year".into(),
        n => count(n as usize, "month", "months"),
    }
}

/// What to say before the first step of a pass. A quick answer from Google is
/// not worth a new headline.
pub fn looking(l: gosync_core::Look) -> (String, String) {
    match l.asking.map(|t| t.elapsed().as_secs()) {
        Some(0..=2) => (
            "Looking for changes".into(),
            "Asking Google what is new".into(),
        ),
        Some(s @ 3..=19) => (
            "Waiting for Google".into(),
            format!("Asked for the list of your files {s} seconds ago"),
        ),
        Some(s) => {
            let time = if s < 120 {
                format!("{s} seconds")
            } else {
                format!("{} minutes", s / 60)
            };
            (
                "Waiting for Google".into(),
                format!("No complete answer for {time}. GoSync keeps trying"),
            )
        }
        None if l.bytes == 0 => (
            "Looking for changes".into(),
            "Comparing this computer with Drive".into(),
        ),
        None => (
            "Checking files on this computer".into(),
            format!(
                "{} read, {}",
                count(l.files, "file", "files"),
                size(l.bytes)
            ),
        ),
    }
}

/// Headline and explanation for the state we are in.
pub fn headline(v: &View) -> (String, String) {
    let last = v.synced_at.map_or("Not synced yet".into(), |t| {
        format!("Last synced {}", ago(t.elapsed().as_secs()))
    });
    // Beside the pass, which has little to say meanwhile.
    if let Some(f) = v.downloading() {
        let far = transfer::how_far(&f, &Default::default());
        return (transfer::downloading(&f), far);
    }
    match v.phase {
        Phase::Syncing => match &v.progress {
            Some(s) => (transfer::title(s), s.rows[0].path.clone()),
            None => looking(v.looking.get()),
        },
        Phase::Paused => (
            "Stopped".into(),
            "Nothing is synced until you start it".into(),
        ),
        Phase::Offline if !v.error.is_empty() => {
            ("Taking a break".into(), v.error.clone())
        }
        Phase::Offline => (
            "No connection".into(),
            "GoSync tries again every 30 seconds".into(),
        ),
        Phase::Stuck => ("Sync has stopped".into(), v.error.clone()),
        Phase::SignedOut => (
            "Please sign in again".into(),
            "Google no longer accepts the old sign-in".into(),
        ),
        Phase::Setup => ("Almost ready".into(), "Choose what to sync".into()),
        Phase::Idle if !v.held.is_empty() => {
            ("Waiting for your decision".into(), last)
        }
        Phase::Idle if v.synced_at.is_none() => ("Getting ready".into(), last),
        Phase::Idle if !v.issues.is_empty() => (
            format!(
                "Synced, except {}",
                count(v.issues.len(), "item", "items")
            ),
            last,
        ),
        Phase::Idle if v.not_sent > 0 => (
            "Up to date with Drive".into(),
            format!(
                "{} here not sent (download only)",
                count(v.not_sent, "change", "changes")
            ),
        ),
        Phase::Idle => (
            "Everything is up to date".into(),
            format!("{last}, {}", count(v.files, "file", "files")),
        ),
    }
}

/// The same in the window and in the menus of file managers.
pub const OFFLINE: &str = "Always available offline";
pub const FREE: &str = "Free up space";
pub const DELETE: &str = "Delete from Google Drive…";
