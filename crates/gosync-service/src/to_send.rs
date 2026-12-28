// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The question before the change from "Download only" to "Both ways". The
//! worker asks it, so no front end can send anything without an answer.

use crate::words::{count, size};
use gosync_core::unsent::{number, Sends, Unsent};
use serde::{Deserialize, Serialize};

/// More paths than this are not shown one by one.
const SHOWN: usize = 500;

/// One line of the summary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Line {
    /// None: says more about the line above it.
    pub what: Option<Sends>,
    pub text: String,
    pub note: String,
}

/// What would go to Drive, in words.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToSend {
    /// The answer has to name this list. For another one it does not count.
    pub seen: u64,
    /// Counts the questions. One that is asked again is a new one, also with
    /// the same list.
    pub asked: usize,
    pub lines: Vec<Line>,
    /// What happens, and to which path. The most important ones first.
    pub paths: Vec<(String, String)>,
    /// How many more there are than those in `paths`.
    pub more: usize,
    /// The user has said yes to another list than this one.
    pub changed: bool,
    /// Why there is no list. Nothing is sent without one.
    pub trouble: String,
}

/// What stands before a path.
fn label(u: &Unsent) -> &'static str {
    match u.what {
        Sends::Deleted => "deleted here",
        Sends::Changed if u.replaces => "replaces a newer version",
        Sends::New if u.conflict => "from a conflict",
        Sends::Changed => "changed",
        Sends::New => "new",
        Sends::Moved => "moved",
        Sends::Folder => "new folder",
    }
}

impl ToSend {
    pub fn new(list: &[Unsent], changed: bool) -> ToSend {
        let of = |what| list.iter().filter(move |u| u.what == what);
        let mut lines = vec![];
        let mut line = |what, n: usize, one, many, note: String| {
            if n > 0 {
                let text = count(n, one, many);
                lines.push(Line { what, text, note })
            }
        };
        let bytes = |what| size(of(what).map(|u| u.size).sum());
        let n = |what| of(what).count();
        use Sends::*;
        line(Some(New), n(New), "new file", "new files", bytes(New));
        line(
            None,
            of(New).filter(|u| u.conflict).count(),
            "of them is your version from a conflict",
            "of them are your versions from a conflict",
            String::new(),
        );
        line(
            Some(Changed),
            n(Changed),
            "changed file",
            "changed files",
            bytes(Changed),
        );
        line(
            None,
            of(Changed).filter(|u| u.replaces).count(),
            "replaces a newer version on Drive",
            "replace newer versions on Drive",
            String::new(),
        );
        let none = String::new;
        line(
            Some(Moved),
            n(Moved),
            "moved or renamed",
            "moved or renamed",
            none(),
        );
        line(
            Some(Folder),
            n(Folder),
            "empty folder",
            "empty folders",
            none(),
        );
        line(
            Some(Deleted),
            n(Deleted),
            "deleted here",
            "deleted here",
            "go to Drive's trash".into(),
        );
        ToSend {
            seen: number(list),
            asked: 0,
            lines,
            paths: list
                .iter()
                .take(SHOWN)
                .map(|u| {
                    let path = match &u.from {
                        Some(from) => format!("{from} \u{2192} {}", u.path),
                        None => u.path.clone(),
                    };
                    (label(u).into(), path)
                })
                .collect(),
            more: list.len().saturating_sub(SHOWN),
            changed,
            trouble: none(),
        }
    }

    /// There is no list, for this reason.
    pub fn failed(why: String) -> ToSend {
        ToSend {
            trouble: why,
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_only_what_there_is() {
        let one = |what, path: &str, size, special| Unsent {
            what,
            path: path.into(),
            from: (what == Sends::Moved).then(|| "old".into()),
            size,
            md5: String::new(),
            replaces: special && what == Sends::Changed,
            conflict: special && what == Sends::New,
        };
        let words = |list: &[Unsent]| {
            let q = ToSend::new(list, false);
            q.lines.iter().map(|l| l.text.clone()).collect::<Vec<_>>()
        };
        assert!(words(&[]).is_empty());
        assert_eq!(
            words(&[one(Sends::New, "a", 5, false)]),
            ["1 new file"],
            "nothing about conflicts or deletions"
        );
        let all = [
            one(Sends::Deleted, "d", 1, false),
            one(Sends::Changed, "c", 2_000_000, true),
            one(Sends::New, "n", 1, true),
            one(Sends::Moved, "m", 1, false),
        ];
        assert_eq!(
            words(&all),
            [
                "1 new file",
                "1 of them is your version from a conflict",
                "1 changed file",
                "1 replaces a newer version on Drive",
                "1 moved or renamed",
                "1 deleted here",
            ]
        );
        let q = ToSend::new(&all, false);
        assert_eq!(q.paths[3].1, "old \u{2192} m");
        assert_ne!(q.seen, ToSend::new(&all[1..], false).seen);
        let many: Vec<_> = (0..SHOWN + 7)
            .map(|i| one(Sends::New, &i.to_string(), 1, false))
            .collect();
        let q = ToSend::new(&many, false);
        assert_eq!((q.paths.len(), q.more), (SHOWN, 7));
    }
}
