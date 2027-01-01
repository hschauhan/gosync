// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Deciding what to do. Pure functions: nothing here touches a disk or a
//! network.
//!
//! The plan is a list of phases. The engine runs the first phase that has
//! something to do, looks at everything again, and repeats until nothing is
//! left.

use crate::local::{join, name, parent, within, Local, LocalEntry};
use crate::remote::{Kind, RemoteFile};
use crate::store::{Base, BaseEntry};
use crate::sum::{plain, same, same_for_sure};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

/// One step towards making both sides the same.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Action {
    /// Both sides already match: only record it.
    Adopt { id: String, path: String },
    /// Drop the record only; the next round treats what is left as new.
    Forget { id: String, path: String },
    /// Makes a folder here that is new on Drive.
    MakeLocalFolder { id: String, path: String },
    /// Makes a folder on Drive that is new here.
    MakeRemoteFolder { path: String },
    /// Repeats a move or rename that was done on Drive.
    MoveLocal { id: String, to: String },
    /// Repeats a move or rename that was done here.
    MoveRemote { id: String, to: String },
    /// Gets a new file, or a new version of one, from Drive.
    Download { id: String, path: String },
    /// Files on demand: makes a mark for a file on Drive, or renews it.
    Show { id: String, path: String },
    /// Files on demand: gets the content for a mark that is to be sent to
    /// Drive as something else. Nothing is recorded.
    Bring { path: String },
    /// Sends a file that is not on Drive yet.
    UploadNew { path: String },
    /// Sends a new version of a file.
    UploadEdit { id: String, path: String },
    /// Moves to `.gosync/trash`.
    TrashLocal { id: String, path: String },
    /// Moves to Drive's trash.
    TrashRemote { id: String, path: String },
    /// Renames the local copy, so that both versions are kept.
    KeepBoth { path: String },
    /// Moves the local version to `.gosync/trash`, to make room for the one
    /// from Drive.
    SetAside { path: String },
    /// Files on demand: the space of a file was freed. This is only told, never
    /// planned.
    Free { path: String },
}

impl Action {
    /// Whether Drive is changed by this. Not done in download-only mode.
    pub fn changes_remote(&self) -> bool {
        use Action::*;
        matches!(
            self,
            MakeRemoteFolder { .. }
                | MoveRemote { .. }
                | UploadNew { .. }
                | UploadEdit { .. }
                | TrashRemote { .. }
        )
    }

    /// Whether something disappears on one side.
    pub fn deletes(&self) -> bool {
        matches!(self, Action::TrashLocal { .. } | Action::TrashRemote { .. })
    }
}

/// A file has different content on the two sides, and neither is the older one.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize,
)]
pub enum BothChanged {
    /// The one from here gets a new name.
    #[default]
    KeepBoth,
    /// The one that was changed last wins.
    Newest,
    /// Drive's version wins.
    Drive,
    /// The version from this computer wins.
    Here,
}

/// Something was deleted on one side only.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize,
)]
pub enum OneSide {
    /// Delete it on the other side too.
    #[default]
    DeleteToo,
    /// Copy it back from the other side.
    BringBack,
}

/// What the user wants in the cases that have no single right answer. Whatever
/// is chosen, the version that loses stays in a trash or in Drive's history.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize,
)]
#[serde(default)]
pub struct Rules {
    pub both_changed: BothChanged,
    pub deleted_here: OneSide,
    pub deleted_on_drive: OneSide,
}

/// What the local system cannot store.
#[derive(Clone, Copy, Debug)]
pub struct NameRules {
    /// "A.txt" and "a.txt" are the same file (Windows, macOS).
    pub ignore_case: bool,
    /// Windows has more characters and names that are not allowed.
    pub windows: bool,
}

impl Default for NameRules {
    fn default() -> Self {
        NameRules {
            ignore_case: cfg!(any(windows, target_os = "macos")),
            windows: cfg!(windows),
        }
    }
}

impl NameRules {
    /// Two names with the same key cannot be in one folder.
    fn key(&self, name: &str) -> String {
        if self.ignore_case {
            name.to_lowercase()
        } else {
            name.to_string()
        }
    }

    /// Why a file with this name cannot be stored here, if that is so.
    fn problem(&self, name: &str) -> Option<&'static str> {
        if name.is_empty()
            || name == "."
            || name == ".."
            || name.contains(['/', '\0'])
        {
            return Some("this name cannot be used on a computer");
        }
        if name.len() > 255 {
            return Some("the name is too long");
        }
        if self.windows {
            // Windows reserves CON, COM1 and so on, with any ending.
            let stem = name
                .split('.')
                .next()
                .unwrap_or("")
                .trim_end()
                .to_ascii_uppercase();
            let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
                || (stem.len() == 4
                    && (stem.starts_with("COM") || stem.starts_with("LPT"))
                    && stem.ends_with(|c: char| c.is_ascii_digit()));
            if device
                || name.ends_with(['.', ' '])
                || name.contains(|c: char| c < ' ' || "<>:\"\\|?*".contains(c))
            {
                return Some("Windows does not allow this name");
            }
        }
        None
    }
}

/// Where an item on Drive belongs locally.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// At this path.
    At(String),
    /// Exists, but cannot be placed locally. Never touched, never "deleted".
    Held,
    /// In the trash, or deleted.
    Gone,
}

/// Which Drive folders are synced, by ID. A folder without a mark does what the
/// folder above it does; the root is on unless it is marked off.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Picks {
    /// Marked as not synced.
    pub off: HashSet<String>,
    /// Marked as synced, inside a folder that is not.
    pub on: HashSet<String>,
}

impl Picks {
    /// Whether a folder is synced, given what the folder above it does.
    pub fn wants(&self, id: &str, above: bool) -> bool {
        if self.off.contains(id) {
            false
        } else {
            above || self.on.contains(id)
        }
    }

    /// The same for the same choice.
    pub fn name(&self) -> String {
        let list = |s: &HashSet<String>| {
            let mut v: Vec<_> = s.iter().map(String::as_str).collect();
            v.sort();
            v.join(",")
        };
        format!("-{} +{}", list(&self.off), list(&self.on))
    }

    /// Folders with a picked folder somewhere below them.
    fn on_the_way<'m>(
        &self,
        mirror: &'m HashMap<String, RemoteFile>,
    ) -> HashSet<&'m str> {
        let mut out = HashSet::new();
        for id in self.on.iter().filter(|id| !self.off.contains(*id)) {
            // From every picked folder up to the root, until a known one is
            // met.
            let live = |id: &str| {
                mirror
                    .get(id)
                    .filter(|f| !f.trashed && f.kind == Kind::Folder)
            };
            let mut at = live(id).and_then(|f| f.parent.as_deref());
            while let Some(f) = at.and_then(live) {
                if !out.insert(f.id.as_str()) {
                    break;
                }
                at = f.parent.as_deref();
            }
        }
        out
    }
}

/// Drive as a tree of paths.
#[derive(Debug, Default)]
pub struct RemoteView {
    /// The ID of what should be at each path.
    pub by_path: BTreeMap<String, String>,
    /// The state of every item by ID.
    pub state: HashMap<String, State>,
    /// The IDs in each folder.
    pub children: HashMap<String, Vec<String>>,
    /// What cannot be synced, in words for the user.
    pub issues: Vec<String>,
    /// Paths the user does not want synced.
    pub excluded: BTreeSet<String>,
    /// Folders that are only there because a picked folder is somewhere below.
    pub passages: BTreeSet<String>,
}

impl RemoteView {
    /// Turns the flat list of items into paths, from the root down. Drive
    /// allows things that a file system does not, such as two files with one
    /// name in a folder. Those are left alone and reported.
    pub fn build(
        mirror: &HashMap<String, RemoteFile>,
        root: &str,
        base: &Base,
        rules: NameRules,
        picks: &Picks,
    ) -> RemoteView {
        let mut v = RemoteView::default();
        let on_the_way = picks.on_the_way(mirror);
        for f in mirror.values().filter(|f| !f.trashed && f.id != root) {
            if let Some(p) = &f.parent {
                v.children.entry(p.clone()).or_default().push(f.id.clone());
            }
        }
        // Folder by folder: its ID, its path if it has one here, and whether it
        // is synced.
        let mut queue = VecDeque::from([(
            root.to_string(),
            Some(String::new()),
            picks.wants(root, true),
        )]);
        while let Some((folder, at, above)) = queue.pop_front() {
            if let (Some(p), false) = (&at, above) {
                v.passages.insert(p.clone());
            }
            let mut kids: Vec<&RemoteFile> = v
                .children
                .get(&folder)
                .into_iter()
                .flatten()
                .map(|id| &mirror[id])
                .collect();
            // Of several items with one name, the one we already sync keeps it.
            let here = |f: &RemoteFile| at.as_ref().map(|p| join(p, &f.name));
            kids.sort_by_key(|f| {
                let b = base.by_id(&f.id);
                (
                    !b.is_some_and(|b| Some(&b.path) == here(f).as_ref()),
                    b.is_none(),
                    f.id.clone(),
                )
            });
            let mut used = HashMap::new();
            for f in kids {
                if v.state.contains_key(&f.id) {
                    continue;
                }
                let mut state = State::Held;
                let wanted = if f.kind == Kind::Folder {
                    picks.wants(&f.id, above)
                } else {
                    above
                };
                if let Some(path) = here(f) {
                    // Nobody needs to hear about things they did not choose.
                    let matters = wanted || on_the_way.contains(f.id.as_str());
                    let twin = used.get(&rules.key(&f.name)).copied();
                    let own = at.as_deref() == Some("")
                        && rules.key(&f.name) == crate::local::OWN_DIR;
                    if f.kind == Kind::Other {
                    } else if let Some(why) = rules.problem(&f.name) {
                        if matters {
                            v.issues.push(format!("{path}: {why}"))
                        }
                    } else if own || crate::local::ignored(&f.name) {
                    } else if f.kind == Kind::File && f.md5.is_none() {
                        if matters {
                            v.issues.push(format!(
                                "{path}: Drive gives no checksum for this file"
                            ))
                        }
                    } else if let Some(twin) = twin {
                        // An identical copy leaves nothing missing here.
                        if matters
                            && (f.md5.is_none() || twin != f.md5.as_ref())
                        {
                            v.issues.push(format!(
                                "{path}: another item in this Drive folder has \
                                    the same name. Rename one of them on \
                                    Drive to sync both"
                            ));
                        }
                    } else if !matters {
                        used.insert(rules.key(&f.name), f.md5.as_ref());
                        v.excluded.insert(path);
                        v.excluded.extend(base.path_of.get(&f.id).cloned());
                    } else {
                        used.insert(rules.key(&f.name), f.md5.as_ref());
                        v.by_path.insert(path.clone(), f.id.clone());
                        state = State::At(path);
                    }
                }
                if f.kind == Kind::Folder {
                    let next = if let State::At(p) = &state {
                        Some(p.clone())
                    } else {
                        None
                    };
                    queue.push_back((f.id.clone(), next, wanted));
                }
                v.state.insert(f.id.clone(), state);
            }
        }
        // Not reachable from the root: in the trash, or somewhere we cannot
        // see.
        for id in mirror.keys().filter(|id| *id != root) {
            if v.state.contains_key(id) {
                continue;
            }
            let (mut at, mut steps, mut gone) = (Some(id.clone()), 0, false);
            while let Some(f) = at.as_ref().and_then(|i| mirror.get(i)) {
                steps += 1;
                if f.trashed || steps > 1000 {
                    gone = f.trashed;
                    break;
                }
                at = f.parent.clone();
            }
            if !gone && base.path_of.contains_key(id) {
                v.issues.push(format!(
                    "{}: no longer inside My Drive, left alone",
                    base.path_of[id]
                ));
            }
            v.state.insert(
                id.clone(),
                if gone { State::Gone } else { State::Held },
            );
        }
        v.issues.sort();
        v
    }

    /// The state of an item. One we know nothing about is left alone.
    pub fn state(&self, id: &str) -> &State {
        self.state.get(id).unwrap_or(&State::Held)
    }
}

/// What has to be done, in order.
#[derive(Debug, Default)]
pub struct Plan {
    pub phases: Vec<Vec<Action>>,
    /// Last resort for renames that block each other; one at a time.
    pub untangle: Option<Action>,
    /// Files and folders this pass would delete on either side.
    pub deletions: usize,
}

/// What a plan is made from, with the questions that come up on the way.
struct Planner<'a> {
    base: &'a Base,
    mirror: &'a HashMap<String, RemoteFile>,
    view: &'a RemoteView,
    local: &'a Local,
    root: &'a str,
    /// If there are marks: the files and folders that are kept here, by ID.
    keep: Option<&'a HashSet<String>>,
    /// Paths that are part of a local move being sent to Drive.
    moving: BTreeSet<String>,
}

/// Whether this holds for the path itself or for any folder above it.
fn any_above(set: impl Fn(&str) -> bool, path: &str) -> bool {
    let mut p = path;
    while !p.is_empty() {
        if set(p) {
            return true;
        }
        p = parent(p);
    }
    false
}

/// Everything below a folder, in the order of the paths.
fn below<'m, T>(
    map: &'m BTreeMap<String, T>,
    top: &str,
) -> impl Iterator<Item = (&'m String, &'m T)> {
    let start = format!("{top}/");
    map.range(start.clone()..)
        .take_while(move |(p, _)| p.starts_with(&start))
}

impl<'a> Planner<'a> {
    /// We could not look at it, so we cannot say anything about it. Or it is
    /// not finished yet.
    fn unreadable(&self, path: &str) -> bool {
        any_above(|p| self.local.unreadable.contains_key(p), path)
            || self.local.writing.contains(path)
    }

    /// Not to be touched in this round.
    fn skip(&self, path: &str) -> bool {
        any_above(
            |p| self.moving.contains(p) || self.view.excluded.contains(p),
            path,
        ) || self.unreadable(path)
    }

    /// The file at this path, if there is one here.
    fn local_file(&self, path: &str) -> Option<&'a LocalEntry> {
        self.local.entries.get(path).filter(|e| !e.is_dir)
    }

    /// Whether a mark is enough for this file.
    fn may_be_away(&self, id: &str) -> bool {
        self.keep
            .is_some_and(|keep| !is_kept(keep, self.mirror, id))
    }

    /// The step that brings a file from Drive to this path.
    fn get(&self, id: &str, path: &str) -> Action {
        let (id, to) = (id.to_string(), path.to_string());
        // What is here stays here, and gets the new version. A mark for an
        // empty file would save nothing.
        let real = self.local_file(path).is_some_and(|e| e.away.is_none());
        if !real && self.mirror[&id].size > 0 && self.may_be_away(&id) {
            Action::Show { id, path: to }
        } else {
            Action::Download { id, path: to }
        }
    }

    /// Whether there is a folder at this path here.
    fn local_dir(&self, path: &str) -> bool {
        self.local.entries.get(path).is_some_and(|e| e.is_dir)
    }

    /// Where a Drive item belongs, if it can be placed here.
    fn at(&self, id: &str) -> Option<&'a str> {
        match self.view.state(id) {
            State::At(p) => Some(p),
            _ => None,
        }
    }

    /// The folder exists on both sides, at this same path.
    fn ready(&self, dir: &str) -> bool {
        dir.is_empty()
            || self
                .base
                .by_path
                .get(dir)
                .is_some_and(|b| b.is_dir && self.at(&b.id) == Some(dir))
                && self.local_dir(dir)
    }

    /// In an unticked folder that is only here for something below it.
    fn unwanted(&self, path: &str) -> bool {
        self.view.passages.contains(parent(path))
    }

    /// Not in the base and not on Drive: it appeared here.
    fn new_locally(&self, path: &str) -> bool {
        !self.base.by_path.contains_key(path)
            && !self.view.by_path.contains_key(path)
    }

    /// Ready now, or as soon as the new folders above it exist on Drive too.
    fn soon_ready(&self, dir: &str) -> bool {
        let mut d = dir;
        while !d.is_empty() && self.new_locally(d) && self.local_dir(d) {
            d = parent(d);
        }
        self.ready(d)
    }

    /// Renamed or moved on Drive itself, not just carried along by its folder.
    fn moved_on_drive(&self, b: &BaseEntry) -> bool {
        let Some(f) = self.mirror.get(&b.id) else {
            return false;
        };
        let pid = f.parent.as_deref().unwrap_or("");
        let was = if pid == self.root {
            Some("")
        } else {
            self.base.path_of.get(pid).map(String::as_str)
        };
        self.at(&b.id).is_some()
            && (f.name != name(&b.path) || was != Some(parent(&b.path)))
    }
}

/// Whether an item, or a folder that it is in, is one of these.
pub fn is_kept(
    keep: &HashSet<String>,
    mirror: &HashMap<String, RemoteFile>,
    id: &str,
) -> bool {
    if keep.is_empty() {
        return false;
    }
    let mut at = Some(id);
    // Not without end, whatever Drive says.
    for _ in 0..1000 {
        let Some(id) = at else { return false };
        if keep.contains(id) {
            return true;
        }
        at = mirror.get(id).and_then(|f| f.parent.as_deref());
    }
    false
}

/// Compares the two sides with the base and lists the steps that make them the
/// same. When there is doubt, nothing is deleted.
pub fn plan(
    base: &Base,
    mirror: &HashMap<String, RemoteFile>,
    view: &RemoteView,
    local: &Local,
    root: &str,
    rules: &Rules,
    keep: Option<&HashSet<String>>,
) -> Plan {
    use Action::*;
    let mut p = Planner {
        base,
        mirror,
        view,
        local,
        root,
        keep,
        moving: BTreeSet::new(),
    };
    let mut out = Plan::default();

    // Where the marks are, by the ID of the file. As long as there is one, the
    // content on Drive is neither deleted nor replaced: it is brought here
    // first.
    let mut marks: HashMap<&str, Vec<&str>> = HashMap::new();
    for (path, e) in &local.entries {
        if let Some(id) = &e.away {
            marks.entry(id).or_default().push(path)
        }
    }
    let bring = |id: &str| {
        let all = marks.get(id).into_iter().flatten();
        all.map(|path| Bring {
            path: path.to_string(),
        })
    };

    // Files that are new here, by content: how local moves are recognised.
    let mut fresh: HashMap<(&str, u64), Vec<&str>> = HashMap::new();
    for (path, e) in &local.entries {
        if !e.is_dir && e.size > 0 && p.new_locally(path) && !p.skip(path) {
            fresh.entry((plain(&e.md5), e.size)).or_default().push(path);
        }
    }

    // Phase 0: folders renamed or moved locally.
    let mut moves = vec![];
    for b in base.by_path.values().filter(|b| b.is_dir) {
        // A folder that vanished together with the one above it moves along
        // with that one.
        let topmost =
            parent(&b.path).is_empty() || p.local_dir(parent(&b.path));
        if local.entries.contains_key(&b.path)
            || !topmost
            || p.skip(&b.path)
            || p.at(&b.id) != Some(&b.path)
        {
            continue;
        }
        let files: Vec<_> = below(&base.by_path, &b.path)
            .filter(|(_, f)| !f.is_dir && f.size > 0)
            .collect();
        // Every file of the vanished folder votes for the place where the same
        // file turned up. With more than half of the votes it was a move.
        let mut votes: BTreeMap<&str, usize> = BTreeMap::new();
        for (path, f) in &files {
            let tail = &path[b.path.len()..];
            for cand in
                fresh.get(&(plain(&f.md5), f.size)).into_iter().flatten()
            {
                if let Some(dir) =
                    cand.strip_suffix(tail).filter(|d| !d.is_empty())
                {
                    *votes.entry(dir).or_default() += 1;
                }
            }
        }
        let best = votes.into_iter().max_by_key(|(_, n)| *n);
        if let Some((dir, n)) = best {
            let dir = dir.to_string();
            let home = parent(&dir).to_string();
            if n * 2 > files.len()
                && p.new_locally(&dir)
                && !p.skip(&dir)
                && p.soon_ready(&home)
            {
                if p.ready(&home) {
                    moves.push(MoveRemote {
                        id: b.id.clone(),
                        to: dir.clone(),
                    });
                }
                p.moving.insert(b.path.clone());
                p.moving.insert(dir);
            }
        }
    }
    out.phases.push(moves);

    // Phase 1: new folders, parents first.
    let mut folders = vec![];
    let mut made: HashSet<&str> = HashSet::new();
    let mut paths: BTreeSet<&str> = view
        .by_path
        .iter()
        .filter(|(_, id)| {
            mirror[*id].kind == Kind::Folder && !base.path_of.contains_key(*id)
        })
        .map(|(path, _)| path.as_str())
        .collect();
    paths.extend(
        local
            .entries
            .iter()
            .filter(|(path, e)| e.is_dir && p.new_locally(path))
            .map(|(path, _)| path.as_str()),
    );
    for path in paths {
        if p.skip(path)
            || base.by_path.contains_key(path)
            || !(p.ready(parent(path)) || made.contains(parent(path)))
        {
            continue;
        }
        let Some(id) = view.by_path.get(path) else {
            if p.unwanted(path) {
                continue;
            }
            folders.push(MakeRemoteFolder { path: path.into() });
            made.insert(path);
            continue;
        };
        let (id, to) = (id.clone(), path.to_string());
        match local.entries.get(path) {
            None => folders.push(MakeLocalFolder { id, path: to }),
            Some(e) if e.is_dir => folders.push(Adopt { id, path: to }),
            Some(_) => {
                folders.push(KeepBoth { path: to });
                continue;
            }
        }
        made.insert(path);
    }
    out.phases.push(folders);

    // Phase 2: moves.
    let mut moves = vec![];
    for b in base.by_path.values() {
        if p.skip(&b.path) || !p.moved_on_drive(b) {
            continue;
        }
        let to = p.at(&b.id).unwrap().to_string();
        if !local
            .entries
            .get(&b.path)
            .is_some_and(|e| e.is_dir == b.is_dir)
        {
            moves.push(Forget {
                id: b.id.clone(),
                path: b.path.clone(),
            });
        } else if p.skip(&to) {
        } else if p.ready(parent(&to))
            && !within(&to, &b.path)
            && !base.by_path.contains_key(&to)
        {
            moves.push(if local.entries.contains_key(&to) {
                KeepBoth { path: to }
            } else {
                MoveLocal {
                    id: b.id.clone(),
                    to,
                }
            });
        } else if out.untangle.is_none() && !b.path.contains(".gosync-moving-")
        {
            // Two items want each other's name. One of them gets a name in
            // between, unless the other cannot move at all.
            let stuck = base.by_path.get(&to).is_some_and(|o| {
                p.unreadable(&o.path) || view.state(&o.id) == &State::Held
            });
            if !stuck {
                let to = format!("{}.gosync-moving-{}", name(&b.path), b.id);
                out.untangle = Some(MoveLocal {
                    id: b.id.clone(),
                    to,
                });
            }
        }
    }
    for b in base.by_path.values().filter(|b| !b.is_dir && b.size > 0) {
        let same = mirror
            .get(&b.id)
            .is_some_and(|f| f.md5.as_deref() == Some(&b.md5));
        if !same
            || local.entries.contains_key(&b.path)
            || p.skip(&b.path)
            || p.at(&b.id) != Some(&b.path)
        {
            continue;
        }
        let cands = fresh
            .get(&(plain(&b.md5), b.size))
            .into_iter()
            .flatten()
            .filter(|c| !p.skip(c));
        // Of several copies, prefer the mark of this very file, then the one
        // that kept its name.
        let best = cands
            .min_by_key(|c| {
                let own = local.entries[**c].away.as_ref() == Some(&b.id);
                (!own, name(c) != name(&b.path), **c)
            })
            .map(|c| c.to_string());
        if let Some(to) = best {
            let home = parent(&to);
            if p.ready(home) {
                moves.push(MoveRemote {
                    id: b.id.clone(),
                    to: to.clone(),
                });
            } else if !p.soon_ready(home) {
                continue;
            }
            p.moving.insert(b.path.clone());
            p.moving.insert(to);
        }
    }
    out.phases.push(moves);

    // Phase 3: file contents.
    let mut files = vec![];
    for b in base.by_path.values().filter(|b| !b.is_dir) {
        let (id, path) = (b.id.clone(), b.path.clone());
        if p.skip(&path) {
            continue;
        }
        let here = p.local_file(&path);
        // Compared with what both sides last agreed on.
        // An old mark for this very file is no edit: nobody can write in it.
        let edited_here = here
            .is_some_and(|e| e.md5 != b.md5 && e.away.as_ref() != Some(&b.id));
        match view.state(&b.id) {
            State::Held => {}
            State::Gone if here.is_none() || edited_here => {
                files.push(Forget { id, path })
            }
            State::Gone => files.push(TrashLocal { id, path }),
            State::At(at) if *at != path => {}
            State::At(_) => {
                let there = mirror[&b.id].md5.as_deref().unwrap_or("");
                let edited_there = there != b.md5;
                match here {
                    // Deleted here, but edited there: the edit wins. Without a
                    // record it is a new file from Drive and is downloaded.
                    None if edited_there => files.push(Forget { id, path }),
                    None if marks.contains_key(b.id.as_str()) => {
                        files.extend(bring(&id))
                    }
                    None => files.push(TrashRemote { id, path }),
                    Some(e)
                        if edited_here
                            && edited_there
                            && same(&e.md5, there)
                            && !same(&e.md5, &b.md5) =>
                    {
                        files.push(Adopt { id, path })
                    }
                    Some(_) if edited_here && edited_there => {
                        files.push(Forget { id, path })
                    }
                    Some(e)
                        if edited_here
                            && e.away.is_none()
                            && marks.contains_key(b.id.as_str()) =>
                    {
                        files.extend(bring(&id))
                    }
                    Some(_) if edited_here => {
                        files.push(UploadEdit { id, path })
                    }
                    Some(_) if edited_there => files.push(p.get(&id, &path)),
                    // The mark of another file with the same content, or an
                    // old one. Or the file is wanted here.
                    Some(e)
                        if e.away.as_ref().is_some_and(|mark| {
                            *mark != id || e.md5 != b.md5 || !p.may_be_away(&id)
                        }) =>
                    {
                        files.push(p.get(&id, &path))
                    }
                    Some(_) => {}
                }
            }
        }
    }
    for (path, id) in &view.by_path {
        let f = &mirror[id];
        if f.kind != Kind::File
            || base.path_of.contains_key(id)
            || base.by_path.contains_key(path)
            || p.skip(path)
            || !p.ready(parent(path))
        {
            continue;
        }
        let (id, to) = (id.clone(), path.clone());
        files.push(match local.entries.get(path) {
            None => p.get(&id, &to),
            Some(e) if e.away.as_ref() == Some(&id) => p.get(&id, &to),
            Some(e)
                if !e.is_dir
                    && f.md5
                        .as_ref()
                        .is_some_and(|m| same_for_sure(&e.md5, m)) =>
            {
                Adopt { id, path: to }
            }
            Some(e) if e.is_dir => KeepBoth { path: to },
            // Two different versions: the user decided what to do with them.
            Some(e) => match rules.both_changed {
                BothChanged::KeepBoth => KeepBoth { path: to },
                BothChanged::Here => UploadEdit { id, path: to },
                BothChanged::Newest
                    if e.mtime_ns / 1_000_000 > f.modified_ms =>
                {
                    UploadEdit { id, path: to }
                }
                BothChanged::Newest | BothChanged::Drive => {
                    SetAside { path: to }
                }
            },
        });
    }
    for (path, e) in &local.entries {
        if !e.is_dir
            && p.new_locally(path)
            && !p.skip(path)
            && !p.unwanted(path)
            && p.ready(parent(path))
        {
            // Deleting them later would only bring them back.
            if keep.is_some() && crate::local::is_lock(path) {
                continue;
            }
            files.push(UploadNew { path: path.clone() });
        }
    }
    out.deletions = files.iter().filter(|a| a.deletes()).count();
    out.phases.push(files);

    // Phase 4: folders that are gone on one side, deepest first.
    let mut folders = vec![];
    for b in base.by_path.values().rev().filter(|b| b.is_dir) {
        let (id, path) = (b.id.clone(), b.path.clone());
        if p.skip(&path) {
            continue;
        }
        let here = p.local_dir(&path);
        match view.state(&b.id) {
            State::Gone if !here => folders.push(Forget { id, path }),
            State::Gone => {
                out.deletions += 1;
                let mut kids = below(&local.entries, &path)
                    .map(|(k, _)| k)
                    .filter(|k| parent(k) == path)
                    .peekable();
                if kids.peek().is_none() {
                    let inside = format!("{path}/");
                    let mut written = local.writing.range(inside.clone()..);
                    if below(&local.unreadable, &path).next().is_none()
                        && !written
                            .next()
                            .is_some_and(|w| w.starts_with(&inside))
                    {
                        folders.push(TrashLocal { id, path });
                    }
                // Something here was never on Drive. The folder stays, and goes
                // up as a new one.
                } else if kids.any(|k| !base.by_path.contains_key(k)) {
                    folders.push(Forget { id, path });
                }
            }
            State::At(at) if *at == path && !here => {
                out.deletions += 1;
                // System files are only on Drive and go with the folder.
                let kids: Vec<&String> = view
                    .children
                    .get(&b.id)
                    .into_iter()
                    .flatten()
                    .filter(|k| !mirror[*k].is_system_file())
                    .collect();
                let new = |k: &&String| {
                    base.path_of.get(*k).is_none_or(|was| parent(was) != path)
                };
                if kids.is_empty() {
                    folders.push(TrashRemote { id, path })
                } else if kids.iter().any(new) {
                    // Something new, or moved in from elsewhere: the folder is
                    // still in use.
                    folders.push(Forget { id, path })
                }
            }
            _ => {}
        }
    }
    out.phases.push(folders);
    out
}
