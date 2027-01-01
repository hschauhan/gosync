// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Answers the front ends that come through the socket, see `link`.

use crate::autostart;
use crate::cloud::Cloud;
use crate::daemon::{Daemon, CALM};
use crate::emblems::Emblems;
use crate::files;
use crate::link::{read, socket, PROTOCOL};
use crate::mirror::Teller;
use crate::place::{self, Place};
use crate::settings::{Env, Settings, MONTHS, MOST_LANES};
use crate::to_send::ToSend;
use crate::transfer::{
    limit_words, overall, parse_limit, percent, summary, Speed,
};
use crate::tree::{pick, Chosen, Mark};
use crate::words::{ago, headline, months};
use crate::worker::{describe, Cmd, FolderRow, Handle, Phase};
use gosync_core::{Deletes, Mode, Picks};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{self, BufReader, Write};
use std::net::Shutdown;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// When nothing happens, nobody is woken up for longer than this.
const IDLE: Duration = Duration::from_secs(3600);

/// A transfer that is running.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Transfer {
    /// For example "Downloading".
    pub what: String,
    pub path: String,
    pub moved: u64,
    pub size: u64,
}

/// The answer to `gosync status`.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Status {
    /// idle, syncing, stopped, offline, setup, signed-out or stuck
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
    pub cloud: Cloud,
    pub account: String,
    /// The questions before the first sync are answered.
    pub ready: bool,
    pub folder: PathBuf,
    pub two_way: bool,
    /// Files are downloaded when they are opened.
    pub on_demand: bool,
    /// What files on demand wait for before they are off. Empty: nothing.
    pub on_demand_ends: String,
    /// Bytes that count against the storage of the account. None until Google
    /// has said it.
    pub drive_used: Option<u64>,
    /// None if it is not known yet, or if the account has no limit.
    pub drive_limit: Option<u64>,
    /// There is a window or a tray icon.
    pub window: bool,
    /// Of the gosyncd that is running.
    pub version: String,
}

/// What there is to choose from, before the first sync and later.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Choices {
    pub cloud: Cloud,
    pub email: String,
    /// Chosen before. The folder stays: the record belongs to it.
    pub again: bool,
    pub folder: PathBuf,
    /// Empty until Drive has been read.
    pub rows: Vec<FolderRow>,
    /// Why there are no rows yet.
    pub trouble: String,
}

/// They are switched off, but not off yet: what is missing.
fn ends(leaving: bool, trouble: &str) -> String {
    match (leaving, trouble) {
        (false, _) => String::new(),
        (_, "") => "Files on demand end when everything is downloaded.".into(),
        (_, why) => why.into(),
    }
}

/// Held from the look at the folder of the other drive until this one has its
/// own. Else both could take the same one at the same moment.
static PLACES: Mutex<()> = Mutex::new(());

/// Starts to sync with these choices, or goes on with them.
fn begin(
    d: &Daemon,
    w: &Handle,
    mut s: Settings,
    keep: bool,
) -> Result<Option<ToSend>, String> {
    if s.on_demand == Some(true) {
        crate::worker::can_show()?;
        s.rules.deleted_here = gosync_core::OneSide::BringBack
    }
    if !s.folder.is_absolute() {
        return Err("Please give a full path.".into());
    }
    let _one = PLACES.lock().unwrap_or_else(|e| e.into_inner());
    let known = {
        let v = w.view();
        if v.ready && v.folder != s.folder {
            return Err("The folder cannot be changed any more.".into());
        }
        v.ready
    };
    if !known {
        d.apart(&s.folder)?;
        place::check(&s.folder, keep)?;
        std::fs::create_dir_all(&s.folder)
            .map_err(|e| format!("{}: {e}", s.folder.display()))?;
    }
    let picks = Picks {
        off: s.excluded,
        on: s.included,
    };
    let before = {
        let mut v = w.view();
        v.demand_trouble.clear();
        v.asked
    };
    w.send(Cmd::Start {
        picks: picks.clone(),
        folder: s.folder,
        two_way: s.two_way,
        rules: s.rules,
        on_demand: s.on_demand,
        keep,
    });
    // It answers at once, unless it has to break off a transfer first.
    for _ in 0..PATIENCE {
        let v = w.view();
        // Such as no room for everything, when it is switched off.
        if s.on_demand.is_some_and(|on| on != v.on_demand)
            && !v.demand_trouble.is_empty()
        {
            return Err(v.demand_trouble.clone());
        }
        if v.ready && v.picks == picks && v.rules == s.rules {
            if v.two_way == s.two_way {
                return Ok(None);
            }
            let new = v.to_send.as_ref().filter(|q| q.asked > before);
            if new.is_some() {
                return Ok(new.cloned());
            }
        }
        drop(v);
        std::thread::sleep(Duration::from_millis(20));
    }
    Err("GoSync does not answer.".into())
}

/// How often to look for an answer. A large folder takes a while.
const PATIENCE: usize = 3000;

/// How to sign in, in a terminal.
fn login(cloud: Cloud) -> &'static str {
    match cloud {
        Cloud::Google => "Run: gosync login",
        Cloud::OneDrive => "Run: gosync login --onedrive",
    }
}

const SETUP: &str = "Run: gosync setup";
const START: &str = "Run: gosync start";
/// The list of folders comes from Drive, and nobody asks there now.
const STOPPED: &str =
    "GoSync is stopped, so it has no list of your folders. Run first: gosync \
        start";

/// The side that answers.
pub struct Control {
    daemon: Arc<Daemon>,
    /// The path of the socket.
    at: PathBuf,
    worker: Mutex<Option<Handle>>,
    /// Measured all the time, because a question needs an answer at once.
    speed: Mutex<Speed>,
    /// Somebody asked GoSync to end.
    pub stop: AtomicBool,
    /// Windows that are connected.
    windows: AtomicUsize,
    /// How often the window was called to the front.
    shows: AtomicUsize,
}

impl Control {
    /// Only for the one process that holds the lock, so an old socket can go.
    pub fn open(env: &Env, daemon: Arc<Daemon>) -> io::Result<Arc<Control>> {
        let at = socket(env);
        let _ = std::fs::remove_file(&at);
        // The folder is private already.
        let door = UnixListener::bind(&at)?;
        std::fs::set_permissions(&at, PermissionsExt::from_mode(0o600))?;
        let c = Arc::new(Control {
            daemon,
            at,
            worker: Default::default(),
            speed: Default::default(),
            stop: Default::default(),
            windows: Default::default(),
            shows: Default::default(),
        });
        let me = c.clone();
        std::thread::spawn(move || {
            for s in door.incoming().flatten() {
                // Each has its own thread: some stay for hours.
                let me = me.clone();
                std::thread::spawn(move || me.visitor(s));
            }
        });
        let (me, bell) = (Arc::downgrade(&c), c.daemon.bell.clone());
        std::thread::spawn(move || {
            let mut rung = 0;
            while let Some(c) = me.upgrade() {
                let busy = c.handle().is_some_and(|w| {
                    let v = w.view();
                    let through = v.traffic.load(Relaxed);
                    c.speed.lock().unwrap().add(Instant::now(), through);
                    v.progress.is_some() || !v.arriving.is_empty()
                });
                drop(c);
                std::thread::sleep(Duration::from_secs(1));
                if !busy {
                    bell.wait(&mut rung, IDLE)
                }
            }
        });
        Ok(c)
    }

    /// GoSync ends: remove the socket.
    pub fn close(&self) {
        let _ = std::fs::remove_file(&self.at);
        self.stop.store(true, Relaxed);
        self.daemon.bell.ring()
    }

    /// The worker to ask from now on. None if nobody is signed in.
    pub fn set(&self, w: Option<Handle>) {
        *self.worker.lock().unwrap() = w
    }

    fn handle(&self) -> Option<Handle> {
        self.worker.lock().unwrap().clone()
    }

    /// Talks to one front end until it leaves.
    fn visitor(&self, s: UnixStream) -> io::Result<()> {
        s.set_write_timeout(Some(Duration::from_secs(5)))?;
        // In one piece, and never into the line of another thread.
        let one = Mutex::new(());
        let tell = |v: Value| {
            let _one = one.lock().unwrap_or_else(|e| e.into_inner());
            (&s).write_all((v.to_string() + "\n").as_bytes())
        };
        tell(json!({
            "gosync": crate::VERSION,
            "protocol": PROTOCOL,
        }))?;
        let mut from = BufReader::new(s.try_clone()?);
        while let Some(v) = read(&mut from)? {
            let words: Vec<&str> = v["do"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let end = |r: Result<Value, String>| {
                tell(match r {
                    Ok(v) => json!({"done": v}),
                    Err(e) => json!({"error": e}),
                })
            };
            let d = &self.daemon;
            match &words[..] {
                ["watch"] => return self.watch(tell),
                ["emblems"] => return self.emblems(from, &s, &tell),
                ["view"] => return self.window(from, &s, &tell),
                // From here on, the socket belongs to the sign-in.
                ["login"] => {
                    return end(
                        d.login(from, &v["with"], &tell, |h| self.set(h))
                    )
                }
                ["files", how] => {
                    let r = match self.handle() {
                        Some(w) => files::run(&w, how, &v["with"], &tell),
                        None => Err("Nobody is signed in.".into()),
                    };
                    end(r)?
                }
                ["logout"] => end(d.logout(|h| self.set(h)))?,
                _ => end(self.answer(&words, &v["with"]))?,
            }
            d.bell.ring()
        }
        Ok(())
    }

    /// What is in a folder, and whether it can be the one to sync with.
    fn look(&self, at: &Path) -> Place {
        let mut p = place::look(at);
        if let (true, Err(why)) = (p.trouble.is_empty(), self.daemon.apart(at))
        {
            p.trouble = why
        }
        p
    }

    /// Tells a file manager what is on this computer, until it closes.
    fn emblems(
        &self,
        mut from: BufReader<UnixStream>,
        s: &UnixStream,
        tell: &(dyn Fn(Value) -> io::Result<()> + Sync),
    ) -> io::Result<()> {
        // It takes its time with a large folder. Only this thread waits.
        s.set_write_timeout(None)?;
        let (gone, bell) = (AtomicBool::new(false), &self.daemon.bell);
        std::thread::scope(|t| {
            t.spawn(|| {
                let (mut teller, mut rung) = (Emblems::default(), u64::MAX);
                while !gone.load(Relaxed) && !self.stop.load(Relaxed) {
                    let begin = Instant::now();
                    let news = self.handle().map(|w| teller.news(&w));
                    let mut news = news.into_iter().flatten();
                    if news.any(|v| tell(v).is_err()) {
                        break;
                    }
                    // Never more than a small part of the processor.
                    std::thread::sleep(CALM.max(begin.elapsed() * 10));
                    bell.wait(&mut rung, IDLE)
                }
                let _ = s.shutdown(Shutdown::Both);
            });
            // It says nothing more. This ends when it goes away.
            while let Ok(Some(_)) = read(&mut from) {}
            gone.store(true, Relaxed);
            bell.ring()
        });
        Ok(())
    }

    /// Tells a window everything that changes, and does what it orders, until
    /// it closes.
    fn window(
        &self,
        mut from: BufReader<UnixStream>,
        s: &UnixStream,
        tell: &(dyn Fn(Value) -> io::Result<()> + Sync),
    ) -> io::Result<()> {
        let (gone, bell) = (AtomicBool::new(false), &self.daemon.bell);
        self.windows.fetch_add(1, Relaxed);
        std::thread::scope(|t| {
            t.spawn(|| {
                let (mut teller, mut rung) = (Teller::default(), u64::MAX);
                while !gone.load(Relaxed) && !self.stop.load(Relaxed) {
                    let (mut b, w) = self.daemon.picture();
                    b.shows = self.shows.load(Relaxed);
                    let news = teller.news(&b, w.as_ref());
                    if news.is_some_and(|v| tell(v).is_err()) {
                        break;
                    }
                    std::thread::sleep(CALM);
                    // Bytes that are on their way do not ring.
                    let busy = w.is_some_and(|w| {
                        let v = w.view();
                        v.progress.is_some() || !v.arriving.is_empty()
                    });
                    let most = if busy { CALM * 2 } else { IDLE };
                    bell.wait(&mut rung, most)
                }
                let _ = s.shutdown(Shutdown::Both);
            });
            while let Ok(Some(v)) = read(&mut from) {
                if let Err(e) = self.order(&v["with"]) {
                    let _ = tell(json!({"error": e}));
                }
                bell.ring()
            }
            gone.store(true, Relaxed);
            bell.ring()
        });
        self.windows.fetch_sub(1, Relaxed);
        Ok(())
    }

    /// A click in the window.
    fn order(&self, with: &Value) -> Result<(), String> {
        let c: Cmd =
            serde_json::from_value(with.clone()).map_err(|e| e.to_string())?;
        if let Cmd::Looks { theme, browser } = c {
            return self.daemon.looks(theme, browser);
        }
        let w = self.handle().ok_or("Nobody is signed in.")?;
        match c {
            Cmd::Pause(on) => self.hold(&w, on)?,
            Cmd::Sync => {
                if w.paused() {
                    self.hold(&w, false)?
                }
                w.sync_now()
            }
            // The worker may be busy with the list of files.
            Cmd::Place(at) => {
                let found = self.look(&at);
                w.view().place = Some(found)
            }
            Cmd::Start { ref folder, .. } => {
                let _one = PLACES.lock().unwrap_or_else(|e| e.into_inner());
                // Before the view is locked: it asks the other drive.
                let apart = self.daemon.apart(folder);
                {
                    let mut v = w.view();
                    if v.ready && v.folder != *folder {
                        return Err(
                            "The folder cannot be changed any more.".into()
                        );
                    }
                    v.error.clear();
                    if !folder.is_absolute() {
                        // The window shows it beside the answers.
                        v.error = "Please give a full path.".into();
                        return Ok(());
                    }
                    if let (false, Err(why)) = (v.ready, apart) {
                        v.error = why;
                        return Ok(());
                    }
                }
                w.send(c);
                let begin = Instant::now();
                while begin.elapsed() < Duration::from_secs(10) {
                    std::thread::sleep(Duration::from_millis(20));
                    let v = w.view();
                    if v.ready || !v.error.is_empty() {
                        break;
                    }
                }
                let ready = w.view().ready;
                if ready {
                    self.hold(&w, false)?;
                    if self.daemon.switch().autostart {
                        autostart::arrange()
                    }
                }
            }
            Cmd::Files(how, paths) => files::later(&w, how, paths, false)?,
            c => w.send(c),
        }
        Ok(())
    }

    /// Tells what `status` would, each time that it is different.
    fn watch(&self, tell: impl Fn(Value) -> io::Result<()>) -> io::Result<()> {
        let mut last = Value::Null;
        while !self.stop.load(Relaxed) {
            let now =
                self.answer(&["status"], &Value::Null).unwrap_or_default();
            if now != last {
                tell(json!({"status": now}))?
            }
            last = now;
            std::thread::sleep(Duration::from_millis(250));
        }
        Ok(())
    }

    /// Carries out a command. An error is a text for the user.
    fn answer(&self, words: &[&str], with: &Value) -> Result<Value, String> {
        match words {
            ["quit"] => {
                self.stop.store(true, Relaxed);
                return Ok(json!("GoSync ends."));
            }
            ["autostart", how @ ..] => {
                let d = &self.daemon;
                match how {
                    [] => {}
                    ["on"] => {
                        d.autostart(true)?;
                        autostart::arrange()
                    }
                    ["off"] => d.autostart(false)?,
                    _ => return Err("Please say on or off.".into()),
                }
                return Ok(json!(autostart::now(d.switch().autostart)));
            }
            ["show"] => {
                if self.windows.load(Relaxed) == 0 {
                    return Err("There is no window.".into());
                }
                self.shows.fetch_add(1, Relaxed);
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
                    detail: login(self.daemon.cloud()).into(),
                    cloud: self.daemon.cloud(),
                    needs_you: true,
                    window: self.windows.load(Relaxed) > 0,
                    version: crate::VERSION.into(),
                    ..Default::default()
                }))
            }
            (None, ["start" | "stop" | "pause" | "resume" | "sync"]) => {
                return Err("please sign in first: gosync login".into())
            }
            _ => return Err("Nobody is signed in.".into()),
        };
        let ready = w.view().ready;
        Ok(match words {
            ["status"] => json!(self.status(&w)),
            // What a front end needs for its questions.
            ["choices"] => {
                let v = w.view();
                json!(Choices {
                    cloud: v.cloud,
                    email: v.about.email.clone(),
                    again: v.ready,
                    folder: v.folder.clone(),
                    rows: v.folders.to_vec(),
                    trouble: match v.phase {
                        Phase::Paused => STOPPED.into(),
                        Phase::Offline => v.cloud.say(
                            "Google cannot be reached. Please try again later",
                        ),
                        Phase::SignedOut => v.cloud.say(
                            "Google signed you out. Please run: gosync login",
                        ),
                        Phase::Stuck => v.error.clone(),
                        _ => String::new(),
                    },
                })
            }
            // Asked by a front end before it lets the user choose a folder.
            ["place"] => {
                let at = PathBuf::from(with["folder"].as_str().unwrap_or(""));
                if !at.is_absolute() {
                    return Err("Please give a full path.".into());
                }
                json!(self.look(&at))
            }
            // The answers to them. Only now something is synced.
            ["begin"] => {
                let s: Settings = serde_json::from_value(with.clone())
                    .map_err(|e| e.to_string())?;
                let question =
                    begin(&self.daemon, &w, s, with["keep"] == true)?;
                self.hold(&w, false)?;
                if let Some(q) = question {
                    return Ok(json!({ "to_send": q }));
                }
                let on = self.daemon.switch().autostart;
                json!(on
                    .then(autostart::arrange)
                    .and_then(|_| { autostart::after_setup() }))
            }
            // The answer to what `begin` asked. Without it nothing is sent.
            ["send"] => {
                let seen = with["seen"].as_u64().ok_or("Send what?")?;
                let before = w.view().asked;
                w.send(Cmd::Send(seen));
                for _ in 0..PATIENCE {
                    let v = w.view();
                    if v.two_way {
                        return Ok(Value::Null);
                    }
                    let new = v.to_send.as_ref();
                    if let Some(q) = new.filter(|q| q.asked > before) {
                        return Ok(json!({ "to_send": q }));
                    }
                    drop(v);
                    std::thread::sleep(Duration::from_millis(20));
                }
                return Err("GoSync does not answer.".into());
            }
            ["keep"] => {
                w.send(Cmd::Mode(Mode::DownloadOnly));
                Value::Null
            }
            ["start" | "stop" | "pause" | "resume" | "sync"] if !ready => {
                return Err(
                    "please choose what to sync first: gosync setup".into()
                )
            }
            ["stop" | "pause"] => {
                self.hold(&w, true)?;
                json!("GoSync has stopped syncing. Go on with: gosync start")
            }
            ["start" | "resume"] if w.paused() => {
                self.hold(&w, false)?;
                json!(
                    "GoSync syncs in the background now. See what it does \
                        with: gosync status"
                )
            }
            ["start" | "resume"] => json!("GoSync is syncing already."),
            ["sync"] => {
                self.hold(&w, false)?;
                w.sync_now();
                json!("Looking for changes.")
            }
            ["log"] => {
                let v = w.view();
                let line = |e: &crate::worker::Event| {
                    let (_, what, path) = describe(&e.what)?;
                    let what = v.cloud.say(what);
                    let ago = ago(e.at.elapsed().as_secs());
                    Some(format!("{ago:>16}  {what}: {path}"))
                };
                json!(v
                    .events
                    .iter()
                    .take(40)
                    .filter_map(line)
                    .collect::<Vec<_>>())
            }
            ["deletions"] => json!(w
                .view()
                .held
                .iter()
                .filter_map(|a| describe(a).map(|d| {
                    format!(
                        "{}: {}",
                        if matches!(a, gosync_core::Action::TrashLocal { .. }) {
                            "gone from the drive"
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
            // Asked by file managers, before they show a menu.
            ["menu"] => json!(files::menu(&w, with)),
            ["menu", how] => {
                let paths = serde_json::from_value(with["paths"].clone())
                    .map_err(|e| e.to_string())?;
                files::later(&w, how.to_string(), paths, true)?;
                Value::Null
            }
            ["on-demand"] => {
                let v = w.view();
                json!(match (v.on_demand, v.leaving) {
                    (true, _) => "Files on demand are on.".into(),
                    (_, true) => ends(true, &v.demand_trouble),
                    _ => "Files on demand are off.".into(),
                })
            }
            ["free-after", rest @ ..] => {
                let n = match rest {
                    [] => None,
                    ["off"] => Some(0),
                    [n] => n.parse().ok().filter(|n| MONTHS.contains(n)),
                    _ => Some(u32::MAX),
                };
                if !rest.is_empty() && n.is_none_or(|n| n == u32::MAX) {
                    return Err("Please say 1, 3, 6, 12 or off.".into());
                }
                let on = w.view().on_demand;
                if let Some(n) = n {
                    if n > 0 && !on {
                        return Err("Files on demand are off. Switch them on \
                            with: gosync on-demand on"
                            .into());
                    }
                    w.send(Cmd::FreeAfter(n));
                }
                let n = n.unwrap_or(w.view().free_after);
                json!(match n {
                    0 => "Space is not freed by itself.".into(),
                    n => format!(
                        "Freed by itself: files that were not opened for {}.",
                        months(n)
                    ),
                })
            }
            ["on-demand", on @ ("on" | "off")] => {
                json!(files::switch(&w, *on == "on")?)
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
                if v.folders.is_empty() && w.paused() {
                    return Err(STOPPED.into());
                }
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
                if rows.is_empty() && w.paused() {
                    return Err(STOPPED.into());
                }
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

    /// Stops the sync, or goes on with it. gosyncd remembers that.
    fn hold(&self, w: &Handle, on: bool) -> Result<(), String> {
        if w.paused() != on || self.daemon.switch().stopped != on {
            self.daemon.turn(|s| s.stopped = on)?
        }
        Ok(())
    }

    /// What the window would show, in one value.
    fn status(&self, w: &Handle) -> Status {
        // Before the view is locked: `Daemon::turn` locks them in this order.
        let autostart = self.daemon.switch().autostart;
        let v = w.view();
        let speed = self.speed.lock().unwrap();
        let (mut headline, mut detail) = headline(&v);
        // In the terminal it is said with the command that helps.
        match v.phase {
            Phase::Paused => {
                detail = if autostart {
                    START.into()
                } else {
                    format!("Autostart is off. {START}")
                }
            }
            Phase::Setup => {
                headline = "Not configured".into();
                detail = SETUP.into()
            }
            Phase::SignedOut => {
                detail = format!("{detail}. {}", login(v.cloud))
            }
            _ => {}
        }
        if let Some(s) = &v.progress {
            detail = v.cloud.say(&summary(s, &speed))
        }
        Status {
            state: match v.phase {
                Phase::Idle => "idle",
                Phase::Syncing => "syncing",
                Phase::Paused => "stopped",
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
                .chain(&v.arriving)
                .filter(|r| !r.path.is_empty())
                .map(|r| Transfer {
                    what: v.cloud.say(r.doing()),
                    path: r.path.clone(),
                    moved: r.moved(),
                    size: r.size,
                })
                .collect(),
            waiting_deletions: v.held.len(),
            problems: v.issues.clone(),
            cloud: v.cloud,
            account: v.about.email.clone(),
            ready: v.ready,
            folder: v.folder.clone(),
            two_way: v.two_way,
            on_demand: v.on_demand,
            on_demand_ends: ends(v.leaving, &v.demand_trouble),
            // The same as in the window.
            drive_used: (v.about.used > 0 || v.about.limit.is_some())
                .then(|| v.about.used.max(v.usage.files())),
            drive_limit: v.about.limit,
            window: self.windows.load(Relaxed) > 0,
            version: crate::VERSION.into(),
        }
    }
}
