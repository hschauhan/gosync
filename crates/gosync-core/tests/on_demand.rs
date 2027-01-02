// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Files on demand: only a mark is here, the content stays on Drive.
#![cfg(unix)]
mod common;
use common::*;
use gosync_core::local::Mark;
use gosync_core::store::Store;
use gosync_core::turn::Turn;
use gosync_core::{Deletes, Engine, Mode, Report, SyncError};
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

fn engine(w: &World) -> Engine<Fake> {
    let mut e = w.engine();
    e.options.on_demand = true;
    e.options.deletes = Deletes::Allow;
    e
}

fn sync(w: &World) -> Report {
    let r = engine(w).sync().unwrap();
    assert!(r.failed.is_empty(), "{r:?}");
    r
}

fn mark(w: &World, path: &str) -> Option<Mark> {
    Mark::read(&w.at(path))
}

/// Changes on Drive, and bytes that came from it.
fn traffic(w: &World) -> (usize, usize) {
    let d = w.drive.d();
    (d.writes, d.sent)
}

/// What happens when a program opens the file.
fn open(w: &World, path: &str) {
    let m = mark(w, path).unwrap();
    let data = w.drive.d().items[&m.id].1.clone();
    let tmp = w.dir.path().join("opened");
    fs::write(&tmp, data).unwrap();
    fs::rename(tmp, w.at(path)).unwrap();
}

/// Two files and a folder with one more, all on Drive only.
fn world() -> World {
    let w = World::new();
    {
        let mut d = w.drive.d();
        d.add("root", "a.txt", "aaa");
        d.add("root", "b.txt", "bbb");
        d.add("root", "empty", "");
        let dir = d.mkdir("root", "dir");
        d.add(&dir, "c.txt", "ccc");
    }
    sync(&w);
    w
}

#[test]
fn shows_everything_and_downloads_nothing() {
    let w = world();
    assert_eq!(w.paths(), ["a.txt", "b.txt", "dir", "dir/c.txt", "empty"]);
    for p in ["a.txt", "b.txt", "dir/c.txt"] {
        let m = mark(&w, p).unwrap();
        assert_eq!((m.id, m.size), (w.id(p), 3));
    }
    // A mark for an empty file would save nothing.
    assert_eq!(w.read("empty"), "");
    assert_eq!(w.drive.d().sent, 0);
    assert!(sync(&w).done.is_empty());
    assert_eq!(w.drive.d().writes, 0);

    // Switched off: everything comes.
    w.engine().sync().unwrap();
    assert_eq!(w.tree(), w.drive.d().tree());
    assert_eq!(w.read("dir/c.txt"), "ccc");
    // Switched on again: what is here stays.
    assert!(sync(&w).done.is_empty());
    assert_eq!(w.drive.d().writes, 0);
}

#[test]
fn an_opened_file_stays_here_and_gets_new_versions() {
    let w = world();
    open(&w, "a.txt");
    assert!(sync(&w).done.is_empty());
    let id = w.id("a.txt");
    w.drive.d().edit(&id, b"new");
    sync(&w);
    assert_eq!(w.read("a.txt"), "new");
    w.write("a.txt", "mine");
    sync(&w);
    assert_eq!(w.drive.d().tree()["a.txt"].as_deref(), Some("mine"));
    assert_eq!(w.id("a.txt"), id);
}

#[test]
fn moving_and_deleting_needs_no_download() {
    let w = world();
    let (a, b, c) = (w.id("a.txt"), w.id("b.txt"), w.id("dir/c.txt"));
    fs::rename(w.at("dir"), w.at("folder")).unwrap();
    fs::rename(w.at("a.txt"), w.at("folder/x.txt")).unwrap();
    fs::remove_file(w.at("b.txt")).unwrap();
    sync(&w);
    assert_eq!(w.id("folder/c.txt"), c);
    assert_eq!(w.id("folder/x.txt"), a);
    // Moving is done on Drive too, deleting is not.
    assert!(!w.drive.d().in_trash(&b));
    assert!(mark(&w, "folder/x.txt").is_some());
    assert_eq!(w.drive.d().sent, 0);
    sync(&w);
    assert_eq!(mark(&w, "b.txt").unwrap().id, b);
    assert!(sync(&w).done.is_empty());
}

#[test]
fn follows_drive_without_a_download() {
    let w = world();
    let (a, b) = (w.id("a.txt"), w.id("b.txt"));
    w.drive.d().edit(&a, b"longer");
    w.drive.d().trash_it(&b);
    sync(&w);
    assert_eq!(mark(&w, "a.txt").unwrap().size, 6);
    assert!(fs::symlink_metadata(w.at("b.txt")).is_err());
    assert!(
        !w.at(".gosync/trash").exists(),
        "a mark is worth nothing there"
    );
    assert_eq!(w.drive.d().sent, 0);
}

/// Stops at every step once, and calls `then` before going on.
fn cut_off(change: impl Fn(&World), then: impl Fn(&World)) {
    for stop in 0.. {
        let w = world();
        change(&w);
        let mut e = engine(&w);
        let mut left = stop;
        e.crash = Some(Box::new(move || {
            left -= 1;
            left < 0
        }));
        let r = e.sync();
        drop(e);
        if r.is_ok() {
            assert!(stop > 1, "it never stopped");
            return;
        }
        assert!(matches!(r, Err(SyncError::Interrupted)));
        then(&w);
        sync(&w);
        assert_eq!(
            w.paths(),
            w.drive.d().tree().into_keys().collect::<Vec<_>>()
        );
        assert_eq!(w.paths().len(), 5, "stopped at {stop}: {:?}", w.paths());
        assert_eq!(traffic(&w), (0, 0));
    }
}

#[test]
fn an_old_mark_is_no_edit() {
    let edit = |text: &'static str| {
        move |w: &World| {
            let id = w.id("a.txt");
            w.drive.d().edit(&id, text.as_bytes());
        }
    };
    // Renewed, but not recorded. Then there is one more version.
    cut_off(edit("second"), edit("third"));
}

#[test]
fn a_move_from_drive_can_be_cut_off() {
    cut_off(
        |w| {
            let id = w.id("a.txt");
            w.drive.d().mv(&id, "root", "z.txt");
        },
        |_| {},
    );
}

/// Between the two halves of a rename the mark has both names.
#[test]
fn a_mark_with_two_names_is_one_file() {
    let w = world();
    let id = w.id("a.txt");
    w.drive.d().mv(&id, "root", "z.txt");
    let mut e = engine(&w);
    let mut left = 1;
    e.crash = Some(Box::new(move || {
        left -= 1;
        left < 0
    }));
    e.sync().unwrap_err();
    drop(e);
    fs::hard_link(w.at("a.txt"), w.at("z.txt")).unwrap();
    assert!(mark(&w, "z.txt").is_some());
    sync(&w);
    assert_eq!(w.paths(), ["b.txt", "dir", "dir/c.txt", "empty", "z.txt"]);
    assert_eq!(traffic(&w), (0, 0));
}

#[test]
fn moved_over_another_file() {
    let w = world();
    let (a, b) = (w.id("a.txt"), w.id("b.txt"));
    fs::rename(w.at("b.txt"), w.at("a.txt")).unwrap();
    // Without a connection for the download, b must stay on Drive.
    let mut e = engine(&w);
    let mut left = 1;
    e.crash = Some(Box::new(move || {
        left -= 1;
        left < 0
    }));
    e.sync().unwrap_err();
    drop(e);
    assert!(!w.drive.d().in_trash(&b));
    sync(&w);
    assert_eq!(w.drive.d().tree()["a.txt"].as_deref(), Some("bbb"));
    assert_eq!(w.id("a.txt"), a);
    assert_eq!(w.read("a.txt"), "bbb");
    // The place where it was is not a reason to delete it.
    sync(&w);
    assert!(!w.drive.d().in_trash(&b));
    assert_eq!(mark(&w, "b.txt").unwrap().id, b);
}

#[test]
fn a_file_stays_on_drive_while_a_mark_needs_it() {
    let w = world();
    let b = w.id("b.txt");
    fs::rename(w.at("b.txt"), w.at("a.txt")).unwrap();
    // No room for the content.
    let mut e = engine(&w);
    e.options.keep_free = u64::MAX / 2;
    let r = e.sync().unwrap();
    assert_eq!(r.failed.len(), 1, "{r:?}");
    assert!(!w.drive.d().in_trash(&b));
    assert_eq!(w.drive.d().writes, 0);
    assert!(mark(&w, "a.txt").is_some());
}

#[test]
fn a_moved_mark_whose_file_is_gone() {
    let w = world();
    let (a, b) = (w.id("a.txt"), w.id("b.txt"));
    // In Drive's trash: moving it was the later wish, so it comes back.
    fs::rename(w.at("a.txt"), w.at("a2.txt")).unwrap();
    w.drive.d().trash_it(&a);
    // Deleted for good: nothing can bring it back.
    fs::rename(w.at("b.txt"), w.at("b2.txt")).unwrap();
    w.drive.d().items.remove(&b);
    w.drive.d().removed.push(b);
    sync(&w);
    assert_eq!(w.paths(), ["a2.txt", "dir", "dir/c.txt", "empty"]);
    assert_eq!(w.drive.d().tree()["a2.txt"].as_deref(), Some("aaa"));
}

#[test]
fn download_only_brings_nothing() {
    let w = world();
    fs::rename(w.at("b.txt"), w.at("a.txt")).unwrap();
    let mut e = engine(&w);
    e.options.mode = Mode::DownloadOnly;
    let r = e.sync().unwrap();
    assert!(r.done.is_empty() && r.not_sent > 0, "{r:?}");
    assert_eq!(traffic(&w), (0, 0));
}

/// Renewed, but not recorded. Then it is deleted on Drive. That is no reason
/// to send it there again.
#[test]
fn an_old_mark_goes_with_its_file() {
    let w = world();
    let a = w.id("a.txt");
    w.drive.d().edit(&a, b"second");
    let mut e = engine(&w);
    let mut left = 1;
    e.crash = Some(Box::new(move || {
        left -= 1;
        left < 0
    }));
    e.sync().unwrap_err();
    drop(e);
    assert_eq!(mark(&w, "a.txt").unwrap().size, 6);
    w.drive.d().trash_it(&a);
    sync(&w);
    assert_eq!(w.paths(), ["b.txt", "dir", "dir/c.txt", "empty"]);
    assert_eq!(traffic(&w), (0, 0));
}

/// It was moved over another file, but then its content was gone. The other
/// file must not be lost too: nobody has deleted it.
#[test]
fn a_mark_without_content_deletes_nothing() {
    for edited in [true, false] {
        let w = world();
        let (a, b) = (w.id("a.txt"), w.id("b.txt"));
        fs::rename(w.at("b.txt"), w.at("a.txt")).unwrap();
        if edited {
            w.drive.d().edit(&b, b"other");
        } else {
            w.drive.d().trash_it(&b);
            w.drive.d().empty_trash();
        }
        sync(&w);
        assert_eq!(w.drive.d().tree()["a.txt"].as_deref(), Some("aaa"));
        assert_eq!(mark(&w, "a.txt").unwrap().id, a);
        assert_eq!(mark(&w, "b.txt").is_some(), edited);
        assert_eq!(traffic(&w), (0, 0));
    }
}

/// Its old name is used for something else. The old content must not be
/// replaced on Drive before it is here.
#[test]
fn a_new_file_with_the_old_name() {
    let w = world();
    // Something new on Drive has the new name too.
    fs::rename(w.at("b.txt"), w.at("c.txt")).unwrap();
    w.write("b.txt", "new");
    w.drive.d().add("root", "c.txt", "other");
    for _ in 0..3 {
        sync(&w);
    }
    let there = w.drive.d().tree();
    for text in ["aaa", "bbb", "new", "other"] {
        let n = there.values().flatten().filter(|t| *t == text).count();
        assert_eq!(n, 1, "{text}: {there:?}");
    }
}

#[test]
fn two_files_can_swap_their_names() {
    let w = world();
    fs::rename(w.at("a.txt"), w.at("x")).unwrap();
    fs::rename(w.at("b.txt"), w.at("a.txt")).unwrap();
    fs::rename(w.at("x"), w.at("b.txt")).unwrap();
    sync(&w);
    assert_eq!(w.drive.d().tree()["a.txt"].as_deref(), Some("bbb"));
    assert_eq!(w.drive.d().tree()["b.txt"].as_deref(), Some("aaa"));
    assert!(sync(&w).done.is_empty());
}

/// Somebody writes a file at the moment when its mark is replaced or removed.
#[test]
fn a_file_written_meanwhile_stays() {
    for gone in [true, false] {
        for moment in 0.. {
            let w = world();
            let (a, b) = (w.id("a.txt"), w.id("b.txt"));
            fs::rename(w.at("b.txt"), w.at("a.txt")).unwrap();
            w.drive.d().edit(if gone { &b } else { &a }, b"other");
            let mut e = engine(&w);
            let (mut left, root) = (moment, w.dir.path().to_path_buf());
            let done = std::sync::Arc::new(std::sync::Mutex::new(false));
            let told = done.clone();
            e.crash = Some(Box::new(move || {
                if left == 0 {
                    fs::write(root.join("new"), "mine").unwrap();
                    fs::rename(root.join("new"), root.join("sync/a.txt"))
                        .unwrap();
                    *told.lock().unwrap() = true;
                }
                left -= 1;
                false
            }));
            e.sync().unwrap();
            drop(e);
            if !*done.lock().unwrap() {
                assert!(moment > 1);
                break;
            }
            sync(&w);
            let there = w.drive.d().tree();
            assert!(
                there.values().flatten().any(|t| t == "mine"),
                "moment {moment}, gone {gone}: {there:?}"
            );
        }
    }
}

/// Somebody looks at a file and is about to do something to it. The engine has
/// to wait for them, whatever it wants to do there.
#[test]
fn waits_for_its_turn() {
    let changes: [(&str, &dyn Fn(&World)); 5] = [
        ("a new version", &|w| {
            let id = w.id("a.txt");
            w.drive.d().edit(&id, b"newer");
        }),
        ("deleted", &|w| {
            let id = w.id("a.txt");
            w.drive.d().trash_it(&id);
        }),
        ("moved", &|w| {
            let id = w.id("a.txt");
            w.drive.d().mv(&id, "root", "z.txt");
        }),
        ("a new version of what is here", &|w| {
            open(w, "a.txt");
            sync(w);
            let id = w.id("a.txt");
            w.drive.d().edit(&id, b"newer");
        }),
        ("a mark that needs its content", &|w| {
            fs::rename(w.at("a.txt"), w.at("b.txt")).unwrap();
        }),
    ];
    for (what, change) in changes {
        let w = world();
        change(&w);
        let before = w.tree();
        let (root, wrong) = (w.folder(), Arc::new(Mutex::new(vec![])));
        let (seen, mut steps) = (wrong.clone(), 0);
        let mut e = engine(&w);
        // At each step somebody takes the turn, if the engine does not have it.
        e.crash = Some(Box::new(move || {
            let file = fs::File::options()
                .append(true)
                .create(true)
                .open(root.join(".gosync/turn"))
                .unwrap();
            if file.try_lock().is_err() {
                return false;
            }
            steps += 1;
            let (root, seen) = (root.clone(), seen.clone());
            std::thread::spawn(move || {
                let before = tree(&root);
                std::thread::sleep(Duration::from_millis(40));
                if tree(&root) != before {
                    seen.lock().unwrap().push(steps)
                }
                drop(file)
            });
            // until it has looked
            std::thread::sleep(Duration::from_millis(10));
            false
        }));
        e.sync().unwrap();
        drop(e);
        std::thread::sleep(Duration::from_millis(60));
        assert!(wrong.lock().unwrap().is_empty(), "{what}: {wrong:?}");
        assert_ne!(w.tree(), before, "{what}");
    }
}

/// While the folder is being read, a mark moves to where it was read already,
/// and something new gets its old name. If that went unnoticed, the new file
/// would replace the only copy of the old content.
#[test]
fn a_rename_during_the_scan() {
    let w = World::new();
    for d in ["a", "b"] {
        w.drive.d().mkdir("root", d);
        // so that reading takes a while
        for i in 0..40 {
            w.write(&format!("{d}/{i}"), &format!("{d}{i}"));
        }
    }
    w.drive.d().add("root", "x", "old");
    sync(&w);
    sync(&w);
    let stop = AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            while !stop.load(SeqCst) {
                engine(&w).sync().unwrap();
            }
        });
        // Also if something goes wrong here.
        struct Stop<'a>(&'a AtomicBool);
        impl Drop for Stop<'_> {
            fn drop(&mut self) {
                self.0.store(true, SeqCst)
            }
        }
        let _stop = Stop(&stop);
        let mut at = "x".to_string();
        for n in 0..400 {
            let to = format!("{}/x", ["a", "b"][n % 2]);
            {
                let turn = Turn::take(&w.folder()).unwrap();
                turn.count_rename().unwrap();
                fs::rename(w.at(&at), w.at(&to)).unwrap();
            }
            fs::write(w.at(&at), format!("new {n}")).unwrap();
            at = to;
            std::thread::sleep(Duration::from_micros(n as u64 * 7 % 900));
        }
        // It is the one that was moved all the time. Like every rename in the
        // shown folder, it is announced, or a scan could take it back.
        let turn = Turn::take(&w.folder()).unwrap();
        turn.count_rename().unwrap();
        fs::rename(w.at(&at), w.at("last")).unwrap();
    });
    for _ in 0..4 {
        sync(&w);
    }
    let x = |all: std::collections::BTreeMap<String, Option<String>>| {
        let old = |t: &Option<String>| t.as_deref() == Some("old");
        all.into_iter()
            .filter(|(p, t)| !p.contains('/') || p.contains("/x") || old(t))
            .collect::<Vec<_>>()
    };
    let (here, there) = (x(w.tree()), x(w.drive.d().tree()));
    assert!(w.at("last").exists(), "here: {here:?}\nthere: {there:?}");
    if mark(&w, "last").is_some() {
        open(&w, "last")
    }
    assert_eq!(w.read("last"), "old");
    assert_eq!(w.drive.d().tree()["last"].as_deref(), Some("old"));
}

/// After a power cut, a mark that is recorded but not there would look as if
/// the user had deleted the file.
#[test]
fn marks_are_on_the_disk_before_the_record() {
    use gosync_core::engine::ON_DISK;
    let w = world();
    let dir = w.id("dir");
    w.drive.d().add(&dir, "new.txt", "new");
    ON_DISK.take();
    let mut e = engine(&w);
    let record = w.dir.path().join("record.db");
    let there = w.at("dir");
    e.crash = Some(Box::new(move || {
        let base = Store::open(&record).unwrap().base().unwrap();
        if base.by_path.contains_key("dir/new.txt") {
            ON_DISK.with_borrow(|all| assert!(all.contains(&there)))
        }
        false
    }));
    e.sync().unwrap();
    drop(e);
    assert!(mark(&w, "dir/new.txt").is_some());
    ON_DISK.with_borrow(|all| assert!(all.contains(&w.at("dir"))));
}

/// "Always keep" for a file and for a folder, also for what comes later.
#[test]
fn what_is_kept_comes_here() {
    let w = world();
    let (a, dir) = (w.id("a.txt"), w.id("dir"));
    let sync = |keep: &[&String]| {
        let mut e = engine(&w);
        e.options.keep = keep.iter().map(|k| k.to_string()).collect();
        let r = e.sync().unwrap();
        assert!(r.failed.is_empty(), "{r:?}");
    };
    sync(&[&a, &dir]);
    let here = |p: &str| mark(&w, p).is_none() && w.at(p).exists();
    assert!(here("a.txt") && here("dir/c.txt") && !here("b.txt"));
    let sub = w.drive.d().mkdir(&dir, "sub");
    w.drive.d().add(&sub, "new.txt", "new");
    w.drive.d().add("root", "other.txt", "other");
    sync(&[&a, &dir]);
    assert!(here("dir/sub/new.txt") && !here("other.txt"));
    assert_eq!(fs::read(w.at("dir/sub/new.txt")).unwrap(), b"new");
    // Moved into it here.
    fs::rename(w.at("b.txt"), w.at("dir/b.txt")).unwrap();
    sync(&[&a, &dir]);
    sync(&[&a, &dir]);
    assert!(here("dir/b.txt"));
    // Nothing goes away because that has ended.
    let before = traffic(&w);
    sync(&[]);
    assert!(here("a.txt") && here("dir/b.txt") && here("dir/c.txt"));
    assert_eq!(traffic(&w), before);
}

/// The content that comes beside a pass is no news. Everything else is.
#[test]
fn what_arrives_starts_no_pass() {
    let w = world();
    let mut e = engine(&w);
    e.sync().unwrap();
    let before = e.peek().0;
    let arrivals = e.arrivals.clone();
    let m = mark(&w, "a.txt").unwrap();
    let at = w.at("a.txt");
    let arrive = || {
        let part = w.at("../part");
        fs::write(&part, "aaa").unwrap();
        let time = UNIX_EPOCH + Duration::from_millis(m.modified_ms as u64);
        let f = fs::File::options().write(true).open(&part).unwrap();
        f.set_modified(time).unwrap();
        fs::rename(&part, &at).unwrap();
    };
    arrivals.begins(&at);
    arrive();
    assert_ne!(e.peek().0, before, "nobody has said where it is from");
    arrivals.ends(&at, &m, true);
    assert_eq!(e.peek().0, before);
    // Renamed.
    fs::rename(&at, w.at("new.txt")).unwrap();
    assert_ne!(e.peek().0, before);
    fs::rename(w.at("new.txt"), &at).unwrap();
    // Edited.
    fs::write(&at, "bbb").unwrap();
    assert_ne!(e.peek().0, before);
    // Edited before it was noted.
    fs::remove_file(&at).unwrap();
    m.write(&at).unwrap();
    let before = e.peek().0;
    arrivals.begins(&at);
    arrive();
    fs::write(&at, "bbb").unwrap();
    arrivals.ends(&at, &m, true);
    assert_ne!(e.peek().0, before);
}

/// With "Download only", a new copy of a mark stays a mark. But not if there
/// should not be any.
#[test]
fn switching_it_off_brings_every_new_mark() {
    let w = world();
    let m = mark(&w, "a.txt").unwrap();
    m.write(&w.at("copy.txt")).unwrap();
    let mut e = engine(&w);
    (e.options.mode, e.options.on_demand) = (Mode::DownloadOnly, false);
    e.options.shown = true;
    let writes = traffic(&w).0;
    for _ in 0..2 {
        let r = e.sync().unwrap();
        assert!(r.failed.is_empty(), "{r:?}");
    }
    for (p, _) in w.tree() {
        assert!(mark(&w, &p).is_none(), "{p}")
    }
    assert_eq!(fs::read(w.at("copy.txt")).unwrap(), b"aaa");
    assert_eq!(traffic(&w).0, writes, "nothing is sent");
}

/// While marks are being replaced, the folder is still shown.
#[test]
fn takes_turns_until_it_is_over() {
    let w = world();
    let turn = Turn::take(&w.folder()).unwrap();
    let done = Arc::new(AtomicBool::new(false));
    std::thread::scope(|s| {
        s.spawn(|| {
            let mut e = engine(&w);
            (e.options.on_demand, e.options.shown) = (false, true);
            e.sync().unwrap();
            done.store(true, SeqCst)
        });
        std::thread::sleep(Duration::from_millis(300));
        assert!(!done.load(SeqCst) && mark(&w, "a.txt").is_some());
        drop(turn)
    });
    assert!(mark(&w, "a.txt").is_none());
}

/// Deleting here only makes room. Whatever the rule for an ordinary folder is.
#[test]
fn deleting_here_deletes_nothing_on_drive() {
    let w = world();
    open(&w, "a.txt");
    sync(&w);
    let (all, writes) = {
        let d = w.drive.d();
        (d.tree(), d.writes)
    };
    fs::remove_file(w.at("a.txt")).unwrap();
    fs::remove_file(w.at("empty")).unwrap();
    fs::remove_dir_all(w.at("dir")).unwrap();
    for _ in 0..3 {
        sync(&w);
    }
    assert_eq!(w.paths(), ["a.txt", "b.txt", "dir", "dir/c.txt", "empty"]);
    assert!(mark(&w, "a.txt").is_some() && mark(&w, "dir/c.txt").is_some());
    // Everything at once, too. Nobody is asked: nothing can be lost.
    for p in ["a.txt", "b.txt", "empty"] {
        fs::remove_file(w.at(p)).unwrap()
    }
    fs::remove_dir_all(w.at("dir")).unwrap();
    let mut e = engine(&w);
    e.options.deletes = Deletes::Ask;
    e.options.delete_limit = 1;
    for _ in 0..3 {
        assert!(e.sync().unwrap().held.is_empty());
    }
    assert_eq!(w.paths().len(), 5);
    // While it is being switched off it is the same.
    fs::remove_file(w.at("b.txt")).unwrap();
    (e.options.on_demand, e.options.shown) = (false, true);
    for _ in 0..3 {
        e.sync().unwrap();
    }
    assert_eq!(w.read("b.txt"), "bbb");
    let d = w.drive.d();
    assert_eq!((d.tree(), d.writes), (all, writes));
}

#[test]
fn deletes_on_drive_only_when_asked_for() {
    let w = world();
    open(&w, "a.txt");
    sync(&w);
    let mut e = engine(&w);
    // An edit that was not sent goes to GoSync's trash, and is not lost.
    w.write("a.txt", "an edit");
    assert_eq!(e.delete("a.txt").unwrap(), 1);
    open(&w, "dir/c.txt");
    w.write("dir/new", "not on Drive yet");
    assert_eq!(e.delete("dir").unwrap(), 1);
    assert_eq!(e.delete("b.txt").unwrap(), 1);
    assert!(e.sync().unwrap().done.is_empty());
    assert_eq!(w.paths(), ["empty"]);
    assert_eq!(w.drive.d().tree().len(), 1);
    // They are in Drive's trash, not gone.
    assert_eq!(w.drive.d().trashed(), 4);
    let day = fs::read_dir(w.at(".gosync/trash")).unwrap().next();
    let day = day.unwrap().unwrap().path();
    let read = |p: &str| fs::read_to_string(day.join(p)).unwrap();
    assert_eq!(
        (read("a.txt"), read("dir/c.txt")),
        ("an edit".into(), "ccc".into())
    );
    assert_eq!(read("dir/new"), "not on Drive yet");
    assert!(!day.join("b.txt").exists());

    // Never everything, and never what nobody knows.
    w.write("mine", "mine");
    for p in ["", "mine", "nope", "empt"] {
        assert!(e.delete(p).is_err(), "{p}")
    }
    assert_eq!(
        (w.read("mine"), w.drive.d().tree().len()),
        ("mine".into(), 1)
    );
}

/// Cut off in the middle: it comes back, or is deleted. Nothing is lost.
#[test]
fn a_delete_can_be_cut_off() {
    for at in 1..=2 {
        let w = world();
        open(&w, "a.txt");
        sync(&w);
        w.write("a.txt", "an edit");
        let mut e = engine(&w);
        let mut n = 0;
        e.crash = Some(Box::new(move || {
            n += 1;
            n == at
        }));
        assert!(e.delete("a.txt").is_err());
        drop(e);
        for _ in 0..3 {
            sync(&w);
        }
        let here = w.at("a.txt").exists();
        let edit = here && w.read("a.txt") == "an edit"
            || w.at(".gosync/trash").exists();
        assert!(edit, "{at}: the edit is gone");
        let d = w.drive.d();
        assert_eq!(d.tree().contains_key("a.txt"), here, "{at}");
        assert_eq!(d.trashed(), 1, "{at}");
    }
}

/// They come and go with the document, and would come back for ever.
#[test]
fn lock_files_of_programs_are_not_sent() {
    let w = world();
    let names = [
        ".~lock.letter.odt#",
        "~$letter.docx",
        ".letter.txt.swp",
        ".goutputstream-AB12CD",
    ];
    for n in names {
        w.write(n, "me");
        w.write(&format!("dir/{n}"), "me");
    }
    // These only look a little like it.
    for n in ["~letter", "a.swp", ".swp", ".~lock.x", "lock#"] {
        w.write(n, n);
    }
    sync(&w);
    assert_eq!(w.drive.d().tree().len(), 5 + 5);
    for n in names {
        assert_eq!(w.read(n), "me");
        fs::remove_file(w.at(n)).unwrap();
    }
    sync(&w);
    assert!(names.iter().all(|n| !w.at(n).exists()));
}

/// A folder is deleted here, and a file gets its name, or the other way round.
/// Those are two things, and both are kept.
#[test]
fn something_else_gets_the_name() {
    let w = world();
    fs::remove_dir_all(w.at("dir")).unwrap();
    w.write("dir", "a file");
    fs::remove_file(w.at("a.txt")).unwrap();
    w.write("a.txt/new", "in a folder");
    for _ in 0..3 {
        sync(&w);
    }
    let there = w.drive.d().tree();
    assert_eq!(w.paths(), there.keys().cloned().collect::<Vec<_>>());
    for text in ["aaa", "bbb", "ccc", "a file", "in a folder"] {
        let is = |d: &Option<String>| d.as_deref() == Some(text);
        assert!(there.values().any(is), "{text}: {there:?}");
    }
    assert_eq!(w.drive.d().trashed(), 0);
}

/// Some programs save like this. It is an edit, and never a second file.
#[test]
fn deleted_and_written_again() {
    let w = world();
    open(&w, "a.txt");
    sync(&w);
    let (id, file) = (w.id("a.txt"), w.at("a.txt"));
    fs::remove_file(&file).unwrap();
    let mut e = engine(&w);
    let mut new = Some(file);
    // At the first step of the sync that brings it back.
    e.crash = Some(Box::new(move || {
        if let Some(f) = new.take() {
            fs::write(f, "written again").unwrap()
        }
        false
    }));
    e.sync().unwrap();
    drop(e);
    sync(&w);
    assert_eq!(w.paths(), ["a.txt", "b.txt", "dir", "dir/c.txt", "empty"]);
    assert_eq!(w.id("a.txt"), id);
    assert_eq!(w.read("a.txt"), "written again");
    let d = w.drive.d();
    assert_eq!(d.tree()["a.txt"].as_deref(), Some("written again"));
}
