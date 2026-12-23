//! Random edits on both sides, with crashes, lost connections and edits in
//! the middle of a pass. Afterwards both sides must match, and nothing the
//! user wrote and did not delete or replace may be missing.
//!
//! GOSYNC_RUNS sets the number of runs, GOSYNC_FIRST the first seed, and
//! GOSYNC_SEED repeats a single one.
mod common;
use common::*;
use gosync_core::{Deletes, Kind, RemoteError, SyncError};
use std::collections::BTreeSet;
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

/// What a person might do in the local folder.
fn local_op(root: &Path, r: &mut Rng, w: &mut Written) -> String {
    let t = tree(root);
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
            fs::write(rel(root, f), w.new_text(r)).unwrap();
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

fn run(seed: u64) -> (usize, usize) {
    let mut r = Rng(seed);
    let w = World::new();
    let written = Arc::new(Mutex::new(Written::default()));
    let story = Arc::new(Mutex::new(Vec::<String>::new()));
    let (mut crashes, mut outages) = (0, 0);
    for _ in 0..3 + r.below(6) {
        for _ in 0..r.below(7) {
            let mut wr = written.lock().unwrap();
            let s = if r.one_in(2) {
                local_op(&w.folder(), &mut r, &mut wr)
            } else {
                drive_op(&mut w.drive.d(), &mut r, &mut wr, false)
            };
            story.lock().unwrap().push(s);
        }
        let mut e = w.engine();
        e.options.deletes = Deletes::Allow;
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
                let s = if r2.one_in(3) {
                    drive_op(&mut dr.d(), &mut r2, &mut wr, true)
                } else {
                    local_op(&root, &mut r2, &mut wr)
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
    }
    let mut calm = false;
    for _ in 0..8 {
        let mut e = w.engine();
        e.options.deletes = Deletes::Allow;
        let rep = e.sync().unwrap();
        story.lock().unwrap().push(format!("FINAL {rep:?}"));
        if rep.done.is_empty() && rep.failed.is_empty() {
            calm = true;
            break;
        }
    }
    let (here, there) = (w.tree(), w.drive.d().tree());
    let have: BTreeSet<_> = here.values().flatten().cloned().collect();
    let lost: Vec<_> = written
        .lock()
        .unwrap()
        .needed
        .iter()
        .filter(|t| !have.contains(*t))
        .cloned()
        .collect();
    let temp = here.keys().any(|p| p.contains("gosync-moving"));
    if !calm || here != there || !lost.is_empty() || temp {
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

#[test]
fn nothing_is_lost_and_both_sides_agree() {
    let env =
        |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<u64>().ok());
    if let Some(s) = env("GOSYNC_SEED") {
        run(s);
        return;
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
                let (a, b) = run(seed);
                c.fetch_add(a, Relaxed);
                o.fetch_add(b, Relaxed);
            });
        }
    });
    println!(
        "{runs} runs, {} crashes, {} lost connections",
        c.load(Relaxed),
        o.load(Relaxed)
    );
}
