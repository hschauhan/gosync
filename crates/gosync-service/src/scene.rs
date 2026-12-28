// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Scenes for the pictures on the website: the real window with an account that
//! does not exist. Only in debug builds, see
//! docs/pictures.sh.

use crate::to_send::ToSend;
use crate::usage::Usage;
use crate::worker::{Cmd, Event, FolderRow, Phase, Row, Step, View};
use gosync_core::{Action, Progress, Sends, Unsent, Whole};
use gosync_google::About;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

const MB: u64 = 1_000_000;
const GB: u64 = 1000 * MB;

/// Folder, files directly in it, their size, and whether it has folders.
const FOLDERS: &[(&str, usize, u64, bool)] = &[
    ("", 12, 48 * MB, true),
    ("Documents", 86, 410 * MB, true),
    ("Documents/Invoices", 214, 96 * MB, false),
    ("Documents/Recipes", 58, 31 * MB, false),
    ("Music", 1240, 11 * GB, false),
    ("Photos", 34, 210 * MB, true),
    ("Photos/2024 Lisbon", 812, 6 * GB, false),
    ("Photos/2025 Himalaya", 1460, 14 * GB, false),
    ("Photos/2026 Garden", 377, 2 * GB, false),
    ("Projects", 9, 4 * MB, true),
    ("Projects/Tree house", 41, 730 * MB, false),
    ("Projects/Website", 128, 62 * MB, false),
    ("Videos", 96, 38 * GB, false),
];

/// What the picture shows.
#[derive(Clone, Copy, PartialEq)]
pub enum Scene {
    Downloading,
    Uploading,
    Done,
    /// Many deletions at once, which wait for an answer.
    Asking,
    /// The change to both ways, with something to send.
    Sending,
}

/// Changes of every kind.
fn to_send() -> Vec<Unsent> {
    let one = |what, path: &str, size: u64, special: bool| Unsent {
        what,
        path: path.into(),
        from: (what == Sends::Moved).then(|| "Music/Raga.flac".into()),
        size,
        md5: String::new(),
        replaces: special && what == Sends::Changed,
        conflict: special && what == Sends::New,
    };
    let mut all = vec![
        one(Sends::Deleted, "Documents/Old list.txt", 4000, false),
        one(Sends::Deleted, "Photos/Blurred.jpg", 3 * MB, false),
        one(Sends::Changed, "Documents/Budget.ods", MB, true),
        one(
            Sends::New,
            "Documents/Letter (conflict 2026-12-20).odt",
            MB,
            true,
        ),
        one(
            Sends::Changed,
            "Projects/Website/index.html",
            200_000,
            false,
        ),
        one(Sends::Moved, "Music/Evening raga.flac", 74 * MB, false),
    ];
    all.extend((1..=11).map(|i| {
        let path = format!("Photos/2026 Garden/Marigold {i}.jpg");
        one(Sends::New, &path, 4 * MB, false)
    }));
    all
}

impl Scene {
    pub fn parse(word: &str) -> Option<Scene> {
        Some(match word {
            "downloading" => Scene::Downloading,
            "uploading" => Scene::Uploading,
            "done" => Scene::Done,
            "asking" => Scene::Asking,
            "sending" => Scene::Sending,
            _ => return None,
        })
    }

    /// The whole state of the window.
    pub fn view(self) -> View {
        // Videos, photos, documents, audio, others.
        let all = [38 * GB, 22 * GB, 1300 * MB, 11 * GB, 900 * MB];
        let here = if self == Scene::Downloading {
            [9 * GB, 14 * GB, 1300 * MB, 6 * GB, 500 * MB]
        } else {
            all
        };
        let mut view = View::default();
        view.ready = true;
        view.two_way = true;
        view.notify = true;
        view.every_min = 5;
        view.folder = "/home/john/Google Drive".into();
        view.about = About {
            name: "John Doe".into(),
            email: "john.doe@example.com".into(),
            used: 81 * GB,
            limit: Some(200 * GB),
            ..Default::default()
        };
        view.usage = Usage { all, here };
        view.files = FOLDERS.iter().map(|f| f.1).sum();
        view.folders = Arc::new(FOLDERS.iter().map(folder).collect());
        view.events = self.events().into();
        match self {
            Scene::Done => {
                view.synced_at = Some(ago(40));
            }
            Scene::Sending => {
                view.synced_at = Some(ago(40));
                view.two_way = false;
                view.to_send = Some(ToSend {
                    asked: 1,
                    ..ToSend::new(&to_send(), false)
                });
            }
            Scene::Asking => {
                view.synced_at = Some(ago(40));
                view.held = (1..=41)
                    .map(|i| Action::TrashRemote {
                        id: i.to_string(),
                        path: format!("Projects/Tree house/Plan {i}.pdf"),
                    })
                    .collect();
            }
            _ => {
                view.phase = Phase::Syncing;
                view.progress = Some(self.step());
            }
        }
        view
    }

    /// The files that are on their way.
    fn step(self) -> Step {
        let up = self == Scene::Uploading;
        let files: &[(&str, u64, u64)] = if up {
            &[
                ("Videos/Harvest festival.mp4", 640 * MB, 402 * MB),
                ("Photos/2026 Garden/Marigolds.jpg", 9 * MB, 5 * MB),
            ]
        } else {
            &[
                ("Videos/Monsoon drive.mp4", 1450 * MB, 1010 * MB),
                ("Photos/2025 Himalaya/Sunrise.mov", 310 * MB, 96 * MB),
                ("Music/Evening raga.flac", 74 * MB, 39 * MB),
                ("Photos/2025 Himalaya/Camp 2.jpg", 14 * MB, 3 * MB),
            ]
        };
        let rows: Vec<Row> = files
            .iter()
            .map(|(path, size, moved)| {
                let action = if up {
                    Action::UploadNew {
                        path: path.to_string(),
                    }
                } else {
                    down(path)
                };
                Row::new(&action, *size, Arc::new(AtomicU64::new(*moved)))
            })
            .collect();
        let whole = (!up).then_some(Whole {
            files_done: 2874,
            files: 4567,
            bytes_done: 30 * GB,
            bytes: 73 * GB,
        });
        Step {
            at: Progress {
                done: if up { 6 } else { 2874 },
                total: if up { 9 } else { 4567 },
                next: down(files[0].0),
                size: files[0].1,
                bytes_done: if up { 210 * MB } else { 30 * GB },
                bytes_total: if up { 980 * MB } else { 73 * GB },
                whole,
                finished: vec![],
                active: vec![],
            },
            rows,
        }
    }

    /// What has happened before, the newest first.
    fn events(self) -> Vec<Event> {
        let up = |path: &str| Action::UploadNew { path: path.into() };
        let edit = |path: &str| Action::UploadEdit {
            id: String::new(),
            path: path.into(),
        };
        let list = if self == Scene::Downloading {
            vec![
                (4, down("Photos/2025 Himalaya/Camp 1.jpg")),
                (9, down("Photos/2025 Himalaya/Bridge.jpg")),
                (15, down("Music/Morning raga.flac")),
                (31, down("Documents/Recipes/Masala dosa.pdf")),
                (52, down("Projects/Website/index.html")),
                (75, down("Videos/First steps.mp4")),
            ]
        } else {
            vec![
                (6, up("Photos/2026 Garden/Tomatoes.jpg")),
                (11, up("Photos/2026 Garden/Sunbird.jpg")),
                (48, edit("Documents/Budget 2026.xlsx")),
                (190, down("Documents/Recipes/Masala dosa.pdf")),
                (
                    260,
                    Action::MoveLocal {
                        id: String::new(),
                        to: "Projects/Tree house/Drawing.pdf".into(),
                    },
                ),
                (3700, down("Documents/Invoices/Seeds.pdf")),
            ]
        };
        list.into_iter()
            .map(|(secs, what)| Event {
                what,
                at: ago(secs),
            })
            .collect()
    }

    /// Bytes a second.
    fn speed(self) -> u64 {
        match self {
            Scene::Downloading => 11_400_000,
            Scene::Uploading => 5_200_000,
            _ => 0,
        }
    }
}

fn down(path: &str) -> Action {
    Action::Download {
        id: String::new(),
        path: path.into(),
    }
}

fn ago(secs: u64) -> Instant {
    let now = Instant::now();
    now.checked_sub(Duration::from_secs(secs)).unwrap_or(now)
}

fn folder(f: &(&str, usize, u64, bool)) -> FolderRow {
    FolderRow {
        id: f.0.into(),
        path: f.0.into(),
        own_files: f.1,
        own_bytes: f.2,
        has_folders: f.3,
    }
}

/// Lets the files move at an even speed, until the window is closed.
pub fn play(
    scene: Scene,
    rows: Vec<Row>,
    traffic: Arc<AtomicU64>,
    commands: Receiver<Cmd>,
) {
    // Large files get the larger part.
    let sum = rows.iter().map(|r| r.size).sum::<u64>().max(1);
    loop {
        match commands.recv_timeout(Duration::from_millis(100)) {
            Ok(Cmd::Quit) | Err(RecvTimeoutError::Disconnected) => return,
            _ => {}
        }
        let piece = scene.speed() / 10;
        traffic.fetch_add(piece, Relaxed);
        for r in &rows {
            r.advance((piece as u128 * r.size as u128 / sum as u128) as u64)
        }
    }
}
