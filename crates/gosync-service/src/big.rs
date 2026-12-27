// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Many files, and everything that can happen to them. gosyncd runs as a
//! process of its own, and syncs with a pretend Google on this computer.
//!
//! It takes minutes, so it only runs when it is asked for:
//!   cargo test --release -p gosync-service big::many -- --ignored --nocapture
//!
//! GOSYNC_FILES sets the number of files. The processor is given a rest when
//! it gets hot, where the system tells its temperature.

use crate::link::call;
use crate::server::Server;
use crate::settings::{Env, Settings, SignedIn};
use gosync_google::{Account, ClientKey, Endpoints};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// path -> content, or None for a folder
type Tree = BTreeMap<String, Option<String>>;

/// Files for each of the cases.
const EACH: usize = 10;

fn env(dir: &Path, google: Endpoints) -> Env {
    Env {
        google,
        open: Arc::new(|_| {}),
        open_in: Arc::new(|_, _| false),
        browsers: vec![],
        config: dir.join("config"),
        data: dir.join("data"),
        folder: dir.join("Google Drive"),
        downloads: None,
    }
}

/// Not a test: gosyncd, as `World::start` runs it.
#[test]
#[ignore]
fn child() {
    let Some(at) = std::env::var_os("GOSYNC_BIG_AT") else {
        return;
    };
    let at = at.into_string().unwrap();
    let dir = PathBuf::from(std::env::var_os("GOSYNC_BIG_DIR").unwrap());
    let google = Endpoints {
        consent: format!("{at}/consent"),
        token: format!("{at}/token"),
        revoke: format!("{at}/revoke"),
        api: format!("{at}/drive/v3"),
        upload: format!("{at}/upload/drive/v3"),
    };
    let e = env(&dir, google);
    crate::daemon::run(&e, false, &AtomicBool::new(false), |_| {}).unwrap()
}

struct World {
    s: Server,
    e: Env,
    dir: tempfile::TempDir,
    run: Option<Child>,
    /// Seconds until a sync counts as stuck.
    patience: u64,
}

impl Drop for World {
    fn drop(&mut self) {
        self.kill()
    }
}

/// The temperature of the processor, if the system tells it.
fn heat() -> Option<f64> {
    let o = Command::new("sysctl")
        .args(["-n", "dev.cpu.0.temperature"])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let t = String::from_utf8(o.stdout).ok()?;
    t.trim().trim_end_matches('C').parse().ok()
}

impl World {
    fn start(&mut self) {
        let c = Command::new(std::env::current_exe().unwrap())
            .args(["big::child", "--exact", "--ignored", "--nocapture"])
            .env("GOSYNC_BIG_AT", &self.s.at)
            .env("GOSYNC_BIG_DIR", self.dir.path())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        self.run = Some(c)
    }

    /// Without a warning, as in a power failure.
    fn kill(&mut self) {
        if let Some(mut c) = self.run.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    fn at(&self, p: &str) -> PathBuf {
        self.e.folder.join(p)
    }

    fn write(&self, p: &str, text: &str) {
        fs::create_dir_all(self.at(p).parent().unwrap()).unwrap();
        fs::write(self.at(p), text).unwrap()
    }

    fn mv(&self, from: &str, to: &str) {
        fs::create_dir_all(self.at(to).parent().unwrap()).unwrap();
        fs::rename(self.at(from), self.at(to)).unwrap()
    }

    fn here(&self) -> Tree {
        fn walk(dir: &Path, rel: &str, out: &mut Tree) {
            // It may be gone again: gosyncd is at work.
            for e in fs::read_dir(dir).into_iter().flatten().flatten() {
                let name = e.file_name().into_string().unwrap();
                if rel.is_empty() && name == ".gosync" {
                    continue;
                }
                let p = gosync_core::local::join(rel, &name);
                if e.path().is_dir() {
                    out.insert(p.clone(), None);
                    walk(&e.path(), &p, out)
                } else if let Ok(t) = fs::read_to_string(e.path()) {
                    out.insert(p, Some(t));
                }
            }
        }
        let mut out = Tree::new();
        walk(&self.e.folder, "", &mut out);
        out
    }

    /// path -> ID, for everything on Drive.
    fn ids(&self) -> HashMap<String, String> {
        let d = self.s.drive.d();
        d.live()
            .into_iter()
            .map(|f| (d.path(&f.id), f.id))
            .collect()
    }

    fn status(&self) -> Value {
        call(&self.e, &["status"]).unwrap_or_default()
    }

    /// Memory in MB and seconds of processor time.
    fn used(&mut self) -> (usize, f64) {
        let end = self.run.as_mut().unwrap().try_wait().unwrap();
        assert!(end.is_none(), "gosyncd has ended by itself: {end:?}");
        let pid = self.run.as_ref().unwrap().id().to_string();
        let o = Command::new("ps")
            .args(["-o", "rss=", "-o", "time=", "-p", &pid])
            .output()
            .unwrap();
        let t = String::from_utf8(o.stdout).unwrap();
        let (rss, time) = t.trim().split_once(char::is_whitespace).unwrap();
        let secs = time
            .trim()
            .split(':')
            .fold(0.0, |s, p| s * 60.0 + p.parse::<f64>().unwrap_or(0.0));
        (rss.parse::<usize>().unwrap() / 1024, secs)
    }

    /// Lets the processor cool down.
    fn rest(&self) {
        if heat().is_none_or(|t| t < 80.0) {
            return;
        }
        let pid = self.run.as_ref().map(|c| c.id() as i32);
        let signal = |s| {
            if let Some(p) = pid {
                // SAFETY: a signal to our own child, which was not waited for.
                unsafe { libc::kill(p, s) };
            }
        };
        signal(libc::SIGSTOP);
        let begin = Instant::now();
        while heat().is_some_and(|t| t > 68.0) && begin.elapsed().as_secs() < 90
        {
            std::thread::sleep(Duration::from_secs(1))
        }
        signal(libc::SIGCONT);
        println!("    ({} s to cool down)", begin.elapsed().as_secs())
    }

    /// Waits until both sides are the same and nothing is left to do.
    fn settle(&mut self, what: &str) -> Tree {
        let begin = Instant::now();
        let (mut calm, mut most) = (0, 0);
        loop {
            std::thread::sleep(Duration::from_millis(500));
            self.rest();
            most = most.max(self.used().0);
            let s = self.status();
            if s["state"] == "idle" {
                let _ = call(&self.e, &["sync"]);
                std::thread::sleep(Duration::from_millis(1500));
                let here = self.here();
                let same = here == self.s.drive.d().tree();
                calm = if same && self.status()["state"] == "idle" {
                    calm + 1
                } else {
                    0
                };
                if calm == 2 {
                    println!(
                        "{what}: {} s, up to {most} MB, processor {:.1} s",
                        begin.elapsed().as_secs(),
                        self.used().1
                    );
                    return here;
                }
            }
            if begin.elapsed().as_secs() > self.patience {
                let (h, d) = (self.here(), self.s.drive.d().tree());
                let only = |a: &Tree, b: &Tree| {
                    let x = a.iter().filter(|(p, t)| b.get(*p) != Some(t));
                    x.map(|(p, _)| p.clone()).take(20).collect::<Vec<_>>()
                };
                panic!(
                    "{what}: does not settle\n{s}\nhere: {:?}\nDrive: {:?}",
                    only(&h, &d),
                    only(&d, &h)
                )
            }
        }
    }
}

/// What the cases look like at the beginning.
fn first(case: &str, i: usize) -> String {
    format!("{case} {i}: the first text")
}

const CASES: &[&str] = &[
    "moved here",
    "moved on Drive",
    "edited here",
    "edited on Drive",
    "edited on both",
    "edited the same on both",
    "renamed on Drive, edited here",
    "renamed here, edited on Drive",
    "renamed on both",
    "moved on both",
    "deleted on Drive",
    "deleted here",
    "deleted on both",
    "deleted on Drive, edited here",
    "deleted here, edited on Drive",
    "deleted on Drive, renamed here",
    "deleted here, renamed on Drive",
    "deleted here and made again",
    "names swapped here",
    "names swapped on Drive",
    "large and small letters",
    "touched, not changed",
    "folder renamed on Drive, new file here",
    "folder moved here, edited on Drive",
    "folder deleted on Drive, edited here",
    "file became a folder here",
];

/// Changes both sides while gosyncd is not running, so that it finds all of it
/// at once.
fn change(w: &World, ids: &HashMap<String, String>) {
    for c in CASES {
        for i in 0..EACH {
            let (a, b) = (format!("{c}/from/{i}.txt"), format!("{c}/to/{i}"));
            let other = format!("{c}/to/{i} other");
            let id = &ids[&a];
            let (mine, theirs) =
                (format!("{c} {i}: mine"), format!("{c} {i}: theirs"));
            let edit = |t: &str| w.write(&a, t);
            let del = || fs::remove_file(w.at(&a)).unwrap();
            let mut d = w.s.drive.d();
            let to = &ids[&format!("{c}/to")];
            let from = &ids[&format!("{c}/from")];
            let name = i.to_string();
            match *c {
                "moved here" => w.mv(&a, &b),
                "moved on Drive" => drop(d.mv(id, to, &name)),
                "edited here" => edit(&mine),
                "edited on Drive" => drop(d.edit(id, theirs.as_bytes())),
                "edited on both" => {
                    edit(&mine);
                    d.edit(id, theirs.as_bytes());
                }
                "edited the same on both" => {
                    edit(&mine);
                    d.edit(id, mine.as_bytes());
                }
                "renamed on Drive, edited here" => {
                    edit(&mine);
                    d.mv(id, to, &name);
                }
                "renamed here, edited on Drive" => {
                    w.mv(&a, &b);
                    d.edit(id, theirs.as_bytes());
                }
                "renamed on both" | "moved on both" => {
                    w.mv(&a, &b);
                    d.mv(id, to, &format!("{i} other"));
                }
                "deleted on Drive" => drop(d.trash_it(id)),
                "deleted here" => del(),
                "deleted on both" => {
                    del();
                    d.trash_it(id);
                }
                "deleted on Drive, edited here" => {
                    edit(&mine);
                    d.trash_it(id);
                }
                "deleted here, edited on Drive" => {
                    del();
                    d.edit(id, theirs.as_bytes());
                }
                "deleted on Drive, renamed here" => {
                    w.mv(&a, &b);
                    d.trash_it(id);
                }
                "deleted here, renamed on Drive" => {
                    del();
                    d.mv(id, to, &name);
                }
                "deleted here and made again" => {
                    del();
                    edit(&mine)
                }
                "names swapped here" if i % 2 == 0 => {
                    let next = format!("{c}/from/{}.txt", i + 1);
                    w.mv(&a, &other);
                    w.mv(&next, &a);
                    w.mv(&other, &next)
                }
                "names swapped on Drive" if i % 2 == 0 => {
                    let next = &ids[&format!("{c}/from/{}.txt", i + 1)];
                    d.mv(id, from, "for a moment");
                    d.mv(next, from, &format!("{i}.txt"));
                    d.mv(id, from, &format!("{}.txt", i + 1));
                }
                "large and small letters" => {
                    w.mv(&a, &format!("{c}/from/{i}.TXT"))
                }
                "touched, not changed" => edit(&first(c, i)),
                "folder renamed on Drive, new file here" => {
                    w.write(&format!("{c}/from/new {i}"), &mine);
                    if i == 0 {
                        d.mv(from, &ids[*c], "renamed");
                    }
                }
                "folder moved here, edited on Drive" => {
                    if i == 0 {
                        w.mv(&format!("{c}/from"), &format!("{c}/to/moved"))
                    }
                    d.edit(id, theirs.as_bytes());
                }
                "folder deleted on Drive, edited here" => {
                    if i == 0 {
                        edit(&mine);
                        d.trash_it(from);
                    }
                }
                "file became a folder here" => {
                    del();
                    w.write(&format!("{a}/inside"), &mine)
                }
                _ => {}
            }
        }
    }
}

/// What must have come out of it. Says what is wrong.
fn judge(w: &World, t: &Tree, was: &HashMap<String, String>) -> Vec<String> {
    let mut bad = vec![];
    let now = w.ids();
    let trash = {
        let mut all = String::new();
        let mut open = vec![w.at(".gosync/trash")];
        while let Some(d) = open.pop() {
            for e in fs::read_dir(d).into_iter().flatten().flatten() {
                if e.path().is_dir() {
                    open.push(e.path())
                } else {
                    all += &fs::read_to_string(e.path()).unwrap_or_default();
                    all.push('\n')
                }
            }
        }
        all
    };
    for c in CASES {
        let texts: Vec<&String> = t
            .range(format!("{c}/")..format!("{c}0"))
            .filter_map(|(_, x)| x.as_ref())
            .collect();
        for i in 0..EACH {
            let (a, b) = (format!("{c}/from/{i}.txt"), format!("{c}/to/{i}"));
            let (old, mine, theirs) = (
                first(c, i),
                format!("{c} {i}: mine"),
                format!("{c} {i}: theirs"),
            );
            let is = |p: &str, x: &str| {
                t.get(p).is_some_and(|t| t.as_deref() == Some(x))
            };
            let times = |x: &str| texts.iter().filter(|t| **t == x).count();
            let gone = |p: &str| !t.contains_key(p);
            // Moved, not sent again as a new file.
            let same = |p: &str| now.get(p) == Some(&was[&a]);
            let ok = match *c {
                "moved here" | "moved on Drive" => {
                    gone(&a) && is(&b, &old) && same(&b)
                }
                "edited here" => is(&a, &mine) && same(&a),
                "edited on Drive" => is(&a, &theirs) && same(&a),
                "edited on both" => times(&mine) == 1 && times(&theirs) == 1,
                "edited the same on both" => {
                    is(&a, &mine) && times(&mine) == 1 && same(&a)
                }
                "renamed on Drive, edited here" => {
                    gone(&a) && is(&b, &mine) && same(&b)
                }
                // In doubt nothing is deleted: both versions stay, each under
                // its name.
                "renamed here, edited on Drive" => {
                    is(&a, &theirs) && is(&b, &old) && times(&old) == 1
                }
                "renamed on both" | "moved on both" => {
                    gone(&a)
                        && is(&b, &old)
                        && is(&format!("{b} other"), &old)
                        && times(&old) == 2
                }
                "deleted on Drive" => gone(&a) && trash.contains(&old),
                "deleted here" | "deleted on both" => times(&old) == 0,
                "deleted on Drive, edited here"
                | "deleted here and made again" => is(&a, &mine),
                "deleted here, edited on Drive" => is(&a, &theirs),
                // Either way is right, but not twice, and not half.
                "deleted on Drive, renamed here"
                | "deleted here, renamed on Drive" => {
                    gone(&a) && times(&old) <= 1
                }
                "names swapped here" | "names swapped on Drive" => {
                    is(&a, &first(c, i ^ 1))
                }
                "large and small letters" => {
                    let b = format!("{c}/from/{i}.TXT");
                    gone(&a) && is(&b, &old) && same(&b)
                }
                "touched, not changed" => is(&a, &old) && same(&a),
                "folder renamed on Drive, new file here" => {
                    is(&format!("{c}/renamed/{i}.txt"), &old)
                        && times(&mine) == 1
                }
                "folder moved here, edited on Drive" => {
                    is(&format!("{c}/to/moved/{i}.txt"), &theirs)
                }
                "folder deleted on Drive, edited here" => {
                    if i == 0 {
                        times(&mine) == 1
                    } else {
                        times(&old) == 0 && trash.contains(&old)
                    }
                }
                "file became a folder here" => {
                    is(&format!("{a}/inside"), &mine)
                }
                other => panic!("nobody judges {other}"),
            };
            if !ok {
                if i == 0 {
                    // One of ten is enough to see what came out.
                    let all = t.range(format!("{c}/")..format!("{c}0"));
                    println!("{:#?}", all.collect::<Vec<_>>())
                }
                bad.push(format!("{c}: {i}"))
            }
        }
    }
    bad
}

/// Names that are hard for someone.
const ODD: &[&str] = &[
    "na\u{ef}ve \u{1f600} [x]*.txt",
    "\u{939}\u{93f}\u{928}\u{94d}\u{926}\u{940}.txt",
    ".hidden",
    "two  spaces.txt",
    "it's \"quoted\" & 100%.txt",
    "-rf",
    "a\\b.txt",
    "#1?.txt",
];

#[test]
#[ignore]
fn many() {
    let n = std::env::var("GOSYNC_FILES")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(10_000);
    let s = Server::start();
    s.state.lock().unwrap().page = 1000;
    let dir = tempfile::tempdir().unwrap();
    let e = env(dir.path(), s.endpoints());
    // Twenty in a folder, a hundred folders in another one.
    let texts: Vec<String> = (0..n)
        .map(|i| format!("file {i} {}", "x".repeat(i * 37 % 3000)))
        .collect();
    {
        let mut d = s.drive.d();
        let (mut top, mut sub) = (String::new(), String::new());
        for (i, t) in texts.iter().enumerate() {
            if i % 2000 == 0 {
                top = d.mkdir("root", &format!("part {}", i / 2000))
            }
            if i % 20 == 0 {
                sub = d.mkdir(&top, &format!("folder {}", i / 20))
            }
            d.add(&sub, &format!("{i}.txt"), t);
        }
        for c in CASES {
            let at = d.mkdir("root", c);
            let from = d.mkdir(&at, "from");
            d.mkdir(&at, "to");
            for i in 0..EACH {
                d.add(&from, &format!("{i}.txt"), &first(c, i));
            }
        }
        let odd = d.mkdir("root", "odd");
        for name in ODD {
            d.add(&odd, name, name);
        }
        d.add(&odd, "empty", "");
        d.add(&odd, &"long".repeat(60), "a long name");
        d.mkdir(&odd, "empty folder");
    }
    e.save_account(&SignedIn {
        account: Account {
            key: ClientKey {
                id: "x".into(),
                secret: None,
            },
            refresh_token: "refresh-1".into(),
        },
        email: "test@example.com".into(),
        name: "John Doe".into(),
    })
    .unwrap();
    e.save_settings(&Settings {
        folder: e.folder.clone(),
        two_way: true,
        ready: true,
        ..Default::default()
    })
    .unwrap();
    fs::create_dir(&e.folder).unwrap();
    let mut w = World {
        s,
        e,
        dir,
        run: None,
        patience: 45 + n as u64 / 40,
    };

    println!("{n} files");
    w.start();
    let t = w.settle("first sync");
    assert_eq!(w.s.drive.d().writes, 0, "nothing was changed here");
    // Whether it is counted at all: a check that cannot fail is none.
    let all: usize = t.values().flatten().map(String::len).sum();
    assert!(w.s.drive.d().sent >= all, "downloads are not counted");
    assert!(ODD.iter().all(|o| t.contains_key(&format!("odd/{o}"))));

    let (_, a) = w.used();
    std::thread::sleep(Duration::from_secs(10));
    let (mb, b) = w.used();
    println!(
        "idle: {:.1} % of one processor core, {mb} MB",
        (b - a) * 10.0
    );

    // All files are there, but the record is not.
    w.kill();
    fs::remove_file(w.e.record("test@example.com")).unwrap();
    let sent = w.s.drive.d().sent;
    w.s.state.lock().unwrap().hits.clear();
    w.start();
    w.settle("the same files are there already");
    let again = |h: &String| h.contains("/upload/") || h.contains("/session/");
    assert!(!w.s.state.lock().unwrap().hits.iter().any(again));
    let now = {
        let d = w.s.drive.d();
        (d.writes, d.sent)
    };
    assert_eq!(now, (0, sent), "copied again");

    // Everything that two sides can do to one file.
    w.kill();
    let ids = w.ids();
    change(&w, &ids);
    w.start();
    let t = w.settle("changes on both sides");
    let bad = judge(&w, &t, &ids);
    assert!(bad.is_empty(), "wrong: {bad:#?}");

    // Now while it works, and it is killed again and again. No file is
    // changed twice, so every text has to be there at the end.
    let mut want = texts.clone();
    let step = (n / 1000).max(1);
    let ids = w.ids();
    let path =
        |i: usize| format!("part {}/folder {}/{i}.txt", i / 2000, i / 20);
    // What GoSync has sent and fetched when it is killed.
    let done = |w: &World| {
        let d = w.s.drive.d();
        (d.writes, d.sent)
    };
    let mut hit = 0;
    for round in 0..5 {
        let before = done(&w);
        for i in (round..n).step_by(step * 5) {
            let p = path(i);
            let new = format!("{} again", texts[i]);
            match (i / step / 5) % 4 {
                0 => {
                    w.write(&p, &new);
                    want[i] = new
                }
                1 => {
                    w.s.drive.d().edit(&ids[&p], new.as_bytes());
                    want[i] = new
                }
                2 => w.mv(&p, &format!("moved here/{i}.txt")),
                _ => {
                    let to = &ids[&format!("part {}", i / 2000)];
                    w.s.drive.d().mv(&ids[&p], to, &format!("moved {i}.txt"));
                }
            }
        }
        // Once while it still looks around, and then in the middle of the
        // work, however long a busy computer takes to get there.
        let begin = Instant::now();
        while round > 0 && done(&w) == before {
            assert!(begin.elapsed().as_secs() < w.patience, "it never began");
            std::thread::sleep(Duration::from_millis(5))
        }
        let more = if round == 0 { 700 } else { 60 * round as u64 };
        std::thread::sleep(Duration::from_millis(more));
        w.kill();
        // It had begun, and there was more to do.
        let begun = done(&w) != before;
        hit += (begun && w.here() != w.s.drive.d().tree()) as usize;
        w.start()
    }
    println!("killed in the middle of the work: {hit} of 5 times");
    assert!(hit > 0, "no crash hit anything");
    let t = w.settle("changes while it is killed five times");
    let have: std::collections::HashSet<&str> =
        t.values().flatten().map(String::as_str).collect();
    let lost: Vec<_> = (0..n).filter(|i| !have.contains(&*want[*i])).collect();
    assert!(lost.is_empty(), "lost: {lost:?}");
    let ours: std::collections::HashSet<&str> =
        want.iter().map(String::as_str).collect();
    let files = t.values().flatten().filter(|t| ours.contains(t.as_str()));
    assert_eq!(files.count(), n, "a file is there twice");

    // Google has had enough, and comes back.
    w.s.state.lock().unwrap().trouble = 7;
    for i in (5..n).step_by(step * 3) {
        let p = path(i);
        if w.at(&p).exists() {
            w.write(&p, &format!("{} in trouble", texts[i]))
        }
    }
    w.settle("one of seven requests goes wrong");
    w.s.state.lock().unwrap().trouble = 0;

    // Below a fifth it goes on by itself, above it has to wait for the user.
    let folders = |t: &Tree| -> Vec<(String, usize)> {
        let all = t.iter().filter(|(p, x)| {
            x.is_none() && p.starts_with("part ") && p.contains('/')
        });
        let size =
            |p: &String| t.range(format!("{p}/")..format!("{p}0")).count() + 1;
        all.map(|(p, _)| (p.clone(), size(p))).collect()
    };
    let delete = |w: &World, t: &Tree, share: f64| {
        let (mut gone, most) = (0, t.len() as f64 * share);
        for (p, size) in folders(t) {
            if (gone + size) as f64 > most {
                break;
            }
            fs::remove_dir_all(w.at(&p)).unwrap();
            gone += size
        }
        println!("{gone} of {} deleted here", t.len());
        assert!(gone as f64 > most * 0.8, "too few folders for this test");
        gone
    };
    let t = w.here();
    let gone = delete(&w, &t, 0.15);
    let after = w.settle("a deletion that is not large");
    assert_eq!(after.len(), t.len() - gone);

    delete(&w, &after, 0.3);
    let writes = w.s.drive.d().writes;
    let _ = call(&w.e, &["sync"]);
    let begin = Instant::now();
    while w.status()["waiting_deletions"].as_u64().unwrap_or(0) == 0 {
        assert!(begin.elapsed().as_secs() < 60, "nobody asked");
        std::thread::sleep(Duration::from_millis(300))
    }
    // Not even after a restart.
    w.kill();
    w.start();
    std::thread::sleep(Duration::from_secs(8));
    assert!(w.status()["waiting_deletions"].as_u64().unwrap() > 0);
    assert_eq!(w.s.drive.d().writes, writes, "deleted without asking");
    call(&w.e, &["deletions", "restore"]).unwrap();
    let t = w.settle("all brought back");
    assert!(t == after, "not everything came back")
}
