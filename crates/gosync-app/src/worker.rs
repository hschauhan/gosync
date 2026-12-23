//! Runs the sync engine on its own thread and tells the window about it.

use crate::demo::{self, DemoOp};
use crate::icons::Icon;
use gosync_core::pretend::Fake;
use gosync_core::{
    Action, Deletes, Engine, Kind, Mode, Options, RemoteError, SyncError,
};
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// What the window can ask for.
pub enum Cmd {
    /// Look for changes now.
    Sync,
    /// What to do with a large deletion that was held back.
    Deletes(Deletes),
    Exclude(HashSet<String>),
    /// Download only, or both ways.
    Mode(Mode),
    /// A button of the demo.
    Demo(DemoOp),
    Quit,
}

/// What the worker is doing, in one word.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    /// Waiting for the next pass.
    #[default]
    Idle,
    Syncing,
    Paused,
    /// No connection, or Google wants a break. It goes on by itself.
    Offline,
    /// The pass could not run at all; see `View::error`.
    Stuck,
}

/// A line under "Recent activity".
pub struct Event {
    pub what: Action,
    pub at: Instant,
}

/// Everything the window shows.
#[derive(Default)]
pub struct View {
    pub phase: Phase,
    /// Steps done, steps in all, and what is happening now.
    pub progress: Option<(usize, usize, String)>,
    /// Why it is stuck, or what it is waiting for.
    pub error: String,
    /// The newest first.
    pub events: VecDeque<Event>,
    /// What could not be synced, and why.
    pub issues: Vec<String>,
    /// Deletions that wait for the user.
    pub held: Vec<Action>,
    /// Changes that stay here because of "Download only".
    pub not_sent: usize,
    pub synced_at: Option<Instant>,
    pub folders: Vec<(String, String)>,
    pub excluded: HashSet<String>,
    pub two_way: bool,
    pub notify: bool,
    pub every_min: u64,
    pub folder: PathBuf,
    /// Files on Drive that are in the chosen folders and the others.
    pub files: usize,
    pub used: u64,
    pub offline_demo: bool,
}

/// Tells the window to draw itself again.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// The thread that syncs. Dropping it ends the thread.
pub struct Worker {
    pub view: Arc<Mutex<View>>,
    paused: Arc<AtomicBool>,
    quitting: Arc<AtomicBool>,
    send: Sender<Cmd>,
    thread: Option<JoinHandle<()>>,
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
        Download { path, .. } => (Icon::Down, "Downloaded", path),
        UploadNew { path } => (Icon::Up, "Uploaded", path),
        UploadEdit { path, .. } => (Icon::Up, "Updated on Drive", path),
        TrashLocal { path, .. } => {
            (Icon::Trash, "Moved to GoSync's trash", path)
        }
        TrashRemote { path, .. } => {
            (Icon::Trash, "Moved to Drive's trash", path)
        }
        KeepBoth { path } => {
            (Icon::Warn, "Changed on both sides, kept both", path)
        }
    })
}

impl Worker {
    pub fn start(drive: Fake, home: PathBuf, wake: Wake) -> Worker {
        let folder = home.join("Google Drive");
        let view = Arc::new(Mutex::new(View {
            two_way: true,
            notify: true,
            every_min: 5,
            folder,
            ..Default::default()
        }));
        let (send, recv) = channel();
        let mut w = Worker {
            view: view.clone(),
            paused: Default::default(),
            quitting: Default::default(),
            send,
            thread: None,
        };
        let (paused, quitting) = (w.paused.clone(), w.quitting.clone());
        w.thread = Some(std::thread::spawn(move || {
            Loop {
                drive,
                home,
                view,
                paused,
                quitting,
                wake,
            }
            .run(recv)
        }));
        w
    }

    /// What there is to show. Hold it only for a moment: the worker waits.
    pub fn view(&self) -> MutexGuard<'_, View> {
        self.view.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Passes on a command. A running pass stops for it, except for "sync now",
    /// which it is doing already.
    pub fn send(&self, c: Cmd) {
        let _ = self.send.send(c);
    }

    /// Whether the user has paused syncing.
    pub fn paused(&self) -> bool {
        self.paused.load(Relaxed)
    }

    /// Pauses, also in the middle of a transfer, or goes on.
    pub fn pause(&self, on: bool) {
        self.paused.store(on, Relaxed);
        self.view().phase = if on { Phase::Paused } else { Phase::Idle };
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
        self.quitting.store(true, Relaxed);
        self.send(Cmd::Quit);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// What the thread works with.
struct Loop {
    drive: Fake,
    home: PathBuf,
    view: Arc<Mutex<View>>,
    paused: Arc<AtomicBool>,
    quitting: Arc<AtomicBool>,
    wake: Wake,
}

impl Loop {
    /// Changes what the window shows, and has it drawn again.
    fn set(&self, f: impl FnOnce(&mut View)) {
        f(&mut self.view.lock().unwrap_or_else(|e| e.into_inner()));
        (self.wake)();
    }

    fn run(self, recv: Receiver<Cmd>) {
        let folder = self.view.lock().unwrap().folder.clone();
        let options = Options {
            mode: Mode::TwoWay,
            ..Default::default()
        };
        let made = std::fs::create_dir_all(&folder)
            .map_err(SyncError::from)
            .and_then(|()| {
                Engine::new(
                    self.drive.clone(),
                    &self.home.join("record.db"),
                    &folder,
                    options,
                )
            });
        let mut engine = match made {
            Ok(e) => e,
            Err(e) => {
                return self.set(|v| {
                    (v.phase, v.error) = (Phase::Stuck, e.to_string())
                })
            }
        };
        let mut due = Instant::now();
        loop {
            if Instant::now() >= due {
                if !self.paused.load(Relaxed) {
                    self.pass(&mut engine);
                }
                let v = self.view.lock().unwrap();
                // Seconds until the next pass. Offline: soon. A limit at
                // Google: later.
                let wait = if v.phase == Phase::Offline {
                    30
                } else {
                    v.every_min * 60
                };
                due = Instant::now() + Duration::from_secs(wait);
            }
            let first = match recv
                .recv_timeout(due.saturating_duration_since(Instant::now()))
            {
                Ok(c) => c,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            for c in std::iter::once(first).chain(recv.try_iter()) {
                due = Instant::now();
                match c {
                    Cmd::Sync => {}
                    Cmd::Deletes(d) => engine.options.deletes = d,
                    Cmd::Mode(m) => {
                        engine.options.mode = m;
                        self.set(|v| v.two_way = m == Mode::TwoWay);
                    }
                    Cmd::Exclude(ids) => {
                        engine.options.excluded = ids.clone();
                        self.set(|v| v.excluded = ids);
                    }
                    Cmd::Demo(op) => {
                        demo::play(op, &self.drive, &folder);
                        self.set(|v| {
                            v.offline_demo = self.drive.d().fail_in.is_some()
                        });
                    }
                    Cmd::Quit => return,
                }
            }
        }
    }

    fn pass(&self, engine: &mut Engine<Fake>) {
        self.set(|v| {
            v.phase = Phase::Syncing;
            v.progress = None;
        });
        let (view, wake) = (self.view.clone(), self.wake.clone());
        let (paused, quitting) = (self.paused.clone(), self.quitting.clone());
        let mut before: Option<(usize, Action)> = None;
        let log = |v: &mut View, a: Action| {
            if describe(&a).is_some() {
                v.events.push_front(Event {
                    what: a,
                    at: Instant::now(),
                });
                v.events.truncate(200);
            }
        };
        let last = Arc::new(Mutex::new(None));
        let last2 = last.clone();
        engine.progress = Some(Box::new(move |p| {
            {
                let mut v = view.lock().unwrap();
                match before.take() {
                    Some((n, a)) if p.done > n => log(&mut v, a),
                    _ => {}
                }
                let now = describe(&p.next)
                    .map_or(String::new(), |(_, _, path)| path.to_string());
                v.progress = Some((p.done, p.total, now));
            }
            before = Some((p.done, p.next.clone()));
            *last2.lock().unwrap() = before.clone();
            wake();
            !paused.load(Relaxed) && !quitting.load(Relaxed)
        }));
        let result = engine.sync();
        engine.progress = None;
        let folders = if result.is_ok() {
            engine.folders().ok()
        } else {
            None
        };
        let live = self.drive.d().live();
        let (files, used) = (
            live.iter().filter(|f| f.kind == Kind::File).count(),
            live.iter().map(|f| f.size).sum(),
        );
        let mut message = None;
        self.set(|v| {
            v.progress = None;
            v.error.clear();
            (v.files, v.used) = (files, used);
            if let Some(f) = folders {
                v.folders = f
            }
            v.phase = match &result {
                Ok(r) => {
                    if let Some((n, a)) = last.lock().unwrap().take() {
                        if r.done.len() > n {
                            log(v, a)
                        }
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
                    v.issues = r.issues.clone();
                    v.issues.extend(r.failed.iter().map(|(a, why)| {
                        format!("{}: {why}", describe(a).map_or("", |d| d.2))
                    }));
                    v.synced_at = Some(Instant::now());
                    Phase::Idle
                }
                Err(SyncError::Stopped) if self.paused.load(Relaxed) => {
                    Phase::Paused
                }
                Err(SyncError::Stopped) => Phase::Idle,
                Err(SyncError::Remote(RemoteError::Offline)) => Phase::Offline,
                Err(e) => {
                    v.error = e.to_string();
                    Phase::Stuck
                }
            };
            if self.paused.load(Relaxed) {
                v.phase = Phase::Paused
            }
            if !v.notify {
                message = None
            }
        });
        if result.is_ok() {
            engine.options.deletes = Deletes::Ask;
        }
        if let Some((note, text)) = message.filter(|_| !cfg!(test)) {
            tell(note, &text);
        }
    }
}

/// The two reasons for a notification.
#[derive(Clone, Copy)]
enum Note {
    Deletion,
    Conflict,
}

/// Shows a notification on the desktop.
fn tell(note: Note, text: &str) {
    let mut n = notify_rust::Notification::new();
    let title = match note {
        Note::Deletion => "Delete all of these?",
        Note::Conflict => "Two versions kept",
    };
    n.summary(title).appname("GoSync").body(text);
    // Windows and macOS show the icon of the installed app by themselves.
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        use eframe::egui::Color32;
        let colour = match note {
            Note::Deletion => Color32::from_rgb(0xDC, 0x26, 0x26),
            Note::Conflict => Color32::from_rgb(0xD9, 0x77, 0x06),
        };
        let px = crate::art::Cloud::load().alert(96, colour);
        if let Ok(i) = notify_rust::Image::from_rgba(96, 96, px) {
            n.image_data(i);
        }
    }
    let _ = n.show();
}
