// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Uploads that did not get to their end. Google keeps what has arrived for a
//! week, under an address that it made for this upload. The address is noted
//! here, so that the upload can go on after a stop, a crash or a restart.
//!
//! Whoever knows the address can send the rest of that one file, so only the
//! user can read the list. If it is missing or damaged, uploads start again.

use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// A day less than Google keeps them, in seconds.
const LIFE: u64 = 6 * 24 * 3600;

#[derive(Clone, Serialize, Deserialize)]
struct One {
    /// What is sent, and where to: see `Google::upload`.
    what: String,
    /// The address for the rest of it.
    to: String,
    since: u64,
}

/// The list, on disk if it has a place there.
#[derive(Default)]
pub struct Unfinished {
    at: Option<PathBuf>,
    all: Mutex<Vec<One>>,
}

fn now() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |d| d.as_secs())
}

/// Beside the old list, and then in its place.
fn write(at: &Path, all: &[One]) -> io::Result<()> {
    let tmp = at.with_extension("new");
    let _ = fs::remove_file(&tmp);
    let mut o = OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let mut f = o.open(&tmp)?;
    f.write_all(&serde_json::to_vec(all)?)?;
    f.sync_all()?;
    fs::rename(tmp, at)
}

impl Unfinished {
    pub fn load(at: &Path) -> Unfinished {
        let all = fs::read(at).ok();
        let all = all.and_then(|b| serde_json::from_slice(&b).ok());
        Unfinished {
            at: Some(at.into()),
            all: Mutex::new(all.unwrap_or_default()),
        }
    }

    pub fn find(&self, what: &str) -> Option<String> {
        let all = self.all.lock().unwrap();
        let found = all.iter().find(|o| o.what == what)?;
        let age = now().checked_sub(found.since)?;
        (age < LIFE).then(|| found.to.clone())
    }

    pub fn note(&self, what: &str, to: &str) {
        self.change(what, Some(to))
    }

    pub fn forget(&self, what: &str) {
        self.change(what, None)
    }

    fn change(&self, what: &str, to: Option<&str>) {
        let mut all = self.all.lock().unwrap();
        let (before, now) = (all.len(), now());
        all.retain(|o| o.what != what && now.abs_diff(o.since) < LIFE);
        if to.is_none() && all.len() == before {
            return;
        }
        all.extend(to.map(|to| One {
            what: what.into(),
            to: to.into(),
            since: now,
        }));
        if let Some(at) = &self.at {
            // Without it, the upload only starts again some day.
            let _ = write(at, &all);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembers_for_some_days() {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path().join("list");
        let u = Unfinished::load(&at);
        assert_eq!(u.find("a"), None);
        u.note("a", "x");
        u.note("b", "y");
        u.note("a", "z");
        let u = Unfinished::load(&at);
        assert_eq!(u.find("a").as_deref(), Some("z"));
        u.forget("a");
        assert_eq!(u.find("a"), None);
        assert_eq!(Unfinished::load(&at).find("b").as_deref(), Some("y"));
        #[cfg(unix)]
        {
            let m = std::fs::metadata(&at).unwrap().permissions();
            let mode = std::os::unix::fs::PermissionsExt::mode(&m);
            assert_eq!(mode & 0o777, 0o600);
        }
        for since in [now() - LIFE, now() + 1000] {
            let old = One {
                what: "c".into(),
                to: "z".into(),
                since,
            };
            write(&at, &[old]).unwrap();
            assert_eq!(Unfinished::load(&at).find("c"), None);
        }
        std::fs::write(&at, "damaged").unwrap();
        assert_eq!(Unfinished::load(&at).find("b"), None);
    }
}
