// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `gosync fetch`, `keep` and `free`: what gosyncd does for them.
#![cfg(unix)]

use crate::demand::KEEP_FREE;
use crate::words::{count, months, size, DELETE, FREE, OFFLINE};
use crate::worker::{Cmd, Handle, Note, Question};
pub use crate::worker::{Far, Outcome};
use gosync_core::local::{self, Mark, OWN_DIR};
use gosync_core::store::Store;
use gosync_core::{Action, Known};
use gosync_folder::tree::Freed;
use gosync_folder::Tree;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{
    AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed,
};
use std::sync::mpsc::channel;
use std::sync::Mutex;
use std::time::{Duration, UNIX_EPOCH};

/// `UNUSED`, but nobody has asked for it just now.
pub(crate) const AUTO: &str = "auto";
const UNUSED: &str = "unused";
/// Does not do it yet, but asks in the window.
const ASK: &str = "ask-";

/// How often the front end hears how far it is.
const NEWS: Duration = Duration::from_millis(500);

type Tell<'a> = &'a (dyn Fn(Value) -> io::Result<()> + Sync);

/// The path as it is written on Drive.
fn below(folder: &Path, path: &Path) -> Result<String, String> {
    // Not of the folder itself: that would ask ourselves.
    let real = folder
        .parent()
        .and_then(|up| up.canonicalize().ok())
        .map(|up| up.join(folder.file_name().unwrap_or_default()));
    let rest = path
        .strip_prefix(folder)
        .ok()
        .or_else(|| path.strip_prefix(real?).ok());
    let rest = rest.ok_or_else(|| {
        format!("{} is not in {}", path.display(), folder.display())
    })?;
    let text = rest.to_str().ok_or("This name cannot be on Drive.")?;
    if text.split('/').any(|p| p == OWN_DIR || p == "..") {
        return Err(format!("{} is not on Drive.", path.display()));
    }
    Ok(text.into())
}

/// Does something with many files at the same time. `work` gets each one, and a
/// function that tells how many more bytes are done and whether to go on.
fn each<T: Sync>(
    all: &[(String, u64, T)],
    lanes: usize,
    tell: Tell,
    work: impl Fn(&str, &T, &dyn Fn(u64) -> bool) -> Result<(), String> + Sync,
) -> Result<Vec<(String, String)>, String> {
    let (next, over) = (AtomicUsize::new(0), AtomicBool::new(false));
    let far = Mutex::new(Far {
        of: all.len(),
        of_bytes: all.iter().map(|a| a.1).sum(),
        ..Default::default()
    });
    let (skipped, gone) = (Mutex::new(vec![]), AtomicBool::new(false));
    std::thread::scope(|t| {
        let work = &work;
        let workers: Vec<_> = (0..lanes.clamp(1, all.len().max(1)))
            .map(|_| {
                t.spawn(|| {
                    while !gone.load(Relaxed) {
                        let Some((path, size, x)) =
                            all.get(next.fetch_add(1, Relaxed))
                        else {
                            return;
                        };
                        let counted = std::cell::Cell::new(0);
                        let count = |now: u64| {
                            let now = now.min(*size).max(counted.get());
                            let more = now - counted.replace(now);
                            far.lock().unwrap().bytes += more;
                            !gone.load(Relaxed)
                        };
                        if let Err(why) = work(path, x, &count) {
                            skipped.lock().unwrap().push((path.clone(), why))
                        }
                        count(*size);
                        far.lock().unwrap().files += 1;
                    }
                })
            })
            .collect();
        let news = t.spawn(|| {
            // Whoever leaves gives up.
            while !over.load(Relaxed) {
                let now = json!({"far": *far.lock().unwrap()});
                if tell(now).is_err() {
                    gone.store(true, Relaxed)
                }
                std::thread::park_timeout(NEWS)
            }
        });
        for w in workers {
            let _ = w.join();
        }
        over.store(true, Relaxed);
        news.thread().unpark()
    });
    if gone.load(Relaxed) {
        return Err("given up".into());
    }
    let mut skipped = skipped.into_inner().unwrap();
    skipped.sort();
    Ok(skipped)
}

/// In words that help.
fn reason(e: &io::Error) -> String {
    match e.raw_os_error() {
        Some(libc::ENETUNREACH) => "there is no connection to Drive".into(),
        Some(libc::ESTALE) => "it has just changed on Drive".into(),
        Some(libc::EACCES) => "Google signed you out".into(),
        Some(libc::EBUSY) => "Google allows no more requests for now".into(),
        Some(libc::ECANCELED) => "it was stopped".into(),
        _ => e.to_string(),
    }
}

/// The folder, and what the record says.
struct Found {
    tree: Tree,
    /// For each path what is there and below it.
    files: Vec<Vec<Known>>,
}

/// Looks into the record. A sync goes on meanwhile: a large file that is on its
/// way would have to start again.
fn known(w: &Handle, paths: &[String]) -> Result<Found, String> {
    let (tree, keep) = {
        let v = w.view();
        if !v.on_demand {
            return Err(
                "Files on demand are off. Switch them on with: gosync \
                on-demand on"
                    .into(),
            );
        }
        (v.tree.get(), v.keep.clone())
    };
    let tree = tree.ok_or("GoSync is just starting. Please try again.")?;
    let files = Store::look(&w.record, |s| {
        paths.iter().map(|p| s.known(&keep, p)).collect()
    });
    let found = Found {
        tree,
        files: files.map_err(|e| e.to_string())?,
    };
    for (p, f) in paths.iter().zip(&found.files) {
        if f.is_empty() {
            return Err(format!(
                "\"{p}\" is not on Drive, or was not synced yet."
            ));
        }
    }
    Ok(found)
}

/// Downloads that the view shows until this is dropped, whatever happens.
struct Coming<'a> {
    w: &'a Handle,
    id: u64,
    keep: Vec<String>,
}

impl Coming<'_> {
    /// `keep`: what stays here from now on. It is noted before the first byte,
    /// so that the sync gets the rest if this does not come to its end.
    fn new(w: &Handle, far: Far, keep: Option<Vec<String>>) -> Coming<'_> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Relaxed);
        {
            let mut v = w.view();
            v.fetching.push((id, far));
            v.coming.extend(keep.iter().flatten().cloned())
        }
        if let Some(keep) = &keep {
            w.send(Cmd::Keep(keep.clone(), true))
        }
        w.wake();
        Coming {
            w,
            id,
            keep: keep.unwrap_or_default(),
        }
    }

    fn is_at(&self, far: Far) {
        let mut v = self.w.view();
        if let Some(f) = v.fetching.iter_mut().find(|f| f.0 == self.id) {
            f.1 = far
        }
        drop(v);
        self.w.wake()
    }
}

impl Drop for Coming<'_> {
    fn drop(&mut self) {
        {
            let mut v = self.w.view();
            v.fetching.retain(|f| f.0 != self.id);
            v.coming.retain(|id| !self.keep.contains(id))
        }
        // One pass for all of it. From now on it also looks after what is kept.
        self.w.send(Cmd::Keep(vec![], true));
        self.w.wake()
    }
}

/// Gets everything in these places that is only on Drive.
fn fetch(
    w: &Handle,
    found: &Found,
    keep: Option<Vec<String>>,
    tell: Tell,
) -> Result<Outcome, String> {
    let mut all = BTreeMap::new();
    for k in found.files.iter().flatten().filter(|k| k.mark.is_some()) {
        if let Some(m) = found.tree.away(Path::new(&k.path)) {
            all.insert(k.path.clone(), m.size);
        }
    }
    let need: u64 = all.values().sum();
    let free = found.tree.free_space().map_err(|e| e.to_string())?;
    if need.saturating_add(KEEP_FREE) > free {
        return Err(format!(
            "This needs {}, but only {} are free on this computer.",
            size(need),
            size(free.saturating_sub(KEEP_FREE))
        ));
    }
    let all: Vec<_> = all.into_iter().map(|(p, n)| (p, n, ())).collect();
    let lanes = w.view().pace.lanes.get();
    let (kept, held) = (keep.is_some(), w.paused());
    let far = Far {
        of: all.len(),
        of_bytes: need,
        ..Default::default()
    };
    let coming = Coming::new(w, far, keep);
    let stopped = || !held && w.paused();
    let tell = |now: Value| {
        if let Ok(f) = serde_json::from_value(now["far"].clone()) {
            coming.is_at(f)
        }
        // "Stop syncing" is for this too, unless it was asked for after that.
        if stopped() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        tell(now)
    };
    let skipped = each(&all, lanes, &tell, |path, _, count| {
        let news = |have, _| count(have);
        let done = found.tree.fetch(Path::new(path), &news);
        done.map_err(|e| reason(&e))
    });
    let skipped = skipped.map_err(|e| match (stopped(), kept) {
        (true, true) => "Syncing was stopped. The rest is downloaded when you \
            start it again."
            .into(),
        (true, false) => {
            "Syncing was stopped, so not everything was downloaded.".into()
        }
        _ => e,
    })?;
    let missing: u64 = all
        .iter()
        .filter(|a| skipped.iter().any(|s| s.0 == a.0))
        .map(|a| a.1)
        .sum();
    let n = all.len() - skipped.len();
    Ok(Outcome {
        text: match (all.len(), n) {
            (0, _) => "Everything is here already.".into(),
            _ => format!(
                "Downloaded: {} ({}).",
                count(n, "file", "files"),
                size(need - missing)
            ),
        },
        skipped,
        ..Default::default()
    })
}

/// The files that nobody has opened for so many months, with their sizes.
fn unused(found: &Found, months: u32) -> Vec<(String, u64, Option<Mark>)> {
    let all = found.files.iter().flatten().filter(|k| !k.kept);
    let old = all.filter(|k| {
        let at = Path::new(&k.path);
        k.mark.is_some()
            && found.tree.is_unused(at, months * 30).unwrap_or(false)
    });
    old.map(|k| {
        let size = k.mark.as_ref().map_or(0, |m| m.size);
        (k.path.clone(), size, k.mark.clone())
    })
    .collect()
}

/// Removes everything that nobody has opened for so many months.
fn free_unused(w: &Handle, tell: Tell) -> Result<Outcome, String> {
    let months = w.view().free_after;
    if months == 0 {
        return Err("Please say after how many months: gosync free --auto \
            1, 3, 6 or 12"
            .into());
    }
    let found = known(w, &[String::new()])?;
    let still = |p: &str| found.tree.is_unused(Path::new(p), months * 30);
    let done = remove(w, &found, unused(&found, months), &still, tell)?;
    if done.freed == 0 {
        return Ok(Outcome {
            text: format!(
                "Every file was opened or changed in the last {}, or GoSync \
                    does not know it yet: it counts since files on demand are \
                    on.",
                months_long(months)
            ),
            ..Default::default()
        });
    }
    Ok(done)
}

/// "month", "3 months", "year"
fn months_long(n: u32) -> String {
    match n {
        1 => "month".into(),
        12 => "year".into(),
        n => months(n),
    }
}

/// Removes what is safe on Drive.
fn free(w: &Handle, found: &Found, tell: Tell) -> Result<Outcome, String> {
    let mut all: BTreeMap<String, Option<Mark>> = BTreeMap::new();
    let mut skipped = vec![];
    for files in &found.files {
        // What is there, also if Drive does not have it yet.
        let top = files[0].path.clone();
        let here = found.tree.files(Path::new(&top));
        for path in here.map_err(|e| e.to_string())? {
            let Some(path) = path.to_str() else { continue };
            all.insert(path.into(), None);
        }
        for k in files {
            if !all.contains_key(&k.path) {
                continue;
            }
            if k.kept {
                all.remove(&k.path);
                skipped.push((k.path.clone(), "it is always kept here".into()))
            } else {
                all.insert(k.path.clone(), k.mark.clone());
            }
        }
    }
    let all: Vec<_> = all
        .into_iter()
        .map(|(p, m)| (p, m.as_ref().map_or(0, |m| m.size), m))
        // There is nothing to gain, or it never goes to Drive.
        .filter(|(p, size, mark)| match mark {
            Some(_) => *size > 0,
            None => !local::is_lock(p) && !local::ignored(local::name(p)),
        })
        .collect();
    let mut done = remove(w, found, all, &|_| Ok(true), tell)?;
    done.skipped.append(&mut skipped);
    done.skipped.sort();
    Ok(done)
}

/// Removes these files. `still`: asked right before each of them.
fn remove(
    w: &Handle,
    found: &Found,
    all: Vec<(String, u64, Option<Mark>)>,
    still: &(dyn Fn(&str) -> io::Result<bool> + Sync),
    tell: Tell,
) -> Result<Outcome, String> {
    let (files, bytes) = (AtomicUsize::new(0), Mutex::new(0));
    let lanes = w.view().pace.lanes.get();
    let skipped = each(&all, lanes, tell, |path, mark, go_on| {
        if !go_on(0) {
            return Ok(());
        }
        let no = |why: &str| Err(why.to_string());
        let Some(mark) = mark else {
            return no("it is not on Drive yet");
        };
        if !still(path).unwrap_or(false) {
            return Ok(());
        }
        match found.tree.free(Path::new(path), mark) {
            Ok(Freed::Yes(n)) => {
                files.fetch_add(1, Relaxed);
                *bytes.lock().unwrap() += n;
                let mut v = w.view();
                v.usage.left(path, n);
                v.log(Action::Free { path: path.into() });
                Ok(())
            }
            Ok(Freed::Already) => Ok(()),
            Ok(Freed::Open) => no("a program has it open"),
            Ok(Freed::Changed) => no("it has changes that are not on Drive"),
            Ok(Freed::NotOnDrive) => {
                no("Drive has another version, or has it in the trash")
            }
            Ok(Freed::Program) => {
                no("it is a program, and Drive does not remember that")
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(reason(&e)),
        }
    })?;
    let n = files.into_inner();
    Ok(Outcome {
        freed: n,
        text: match n {
            0 => "No space was freed.".into(),
            n => format!(
                "Freed: {} ({}). They are on Drive only now.",
                count(n, "file", "files"),
                size(bytes.into_inner().unwrap())
            ),
        },
        skipped,
    })
}

/// Asks the worker to count these, or to delete them on Drive and here.
fn delete(
    w: &Handle,
    paths: &[String],
    really: bool,
) -> Result<(usize, u64), String> {
    let (to, answer) = channel();
    w.send(Cmd::Delete(paths.to_vec(), really, to));
    answer
        .recv_timeout(Duration::from_secs(120))
        .map_err(|_| "GoSync does not answer.")?
}

/// What has to be answered with yes before something happens.
fn question(
    w: &Handle,
    how: &str,
    full: Vec<PathBuf>,
) -> Result<Question, String> {
    let folder = w.view().folder.clone();
    let months = w.view().free_after;
    let (names, (files, bytes)) = if how == UNUSED {
        let found = known(w, &[String::new()])?;
        let all = unused(&found, months);
        (vec![], (all.len(), all.iter().map(|a| a.1).sum()))
    } else {
        let names: Vec<_> = full
            .iter()
            .map(|p| below(&folder, p))
            .collect::<Result<_, _>>()?;
        if names.is_empty() {
            return Err("Please name a file or folder.".into());
        }
        let sum = delete(w, &names, false)?;
        (names, sum)
    };
    Ok(Question {
        asked: UNIX_EPOCH.elapsed().map_or(0, |t| t.as_millis() as usize),
        how: how.into(),
        paths: full,
        names,
        files,
        bytes,
        months,
    })
}

/// Carries out one of the commands. The paths are full ones.
pub fn run(
    w: &Handle,
    how: &str,
    with: &Value,
    tell: Tell,
) -> Result<Value, String> {
    let folder = w.view().folder.clone();
    let paths: Vec<PathBuf> = serde_json::from_value(with["paths"].clone())
        .map_err(|e| e.to_string())?;
    if let Some(how) = how.strip_prefix(ASK) {
        return Ok(json!(question(w, how, paths)?));
    }
    if how == UNUSED || how == AUTO {
        return Ok(json!(free_unused(w, tell)?));
    }
    let paths = paths
        .iter()
        .map(|p| below(&folder, p))
        .collect::<Result<Vec<_>, _>>()?;
    if paths.is_empty() {
        return Err("Please name a file or folder.".into());
    }
    if how == "delete" {
        let (files, bytes) = delete(w, &paths, true)?;
        return Ok(json!(Outcome {
            text: format!(
                "Deleted: {} ({}). Google keeps what it had in Drive's trash \
                    for 30 days.",
                count(files, "file", "files"),
                size(bytes)
            ),
            ..Default::default()
        }));
    }
    let found = known(w, &paths)?;
    let ids = || found.files.iter().map(|f| f[0].id.clone()).collect();
    let done = match how {
        "fetch" => fetch(w, &found, None, tell)?,
        "keep" => {
            let mut done = fetch(w, &found, Some(ids()), tell)?;
            done.text += " From now on it stays here.";
            done
        }
        "unkeep" => {
            let keep = w.view().keep.clone();
            for (p, f) in paths.iter().zip(&found.files) {
                if f[0].kept && !keep.contains(&f[0].id) {
                    return Err(format!(
                        "\"{p}\" is in a folder that is always kept here."
                    ));
                }
            }
            w.send(Cmd::Keep(ids(), false));
            Outcome {
                text: "It is still here. To remove it from this computer: \
                    gosync free PATH"
                    .into(),
                ..Default::default()
            }
        }
        "free" => free(w, &found, tell)?,
        _ => return Err("Please run: gosync --help".into()),
    };
    Ok(json!(done))
}

/// An entry in the menu of a file manager.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// What to ask for when it is chosen, after "menu".
    pub how: String,
    pub text: String,
    /// It holds already, and choosing it ends that.
    pub on: bool,
    /// Shown grey: there is nothing to do.
    pub off: bool,
}

/// The menu looks at so many files in a folder, and at so many chosen ones.
const MOST: usize = 1000;
const LOOK: usize = 50;

/// The entries for these paths. None at all, unless every one of them is in the
/// folder and files on demand are on. A file manager waits for this, so nothing
/// is asked that takes time.
pub fn menu(w: &Handle, with: &Value) -> Vec<Entry> {
    let paths: Vec<PathBuf> =
        serde_json::from_value(with["paths"].clone()).unwrap_or_default();
    let (folder, kept, two_way, tree) = {
        let v = w.view();
        if !v.on_demand || !v.shown {
            return vec![];
        }
        let tree = v.tree.get();
        (v.folder.clone(), v.kept_paths.clone(), v.two_way, tree)
    };
    let paths: Result<Vec<_>, _> =
        paths.iter().map(|p| below(&folder, p)).collect();
    let paths = paths.unwrap_or_default();
    if paths.is_empty() {
        return vec![];
    }
    let entry = |how: &str, text: &str, on| Entry {
        how: how.into(),
        text: text.into(),
        on,
        off: false,
    };
    let own = |p: &String| kept.contains(p);
    let above = |p: &String| {
        let up = |k: &String| k.is_empty() || p.starts_with(&format!("{k}/"));
        !p.is_empty() && kept.iter().any(up)
    };
    // What is in a folder that is kept can only be changed there.
    let mut all = if paths.iter().any(above) {
        vec![]
    } else if paths.iter().all(own) {
        vec![entry("unkeep", OFFLINE, true)]
    } else {
        let mut all = vec![entry("keep", OFFLINE, false)];
        // Grey for what is only on Drive already. The menu waits for this, so
        // a large folder is not looked through: there it may be offered.
        let here = |p: &String| {
            let near = tree.as_ref().and_then(|t| t.near_one(p.as_ref(), MOST));
            near.is_none_or(|n| n.here)
        };
        let some = paths.iter().take(LOOK).any(here) || paths.len() > LOOK;
        all.push(Entry {
            off: !some,
            ..entry("free", FREE, false)
        });
        all
    };
    if two_way && !paths.iter().any(String::is_empty) {
        all.push(entry("ask-delete", DELETE, false))
    }
    all
}

/// The same as `run`, but nobody waits for it: the view tells how far it is.
/// `notify`: the end is told on the desktop.
pub fn later(
    w: &Handle,
    how: String,
    paths: Vec<PathBuf>,
    notify: bool,
) -> Result<(), String> {
    {
        let mut v = w.view();
        // Whatever comes now, the question was answered.
        if how == "no" {
            v.question = None;
            return Ok(());
        }
        if v.handling.is_some() {
            return Err("GoSync is still busy with other files.".into());
        }
        if how != AUTO {
            v.question = None
        }
        v.handling = Some((how.clone(), Far::default()));
    }
    let w = w.clone();
    std::thread::spawn(move || {
        work(&w, how, paths, notify);
        // Or a window would show for an hour that it is still busy.
        w.wake()
    });
    Ok(())
}

/// The part in the background.
fn work(w: &Handle, how: String, paths: Vec<PathBuf>, notify: bool) {
    let tell = |mut n: Value| {
        if let Ok(f) = serde_json::from_value(n["far"].take()) {
            w.view().handling = Some((how.clone(), f));
            w.wake()
        }
        // The worker is about to end.
        if w.over() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok(())
    };
    let done = run(w, &how, &json!({ "paths": paths }), &tell);
    let done = match done {
        Ok(q) if how.starts_with(ASK) => {
            let q = serde_json::from_value::<Question>(q).ok();
            let mut v = w.view();
            v.handling = None;
            if q.as_ref().is_some_and(|q| q.how != UNUSED || q.files > 0) {
                v.question = q;
                return;
            }
            Outcome {
                text: format!(
                    "Every file was opened or changed in the last {}, or \
                            GoSync does not know it yet: it counts since \
                            files on demand are on.",
                    months_long(v.free_after)
                ),
                ..Default::default()
            }
        }
        Ok(d) => serde_json::from_value(d).unwrap_or_default(),
        Err(text) => Outcome {
            text,
            ..Default::default()
        },
    };
    let mut done = done;
    if how == "unkeep" && done.skipped.is_empty() {
        // Not in the words of the terminal.
        done.text = format!("It is still here. \"{FREE}\" removes it.")
    }
    let mut v = w.view();
    v.handling = None;
    // Nobody waits for this.
    if how == AUTO && done.freed == 0 {
        return;
    }
    if notify {
        let mut text = done.text.clone();
        if let Some((path, why)) = done.skipped.first() {
            let n = done.skipped.len();
            text += &format!("\nNot done: {path}: {why}");
            if n > 1 {
                text += &format!(", and {} more", n - 1)
            }
        }
        let n = v.note.as_ref().map_or(0, |n| n.0);
        v.note = Some((n + 1, Note::Files, text))
    }
    let n = v.handled.as_ref().map_or(0, |h| h.0);
    v.handled = Some((n + 1, done));
}

/// `gosync on-demand on` and `off`
pub fn switch(w: &Handle, on: bool) -> Result<String, String> {
    {
        let mut v = w.view();
        if !v.ready {
            return Err("please choose what to sync first: gosync setup".into());
        }
        if v.on_demand == on && !v.leaving {
            let now = if on { "on" } else { "off" };
            return Ok(format!("Files on demand are {now} already."));
        }
        v.demand_trouble.clear();
    }
    w.send(Cmd::OnDemand(on));
    for _ in 0..6000 {
        std::thread::sleep(Duration::from_millis(20));
        let v = w.view();
        if !v.demand_trouble.is_empty() {
            return Err(v.demand_trouble.clone());
        }
        if on && v.on_demand && v.shown {
            return Ok(
                "Files on demand are on. New files are downloaded when \
                you open them.\nFiles that are here stay here. To make room: \
                gosync free PATH, or just delete them.\nFrom now on, \
                deleting here deletes nothing on Drive. For that: \
                gosync delete --remote PATH"
                    .into(),
            );
        }
        if !on && !v.on_demand {
            return Ok("Files on demand end as soon as everything is \
                downloaded. See how far it is with: gosync status"
                .into());
        }
    }
    Err("GoSync does not answer.".into())
}
