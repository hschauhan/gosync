// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What stays here with "Download only", and would go to Drive with "Both
//! ways".
//!
//! The plan is made in stages: a file in a new folder comes up only once that
//! folder is on Drive. So the real plan is carried out here on paper, stage by
//! stage, until nothing is left. The user sees all of it before anything is
//! sent, and it cannot differ from what a pass does.

use crate::local::{join, name, parent, Local, LocalEntry};
use crate::plan::{plan, Action, NameRules, OneSide, Picks, RemoteView, Rules};
use crate::remote::{Kind, RemoteFile};
use crate::store::{Base, BaseEntry};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{Hash, Hasher};

/// What would happen on Drive.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Sends {
    /// To Drive's trash.
    Deleted,
    /// A new version of a file.
    Changed,
    New,
    /// Moved or renamed, a folder with all that is in it.
    Moved,
    /// A new folder with nothing in it. Others are seen by their files.
    Folder,
}

/// One change that was made here and is not on Drive.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Unsent {
    pub what: Sends,
    pub path: String,
    /// Where it was before it was moved.
    pub from: Option<String>,
    pub size: u64,
    pub md5: String,
    /// Drive has a version that this computer never had.
    pub replaces: bool,
    /// The user's own version, kept after both sides had changed. It may get
    /// its new name only when it is sent.
    pub conflict: bool,
}

impl Unsent {
    /// The order for people: first what needs a careful look.
    fn rank(&self) -> u8 {
        match self.what {
            Sends::Deleted => 0,
            Sends::Changed if self.replaces => 1,
            Sends::New if self.conflict => 2,
            Sends::Changed => 3,
            Sends::New => 4,
            Sends::Moved => 5,
            Sends::Folder => 6,
        }
    }
}

/// Stands for exactly this list. Another one, also with the same names but
/// other content, has another number.
pub fn number(list: &[Unsent]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    list.hash(&mut h);
    h.finish()
}

/// More stages than any plan needs.
const STAGES: usize = 1000;

/// Both sides and the record, on paper.
pub(crate) struct Paper<'a> {
    pub base: Base,
    pub mirror: HashMap<String, RemoteFile>,
    pub local: Local,
    pub root: &'a str,
    pub names: NameRules,
    pub picks: &'a Picks,
    pub rules: Rules,
    pub keep: Option<&'a HashSet<String>>,
    /// What gets a new name, and the one it has now.
    pub renamed: HashMap<String, String>,
}

impl Paper<'_> {
    /// Carries out the plan, and notes what it does on Drive. None: it does
    /// not come to an end, so there is no list that can be trusted.
    pub fn list(mut self) -> Option<Vec<Unsent>> {
        let mut out: Vec<Unsent> = vec![];
        for _ in 0..STAGES {
            let view = RemoteView::build(
                &self.mirror,
                self.root,
                &self.base,
                self.names,
                self.picks,
            );
            let plan = plan(
                &self.base,
                &self.mirror,
                &view,
                &self.local,
                self.root,
                &self.rules,
                self.keep,
            );
            // As in a pass: only the first stage with something to do.
            let stage = plan
                .phases
                .into_iter()
                .find(|p| !p.is_empty())
                .or_else(|| Some(vec![plan.untangle?]));
            let Some(stage) = stage else {
                return Some(sorted(out));
            };
            for a in stage {
                out.extend(self.carry_out(a.chosen(&self.rules)))
            }
        }
        None
    }

    /// Notes that both sides are the same now.
    fn agree(&mut self, id: &str, path: &str, is_dir: bool) {
        self.forget(id);
        let file = &self.mirror[id];
        let e = BaseEntry {
            id: id.into(),
            path: path.into(),
            is_dir,
            md5: file.md5.clone().unwrap_or_default(),
            strong: String::new(),
            size: file.size,
            mtime_ns: 0,
            checked_ns: 0,
        };
        self.base.path_of.insert(id.into(), path.into());
        self.base.by_path.insert(path.into(), e);
    }

    /// Drops the record of an item.
    fn forget(&mut self, id: &str) {
        if let Some(path) = self.base.path_of.remove(id) {
            self.base.by_path.remove(&path);
        }
    }

    /// The record follows an item, with everything below it.
    fn rebase(&mut self, from: &str, to: &str) {
        rename(&mut self.base.by_path, from, to);
        for (path, b) in &mut self.base.by_path {
            if b.path != *path {
                b.path = path.clone();
                self.base.path_of.insert(b.id.clone(), path.clone());
            }
        }
    }

    /// An item that is new on Drive, or a new version of one.
    fn send(&mut self, id: &str, path: &str, kind: Kind) -> Option<()> {
        let home = match parent(path) {
            "" => self.root.to_string(),
            dir => self.base.by_path.get(dir)?.id.clone(),
        };
        let e = self.local.entries.get(path)?;
        let f = RemoteFile {
            id: id.into(),
            name: name(path).into(),
            parent: Some(home),
            kind,
            md5: (kind == Kind::File).then(|| e.md5.clone()),
            size: e.size,
            modified_ms: e.mtime_ns / 1_000_000,
            trashed: false,
        };
        self.mirror.insert(id.into(), f);
        self.agree(id, path, kind == Kind::Folder);
        // Whatever was sent is here too.
        self.local.entries.get_mut(path)?.away = None;
        Some(())
    }

    /// Something from Drive arrives here.
    fn arrive(&mut self, id: &str, path: &str, away: bool) {
        let f = &self.mirror[id];
        let is_dir = f.kind == Kind::Folder;
        let e = LocalEntry {
            is_dir,
            md5: f.md5.clone().unwrap_or_default(),
            strong: String::new(),
            size: f.size,
            mtime_ns: f.modified_ms * 1_000_000,
            checked_ns: 0,
            away: away.then(|| id.into()),
        };
        self.local.entries.insert(path.into(), e);
        self.agree(id, path, is_dir);
    }

    /// The path that the user sees now, if it, or a folder above it, gets a new
    /// name before it is sent.
    fn name_now(&self, path: &str) -> Option<String> {
        let mut top = path;
        while !top.is_empty() {
            if let Some(now) = self.renamed.get(top) {
                return Some(format!("{now}{}", &path[top.len()..]));
            }
            top = parent(top)
        }
        None
    }

    /// One step. Returns what it does on Drive.
    fn carry_out(&mut self, a: Action) -> Option<Unsent> {
        use Action::*;
        // Stands for an ID that Drive would give. No real one has a slash.
        let new_id = |path: &str| format!("new/{path}");
        let of = |s: &Self, what, path: &str| {
            let e = s.local.entries.get(path);
            Unsent {
                what,
                path: path.into(),
                from: None,
                size: e.map_or(0, |e| e.size),
                md5: e.map_or(String::new(), |e| e.md5.clone()),
                replaces: false,
                conflict: false,
            }
        };
        match a {
            Adopt { id, path } => {
                let is_dir = self.mirror[&id].kind == Kind::Folder;
                self.agree(&id, &path, is_dir);
            }
            Forget { id, .. } => self.forget(&id),
            MakeLocalFolder { id, path } | Download { id, path } => {
                self.arrive(&id, &path, false)
            }
            Show { id, path } => self.arrive(&id, &path, true),
            Bring { path } => self.local.entries.get_mut(&path)?.away = None,
            MoveLocal { id, to } => {
                let from = self.base.path_of.get(&id)?.clone();
                rename(&mut self.local.entries, &from, &to);
                self.rebase(&from, &to);
            }
            TrashLocal { id, path } => {
                self.local.entries.remove(&path);
                self.forget(&id);
            }
            Free { .. } => {}
            SetAside { path } => {
                self.local.entries.remove(&path);
            }
            KeepBoth { path } => {
                let to = (1..)
                    .map(|n| join(parent(&path), &conflict(name(&path), n)))
                    .find(|to| !self.local.entries.contains_key(to))?;
                rename(&mut self.local.entries, &path, &to);
                self.renamed.insert(to, path);
            }
            MakeRemoteFolder { path } => {
                self.send(&new_id(&path), &path, Kind::Folder)?;
                let mut u = of(self, Sends::Folder, &path);
                if let Some(now) = self.name_now(&path) {
                    u.path = now
                }
                return Some(u);
            }
            MoveRemote { id, to } => {
                let from = self.base.path_of.get(&id)?.clone();
                let home = match parent(&to) {
                    "" => self.root.to_string(),
                    dir => self.base.by_path.get(dir)?.id.clone(),
                };
                let f = self.mirror.get_mut(&id)?;
                (f.name, f.parent) = (name(&to).into(), Some(home));
                self.rebase(&from, &to);
                let mut u = of(self, Sends::Moved, &to);
                u.from = Some(from);
                return Some(u);
            }
            UploadNew { path } => {
                self.send(&new_id(&path), &path, Kind::File)?;
                let mut u = of(self, Sends::New, &path);
                u.conflict = name(&path).contains(" (conflict ");
                if let Some(now) = self.name_now(&path) {
                    (u.path, u.conflict) = (now, true)
                }
                return Some(u);
            }
            UploadEdit { id, path } => {
                // Without a record of it, this computer never had the version
                // on Drive.
                let replaces = !self.base.path_of.contains_key(&id);
                self.send(&id, &path, Kind::File)?;
                let mut u = of(self, Sends::Changed, &path);
                u.replaces = replaces;
                return Some(u);
            }
            TrashRemote { id, path } => {
                let mut u = of(self, Sends::Deleted, &path);
                let b = self.base.by_id(&id)?;
                (u.size, u.md5) = (b.size, b.md5.clone());
                self.mirror.get_mut(&id)?.trashed = true;
                self.forget(&id);
                return Some(u);
            }
        }
        None
    }
}

/// Moves an entry and everything below it.
fn rename<T>(map: &mut BTreeMap<String, T>, from: &str, to: &str) {
    let inside = format!("{from}/");
    let mut paths: Vec<String> = map
        .range(inside.clone()..)
        .map(|(p, _)| p.clone())
        .take_while(|p| p.starts_with(&inside))
        .collect();
    paths.push(from.into());
    let all: Vec<_> = paths
        .iter()
        .filter_map(|p| {
            Some((format!("{to}{}", &p[from.len()..]), map.remove(p)?))
        })
        .collect();
    map.extend(all)
}

/// Like the name that a pass gives, without the day.
fn conflict(name: &str, n: u32) -> String {
    let nth = if n > 1 {
        format!(" {n}")
    } else {
        String::new()
    };
    match name.rfind('.').filter(|i| *i > 0) {
        Some(i) => format!("{} (conflict {nth}){}", &name[..i], &name[i..]),
        None => format!("{name} (conflict {nth})"),
    }
}

/// Without folders that are seen by what is in them. Moves stay in the order
/// in which they are done.
fn sorted(mut all: Vec<Unsent>) -> Vec<Unsent> {
    let paths: BTreeSet<String> = all
        .iter()
        .filter(|u| u.what != Sends::Deleted)
        .map(|u| u.path.clone())
        .collect();
    all.retain(|u| {
        let inside = format!("{}/", u.path);
        let next = paths.range(inside.clone()..).next();
        u.what != Sends::Folder || !next.is_some_and(|p| p.starts_with(&inside))
    });
    all.sort_by(|a, b| {
        a.rank().cmp(&b.rank()).then_with(|| match a.what {
            Sends::Moved => std::cmp::Ordering::Equal,
            _ => a.path.cmp(&b.path),
        })
    });
    all
}

impl Action {
    /// With the user's choice for what was deleted on one side only.
    pub(crate) fn chosen(self, rules: &Rules) -> Action {
        use OneSide::BringBack;
        match self {
            Action::TrashLocal { id, path }
                if rules.deleted_on_drive == BringBack =>
            {
                Action::Forget { id, path }
            }
            Action::TrashRemote { id, path }
                if rules.deleted_here == BringBack =>
            {
                Action::Forget { id, path }
            }
            a => a,
        }
    }
}
