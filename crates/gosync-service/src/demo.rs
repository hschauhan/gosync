// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Demo mode: a pretend Drive with some files, and buttons that make things
//! happen.

use gosync_core::pretend::Fake;
use gosync_core::Kind;
use std::fs;
use std::path::Path;
use std::time::Duration;

/// What the buttons of the demo do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DemoOp {
    EditOnDrive,
    Conflict,
    AddFiles,
    DeleteMany,
    Connection,
}

pub const OPS: &[(DemoOp, &str)] = &[
    (DemoOp::AddFiles, "Add files on Drive"),
    (DemoOp::EditOnDrive, "Edit a file on Drive"),
    (DemoOp::Conflict, "Edit on both sides"),
    (DemoOp::DeleteMany, "Delete a lot"),
    (DemoOp::Connection, "Lose connection"),
];

/// A Drive with folders and files that are made up.
pub fn drive() -> Fake {
    let fake = Fake::default();
    {
        let mut d = fake.d();
        let folders: &[(&str, &[&str])] = &[
            (
                "Documents",
                &["Budget.xlsx", "Letter.docx", "Notes.txt", "Travel plan.pdf"],
            ),
            (
                "Photos/Lisbon",
                &[
                    "Tram.jpg",
                    "River.jpg",
                    "Castle.jpg",
                    "Sunset.jpg",
                    "Market.jpg",
                    "Beach.jpg",
                ],
            ),
            (
                "Photos/Mountains",
                &["Peak.jpg", "Lake.jpg", "Cabin.jpg", "Trail.jpg", "Snow.jpg"],
            ),
            ("Music", &["Morning.flac", "Rain.flac", "Night drive.flac"]),
            ("Projects/Website", &["index.html", "style.css", "logo.svg"]),
            ("Projects/Garden", &["Layout.pdf", "Seeds.csv"]),
        ];
        for (path, files) in folders {
            let mut at = "root".to_string();
            for part in path.split('/') {
                let there = d
                    .live()
                    .into_iter()
                    .find(|f| f.parent.as_ref() == Some(&at) && f.name == part);
                at = there.map(|f| f.id).unwrap_or_else(|| d.mkdir(&at, part));
            }
            for (i, f) in files.iter().enumerate() {
                let text =
                    format!("{path}/{f}, made up for the GoSync demo.\n")
                        .repeat(200 * (i + 1));
                d.add(&at, f, &text);
            }
        }
        d.add(
            "root",
            "Read me first.txt",
            "This folder belongs to the GoSync demo. Change anything you \
                like.\n",
        );
        // Slow enough to watch.
        d.delay = Duration::from_millis(45);
    }
    fake
}

#[cfg(any(test, feature = "pretend"))]
pub fn quick() -> Fake {
    let d = drive();
    d.d().delay = Duration::from_millis(1);
    d
}

/// Does what a button says.
pub fn play(op: DemoOp, fake: &Fake, folder: &Path) {
    let mut d = fake.d();
    let files: Vec<_> = d
        .live()
        .into_iter()
        .filter(|f| f.kind == Kind::File)
        .collect();
    let n = d.log.len();
    match op {
        DemoOp::Connection => {
            d.fail_in = if d.fail_in.is_some() { None } else { Some(0) }
        }
        DemoOp::AddFiles => {
            let dir = d.mkdir("root", &format!("From my phone {n}"));
            for i in 1..=12 {
                d.add(
                    &dir,
                    &format!("Picture {i}.jpg"),
                    &format!("picture {n} {i}\n").repeat(500),
                );
            }
        }
        DemoOp::EditOnDrive | DemoOp::Conflict => {
            let Some(f) = files.get(n % files.len().max(1)) else {
                return;
            };
            let here = d
                .path(&f.id)
                .split('/')
                .fold(folder.to_path_buf(), |p, s| p.join(s));
            d.edit(&f.id, format!("Edited on Drive, change {n}\n").as_bytes());
            if op == DemoOp::Conflict && here.is_file() {
                let _ = fs::write(
                    here,
                    format!("Edited on this computer, change {n}\n"),
                );
            }
        }
        DemoOp::DeleteMany => {
            // Folders in the top level, until about half of the files are gone.
            let mut gone = 0;
            let top: Vec<_> = d
                .live()
                .into_iter()
                .filter(|f| {
                    f.kind == Kind::Folder
                        && f.parent.as_deref() == Some("root")
                })
                .collect();
            for t in top {
                let inside = files
                    .iter()
                    .filter(|f| {
                        d.path(&f.id).starts_with(&format!("{}/", t.name))
                    })
                    .count();
                if gone < 11 && inside > 0 {
                    d.trash_it(&t.id);
                    gone += inside;
                }
            }
        }
    }
}
