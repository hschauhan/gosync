//! One test for each situation that a sync can get into.

mod common;
use common::*;
use gosync_core::{Action, Deletes, Kind, Mode, SyncError};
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
        e.options.excluded = [docs.clone(), never.clone()].into();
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
        s.lock().unwrap().push((p.done, p.total));
        true
    }));
    e.sync().unwrap();
    assert_eq!(
        *seen.lock().unwrap(),
        (0..6).map(|i| (i, 6)).collect::<Vec<_>>()
    );
    same(&w);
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
