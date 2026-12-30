// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! On which day each file was last opened. Many systems do not note that, and
//! to write it into the file would make the engine read all of it again.
//!
//! The list is a text file: the day of its beginning, then a line for each
//! file, with its number on the disk and the day. That number stays when a file
//! is moved. A later line counts more. Whatever is lost or damaged only means
//! that a file is freed at another time, so the disk is not waited for.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// More than this is no list of ours.
const LONGEST: u64 = 256 << 20;

/// Days since 1970.
pub type Day = u32;

pub fn day(t: SystemTime) -> Day {
    let s = t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    (s / 86_400).try_into().unwrap_or(Day::MAX)
}

pub struct Opened {
    at: PathBuf,
    /// Nothing is known about the time before.
    since: Day,
    days: HashMap<u64, Day>,
    /// None: it cannot be written.
    to: Option<File>,
}

impl Opened {
    /// Reads the list, or begins one today.
    pub fn new(at: PathBuf, today: Day) -> Opened {
        let mut text = String::new();
        if let Ok(f) = File::open(&at) {
            // Without the damaged part, if there is one.
            let _ = f.take(LONGEST).read_to_string(&mut text);
        }
        let mut lines = text.lines();
        let since = lines.next().and_then(|l| l.strip_prefix("since "));
        let since = since.and_then(|d| d.parse().ok());
        // A clock that was wrong once must not count for ever.
        let known = since.filter(|d| *d <= today);
        let mut days = HashMap::new();
        if known.is_some() {
            for l in lines {
                let Some((i, d)) = l.split_once(' ') else {
                    continue;
                };
                if let (Ok(i), Ok(d)) = (i.parse(), d.parse::<Day>()) {
                    days.insert(i, d.min(today));
                }
            }
        }
        let mut new = Opened {
            at,
            since: known.unwrap_or(today),
            days,
            to: None,
        };
        // Each file once, in a new list.
        new.to = new.write().ok();
        new
    }

    fn write(&self) -> io::Result<File> {
        let new = self.at.with_extension("new");
        let mut text = format!("since {}\n", self.since);
        for (i, d) in &self.days {
            text += &format!("{i} {d}\n")
        }
        fs::write(&new, text)?;
        fs::rename(&new, &self.at)?;
        File::options().append(true).open(&self.at)
    }

    /// The file with this number is being used.
    pub fn note(&mut self, number: u64, today: Day) {
        if self.days.insert(number, today) == Some(today) {
            return;
        }
        if let Some(f) = &mut self.to {
            if f.write_all(format!("{number} {today}\n").as_bytes())
                .is_err()
            {
                self.to = None
            }
        }
    }

    /// The last day on which it was used, as far as anybody knows.
    pub fn last(&self, number: u64) -> Day {
        self.days
            .get(&number)
            .map_or(self.since, |d| *d.max(&self.since))
    }

    /// Before the count begins once more.
    pub fn forget(root: &Path) {
        let at = root.join(gosync_core::local::OWN_DIR).join("opened");
        let _ = fs::remove_file(at);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembers_and_survives_damage() {
        let dir = tempfile::tempdir().unwrap();
        let at = || dir.path().join("opened");
        let mut o = Opened::new(at(), 100);
        assert_eq!(o.last(7), 100);
        o.note(7, 150);
        o.note(8, 120);
        o.note(7, 160);
        drop(o);
        let o = Opened::new(at(), 170);
        assert_eq!((o.last(7), o.last(8), o.last(9)), (160, 120, 100));
        // Each file has one line now.
        assert_eq!(fs::read_to_string(at()).unwrap().lines().count(), 3);

        fs::write(at(), "since 100\n7 160\n8\nx y\n9 999\n5 1").unwrap();
        let o = Opened::new(at(), 170);
        assert_eq!((o.last(7), o.last(8)), (160, 100));
        // From a clock that was wrong.
        assert_eq!((o.last(9), o.last(5)), (170, 100));
        for bad in ["", "nothing", "since 999\n7 10", "since -1"] {
            fs::write(at(), bad).unwrap();
            assert_eq!(Opened::new(at(), 170).last(7), 170, "{bad}")
        }
        // No list at all: everything counts from today.
        let o = Opened::new(dir.path().join("no/such"), 170);
        assert_eq!(o.last(7), 170);
    }
}
