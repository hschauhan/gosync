// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A synced folder and a pretend Drive for the tests.
#![allow(dead_code)]

#[allow(unused_imports)]
pub use gosync_core::pretend::{Drive, Fake};
use gosync_core::{Engine, Mode, Options};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// A small random generator (SplitMix64). The same seed gives the same run, so
/// every failure can be repeated.
pub struct Rng(pub u64);

impl Rng {
    /// The next number.
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A number from 0 to n - 1.
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }

    /// True once in n times on average.
    pub fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }

    /// Any one of them.
    pub fn pick<'a, T>(&mut self, v: &'a [T]) -> Option<&'a T> {
        if v.is_empty() {
            None
        } else {
            Some(&v[self.below(v.len())])
        }
    }
}

/// A folder and a Drive, both empty at the start.
pub struct World {
    pub drive: Fake,
    pub dir: tempfile::TempDir,
}

impl World {
    /// In a temporary folder, which is removed at the end.
    pub fn new() -> World {
        let w = World {
            drive: Fake::default(),
            dir: tempfile::tempdir().unwrap(),
        };
        // All tests run a second time from onedrive.rs.
        w.drive.d().like_onedrive = module_path!().starts_with("onedrive");
        fs::create_dir(w.folder()).unwrap();
        w
    }

    /// The synced folder.
    pub fn folder(&self) -> PathBuf {
        self.dir.path().join("sync")
    }

    /// A path in the synced folder.
    pub fn at(&self, p: &str) -> PathBuf {
        self.folder().join(p)
    }

    /// A new engine on the same record, like a restart of GoSync.
    pub fn engine(&self) -> Engine<Fake> {
        let o = Options {
            mode: Mode::TwoWay,
            ..Default::default()
        };
        Engine::new(
            self.drive.clone(),
            &self.dir.path().join("record.db"),
            &self.folder(),
            o,
        )
        .unwrap()
    }

    /// The Drive ID of the item at a path.
    pub fn id(&self, path: &str) -> String {
        self.drive.d().id(path)
    }

    /// Writes a file, with the folders it needs.
    pub fn write(&self, p: &str, data: &str) {
        fs::create_dir_all(self.at(p).parent().unwrap()).unwrap();
        fs::write(self.at(p), data).unwrap();
    }

    /// The content of a file.
    pub fn read(&self, p: &str) -> String {
        fs::read_to_string(self.at(p)).unwrap()
    }

    /// What is in the synced folder.
    pub fn tree(&self) -> BTreeMap<String, Option<String>> {
        tree(&self.folder())
    }

    /// The same, without the content.
    pub fn paths(&self) -> Vec<String> {
        self.tree().into_keys().collect()
    }
}

/// All paths with their content, or None for folders. For a file that is only on
/// Drive, the content is the text of its mark.
pub fn tree(root: &Path) -> BTreeMap<String, Option<String>> {
    fn walk(dir: &Path, rel: &str, out: &mut BTreeMap<String, Option<String>>) {
        for e in fs::read_dir(dir).unwrap() {
            let e = e.unwrap();
            let name = e.file_name().into_string().unwrap();
            if rel.is_empty() && name == ".gosync" {
                continue;
            }
            let p = gosync_core::local::join(rel, &name);
            if e.file_type().unwrap().is_dir() {
                out.insert(p.clone(), None);
                walk(&e.path(), &p, out);
            } else if e.file_type().unwrap().is_file() {
                out.insert(p, Some(fs::read_to_string(e.path()).unwrap()));
            } else if let Some(m) = gosync_core::local::Mark::read(&e.path()) {
                out.insert(p, Some(m.text()));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, "", &mut out);
    out
}
