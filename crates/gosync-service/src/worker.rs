// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Runs the sync engine on its own thread and tells the window about it.

#[cfg(unix)]
use crate::demand::{Demand, Seen, Trouble};
#[cfg(any(test, feature = "pretend", debug_assertions))]
use crate::demo::{self, DemoOp};
use crate::drives::Drive;
use crate::place::{self, Place};
use crate::settings::{Env, Settings, SignedIn};
use crate::to_send::ToSend;
use crate::watch::Watch;
#[cfg(any(test, feature = "pretend", debug_assertions))]
use gosync_core::pretend::Fake;
use gosync_core::store::Store;
use gosync_core::{
    Action, Deletes, Engine, Lanes, Mode, Options, Picks, RemoteError, Rules,
    SyncError,
};
use gosync_google::{About, Google, Limits};
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, UNIX_EPOCH};

/// Every icon in the program. What it looks like is up to the front end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Cloud,
    Folder,
    File,
    Person,
    Sliders,
    Down,
    Up,
    Move,
    Trash,
    Warn,
    Check,
    Pause,
    NoSignal,
    Question,
}

/// How far it is. The front end gets one of these every now and then.
#[derive(
    Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize,
)]
#[serde(default)]
pub struct Far {
    pub files: usize,
    pub of: usize,
    pub bytes: u64,
    pub of_bytes: u64,
}

/// What came out of it.
#[derive(
    Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize,
)]
#[serde(default)]
pub struct Outcome {
    pub text: String,
    /// How many files were freed.
    pub freed: usize,
    /// What was not done: which file, and why.
    pub skipped: Vec<(String, String)>,
}

/// Something that waits for a yes in the window.
#[derive(
    Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize,
)]
#[serde(default)]
pub struct Question {
    /// Another number for each question.
    pub asked: usize,
    /// What a yes does, for `Handle::files`.
    pub how: String,
    pub paths: Vec<PathBuf>,
    /// As people know them.
    pub names: Vec<String>,
    pub files: usize,
    pub bytes: u64,
    /// For so many months nobody opened them.
    pub months: u32,
}

/// What the window can ask for.
#[derive(serde::Serialize, serde::Deserialize)]
pub enum Cmd {
    /// Look for changes now.
    Sync,
    /// What to do with a large deletion that was held back.
    Deletes(Deletes),
    /// Other folders were ticked.
    Pick(Picks),
    /// Other choices for conflicts and deletions.
    Rules(Rules),
    /// First run: folders chosen, go.
    Start {
        picks: Picks,
        folder: PathBuf,
        two_way: bool,
        rules: Rules,
        /// Files on demand, on or off. None: as it is.
        #[serde(default)]
        on_demand: Option<bool>,
        /// The folder may have files in it already.
        #[serde(default)]
        keep: bool,
    },
    /// First run: what is in this folder?
    Place(PathBuf),
    /// Download only, or both ways. If there is something to send, that is
    /// asked about first.
    Mode(Mode),
    /// The answer: send the changes in the list with this number.
    Send(u64),
    /// Stop syncing, or go on.
    Pause(bool),
    /// Minutes between two passes.
    Every(u64),
    Notify(bool),
    /// Download files when they are opened, or all of them.
    OnDemand(bool),
    /// Files and folders by ID that are always here, or not any more.
    Keep(Vec<String>, bool),
    /// Counts files and bytes in these places, and deletes them on Drive and
    /// here if the user has said so.
    #[serde(skip)]
    Delete(Vec<String>, bool, Sender<Result<(usize, u64), String>>),
    /// Free up space by itself after so many months. 0: never.
    FreeAfter(u32),
    /// How much of the connection to use, in bytes a second.
    Pace {
        lanes: usize,
        down: u64,
        up: u64,
    },
    /// `fetch`, `keep`, `unkeep` or `free` for these paths, in the background.
    Files(String, Vec<PathBuf>),
    /// How the window looks, and which browser it opens. gosyncd only keeps
    /// that.
    Looks {
        theme: String,
        browser: String,
    },
    /// A button of the demo.
    #[cfg(any(test, feature = "pretend", debug_assertions))]
    #[serde(skip)]
    Demo(DemoOp),
    /// Something is different in the folder, says the system.
    #[serde(skip)]
    Changed,
    #[serde(skip)]
    Quit,
}

/// What the worker is doing, in one word.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
)]
pub enum Phase {
    /// Waiting for the next pass.
    #[default]
    Idle,
    Syncing,
    Paused,
    /// No connection, or Google wants a break. It goes on by itself.
    Offline,
    /// Signed in, but the user has not chosen folders yet.
    Setup,
    /// Google does not accept the sign-in any more.
    SignedOut,
    /// The pass could not run at all; see `View::error`.
    Stuck,
}

/// A line under "Recent activity".
pub struct Event {
    pub what: Action,
    pub at: Instant,
}

/// A folder on Drive and what lies directly in it.
#[derive(
    Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize,
)]
pub struct FolderRow {
    pub id: String,
    pub path: String,
    pub own_bytes: u64,
    pub own_files: usize,
    pub has_folders: bool,
}

/// Sorted as a tree: a folder comes right before what is in it.
fn as_tree(mut list: Vec<gosync_core::FolderInfo>) -> Vec<FolderRow> {
    list.sort_by_cached_key(|f| {
        f.path
            .split('/')
            .map(|s| (s.to_lowercase(), s.to_string()))
            .collect::<Vec<_>>()
    });
    let with: HashSet<String> = list
        .iter()
        .filter_map(|f| Some(f.path.rsplit_once('/')?.0.to_string()))
        .collect();
    list.into_iter()
        .map(|f| FolderRow {
            has_folders: with.contains(&f.path),
            id: f.id,
            path: f.path,
            own_bytes: f.bytes,
            own_files: f.files,
        })
        .collect()
}

/// What fills the Drive, from the record.
fn count_up(engine: &Engine<Drive>) -> crate::usage::Usage {
    let mut sum = crate::usage::Usage::default();
    let _ = engine.each_file(|name, bytes, here| sum.add(name, bytes, here));
    match engine.options.shown {
        true => sum.without_marks(engine.folder()),
        false => sum,
    }
}

/// A step that is running, for example one of several downloads.
#[derive(Clone, Debug)]
pub struct Row {
    pub what: Action,
    pub icon: Icon,
    pub words: &'static str,
    pub path: String,
    pub size: u64,
    moved: Arc<AtomicU64>,
}

impl Row {
    /// A step in words. What needs no words is a comparison.
    pub(crate) fn new(a: &Action, size: u64, moved: Arc<AtomicU64>) -> Row {
        let (icon, words, path) =
            describe(a).unwrap_or((Icon::Check, "Comparing", ""));
        Row {
            what: a.clone(),
            icon,
            words,
            path: path.to_string(),
            size,
            moved,
        }
    }

    #[cfg(debug_assertions)]
    pub fn advance(&self, bytes: u64) {
        self.moved.fetch_add(bytes, Relaxed);
    }

    /// What goes on now. `words` tell what was done, once it is.
    pub fn doing(&self) -> &'static str {
        match self.icon {
            Icon::Down => "Downloading",
            Icon::Up => "Uploading",
            _ => self.words,
        }
    }

    /// Bytes that are through.
    pub fn moved(&self) -> u64 {
        self.moved.load(Relaxed).min(self.size)
    }
}

/// What is happening now. There is always at least one row.
#[derive(Clone, Debug)]
pub struct Step {
    pub at: gosync_core::Progress,
    pub rows: Vec<Row>,
}

/// How often to look for changes in the folder between passes, if the system
/// does not report them. If it does, not more often than this.
const LOOK: Duration =
    Duration::from_millis(if cfg!(any(test, feature = "pretend")) {
        50
    } else {
        2000
    });

/// How long to wait after a report, because one is seldom alone.
const SOON: Duration =
    Duration::from_millis(if cfg!(any(test, feature = "pretend")) {
        10
    } else {
        300
    });

/// A look without a report, in case that one was lost.
const SURELY: Duration = Duration::from_secs(300);

/// How long until the next try, if something stopped the sync.
const AGAIN: Duration =
    Duration::from_millis(if cfg!(any(test, feature = "pretend")) {
        50
    } else {
        30_000
    });

/// So often it looks for files that nobody has opened for long.
const A_DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// How long a file must rest before it is uploaded.
const CALM: Duration =
    Duration::from_millis(if cfg!(any(test, feature = "pretend")) {
        100
    } else {
        2000
    });

/// How much of the connection syncing may use. All of it can be changed while
/// files are on their way.
#[derive(Clone, Debug)]
pub struct Pace {
    /// Downloads at the same time.
    pub lanes: Lanes,
    /// Bytes a second.
    pub limits: Arc<Limits>,
}

impl Pace {
    /// As the user has set it.
    fn new(s: &Settings) -> Pace {
        let limits = Limits::default();
        limits.down.set(s.limit_down);
        limits.up.set(s.limit_up);
        Pace {
            lanes: s.lanes.into(),
            limits: Arc::new(limits),
        }
    }
}

impl Default for Pace {
    fn default() -> Pace {
        Pace::new(&Settings::default())
    }
}

/// Everything the window shows.
#[derive(Default)]
pub struct View {
    pub phase: Phase,
    /// A pass is running, also while it is about to stop for a pause.
    running: bool,
    pub progress: Option<Step>,
    /// What happens before the first step of a pass.
    pub looking: Arc<gosync_core::Looking>,
    /// Bytes of the current upload that are through already.
    pub moved: Arc<AtomicU64>,
    /// Bytes of all files since the start.
    pub traffic: Arc<AtomicU64>,
    /// Why it is stuck, or what it is waiting for.
    pub error: String,
    /// The newest first.
    pub events: VecDeque<Event>,
    /// Files on demand that are being downloaded, beside the pass.
    pub arriving: Vec<Row>,
    /// All events so far, also those that are no longer in the list.
    pub logged: usize,
    /// The last notification, and how many there were. A front end on a
    /// desktop shows it.
    pub note: Option<(usize, Note, String)>,
    /// What could not be synced, and why.
    pub issues: Vec<String>,
    /// Deletions that wait for the user.
    pub held: Vec<Action>,
    /// Changes that stay here because of "Download only".
    pub not_sent: usize,
    /// The question before the change to both ways, while it is open.
    pub to_send: Option<ToSend>,
    /// How often that was asked.
    pub asked: usize,
    /// Something was being edited just now, and goes up in a moment.
    pub fresh: bool,
    pub synced_at: Option<Instant>,
    /// The first row stands for files that are in no folder.
    pub folders: Arc<Vec<FolderRow>>,
    pub picks: Picks,
    pub rules: Rules,
    pub two_way: bool,
    pub notify: bool,
    /// Files are downloaded when they are opened.
    pub on_demand: bool,
    /// Files that were not opened for so many months are freed. 0: never.
    pub free_after: u32,
    /// The window asks this.
    pub question: Option<Question>,
    /// The files are in the hidden folder, and programs see them in the synced
    /// one.
    pub shown: bool,
    /// The folder that programs see.
    #[cfg(unix)]
    pub tree: gosync_folder::tree::WeakTree,
    /// That was switched off, but not everything is here yet.
    pub leaving: bool,
    /// Why it could not be switched on or off.
    pub demand_trouble: String,
    /// Files and folders that are always here nevertheless, by ID.
    pub keep: HashSet<String>,
    /// Where they are.
    pub kept_paths: HashSet<String>,
    /// What `Cmd::Files` is doing, and how far it is.
    pub handling: Option<(String, Far)>,
    /// Downloads that somebody has asked for, beside the pass.
    pub fetching: Vec<(u64, Far)>,
    /// What is kept from now on, while its files are downloaded beside the
    /// pass. The pass would get the same ones.
    pub coming: HashSet<String>,
    /// What came out of the last one, and how many there were.
    pub handled: Option<(usize, Outcome)>,
    pub every_min: u64,
    pub pace: Pace,
    pub folder: PathBuf,
    pub ready: bool,
    /// The folder that was looked into last, before the first sync.
    pub place: Option<Place>,
    /// Files on Drive that are in the chosen folders and the others.
    pub files: usize,
    pub about: About,
    pub usage: crate::usage::Usage,
    /// A pretend Drive, not a real one.
    #[cfg(any(test, feature = "pretend", debug_assertions))]
    pub demo: bool,
    #[cfg(any(test, feature = "pretend", debug_assertions))]
    pub offline_demo: bool,
}

impl View {
    /// True for the pretend Drive, which only test builds have.
    pub fn is_demo(&self) -> bool {
        #[cfg(any(test, feature = "pretend", debug_assertions))]
        return self.demo;
        #[cfg(not(any(test, feature = "pretend", debug_assertions)))]
        false
    }

    /// Open file managers hear of what the engine has done.
    #[cfg(unix)]
    fn files_changed(&self) {
        if let Some(t) = self.tree.get() {
            t.changed()
        }
    }
}

/// Tells the window to draw itself again.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// Sees and steers a worker. Outlives it without harm.
#[derive(Clone)]
pub struct Handle {
    view: Arc<Mutex<View>>,
    paused: Arc<AtomicBool>,
    /// Breaks off whatever is being transferred.
    halt: Arc<AtomicBool>,
    /// The worker is ending.
    over: Arc<AtomicBool>,
    /// Commands that wait. A pass makes way for them, and goes on after them.
    waiting: Arc<AtomicU64>,
    /// Where the record is, for those who only want to look something up.
    pub(crate) record: PathBuf,
    send: Sender<Cmd>,
    /// The worker is in another process, see `mirror`.
    far: bool,
    /// Tells whoever shows the view that there is something new.
    wake: Wake,
}

/// The thread that syncs. Dropping it ends the thread.
pub struct Worker {
    handle: Handle,
    thread: Option<JoinHandle<()>>,
}

impl std::ops::Deref for Worker {
    type Target = Handle;

    fn deref(&self) -> &Handle {
        &self.handle
    }
}

impl View {
    /// How far the downloads are that somebody has asked for, all together.
    pub fn all_fetching(&self) -> Option<Far> {
        let mut all = self.fetching.iter().map(|f| &f.1);
        let first = all.next()?.clone();
        Some(all.fold(first, |a, b| Far {
            files: a.files + b.files,
            of: a.of + b.of,
            bytes: a.bytes + b.bytes,
            of_bytes: a.of_bytes + b.of_bytes,
        }))
    }

    /// The same, unless there is something more important to say.
    pub fn downloading(&self) -> Option<Far> {
        let calm = matches!(self.phase, Phase::Idle | Phase::Syncing);
        self.all_fetching()
            .filter(|f| calm && self.held.is_empty() && f.of > 0)
    }

    /// As it is shown: those downloads are a sync too.
    pub fn shown_phase(&self) -> Phase {
        match self.downloading() {
            Some(_) => Phase::Syncing,
            None => self.phase,
        }
    }

    /// With the parts of the files that are arriving.
    pub fn usage_now(&self) -> crate::usage::Usage {
        let mut u = self.usage;
        for r in self
            .progress
            .iter()
            .flat_map(|s| &s.rows)
            .chain(&self.arriving)
            .filter(|r| r.icon == Icon::Down)
        {
            u.arrived(&r.path, r.moved())
        }
        u
    }

    /// Adds a line under "Recent activity".
    pub(crate) fn log(&mut self, what: Action) {
        if describe(&what).is_some() {
            let at = Instant::now();
            self.events.push_front(Event { what, at });
            self.events.truncate(200);
            self.logged += 1;
        }
    }

    /// Puts what the user chose into the settings.
    pub fn keep(&self, s: &mut Settings) {
        (s.two_way, s.every_min, s.notify, s.ready, s.rules) = (
            self.two_way,
            self.every_min,
            self.notify,
            self.ready,
            self.rules,
        );
        s.on_demand = Some(self.on_demand);
        s.free_after = self.free_after;
        s.always_here = self.keep.clone();
        s.lanes = self.pace.lanes.get();
        s.limit_down = self.pace.limits.down.get();
        s.limit_up = self.pace.limits.up.get();
        (s.folder, s.excluded, s.included) = (
            self.folder.clone(),
            self.picks.off.clone(),
            self.picks.on.clone(),
        );
    }
}

/// What an action means to a person: icon, words, path. None for bookkeeping.
pub fn describe(a: &Action) -> Option<(Icon, &'static str, &str)> {
    use Action::*;
    Some(match a {
        Adopt { .. } | Forget { .. } => return None,
        MakeLocalFolder { path, .. } => {
            (Icon::Folder, "New folder from Drive", path)
        }
        MakeRemoteFolder { path } => {
            (Icon::Folder, "New folder on Drive", path)
        }
        MoveLocal { to, .. } => (Icon::Move, "Moved here, as on Drive", to),
        MoveRemote { to, .. } => (Icon::Move, "Moved on Drive", to),
        Download { path, .. } | Bring { path } => {
            (Icon::Down, "Downloaded", path)
        }
        Show { path, .. } => (Icon::Down, "On Drive only", path),
        UploadNew { path } => (Icon::Up, "Uploaded", path),
        UploadEdit { path, .. } => (Icon::Up, "Updated on Drive", path),
        TrashLocal { path, .. } => {
            (Icon::Trash, "Moved to GoSync's trash", path)
        }
        TrashRemote { path, .. } => {
            (Icon::Trash, "Moved to Drive's trash", path)
        }
        SetAside { path } => {
            (Icon::Trash, "Replaced by the version from Drive", path)
        }
        Free { path } => {
            (Icon::Check, "Freed up space, only on Drive now", path)
        }
        KeepBoth { path } => {
            (Icon::Warn, "Changed on both sides, kept both", path)
        }
    })
}

impl Worker {
    /// Shows a picture and syncs nothing at all.
    #[cfg(debug_assertions)]
    pub fn scene(scene: crate::scene::Scene) -> Worker {
        let view = scene.view();
        let rows = view.progress.iter().flat_map(|s| s.rows.clone()).collect();
        let traffic = view.traffic.clone();
        let (send, recv) = channel();
        let handle = Handle {
            view: Arc::new(Mutex::new(view)),
            paused: Default::default(),
            halt: Default::default(),
            over: Default::default(),
            waiting: Default::default(),
            record: Default::default(),
            send,
            far: false,
            wake: Arc::new(|| {}),
        };
        let thread = Some(std::thread::spawn(move || {
            crate::scene::play(scene, rows, traffic, recv)
        }));
        Worker { handle, thread }
    }

    /// Syncs with the pretend Drive.
    #[cfg(any(test, feature = "pretend", debug_assertions))]
    pub fn demo(drive: Fake, home: PathBuf, wake: Wake) -> Worker {
        let view = View {
            two_way: true,
            ready: true,
            demo: true,
            folder: home.join("Google Drive"),
            notify: true,
            every_min: 5,
            ..Default::default()
        };
        let play = Some(drive.clone());
        Worker::start(
            Drive::Demo(drive),
            home.join("record.db"),
            view,
            play,
            Default::default(),
            wake,
        )
    }

    /// Syncs with the user's Google Drive. `paused`: only after `pause(false)`.
    pub fn google(
        env: &Env,
        who: &SignedIn,
        s: &Settings,
        paused: bool,
        wake: Wake,
    ) -> Worker {
        let mut g = Google::new(who.account.clone(), env.google.clone());
        let record = env.record(&who.email);
        g.remember(&record.with_extension("uploads"));
        let pace = Pace::new(s);
        g.limits = pace.limits.clone();
        let (halt, moved, traffic) =
            (g.stop.clone(), g.moved.clone(), g.traffic.clone());
        let view = View {
            moved,
            traffic,
            two_way: s.two_way,
            ready: s.ready,
            folder: s.folder.clone(),
            notify: s.notify,
            on_demand: s.on_demand.unwrap_or_else(|| was_on(&s.folder)),
            keep: s.always_here.clone(),
            free_after: s.free_after,
            every_min: s.every_min,
            pace,
            picks: Picks {
                off: s.excluded.clone(),
                on: s.included.clone(),
            },
            rules: s.rules,
            about: About {
                name: who.name.clone(),
                email: who.email.clone(),
                ..Default::default()
            },
            ..Default::default()
        };
        Worker::start(
            Drive::Google(Box::new(g)),
            record,
            View {
                phase: if paused { Phase::Paused } else { view.phase },
                ..view
            },
            #[cfg(any(test, feature = "pretend", debug_assertions))]
            None,
            halt,
            wake,
        )
    }

    /// Starts the thread. `play` is the pretend Drive in the demo, so that its
    /// buttons can change it.
    fn start(
        drive: Drive,
        record: PathBuf,
        view: View,
        #[cfg(any(test, feature = "pretend", debug_assertions))] play: Option<
            Fake,
        >,
        halt: Arc<AtomicBool>,
        wake: Wake,
    ) -> Worker {
        let paused = matches!(view.phase, Phase::Paused);
        halt.store(paused, Relaxed);
        let view = Arc::new(Mutex::new(view));
        let (send, recv) = channel();
        let handle = Handle {
            view: view.clone(),
            paused: Arc::new(AtomicBool::new(paused)),
            halt,
            over: Default::default(),
            waiting: Default::default(),
            record: record.clone(),
            send,
            far: false,
            wake: wake.clone(),
        };
        let waiting = handle.waiting.clone();
        let (send, own) = (handle.send.clone(), handle.clone());
        let (paused, halt) = (handle.paused.clone(), handle.halt.clone());
        let thread = Some(std::thread::spawn(move || {
            Loop {
                handle: own,
                record,
                view,
                #[cfg(any(test, feature = "pretend", debug_assertions))]
                play,
                paused,
                halt,
                waiting,
                writing: AtomicBool::new(false),
                wake,
                send,
            }
            .run(drive, recv)
        }));
        Worker { handle, thread }
    }

    /// One in another process. Dropping it ends nothing there.
    pub fn far(handle: Handle) -> Worker {
        Worker {
            handle,
            thread: None,
        }
    }

    /// For others who want to look or give commands.
    pub fn handle(&self) -> Handle {
        self.handle.clone()
    }
}

impl Handle {
    /// What there is to show. Hold it only for a moment: the worker waits.
    pub fn view(&self) -> MutexGuard<'_, View> {
        self.view.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// For a worker in another process: whoever has the receiver passes the
    /// commands on.
    pub fn far() -> (Handle, Receiver<Cmd>) {
        let (send, orders) = channel();
        let handle = Handle {
            view: Default::default(),
            paused: Default::default(),
            halt: Default::default(),
            over: Default::default(),
            waiting: Default::default(),
            record: Default::default(),
            send,
            far: true,
            wake: Arc::new(|| {}),
        };
        (handle, orders)
    }

    /// The view was changed by somebody else than the worker.
    pub(crate) fn wake(&self) {
        (self.wake)()
    }

    /// Only what is shown: the worker somewhere else is paused already.
    pub(crate) fn mark_paused(&self, on: bool) {
        self.paused.store(on, Relaxed)
    }

    /// Passes on a command. A running pass stops for it, except for "sync now",
    /// which it is doing already, and for what it reads all the time.
    pub fn send(&self, c: Cmd) {
        // These count at once, here and in a copy.
        let c = match c {
            Cmd::Every(n) => {
                self.view().every_min = n.clamp(1, 60);
                if self.far {
                    c
                } else {
                    Cmd::Sync
                }
            }
            Cmd::Notify(on) => {
                self.view().notify = on;
                c
            }
            // The worker hears of it after the pass: what is on its way is not
            // broken off.
            Cmd::Keep(ref ids, on) if !self.far => {
                let keep = {
                    let keep = &mut self.view().keep;
                    for id in ids {
                        if on {
                            keep.insert(id.clone());
                        } else {
                            keep.remove(id);
                        }
                    }
                    keep.clone()
                };
                let at = Store::look(&self.record, |s| s.kept_paths(&keep));
                if let Ok(at) = at {
                    self.view().kept_paths = at
                }
                self.wake();
                c
            }
            Cmd::Pace { lanes, down, up } => {
                let v = self.view();
                v.pace
                    .lanes
                    .set(lanes.clamp(1, crate::settings::MOST_LANES));
                v.pace.limits.down.set(down);
                v.pace.limits.up.set(up);
                c
            }
            c => c,
        };
        if self.far {
            let _ = self.send.send(c);
            return;
        }
        match c {
            Cmd::Notify(_)
            | Cmd::Pace { .. }
            | Cmd::Files(..)
            | Cmd::Looks { .. } => return,
            Cmd::Pause(on) => return self.pause(on),
            _ => {}
        }
        if !matches!(c, Cmd::Sync | Cmd::Keep(..)) {
            self.waiting.fetch_add(1, Relaxed);
        }
        let _ = self.send.send(c);
    }

    /// `fetch`, `keep`, `unkeep` or `free`, in the background. The view tells
    /// what becomes of it.
    pub fn files(&self, how: &str, paths: Vec<PathBuf>) {
        if self.far {
            return self.send(Cmd::Files(how.into(), paths));
        }
        // Without a wait, so there is nothing to say if one is on its way.
        #[cfg(unix)]
        let _ = crate::files::later(self, how.into(), paths, false);
    }

    /// Whether the worker is ending, so that nobody should wait for it.
    pub(crate) fn over(&self) -> bool {
        self.over.load(Relaxed)
    }

    /// Whether the user has paused syncing.
    pub fn paused(&self) -> bool {
        self.paused.load(Relaxed)
    }

    /// Pauses, also in the middle of a transfer, or goes on.
    pub fn pause(&self, on: bool) {
        if self.far {
            return self.send(Cmd::Pause(on));
        }
        let mut v = self.view();
        let before = self.paused.swap(on, Relaxed);
        self.halt.store(on, Relaxed);
        // Resuming what is not paused must not change what is shown. And a pass
        // that has not noticed a short pause simply goes on.
        if on {
            v.phase = Phase::Paused
        } else if before {
            v.phase = if v.running {
                Phase::Syncing
            } else {
                Phase::Idle
            }
        }
        drop(v);
        if !on {
            self.send(Cmd::Sync);
        }
    }

    /// Looks for changes at once. Ends a pause.
    pub fn sync_now(&self) {
        if self.paused() {
            self.pause(false)
        } else {
            self.send(Cmd::Sync)
        }
    }
}

impl Drop for Worker {
    /// Breaks off the transfers, and waits until the record is closed.
    fn drop(&mut self) {
        if let Some(t) = self.thread.take() {
            self.halt.store(true, Relaxed);
            self.over.store(true, Relaxed);
            self.send(Cmd::Quit);
            let _ = t.join();
        }
    }
}

/// What the thread works with.
struct Loop {
    record: PathBuf,
    view: Arc<Mutex<View>>,
    #[cfg(any(test, feature = "pretend", debug_assertions))]
    play: Option<Fake>,
    paused: Arc<AtomicBool>,
    halt: Arc<AtomicBool>,
    waiting: Arc<AtomicU64>,
    /// Somebody was writing a file during the last pass.
    writing: AtomicBool,
    wake: Wake,
    /// To itself, for what the system reports.
    send: Sender<Cmd>,
    /// For work in the background.
    handle: Handle,
}

/// Hears of changes in the folder, where that is possible.
#[derive(Default)]
struct Ears {
    watch: Option<Watch>,
    /// The folder.
    at: PathBuf,
    /// A report is on its way already.
    told: Arc<AtomicBool>,
    /// Why it does not work, as said in the log.
    deaf: String,
}

impl Ears {
    fn work(&self) -> bool {
        self.watch.as_ref().is_some_and(Watch::works)
    }

    /// Listens, or tries it again.
    fn open(&mut self, folder: &std::path::Path, send: &Sender<Cmd>) {
        if self.work() && self.at == folder {
            return;
        }
        self.at = folder.into();
        self.watch = None;
        let (send, told) = (send.clone(), self.told.clone());
        let watch = Watch::new(folder, move || {
            if !told.swap(true, Relaxed) {
                let _ = send.send(Cmd::Changed);
            }
        });
        match watch {
            Ok(w) => (self.watch, self.deaf) = (Some(w), String::new()),
            Err(e) => {
                let why = e.to_string();
                if why != self.deaf {
                    eprintln!(
                        "Changes in {} are not reported by the system ({why}). \
                            GoSync looks for them every {} seconds.",
                        folder.display(),
                        LOOK.as_secs()
                    );
                    self.deaf = why
                }
            }
        }
    }
}

impl Loop {
    /// Changes what the window shows, and has it drawn again.
    fn set(&self, f: impl FnOnce(&mut View)) {
        f(&mut self.view.lock().unwrap_or_else(|e| e.into_inner()));
        (self.wake)();
    }

    /// Opens the record with the settings from the view.
    fn open(&self, drive: Drive, store: Store) -> Engine<Drive> {
        let v = self.view.lock().unwrap();
        let options = Options {
            mode: if v.two_way {
                Mode::TwoWay
            } else {
                Mode::DownloadOnly
            },
            picks: v.picks.clone(),
            rules: v.rules,
            keep: v.keep.clone(),
            lanes: v.pace.lanes.clone(),
            calm: CALM,
            ..Default::default()
        };
        Engine::with(drive, store, &v.folder, options)
    }

    fn record(&self) -> Result<Store, SyncError> {
        #[cfg(any(test, feature = "pretend", debug_assertions))]
        if self.play.is_some() {
            std::fs::create_dir_all(&self.view.lock().unwrap().folder)?
        }
        if let Some(d) = self.record.parent() {
            std::fs::create_dir_all(d)?
        }
        Ok(Store::open(&self.record)?)
    }

    /// Tries until the record can be opened. The disk may just be full, and
    /// that must not end the sync for good. None: it is over.
    fn patiently(&self, recv: &Receiver<Cmd>) -> Option<Store> {
        let before = self.view.lock().unwrap().phase;
        let mut later = vec![];
        let store = loop {
            let e = match self.record() {
                Ok(s) => break s,
                Err(e) => e.to_string(),
            };
            self.set(|v| (v.phase, v.error) = (Phase::Stuck, e));
            match recv.recv_timeout(AGAIN) {
                Ok(Cmd::Sync) | Err(RecvTimeoutError::Timeout) => {}
                Ok(Cmd::Quit) | Err(RecvTimeoutError::Disconnected) => {
                    return None
                }
                Ok(c) => later.push(c),
            }
        };
        self.set(|v| {
            if v.phase == Phase::Stuck {
                (v.phase, v.error) = (before, String::new())
            }
        });
        // What was asked for meanwhile is done now.
        for c in later {
            let _ = self.send.send(c);
        }
        Some(store)
    }

    /// The life of the thread: a pass when one is due, and commands in between.
    fn run(self, drive: Drive, recv: Receiver<Cmd>) {
        let Some(store) = self.patiently(&recv) else {
            return;
        };
        let mut engine = self.open(drive, store);
        let mut due = Instant::now();
        let (mut seen, mut look_at) = (0, Instant::now());
        // Looking at very many files takes a while, so there is a rest between.
        let (mut ears, mut rested) = (Ears::default(), Instant::now());
        #[cfg(unix)]
        let mut demand = {
            let view = Arc::downgrade(&self.view);
            Demand::new(show(), Seen(Some((view, self.wake.clone()))))
        };
        // When files were last freed by itself.
        let mut freed: Option<Instant> = None;
        loop {
            if Instant::now() >= due {
                // The folder is shown also while nothing is synced.
                #[cfg(unix)]
                let shown = self.arrange(&mut demand, &mut engine);
                #[cfg(not(unix))]
                let shown = true;
                if !self.paused.load(Relaxed) && shown {
                    if self.view.lock().unwrap().ready {
                        // Before the pass, or a change after it would be
                        // missed.
                        ears.open(engine.folder(), &self.send);
                        self.pass(&mut engine);
                        #[cfg(unix)]
                        self.leave(&mut demand, &mut engine);
                        #[cfg(unix)]
                        if freed.is_none_or(|t| t.elapsed() > A_DAY)
                            && self.free_unused()
                        {
                            freed = Some(Instant::now())
                        }
                    } else {
                        self.prepare(&mut engine)
                    }
                }
                let v = self.view.lock().unwrap();
                // Seconds until the next pass. Offline: soon. A limit at
                // Google: later. Stopped by something else, such as a full
                // disk: soon, for that may be over.
                let wait = if v.phase == Phase::Offline {
                    if v.error.is_empty() {
                        30
                    } else {
                        300
                    }
                } else {
                    v.every_min.max(1) * 60
                };
                let wait = if v.phase == Phase::Stuck {
                    AGAIN
                } else if v.fresh || v.leaving && v.phase == Phase::Idle {
                    CALM + CALM / 4
                } else {
                    Duration::from_secs(wait)
                };
                due = Instant::now() + wait;
                drop(v);
                seen = engine.looked;
                look_at = Instant::now()
                    + if self.writing.load(Relaxed) {
                        CALM + CALM / 4
                    } else if ears.work() {
                        SURELY
                    } else {
                        LOOK
                    };
            }
            let first = match recv.recv_timeout(
                due.min(look_at).saturating_duration_since(Instant::now()),
            ) {
                Ok(c) => c,
                Err(RecvTimeoutError::Timeout) => {
                    if Instant::now() >= look_at {
                        // Something new in the folder goes up at once, not only
                        // when the next pass is due.
                        let begin = Instant::now();
                        let (now, writing) = engine.peek();
                        rested =
                            Instant::now() + LOOK.max(begin.elapsed() * 50);
                        look_at = if writing {
                            // Once it rests, it counts as something new.
                            rested.max(Instant::now() + CALM + CALM / 4)
                        } else if ears.work() {
                            Instant::now() + SURELY
                        } else {
                            rested
                        };
                        let v = self.view.lock().unwrap();
                        if now != seen && v.ready && v.phase == Phase::Idle {
                            due = Instant::now()
                        }
                        seen = now;
                    }
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => return,
            };
            for c in std::iter::once(first).chain(recv.try_iter()) {
                let planned = due;
                if matches!(c, Cmd::Changed) {
                    ears.told.store(false, Relaxed);
                    let soon = Instant::now() + SOON;
                    look_at = look_at.min(soon.max(rested));
                    continue;
                }
                due = Instant::now();
                if !matches!(c, Cmd::Sync | Cmd::Keep(..)) {
                    self.waiting.fetch_sub(1, Relaxed);
                }
                match c {
                    Cmd::Sync => {}
                    Cmd::Deletes(d) => engine.options.deletes = d,
                    Cmd::Place(at) => {
                        let found = place::look(&at);
                        self.set(|v| v.place = Some(found))
                    }
                    Cmd::Mode(m) => {
                        if m == Mode::TwoWay {
                            self.both_ways(&mut engine, None)
                        } else {
                            engine.options.mode = m;
                            self.set(|v| (v.two_way, v.to_send) = (false, None))
                        }
                    }
                    Cmd::Send(seen) => self.both_ways(&mut engine, Some(seen)),
                    #[cfg(unix)]
                    Cmd::OnDemand(on) => self.want(&demand, &mut engine, on),
                    #[cfg(not(unix))]
                    Cmd::OnDemand(_) => {}
                    // `Handle::send` has noted it.
                    Cmd::Keep(..) => {
                        let keep = {
                            let v = self.view.lock().unwrap();
                            // At the end of that there is another one of these.
                            if !v.coming.is_empty() {
                                due = planned
                            }
                            v.keep.difference(&v.coming).cloned().collect()
                        };
                        engine.options.keep = keep;
                        let at = engine.kept_paths().unwrap_or_default();
                        self.set(|v| {
                            if v.keep == engine.options.keep {
                                v.kept_paths = at
                            }
                        })
                    }
                    Cmd::Delete(paths, really, to) => {
                        let tell = |a| {
                            self.set(|v| {
                                #[cfg(unix)]
                                v.files_changed();
                                v.log(a)
                            })
                        };
                        let done = delete(&mut engine, &paths, really, &tell);
                        let _ = to.send(done);
                        if !really {
                            due = planned
                        }
                    }
                    Cmd::FreeAfter(n) => {
                        self.set(|v| v.free_after = n);
                        freed = None;
                    }
                    Cmd::Rules(r) => {
                        engine.options.rules = r;
                        self.set(|v| v.rules = r);
                    }
                    Cmd::Pick(picks) => {
                        engine.options.picks = picks.clone();
                        self.set(|v| v.picks = picks);
                    }
                    Cmd::Start {
                        picks,
                        folder,
                        two_way,
                        mut rules,
                        on_demand,
                        keep,
                    } => {
                        // Made only here: a folder that vanishes later must not
                        // come back empty.
                        // Chosen again: the folder stays as it is.
                        let known = {
                            let v = self.view.lock().unwrap();
                            v.ready && v.folder == folder
                        };
                        let make = || {
                            place::check(&folder, keep)?;
                            std::fs::create_dir_all(&folder).map_err(|e| {
                                format!("{}: {e}", folder.display())
                            })
                        };
                        // Not half: without files on demand everything would be
                        // downloaded.
                        let can = match on_demand {
                            Some(true) => can_show(),
                            _ => Ok(()),
                        };
                        let made =
                            can.and_then(
                                |_| {
                                    if known {
                                        Ok(())
                                    } else {
                                        make()
                                    }
                                },
                            );
                        if let Err(why) = made {
                            let found = place::look(&folder);
                            self.set(|v| {
                                (v.error, v.place) = (why, Some(found))
                            });
                            due = planned; // or the error would be gone at once
                            continue;
                        }
                        #[cfg(unix)]
                        if let Some(on) = on_demand.filter(|_| known) {
                            self.want(&demand, &mut engine, on)
                        }
                        let on = if known {
                            self.view.lock().unwrap().on_demand
                        } else {
                            on_demand == Some(true)
                        };
                        if on {
                            rules.deleted_here = gosync_core::OneSide::BringBack
                        }
                        engine.options.picks = picks.clone();
                        // What was changed here until now is not sent without
                        // a question.
                        let ask = known
                            && two_way
                            && engine.options.mode == Mode::DownloadOnly;
                        let now = two_way && !ask;
                        engine.options.mode = if now {
                            Mode::TwoWay
                        } else {
                            Mode::DownloadOnly
                        };
                        engine.options.rules = rules;
                        if !known {
                            engine.set_folder(&folder);
                        }
                        self.set(|v| {
                            (v.two_way, v.rules) = (now, rules);
                            v.on_demand = on;
                            (v.picks, v.folder, v.ready, v.phase) =
                                (picks, folder, true, Phase::Idle);
                            v.to_send = None;
                        });
                        if ask {
                            self.both_ways(&mut engine, None)
                        }
                    }
                    #[cfg(any(test, feature = "pretend", debug_assertions))]
                    Cmd::Demo(op) => {
                        if let Some(fake) = &self.play {
                            demo::play(
                                op,
                                fake,
                                &self.view.lock().unwrap().folder.clone(),
                            );
                            self.set(|v| {
                                v.offline_demo = fake.d().fail_in.is_some()
                            });
                        }
                    }
                    Cmd::Quit => return,
                    // `Handle::send` has done these, and the lines above.
                    Cmd::Changed
                    | Cmd::Pause(_)
                    | Cmd::Every(_)
                    | Cmd::Notify(_)
                    | Cmd::Pace { .. }
                    | Cmd::Files(..)
                    | Cmd::Looks { .. } => {}
                }
            }
        }
    }

    /// Before each pass: is the folder shown, if it should be? If not, nothing
    /// may be synced.
    #[cfg(unix)]
    fn arrange(&self, demand: &mut Demand, engine: &mut Engine<Drive>) -> bool {
        let (ready, folder, want) = {
            let v = self.view.lock().unwrap();
            (v.ready, v.folder.clone(), v.on_demand)
        };
        if !ready {
            return true;
        }
        let trouble = demand.arrange(engine, &folder, want).err();
        let shown = trouble.is_none() && engine.options.shown;
        let tree = demand.tree();
        if let Some(t) = &tree {
            let wake = self.wake.clone();
            t.on_news(Box::new(move || wake()))
        }
        {
            let mut v = self.view.lock().unwrap();
            v.shown = shown;
            v.tree = tree.map(|t| t.weak()).unwrap_or_default()
        }
        let leaving = !want && engine.options.shown;
        match trouble {
            None => {
                self.set(|v| v.leaving = leaving);
                true
            }
            // Chosen in the setup. Going on without it would download
            // everything, and the disk may be too small for that.
            Some(Trouble::Undone(why))
                if want && !engine.was_synced().unwrap_or(false) =>
            {
                self.set(|v| (v.phase, v.error) = (Phase::Stuck, why));
                false
            }
            Some(Trouble::Undone(why)) => {
                engine.options.on_demand = false;
                self.set(|v| (v.on_demand, v.demand_trouble) = (false, why));
                true
            }
            Some(Trouble::Stuck(why)) => {
                self.set(|v| {
                    (v.phase, v.error, v.leaving) = (Phase::Stuck, why, leaving)
                });
                false
            }
        }
    }

    /// After each pass: files on demand may be over now.
    #[cfg(unix)]
    fn leave(&self, demand: &mut Demand, engine: &mut Engine<Drive>) {
        let folder = {
            let v = self.view.lock().unwrap();
            if !v.leaving || v.phase != Phase::Idle || !v.held.is_empty() {
                return;
            }
            v.folder.clone()
        };
        let go_on = || !self.halt.load(Relaxed);
        match demand.finish(engine, &folder, &go_on) {
            Ok(false) if !go_on() => {}
            Ok(true) => self.set(|v| {
                (v.leaving, v.shown) = (false, false);
                v.demand_trouble.clear()
            }),
            Ok(false) => self.set(|v| {
                v.demand_trouble = "A program is using the folder. Files on \
                    demand end when it is closed."
                    .into()
            }),
            Err(why) => self.set(|v| {
                (v.on_demand, v.leaving) = (true, false);
                v.demand_trouble = why
            }),
        }
    }

    /// Frees what was not opened for long, if the user wants that. False: not
    /// now.
    #[cfg(unix)]
    fn free_unused(&self) -> bool {
        {
            let v = self.view.lock().unwrap();
            if v.free_after == 0
                || !v.on_demand
                || !v.shown
                || v.phase != Phase::Idle
            {
                return false;
            }
        }
        let how = crate::files::AUTO.to_string();
        crate::files::later(&self.handle, how, vec![], false).is_ok()
    }

    /// The switch in the window. What can be known now is said now.
    #[cfg(unix)]
    fn want(&self, demand: &Demand, engine: &mut Engine<Drive>, on: bool) {
        let folder = self.view.lock().unwrap().folder.clone();
        let no = if on {
            demand.ready().err()
        } else if crate::demand::is_moved(&folder) {
            match crate::demand::room_for_all(&folder) {
                Ok(Ok(())) => None,
                Ok(Err(missing)) => Some(format!(
                    "Not everything has room on this computer. {} more are \
                        needed.",
                    crate::words::size(missing)
                )),
                Err(e) => Some(e.to_string()),
            }
        } else {
            None
        };
        // Deleting here only makes room from now on. The engine makes sure of
        // that as long as they are on. This is for the time after.
        if on && no.is_none() {
            engine.options.rules.deleted_here = gosync_core::OneSide::BringBack
        }
        let rules = engine.options.rules;
        self.set(|v| {
            if no.is_none() {
                (v.on_demand, v.rules) = (on, rules)
            }
            v.demand_trouble = no.unwrap_or_default()
        })
    }

    /// Changes to both ways if there is nothing to send, or if the user has
    /// seen exactly what there is. Otherwise it asks.
    fn both_ways(&self, engine: &mut Engine<Drive>, seen: Option<u64>) {
        if engine.options.mode == Mode::TwoWay {
            return;
        }
        let question = match engine.unsent() {
            Ok(list) => {
                let q = ToSend::new(&list, seen.is_some());
                (!list.is_empty() && seen != Some(q.seen)).then_some(q)
            }
            Err(e) => Some(ToSend::failed(e.to_string())),
        };
        if question.is_none() {
            engine.options.mode = Mode::TwoWay
        }
        self.set(|v| {
            v.two_way = question.is_none();
            // The time, so that a gosyncd that was started again does not use a
            // number twice.
            let now = UNIX_EPOCH.elapsed().map_or(0, |t| t.as_millis());
            v.asked = (v.asked + 1).max(now as usize);
            let asked = v.asked;
            v.to_send = question.map(|q| ToSend { asked, ..q })
        });
    }

    /// While the question is open, it always shows what there is now.
    fn ask_again(&self, engine: &mut Engine<Drive>) {
        let Some(old) = self.view.lock().unwrap().to_send.clone() else {
            return;
        };
        let new = match engine.unsent() {
            Ok(list) => ToSend::new(&list, old.changed),
            Err(e) => ToSend::failed(e.to_string()),
        };
        self.set(|v| {
            // Unless it was answered just now.
            if v.to_send.is_some() {
                let asked = old.asked;
                v.to_send = Some(ToSend { asked, ..new })
            }
        });
    }

    /// Lists the Drive, so that the user can choose what to sync.
    fn prepare(&self, engine: &mut Engine<Drive>) {
        self.set(|v| (v.phase, v.error) = (Phase::Setup, String::new()));
        let result = engine.folders();
        let about = engine.remote.about();
        let usage = count_up(engine);
        self.set(|v| {
            v.error.clear();
            if let Some(a) = about {
                v.about = a
            }
            match result {
                Ok(f) => (v.folders, v.usage) = (Arc::new(as_tree(f)), usage),
                Err(e) => self.failed(v, e),
            }
        });
    }

    /// Shows why a pass ended early.
    fn failed(&self, v: &mut View, e: SyncError) {
        v.phase = match e {
            _ if self.paused.load(Relaxed) => Phase::Paused,
            SyncError::Stopped | SyncError::Remote(RemoteError::Stopped) => {
                Phase::Idle
            }
            SyncError::Remote(RemoteError::Offline) => Phase::Offline,
            SyncError::Remote(RemoteError::Busy) => {
                v.error = "GoSync made as many requests as Google allows for \
                    now, and goes on in 5 minutes"
                    .into();
                Phase::Offline
            }
            SyncError::Remote(RemoteError::SignedOut) => Phase::SignedOut,
            e => {
                v.error = e.to_string();
                Phase::Stuck
            }
        };
    }

    /// One complete pass, with everything the window shows about it.
    fn pass(&self, engine: &mut Engine<Drive>) {
        self.set(|v| {
            (v.phase, v.running) = (Phase::Syncing, true);
            v.progress = None;
            v.looking.ask();
            engine.looking = v.looking.clone();
        });
        // After a start: a long pass must not leave the window empty until it
        // ends.
        if self.view.lock().unwrap().folders.is_empty() {
            if let Ok(f) = engine.folders() {
                let (about, usage) = (engine.remote.about(), count_up(engine));
                self.set(|v| {
                    if let Some(a) = about {
                        v.about = a
                    }
                    (v.folders, v.usage) = (Arc::new(as_tree(f)), usage);
                });
            }
        }
        let (view, wake) = (self.view.clone(), self.wake.clone());
        let (halt, waiting) = (self.halt.clone(), self.waiting.clone());
        // How many steps are under "Recent activity" already. The rest is added
        // after the pass.
        let logged = Arc::new(AtomicU64::new(0));
        let logged2 = logged.clone();
        engine.progress = Some(Box::new(move |p| {
            {
                let mut v = view.lock().unwrap();
                logged2.store(p.done as u64, Relaxed);
                for a in &p.finished {
                    // In the bar at once, not only after the next look at all
                    // files.
                    if let Action::Download { path, .. } = a {
                        let size = v
                            .progress
                            .as_ref()
                            .and_then(|s| {
                                s.rows.iter().find(|r| r.path == *path)
                            })
                            .map_or(0, |r| r.size);
                        v.usage.arrived(path, size);
                    }
                    v.log(a.clone())
                }
                let mut rows: Vec<Row> = p
                    .active
                    .iter()
                    .map(|a| Row::new(&a.action, a.size, a.moved.clone()))
                    .collect();
                if rows.is_empty() {
                    v.moved.store(0, Relaxed);
                    rows.push(Row::new(&p.next, p.size, v.moved.clone()));
                }
                v.progress = Some(Step { at: p, rows });
                #[cfg(unix)]
                v.files_changed();
            }
            wake();
            !halt.load(Relaxed) && waiting.load(Relaxed) == 0
        }));
        // The storage bar follows a long pass.
        let (view, wake) = (self.view.clone(), self.wake.clone());
        let marks = engine.options.shown.then(|| engine.folder().to_path_buf());
        engine.files = Some(Box::new(move |each| {
            let mut sum = crate::usage::Usage::default();
            each(&mut |name, bytes, here| sum.add(name, bytes, here));
            if let Some(top) = &marks {
                sum = sum.without_marks(top)
            }
            let mut v = view.lock().unwrap();
            // What was uploaded since then also fills the storage. Google is
            // asked after the pass.
            v.about.used =
                (v.about.used + sum.files()).saturating_sub(v.usage.files());
            v.usage = sum;
            drop(v);
            wake();
        }));
        let result = engine.sync();
        (engine.progress, engine.files) = (None, None);
        let folders = if result.is_ok() {
            engine.folders().ok().map(as_tree)
        } else {
            None
        };
        let about = if result.is_ok() {
            engine.remote.about()
        } else {
            None
        };
        let usage = count_up(engine);
        let kept = engine.kept_paths().ok();
        let (mut message, mut ok) = (None, false);
        self.set(|v| {
            (v.progress, v.running) = (None, false);
            v.error.clear();
            if let Some(a) = about {
                v.about = a
            }
            // Unless there is a newer choice.
            if let Some(k) = kept.filter(|_| v.keep == engine.options.keep) {
                v.kept_paths = k
            }
            if let Some(f) = folders {
                v.usage = usage;
                v.files = f.iter().map(|r| r.own_files).sum();
                v.folders = Arc::new(f);
            }
            match result {
                Ok(r) => {
                    for a in r.done.iter().skip(logged.load(Relaxed) as usize) {
                        v.log(a.clone())
                    }
                    let conflicts = r
                        .done
                        .iter()
                        .filter(|a| matches!(a, Action::KeepBoth { .. }))
                        .count();
                    if !r.held.is_empty() && v.held != r.held {
                        message = Some((
                            Note::Deletion,
                            format!(
                                "{} items are about to be deleted. Open GoSync \
                                    to decide.",
                                r.held.len()
                            ),
                        ));
                    } else if conflicts > 0 {
                        let files = if conflicts == 1 {
                            "1 file was".into()
                        } else {
                            format!("{conflicts} files were")
                        };
                        message = Some((
                            Note::Conflict,
                            format!(
                                "{files} changed on both sides. Both versions \
                                    were kept."
                            ),
                        ));
                    }
                    v.held = r.held.clone();
                    v.not_sent = r.not_sent;
                    v.fresh = r.fresh > 0;
                    self.writing.store(r.writing > 0, Relaxed);
                    v.issues = r.issues.clone();
                    v.issues.extend(r.failed.iter().map(|(a, why)| {
                        format!("{}: {why}", describe(a).map_or("", |d| d.2))
                    }));
                    v.synced_at = Some(Instant::now());
                    v.phase = if self.paused.load(Relaxed) {
                        Phase::Paused
                    } else {
                        Phase::Idle
                    };
                    ok = true;
                }
                Err(e) => self.failed(v, e),
            }
            #[cfg(unix)]
            v.files_changed();
            if let Some((note, text)) = message.filter(|_| v.notify) {
                let n = v.note.as_ref().map_or(0, |n| n.0);
                v.note = Some((n + 1, note, text))
            }
        });
        // An answer to a large deletion counts once. The next one is asked
        // about again.
        if ok {
            engine.options.deletes = Deletes::Ask;
            self.ask_again(engine);
        }
    }
}

/// See `Cmd::Delete`.
fn delete(
    engine: &mut Engine<Drive>,
    paths: &[String],
    really: bool,
    tell: &dyn Fn(Action),
) -> Result<(usize, u64), String> {
    if engine.options.mode == Mode::DownloadOnly {
        return Err("GoSync only downloads, and never changes Drive. To \
            delete something there, change to both ways first."
            .into());
    }
    let mut sum = (0, 0);
    for p in paths {
        if p.is_empty() {
            return Err("This is the whole folder.".into());
        }
        let all = engine.known(p).map_err(|e| e.to_string())?;
        if all.is_empty() {
            return Err(format!(
                "\"{p}\" is not on Drive, or was not synced yet."
            ));
        }
        for m in all.iter().filter_map(|k| k.mark.as_ref()) {
            sum = (sum.0 + 1, sum.1 + m.size)
        }
    }
    if really {
        for p in paths {
            // It may have been in the folder before it.
            if engine.known(p).is_ok_and(|k| k.is_empty()) {
                continue;
            }
            engine.delete(p).map_err(|e| format!("\"{p}\": {e}"))?;
            let (id, path) = (String::new(), p.clone());
            tell(Action::TrashRemote { id, path });
        }
    }
    Ok(sum)
}

/// Whether files on demand were on, if the settings do not say it.
fn was_on(folder: &std::path::Path) -> bool {
    #[cfg(unix)]
    return crate::demand::is_moved(folder);
    #[cfg(not(unix))]
    {
        let _ = folder;
        false
    }
}

/// Whether files on demand are possible on this computer. If not: what to do.
pub fn can_show() -> Result<(), String> {
    #[cfg(unix)]
    return show().ready();
    #[cfg(not(unix))]
    Err("Files on demand do not work on this system.".into())
}

/// How the folder is shown. Tests on a computer that may not do it pretend.
#[cfg(unix)]
fn show() -> Box<dyn crate::demand::Show> {
    #[cfg(any(test, feature = "pretend"))]
    if std::env::var_os("GOSYNC_FUSE").is_none() {
        return Box::new(crate::demand::pretend::Nothing);
    }
    Box::new(crate::demand::Fuse)
}

/// The two reasons for a notification.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize,
)]
pub enum Note {
    Deletion,
    Conflict,
    /// What came out of a click in a file manager.
    Files,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn until(w: &Worker, what: &str, ok: impl Fn(&View) -> bool) {
        let begin = Instant::now();
        while !ok(&w.view()) {
            assert!(begin.elapsed().as_secs() < 20, "waited too long: {what}");
            std::thread::sleep(Duration::from_millis(5))
        }
    }

    /// The record cannot be opened at the start, for example because the disk
    /// is full. As soon as it can be, everything goes on by itself, also what
    /// the user has asked for meanwhile.
    #[test]
    fn a_record_that_cannot_be_opened_is_tried_again() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::write(&home, "in the way").unwrap();
        let start = || {
            Worker::demo(crate::demo::quick(), home.clone(), Arc::new(|| {}))
        };
        let w = start();
        until(&w, "it says so", |v| v.phase == Phase::Stuck);
        assert!(!w.view().error.is_empty());
        let begin = Instant::now();
        drop(w); // it can be ended
        assert!(begin.elapsed().as_secs() < 5);

        let w = start();
        until(&w, "it says so", |v| v.phase == Phase::Stuck);
        w.send(Cmd::Mode(Mode::DownloadOnly));
        std::thread::sleep(Duration::from_millis(200));
        assert!(w.view().phase == Phase::Stuck);
        std::fs::remove_file(&home).unwrap();
        until(&w, "the sync", |v| {
            v.phase == Phase::Idle && v.synced_at.is_some() && !v.two_way
        });
        assert_eq!(w.view().error, "");
    }
    /// On, one file always here, and off again.
    #[test]
    fn files_on_demand_from_the_window() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_path_buf();
        let drive = crate::demo::quick();
        let start =
            || Worker::demo(drive.clone(), home.clone(), Arc::new(|| {}));
        let idle = |v: &View| v.phase == Phase::Idle && v.synced_at.is_some();
        let w = start();
        until(&w, "the first sync", idle);
        let folder = w.view().folder.clone();
        let hidden = crate::demand::hidden(&folder);
        w.send(Cmd::OnDemand(true));
        until(&w, "it is on", |v| v.on_demand && idle(v) && v.shown);
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
        let new = |name: &str| {
            drive.d().add("root", name, name);
            w.send(Cmd::Sync);
            until(&w, name, |_| hidden.join(name).symlink_metadata().is_ok());
            hidden.join(name).exists()
        };
        assert!(!new("one.txt") && !new("two.txt"));
        let id = {
            let d = drive.d();
            let mut all = d.items.values();
            all.find(|f| f.0.name == "one.txt").unwrap().0.id.clone()
        };
        w.send(Cmd::Keep(vec![id.clone()], true));
        until(&w, "it is here", |_| hidden.join("one.txt").exists());
        assert!(!hidden.join("two.txt").exists());
        let mut s = Settings::default();
        w.view().keep(&mut s);
        assert!(s.on_demand == Some(true) && s.always_here.contains(&id));
        // What file managers hear: only about what somebody has looked into,
        // and each thing once.
        let mut emblems = crate::emblems::Emblems::default();
        until(&w, "the end of it", |v| v.kept_paths.contains("one.txt"));
        until(&w, "a rest", idle);
        assert!(emblems.news(&w).is_empty());
        w.view().tree.get().unwrap().list(1).unwrap();
        let news = emblems.news(&w);
        assert_eq!(news[0]["dir"], serde_json::json!(folder));
        let files = &news[0]["files"];
        assert!(files["one.txt"] == "keep" && files["two.txt"] == "cloud");
        assert!(emblems.news(&w).is_empty());
        w.send(Cmd::Keep(vec![id.clone()], false));
        until(&w, "the end of that", |v| v.kept_paths.is_empty());
        let news = emblems.news(&w);
        assert_eq!(news[0]["files"], serde_json::json!({"one.txt": ""}));
        w.send(Cmd::Keep(vec![id.clone()], true));
        // Stopped, and still shown. What was asked for is not forgotten.
        w.pause(true);
        w.send(Cmd::OnDemand(false));
        until(&w, "it waits", |v| v.leaving);
        assert!(hidden.is_dir());
        w.pause(false);
        until(&w, "it is off", |v| !v.on_demand && !v.leaving && idle(v));
        assert!(!hidden.exists());
        let off = [serde_json::json!({"off": folder})];
        assert_eq!(emblems.news(&w), off);
        assert!(emblems.news(&w).is_empty());
        for name in ["one.txt", "two.txt"] {
            let at = folder.join(name);
            assert_eq!(std::fs::read_to_string(at).unwrap(), name)
        }
    }

    /// To free a file or to keep it says nothing against what is on its way: a
    /// large upload would start again.
    #[test]
    fn files_on_demand_break_nothing_off() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_path_buf();
        let drive = crate::demo::quick();
        for name in ["one.txt", "two.txt"] {
            drive.d().add("root", name, name);
        }
        let w = Worker::demo(drive.clone(), home, Arc::new(|| {}));
        let idle = |v: &View| v.phase == Phase::Idle && v.synced_at.is_some();
        until(&w, "the first sync", idle);
        w.send(Cmd::OnDemand(true));
        until(&w, "it is on", |v| v.on_demand && idle(v) && v.shown);
        let folder = w.view().folder.clone();
        let hidden = crate::demand::hidden(&folder);
        let run = |how: &str, name: &str| {
            let paths = serde_json::json!({ "paths": [folder.join(name)] });
            crate::files::run(&w, how, &paths, &|_| Ok(())).unwrap()
        };
        // What the storage bar shows as "only on Drive".
        let away = || {
            let u = w.view().usage;
            u.files() - u.here.iter().sum::<u64>()
        };
        assert_eq!(away(), 0);
        // The newest line under "Recent activity".
        let last = || {
            let v = w.view();
            let (_, what, path) = describe(&v.events[0].what).unwrap();
            format!("{what}: {path}")
        };
        let freed = "Freed up space, only on Drive now: one.txt";
        run("free", "one.txt");
        assert_eq!((away(), &*last()), (7, freed));
        w.send(Cmd::Every(5));
        let before = w.view().synced_at;
        until(&w, "another pass", |v| idle(v) && v.synced_at != before);
        assert_eq!(away(), 7);
        run("fetch", "one.txt");
        assert_eq!((away(), &*last()), (0, "Downloaded: one.txt"));
        assert!(w.view().arriving.is_empty());
        let on_its_way = |v: &View| {
            let rows = v.progress.iter().flat_map(|s| &s.rows);
            rows.into_iter().any(|r| r.path == "large.bin")
        };
        drive.d().delay = Duration::from_millis(1500);
        std::fs::write(hidden.join("large.bin"), "large").unwrap();
        w.send(Cmd::Sync);
        until(&w, "the upload", on_its_way);
        // It is seen in the window all the time.
        let (gaps, over) = (AtomicU64::new(0), AtomicBool::new(false));
        std::thread::scope(|t| {
            t.spawn(|| {
                while !over.load(Relaxed) {
                    let seen = on_its_way(&w.view());
                    if drive.d().tree().contains_key("large.bin") {
                        return;
                    }
                    gaps.fetch_add(!seen as u64, Relaxed);
                    std::thread::sleep(Duration::from_millis(5))
                }
            });
            run("keep", "two.txt");
            assert!(w.view().kept_paths.contains("two.txt"));
            run("free", "one.txt");
            assert!(!hidden.join("one.txt").exists());
            assert_eq!(last(), freed);
            // Opened in the meantime, as by any program.
            let tree = w.view().tree.get().unwrap();
            let one = std::path::Path::new("one.txt");
            let row = std::cell::Cell::new(false);
            let look = |_, _| {
                let v = w.view();
                row.set(row.get() || v.arriving.iter().any(|r| r.size == 7));
                true
            };
            tree.fetch(one, &look).unwrap();
            assert!(row.get(), "nobody sees that it is on its way");
            assert_eq!(last(), "Downloaded: one.txt");
            assert!(on_its_way(&w.view()), "the upload still goes on");
            until(&w, "it is there", |_| {
                drive.d().tree().contains_key("large.bin")
            });
            over.store(true, Relaxed)
        });
        assert_eq!((drive.d().broken, gaps.into_inner()), (0, 0));
        drive.d().delay = Duration::ZERO;
        until(&w, "a rest", idle);
        assert!(w.view().kept_paths.contains("two.txt"));
        // What is stopped is broken off. Otherwise this would prove nothing.
        drive.d().delay = Duration::from_millis(1500);
        std::fs::write(hidden.join("large.bin"), "larger").unwrap();
        w.send(Cmd::Sync);
        until(&w, "the upload", on_its_way);
        w.pause(true);
        until(&w, "it was broken off", |_| drive.d().broken > 0);
    }

    /// #126: the headline jumped, each file started a pass, and what was asked
    /// for was only noted at the end.
    #[test]
    fn a_folder_that_is_kept_comes_steadily() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_path_buf();
        let drive = crate::demo::quick();
        let w = Worker::demo(drive.clone(), home, Arc::new(|| {}));
        let idle = |v: &View| v.phase == Phase::Idle && v.synced_at.is_some();
        until(&w, "the first sync", idle);
        w.send(Cmd::OnDemand(true));
        until(&w, "it is on", |v| v.on_demand && idle(v) && v.shown);
        let names: Vec<_> = (0..8).map(|n| format!("{n}.txt")).collect();
        let ids: Vec<String> = ["Trip", "Later"]
            .iter()
            .map(|dir| {
                let id = drive.d().mkdir("root", dir);
                for name in &names {
                    drive.d().add(&id, name, name);
                }
                id
            })
            .collect();
        w.send(Cmd::Sync);
        let folder = w.view().folder.clone();
        let hidden = crate::demand::hidden(&folder);
        let here = |dir: &str| {
            let there = |n: &&String| hidden.join(dir).join(n).exists();
            names.iter().filter(there).count()
        };
        until(&w, "the marks", |_| {
            hidden.join("Later/7.txt").symlink_metadata().is_ok()
                && hidden.join("Trip/7.txt").symlink_metadata().is_ok()
        });
        // Longer than it takes to notice a change.
        let rest = || {
            std::thread::sleep(CALM * 4);
            until(&w, "a rest", idle)
        };
        rest();
        w.send(Cmd::Pace {
            lanes: 1,
            down: 0,
            up: 0,
        });
        drive.d().delay = Duration::from_millis(300);
        let before = w.view().synced_at;
        let keep = |dir: &str| {
            let paths = serde_json::json!({ "paths": [folder.join(dir)] });
            crate::files::run(&w, "keep", &paths, &|_| Ok(()))
        };
        let noted = |id: &String| {
            let mut s = Settings::default();
            w.view().keep(&mut s);
            s.always_here.contains(id)
        };
        std::thread::scope(|t| {
            let job = t.spawn(|| keep("Trip"));
            until(&w, "the first file", |_| here("Trip") > 0);
            assert!(noted(&ids[0]), "a restart would forget it");
            while here("Trip") < names.len() {
                let (head, _) = crate::words::headline(&w.view());
                // Read before that, so the last one may be here by now.
                if here("Trip") < names.len() {
                    assert!(head.starts_with("Downloading "), "{head}");
                    assert!(w.view().shown_phase() == Phase::Syncing);
                    assert!(w.view().synced_at == before, "a pass for nothing")
                }
                std::thread::sleep(Duration::from_millis(5))
            }
            job.join().unwrap().unwrap();
        });
        assert!(w.view().fetching.is_empty() && w.view().coming.is_empty());
        until(&w, "one pass at the end", |v| v.synced_at != before);
        rest();
        // What somebody writes meanwhile does not wait for the end, and what
        // is stopped goes on later.
        std::thread::scope(|t| {
            let job = t.spawn(|| keep("Later"));
            until(&w, "the first file", |_| here("Later") > 0);
            std::fs::write(hidden.join("mine.txt"), "mine").unwrap();
            until(&w, "the upload", |_| {
                drive.d().tree().contains_key("mine.txt")
            });
            assert!(here("Later") < names.len(), "it has waited");
            w.pause(true);
            let end = job.join().unwrap().unwrap_err();
            assert!(end.contains("start it again"), "{end}");
        });
        assert!(here("Later") < names.len() && noted(&ids[1]));
        drive.d().delay = Duration::ZERO;
        w.pause(false);
        until(&w, "the rest", |_| here("Later") == names.len());
    }

    /// The files cannot be shown, so nothing may be synced: what is missing in
    /// the folder would look deleted.
    #[test]
    fn what_is_not_shown_is_not_synced() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_path_buf();
        let drive = crate::demo::quick();
        let start =
            || Worker::demo(drive.clone(), home.clone(), Arc::new(|| {}));
        let w = start();
        until(&w, "the first sync", |v| v.synced_at.is_some());
        let folder = w.view().folder.clone();
        let hidden = crate::demand::hidden(&folder);
        drop(w);
        // As after a crash, and somebody has put a file there.
        std::fs::rename(&folder, &hidden).unwrap();
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("mine.txt"), "mine").unwrap();
        drive.d().add("root", "new.txt", "new");
        let before = drive.d().tree();
        let w = start();
        until(&w, "it says so", |v| v.phase == Phase::Stuck);
        std::thread::sleep(Duration::from_millis(500));
        assert!(w.view().error.contains("do not belong"));
        assert!(!hidden.join("new.txt").exists());
        assert_eq!(drive.d().tree(), before);
        std::fs::remove_file(folder.join("mine.txt")).unwrap();
        until(&w, "it goes on", |v| v.phase == Phase::Idle && !v.leaving);
        assert!(folder.join("new.txt").exists() && !hidden.exists());
        assert_eq!(drive.d().tree(), before);
    }

    /// Something stops a sync, for example a full disk. When that is over, it
    /// goes on soon, and not only when the next sync is due.
    #[test]
    fn a_sync_that_was_stopped_goes_on_soon() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_path_buf();
        let w = Worker::demo(crate::demo::quick(), home, Arc::new(|| {}));
        until(&w, "the first sync", |v| {
            v.phase == Phase::Idle && v.synced_at.is_some()
        });
        assert!(w.view().every_min >= 5);
        let (at, away) = (w.view().folder.clone(), dir.path().join("away"));
        std::fs::rename(&at, &away).unwrap();
        w.send(Cmd::Sync);
        until(&w, "it says so", |v| v.phase == Phase::Stuck);
        std::fs::rename(&away, &at).unwrap();
        until(&w, "it goes on", |v| v.phase == Phase::Idle);
    }
}
