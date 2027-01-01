// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Files on demand with the real system: gosyncd is a process of its own, shows
//! the folder, and is killed at random moments. The Google is a pretend one.
//!
//! The computer has to allow it, see `demand::Fuse`, so it only runs when it is
//! asked for. GOSYNC_SEED sets where the random moments begin:
//!   GOSYNC_FUSE=1 cargo test -p gosync-service real:: -- --ignored --nocapture

use crate::big::{self, World};
use crate::cloud::Cloud;
use crate::demand::{hidden, is_moved};
use crate::files::Outcome;
use crate::link::{call, Link};
use crate::settings::Env;
use gosync_core::pretend::Drive;
use gosync_core::Kind;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::{Duration, Instant};

const MB: usize = 1024 * 1024;

type Files = BTreeMap<String, Vec<u8>>;

fn bytes(seed: usize, len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| (i / 251 + seed) as u8 ^ (i % 253) as u8)
        .collect()
}

/// What a program sees. An error is a failed test.
fn read(top: &Path) -> Files {
    let (mut out, mut todo) = (Files::new(), vec![String::new()]);
    while let Some(dir) = todo.pop() {
        for e in fs::read_dir(top.join(&dir)).unwrap() {
            let e = e.unwrap();
            let name = e.file_name().into_string().unwrap();
            let p = gosync_core::local::join(&dir, &name);
            if p == gosync_core::local::OWN_DIR {
                // Files come and go there while GoSync works.
            } else if e.file_type().unwrap().is_dir() {
                todo.push(p)
            } else {
                let data = fs::read(e.path())
                    .unwrap_or_else(|e| panic!("cannot read {p}: {e}"));
                out.insert(p, data);
            }
        }
    }
    out
}

fn on_drive(w: &World) -> Files {
    let d = w.s.drive.d();
    d.live()
        .into_iter()
        .filter(|f| f.md5.is_some())
        .map(|f| (d.path(&f.id), d.items[&f.id].1.clone()))
        .collect()
}

fn same(what: &str, a: &Files, b: &Files) {
    let names = |f: &Files| f.keys().cloned().collect::<Vec<_>>();
    assert_eq!(names(a), names(b), "{what}");
    for (p, d) in a {
        assert!(*d == b[p], "{what}: {p} is different")
    }
}

/// Seconds. More for many files.
fn patience() -> u64 {
    let many = std::env::var_os("GOSYNC_MANY");
    if many.is_some() {
        600
    } else {
        60
    }
}

fn until(w: &World, what: &str, ok: impl Fn() -> bool) {
    let begin = Instant::now();
    while !ok() {
        assert!(
            begin.elapsed().as_secs() < patience(),
            "waited too long: {what}\n{}",
            w.status()
        );
        std::thread::sleep(Duration::from_millis(20))
    }
}

fn idle(w: &World) {
    until(w, "it is idle", || w.status()["state"] == "idle")
}

fn shown(w: &World) {
    until(w, "the folder is shown", || {
        fs::read_dir(&w.e.folder).is_ok_and(|mut d| d.next().is_some())
    })
}

fn ask(w: &World, words: &[&str]) -> Value {
    let v = call(&w.e, words).unwrap();
    assert!(v["error"].is_null(), "{words:?}: {v}");
    v
}

/// `fetch`, `keep` or `free`. None: gosyncd was killed meanwhile.
fn files(w: &World, how: &str, path: &str) -> Option<Outcome> {
    let mut l = Link::open(&w.e).ok()?;
    l.patient().ok()?;
    l.ask(&["files", how], json!({"paths": [w.at(path)]}))
        .ok()?;
    loop {
        let mut v = l.next().ok()?;
        // Right after a start, it says so and does nothing.
        if v["error"]
            .as_str()
            .is_some_and(|e| e.contains("just starting"))
        {
            return None;
        }
        assert!(v["error"].is_null(), "{how} {path}: {v}");
        if let Some(d) = v.get_mut("done") {
            return serde_json::from_value(d.take()).ok();
        }
    }
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (z ^ (z >> 31)) % n
    }
}

fn add(d: &mut Drive, up: &str, name: &str, data: &[u8]) {
    let id = d.fresh_id();
    d.put(&id, up, name, Kind::File, data);
}

fn world() -> World {
    let w = big::world(tempfile::tempdir().unwrap());
    {
        let mut d = w.s.drive.d();
        let docs = d.mkdir("root", "docs");
        let deep = d.mkdir(&docs, "deep er");
        for i in 0..40 {
            let data = bytes(i, 1000 * i + 1);
            add(&mut d, &docs, &format!("{i}.bin"), &data);
        }
        add(&mut d, &deep, "नमस्ते.txt", "नमस्ते".as_bytes());
        add(&mut d, "root", "big.bin", &bytes(7, 60 * MB));
        add(&mut d, "root", "empty", b"");
        // GOSYNC_MANY: so many small files more.
        let many = std::env::var("GOSYNC_MANY").ok();
        let many: usize = many.and_then(|n| n.parse().ok()).unwrap_or(0);
        for i in 0..many.div_ceil(200) {
            let up = d.mkdir("root", &format!("many {i}"));
            for j in 0..200 {
                add(&mut d, &up, &format!("{j}.txt"), &bytes(i + j, 90))
            }
        }
    }
    w
}

/// It reads small files whose ending it does not know. They stay on Drive only,
/// until a program opens them.
#[test]
#[ignore = "needs a computer that may show a folder"]
fn a_file_manager_brings_no_small_files() {
    let mut w = world();
    w.start();
    until(&w, "the first sync", || w.status()["state"] == "idle");
    ask(&w, &["on-demand", "on"]);
    shown(&w);
    idle(&w);
    let (one, good) = ("docs/7.bin", bytes(7, 7001));
    let away = || {
        let at = crate::demand::hidden(&w.e.folder).join(one);
        fs::symlink_metadata(at).unwrap().is_symlink()
    };
    let cat = ["/bin/cat", "/usr/bin/cat"].map(Path::new);
    let cat = cat.into_iter().find(|p| p.exists()).unwrap();
    // GoSync knows a file manager by its name.
    let programs = tempfile::tempdir().unwrap();
    let nautilus = programs.path().join("nautilus");
    fs::copy(cat, &nautilus).unwrap();
    let reads = |program: &Path| {
        let mut c = std::process::Command::new(program);
        let out = c.arg(w.at(one)).output().unwrap();
        assert!(out.stdout == good, "{program:?}: {out:?}")
    };
    for _ in 0..3 {
        files(&w, "free", one).unwrap();
        assert!(away(), "it was freed");
        reads(&nautilus);
        std::thread::sleep(Duration::from_millis(500));
        assert!(away(), "only looking at it has brought it here");
        reads(cat);
        until(&w, "the file is here", || !away());
    }
}

/// A file manager that is busy for longer than others may be: it still hears
/// about every file.
#[test]
#[ignore = "needs a computer that may show a folder"]
fn a_slow_file_manager_hears_everything() {
    use std::io::{BufRead, BufReader};
    let mut w = world();
    w.start();
    until(&w, "the first sync", || w.status()["state"] == "idle");
    ask(&w, &["on-demand", "on"]);
    shown(&w);
    // Much more than fits on the way between two programs.
    fs::create_dir(w.at("names")).unwrap();
    let names: std::collections::BTreeSet<_> =
        (0..3000).map(|i| format!("{i:0200}")).collect();
    for n in &names {
        fs::write(w.at("names").join(n), "").unwrap()
    }
    let to = std::os::unix::net::UnixStream::connect(crate::link::socket(&w.e))
        .unwrap();
    to.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    (&to).write_all(b"{\"do\": [\"emblems\"]}\n").unwrap();
    assert_eq!(fs::read_dir(w.at("names")).unwrap().count(), 3000);
    // A limit of 5 seconds ends it after 10: once with half a line sent, and
    // once more.
    std::thread::sleep(Duration::from_secs(14));
    let (mut heard, mut lines) = (
        std::collections::BTreeSet::new(),
        BufReader::new(&to).lines(),
    );
    while !names.is_subset(&heard) {
        let line = lines.next().expect("gosyncd hung up").unwrap();
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        if v["dir"] == serde_json::json!(w.at("names")) {
            let files = v["files"].as_object().unwrap();
            heard.extend(files.keys().cloned())
        }
    }
}

#[test]
#[ignore]
fn a_day_with_files_on_demand() {
    let mut w = world();
    w.start();
    until(&w, "the first sync", || {
        w.status()["state"] == "idle" && w.at("big.bin").exists()
    });
    let all = on_drive(&w);
    same("before", &read(&w.e.folder), &all);

    ask(&w, &["on-demand", "on"]);
    shown(&w);
    same("switched on", &read(&w.e.folder), &all);
    idle(&w);
    let o = files(&w, "free", "").unwrap();
    assert!(o.skipped.is_empty(), "{o:?}");
    println!("{}", o.text);
    let left = crate::demand::marks(&hidden(&w.e.folder)).unwrap().len();
    assert_eq!(left, all.values().filter(|d| !d.is_empty()).count());
    // Sizes are there, and nothing was downloaded for them.
    let sent = w.s.drive.d().sent;
    for (p, d) in &all {
        assert_eq!(fs::metadata(w.at(p)).unwrap().len(), d.len() as u64)
    }
    assert_eq!(w.s.drive.d().sent, sent);
    // Nor for a program that only draws small pictures of the files, until the
    // file is here for another reason.
    let draws = w.e.folder.with_file_name("tumblerd");
    fs::copy("/bin/cat", &draws).unwrap();
    let draw = || {
        let mut c = std::process::Command::new(&draws);
        c.arg(w.at("docs/1.bin")).output().unwrap()
    };
    let done = draw();
    assert!(!done.status.success() && done.stdout.is_empty(), "{done:?}");
    assert_eq!(w.s.drive.d().sent, sent);
    assert_eq!(fs::read(w.at("docs/1.bin")).unwrap(), all["docs/1.bin"]);
    let real = hidden(&w.e.folder).join("docs/1.bin");
    until(&w, "the small file", || real.is_file());
    assert_eq!(draw().stdout, all["docs/1.bin"]);
    files(&w, "free", "docs/1.bin").unwrap();

    // The end of a large file first.
    let begin = Instant::now();
    let mut f = File::open(w.at("big.bin")).unwrap();
    f.seek(SeekFrom::Start(55 * MB as u64)).unwrap();
    let mut end = vec![];
    f.read_to_end(&mut end).unwrap();
    assert!(end == all["big.bin"][55 * MB..]);
    println!("the end of a large file: {:?}", begin.elapsed());
    // All of it is here in a moment. It is open, so it stays.
    let real = hidden(&w.e.folder).join("big.bin");
    until(&w, "the whole file", || real.exists());
    let o = files(&w, "free", "big.bin").unwrap();
    assert_eq!(o.skipped.len(), 1, "{o:?}");
    drop(f);
    same("everything read", &read(&w.e.folder), &all);

    // As people work.
    files(&w, "free", "docs").unwrap();
    let mut f = File::options()
        .append(true)
        .open(w.at("docs/5.bin"))
        .unwrap();
    f.write_all(b" and more").unwrap();
    drop(f);
    fs::write(w.at("docs/6.bin"), "new content").unwrap();
    fs::rename(w.at("docs/7.bin"), w.at("seven")).unwrap();
    fs::rename(w.at("docs/deep er"), w.at("deeper")).unwrap();
    // Only a lock of a program, which has nothing to do on Drive.
    fs::write(w.at("docs/.~lock.a.odt#"), "me").unwrap();
    fs::write(w.at("mine.txt"), "mine").unwrap();
    let mut want = all.clone();
    want.get_mut("docs/5.bin").unwrap().extend(b" and more");
    want.insert("docs/6.bin".into(), b"new content".to_vec());
    let seven = want.remove("docs/7.bin").unwrap();
    want.insert("seven".into(), seven);
    let hello = want.remove("docs/deep er/नमस्ते.txt").unwrap();
    want.insert("deeper/नमस्ते.txt".into(), hello);
    want.insert("mine.txt".into(), b"mine".to_vec());
    until(&w, "Drive has all of it", || on_drive(&w) == want);
    idle(&w);
    let o = files(&w, "free", "docs").unwrap();
    assert!(o.skipped.is_empty(), "nobody has to hear of a lock: {o:?}");
    fs::remove_file(w.at("docs/.~lock.a.odt#")).unwrap();
    same("after the work", &read(&w.e.folder), &want);

    // Deleting here only makes room: a file, a folder, and nearly everything.
    let writes = w.s.drive.d().writes;
    let away = |p: &str| {
        let at = hidden(&w.e.folder).join(p);
        gosync_core::local::Mark::read(&at).is_some()
    };
    fs::remove_file(w.at("docs/8.bin")).unwrap();
    fs::remove_dir_all(w.at("deeper")).unwrap();
    assert!(!w.at("deeper").exists());
    until(&w, "both are back", || {
        away("docs/8.bin") && away("deeper/नमस्ते.txt")
    });
    fs::remove_dir_all(w.at("docs")).unwrap();
    until(&w, "all are back", || {
        (0..40)
            .filter(|i| *i != 7)
            .all(|i| away(&format!("docs/{i}.bin")))
    });
    idle(&w);
    assert!(w.status()["needs_you"] == false, "nobody is asked");
    same("after deleting", &read(&w.e.folder), &want);
    let d = w.s.drive.d();
    assert_eq!((d.writes, d.trashed()), (writes, 0));
    drop(d);
    // No file manager gets a trash in it.
    let trash = fs::create_dir(w.at(".Trash-1001")).unwrap_err();
    assert_eq!(trash.raw_os_error(), Some(libc::EPERM));

    // On Drive only with the command for it.
    files(&w, "delete", "deeper").unwrap();
    want.remove("deeper/नमस्ते.txt");
    same("deleted on Drive", &on_drive(&w), &want);
    // The system remembers a name for a moment.
    let begin = Instant::now();
    until(&w, "it is gone here", || !w.at("deeper").exists());
    println!("it is gone here: {:?}", begin.elapsed());
    idle(&w);
    same("after the work", &read(&w.e.folder), &want);

    // Off, but a program has a file open.
    files(&w, "free", "").unwrap();
    let f = File::open(w.at("docs/9.bin")).unwrap();
    ask(&w, &["on-demand", "off"]);
    until(&w, "everything is here", || {
        crate::demand::marks(&hidden(&w.e.folder))
            .unwrap()
            .is_empty()
    });
    std::thread::sleep(Duration::from_secs(2));
    assert!(is_moved(&w.e.folder), "it waits for the program");
    let why = w.status()["on_demand_ends"].to_string();
    assert!(why.contains("A program is using the folder"), "{why}");
    same("still shown", &read(&w.e.folder), &want);
    drop(f);
    until(&w, "it is off", || !is_moved(&w.e.folder));
    same("switched off", &read(&w.e.folder), &want);
    idle(&w);
    assert!(on_drive(&w) == want);
    assert_eq!(ask(&w, &["quit"]), "GoSync ends.");
}

/// A file manager that shows a folder hears of what GoSync does there, and does
/// not have to look again by itself.
#[test]
#[ignore]
fn file_managers_hear_of_everything() {
    use crate::watch::Reports;
    let mut w = world();
    w.start();
    until(&w, "the first sync", || w.status()["state"] == "idle");
    ask(&w, &["on-demand", "on"]);
    shown(&w);
    idle(&w);
    files(&w, "free", "docs").unwrap();
    let (top, docs) = (Reports::of(&w.e.folder), Reports::of(&w.at("docs")));
    let hears = |r: &Reports, want: &[&str]| {
        let all = std::cell::RefCell::new(vec![]);
        until(&w, &format!("it hears {want:?}"), || {
            all.borrow_mut().extend(r.new());
            want.iter().all(|n| all.borrow().iter().any(|h| h == n))
        });
        all.into_inner()
    };

    // Deleted with the menu of the file manager: this is what a user has found.
    files(&w, "delete", "docs/2.bin").unwrap();
    hears(&docs, &["-2.bin"]);
    assert!(!w.at("docs/2.bin").exists());

    // On another computer: new files and folders, a new version, another name,
    // and into the trash.
    {
        let mut d = w.s.drive.d();
        let up = d.id("docs");
        add(&mut d, "root", "from Drive", b"hello");
        d.mkdir("root", "folder from Drive");
        let (three, four, five) =
            (d.id("docs/3.bin"), d.id("docs/4.bin"), d.id("docs/5.bin"));
        d.edit(&three, b"a new version");
        d.mv(&four, &up, "4 new.bin");
        d.trash_it(&five);
    }
    ask(&w, &["sync"]);
    hears(&top, &["+from Drive", "+folder from Drive"]);
    let want = ["*3.bin", "-4.bin", "+4 new.bin", "-5.bin"];
    hears(&docs, &want);
    let size = fs::metadata(w.at("docs/3.bin")).unwrap().len();
    assert_eq!(size, "a new version".len() as u64);

    // What a program deletes comes back, for it is still on Drive.
    fs::remove_file(w.at("docs/8.bin")).unwrap();
    let all = hears(&docs, &["-8.bin", "+8.bin"]);
    let place = |n: &str| all.iter().position(|h| h == n);
    assert!(place("-8.bin") < place("+8.bin"), "{all:?}");

    // Many at once, as after a holiday.
    {
        let mut d = w.s.drive.d();
        for i in 0..500 {
            add(&mut d, "root", &format!("many {i}"), b"one of many")
        }
    }
    ask(&w, &["sync"]);
    let names: Vec<_> = (0..500).map(|i| format!("+many {i}")).collect();
    hears(&top, &names.iter().map(|n| &**n).collect::<Vec<_>>());

    // What a program does itself, the system has reported already.
    idle(&w);
    std::thread::sleep(Duration::from_secs(3));
    (top.new(), docs.new());
    fs::write(w.at("mine"), "mine").unwrap();
    fs::rename(w.at("mine"), w.at("mine 2")).unwrap();
    fs::create_dir(w.at("mine 3")).unwrap();
    fs::remove_dir(w.at("mine 3")).unwrap();
    until(&w, "it is sent", || on_drive(&w).contains_key("mine 2"));
    idle(&w);
    std::thread::sleep(Duration::from_secs(3));
    let mut all = top.new();
    all.retain(|h| !h.starts_with('*'));
    let want = ["+mine", "-mine", "+mine 2", "+mine 3", "-mine 3"];
    // The empty folder may have been on Drive for a moment, and then it comes
    // back like every deleted one.
    if all.len() == want.len() + 1 {
        assert_eq!(all.pop().unwrap(), "+mine 3")
    }
    assert_eq!(all, want);

    // And telling it has changed nothing.
    let real = |p: &str| hidden(&w.e.folder).join(p);
    assert!(real("folder from Drive").is_dir());
    assert!(gosync_core::local::Mark::read(&real("many 7")).is_some());
    same("told", &read(&w.e.folder), &on_drive(&w));
    assert_eq!(ask(&w, &["quit"]), "GoSync ends.");
}

/// Somebody who has used alpha.3 installs this version over it, and switches
/// files on demand on. Then alpha.3 again for a while, as with two boot
/// environments, and this version once more. GOSYNC_OLD is the test program of
/// alpha.3.
#[test]
#[ignore]
fn from_alpha_3_and_back() {
    use std::os::unix::fs::MetadataExt;
    let old = std::env::var_os("GOSYNC_OLD").expect("GOSYNC_OLD");
    let mut w = world();
    let count = |w: &World| {
        let d = w.s.drive.d();
        (d.sent, d.writes)
    };
    let quit = |w: &mut World| {
        assert_eq!(ask(w, &["quit"]), "GoSync ends.");
        assert!(w.run.take().unwrap().wait().unwrap().success());
    };
    w.start_with(&old);
    until(&w, "the first sync", || {
        w.status()["state"] == "idle" && w.at("big.bin").exists()
    });
    assert!(w.status()["version"].as_str().unwrap().contains("alpha.3"));
    fs::write(w.at("docs/3.bin"), "edited with alpha.3").unwrap();
    fs::write(w.at("new.txt"), "new with alpha.3").unwrap();
    until(&w, "it is sent", || on_drive(&w) == read(&w.e.folder));
    idle(&w);
    quit(&mut w);

    // Something happens on both sides while none is running.
    fs::write(w.at("docs/4.bin"), "edited in between").unwrap();
    add(&mut w.s.drive.d(), "root", "from elsewhere", b"hello");
    let mut all = read(&w.e.folder);
    all.insert("from elsewhere".into(), b"hello".to_vec());
    let before = count(&w);
    w.start();
    until(&w, "both changes", || on_drive(&w) == all);
    until(&w, "both changes", || w.at("from elsewhere").exists());
    idle(&w);
    let now = count(&w);
    assert_eq!(now.0 - before.0, 5, "only the new file was downloaded");
    assert_eq!(now.1 - before.1, 1, "only the edit was sent");
    assert!(w.status()["on_demand"] == false && !is_moved(&w.e.folder));

    // The switch: the same files on the disk, and nothing goes anywhere.
    let number = |p: &Path| fs::metadata(p).unwrap().ino();
    let numbers: Vec<_> = all.keys().map(|p| number(&w.at(p))).collect();
    let begin = Instant::now();
    ask(&w, &["on-demand", "on"]);
    shown(&w);
    println!("switched on: {:?}", begin.elapsed());
    ask(&w, &["sync"]);
    idle(&w);
    let begin = Instant::now();
    same("switched on", &read(&w.e.folder), &all);
    println!("{} files read: {:?}", all.len(), begin.elapsed());
    let real = hidden(&w.e.folder);
    let same_ones = |real: &Path| {
        let now: Vec<_> = all.keys().map(|p| number(&real.join(p))).collect();
        assert_eq!(now, numbers, "the files on the disk are others")
    };
    same_ones(&real);
    assert_eq!(count(&w), now, "something was sent or downloaded");
    assert!(files(&w, "free", "docs").unwrap().skipped.is_empty());
    let marks = crate::demand::marks(&real).unwrap().len();
    assert!(marks >= 40, "{marks}");
    quit(&mut w);

    // alpha.3 finds an empty folder. It must not take that for a deletion.
    w.start_with(&old);
    std::thread::sleep(Duration::from_secs(3));
    let _ = call(&w.e, &["sync"]);
    // It saves the settings, and does not know all of them.
    ask(&w, &["limit", "down", "5M"]);
    std::thread::sleep(Duration::from_secs(3));
    let s = w.status();
    println!("alpha.3 says: {} {}", s["state"], s["headline"]);
    println!("{}", s["detail"]);
    assert_ne!(s["state"], "idle");
    assert_eq!(count(&w), now, "alpha.3 has sent or downloaded something");
    assert!(on_drive(&w) == all && is_moved(&w.e.folder));
    assert_eq!(crate::demand::marks(&real).unwrap().len(), marks);
    let _ = call(&w.e, &["quit"]);
    w.kill();

    // And on as if nothing had been.
    w.start();
    shown(&w);
    idle(&w);
    assert_eq!(w.status()["on_demand"], true, "{}", w.status());
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(crate::demand::marks(&real).unwrap().len(), marks);
    assert_eq!(count(&w), now);
    same("after alpha.3", &read(&w.e.folder), &all);
    // Off again: the folder is an ordinary one.
    ask(&w, &["on-demand", "off"]);
    until(&w, "it is off", || !is_moved(&w.e.folder));
    same("switched off", &read(&w.e.folder), &all);
    idle(&w);
    quit(&mut w);
    // Now alpha.3 can go on with it.
    let now = count(&w);
    w.start_with(&old);
    std::thread::sleep(Duration::from_secs(1));
    idle(&w);
    same("alpha.3 at the end", &read(&w.e.folder), &all);
    assert_eq!(count(&w), now);
    assert!(on_drive(&w) == all);
}

/// The computer starts without what files on demand need, for example with
/// another boot environment. The folder looks empty then, and that must never be
/// taken for a deletion. GOSYNC_SWITCH: a program that gets "off" and "on".
#[test]
#[ignore = "needs a computer that may show a folder, and somebody to forbid it"]
fn not_allowed_after_a_restart() {
    let by = std::env::var_os("GOSYNC_SWITCH").expect("GOSYNC_SWITCH");
    let switch = |to: &str| {
        let done = std::process::Command::new(&by).arg(to).status().unwrap();
        assert!(done.success(), "{to}")
    };
    let mut w = world();
    let quit = |w: &mut World| {
        assert_eq!(ask(w, &["quit"]), "GoSync ends.");
        assert!(w.run.take().unwrap().wait().unwrap().success());
    };
    w.start();
    until(&w, "the first sync", || {
        w.status()["state"] == "idle" && w.at("big.bin").exists()
    });
    ask(&w, &["on-demand", "on"]);
    shown(&w);
    assert!(files(&w, "free", "docs").unwrap().skipped.is_empty());
    idle(&w);
    let (mut all, writes) = (on_drive(&w), w.s.drive.d().writes);
    quit(&mut w);

    switch("off");
    w.start();
    until(&w, "it says so", || w.status()["state"] == "stuck");
    let s = w.status();
    println!("{} {}", s["headline"], s["detail"]);
    let _ = call(&w.e, &["sync"]);
    // Somebody does not notice, and saves something.
    let bare = fs::write(w.at("meanwhile.txt"), "saved meanwhile");
    println!("saved meanwhile: {bare:?}");
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!(w.status()["state"], "stuck", "{}", w.status());
    assert!(on_drive(&w) == all && is_moved(&w.e.folder));
    let d = w.s.drive.d();
    assert_eq!((d.writes, d.trashed()), (writes, 0));
    drop(d);

    // Allowed again: it goes on by itself, and nothing is missing.
    switch("on");
    ask(&w, &["sync"]);
    shown(&w);
    if bare.is_ok() {
        all.insert("meanwhile.txt".into(), b"saved meanwhile".to_vec());
    }
    until(&w, "all of it is on Drive", || on_drive(&w) == all);
    idle(&w);
    same("after that", &read(&w.e.folder), &all);
    assert_eq!(w.s.drive.d().trashed(), 0);
    quit(&mut w);
}

/// Killed again and again, in the middle of everything. Nothing on either side
/// may be lost or changed.
#[test]
#[ignore]
fn killed_at_random_moments() {
    let seed = std::env::var("GOSYNC_SEED").ok();
    let seed = seed.and_then(|s| s.parse().ok()).unwrap_or(1);
    let (mut r, mut w) = (Rng(seed), world());
    w.start();
    until(&w, "the first sync", || {
        w.status()["state"] == "idle" && w.at("big.bin").exists()
    });
    let all = on_drive(&w);
    let writes = w.s.drive.d().writes;
    let mut on = false;
    let begin = Instant::now();
    let mut rounds = 0;
    while begin.elapsed().as_secs() < 45 {
        rounds += 1;
        let (what, wait) = (r.below(4), r.below(400));
        std::thread::scope(|t| {
            let wr = &w;
            t.spawn(move || match what {
                0 => {
                    let _ = call(&wr.e, &["on-demand", "on"]);
                }
                1 => {
                    let _ = call(&wr.e, &["on-demand", "off"]);
                }
                2 if on => {
                    files(wr, "free", "");
                }
                // An error is fine now, but never wrong content.
                _ => {
                    let got = fs::read(wr.at("big.bin"));
                    assert!(got.is_err() || got.unwrap() == all_big(wr))
                }
            });
            std::thread::sleep(Duration::from_millis(wait));
            let pid = w.run.as_ref().unwrap().id() as i32;
            // SAFETY: a signal to our own child, which was not waited for.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        });
        w.kill();
        w.start();
        until(&w, "it is back", || w.status()["state"] == "idle");
        on = w.status()["on_demand"] == true;
        if r.below(3) == 0 {
            shown(&w);
            same(&format!("round {rounds}"), &read(&w.e.folder), &all);
        }
        assert_eq!(w.s.drive.d().writes, writes, "round {rounds}: {what}");
    }
    println!("killed {rounds} times");
    ask(&w, &["on-demand", "off"]);
    until(&w, "it is off", || !is_moved(&w.e.folder));
    same("in the end", &read(&w.e.folder), &all);
    assert!(on_drive(&w) == all);
}

/// Google Drive and OneDrive, both with files on demand, in one gosyncd that is
/// killed again and again. Each folder shows its own files, whole.
#[test]
#[ignore]
fn two_folders_at_once() {
    if big::onedrive() {
        return; // it has both already
    }
    let mut w = world();
    let second = crate::server_onedrive::Server::start();
    second.state.lock().unwrap().old_tokens = true;
    {
        let mut d = second.drive.d();
        let up = d.mkdir("root", "docs");
        // The same names as there, and something else in them.
        for i in 0..40 {
            let data = bytes(i + 100, 900 * i + 5);
            add(&mut d, &up, &format!("{i}.bin"), &data);
        }
        add(&mut d, "root", "big.bin", &bytes(3, 20 * MB));
    }
    w.two = Some(second.at.clone());
    let two = w.e.of(Cloud::OneDrive);
    big::set_up(&two);
    fs::create_dir(&two.folder).unwrap();
    let (first_all, second_all) = (on_drive(&w), {
        let d = second.drive.d();
        let files = d.items.values().map(|(f, _)| f.clone());
        files
            .filter(|f| f.md5.is_some())
            .map(|f| (d.path(&f.id), d.items[&f.id].1.clone()))
            .collect::<Files>()
    });
    let places = [w.e.clone(), two];
    let state = |e: &Env| call(e, &["status"]).unwrap_or_default();
    w.start();
    until(&w, "both are synced", || {
        places.iter().all(|e| {
            state(e)["state"] == "idle" && e.folder.join("big.bin").exists()
        })
    });
    for e in &places {
        let v = call(e, &["on-demand", "on"]).unwrap();
        assert!(v["error"].is_null(), "{v}")
    }
    let there = |w: &World| {
        until(w, "both are shown", || {
            places.iter().all(|e| {
                state(e)["state"] == "idle"
                    && fs::read_dir(&e.folder)
                        .is_ok_and(|mut d| d.next().is_some())
            })
        })
    };
    there(&w);
    let writes = || (w.s.drive.d().writes, second.drive.d().writes);
    let before = writes();
    let mut r = Rng(7);
    let begin = Instant::now();
    let mut rounds = 0;
    while begin.elapsed().as_secs() < 30 {
        rounds += 1;
        for (e, all) in places.iter().zip([&first_all, &second_all]) {
            let mut l = Link::open(e).unwrap();
            l.patient().unwrap();
            let all_of_it = json!({ "paths": [e.folder] });
            l.ask(&["files", "free"], all_of_it).unwrap();
            while l.next().unwrap().get("far").is_some() {}
            if rounds % 2 == 0 {
                same(&format!("round {rounds}"), &read(&e.folder), all)
            }
        }
        // File managers are told about that. If it is killed while it tells and
        // a program reads the same file, FreeBSD holds both for a minute.
        std::thread::sleep(Duration::from_millis(700));
        // Both are busy with something large when it ends.
        std::thread::scope(|t| {
            for (e, all) in places.iter().zip([&first_all, &second_all]) {
                t.spawn(move || {
                    let got = fs::read(e.folder.join("big.bin"));
                    assert!(got.is_err() || got.unwrap() == all["big.bin"])
                });
            }
            std::thread::sleep(Duration::from_millis(r.below(300)));
            let pid = w.run.as_ref().unwrap().id() as i32;
            // SAFETY: a signal to our own child, which was not waited for.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        });
        w.kill();
        w.start();
        there(&w);
        assert_eq!((w.s.drive.d().writes, second.drive.d().writes), before);
    }
    println!("killed {rounds} times");
    // A new file in each goes to its own drive.
    for e in &places {
        fs::write(e.folder.join("mine.txt"), e.cloud.name()).unwrap()
    }
    let sent = |d: &Drive| {
        let id = d.items.values().find(|(f, _)| f.name == "mine.txt");
        id.map(|i| String::from_utf8(i.1.clone()).unwrap())
    };
    until(&w, "both are sent", || {
        sent(&w.s.drive.d()).as_deref() == Some("Google Drive")
            && sent(&second.drive.d()).as_deref() == Some("OneDrive")
    });
    assert_eq!(w.s.drive.d().trashed() + second.drive.d().trashed(), 0);
    call(&w.e, &["quit"]).unwrap();
    w.run.take().unwrap().wait().unwrap();
    for e in &places {
        assert!(!e.folder.join("big.bin").exists(), "it is still shown")
    }
}

fn all_big(w: &World) -> Vec<u8> {
    let d = w.s.drive.d();
    let mut all = d.items.values();
    all.find(|f| f.0.name == "big.bin").unwrap().1.clone()
}
