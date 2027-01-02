// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! One test for each situation that a sync can get into.

mod common;
use common::*;
use gosync_core::store::Store;
use gosync_core::{Action, BothChanged, Deletes, Kind, Mode, SyncError};
use std::fs;

/// A folder and a drive that agree on: a.txt, docs/b.txt, docs/c.txt
fn synced() -> World {
    let w = World::new();
    w.write("a.txt", "aaa");
    w.write("docs/b.txt", "bbb");
    w.drive.d().add("root", "z.txt", "zzz");
    let docs = w.drive.d().mkdir("root", "docs");
    w.drive.d().add(&docs, "c.txt", "ccc");
    let r = w.engine().sync().unwrap();
    assert!(r.failed.is_empty() && r.issues.is_empty(), "{r:?}");
    same(&w);
    assert_eq!(
        w.paths(),
        ["a.txt", "docs", "docs/b.txt", "docs/c.txt", "z.txt"]
    );
    w
}

/// Both sides hold the same files with the same content.
fn same(w: &World) {
    assert_eq!(w.tree(), w.drive.d().tree());
}

/// One pass that must not have any failures.
fn sync(w: &World) -> gosync_core::Report {
    let r = w.engine().sync().unwrap();
    assert!(r.failed.is_empty(), "{r:?}");
    r
}

#[test]
fn second_pass_does_nothing() {
    let w = synced();
    let before = w.drive.d().writes;
    assert!(sync(&w).done.is_empty());
    assert_eq!(w.drive.d().writes, before);
}

#[test] // GoSync issue 50: a local edit was overwritten by the old Drive copy
fn local_edit_is_uploaded() {
    let w = synced();
    w.write("a.txt", "edited here");
    sync(&w);
    assert_eq!(w.read("a.txt"), "edited here");
    same(&w);
}

#[test] // the old regular sync ignored changed files in the top folder
fn drive_edit_in_top_folder_is_downloaded() {
    let w = synced();
    let id = w.id("a.txt");
    w.drive.d().edit(&id, b"edited there");
    sync(&w);
    assert_eq!(w.read("a.txt"), "edited there");
}

#[test]
fn conflict_keeps_both() {
    let w = synced();
    let id = w.id("a.txt");
    w.drive.d().edit(&id, b"theirs");
    w.write("a.txt", "mine");
    sync(&w);
    same(&w);
    assert_eq!(w.read("a.txt"), "theirs");
    let t = w.tree();
    let copy = t
        .iter()
        .find(|(p, _)| p.starts_with("a (conflict "))
        .expect("a conflict copy");
    assert!(copy.0.ends_with(").txt"));
    assert_eq!(copy.1.as_deref(), Some("mine"));
}

#[test]
fn an_edit_beats_a_deletion() {
    let w = synced();
    let (a, z) = (w.id("a.txt"), w.id("z.txt"));
    w.drive.d().trash_it(&a);
    w.write("a.txt", "still needed");
    fs::remove_file(w.at("z.txt")).unwrap();
    w.drive.d().edit(&z, b"also needed");
    sync(&w);
    assert_eq!(
        (w.read("a.txt"), w.read("z.txt")),
        ("still needed".into(), "also needed".into())
    );
    same(&w);
}

#[test]
fn deletions_go_to_the_trash() {
    let w = synced();
    let z = w.id("z.txt");
    w.drive.d().trash_it(&z);
    fs::remove_file(w.at("a.txt")).unwrap();
    sync(&w);
    same(&w);
    assert_eq!(w.paths(), ["docs", "docs/b.txt", "docs/c.txt"]);
    let day = fs::read_dir(w.at(".gosync/trash"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(fs::read_to_string(day.join("z.txt")).unwrap(), "zzz");
}

#[test]
fn local_moves_keep_their_drive_id() {
    let w = synced();
    let (docs, a) = (w.id("docs"), w.id("a.txt"));
    fs::rename(w.at("docs"), w.at("papers")).unwrap();
    fs::create_dir(w.at("new")).unwrap();
    fs::rename(w.at("a.txt"), w.at("new/a2.txt")).unwrap();
    let r = sync(&w);
    same(&w);
    assert_eq!((w.id("papers"), w.id("new/a2.txt")), (docs, a));
    assert!(
        !r.done
            .iter()
            .any(|x| matches!(x, Action::UploadNew { .. }) || x.deletes()),
        "{r:?}"
    );
}

#[test]
fn drive_moves_are_renames_here() {
    let w = synced();
    let (docs, a, z) = (w.id("docs"), w.id("a.txt"), w.id("z.txt"));
    // rename a folder, swap two files, and put a new folder where the old one
    // was
    w.drive.d().mv(&a, "root", "z.txt");
    w.drive.d().mv(&z, "root", "a.txt");
    let new = w.drive.d().mkdir("root", "docs");
    w.drive.d().mv(&docs, &new, "old");
    let r = sync(&w);
    same(&w);
    assert_eq!(w.read("a.txt"), "zzz");
    assert_eq!(w.read("docs/old/b.txt"), "bbb");
    assert!(
        !r.done.iter().any(|x| matches!(x, Action::Download { .. })),
        "{r:?}"
    );
}

#[test]
fn unmounted_folder_deletes_nothing() {
    let w = synced();
    fs::rename(w.folder(), w.dir.path().join("elsewhere")).unwrap();
    assert!(matches!(
        w.engine().sync(),
        Err(SyncError::FolderMissing(_))
    ));
    fs::create_dir(w.folder()).unwrap();
    assert!(matches!(
        w.engine().sync(),
        Err(SyncError::FolderMissing(_))
    ));
    assert_eq!(w.drive.d().tree().len(), 5);
}

#[test]
fn mass_deletion_waits_for_approval() {
    let w = World::new();
    for i in 0..30 {
        w.write(&format!("f/{i}.txt"), &format!("n{i}"));
    }
    sync(&w);
    for i in 0..20 {
        fs::remove_file(w.at(&format!("f/{i}.txt"))).unwrap();
    }
    w.write("new.txt", "other work goes on");
    let r = sync(&w);
    assert_eq!(r.held.len(), 20);
    assert_eq!(w.drive.d().tree().len(), 32);
    let mut e = w.engine();
    e.options.deletes = Deletes::Allow;
    e.sync().unwrap();
    same(&w);
    assert_eq!(w.drive.d().tree().len(), 12);
}

#[test]
fn download_only_never_changes_drive() {
    let w = synced();
    let before = w.drive.d().writes;
    let z = w.id("z.txt");
    w.drive.d().edit(&z, b"theirs");
    w.write("z.txt", "mine");
    w.write("a.txt", "edited here");
    w.write("new.txt", "new");
    fs::remove_dir_all(w.at("docs")).unwrap();
    let mut e = w.engine();
    e.options.mode = Mode::DownloadOnly;
    let r = e.sync().unwrap();
    assert!(r.not_sent > 0 && r.failed.is_empty(), "{r:?}");
    assert_eq!(w.drive.d().writes, before);
    assert_eq!(
        (w.read("a.txt"), w.read("z.txt")),
        ("edited here".into(), "theirs".into())
    );
    assert!(w.tree().values().any(|t| t.as_deref() == Some("mine")));
}

/// Both sides changed the same file. Whatever the user chose for that, Drive
/// stays as it is, and the version from here is not lost.
#[test]
fn download_only_when_both_sides_changed() {
    use BothChanged::*;
    for (rule, stays) in [
        (KeepBoth, "theirs"),
        (Drive, "theirs"),
        (Here, "mine"),
        (Newest, "mine"),
    ] {
        let w = synced();
        let (z, a) = (w.id("z.txt"), w.id("a.txt"));
        w.drive.d().edit(&z, b"theirs");
        w.drive.d().trash_it(&a);
        w.write("z.txt", "mine");
        w.write("a.txt", "mine, deleted there");
        let before = w.drive.d().writes;
        let mut e = w.engine();
        e.options.mode = Mode::DownloadOnly;
        e.options.rules.both_changed = rule;
        for _ in 0..3 {
            let r = e.sync().unwrap();
            assert!(r.failed.is_empty() && r.not_sent > 0, "{rule:?} {r:?}");
        }
        assert_eq!(w.drive.d().writes, before, "{rule:?}");
        assert_eq!(w.read("z.txt"), stays, "{rule:?}");
        assert_eq!(w.read("a.txt"), "mine, deleted there", "{rule:?}");
        let kept = everything(&w.at(""));
        assert!(kept.iter().any(|t| t == "mine"), "{rule:?} {kept:?}");
    }
}

/// The content of every file, also of those in the trash.
fn everything(dir: &std::path::Path) -> Vec<String> {
    let mut all = vec![];
    for e in fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            all.extend(everything(&p))
        } else {
            all.push(String::from_utf8_lossy(&fs::read(&p).unwrap()).into())
        }
    }
    all
}

#[test] // GoSync issue 6, and Drive's own oddities
fn awkward_items_are_left_alone_and_reported() {
    let w = synced();
    let docs = w.id("docs");
    let dup = w.drive.d().add("root", "a.txt", "second a");
    w.drive.d().add("root", "x/y", "slash");
    let gid = w.drive.d().fresh_id();
    w.drive.d().put(&gid, &docs, "Plan", Kind::Other, b"");
    w.write("na\u{ef}ve \u{1f600} [x]*.txt", "odd");
    let r = sync(&w);
    assert_eq!(r.issues.len(), 2, "{:?}", r.issues);
    assert_eq!(w.read("a.txt"), "aaa");
    assert!(sync(&w).done.is_empty());
    // the folder holds a Google Doc, so deleting it here must not delete that
    fs::remove_dir_all(w.at("docs")).unwrap();
    sync(&w);
    assert!(!w.drive.d().in_trash(&gid));
    assert!(w.at("docs").is_dir());
    // once the name is free, the second file arrives
    w.drive.d().mv(&dup, "root", "a2.txt");
    sync(&w);
    assert_eq!(w.read("a2.txt"), "second a");
}

#[cfg(unix)]
#[test]
fn link_in_place_of_a_folder_deletes_nothing() {
    let w = synced();
    fs::rename(w.at("docs"), w.dir.path().join("moved")).unwrap();
    std::os::unix::fs::symlink(w.dir.path().join("moved"), w.at("docs"))
        .unwrap();
    let r = sync(&w);
    assert!(r.done.is_empty() && r.issues.len() == 1, "{r:?}");
}

/// Such files are never synced, so they are only on Drive. They must not bring
/// a deleted folder back.
#[test]
fn system_files_do_not_keep_a_deleted_folder() {
    let w = synced();
    w.write("photos/inner/x.txt", "x");
    w.write("photos/y.txt", "y");
    sync(&w);
    let (top, inner) = (w.id("photos"), w.id("photos/inner"));
    let thumbs = w.drive.d().add(&inner, "Thumbs.db", "small pictures");
    w.drive.d().add(&top, ".DS_Store", "window");
    sync(&w);
    assert!(!w.at("photos/.DS_Store").exists());

    fs::remove_dir_all(w.at("photos")).unwrap();
    let r = sync(&w);
    assert!(
        !r.done.iter().any(|a| matches!(a, Action::Download { .. })),
        "{r:?}"
    );
    assert!(!w.at("photos").exists());
    let d = w.drive.d();
    assert!(d.in_trash(&top) && d.in_trash(&inner) && d.in_trash(&thumbs));
}

/// A real file that is new on Drive still keeps the folder.
#[test]
fn a_new_file_beside_system_files_keeps_the_folder() {
    let w = synced();
    w.write("photos/y.txt", "y");
    sync(&w);
    let top = w.id("photos");
    w.drive.d().add(&top, "Thumbs.db", "small pictures");
    let new = w.drive.d().add(&top, "new.txt", "from the phone");
    fs::remove_dir_all(w.at("photos")).unwrap();
    sync(&w);
    assert!(!w.drive.d().in_trash(&new));
    assert_eq!(w.read("photos/new.txt"), "from the phone");
}

#[test]
fn moved_out_of_my_drive_is_left_alone() {
    let w = synced();
    let a = w.id("a.txt");
    w.drive.d().items.get_mut(&a).unwrap().0.parent =
        Some("someone-elses".into());
    w.drive.d().log.push(a.clone());
    // the fake counts unknown parents as trash, Drive does not: tell the engine
    // the truth
    let f = w.drive.d().items[&a].0.clone();
    let mut e = w.engine();
    let _ = &mut e;
    let base = gosync_core::store::Store::open(&w.dir.path().join("record.db"))
        .unwrap();
    base.put_remote(&f).unwrap();
    let mirror = base.remote().unwrap();
    let v = gosync_core::plan::RemoteView::build(
        &mirror,
        "root",
        &base.base().unwrap(),
        Default::default(),
        &Default::default(),
    );
    assert_eq!(v.state(&a), &gosync_core::plan::State::Held);
    assert_eq!(v.issues.len(), 1);
}

#[test]
fn expired_token_and_lost_record_recover() {
    let w = synced();
    let z = w.id("z.txt");
    w.drive.d().trash_it(&z);
    w.drive.d().expired = true;
    sync(&w);
    same(&w);
    assert!(!w.at("z.txt").exists());
    for f in ["record.db", "record.db-wal", "record.db-shm"] {
        let _ = fs::remove_file(w.dir.path().join(f));
    }
    let r = sync(&w);
    assert!(
        r.done.iter().all(|a| matches!(a, Action::Adopt { .. })),
        "{r:?}"
    );
    same(&w);
}

#[test]
fn file_and_folder_with_one_name() {
    let w = synced();
    w.drive.d().add("root", "thing", "a file there");
    w.write("thing/inside.txt", "a folder here");
    sync(&w);
    same(&w);
    assert_eq!(w.read("thing"), "a file there");
    assert!(w
        .tree()
        .values()
        .any(|t| t.as_deref() == Some("a folder here")));
}

#[test]
fn a_large_deletion_can_be_undone() {
    for side in ["here", "there"] {
        let w = World::new();
        for i in 0..30 {
            w.write(&format!("f/{i}.txt"), &format!("n{i}"));
        }
        sync(&w);
        if side == "here" {
            fs::remove_dir_all(w.at("f")).unwrap();
        } else {
            let f = w.id("f");
            w.drive.d().trash_it(&f);
        }
        assert_eq!(sync(&w).held.len(), 30, "{side}");
        let mut e = w.engine();
        e.options.deletes = Deletes::Restore;
        let r = e.sync().unwrap();
        assert!(
            r.failed.is_empty() && !r.done.iter().any(|a| a.deletes()),
            "{r:?}"
        );
        same(&w);
        assert_eq!(w.paths().len(), 31, "{side}");
        assert!(sync(&w).done.is_empty());
    }
}

#[test]
fn unselected_folders_are_left_alone_on_both_sides() {
    let w = synced();
    let (docs, b) = (w.id("docs"), w.id("docs/b.txt"));
    let never = w.drive.d().mkdir("root", "never");
    w.drive.d().add(&never, "big.bin", "big");
    let go = || {
        let mut e = w.engine();
        e.options.picks.off = [docs.clone(), never.clone()].into();
        let r = e.sync().unwrap();
        assert!(r.failed.is_empty() && r.issues.is_empty(), "{r:?}");
        r
    };
    assert!(go().done.is_empty());
    assert!(!w.at("never").exists());
    // changes on either side stay where they are
    w.write("docs/b.txt", "mine");
    w.write("never/own.txt", "a folder here with the same name");
    w.drive.d().edit(&b, b"theirs");
    w.drive.d().trash_it(&b);
    fs::remove_file(w.at("docs/c.txt")).unwrap();
    let before = w.drive.d().writes;
    assert!(go().done.is_empty());
    assert_eq!(
        (w.read("docs/b.txt"), w.drive.d().writes),
        ("mine".into(), before)
    );
    // renamed on Drive while not selected
    w.drive.d().mv(&docs, "root", "papers");
    assert!(go().done.is_empty());
    // selected again: both sides come together, and nothing is lost
    sync(&w);
    same(&w);
    assert_eq!(w.read("papers/b.txt"), "mine");
    assert_eq!(w.read("never/big.bin"), "big");
    let mut e = w.engine();
    assert_eq!(
        e.folders()
            .unwrap()
            .iter()
            .map(|f| (f.path.as_str(), f.files))
            .collect::<Vec<_>>(),
        [("", 2), ("never", 2), ("papers", 1)]
    );
}

#[test]
fn one_subfolder_of_an_unticked_folder() {
    let w = World::new();
    let (deep, sib) = {
        let mut d = w.drive.d();
        d.add("root", "loose.txt", "loose");
        let a = d.mkdir("root", "A");
        d.add(&a, "a.txt", "a");
        let (b, sib) = (d.mkdir(&a, "B"), d.mkdir(&a, "Sibling"));
        d.add(&sib, "s.txt", "s");
        let deep = d.mkdir(&b, "Deep");
        d.add(&deep, "x.txt", "x");
        let no = d.mkdir(&deep, "No");
        d.add(&no, "n.txt", "n");
        (deep, sib)
    };
    let (root, no) = ("root".to_string(), w.id("A/B/Deep/No"));
    let go = |on: &[&String]| {
        let mut e = w.engine();
        e.options.picks = gosync_core::Picks {
            off: [root.clone(), no.clone()].into(),
            on: on.iter().map(|s| s.to_string()).collect(),
        };
        let r = e.sync().unwrap();
        assert!(r.failed.is_empty() && r.issues.is_empty(), "{r:?}");
        r
    };
    go(&[&deep]);
    assert_eq!(w.paths(), ["A", "A/B", "A/B/Deep", "A/B/Deep/x.txt"]);
    assert!(go(&[&deep]).done.is_empty());
    // only the picked folder takes part, in both directions
    for p in ["own.txt", "A/own.txt", "A/own/f.txt", "A/B/Deep/new.txt"] {
        w.write(p, p);
    }
    w.drive.d().add("root", "more.txt", "more");
    w.drive.d().add(&deep, "y.txt", "y");
    assert_eq!(go(&[&deep]).done.len(), 2);
    assert!(
        w.drive.d().tree().contains_key("A/B/Deep/new.txt")
            && !w.drive.d().tree().contains_key("A/own.txt")
    );
    assert!(w.at("A/B/Deep/y.txt").exists() && !w.at("more.txt").exists());
    // renames reach the other side, and the folder stays picked
    fs::rename(w.at("A/B/Deep"), w.at("A/B/Deeper")).unwrap();
    go(&[&deep]);
    assert_eq!(w.id("A/B/Deeper"), deep);
    let a = w.id("A");
    w.drive.d().mv(&a, "root", "AA");
    go(&[&deep]);
    assert!(
        w.at("AA/B/Deeper/x.txt").exists()
            && w.at("AA/own.txt").exists()
            && !w.at("A").exists()
    );
    // another choice: what is here stays, and is no longer touched
    let before = w.drive.d().writes;
    go(&[&sib]);
    fs::remove_file(w.at("AA/B/Deeper/x.txt")).unwrap();
    assert!(go(&[&sib]).done.is_empty());
    assert!(w.at("AA/Sibling/s.txt").exists() && w.drive.d().writes == before);
    // everything again
    sync(&w);
    same(&w);
}

#[test]
fn progress_counts_and_can_stop() {
    let w = World::new();
    for i in 0..10 {
        w.write(&format!("{i}.txt"), &format!("n{i}"));
    }
    let mut e = w.engine();
    e.progress = Some(Box::new(|p| p.done < 4));
    assert!(matches!(e.sync(), Err(SyncError::Stopped)));
    assert_eq!(w.drive.d().tree().len(), 4);
    let seen = std::sync::Arc::new(std::sync::Mutex::new(vec![]));
    let s = seen.clone();
    let mut e = w.engine();
    e.progress = Some(Box::new(move |p| {
        s.lock().unwrap().push((
            p.done,
            p.total,
            p.size,
            p.bytes_done,
            p.bytes_total,
        ));
        true
    }));
    e.sync().unwrap();
    assert_eq!(
        *seen.lock().unwrap(),
        (0..6)
            .map(|i| (i, 6, 2, 2 * i as u64, 12))
            .collect::<Vec<_>>()
    );
    same(&w);
}

#[test]
fn only_same_names_that_matter_are_reported() {
    let w = synced();
    let docs = w.id("docs");
    let (same, other) = {
        let mut d = w.drive.d();
        (
            d.add(&docs, "twin.txt", "one"),
            d.add(&docs, "twin.txt", "one"),
        )
    };
    let r = w.engine().sync().unwrap();
    assert!(
        r.issues.is_empty() && w.read("docs/twin.txt") == "one",
        "{:?}",
        r.issues
    );
    // which of the two is synced here does not matter: now they differ
    w.drive.d().edit(&same, b"two");
    let r = w.engine().sync().unwrap();
    assert_eq!(r.issues.len(), 1);
    let mut e = w.engine();
    e.options.picks.off.insert(docs.clone());
    assert!(e.sync().unwrap().issues.is_empty());
    w.drive.d().mv(&other, &docs, "second.txt");
    let r = w.engine().sync().unwrap();
    assert!(
        r.issues.is_empty()
            && w.at("docs/twin.txt").exists()
            && w.at("docs/second.txt").exists()
    );
}

#[test]
fn the_user_decides_who_wins() {
    use gosync_core::{BothChanged::*, OneSide::*, Rules};
    let go = |w: &World, rules: Rules| {
        for _ in 0..3 {
            let mut e = w.engine();
            e.options.rules = rules;
            let r = e.sync().unwrap();
            assert!(r.failed.is_empty() && r.held.is_empty(), "{r:?}");
        }
        same(w);
    };
    let trash = |w: &World| {
        common::tree(&w.at(".gosync"))
            .into_iter()
            .filter(|(p, _)| p.starts_with("trash"))
            .filter_map(|(_, t)| t)
            .collect::<Vec<_>>()
    };
    for (rule, newer_here, wins) in [
        (Drive, true, "theirs"),
        (Here, false, "mine"),
        (Newest, false, "theirs"),
        (Newest, true, "mine"),
    ] {
        let w = synced();
        let id = w.id("a.txt");
        w.write("a.txt", "mine");
        w.drive.d().edit(&id, b"theirs");
        let there = w.drive.d().items[&id].0.modified_ms as u64;
        let f = fs::File::options().write(true).open(w.at("a.txt")).unwrap();
        f.set_modified(
            std::time::UNIX_EPOCH
                + std::time::Duration::from_millis(if newer_here {
                    there + 50
                } else {
                    there - 50
                }),
        )
        .unwrap();
        go(
            &w,
            Rules {
                both_changed: rule,
                ..Default::default()
            },
        );
        assert_eq!(
            (w.read("a.txt").as_str(), w.id("a.txt") == id),
            (wins, true),
            "{rule:?}"
        );
        assert!(!w.paths().iter().any(|p| p.contains("conflict")));
        assert_eq!(
            trash(&w),
            if wins == "theirs" {
                vec!["mine".to_string()]
            } else {
                vec![]
            }
        );
    }
    // an edited file is never deleted, whatever the rules
    for both_changed in [KeepBoth, Newest, Drive, Here] {
        let w = synced();
        let (a, b) = (w.id("a.txt"), w.id("docs/b.txt"));
        fs::remove_file(w.at("a.txt")).unwrap();
        w.drive.d().edit(&a, b"theirs");
        w.write("docs/b.txt", "mine");
        w.drive.d().trash_it(&b);
        go(
            &w,
            Rules {
                both_changed,
                ..Default::default()
            },
        );
        assert_eq!(
            (w.read("a.txt").as_str(), w.read("docs/b.txt").as_str()),
            ("theirs", "mine")
        );
    }
    // deletions that are taken back
    let w = synced();
    let b = w.id("docs/b.txt");
    fs::remove_file(w.at("a.txt")).unwrap();
    w.drive.d().trash_it(&b);
    let before = w.paths().len();
    go(
        &w,
        Rules {
            deleted_here: BringBack,
            deleted_on_drive: BringBack,
            ..Default::default()
        },
    );
    assert!(
        w.at("a.txt").exists()
            && w.at("docs/b.txt").exists()
            && w.paths().len() == before + 1
    );
    let docs = w.id("docs");
    w.drive.d().trash_it(&docs);
    go(
        &w,
        Rules {
            deleted_on_drive: BringBack,
            ..Default::default()
        },
    );
    assert!(w.at("docs/b.txt").exists());
    fs::remove_dir_all(w.at("docs")).unwrap();
    go(
        &w,
        Rules {
            deleted_here: BringBack,
            ..Default::default()
        },
    );
    assert!(w.at("docs/b.txt").exists());
}

#[test]
fn progress_counts_earlier_passes_until_all_is_synced() {
    let w = World::new();
    for i in 0..4 {
        w.drive.d().add("root", &format!("{i}.txt"), "12345");
    }
    let look = |stop: usize| {
        let seen = std::sync::Arc::new(std::sync::Mutex::new(vec![]));
        let s = seen.clone();
        let mut e = w.engine();
        e.progress = Some(Box::new(move |p| {
            s.lock().unwrap().push(
                p.whole
                    .map(|w| (w.files_done, w.files, w.bytes_done, w.bytes)),
            );
            p.done < stop
        }));
        let _ = e.sync();
        let v = seen.lock().unwrap().clone();
        v
    };
    assert_eq!(
        look(2),
        [
            Some((0, 4, 0, 20)),
            Some((1, 4, 5, 20)),
            Some((2, 4, 10, 20))
        ]
    );
    assert_eq!(
        look(9),
        [Some((2, 4, 10, 20)), Some((3, 4, 15, 20))],
        "a restart does not begin at zero"
    );
    // later passes count only what is new
    w.drive.d().add("root", "new.txt", "1");
    assert_eq!(look(9), [None]);
}

#[test]
fn a_cut_off_download_goes_on() {
    let w = World::new();
    let text = "0123456789".repeat(10);
    let id = w.drive.d().add("root", "big.txt", &text);
    let parts = || {
        fs::read_dir(w.at(".gosync/tmp"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect::<Vec<_>>()
    };
    // the last request of a first pass is the download
    let cut = || {
        (0..)
            .find(|n| {
                {
                    let mut d = w.drive.d();
                    d.fail_in = Some(*n);
                    d.fail_after = true;
                }
                assert!(matches!(
                    w.engine().sync(),
                    Err(SyncError::Remote(gosync_core::RemoteError::Offline))
                ));
                parts()
                    .first()
                    .is_some_and(|p| fs::metadata(p).unwrap().len() == 50)
            })
            .unwrap()
    };
    cut();
    assert!(!w.at("big.txt").exists());
    {
        let mut d = w.drive.d();
        d.fail_in = None;
        d.sent = 0;
    }
    sync(&w);
    assert_eq!(
        (w.read("big.txt"), w.drive.d().sent),
        (text.clone(), 50),
        "only the rest is sent"
    );
    // a damaged first part is noticed, and the file is fetched again
    w.drive.d().edit(&id, text.replace('0', "x").as_bytes());
    cut();
    fs::write(&parts()[0], "z".repeat(50)).unwrap();
    w.drive.d().fail_in = None;
    sync(&w);
    assert_eq!(w.read("big.txt"), text.replace('0', "x"));
    // changed on Drive meanwhile: the old part is of no use
    w.drive.d().edit(&id, text.replace('1', "y").as_bytes());
    cut();
    w.drive.d().edit(&id, text.replace('2', "y").as_bytes());
    w.drive.d().fail_in = None;
    sync(&w);
    assert_eq!(w.read("big.txt"), text.replace('2', "y"));
    assert!(parts().is_empty());
}

#[test]
fn a_full_disk_is_never_filled_up() {
    let w = World::new();
    w.drive.d().add("root", "a.txt", "aaa");
    let mut e = w.engine();
    e.options.keep_free = u64::MAX / 2;
    let r = e.sync().unwrap();
    assert!(
        r.failed.len() == 1 && r.failed[0].1.contains("free space"),
        "{r:?}"
    );
    assert!(!w.at("a.txt").exists());
}

#[test]
fn three_downloads_at_a_time() {
    use std::sync::{Arc, Mutex};
    let w = World::new();
    let text = |i: usize| format!("file {i} ").repeat(40);
    for i in 0..9 {
        w.drive.d().add("root", &format!("f{i}.txt"), &text(i));
    }
    let run = |stop: usize| {
        let seen = Arc::new(Mutex::new(vec![]));
        let s = seen.clone();
        let mut e = w.engine();
        e.options.lanes = 3.into();
        e.progress = Some(Box::new(move |p| {
            assert!(
                p.active.iter().any(|a| a.action == p.next)
                    && p.active.iter().all(|a| a.size > 0)
            );
            s.lock().unwrap().push((
                p.done,
                p.total,
                p.active.len(),
                p.finished.len(),
            ));
            p.done < stop
        }));
        let r = e.sync();
        let v = seen.lock().unwrap().clone();
        (r, v)
    };
    // stopped by the user half way
    let (r, seen) = run(4);
    assert!(
        matches!(r, Err(SyncError::Stopped))
            && seen.iter().map(|s| s.2).max() == Some(3),
        "{seen:?}"
    );
    assert_eq!(w.paths().len(), 4);
    // the connection breaks during one of them
    {
        let mut d = w.drive.d();
        d.fail_in = Some(4);
        d.fail_after = true;
    }
    assert!(matches!(
        run(99).0,
        Err(SyncError::Remote(gosync_core::RemoteError::Offline))
    ));
    w.drive.d().fail_in = None;
    let had = w.paths().len();
    let (r, seen) = run(99);
    let r = r.unwrap();
    assert!(r.failed.is_empty() && r.done.len() == 9 - had, "{r:?}");
    assert!(
        seen.iter().all(|s| s.1 == 9 - had),
        "the total stays: {seen:?}"
    );
    assert_eq!(
        seen.iter().map(|s| s.3).sum::<usize>() + 1,
        r.done.len(),
        "each one is told once, the last by the report"
    );
    for i in 0..9 {
        assert_eq!(w.read(&format!("f{i}.txt")), text(i));
    }
    assert_eq!(fs::read_dir(w.at(".gosync/tmp")).unwrap().count(), 0);
    same(&w);
}

#[test]
fn downloads_really_overlap() {
    // Counted, not measured: a busy computer is slow with everything.
    let most = |lanes: usize| {
        let w = World::new();
        w.engine().sync().unwrap();
        for i in 0..9 {
            w.drive.d().add("root", &format!("f{i}.txt"), "x");
        }
        w.drive.d().delay = std::time::Duration::from_millis(60);
        let mut e = w.engine();
        e.options.lanes = lanes.into();
        e.sync().unwrap();
        w.drive.d().delay = Default::default();
        same(&w);
        let most = w.drive.d().most;
        most
    };
    assert_eq!(most(1), 1);
    let three = most(3);
    assert!((2..=3).contains(&three), "{three}");
}

/// The user moves the slider while files are on their way.
#[test]
fn lanes_can_be_changed_during_a_pass() {
    use std::sync::{Arc, Mutex};
    let w = World::new();
    for i in 0..30 {
        w.drive.d().add("root", &format!("f{i}.txt"), "x");
    }
    w.drive.d().delay = std::time::Duration::from_millis(15);
    let mut e = w.engine();
    e.options.lanes = 1.into();
    let (lanes, seen) = (e.options.lanes.clone(), Arc::new(Mutex::new(vec![])));
    let log = seen.clone();
    e.progress = Some(Box::new(move |p| {
        log.lock().unwrap().push((p.done, p.active.len()));
        match p.done {
            5 => lanes.set(6),
            20 => lanes.set(2),
            _ => {}
        }
        true
    }));
    assert_eq!(e.sync().unwrap().done.len(), 30);
    w.drive.d().delay = Default::default();
    let seen = seen.lock().unwrap();
    let most = |from: usize, to: usize| {
        let part = seen.iter().filter(|s| (from..to).contains(&s.0));
        part.map(|s| s.1).max().unwrap()
    };
    assert_eq!((most(0, 5), most(6, 20)), (1, 6), "{seen:?}");
    // the ones on their way were finished, then only two at a time
    assert!(most(26, 30) <= 2, "{seen:?}");
    same(&w);
}

#[test]
fn a_damaged_upload_is_sent_again() {
    let w = synced();
    w.write("new.txt", "brand new");
    w.write("a.txt", "edited");
    // both arrive damaged, and arrive well the second time
    w.drive.d().garble = 2;
    let r = w.engine().sync().unwrap();
    assert!(r.failed.is_empty() && w.drive.d().garble == 0, "{r:?}");
    same(&w);
    assert_eq!(
        (w.read("new.txt"), w.read("a.txt")),
        ("brand new".into(), "edited".into())
    );
    assert_eq!(w.paths().len(), w.drive.d().tree().len(), "no copies");

    // it never arrives well: reported, not repeated forever, and the file here
    // is not touched
    w.write("a.txt", "once more");
    w.drive.d().garble = usize::MAX;
    let before = w.drive.d().writes;
    let r = w.engine().sync().unwrap();
    assert!(
        r.failed.len() == 1 && r.failed[0].1.contains("damaged"),
        "{r:?}"
    );
    assert!(w.drive.d().writes - before < 10 && w.read("a.txt") == "once more");
    // later it works again
    w.drive.d().garble = 0;
    assert!(w.engine().sync().unwrap().failed.is_empty());
    same(&w);
    assert!(!w.paths().iter().any(|p| p.contains("conflict")));
}

/// Changes `w` when the third file has arrived, and returns what was done, in
/// order.
fn meddle(
    w: &World,
    look: std::time::Duration,
    change: impl Fn() + Send + 'static,
) -> Vec<Action> {
    // A second long, so that a busy computer has time to look around too.
    for i in 0..160 {
        w.drive.d().add("root", &format!("big{i:03}.bin"), "x");
    }
    w.drive.d().delay = std::time::Duration::from_millis(25);
    let mut e = w.engine();
    e.options.lanes = 4.into();
    e.options.look_every = look;
    let mut once = false;
    e.progress = Some(Box::new(move |p| {
        if p.done >= 3 && !once {
            once = true;
            change();
        }
        true
    }));
    let r = e.sync().unwrap();
    w.drive.d().delay = Default::default();
    assert!(r.failed.is_empty(), "{r:?}");
    same(w);
    r.done
}

/// Downloads many small files, and changes something here after the third one.
/// Returns what was done, in order. Once the changes are on Drive, the rest of
/// the files comes quickly: a busy computer has all the time it needs.
fn save_meanwhile(
    lanes: usize,
    each: std::time::Duration,
    show: std::time::Duration,
) -> Vec<Action> {
    let w = synced();
    for i in 0..500 {
        w.drive.d().add("root", &format!("big{i:03}.bin"), "x");
    }
    w.drive.d().delay = each;
    let mut e = w.engine();
    e.options.lanes = lanes.into();
    e.options.look_every = std::time::Duration::from_millis(10);
    let (root, drive) = (w.folder(), w.drive.clone());
    let (mut once, mut sent) = (false, 0);
    // The break until the next look is 20 times as long as a look took. On a
    // busy computer the files must come slower too, or all are there by then.
    let (start, mut first) = (std::time::Instant::now(), None);
    e.progress = Some(Box::new(move |p| {
        let look = *first.get_or_insert_with(|| start.elapsed());
        if p.done >= 3 && !once {
            once = true;
            fs::write(root.join("new.txt"), "brand new").unwrap();
            fs::write(root.join("a.txt"), "edited meanwhile").unwrap();
            fs::create_dir(root.join("Fresh")).unwrap();
            fs::write(root.join("Fresh/in.txt"), "inside").unwrap();
        }
        let up = |a: &&Action| {
            matches!(a, Action::UploadNew { .. } | Action::UploadEdit { .. })
        };
        sent += p.finished.iter().filter(up).count();
        if sent < 3 {
            std::thread::sleep(show.max(look / 3))
        } else {
            drive.d().delay = Default::default()
        }
        true
    }));
    let r = e.sync().unwrap();
    w.drive.d().delay = Default::default();
    assert!(r.failed.is_empty(), "{r:?}");
    same(&w);
    r.done
}

fn went_up_meanwhile(done: &[Action]) {
    let at = |f: &dyn Fn(&Action) -> bool| done.iter().position(f).unwrap();
    let last = done
        .iter()
        .rposition(|a| matches!(a, Action::Download { .. }))
        .unwrap();
    for p in ["new.txt", "Fresh/in.txt"] {
        let n = at(&|a| matches!(a, Action::UploadNew { path } if path == p));
        assert!(
            n + 10 < last,
            "{p} was number {n}, the last download {last}"
        );
    }
    assert!(
        at(
            &|a| matches!(a, Action::UploadEdit { path, .. } if path == "a.txt")
        ) + 10
            < last
    );
}

#[test]
fn changes_go_up_while_a_long_download_runs() {
    let ms = std::time::Duration::from_millis;
    went_up_meanwhile(&save_meanwhile(4, ms(25), ms(0)));
}

/// The next small file is always there before GoSync has shown the last one.
/// What the user saves must not wait until all of them have arrived.
#[test]
fn changes_go_up_while_many_small_files_arrive() {
    let ms = std::time::Duration::from_millis;
    for lanes in [1, 4] {
        went_up_meanwhile(&save_meanwhile(lanes, ms(0), ms(5)));
    }
}

#[test]
fn a_slow_large_deletion_is_still_one() {
    let w = synced();
    for i in 0..30 {
        w.write(&format!("Many/m{i}.txt"), &format!("m{i}"));
    }
    sync(&w);
    let mut e = w.engine();
    e.options.calm = std::time::Duration::from_millis(300);
    // GoSync looks again and again while the files disappear
    for i in 0..30 {
        fs::remove_file(w.at(&format!("Many/m{i}.txt"))).unwrap();
        if i % 5 == 0 {
            let r = e.sync().unwrap();
            assert!(r.done.is_empty() && r.fresh > 0, "{r:?}");
        }
    }
    e.sync().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(350));
    let r = e.sync().unwrap();
    assert!(
        r.held.len() == 30 && r.fresh == 0 && r.done.is_empty(),
        "{r:?}"
    );
    assert_eq!(
        w.drive
            .d()
            .tree()
            .keys()
            .filter(|p| p.starts_with("Many/"))
            .count(),
        30
    );
}

#[test]
fn a_file_that_is_being_written_waits() {
    let w = rested();
    let mut e = w.engine();
    e.options.calm = std::time::Duration::from_millis(300);
    w.write("draft.txt", "half");
    let r = e.sync().unwrap();
    assert!(r.writing == 1 && r.done.is_empty(), "{r:?}");
    std::thread::sleep(std::time::Duration::from_millis(350));
    assert_eq!(
        e.sync().unwrap().done,
        [Action::UploadNew {
            path: "draft.txt".into()
        }]
    );
}

#[test]
fn new_folders_do_not_hold_up_the_files() {
    let w = synced();
    for i in 0..12 {
        w.write(&format!("Top/F{i}/x.txt"), "x");
    }
    // one that is on Drive, but was cut off before it was recorded, and one
    // from Drive
    w.drive.d().mkdir("root", "Cut off");
    fs::create_dir(w.at("Cut off")).unwrap();
    w.drive.d().mkdir("root", "From Drive");
    let done = meddle(&w, std::time::Duration::from_secs(60), || {});
    let first = |f: &dyn Fn(&Action) -> bool| done.iter().position(f).unwrap();
    let last_folder = done
        .iter()
        .rposition(|a| matches!(a, Action::MakeRemoteFolder { .. }))
        .unwrap();
    assert!(
        first(&|a| matches!(a, Action::Download { .. })) < last_folder,
        "{done:?}"
    );
    // parents before children
    assert_eq!(
        first(
            &|a| matches!(a, Action::MakeRemoteFolder { path } if path == "Top")
        ),
        first(&|a| matches!(a, Action::MakeRemoteFolder { .. }))
    );
    let last_download = done
        .iter()
        .rposition(|a| matches!(a, Action::Download { .. }))
        .unwrap();
    assert!(
        first(&|a| matches!(a, Action::UploadNew { .. })) < last_download,
        "{done:?}"
    );
}

/// Gives a file this content, but the size and time of before.
#[cfg(unix)]
fn sneak(w: &World, path: &str, data: &str) {
    let time = fs::metadata(w.at(path)).unwrap().modified().unwrap();
    assert_eq!(w.read(path).len(), data.len());
    let new = w.dir.path().join("elsewhere");
    fs::write(&new, data).unwrap();
    let f = fs::File::options().write(true).open(&new).unwrap();
    f.set_modified(time).unwrap();
    fs::rename(new, w.at(path)).unwrap();
}

/// Lets all files be old enough to be trusted without reading them again.
#[cfg(unix)]
fn aged() -> World {
    let w = synced();
    for p in ["a.txt", "z.txt", "docs/b.txt", "docs/c.txt"] {
        let f = fs::File::options().write(true).open(w.at(p)).unwrap();
        f.set_modified(
            std::time::SystemTime::UNIX_EPOCH
                + std::time::Duration::from_secs(1_700_000_000),
        )
        .unwrap();
    }
    sync(&w);
    std::thread::sleep(std::time::Duration::from_millis(50));
    w
}

#[cfg(unix)]
#[test] // two files of the same size and time that swap their names
fn a_change_with_the_old_time_is_noticed() {
    let w = aged();
    fs::rename(w.at("a.txt"), w.at("t")).unwrap();
    fs::rename(w.at("z.txt"), w.at("a.txt")).unwrap();
    fs::rename(w.at("t"), w.at("z.txt")).unwrap();
    let print = gosync_core::local::fingerprint(&w.folder(), 0);
    sneak(&w, "docs/b.txt", "new");
    assert_ne!(print, gosync_core::local::fingerprint(&w.folder(), 0));
    sync(&w);
    assert_eq!(w.read("docs/b.txt"), "new");
    assert_eq!(
        (w.read("a.txt"), w.read("z.txt")),
        ("zzz".into(), "aaa".into())
    );
    same(&w);
}

#[cfg(unix)]
#[test] // the same, just before the version from Drive would replace it
fn a_change_with_the_old_time_is_not_replaced() {
    let w = aged();
    let id = w.id("a.txt");
    w.drive.d().edit(&id, b"theirs");
    let mut e = w.engine();
    let (root, mut done) = (w.folder(), false);
    let other = w.dir.path().join("elsewhere");
    let time = fs::metadata(w.at("a.txt")).unwrap().modified().unwrap();
    // As soon as the download has begun.
    e.crash = Some(Box::new(move || {
        let loading = fs::read_dir(root.join(".gosync/tmp"))
            .is_ok_and(|mut d| d.next().is_some());
        if loading && !done {
            done = true;
            fs::write(&other, "new").unwrap();
            let f = fs::File::options().write(true).open(&other).unwrap();
            f.set_modified(time).unwrap();
            fs::rename(&other, root.join("a.txt")).unwrap();
        }
        false
    }));
    e.sync().unwrap();
    drop(e);
    sync(&w);
    sync(&w);
    let all: Vec<_> = w.tree().into_values().flatten().collect();
    assert!(
        all.contains(&"new".into()) && all.contains(&"theirs".into()),
        "{all:?}"
    );
    same(&w);
}

#[cfg(unix)]
#[test] // the caution must not cost a second reading of a large Drive
fn downloads_are_not_read_again() {
    let w = World::new();
    for i in 0..20 {
        w.drive.d().add("root", &format!("{i}.txt"), "text");
    }
    // On UFS each one once, see `put_in_place`.
    let df = std::process::Command::new("df")
        .arg("-T")
        .arg(w.dir.path())
        .output()
        .unwrap();
    let ufs = String::from_utf8_lossy(&df.stdout).contains(" ufs ");
    let mut again = 0;
    for n in 0..5 {
        let mut e = w.engine();
        e.sync().unwrap();
        let read = e.looking.get().files;
        again += read;
        assert!(
            read == 0 || ufs && n < 2 && again <= 20,
            "{read} read again in pass {n}"
        );
    }
    // A record from an older version was made just before the last rename.
    let db =
        rusqlite::Connection::open(w.dir.path().join("record.db")).unwrap();
    db.execute_batch(
        "DELETE FROM meta WHERE key='change_times';
        UPDATE base SET checked_ns = checked_ns - 300000000;",
    )
    .unwrap();
    drop(db);
    let mut e = w.engine();
    e.sync().unwrap();
    assert_eq!(
        e.looking.get().files,
        0,
        "everything is read after an update"
    );
}

/// The list has to be there quickly, also for very many changes.
#[test]
#[ignore = "only to measure"]
fn many_changes_are_listed_quickly() {
    let w = World::new();
    for i in 0..4_000 {
        w.write(&format!("old {}/{i}.txt", i % 200), &format!("text {i}"));
    }
    let begin = std::time::Instant::now();
    sync(&w);
    println!("synced in {:?}", begin.elapsed());
    // Moved one by one, renamed as whole folders, deleted, and new.
    for i in 0..600 {
        let from = w.at(&format!("old {}/{i}.txt", i % 200));
        w.write("moved/x", "");
        fs::rename(from, w.at(&format!("moved/{i}.txt"))).unwrap();
    }
    for i in 0..50 {
        fs::rename(w.at(&format!("old {i}")), w.at(&format!("new {i}")))
            .unwrap();
    }
    for i in 60..80 {
        fs::remove_dir_all(w.at(&format!("old {i}"))).unwrap();
    }
    for i in 0..2_000 {
        w.write(&format!("fresh {}/{i}.txt", i % 100), &format!("new {i}"));
    }
    let mut e = w.engine();
    e.options.mode = Mode::DownloadOnly;
    let begin = std::time::Instant::now();
    let list = e.unsent().unwrap();
    println!("{} changes in {:?}", list.len(), begin.elapsed());
}

/// An edit arrives on Drive, but that is not noted: a crash, or the answer got
/// lost. Then the user undoes the edit. What is on Drive is our own upload, no
/// newer version from somewhere else.
#[test]
fn an_edit_that_was_undone_stays_undone() {
    for lost_answer in [true, false] {
        let mut cut = 0;
        for moment in 0..12 {
            let w = World::new();
            w.write("a.txt", "old");
            w.engine().sync().unwrap();
            w.write("a.txt", "edited");
            let mut e = w.engine();
            if lost_answer {
                let mut d = w.drive.d();
                (d.fail_in, d.fail_after) = (Some(moment), true);
            } else {
                let mut left = moment;
                e.crash = Some(Box::new(move || {
                    let now = left == 0;
                    left = left.saturating_sub(1);
                    now
                }));
            }
            let r = e.sync();
            drop(e);
            w.drive.d().fail_in = None;
            let there = w.drive.d().tree()["a.txt"].clone().unwrap();
            cut += (r.is_err() && there == "edited") as usize;
            w.write("a.txt", "old");
            w.engine().sync().unwrap();
            w.engine().sync().unwrap();
            assert_eq!(w.read("a.txt"), "old", "moment {moment}");
            assert_eq!(w.tree(), w.drive.d().tree());
        }
        assert!(cut > 0, "it was never cut off at the right moment");
    }
}

/// The same, but somebody else has changed it on Drive after our upload. Then
/// both versions are kept.
#[test]
fn an_undone_edit_and_a_new_one_on_drive() {
    let w = World::new();
    w.write("a.txt", "old");
    w.engine().sync().unwrap();
    w.write("a.txt", "edited");
    let mut e = w.engine();
    let mut left = 2;
    e.crash = Some(Box::new(move || {
        left -= 1;
        left == 0
    }));
    e.sync().unwrap_err();
    drop(e);
    assert_eq!(w.drive.d().tree()["a.txt"].as_deref(), Some("edited"));
    let id = w.id("a.txt");
    w.drive.d().edit(&id, b"theirs");
    w.write("a.txt", "mine");
    for _ in 0..3 {
        w.engine().sync().unwrap();
    }
    let t = w.tree();
    assert_eq!(t["a.txt"].as_deref(), Some("theirs"));
    assert!(t.values().flatten().any(|t| t == "mine"), "{t:?}");
    assert_eq!(t, w.drive.d().tree());
}

/// After a power cut, whatever is in the record must be on the disk too.
/// Otherwise it would look as if the user had deleted it, and it would go to
/// the trash on Drive.
#[test]
fn on_the_disk_before_the_record() {
    use gosync_core::engine::ON_DISK;
    let w = World::new();
    // Downloaded, sent, the same on both sides, and moved.
    let dir = w.drive.d().mkdir("root", "dir");
    w.drive.d().add(&dir, "down.txt", "down");
    let old = w.drive.d().add("root", "old.txt", "old");
    w.drive.d().add("root", "same.txt", "same");
    w.write("same.txt", "same");
    w.write("mine/up.txt", "up");
    let check = |paths: &[&str]| {
        let mut e = w.engine();
        let here = w.folder();
        ON_DISK.take();
        // At each step: what is in the record was waited for before.
        let record = w.dir.path().join("record.db");
        e.crash = Some(Box::new(move || {
            let base = Store::open(&record).unwrap().base().unwrap();
            ON_DISK.with_borrow(|all| {
                for p in base.by_path.keys().filter(|p| !p.contains("old")) {
                    let up = here.join(p);
                    let up = up.parent().unwrap();
                    assert!(all.iter().any(|a| a == up), "{p}: its name");
                    let own = here.join(p);
                    assert!(all.contains(&own), "{p}: itself");
                }
            });
            false
        }));
        e.sync().unwrap();
        drop(e);
        for p in paths {
            let p = w.at(p);
            ON_DISK.with_borrow(|all| assert!(all.contains(&p), "{p:?}"));
        }
    };
    check(&["dir", "dir/down.txt", "mine/up.txt", "same.txt", "mine"]);
    w.drive.d().mv(&old, &dir, "old2.txt");
    ON_DISK.take();
    w.engine().sync().unwrap();
    ON_DISK.with_borrow(|all| {
        assert!(all.contains(&w.at("dir")) && all.contains(&w.folder()))
    });
    assert_eq!(w.read("dir/old2.txt"), "old");
}

/// Somebody copies a large film into the folder. It is not read before it is
/// complete, for it would have changed again by the end, and nothing is said
/// about it. Then it goes up once.
#[test]
fn a_film_that_is_being_copied_is_read_once() {
    use std::io::Write;
    use std::time::{Duration, Instant};
    let w = rested();
    std::thread::sleep(Duration::from_millis(1200));
    let mut e = w.engine();
    // A busy computer can stand still for a while between two parts.
    e.options.calm = Duration::from_millis(1500);
    e.sync().unwrap();
    let before = e.peek();
    assert!(!before.1);
    let writes = w.drive.d().writes;
    let part = vec![7; 4_000_000];
    let mut f = fs::File::create(w.at("film.mkv")).unwrap();
    let (begin, mut parts) = (Instant::now(), 0);
    while begin.elapsed() < Duration::from_secs(4) {
        f.write_all(&part).unwrap();
        parts += 1;
        let r = e.sync().unwrap();
        assert!(r.writing == 1 && r.done.is_empty(), "{r:?}");
        assert!(r.failed.is_empty() && r.issues.is_empty(), "{r:?}");
        // The few bytes are other files.
        assert!(e.looking.get().bytes < 1000, "read too early");
        // So no new pass begins because of it, but somebody looks again.
        f.write_all(&part[..1]).unwrap();
        assert_eq!(e.peek(), (before.0, true));
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(f);
    assert_eq!(w.drive.d().writes, writes);
    std::thread::sleep(Duration::from_millis(1700));
    let now = e.peek();
    assert!(now.0 != before.0 && !now.1, "now it is something new");
    let r = e.sync().unwrap();
    let path = "film.mkv".to_string();
    assert_eq!(r.done, [Action::UploadNew { path }]);
    let size = parts * 4_000_001;
    let id = w.id("film.mkv");
    assert_eq!(w.drive.d().items[&id].0.size, size as u64);
}

/// Synced, and nobody has written anything for a while.
fn rested() -> World {
    let w = synced();
    std::thread::sleep(std::time::Duration::from_millis(450));
    w
}

/// Neither may a file that is being written lose its folder, or be taken for
/// one that was deleted.
#[test]
fn a_file_that_is_being_written_is_left_alone() {
    let w = synced();
    w.write("Work/report.txt", "one");
    sync(&w);
    std::thread::sleep(std::time::Duration::from_millis(1600));
    let mut e = w.engine();
    // A busy computer can stand still for a while between two parts.
    e.options.calm = std::time::Duration::from_millis(1500);
    let there = w.drive.d().tree();
    // An edit, while the folder goes into the trash on Drive.
    let (file, dir) = (w.id("Work/report.txt"), w.id("Work"));
    // For longer than a deletion has to wait.
    for i in 0..20 {
        w.write("Work/report.txt", &format!("two and more {i}"));
        let r = e.sync().unwrap();
        assert!(r.writing == 1 && r.done.is_empty(), "{r:?}");
        assert!(r.fresh == 0 && r.held.is_empty(), "{r:?}");
        assert_eq!(w.drive.d().tree(), there);
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    w.drive.d().trash_it(&file);
    w.drive.d().trash_it(&dir);
    w.write("Work/report.txt", "two and even more");
    e.sync().unwrap();
    assert_eq!(w.read("Work/report.txt"), "two and even more");
    std::thread::sleep(std::time::Duration::from_millis(1600));
    sync(&w);
    same(&w);
    assert_eq!(w.read("Work/report.txt"), "two and even more");
}

/// Uploads two files, and does something to one while both are on their way.
/// The other one keeps the pass going.
fn sent_meanwhile(
    on_demand: bool,
    change: impl Fn(&std::path::Path) + Send + 'static,
) -> (World, Vec<Action>) {
    use std::time::{Duration, Instant};
    let w = synced();
    w.write("film.mkv", "a long film");
    w.write("other.mkv", "another film");
    let mut e = w.engine();
    (e.options.on_demand, e.options.shown) = (on_demand, on_demand);
    (e.options.lanes, e.options.look_every) =
        (4.into(), Duration::from_millis(200));
    w.drive.d().slow = Duration::from_secs(4);
    let root = w.folder();
    let mut at = None;
    e.progress = Some(Box::new(move |p| {
        let up = matches!(p.next, Action::UploadNew { .. });
        if up && at.is_none() {
            at = Some(Instant::now())
        } else if at.is_some_and(|t| t.elapsed().as_millis() > 500)
            && root.join("film.mkv").exists()
        {
            change(&root)
        }
        true
    }));
    let r = e.sync().unwrap();
    assert!(r.failed.is_empty(), "{r:?}");
    assert_eq!(
        w.drive.d().tree()["other.mkv"].as_deref(),
        Some("another film")
    );
    let mut done = r.done;
    done.retain(
        |a| !matches!(a, Action::UploadNew { path } if path == "other.mkv"),
    );
    (w, done)
}

#[test]
fn a_file_deleted_during_its_upload_is_not_sent() {
    for on_demand in [false, true] {
        let (w, done) = sent_meanwhile(on_demand, |root| {
            fs::remove_file(root.join("film.mkv")).unwrap()
        });
        assert!(done.is_empty(), "{done:?}");
        assert_eq!(w.drive.d().broken, 1, "it was broken off");
        assert!(!w.drive.d().tree().contains_key("film.mkv"));
        assert_eq!(w.drive.d().trashed(), 0);
        assert!(!w.at("film.mkv").exists(), "it does not come back");
    }
}

#[test]
fn a_file_renamed_during_its_upload_is_sent_once() {
    let (w, done) = sent_meanwhile(false, |root| {
        fs::rename(root.join("film.mkv"), root.join("holiday.mkv")).unwrap()
    });
    assert_eq!(w.drive.d().broken, 0, "all of it was sent once");
    assert!(matches!(done[0], Action::UploadNew { .. }), "{done:?}");
    assert!(matches!(done[1], Action::MoveRemote { .. }), "{done:?}");
    assert_eq!(
        w.drive.d().tree()["holiday.mkv"].as_deref(),
        Some("a long film")
    );
    same(&w);
}
