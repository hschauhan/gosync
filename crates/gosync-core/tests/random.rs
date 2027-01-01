// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Random edits on both sides, with crashes, lost connections and edits in
//! the middle of a pass. Afterwards both sides must match, and nothing the
//! user wrote and did not delete or replace may be missing.
//!
//! GOSYNC_RUNS sets the number of runs, GOSYNC_FIRST the first seed, and
//! GOSYNC_SEED repeats a single one.
mod common;
use common::*;
use gosync_core::local::Mark;
use gosync_core::{
    unsent, Deletes, Kind, Mode, RemoteError, Rules, Sends, SyncError,
};
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const NAMES: &[&str] = &["a", "b", "c", "d.txt", "e.txt"];

/// Every text that was written, and those that must still be somewhere at the
/// end.
#[derive(Default)]
struct Written {
    count: u64,
    needed: BTreeSet<String>,
}

impl Written {
    /// A text that has never been used before.
    fn new_text(&mut self, r: &mut Rng) -> String {
        self.count += 1;
        let t = format!("text-{}{}", self.count, "x".repeat(r.below(3)));
        self.needed.insert(t.clone());
        t
    }
}

/// A path below the folder, or the folder itself.
fn rel(root: &Path, p: &str) -> PathBuf {
    if p.is_empty() {
        root.into()
    } else {
        root.join(p)
    }
}

/// What a file contains, also if there is only a mark for it here. None: Drive
/// has something else by now.
fn content(text: &str, d: &Drive) -> Option<String> {
    let Some(m) = Mark::parse(text) else {
        return Some(text.into());
    };
    let (f, data) = d.items.get(&m.id)?;
    (f.md5.as_ref() == Some(&m.md5))
        .then(|| String::from_utf8(data.clone()).unwrap())
}

/// What the folder of files on demand does for the programs: one step, so that
/// nobody sees anything in between.
fn replace(root: &Path, path: &str, text: &str) {
    let tmp = root.join("../written");
    fs::write(&tmp, text).unwrap();
    fs::rename(tmp, root.join(path)).unwrap();
}

/// What happens only with files on demand: a file is opened, its space is freed
/// up again, or one file is moved over another.
fn demand_op(root: &Path, r: &mut Rng, w: &mut Written, d: &Drive) -> String {
    let t = tree(root);
    let files: Vec<_> = t
        .iter()
        .filter_map(|(p, c)| Some((p.clone(), c.clone()?)))
        .collect();
    let Some((f, text)) = r.pick(&files).cloned() else {
        return String::new();
    };
    match (r.below(3), Mark::parse(&text)) {
        (0, Some(_)) => {
            let Some(text) = content(&text, d) else {
                return String::new();
            };
            replace(root, &f, &text);
            format!("open {f}")
        }
        (1, None) => {
            let same = d.live().into_iter().find(|x| {
                x.kind == Kind::File
                    && x.size > 0
                    && d.path(&x.id) == f
                    && d.items[&x.id].1 == text.as_bytes()
            });
            let Some(x) = same else {
                return String::new();
            };
            let mark = Mark {
                id: x.id,
                md5: x.md5.unwrap(),
                size: x.size,
                modified_ms: x.modified_ms,
            };
            let tmp = root.join("../freed");
            mark.write(&tmp).unwrap();
            fs::rename(tmp, root.join(&f)).unwrap();
            format!("free {f}")
        }
        (2, _) => {
            let (to, old) = r.pick(&files).unwrap();
            if *to == f {
                return String::new();
            }
            if let Some(old) = content(old, d) {
                w.needed.remove(&old);
            }
            fs::rename(root.join(&f), root.join(to)).unwrap();
            format!("local move {f} over {to}")
        }
        _ => String::new(),
    }
}

/// What a person might do in the local folder.
fn local_op(root: &Path, r: &mut Rng, w: &mut Written, d: &Drive) -> String {
    let mut t = tree(root);
    let marks: BTreeSet<String> = t
        .iter()
        .filter(|(_, c)| c.as_ref().is_some_and(|c| Mark::parse(c).is_some()))
        .map(|(p, _)| p.clone())
        .collect();
    for c in t.values_mut().flatten() {
        *c = content(c, d).unwrap_or_default()
    }
    let files: Vec<_> = t
        .iter()
        .filter(|(_, c)| c.is_some())
        .map(|(p, _)| p.clone())
        .collect();
    let mut dirs: Vec<_> = t
        .iter()
        .filter(|(_, c)| c.is_none())
        .map(|(p, _)| p.clone())
        .collect();
    dirs.push(String::new());
    let to = gosync_core::local::join(
        &r.pick(&dirs).unwrap().clone(),
        r.pick(NAMES).unwrap(),
    );
    let free = !t.contains_key(&to);
    match r.below(10) {
        0..=2 if free => {
            fs::write(rel(root, &to), w.new_text(r)).unwrap();
            format!("local new {to}")
        }
        3 if free => {
            fs::create_dir(rel(root, &to)).unwrap();
            format!("local mkdir {to}")
        }
        4 | 5 => {
            let Some(f) = r.pick(&files) else {
                return String::new();
            };
            w.needed.remove(t[f].as_ref().unwrap());
            let text = w.new_text(r);
            if marks.contains(f) {
                replace(root, f, &text)
            } else {
                fs::write(rel(root, f), text).unwrap()
            }
            format!("local edit {f}")
        }
        6 | 7 if free => {
            let all: Vec<_> = t.keys().cloned().collect();
            let Some(f) = r.pick(&all) else {
                return String::new();
            };
            if gosync_core::local::within(&to, f) {
                return String::new();
            }
            fs::rename(rel(root, f), rel(root, &to)).unwrap();
            format!("local move {f} -> {to}")
        }
        8 => {
            let Some(f) = r.pick(&files) else {
                return String::new();
            };
            w.needed.remove(t[f].as_ref().unwrap());
            fs::remove_file(rel(root, f)).unwrap();
            format!("local delete {f}")
        }
        9 if r.one_in(2) => {
            let Some(d) = r.pick(&dirs).filter(|d| !d.is_empty()) else {
                return String::new();
            };
            for (_, c) in
                t.iter().filter(|(p, _)| gosync_core::local::within(p, d))
            {
                if let Some(c) = c {
                    w.needed.remove(c);
                }
            }
            fs::remove_dir_all(rel(root, d)).unwrap();
            format!("local rmdir {d}")
        }
        _ => String::new(),
    }
}

/// What a person might do on Drive's website.
fn drive_op(
    d: &mut Drive,
    r: &mut Rng,
    w: &mut Written,
    only_edit: bool,
) -> String {
    let live = d.live();
    let files: Vec<_> = live
        .iter()
        .filter(|f| f.kind == Kind::File)
        .map(|f| f.id.clone())
        .collect();
    let mut dirs: Vec<_> = live
        .iter()
        .filter(|f| f.kind == Kind::Folder)
        .map(|f| f.id.clone())
        .collect();
    dirs.push("root".into());
    let (dir, name) = (r.pick(&dirs).unwrap().clone(), *r.pick(NAMES).unwrap());
    let free = !live
        .iter()
        .any(|f| f.parent.as_ref() == Some(&dir) && f.name == name);
    let text =
        |d: &Drive, id: &str| String::from_utf8(d.items[id].1.clone()).unwrap();
    match if only_edit { 4 } else { r.below(10) } {
        0..=2 if free => {
            let t = w.new_text(r);
            d.add(&dir, name, &t);
            format!("drive new {}/{name}", d.path(&dir))
        }
        3 if free => {
            d.mkdir(&dir, name);
            format!("drive mkdir {}/{name}", d.path(&dir))
        }
        4 | 5 => {
            let Some(f) = r.pick(&files) else {
                return String::new();
            };
            w.needed.remove(&text(d, f));
            let t = w.new_text(r);
            d.edit(f, t.as_bytes());
            format!("drive edit {}", d.path(f))
        }
        6 | 7 if free => {
            let all: Vec<_> = live.iter().map(|f| f.id.clone()).collect();
            let Some(f) = r.pick(&all) else {
                return String::new();
            };
            let mut up = dir.clone();
            while up != "root" {
                if up == *f {
                    return String::new();
                }
                up = d.items[&up].0.parent.clone().unwrap();
            }
            let was = d.path(f);
            d.mv(f, &dir, name);
            format!("drive move {was} -> {}", d.path(f))
        }
        8 => {
            let Some(f) = r.pick(&files) else {
                return String::new();
            };
            w.needed.remove(&text(d, f));
            d.trash_it(f);
            format!("drive delete {f}")
        }
        9 if r.one_in(2) && dir != "root" => {
            let was = d.path(&dir);
            for f in &files {
                if gosync_core::local::within(&d.path(f), &was) {
                    w.needed.remove(&text(d, f));
                }
            }
            d.trash_it(&dir);
            format!("drive rmdir {was}")
        }
        _ => String::new(),
    }
}

/// Ticks and unticks folders at random.
fn choose(d: &Drive, r: &mut Rng) -> gosync_core::Picks {
    let mut p = gosync_core::Picks::default();
    let folders: Vec<_> = d
        .live()
        .iter()
        .filter(|f| f.kind == Kind::Folder)
        .map(|f| f.id.clone())
        .chain(["root".to_string()])
        .collect();
    for f in folders {
        match r.below(5) {
            0 | 1 => {
                p.off.insert(f);
            }
            2 => {
                p.on.insert(f);
            }
            _ => {}
        }
    }
    p
}

fn run(seed: u64, picky: bool, on_demand: bool) -> (usize, usize) {
    let mut r = Rng(seed);
    // With other rules one version may win, so only agreement is checked.
    let ruled = seed % 4 == 2;
    let mut rules = gosync_core::Rules::default();
    if ruled {
        use gosync_core::{BothChanged::*, OneSide::*};
        rules.both_changed = [KeepBoth, Newest, Drive, Here][r.below(4)];
        rules.deleted_here = [DeleteToo, BringBack][r.below(2)];
        rules.deleted_on_drive = [DeleteToo, BringBack][r.below(2)];
    }
    let w = World::new();
    let written = Arc::new(Mutex::new(Written::default()));
    let story = Arc::new(Mutex::new(Vec::<String>::new()));
    let (mut crashes, mut outages) = (0, 0);
    let mut picks = gosync_core::Picks::default();
    let mut keep = std::collections::HashSet::new();
    for _ in 0..3 + r.below(6) {
        if picky && r.one_in(2) {
            picks = choose(&w.drive.d(), &mut r);
        }
        for _ in 0..r.below(7) {
            let mut wr = written.lock().unwrap();
            let s = if on_demand && r.one_in(3) {
                demand_op(&w.folder(), &mut r, &mut wr, &w.drive.d())
            } else if r.one_in(2) {
                local_op(&w.folder(), &mut r, &mut wr, &w.drive.d())
            } else {
                drive_op(&mut w.drive.d(), &mut r, &mut wr, false)
            };
            story.lock().unwrap().push(s);
        }
        let mut e = w.engine();
        e.options.deletes = Deletes::Allow;
        e.options.picks = picks.clone();
        e.options.rules = rules;
        // Sometimes it is switched off and on again.
        e.options.on_demand = on_demand && !r.one_in(6);
        e.options.shown = on_demand;
        // Sometimes other folders are always kept here.
        if on_demand && r.one_in(4) {
            keep = choose(&w.drive.d(), &mut r).on
        }
        e.options.keep = keep.clone();
        e.options.lanes = if seed % 3 == 0 { 3 } else { 1 }.into();
        w.drive.d().garble = if seed % 5 == 0 { r.below(3) } else { 0 };
        story.lock().unwrap().push(format!("PICKS {picks:?}"));
        if r.one_in(8) {
            w.drive.d().expired = true;
        }
        if r.one_in(3) {
            let mut d = w.drive.d();
            d.fail_in = Some(r.below(25) as u32);
            d.fail_after = r.one_in(2);
        }
        let mut left = if r.one_in(3) { r.below(25) } else { usize::MAX };
        let meddle = r.one_in(3);
        let (mut r2, wr, st, dr, root) = (
            Rng(r.next()),
            written.clone(),
            story.clone(),
            w.drive.clone(),
            w.folder(),
        );
        e.crash = Some(Box::new(move || {
            if left == 0 {
                return true;
            }
            left -= 1;
            if meddle && r2.one_in(4) {
                let mut wr = wr.lock().unwrap();
                let s = if on_demand && r2.one_in(3) {
                    demand_op(&root, &mut r2, &mut wr, &dr.d())
                } else if r2.one_in(3) {
                    drive_op(&mut dr.d(), &mut r2, &mut wr, true)
                } else {
                    local_op(&root, &mut r2, &mut wr, &dr.d())
                };
                st.lock().unwrap().push(format!("  during sync: {s}"));
            }
            false
        }));
        let res = e.sync();
        story.lock().unwrap().push(format!("SYNC {res:?}"));
        match res {
            Ok(_) => {}
            Err(SyncError::Interrupted) => crashes += 1,
            Err(SyncError::Remote(RemoteError::Offline)) => outages += 1,
            Err(e) => panic!("seed {seed}: {e}"),
        }
        w.drive.d().fail_in = None;
        w.drive.d().garble = 0;
        // What a mark needs must never be in the trash because of us.
        if on_demand && seed % 3 == 0 {
            w.drive.d().empty_trash()
        }
    }
    if picky {
        settle(&w, &picks, seed, &story);
    }
    let mut calm = !on_demand;
    for _ in 0..8 {
        if calm {
            break;
        }
        let mut e = w.engine();
        e.options.deletes = Deletes::Allow;
        e.options.rules = rules;
        e.options.on_demand = true;
        e.options.keep = keep.clone();
        let rep = e.sync().unwrap();
        story.lock().unwrap().push(format!("DEMAND {rep:?}"));
        calm = rep.done.is_empty() && rep.failed.is_empty();
    }
    for (path, c) in w.tree() {
        let id = c.and_then(|c| gosync_core::local::Mark::parse(&c));
        let Some(id) = id.map(|m| m.id) else { continue };
        let all: HashMap<_, _> = {
            let d = w.drive.d();
            d.items
                .iter()
                .map(|(k, v)| (k.clone(), v.0.clone()))
                .collect()
        };
        assert!(
            !gosync_core::plan::is_kept(&keep, &all, &id),
            "seed {seed}: {path} is not here"
        );
    }
    let mut marks = w.tree();
    for c in marks.values_mut().flatten() {
        *c = content(c, &w.drive.d()).unwrap_or_else(|| format!("old {c}"))
    }
    if on_demand && (!calm || marks != w.drive.d().tree()) {
        for s in story.lock().unwrap().iter().filter(|s| !s.is_empty()) {
            println!("{s}");
        }
        let there = w.drive.d().tree();
        panic!(
            "seed {seed}: settled={calm}\nhere:  {marks:?}\ndrive: {there:?}"
        );
    }
    // Without files on demand, everything is here.
    let mut calm = false;
    for _ in 0..8 {
        let mut e = w.engine();
        e.options.deletes = Deletes::Allow;
        e.options.rules = rules;
        let rep = e.sync().unwrap();
        story.lock().unwrap().push(format!("FINAL {rep:?}"));
        if rep.done.is_empty() && rep.failed.is_empty() {
            calm = true;
            break;
        }
    }
    let (here, there) = (w.tree(), w.drive.d().tree());
    let have: BTreeSet<_> = here.values().flatten().cloned().collect();
    // Edited on Drive between the last check and the upload: see "One gap" in
    // the README. With one file at a time nothing in this test happens in
    // between, so there it must not occur at all.
    let raced: BTreeSet<_> = w
        .drive
        .d()
        .raced
        .iter()
        .map(|t| String::from_utf8(t.clone()).unwrap())
        .collect();
    assert!(
        raced.is_empty() || seed % 3 == 0,
        "seed {seed}: an upload without a check: {raced:?}"
    );
    let lost: Vec<_> = written
        .lock()
        .unwrap()
        .needed
        .iter()
        .filter(|t| !have.contains(*t) && !raced.contains(*t))
        .cloned()
        .collect();
    let temp = here.keys().any(|p| p.contains("gosync-moving"));
    if !calm || here != there || !lost.is_empty() && !ruled || temp {
        for s in story.lock().unwrap().iter().filter(|s| !s.is_empty()) {
            println!("{s}");
        }
        panic!(
            "seed {seed}: settled={calm} lost={lost:?} leftover={temp}\nhere:  \
                {here:?}\ndrive: {there:?}"
        );
    }
    (crashes, outages)
}

/// With a choice of folders in force the passes must also come to an end.
fn settle(
    w: &World,
    picks: &gosync_core::Picks,
    seed: u64,
    story: &Mutex<Vec<String>>,
) {
    for _ in 0..8 {
        let mut e = w.engine();
        e.options.deletes = Deletes::Allow;
        e.options.picks = picks.clone();
        let rep = e.sync().unwrap();
        story.lock().unwrap().push(format!("PICKED {rep:?}"));
        if rep.done.is_empty() && rep.failed.is_empty() {
            return;
        }
    }
    for s in story.lock().unwrap().iter() {
        println!("{s}");
    }
    panic!("seed {seed}: does not settle with {picks:?}");
}

#[test]
fn nothing_is_lost_and_both_sides_agree() {
    let env =
        |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<u64>().ok());
    if let Some(s) = env("GOSYNC_SEED") {
        run(s, s % 2 == 1, false);
        run(s, s % 2 == 1, true);
        return;
    }
    // Mistakes were found with these.
    for seed in [197, 1768, 12276, 14208, 18545] {
        run(seed, false, true);
    }
    let runs = env("GOSYNC_RUNS").unwrap_or(300);
    let first = env("GOSYNC_FIRST").unwrap_or(0);
    let next = std::sync::atomic::AtomicU64::new(first);
    let (c, o) = (
        std::sync::atomic::AtomicUsize::new(0),
        std::sync::atomic::AtomicUsize::new(0),
    );
    use std::sync::atomic::Ordering::Relaxed;
    std::thread::scope(|s| {
        for _ in 0..std::thread::available_parallelism().map_or(4, |n| n.get())
        {
            s.spawn(|| loop {
                let seed = next.fetch_add(1, Relaxed);
                if seed >= first + runs {
                    return;
                }
                for on_demand in [false, true] {
                    let (a, b) = run(seed, seed % 2 == 1, on_demand);
                    c.fetch_add(a, Relaxed);
                    o.fetch_add(b, Relaxed);
                }
            });
        }
    });
    println!(
        "{runs} runs, {} crashes, {} lost connections",
        c.load(Relaxed),
        o.load(Relaxed)
    );
}

/// The path without the names that a conflict has given.
fn plain(path: &str) -> String {
    let mut s = path.to_string();
    while let Some(i) = s.find(" (conflict ") {
        let end = i + s[i..].find(')').unwrap() + 1;
        s.replace_range(i..end, "")
    }
    s
}

/// Changes on both sides while it only downloads. Then Drive must become
/// exactly what the list has said, no more and no less.
fn switch(seed: u64) -> usize {
    use gosync_core::{BothChanged::*, OneSide::*};
    let mut r = Rng(seed);
    let rules = Rules {
        both_changed: [KeepBoth, Newest, Drive, Here][r.below(4)],
        deleted_here: [DeleteToo, BringBack][r.below(2)],
        deleted_on_drive: [DeleteToo, BringBack][r.below(2)],
    };
    let (w, mut wr) = (World::new(), Written::default());
    let mut story = vec![format!("{rules:?}")];
    for _ in 0..12 {
        story.push(drive_op(&mut w.drive.d(), &mut r, &mut wr, false));
    }
    let picks = if seed % 2 == 1 {
        choose(&w.drive.d(), &mut r)
    } else {
        Default::default()
    };
    story.push(format!("{picks:?}"));
    let calm = |mode, w: &World, story: &mut Vec<String>| {
        for _ in 0..8 {
            let mut e = w.engine();
            e.options.deletes = Deletes::Allow;
            (e.options.rules, e.options.mode) = (rules, mode);
            e.options.picks = picks.clone();
            let rep = e.sync().unwrap();
            story.push(format!("{mode:?} {rep:?}"));
            if rep.done.is_empty() && rep.failed.is_empty() {
                return;
            }
        }
        panic!("seed {seed}: does not settle {story:#?}")
    };
    calm(Mode::TwoWay, &w, &mut story);
    for _ in 0..1 + r.below(3) {
        for _ in 0..r.below(9) {
            story.push(if r.one_in(3) {
                drive_op(&mut w.drive.d(), &mut r, &mut wr, false)
            } else {
                local_op(&w.folder(), &mut r, &mut wr, &w.drive.d())
            });
        }
        calm(Mode::DownloadOnly, &w, &mut story);
    }
    let writes = w.drive.d().writes;
    let mut want = w.drive.d().tree();
    let mut e = w.engine();
    e.options.rules = rules;
    e.options.picks = picks.clone();
    e.options.mode = Mode::DownloadOnly;
    let list = e.unsent().unwrap();
    assert_eq!(unsent::number(&list), unsent::number(&e.unsent().unwrap()));
    assert_eq!(
        w.drive.d().writes,
        writes,
        "seed {seed}: something was sent"
    );
    drop(e);
    story.push(format!("LIST {list:#?}"));
    let here = w.tree();
    // First what was moved: the other paths are the ones after that.
    for u in list.iter().filter(|u| u.what == Sends::Moved) {
        let from = u.from.as_ref().unwrap();
        want = want
            .into_iter()
            .map(|(p, text)| match p.strip_prefix(from.as_str()) {
                Some(rest) if rest.is_empty() || rest.starts_with('/') => {
                    (format!("{}{rest}", u.path), text)
                }
                _ => (p, text),
            })
            .collect();
    }
    // Sometimes it is killed in the middle of sending.
    let killed = r.one_in(2);
    if killed {
        let mut left = r.below(12);
        let mut e = w.engine();
        e.options.deletes = Deletes::Allow;
        (e.options.rules, e.options.picks) = (rules, picks.clone());
        e.crash = Some(Box::new(move || {
            left = left.saturating_sub(1);
            left == 0
        }));
        story.push(format!("KILLED {:?}", e.sync()));
    }
    calm(Mode::TwoWay, &w, &mut story);
    let got = w.drive.d().tree();
    for u in &list {
        match u.what {
            Sends::Moved => {}
            Sends::Deleted => {
                want.remove(&u.path);
            }
            _ => {
                // The list has the name that it will get. If it was moved on
                // Drive too, it still has another one here.
                let sum = |t: &Option<String>| {
                    let text = t.as_deref().unwrap_or_default();
                    let kind = w.drive.d().sums();
                    gosync_core::sum::of_data(text.as_bytes(), kind).sum
                };
                let text = here
                    .get(&u.path)
                    .or_else(|| {
                        here.values()
                            .find(|t| gosync_core::sum::same(&sum(t), &u.md5))
                    })
                    .unwrap_or_else(|| {
                        panic!("seed {seed}: {u:?} is not here {story:#?}")
                    });
                // Drive has another one there, so this one, or a folder above
                // it, gets a new name.
                let name = got
                    .iter()
                    .filter(|_| u.conflict && got.get(&u.path) != Some(text))
                    .find(|(p, t)| *t == text && plain(p) == u.path)
                    .map_or(&u.path, |(p, _)| p);
                want.insert(name.clone(), text.clone());
            }
        }
    }
    // Folders come and go with their files, except for the empty ones.
    let files = |t: &std::collections::BTreeMap<String, Option<String>>| {
        let mut t = t.clone();
        t.retain(|_, text| text.is_some());
        t
    };
    let mut got = got;
    if killed {
        // Killed after a move, but before that was noted: what it was in sync
        // with is unknown then, so both versions are kept. One more copy is
        // fine, a missing file never.
        got.retain(|p, _| want.contains_key(p) || !p.contains(" (conflict "))
    }
    let empty = list.iter().filter(|u| u.what == Sends::Folder);
    if files(&got) != files(&want)
        || !empty.clone().all(|u| got.contains_key(&u.path))
        || (list.is_empty() && w.drive.d().writes != writes)
    {
        for s in &story {
            println!("{s}")
        }
        panic!("seed {seed}\nsaid:  {want:?}\nDrive: {got:?}")
    }
    list.len()
}

#[test]
fn the_list_of_changes_is_what_drive_gets() {
    let env =
        |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<u64>().ok());
    if let Some(s) = env("GOSYNC_SEED") {
        switch(s);
        return;
    }
    let (first, runs) = (
        env("GOSYNC_FIRST").unwrap_or(0),
        env("GOSYNC_RUNS").unwrap_or(300),
    );
    // Once this test itself was wrong with this one.
    switch(21478);
    let next = std::sync::atomic::AtomicU64::new(first);
    let all = std::sync::atomic::AtomicUsize::new(0);
    use std::sync::atomic::Ordering::Relaxed;
    std::thread::scope(|s| {
        for _ in 0..std::thread::available_parallelism().map_or(4, |n| n.get())
        {
            s.spawn(|| loop {
                let seed = next.fetch_add(1, Relaxed);
                if seed >= first + runs {
                    return;
                }
                all.fetch_add(switch(seed), Relaxed);
            });
        }
    });
    println!("{runs} runs, {} changes", all.load(Relaxed));
}
