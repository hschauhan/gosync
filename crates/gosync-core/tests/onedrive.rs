// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The tests of the engine once more, with a drive that behaves like OneDrive.
//! `common` sees from the name of this file which one it has to be.

#[path = "disks.rs"]
mod disks;
#[path = "on_demand.rs"]
mod on_demand;
#[path = "random.rs"]
mod random;
#[path = "scenarios.rs"]
mod scenarios;

mod common;
use common::*;
use gosync_core::{Engine, RemoteError, Report};
use std::time::Duration;

/// A pass with a new engine, after the files have come to rest.
fn sync(w: &World) -> Report {
    std::thread::sleep(Duration::from_millis(5));
    w.engine().sync().unwrap()
}

/// Until nothing is left to do.
fn settle(w: &World) {
    for _ in 0..5 {
        let r = sync(w);
        assert!(r.failed.is_empty(), "{r:?}");
        if r.done.is_empty() {
            assert!(w.tree() == w.drive.d().tree(), "both sides differ");
            return;
        }
    }
    panic!("does not settle")
}

/// Two texts of the same length, and with the same checksum on OneDrive.
fn twins() -> (String, String) {
    let one: String = (0..40960usize)
        .map(|i| char::from(b'a' + (i * i / 7 % 26) as u8))
        .collect();
    let two = format!("{}{}", &one[20480..], &one[..20480]);
    assert_ne!(one, two);
    let sum = |t: &str| {
        gosync_core::sum::of_data(t.as_bytes(), gosync_core::SumKind::QuickXor)
            .sum
    };
    assert_eq!(sum(&one), sum(&two));
    (one, two)
}

#[test]
fn an_edit_with_the_same_checksum_is_sent() {
    let (one, two) = twins();
    let w = World::new();
    w.write("data", &one);
    settle(&w);
    for text in [&two, &one] {
        w.write("data", text);
        settle(&w);
        assert_eq!(w.drive.d().tree()["data"].as_ref(), Some(text));
    }
}

#[test]
fn an_edit_there_with_the_same_checksum_arrives() {
    let (one, two) = twins();
    let w = World::new();
    w.write("data", &one);
    settle(&w);
    let id = w.id("data");
    for text in [&two, &one] {
        w.drive.d().edit(&id, text.as_bytes());
        settle(&w);
        assert_eq!(&w.read("data"), text);
    }
}

#[test]
fn edits_on_both_sides_with_the_same_checksum_are_both_kept() {
    let (one, two) = twins();
    let w = World::new();
    w.write("data", &one);
    settle(&w);
    // A third one: the quarters in another order.
    let q = 10240;
    let three =
        [&one[2 * q..3 * q], &one[q..2 * q], &one[..q], &one[3 * q..]].concat();
    let id = w.id("data");
    w.drive.d().edit(&id, two.as_bytes());
    w.write("data", &three);
    settle(&w);
    let here: Vec<_> = w.tree().into_values().flatten().collect();
    assert!(
        here.contains(&two) && here.contains(&three),
        "{}",
        here.len()
    );
}

#[test]
fn a_date_that_is_set_sends_nothing() {
    let w = World::new();
    w.write("a", "text");
    settle(&w);
    let before = w.drive.d().writes;
    let f = std::fs::File::options()
        .write(true)
        .open(w.at("a"))
        .unwrap();
    f.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_500_000_000))
        .unwrap();
    settle(&w);
    assert_eq!(w.drive.d().writes, before);
}

/// The answer to a new file gets lost. There is no ID that was reserved, so
/// only the name tells that it has arrived.
#[test]
fn a_lost_answer_makes_no_second_file() {
    for lost in 0..12 {
        let w = World::new();
        w.write("dir/a", "text");
        {
            let mut d = w.drive.d();
            (d.fail_in, d.fail_after) = (Some(lost), true);
        }
        let _ = w.engine().sync();
        w.drive.d().fail_in = None;
        settle(&w);
        assert_eq!(w.paths(), ["dir", "dir/a"], "{lost}");
    }
}

/// Somebody else makes a file with the same name right before the upload.
#[test]
fn nothing_is_written_over_a_new_file_there() {
    let w = World::new();
    w.write("a", "mine");
    let (drive, mut step) = (w.drive.clone(), 0);
    let mut e: Engine<Fake> = w.engine();
    e.progress = Some(Box::new(move |_| {
        step += 1;
        if step == 1 {
            drive.d().add("root", "a", "theirs");
        }
        true
    }));
    let _ = e.sync().unwrap();
    drop(e);
    settle(&w);
    let here: Vec<_> = w.tree().into_values().flatten().collect();
    assert_eq!(here.len(), 2);
    assert!(here.contains(&"mine".into()) && here.contains(&"theirs".into()));
}

#[test]
fn the_pretend_drive_refuses_a_second_name() {
    use gosync_core::Remote;
    let mut w = World::new();
    w.drive.d().add("root", "Letter", "x");
    let at = w.dir.path().join("new");
    std::fs::write(&at, "y").unwrap();
    let r = w.drive.create_file("", "root", "letter", &at);
    assert_eq!(r, Err(RemoteError::AlreadyExists));
}
