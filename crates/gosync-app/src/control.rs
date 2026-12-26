// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A private socket through which `gosync status` and the like talk to the
//! running GoSync, whether that has a window or not. One line with the words of
//! the command goes in, and one JSON value comes back.

use crate::settings::Env;
use crate::settings::MOST_LANES;
use crate::theme::Mark;
use crate::transfer::{
    limit_words, overall, parse_limit, percent, summary, Speed,
};
use crate::tree::{pick, Chosen};
use crate::ui::{ago, headline};
use crate::worker::{describe, Cmd, Handle, Phase};
use gosync_core::Deletes;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A transfer that is running.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Transfer {
    pub what: String,
    pub path: String,
    pub moved: u64,
    pub size: u64,
}

/// The answer to `gosync status`.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Status {
    /// idle, syncing, paused, offline, setup, signed-out or stuck
    pub state: String,
    pub headline: String,
    pub detail: String,
    /// Nothing goes on, or nothing is deleted, before the user has done
    /// something.
    pub needs_you: bool,
    pub percent: Option<String>,
    pub bytes_per_second: Option<u64>,
    pub active: Vec<Transfer>,
    pub waiting_deletions: usize,
    pub problems: Vec<String>,
    pub account: String,
    pub folder: PathBuf,
    pub two_way: bool,
    pub window: bool,
}

/// The side that answers.
pub struct Control {
    window: bool,
    /// The path of the socket.
    at: PathBuf,
    worker: Mutex<Option<Handle>>,
    /// Measured all the time, because a question needs an answer at once.
    speed: Mutex<Speed>,
    /// Somebody asked GoSync to stop.
    pub stop: AtomicBool,
    /// Signed in again: the worker must start over with the new sign-in.
    pub reload: AtomicBool,
    /// Brings the window to the front.
    pub show: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    /// Quits the window.
    pub quit: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
}

/// Where the socket is. The folder can only be opened by the user.
fn socket(env: &Env) -> PathBuf {
    env.data.join("control")
}

/// Asks the running GoSync. An error of the kind NotFound or ConnectionRefused:
/// there is none.
pub fn call(env: &Env, words: &[&str]) -> io::Result<Value> {
    let mut s = UnixStream::connect(socket(env))?;
    s.set_read_timeout(Some(Duration::from_secs(10)))?;
    writeln!(s, "{}", json!(words))?;
    let mut text = String::new();
    s.read_to_string(&mut text)?;
    Ok(serde_json::from_str(&text)?)
}

impl Control {
    /// Only for the one process that holds the lock, so an old socket can go.
    pub fn open(env: &Env, window: bool) -> io::Result<Arc<Control>> {
        let at = socket(env);
        let _ = std::fs::remove_file(&at);
        // The folder is private already.
        let door = UnixListener::bind(&at)?;
        std::fs::set_permissions(&at, PermissionsExt::from_mode(0o600))?;
        let c = Arc::new(Control {
            window,
            at,
            worker: Default::default(),
            speed: Default::default(),
            stop: Default::default(),
            reload: Default::default(),
            show: Mutex::new(None),
            quit: Mutex::new(None),
        });
        let me = c.clone();
        std::thread::spawn(move || {
            for s in door.incoming().flatten() {
                let _ = me.visitor(s);
            }
        });
        let me = Arc::downgrade(&c);
        std::thread::spawn(move || {
            while let Some(c) = me.upgrade() {
                if let Some(w) = c.handle() {
                    c.speed
                        .lock()
                        .unwrap()
                        .add(Instant::now(), w.view().traffic.load(Relaxed))
                }
                drop(c);
                std::thread::sleep(Duration::from_secs(1));
            }
        });
        Ok(c)
    }

    /// GoSync ends: remove the socket.
    pub fn close(&self) {
        let _ = std::fs::remove_file(&self.at);
    }

    /// The worker to ask from now on. None if nobody is signed in.
    pub fn set(&self, w: Option<Handle>) {
        *self.worker.lock().unwrap() = w
    }

    fn handle(&self) -> Option<Handle> {
        self.worker.lock().unwrap().clone()
    }

    /// Answers one command.
    fn visitor(&self, s: UnixStream) -> io::Result<()> {
        s.set_read_timeout(Some(Duration::from_secs(5)))?;
        s.set_write_timeout(Some(Duration::from_secs(5)))?;
        let mut line = String::new();
        BufReader::new((&s).take(65_536)).read_line(&mut line)?;
        let words: Vec<String> = serde_json::from_str(&line)?;
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        let answer =
            self.answer(&words).unwrap_or_else(|e| json!({"error": e}));
        write!(&s, "{answer}")
    }

    /// Carries out a command. An error is a text for the user.
    fn answer(&self, words: &[&str]) -> Result<Value, String> {
        match words {
            ["stop"] if self.window => {
                return match &*self.quit.lock().unwrap() {
                    Some(f) => {
                        f();
                        Ok(json!("GoSync stops."))
                    }
                    None => Err("GoSync is still starting.".into()),
                }
            }
            ["stop"] => {
                self.stop.store(true, Relaxed);
                return Ok(json!("GoSync stops."));
            }
            ["show"] => {
                return match &*self.show.lock().unwrap() {
                    Some(f) => {
                        f();
                        Ok(json!("ok"))
                    }
                    None => Err("GoSync is running without a window.".into()),
                }
            }
            ["reload"] => {
                self.reload.store(true, Relaxed);
                return Ok(json!("ok"));
            }
            _ => {}
        }
        // Everything from here on needs somebody who is signed in.
        let w = match (self.handle(), words) {
            (Some(w), _) => w,
            (None, ["status"]) => {
                return Ok(json!(Status {
                    state: "signed-out".into(),
                    headline: "Not signed in".into(),
                    needs_you: true,
                    window: self.window,
                    ..Default::default()
                }))
            }
            _ => return Err("Nobody is signed in.".into()),
        };
        Ok(match words {
            ["status"] => json!(self.status(&w)),
            ["pause"] => {
                w.pause(true);
                json!("Paused. Nothing is synced until you resume.")
            }
            ["resume"] => {
                w.pause(false);
                json!("GoSync goes on.")
            }
            ["sync"] => {
                w.sync_now();
                json!("Looking for changes.")
            }
            ["log"] => json!(w
                .view()
                .events
                .iter()
                .take(40)
                .filter_map(|e| {
                    let (_, what, path) = describe(&e.what)?;
                    Some(format!(
                        "{:>16}  {what}: {path}",
                        ago(e.at.elapsed().as_secs())
                    ))
                })
                .collect::<Vec<_>>()),
            ["deletions"] => json!(w
                .view()
                .held
                .iter()
                .filter_map(|a| describe(a).map(|d| {
                    format!(
                        "{}: {}",
                        if matches!(a, gosync_core::Action::TrashLocal { .. }) {
                            "gone from Drive"
                        } else {
                            "gone from this computer"
                        },
                        d.2
                    )
                }))
                .collect::<Vec<_>>()),
            ["deletions", answer @ ("allow" | "restore")] => {
                let n = w.view().held.len();
                if n == 0 {
                    return Err("No deletion is waiting.".into());
                }
                let allow = *answer == "allow";
                w.send(Cmd::Deletes(if allow {
                    Deletes::Allow
                } else {
                    Deletes::Restore
                }));
                json!(if allow {
                    format!("{n} items go to the trash.")
                } else {
                    format!("{n} items are brought back.")
                })
            }
            ["limit"] => {
                let pace = w.view().pace.clone();
                json!([
                    format!(
                        "Download limit: {}",
                        limit_words(pace.limits.down.get())
                    ),
                    format!(
                        "Upload limit: {}",
                        limit_words(pace.limits.up.get())
                    ),
                    format!("Downloads at the same time: {}", pace.lanes.get()),
                ])
            }
            ["limit", "files", n] => {
                let n = n
                    .parse()
                    .ok()
                    .filter(|n| (1..=MOST_LANES).contains(n))
                    .ok_or("Please give a number from 1 to 10.")?;
                w.view().pace.lanes.set(n);
                json!(format!("Downloads at the same time: {n}"))
            }
            ["limit", way @ ("down" | "up"), speed] => {
                let rate = parse_limit(speed)
                    .ok_or("Please give a speed such as 500K or 2M, or off.")?;
                let limits = w.view().pace.limits.clone();
                let (name, brake) = if *way == "down" {
                    ("Download", &limits.down)
                } else {
                    ("Upload", &limits.up)
                };
                brake.set(rate);
                json!(format!("{name} limit: {}", limit_words(rate)))
            }
            ["folders"] => {
                let v = w.view();
                let c = Chosen::new(&v.folders, &v.picks);
                json!(v
                    .folders
                    .iter()
                    .enumerate()
                    .map(|(i, r)| {
                        let mark = match c.mark(i) {
                            Mark::On => "[x]",
                            Mark::Part => "[-]",
                            Mark::Off => "[ ]",
                        };
                        (
                            r.path.clone(),
                            format!(
                                "{mark} {}  ({})",
                                if i == 0 { "Everything" } else { &r.path },
                                c.note(i)
                            ),
                        )
                    })
                    .collect::<Vec<_>>())
            }
            ["folders", how @ ("add" | "remove"), path] => {
                let (rows, mut picks) = {
                    let v = w.view();
                    (v.folders.clone(), v.picks.clone())
                };
                if rows.is_empty() {
                    return Err(
                        "The list of folders is not there yet. Please try \
                            again in a minute."
                            .into(),
                    );
                }
                let path = path.trim_matches('/');
                if !pick(&rows, &mut picks, path, *how == "add") {
                    return Err(format!(
                        "There is no folder \"{path}\" on your Drive."
                    ));
                }
                w.send(Cmd::Pick(picks));
                let name = if path.is_empty() { "Everything" } else { path };
                json!(if *how == "add" {
                    format!("{name} is synced from now on.")
                } else {
                    format!(
                        "{name} is no longer synced. Copies on this computer \
                            stay."
                    )
                })
            }
            _ => return Err("GoSync does not know this command.".into()),
        })
    }

    /// What the window would show, in one value.
    fn status(&self, w: &Handle) -> Status {
        let v = w.view();
        let speed = self.speed.lock().unwrap();
        let (headline, mut detail) = headline(&v);
        if let Some(s) = &v.progress {
            detail = summary(s, &speed)
        }
        Status {
            state: match v.phase {
                Phase::Idle => "idle",
                Phase::Syncing => "syncing",
                Phase::Paused => "paused",
                Phase::Offline => "offline",
                Phase::Setup => "setup",
                Phase::SignedOut => "signed-out",
                Phase::Stuck => "stuck",
            }
            .into(),
            headline,
            detail,
            needs_you: !v.held.is_empty()
                || matches!(
                    v.phase,
                    Phase::Setup | Phase::SignedOut | Phase::Stuck
                ),
            percent: v.progress.as_ref().map(|s| percent(overall(s))),
            bytes_per_second: v
                .progress
                .as_ref()
                .and(speed.get())
                .map(|s| s as u64),
            active: v
                .progress
                .iter()
                .flat_map(|s| &s.rows)
                .filter(|r| !r.path.is_empty())
                .map(|r| Transfer {
                    what: r.words.into(),
                    path: r.path.clone(),
                    moved: r.moved(),
                    size: r.size,
                })
                .collect(),
            waiting_deletions: v.held.len(),
            problems: v.issues.clone(),
            account: v.about.email.clone(),
            folder: v.folder.clone(),
            two_way: v.two_way,
            window: self.window,
        }
    }
}
