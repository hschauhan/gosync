// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The state of gosyncd in a front end that shows all of it.
//!
//! gosyncd tells only what has changed, and only when something has: a list of
//! ten thousand folders goes over once. `Teller` is its side, `Far` the other
//! one. There a `Handle` looks and works like one of a worker nearby.

use crate::cloud::Cloud;
use crate::commands::{end, wake};
use crate::link::{call, Link};
use crate::settings::Env;
use crate::usage::Usage;
use crate::worker::{
    Cmd, Event, FolderRow, Handle, Note, Row, Step, View, Wake,
};
use gosync_core::{Action, Look, Picks, Progress, Rules, Whole};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::io::{self, Write};
use std::net::Shutdown;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Rings when something has changed. Whoever waits for it uses no power.
#[derive(Default)]
pub struct Bell(Mutex<u64>, Condvar);

impl Bell {
    pub fn ring(&self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        self.1.notify_all()
    }

    /// Returns at once if it has rung since `heard`, which is then up to date.
    pub fn wait(&self, heard: &mut u64, most: Duration) {
        let n = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let (n, _) = self
            .1
            .wait_timeout_while(n, most, |n| *n == *heard)
            .unwrap_or_else(|e| e.into_inner());
        *heard = *n
    }
}

/// What is happening now. The moment `Step` in values that can travel.
#[derive(Serialize, Deserialize)]
struct Now {
    done: usize,
    total: usize,
    next: Action,
    size: u64,
    bytes_done: u64,
    bytes_total: u64,
    whole: Option<Whole>,
    /// What, its size, and how much of it is through.
    rows: Vec<Moving>,
}

type Moving = (Action, u64, u64);

fn moving(rows: &[Row]) -> Vec<Moving> {
    let one = |r: &Row| (r.what.clone(), r.size, r.moved());
    rows.iter().map(one).collect()
}

fn as_rows(all: &[Moving]) -> Vec<Row> {
    let moved = |n: &u64| Arc::new(AtomicU64::new(*n));
    let one = |(a, size, n): &Moving| Row::new(a, *size, moved(n));
    all.iter().map(one).collect()
}

/// What gosyncd knows beside the view of its worker.
#[derive(Clone, Default)]
pub struct Beside {
    /// Goes up with every sign-in and sign-out: then everything is new.
    pub turn: usize,
    /// The user's own key: its name, not its secret.
    pub key: Option<String>,
    /// There is a key, own or built in.
    pub can_sign_in: bool,
    /// This copy of GoSync can also sign in with Microsoft.
    pub can_onedrive: bool,
    pub theme: String,
    pub browser: String,
    /// How often the window was called to the front.
    pub shows: usize,
}

/// Knows what one front end has heard already.
#[derive(Default)]
pub struct Teller {
    said: Map<String, Value>,
    turn: Option<usize>,
    folders: Option<Arc<Vec<FolderRow>>>,
    picture: Option<Arc<Vec<u8>>>,
    held: Vec<Action>,
    logged: usize,
    synced_at: Option<Instant>,
    asking: Option<Instant>,
}

impl Teller {
    /// What is new since the last call. None: nothing.
    pub fn news(&mut self, b: &Beside, w: Option<&Handle>) -> Option<Value> {
        if self.turn != Some(b.turn) {
            *self = Teller {
                turn: Some(b.turn),
                ..Default::default()
            }
        }
        let ago =
            |t: Option<Instant>| t.map(|t| t.elapsed().as_millis() as u64);
        let mut out = Map::new();
        let mut now = json!({
            "turn": b.turn,
            "signed": w.is_some(),
            "key": b.key,
            "can_sign_in": b.can_sign_in,
            "can_onedrive": b.can_onedrive,
            "theme": b.theme,
            "browser": b.browser,
            "shows": b.shows,
        });
        let (mut folders, mut picture) = (None, None);
        if let Some(w) = w {
            let paused = w.paused();
            let v = w.view();
            let look = v.looking.get();
            let more = json!({
                "cloud": v.cloud,
                "phase": v.phase,
                "paused": paused,
                "error": v.error,
                "issues": v.issues,
                "not_sent": v.not_sent,
                "to_send": v.to_send,
                "fresh": v.fresh,
                "picks": v.picks,
                "rules": v.rules,
                "two_way": v.two_way,
                "notify": v.notify,
                "on_demand": v.on_demand,
                "free_after": v.free_after,
                "question": v.question,
                "leaving": v.leaving,
                "demand_trouble": v.demand_trouble,
                "keep": v.keep,
                "kept_paths": v.kept_paths,
                "handling": v.handling,
                "handled": v.handled,
                "every_min": v.every_min,
                "lanes": v.pace.lanes.get(),
                "down": v.pace.limits.down.get(),
                "up": v.pace.limits.up.get(),
                "folder": v.folder,
                "ready": v.ready,
                "place": v.place,
                "files": v.files,
                "about": [
                    json!(v.about.name),
                    json!(v.about.email),
                    json!(v.about.used),
                    json!(v.about.limit),
                ],
                "usage": v.usage,
                "note": v.note,
                "read": (look.files, look.bytes),
                "traffic": v.traffic.load(Relaxed),
                "progress": v.progress.as_ref().map(|s| Now {
                    done: s.at.done,
                    total: s.at.total,
                    next: s.at.next.clone(),
                    size: s.at.size,
                    bytes_done: s.at.bytes_done,
                    bytes_total: s.at.bytes_total,
                    whole: s.at.whole,
                    rows: moving(&s.rows),
                }),
                "arriving": moving(&v.arriving),
            });
            if let (Value::Object(n), Value::Object(m)) = (&mut now, more) {
                n.extend(m)
            }
            // The long ones. They are only turned into text when they are new.
            if !self
                .folders
                .as_ref()
                .is_some_and(|f| Arc::ptr_eq(f, &v.folders))
            {
                folders = Some(v.folders.clone())
            }
            if !self
                .picture
                .as_ref()
                .is_some_and(|p| Arc::ptr_eq(p, &v.about.picture))
            {
                picture = Some(v.about.picture.clone())
            }
            if self.held != v.held {
                self.held = v.held.clone();
                out.insert("held".into(), json!(self.held));
            }
            if self.logged != v.logged {
                let new = v.logged.saturating_sub(self.logged);
                let list: Vec<_> = v
                    .events
                    .iter()
                    .take(new)
                    .map(|e| (&e.what, ago(Some(e.at))))
                    .collect();
                out.insert("events".into(), json!(list));
                self.logged = v.logged
            }
            if self.synced_at != v.synced_at {
                self.synced_at = v.synced_at;
                out.insert("synced_ago".into(), json!(ago(v.synced_at)));
            }
            if self.asking != look.asking {
                self.asking = look.asking;
                out.insert("asking_ago".into(), json!(ago(look.asking)));
            }
        }
        if let Some(f) = folders {
            out.insert("folders".into(), json!(*f));
            self.folders = Some(f)
        }
        if let Some(p) = picture {
            out.insert("picture".into(), json!(*p));
            self.picture = Some(p)
        }
        if let Value::Object(now) = now {
            for (k, v) in now {
                if self.said.get(&k) != Some(&v) {
                    out.insert(k.clone(), v.clone());
                    self.said.insert(k, v);
                }
            }
        }
        (!out.is_empty()).then(|| json!({ "view": out }))
    }
}

/// A value out of the news. None if there is none, or it cannot be read.
fn get<T: DeserializeOwned>(m: &mut Map<String, Value>, k: &str) -> Option<T> {
    serde_json::from_value(m.remove(k)?).ok()
}

/// Puts what has changed into the copy.
fn apply(h: &Handle, m: &mut Map<String, Value>) {
    let ago = |ms: Option<u64>| {
        Instant::now().checked_sub(Duration::from_millis(ms?))
    };
    let mut guard = h.view();
    let v: &mut View = &mut guard;
    if m.contains_key("turn") {
        *v = View::default();
        h.mark_paused(false)
    }
    macro_rules! copy {
        ($($name:literal $to:expr),* $(,)?) => {
            $(if let Some(x) = get(m, $name) { $to = x })*
        };
    }
    copy! {
        "phase" v.phase,
        "error" v.error,
        "issues" v.issues,
        "not_sent" v.not_sent,
        "to_send" v.to_send,
        "fresh" v.fresh,
        "two_way" v.two_way,
        "notify" v.notify,
        "on_demand" v.on_demand,
        "free_after" v.free_after,
        "question" v.question,
        "leaving" v.leaving,
        "demand_trouble" v.demand_trouble,
        "keep" v.keep,
        "kept_paths" v.kept_paths,
        "handling" v.handling,
        "handled" v.handled,
        "every_min" v.every_min,
        "folder" v.folder,
        "ready" v.ready,
        "place" v.place,
        "files" v.files,
        "held" v.held,
    }
    if let Some(p) = get::<Picks>(m, "picks") {
        v.picks = p
    }
    if let Some(r) = get::<Rules>(m, "rules") {
        v.rules = r
    }
    if let Some(u) = get::<Usage>(m, "usage") {
        v.usage = u
    }
    if let Some(c) = get(m, "cloud") {
        v.cloud = c
    }
    if let Some(p) = get(m, "paused") {
        h.mark_paused(p)
    }
    if let Some(n) = get(m, "lanes") {
        v.pace.lanes.set(n)
    }
    if let Some(n) = get(m, "down") {
        v.pace.limits.down.set(n)
    }
    if let Some(n) = get(m, "up") {
        v.pace.limits.up.set(n)
    }
    if let Some((name, email, used, limit)) = get(m, "about") {
        (v.about.name, v.about.email) = (name, email);
        (v.about.used, v.about.limit) = (used, limit)
    }
    if let Some(p) = get::<Vec<u8>>(m, "picture") {
        v.about.picture = Arc::new(p)
    }
    if let Some(f) = get::<Vec<FolderRow>>(m, "folders") {
        v.folders = Arc::new(f)
    }
    if let Some(n) = get::<Option<(usize, Note, String)>>(m, "note") {
        v.note = n
    }
    if let Some(n) = get(m, "traffic") {
        v.traffic.store(n, Relaxed)
    }
    if let Some(t) = get(m, "synced_ago") {
        v.synced_at = ago(t)
    }
    let (asking, read) = (get(m, "asking_ago"), get(m, "read"));
    if asking.is_some() || read.is_some() {
        let mut l: Look = v.looking.get();
        if let Some(t) = asking {
            l.asking = ago(t)
        }
        if let Some((files, bytes)) = read {
            (l.files, l.bytes) = (files, bytes)
        }
        v.looking.set(l)
    }
    if let Some(list) = get::<Vec<(Action, Option<u64>)>>(m, "events") {
        v.logged += list.len();
        // The newest is the first one, here and there.
        for (what, t) in list.into_iter().rev() {
            let at = ago(t).unwrap_or_else(Instant::now);
            v.events.push_front(Event { what, at })
        }
        v.events.truncate(200)
    }
    if let Some(all) = get::<Vec<Moving>>(m, "arriving") {
        v.arriving = as_rows(&all)
    }
    if let Some(now) = get::<Option<Now>>(m, "progress") {
        v.progress = now.map(|n| Step {
            rows: as_rows(&n.rows),
            at: Progress {
                done: n.done,
                total: n.total,
                next: n.next,
                size: n.size,
                bytes_done: n.bytes_done,
                bytes_total: n.bytes_total,
                whole: n.whole,
                finished: vec![],
                active: vec![],
            },
        })
    }
}

/// What the window knows beside the view.
#[derive(Default)]
pub struct Outer {
    pub beside: Beside,
    /// gosyncd has told everything once.
    pub seen: bool,
    pub signed: bool,
    /// Why there is no connection.
    pub lost: Option<String>,
    /// What gosyncd refused, for the user.
    pub problem: String,
    /// The window was called to the front.
    pub open: bool,
    /// This program was replaced by a new version, and should start again.
    pub outdated: bool,
    /// The version of gosyncd, if it is another one than this program.
    pub other: Option<String>,
    /// The user wants gosyncd to be started.
    start: bool,
}

/// A gosyncd in another process. Dropping it closes the connection; gosyncd
/// goes on.
pub struct Far {
    handle: Handle,
    out: Arc<Mutex<Outer>>,
    line: Arc<Line>,
}

/// The connection that is open now.
#[derive(Default)]
struct Line {
    now: Mutex<Option<UnixStream>>,
    over: AtomicBool,
}

impl Line {
    fn now(&self) -> MutexGuard<'_, Option<UnixStream>> {
        self.now.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Far {
    /// Connects, and starts gosyncd first if it is not running. If the
    /// connection is lost it comes back by itself, as after an update.
    pub fn new(env: Env, wake: Wake) -> Far {
        let (handle, orders) = Handle::far();
        let far = Far {
            handle: handle.clone(),
            out: Default::default(),
            line: Default::default(),
        };
        let line = far.line.clone();
        std::thread::spawn(move || pass_on(orders, &line));
        let (out, line) = (far.out.clone(), far.line.clone());
        std::thread::spawn(move || {
            Reader {
                env,
                handle,
                out,
                line,
                wake,
                me: myself(),
            }
            .run()
        });
        far
    }

    pub fn handle(&self) -> Handle {
        self.handle.clone()
    }

    pub fn out(&self) -> MutexGuard<'_, Outer> {
        self.out.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The user wants gosyncd to be started again.
    pub fn start(&self) {
        let mut o = self.out();
        (o.start, o.lost) = (true, None)
    }

    /// Forgets the account. Waits until gosyncd has done that.
    pub fn sign_out(&self, env: &Env) -> impl FnOnce() + Send + 'static {
        let (env, out) = (env.clone(), self.out.clone());
        move || {
            let answer = call(&env, &["logout"]);
            let mut o = out.lock().unwrap_or_else(|e| e.into_inner());
            match answer {
                Ok(v) if v["error"].is_string() => {
                    o.problem = v["error"].as_str().unwrap_or("").into()
                }
                Ok(_) => o.signed = false,
                Err(e) => o.problem = e.to_string(),
            }
        }
    }
}

impl Drop for Far {
    fn drop(&mut self) {
        self.line.over.store(true, Relaxed);
        if let Some(s) = &*self.line.now() {
            let _ = s.shutdown(Shutdown::Both);
        }
    }
}

/// Sends the commands of the window. Without a connection they are lost: the
/// window then says so.
fn pass_on(orders: Receiver<Cmd>, line: &Line) {
    for c in orders {
        if line.over.load(Relaxed) {
            return;
        }
        if let Some(s) = &mut *line.now() {
            let text = json!({"do": ["order"], "with": c}).to_string() + "\n";
            let _ = s.write_all(text.as_bytes());
        }
    }
}

/// The file of this program, and what tells whether it is still the same.
fn myself() -> Option<(PathBuf, (u64, i64))> {
    crate::autostart::gosyncd();
    let path = std::env::current_exe().ok()?;
    let id = file_id(&path)?;
    Some((path, id))
}

fn file_id(path: &std::path::Path) -> Option<(u64, i64)> {
    let m = std::fs::metadata(path).ok()?;
    Some((m.ino(), m.mtime()))
}

/// Keeps the copy up to date.
struct Reader {
    env: Env,
    handle: Handle,
    out: Arc<Mutex<Outer>>,
    line: Arc<Line>,
    wake: Wake,
    me: Option<(PathBuf, (u64, i64))>,
}

impl Reader {
    fn out(&self) -> MutexGuard<'_, Outer> {
        self.out.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn over(&self) -> bool {
        self.line.over.load(Relaxed)
    }

    fn run(self) {
        // Once at the beginning, and when the user asks for it. Not each time:
        // somebody may have ended it on purpose, for example for an update.
        // Only the connection for Google Drive starts and ends gosyncd: there
        // is one for both drives, and two would get in each other's way.
        let first = self.env.cloud == Cloud::Google;
        let patience = if first { 3 } else { 15 };
        let mut start = first;
        let mut since = Instant::now();
        while !self.over() {
            let link = if start {
                self.start()
            } else {
                Link::open(&self.env)
                    .map_err(|_| "It has ended, or was stopped.".to_string())
            };
            match link {
                Ok(l) => {
                    if self.replaced() {
                        self.out().outdated = true;
                        return (self.wake)();
                    }
                    self.out().other = (l.version != crate::VERSION)
                        .then(|| l.version.clone());
                    let _ = self.listen(l);
                    *self.line.now() = None;
                    since = Instant::now()
                }
                // A restart of gosyncd takes a moment.
                Err(e) if start || since.elapsed().as_secs() >= patience => {
                    let mut o = self.out();
                    let new = o.lost.is_none() && !o.start;
                    if new {
                        o.lost = Some(e)
                    }
                    drop(o);
                    if new {
                        (self.wake)()
                    }
                }
                Err(_) => {}
            }
            start = false;
            let begin = Instant::now();
            let most = Duration::from_millis(match self.out().lost {
                Some(_) => 2000,
                None => 200,
            });
            while begin.elapsed() < most && !self.over() && !start {
                std::thread::sleep(Duration::from_millis(50));
                start = std::mem::take(&mut self.out().start);
                if start && !first {
                    (start, since) = (false, Instant::now())
                }
            }
        }
    }

    /// Whether a new version was installed over this program.
    fn replaced(&self) -> bool {
        self.me
            .as_ref()
            .is_some_and(|(p, id)| file_id(p).is_some_and(|now| now != *id))
    }

    /// Connects to a gosyncd of this version.
    fn start(&self) -> Result<Link, String> {
        let open = || {
            wake(&self.env)?;
            Link::open(&self.env).map_err(|e| e.to_string())
        };
        // One from before gosyncd holds the lock, so gosyncd cannot start.
        if Link::open(&self.env)
            .is_err_and(|e| e.kind() == io::ErrorKind::Unsupported)
        {
            end(&self.env)?
        }
        let l = open()?;
        if l.version == crate::VERSION || self.replaced() {
            return Ok(l);
        }
        // An old one, from before an update. Its files are new already.
        drop(l);
        end(&self.env)?;
        open()
    }

    /// Reads until the connection ends.
    fn listen(&self, mut l: Link) -> io::Result<()> {
        l.ask(&["view"], Value::Null)?;
        *self.line.now() = Some(l.patient()?);
        while !self.over() {
            let mut v = l.next()?;
            if let Some(e) = v["error"].as_str() {
                self.out().problem = e.into()
            }
            if let Some(m) = v["view"].as_object_mut() {
                self.take(m)
            }
            (self.wake)()
        }
        Ok(())
    }

    fn take(&self, m: &mut Map<String, Value>) {
        // The view first: whoever sees `signed` finds it complete.
        apply(&self.handle, m);
        let mut o = self.out();
        let b = &mut o.beside;
        if let Some(n) = get(m, "turn") {
            b.turn = n
        }
        if let Some(k) = get(m, "key") {
            b.key = k
        }
        if let Some(k) = get(m, "can_sign_in") {
            b.can_sign_in = k
        }
        if let Some(k) = get(m, "can_onedrive") {
            b.can_onedrive = k
        }
        if let Some(t) = get(m, "theme") {
            b.theme = t
        }
        if let Some(t) = get(m, "browser") {
            b.browser = t
        }
        if let Some(n) = get(m, "shows") {
            let more = n > b.shows;
            b.shows = n;
            o.open |= more && o.seen
        }
        if let Some(s) = get(m, "signed") {
            o.signed = s
        }
        (o.seen, o.lost) = (true, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::Phase;

    #[test]
    fn only_what_is_new_goes_over() {
        let (near, _) = Handle::far();
        let (copy, _) = Handle::far();
        let mut t = Teller::default();
        let b = Beside::default();
        let mut pass = |b: &Beside| {
            let mut v = t.news(b, Some(&near))?;
            let m = v["view"].as_object_mut().unwrap();
            let names: Vec<String> = m.keys().cloned().collect();
            apply(&copy, m);
            Some(names)
        };
        let file = |n: usize| Action::Download {
            id: n.to_string(),
            path: format!("a/{n}.txt"),
        };
        {
            let mut v = near.view();
            v.folders = Arc::new(vec![FolderRow::default(); 3]);
            v.picks.off.insert("x".into());
            v.synced_at = Some(Instant::now());
            v.logged = 1;
            v.events.push_front(Event {
                what: file(1),
                at: Instant::now() - Duration::from_secs(90),
            });
        }
        assert!(pass(&b).unwrap().len() > 20);
        assert_eq!(pass(&b), None, "nothing has changed");
        {
            let v = copy.view();
            assert_eq!((v.folders.len(), v.logged), (3, 1));
            assert!(v.picks.off.contains("x") && v.synced_at.is_some());
            let old = v.events[0].at.elapsed().as_secs();
            assert!((89..=92).contains(&old), "{old}");
        }
        {
            let mut v = near.view();
            for n in 2..4 {
                v.events.push_front(Event {
                    what: file(n),
                    at: Instant::now(),
                });
                v.logged += 1
            }
            v.phase = Phase::Syncing;
            v.progress = Some(Step {
                at: Progress {
                    done: 1,
                    total: 2,
                    next: file(4),
                    size: 10,
                    bytes_done: 5,
                    bytes_total: 15,
                    whole: None,
                    finished: vec![],
                    active: vec![],
                },
                rows: vec![Row::new(&file(4), 10, Arc::new(AtomicU64::new(7)))],
            })
        }
        assert_eq!(pass(&b).unwrap(), ["events", "phase", "progress"]);
        {
            let v = copy.view();
            assert_eq!(v.events.len(), 3);
            assert!(v.events[0].what == file(3) && v.events[2].what == file(1));
            let s = v.progress.as_ref().unwrap();
            assert_eq!((s.at.total, s.rows[0].moved()), (2, 7));
            assert_eq!(s.rows[0].path, "a/4.txt");
        }
        near.view().progress = None;
        assert_eq!(pass(&b).unwrap(), ["progress"]);
        assert!(copy.view().progress.is_none());
        // somebody else: nothing of the old one stays
        *near.view() = View::default();
        let b = Beside {
            turn: 1,
            ..Default::default()
        };
        pass(&b);
        let v = copy.view();
        assert!(v.events.is_empty() && v.folders.is_empty() && v.logged == 0);
    }
}
