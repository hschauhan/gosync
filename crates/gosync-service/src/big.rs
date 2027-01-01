// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Many files, and everything that can happen to them. gosyncd runs as a
//! process of its own, and syncs with a pretend Google on this computer.
//!
//! It takes minutes, so it only runs when it is asked for:
//!   cargo test --release -p gosync-service big::many -- --ignored --nocapture
//!
//! With GOSYNC_CLOUD=onedrive it is a pretend Microsoft instead.
//!
//! GOSYNC_FILES sets the number of files. The processor is given a rest when
//! it gets hot, where the system tells its temperature.

use crate::cloud::Cloud;
use crate::link::call;
use crate::server::{self, all_stuff};
use crate::server_onedrive as microsoft;
use crate::settings::{Access, Env, Settings, SignedIn};
use gosync_core::pretend::{Fake, Sum};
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

/// The pretend cloud that this run is with.
pub(crate) struct Server {
    pub drive: Fake,
    pub at: String,
    side: Side,
}

enum Side {
    Google(server::Server),
    Microsoft(microsoft::Server),
}

/// Whether this run is with OneDrive.
pub(crate) fn onedrive() -> bool {
    std::env::var("GOSYNC_CLOUD").is_ok_and(|c| c == "onedrive")
}

impl Server {
    fn start() -> Server {
        if onedrive() {
            let s = microsoft::Server::start();
            // It can be killed before it has saved the newest one.
            s.state.lock().unwrap().old_tokens = true;
            Server {
                drive: s.drive.clone(),
                at: s.at.clone(),
                side: Side::Microsoft(s),
            }
        } else {
            let s = server::Server::start();
            Server {
                drive: s.drive.clone(),
                at: s.at.clone(),
                side: Side::Google(s),
            }
        }
    }

    /// So many items on one page of a list.
    fn page(&self, n: usize) {
        match &self.side {
            Side::Google(s) => s.state.lock().unwrap().page = n,
            Side::Microsoft(s) => s.state.lock().unwrap().page = n,
        }
    }

    /// One in `n` requests goes wrong. 0: none.
    fn trouble(&self, n: u64) {
        match &self.side {
            Side::Google(s) => s.state.lock().unwrap().trouble = n,
            Side::Microsoft(s) => s.state.lock().unwrap().trouble = n,
        }
    }

    /// The requests since the last call.
    fn hits(&self) -> Vec<String> {
        use std::mem::take;
        match &self.side {
            Side::Google(s) => take(&mut s.state.lock().unwrap().hits),
            Side::Microsoft(s) => take(&mut s.state.lock().unwrap().hits),
        }
    }
}

fn env(dir: &Path, at: &str) -> Env {
    let e = Env {
        cloud: Cloud::Google,
        google: Endpoints {
            consent: format!("{at}/consent"),
            token: format!("{at}/token"),
            revoke: format!("{at}/revoke"),
            api: format!("{at}/drive/v3"),
            upload: format!("{at}/upload/drive/v3"),
        },
        microsoft: gosync_onedrive::Endpoints {
            consent: format!("{at}/consent"),
            token: format!("{at}/token"),
            api: format!("{at}/v1.0"),
        },
        app: None,
        open: Arc::new(|_| {}),
        open_in: Arc::new(|_, _| false),
        browsers: vec![],
        config: dir.join("config"),
        data: dir.join("data"),
        folder: dir.join("Google Drive"),
        downloads: None,
    };
    e.of(if onedrive() {
        Cloud::OneDrive
    } else {
        Cloud::Google
    })
}

/// Signed in and ready, both ways.
pub(crate) fn set_up(e: &Env) {
    let account = if e.cloud == Cloud::OneDrive {
        Access::OneDrive(gosync_onedrive::Account {
            app: gosync_onedrive::AppId("x".into()),
            refresh_token: "refresh-0".into(),
        })
    } else {
        Access::Google(Account {
            key: ClientKey {
                id: "x".into(),
                secret: None,
            },
            refresh_token: "refresh-1".into(),
        })
    };
    e.save_account(&SignedIn {
        account,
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
    let mut e = env(&dir, &at);
    if let Ok(two) = std::env::var("GOSYNC_BIG_TWO") {
        e.microsoft = env(&dir, &two).microsoft
    }
    crate::daemon::run(&e, false, &AtomicBool::new(false), |_| {}).unwrap()
}

pub(crate) struct World {
    pub s: Server,
    pub e: Env,
    dir: tempfile::TempDir,
    pub run: Option<Child>,
    /// Where a pretend Microsoft is, beside the Google.
    pub two: Option<String>,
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
    pub fn start(&mut self) {
        self.start_with(std::env::current_exe().unwrap().as_os_str())
    }

    /// The test program of another version.
    pub fn start_with(&mut self, program: &std::ffi::OsStr) {
        let two = self.two.iter().map(|at| ("GOSYNC_BIG_TWO", at));
        let c = Command::new(program)
            .envs(two)
            .args(["big::child", "--exact", "--ignored", "--nocapture"])
            .env("GOSYNC_BIG_AT", &self.s.at)
            .env("GOSYNC_BIG_DIR", self.dir.path())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        self.run = Some(c)
    }

    /// Without a warning, as in a power failure.
    pub fn kill(&mut self) {
        if let Some(mut c) = self.run.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    pub fn at(&self, p: &str) -> PathBuf {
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

    pub fn status(&self) -> Value {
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

/// Those that the cloud takes.
fn odd() -> impl Iterator<Item = &'static &'static str> {
    let bad = if onedrive() { "\"*:<>?/\\|" } else { "" };
    ODD.iter().filter(move |n| !n.contains(|c| bad.contains(c)))
}

#[test]
#[ignore]
fn many() {
    let n = std::env::var("GOSYNC_FILES")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(10_000);
    let s = Server::start();
    s.page(1000);
    let dir = tempfile::tempdir().unwrap();
    let e = env(dir.path(), &s.at);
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
        let up = d.mkdir("root", "odd");
        for name in odd() {
            d.add(&up, name, name);
        }
        d.add(&up, "empty", "");
        d.add(&up, &"long".repeat(60), "a long name");
        d.mkdir(&up, "empty folder");
    }
    set_up(&e);
    fs::create_dir(&e.folder).unwrap();
    let mut w = World {
        s,
        e,
        dir,
        run: None,
        two: None,
        patience: 45 + n as u64 / 40,
    };

    println!("{n} files");
    w.start();
    let t = w.settle("first sync");
    assert_eq!(w.s.drive.d().writes, 0, "nothing was changed here");
    // Whether it is counted at all: a check that cannot fail is none.
    let all: usize = t.values().flatten().map(String::len).sum();
    assert!(w.s.drive.d().sent >= all, "downloads are not counted");
    assert!(odd().all(|o| t.contains_key(&format!("odd/{o}"))));

    let (_, a) = w.used();
    std::thread::sleep(Duration::from_secs(10));
    let (mb, b) = w.used();
    println!(
        "idle: {:.1} % of one processor core, {mb} MB",
        (b - a) * 10.0
    );

    // All files are there, but the record is not.
    w.kill();
    let who = w.e.load_account().unwrap();
    fs::remove_file(w.e.record_of(&who)).unwrap();
    let sent = w.s.drive.d().sent;
    w.s.hits();
    w.start();
    w.settle("the same files are there already");
    // The uploads of Google and of Microsoft.
    let again = |h: &String| {
        let all = ["/upload/", "/session/", "UploadSession", "PUT "];
        all.iter().any(|u| h.contains(u))
    };
    assert!(!w.s.hits().iter().any(again));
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
    w.s.trouble(7);
    for i in (5..n).step_by(step * 3) {
        let p = path(i);
        if w.at(&p).exists() {
            w.write(&p, &format!("{} in trouble", texts[i]))
        }
    }
    w.settle("one of seven requests goes wrong");
    w.s.trouble(0);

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

pub(crate) fn world(dir: tempfile::TempDir) -> World {
    let s = Server::start();
    let e = env(dir.path(), &s.at);
    set_up(&e);
    fs::create_dir(&e.folder).unwrap();
    World {
        s,
        e,
        dir,
        run: None,
        two: None,
        patience: 60,
    }
}

impl World {
    /// Puts a huge file on Drive.
    fn huge(&self, name: &str, size: u64) -> String {
        let mut sum = Sum::default();
        all_stuff(0, size, |b| {
            sum.add(b);
            true
        });
        let mut d = self.s.drive.d();
        let id = d.add("root", name, "");
        let f = &mut d.items.get_mut(&id).unwrap().0;
        (f.size, f.md5) = (size, Some(sum.text()));
        drop(d);
        let Side::Google(s) = &self.s.side else {
            panic!("the pretend Microsoft has no huge files")
        };
        s.state.lock().unwrap().huge.insert(id.clone(), size);
        id
    }

    fn until(&mut self, what: &str, secs: u64, ok: impl Fn(&World) -> bool) {
        let begin = Instant::now();
        let mut most = 0;
        while !ok(self) {
            assert!(
                begin.elapsed().as_secs() < secs,
                "waited too long: {what}\n{}",
                self.status()
            );
            std::thread::sleep(Duration::from_millis(300));
            self.rest();
            most = most.max(self.used().0);
        }
        assert!(most < 300, "{what}: {most} MB of memory");
        let secs = begin.elapsed().as_secs();
        println!("{what}: {secs} s, up to {most} MB of memory")
    }
}

/// One file that is larger than the memory, down and up, and gosyncd is killed
/// in the middle of both. GOSYNC_HUGE sets the size. It needs that much room.
///   cargo test --release -p gosync-service big::huge -- --ignored --nocapture
#[test]
#[ignore]
fn huge() {
    let size = std::env::var("GOSYNC_HUGE")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(20_000_012_345u64);
    let mut w = world(tempfile::tempdir().unwrap());
    let id = w.huge("film.bin", size);
    println!("one file of {size} bytes");
    w.start();
    w.until("a third of it", 600, |w| {
        w.s.drive.d().sent as u64 > size / 3
    });
    assert!(!w.at("film.bin").exists(), "it shows before it is complete");
    w.kill();
    let before = w.s.drive.d().sent as u64;
    w.start();
    w.until("the rest", 1200, |w| w.at("film.bin").exists());
    let twice = (w.s.drive.d().sent as u64).saturating_sub(size);
    println!("killed after {before} bytes, {twice} came twice");
    assert!(twice < size / 10, "it began anew");
    let same = |p: &Path| {
        let mut f = fs::File::open(p).unwrap();
        let mut buf = vec![];
        let mut good = f.metadata().unwrap().len() == size;
        all_stuff(0, size, |b| {
            buf.resize(b.len(), 0);
            good = good
                && std::io::Read::read_exact(&mut f, &mut buf).is_ok()
                && buf == b;
            good
        });
        good
    };
    assert!(same(&w.at("film.bin")), "it is not the same");
    assert_eq!(w.s.drive.d().writes, 0, "nothing was changed here");

    // The same way back, under a new name, and without the old one on Drive.
    w.until("idle", 600, |w| w.status()["state"] == "idle");
    w.kill();
    fs::rename(w.at("film.bin"), w.dir.path().join("film.bin")).unwrap();
    w.start();
    w.until("deleted here, in the trash there", 60, |w| {
        let _ = call(&w.e, &["sync"]);
        w.s.drive.d().in_trash(&id)
    });
    fs::rename(w.dir.path().join("film.bin"), w.at("back.bin")).unwrap();
    let moved = |w: &World| {
        let s = w.status();
        let all = s["active"].as_array().cloned().unwrap_or_default();
        all.iter().filter_map(|t| t["moved"].as_u64()).max()
    };
    w.until("a third of it goes up", 900, |w| {
        moved(w).is_some_and(|n| n > size / 3)
    });
    w.kill();
    w.start();
    let there = |w: &World| {
        let d = w.s.drive.d();
        d.live().into_iter().find(|f| f.name == "back.bin")
    };
    w.until("all of it", 1800, |w| there(w).is_some());
    let (new, old) = (there(&w).unwrap(), w.s.drive.d().items[&id].0.clone());
    assert_eq!((new.size, new.md5), (size, old.md5));
    assert!(same(&w.at("back.bin")), "it was changed here");
    assert_eq!(w.s.drive.d().live().len(), 1, "it is there only once")
}

/// Leaves not one byte on the disk.
fn fill(w: &World) {
    let mut f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(w.dir.path().join("ballast"))
        .unwrap();
    for size in [1 << 20, 4096, 512, 1] {
        let b = vec![b'b'; size];
        while std::io::Write::write_all(&mut f, &b).is_ok() {}
    }
    let left = fs::write(w.dir.path().join("probe"), vec![0; 65536]);
    assert!(left.is_err(), "the disk is not full")
}

/// It ends properly, the disk gets full, and it starts again. When there is
/// room, it goes on by itself.
///   cargo test --release -p gosync-service full_start -- --ignored --nocapture
#[test]
#[ignore]
fn full_start() {
    let at = std::env::var_os("GOSYNC_SMALL").expect("GOSYNC_SMALL");
    let mut w = world(tempfile::tempdir_in(at).unwrap());
    w.s.drive.d().add("root", "a.txt", "one");
    w.start();
    w.until("the first file", 60, |w| w.status()["state"] == "idle");
    let _ = call(&w.e, &["quit"]);
    let mut c = w.run.take().unwrap();
    assert!(c.wait().unwrap().success(), "it did not end properly");
    fill(&w);
    w.s.drive.d().add("root", "b.txt", "two");
    w.start();
    w.until("it says so", 60, |w| w.status()["state"] == "stuck");
    println!("{}", w.status()["detail"]);
    std::thread::sleep(Duration::from_secs(3));
    let _ = w.used(); // it is still there
    fs::remove_file(w.dir.path().join("ballast")).unwrap();
    let _ = fs::remove_file(w.dir.path().join("probe"));
    // Nobody asks for it.
    w.until("room again", 60, |w| w.at("b.txt").exists());
}

/// Everything on a disk that gets full: the files, the settings and what
/// GoSync knows. GOSYNC_SMALL is a folder on a disk of 600 to 900 MB.
///   cargo test --release -p gosync-service big::full -- --ignored --nocapture
#[test]
#[ignore]
fn full() {
    let at = std::env::var_os("GOSYNC_SMALL").expect("GOSYNC_SMALL");
    let mut w = world(tempfile::tempdir_in(at).unwrap());
    let old = |i: usize| format!("{i}: the first text {}", "x".repeat(i * 97));
    let new = |i: usize| format!("{i}: the new text {}", "y".repeat(i * 151));
    let ids: Vec<String> = (0..40)
        .map(|i| w.s.drive.d().add("root", &format!("{i}.txt"), &old(i)))
        .collect();
    let big = w.huge("big.bin", 400_000_000);
    w.start();
    let small = |w: &World| (0..40).all(|i| w.at(&format!("{i}.txt")).exists());
    w.until("the small ones", 60, small);
    w.until("it says why", 60, |w| {
        let _ = call(&w.e, &["sync"]);
        w.status().to_string().contains("not enough free space")
    });
    assert!(!w.at("big.bin").exists());

    // Somebody else fills the disk to the last byte.
    let ballast = w.dir.path().join("ballast");
    fill(&w);
    {
        let mut d = w.s.drive.d();
        for (i, id) in ids.iter().enumerate().take(20) {
            d.edit(id, new(i).as_bytes());
        }
        for i in 40..60 {
            d.add("root", &format!("{i}.txt"), &new(i));
        }
        d.trash_it(&ids[20]);
        d.mv(&ids[21], "root", "renamed.txt");
    }
    fs::remove_file(w.at("22.txt")).unwrap();
    // It may give up, and is started again, as by the system.
    let mut ends = 0;
    for round in 0..40 {
        std::thread::sleep(Duration::from_millis(500));
        if round % 10 == 9 {
            w.kill()
        }
        let run = w.run.as_mut().map(|c| c.try_wait().unwrap());
        if !matches!(run, Some(None)) {
            ends += (round % 10 != 9) as usize;
            w.start()
        }
        let _ = call(&w.e, &["sync"]);
        if round % 4 == 0 {
            fill(&w)
        }
        // What is here is always whole: the old one, or the new one.
        for i in 0..60 {
            let Ok(t) = fs::read_to_string(w.at(&format!("{i}.txt"))) else {
                continue;
            };
            assert!(t == old(i) || t == new(i), "{i}.txt is damaged: {t:?}");
        }
    }
    println!("full for 20 s, ended by itself {ends} times");
    // It starts on a full disk.
    w.kill();
    fill(&w);
    w.start();
    std::thread::sleep(Duration::from_secs(3));
    let _ = w.used(); // it is still there
    println!("started on a full disk: {}", w.status()["detail"]);
    for i in (0..60).filter(|i| ![20, 21, 22].contains(i)) {
        let there = w.at(&format!("{i}.txt")).exists();
        assert!(there || i >= 40, "{i}.txt is gone here");
        let d = w.s.drive.d();
        let live = d.live().iter().any(|f| f.name == format!("{i}.txt"));
        assert!(live, "{i}.txt is gone on Drive")
    }

    // Room again.
    fs::remove_file(&ballast).unwrap();
    let _ = fs::remove_file(w.dir.path().join("probe"));
    w.s.drive.d().trash_it(&big);
    let t = w.settle("room again");
    for i in (0..60).filter(|i| ![20, 21, 22].contains(i)) {
        let text = if (20..40).contains(&i) {
            old(i)
        } else {
            new(i)
        };
        assert_eq!(t[&format!("{i}.txt")], Some(text));
    }
    assert_eq!(t["renamed.txt"], Some(old(21)));
    assert!(!t.contains_key("20.txt") && !t.contains_key("22.txt"));
    assert_eq!(t.len(), 58, "nothing more and nothing less")
}
