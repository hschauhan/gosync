// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What file managers draw on the icons: which files are only on Drive, and
//! which are always here. They hear only about folders that somebody has looked
//! into, so a large Drive costs nothing.

use crate::worker::Handle;
use gosync_folder::tree::Near;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Only on Drive.
const CLOUD: &str = "cloud";
/// Here, and it stays here.
const KEEP: &str = "keep";
const NONE: &str = "";

/// For each folder that is open. What is in it and has more files than that
/// has no emblem.
const MOST: usize = 200_000;

/// So many names go into one line.
const LINE: usize = 200;

type Files = BTreeMap<String, &'static str>;

/// Knows what was told already.
#[derive(Default)]
pub struct Emblems {
    told: HashMap<PathBuf, Files>,
    off: bool,
}

/// A folder gets the cloud only if nothing in it is here.
fn emblem(near: Near, kept: bool) -> &'static str {
    match (near.here, near.away) {
        (false, true) => CLOUD,
        (true, false) if kept => KEEP,
        _ => NONE,
    }
}

/// Whether this path or a folder above it is always here.
fn is_kept(kept: &HashSet<String>, path: &Path) -> bool {
    path.ancestors()
        .any(|p| p.to_str().is_some_and(|p| kept.contains(p)))
}

impl Emblems {
    /// What is new since the last time.
    pub fn news(&mut self, w: &Handle) -> Vec<Value> {
        let (folder, tree, kept, off) = {
            let v = w.view();
            let off = v.ready && !v.on_demand && !v.shown && !v.leaving;
            (v.folder.clone(), v.tree.get(), v.kept_paths.clone(), off)
        };
        if off {
            self.told.clear();
            let first = !std::mem::replace(&mut self.off, true);
            return first.then(|| json!({"off": folder})).into_iter().collect();
        }
        let Some(tree) = tree else {
            return vec![]; // it only starts, or ends
        };
        self.off = false;
        let mut out = vec![];
        let dirs = tree.listed();
        self.told.retain(|d, _| dirs.contains(d));
        for dir in dirs {
            // It may be gone by now.
            let Ok(all) = tree.near(&dir, &mut { MOST }) else {
                self.told.remove(&dir);
                continue;
            };
            let files: Files = all
                .into_iter()
                .filter_map(|(name, near)| {
                    let kept = is_kept(&kept, &dir.join(&name));
                    Some((name.into_string().ok()?, emblem(near, kept)))
                })
                .collect();
            let old = self.told.get(&dir);
            let new: Vec<_> = files
                .iter()
                .filter(|(n, e)| old.and_then(|o| o.get(*n)) != Some(e))
                .collect();
            for some in new.chunks(LINE) {
                let some: BTreeMap<_, _> = some.iter().copied().collect();
                out.push(json!({
                    "root": folder,
                    // Joined with nothing, it would end with a "/".
                    "dir": folder.join(&dir).components().as_path(),
                    "files": some,
                }))
            }
            self.told.insert(dir, files);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn which_emblem() {
        let near = |here, away| Near { here, away };
        assert_eq!(emblem(near(false, true), false), CLOUD);
        // Kept, but it is not here yet.
        assert_eq!(emblem(near(false, true), true), CLOUD);
        assert_eq!(emblem(near(true, false), true), KEEP);
        for (n, k) in [
            (near(true, false), false),
            (near(true, true), true),
            (near(true, true), false),
            (near(false, false), false),
            (near(false, false), true),
        ] {
            assert_eq!(emblem(n, k), NONE, "{n:?} {k}")
        }
    }

    #[test]
    fn what_is_kept() {
        let kept = HashSet::from(["Photos/2024".to_string()]);
        let is = |p: &str| is_kept(&kept, Path::new(p));
        assert!(is("Photos/2024") && is("Photos/2024/a/b.jpg"));
        assert!(!is("Photos") && !is("Photos/20245") && !is("a.txt"));
        let all = HashSet::from([String::new()]);
        assert!(is_kept(&all, Path::new("a.txt")));
    }
}
