// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Files on demand with the real system: gosyncd is a process of its own, shows
//! the folder, and is killed at random moments. The Google is a pretend one.
//!
//! The computer has to allow it, see `demand::Fuse`, so it only runs when it is
//! asked for. GOSYNC_SEED sets where the random moments begin:
//!   GOSYNC_FUSE=1 cargo test -p gosync-service real:: -- --ignored --nocapture

use crate::big::{self, World};
use crate::demand::{hidden, is_moved};
use crate::files::Outcome;
use crate::link::{call, Link};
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
            if e.file_type().unwrap().is_dir() {
                todo.push(p)
            } else {
                let data = fs::read(e.path())
                    .unwrap_or_else(|e| panic!("cannot read {p}: {e}"));
                out.insert(p, data);
            }
        }
    }
    out.remove(".gosync/marker");
    out.retain(|p, _| !p.starts_with(".gosync/"));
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

fn until(w: &World, what: &str, ok: impl Fn() -> bool) {
    let begin = Instant::now();
    while !ok() {
        assert!(
            begin.elapsed().as_secs() < 60,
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
    }
    w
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
    fs::remove_file(w.at("docs/8.bin")).unwrap();
    fs::write(w.at("mine.txt"), "mine").unwrap();
    let mut want = all.clone();
    want.get_mut("docs/5.bin").unwrap().extend(b" and more");
    want.insert("docs/6.bin".into(), b"new content".to_vec());
    let seven = want.remove("docs/7.bin").unwrap();
    want.insert("seven".into(), seven);
    let hello = want.remove("docs/deep er/नमस्ते.txt").unwrap();
    want.insert("deeper/नमस्ते.txt".into(), hello);
    want.remove("docs/8.bin");
    want.insert("mine.txt".into(), b"mine".to_vec());
    until(&w, "Drive has all of it", || on_drive(&w) == want);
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
    same("still shown", &read(&w.e.folder), &want);
    drop(f);
    until(&w, "it is off", || !is_moved(&w.e.folder));
    same("switched off", &read(&w.e.folder), &want);
    idle(&w);
    assert!(on_drive(&w) == want);
    assert_eq!(ask(&w, &["quit"]), "GoSync ends.");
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

fn all_big(w: &World) -> Vec<u8> {
    let d = w.s.drive.d();
    let mut all = d.items.values();
    all.find(|f| f.0.name == "big.bin").unwrap().1.clone()
}
