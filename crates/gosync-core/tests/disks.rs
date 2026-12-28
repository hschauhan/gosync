// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Another disk is mounted inside the synced folder, and unplugged again.
//! Nothing on Drive may disappear because of that (#79).
mod common;
use common::*;
use gosync_core::local::PLUGGED;
use gosync_core::{Mode, Report};
use std::fs;
use std::process::Command;

/// Puts a disk in the place of a folder, and takes it away again.
trait Plug {
    fn plug(&self, w: &World, at: &str);
    fn unplug(&self, w: &World, at: &str);
}

/// Any computer can do this one.
struct Pretend;

impl Plug for Pretend {
    fn plug(&self, w: &World, at: &str) {
        // What is in the folder is hidden while the disk is there.
        fs::rename(w.at(at), w.dir.path().join("hidden")).unwrap();
        fs::create_dir(w.at(at)).unwrap();
        PLUGGED.with_borrow_mut(|p| p.push(w.at(at)));
    }

    fn unplug(&self, w: &World, at: &str) {
        PLUGGED.with_borrow_mut(Vec::clear);
        fs::remove_dir_all(w.at(at)).unwrap();
        fs::rename(w.dir.path().join("hidden"), w.at(at)).unwrap();
    }
}

/// A real one, in memory. Only root can do that.
struct Real;

impl Plug for Real {
    fn plug(&self, w: &World, at: &str) {
        let r = Command::new("mount")
            .args(["-t", "tmpfs", "tmpfs"])
            .arg(w.at(at))
            .status();
        assert!(r.unwrap().success(), "no root?")
    }

    fn unplug(&self, w: &World, at: &str) {
        let r = Command::new("umount").arg(w.at(at)).status();
        assert!(r.unwrap().success())
    }
}

fn sync(w: &World, mode: Mode) -> Report {
    let mut e = w.engine();
    e.options.mode = mode;
    let r = e.sync().unwrap();
    assert!(r.failed.is_empty() && r.held.is_empty(), "{r:?}");
    r
}

fn all(disk: &impl Plug) {
    for mode in [Mode::TwoWay, Mode::DownloadOnly] {
        never_synced(disk, mode);
        synced_before(disk, mode, false);
        synced_before(disk, mode, true);
    }
    beside_and_inside(disk);
    drive_changes_it(disk)
}

/// Its files do not go to Drive, and it is said why.
fn never_synced(disk: &impl Plug, mode: Mode) {
    let w = World::new();
    w.write("docs/a.txt", "a");
    fs::create_dir(w.at("usb")).unwrap();
    disk.plug(&w, "usb");
    w.write("usb/deep/film.txt", "film");
    w.write("usb/b.txt", "b");
    for _ in 0..2 {
        let r = sync(&w, mode);
        assert_eq!(r.issues.len(), 1, "{r:?}");
        assert!(r.issues[0].contains("usb: another drive is mounted here"));
    }
    let tree = w.drive.d().tree();
    assert!(!tree.keys().any(|p| p.starts_with("usb")), "{tree:?}");
    assert_eq!(w.read("usb/deep/film.txt"), "film", "left alone");
    disk.unplug(&w, "usb");
    let r = sync(&w, mode);
    assert!(r.issues.is_empty(), "{r:?}");
}

/// The version before this one has synced its files, and so they are on Drive.
/// `kept`: the folder below the disk is not empty.
fn synced_before(disk: &impl Plug, mode: Mode, kept: bool) {
    let w = World::new();
    for i in 0..100 {
        w.write(&format!("docs/{i}.txt"), &format!("d{i}"));
    }
    for i in 0..8 {
        w.write(&format!("usb/in/{i}.txt"), &format!("u{i}"));
    }
    sync(&w, Mode::TwoWay);
    let before = w.drive.d().tree();
    let trashed = w.drive.d().trashed();
    if !kept {
        fs::remove_dir_all(w.at("usb/in")).unwrap();
    }
    disk.plug(&w, "usb");
    w.write("usb/in/0.txt", "of the disk");
    sync(&w, mode);
    assert_eq!(w.drive.d().tree(), before);
    // Drive goes on meanwhile. Nothing is written to the disk.
    let id = w.id("usb/in/1.txt");
    w.drive.d().edit(&id, b"new on Drive");
    sync(&w, mode);
    assert!(!w.at("usb/in/1.txt").exists());
    disk.unplug(&w, "usb");
    for _ in 0..3 {
        sync(&w, mode);
    }
    // Everything is here and on Drive, and the newer one has won or stands
    // beside the old one.
    let there = w.drive.d().tree();
    assert!(before.keys().all(|p| there.contains_key(p)), "{there:?}");
    assert_eq!(w.drive.d().trashed(), trashed, "deleted on Drive");
    assert_eq!(w.read("usb/in/1.txt"), "new on Drive");
    assert_eq!(w.read("usb/in/7.txt"), "u7");
}

/// Everything else goes on, also around the disk, and also if Drive deletes the
/// folder that it is in.
fn beside_and_inside(disk: &impl Plug) {
    let w = World::new();
    w.write("docs/a.txt", "a");
    w.write("docs/usb/x.txt", "x");
    sync(&w, Mode::TwoWay);
    disk.plug(&w, "docs/usb");
    w.write("docs/usb/mine.txt", "only on the disk");
    w.write("docs/b.txt", "b");
    let id = w.id("docs/a.txt");
    w.drive.d().edit(&id, b"a2");
    sync(&w, Mode::TwoWay);
    assert_eq!(w.read("docs/a.txt"), "a2");
    assert!(w.drive.d().tree().contains_key("docs/b.txt"));
    let id = w.id("docs");
    w.drive.d().trash_it(&id);
    for _ in 0..3 {
        sync(&w, Mode::TwoWay);
    }
    assert_eq!(w.read("docs/usb/mine.txt"), "only on the disk");
    disk.unplug(&w, "docs/usb");
}

/// Meanwhile somebody adds files to that folder on Drive, moves some into it,
/// renames it or deletes it. The disk is left alone, and nothing gets lost.
fn drive_changes_it(disk: &impl Plug) {
    for what in ["add", "move in", "rename", "delete"] {
        let w = World::new();
        w.write("docs/a.txt", "a");
        w.write("usb/x.txt", "x");
        sync(&w, Mode::TwoWay);
        disk.plug(&w, "usb");
        w.write("usb/mine.txt", "only on the disk");
        sync(&w, Mode::TwoWay);
        let (usb, a) = (w.id("usb"), w.id("docs/a.txt"));
        match what {
            "add" => drop(w.drive.d().add(&usb, "new.txt", "new")),
            "move in" => drop(w.drive.d().mv(&a, &usb, "a.txt")),
            "rename" => drop(w.drive.d().mv(&usb, "root", "stick")),
            _ => drop(w.drive.d().trash_it(&usb)),
        }
        let there = w.drive.d().tree();
        for _ in 0..3 {
            let mut e = w.engine();
            e.sync().unwrap();
        }
        assert_eq!(w.drive.d().tree(), there, "{what}");
        assert_eq!(w.read("usb/mine.txt"), "only on the disk", "{what}");
        assert_eq!(fs::read_dir(w.at("usb")).unwrap().count(), 1, "{what}");
        disk.unplug(&w, "usb");
        for _ in 0..3 {
            let r = w.engine().sync().unwrap();
            assert!(r.failed.is_empty(), "{what}: {r:?}");
        }
        let now = w.drive.d().tree();
        assert!(there.keys().all(|p| now.contains_key(p)), "{what}: {now:?}");
        for p in there.keys() {
            assert!(w.at(p).exists(), "{what}: {p} is not here")
        }
    }
}

#[test]
fn an_unplugged_disk_deletes_nothing() {
    all(&Pretend)
}

#[test]
#[ignore = "needs root, for a computer that is only there for tests"]
fn an_unplugged_real_disk_deletes_nothing() {
    all(&Real)
}

/// The whole folder may be on another disk than the rest of the computer.
#[test]
fn the_synced_folder_can_be_a_disk() {
    let w = World::new();
    PLUGGED.with_borrow_mut(|p| p.push(w.folder()));
    w.write("docs/a.txt", "a");
    let r = sync(&w, Mode::TwoWay);
    assert!(r.issues.is_empty(), "{r:?}");
    assert!(w.drive.d().tree().contains_key("docs/a.txt"));
}
