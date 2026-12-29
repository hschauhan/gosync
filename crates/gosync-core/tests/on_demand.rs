// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Files on demand: only a mark is here, the content stays on Drive.
#![cfg(unix)]
mod common;
use common::*;
use gosync_core::local::Mark;
use gosync_core::{Deletes, Engine, Mode, Report, SyncError};
use std::fs;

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
    assert!(w.drive.d().in_trash(&b));
    assert!(mark(&w, "folder/x.txt").is_some());
    assert_eq!(w.drive.d().sent, 0);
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
    assert!(w.drive.d().in_trash(&b));
    assert_eq!(w.read("a.txt"), "bbb");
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
