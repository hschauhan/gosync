//! Runs the sync engine on its own thread and tells the window about it.

use crate::demo::{self, DemoOp};
use crate::drives::Drive;
use crate::icons::Icon;
use crate::settings::{Env, Settings, SignedIn};
use gosync_core::pretend::Fake;
use gosync_core::{
    Action, Deletes, Engine, Mode, Options, RemoteError, SyncError,
};
use gosync_google::{About, Google};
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
    /// First run: folders chosen, go.
    Start {
        excluded: HashSet<String>,
        folder: PathBuf,
    },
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

/// A folder on Drive, with everything below it counted.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FolderRow {
    pub id: String,
    pub path: String,
    pub own_bytes: u64,
    /// Files on Drive that are in the chosen folders and the others.
    pub files: usize,
    pub bytes: u64,
    pub has_folders: bool,
}

fn add_up(list: Vec<gosync_core::FolderInfo>) -> Vec<FolderRow> {
    let mut rows: Vec<FolderRow> = list
        .into_iter()
        .map(|f| FolderRow {
            id: f.id,
            path: f.path,
            own_bytes: f.bytes,
            files: f.files,
            bytes: f.bytes,
            has_folders: false,
        })
        .collect();
    let index: std::collections::HashMap<String, usize> = rows
        .iter()
        .enumerate()
        .skip(1)
        .map(|(i, r)| (r.path.clone(), i))
        .collect();
    // Longest paths first, so that each folder is complete before its parent
    // takes it in.
    let mut order: Vec<usize> = (1..rows.len()).collect();
    order
        .sort_by_key(|i| std::cmp::Reverse(rows[*i].path.matches('/').count()));
    for i in order {
        if let Some(&up) = rows[i]
            .path
            .rsplit_once('/')
            .and_then(|(p, _)| index.get(p))
        {
            let (files, bytes) = (rows[i].files, rows[i].bytes);
            rows[up].files += files;
            rows[up].bytes += bytes;
            rows[up].has_folders = true;
        }
    }
    // Sorted as a tree: a folder comes right before what is in it.
    rows.sort_by(|a, b| {
        a.path
            .split('/')
            .map(str::to_lowercase)
            .cmp(b.path.split('/').map(str::to_lowercase))
            .then(a.path.cmp(&b.path))
    });
    rows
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
    /// The first row stands for files that are in no folder.
    pub folders: Arc<Vec<FolderRow>>,
    pub excluded: HashSet<String>,
    pub two_way: bool,
    pub notify: bool,
    pub every_min: u64,
    pub folder: PathBuf,
    pub ready: bool,
    pub files: usize,
    pub about: About,
    /// A pretend Drive, not a real one.
    pub demo: bool,
    pub offline_demo: bool,
}

/// Tells the window to draw itself again.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// The thread that syncs. Dropping it ends the thread.
pub struct Worker {
    pub view: Arc<Mutex<View>>,
    paused: Arc<AtomicBool>,
    /// Breaks off whatever is being transferred.
    halt: Arc<AtomicBool>,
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
    /// Syncs with the pretend Drive.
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

    /// Syncs with the user's Google Drive.
    pub fn google(
        env: &Env,
        who: &SignedIn,
        s: &Settings,
        wake: Wake,
    ) -> Worker {
        let g = Google::new(who.account.clone(), env.google.clone());
        let halt = g.stop.clone();
        let view = View {
            two_way: s.two_way,
            ready: s.ready,
            folder: s.folder.clone(),
            notify: s.notify,
            every_min: s.every_min,
            excluded: s.excluded.clone(),
            about: About {
                name: who.name.clone(),
                email: who.email.clone(),
                ..Default::default()
            },
            ..Default::default()
        };
        Worker::start(
            Drive::Google(Box::new(g)),
            env.record(&who.email),
            view,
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
        play: Option<Fake>,
        halt: Arc<AtomicBool>,
        wake: Wake,
    ) -> Worker {
        let view = Arc::new(Mutex::new(view));
        let (send, recv) = channel();
        let mut w = Worker {
            view: view.clone(),
            paused: Default::default(),
            halt,
            send,
            thread: None,
        };
        let (paused, halt) = (w.paused.clone(), w.halt.clone());
        w.thread = Some(std::thread::spawn(move || {
            Loop {
                record,
                view,
                play,
                paused,
                halt,
                wake,
            }
            .run(drive, recv)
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
        self.halt.store(on, Relaxed);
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
        self.halt.store(true, Relaxed);
        self.send(Cmd::Quit);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// What the thread works with.
struct Loop {
    record: PathBuf,
    view: Arc<Mutex<View>>,
    play: Option<Fake>,
    paused: Arc<AtomicBool>,
    halt: Arc<AtomicBool>,
    wake: Wake,
}

impl Loop {
    /// Changes what the window shows, and has it drawn again.
    fn set(&self, f: impl FnOnce(&mut View)) {
        f(&mut self.view.lock().unwrap_or_else(|e| e.into_inner()));
        (self.wake)();
    }

    /// Opens the record with the settings from the view.
    fn open(&self, drive: Drive) -> Result<Engine<Drive>, SyncError> {
        let v = self.view.lock().unwrap();
        let options = Options {
            mode: if v.two_way {
                Mode::TwoWay
            } else {
                Mode::DownloadOnly
            },
            excluded: v.excluded.clone(),
            ..Default::default()
        };
        if self.play.is_some() {
            std::fs::create_dir_all(&v.folder)?
        }
        if let Some(d) = self.record.parent() {
            std::fs::create_dir_all(d)?
        }
        Engine::new(drive, &self.record, &v.folder, options)
    }

    /// The life of the thread: a pass when one is due, and commands in between.
    fn run(self, drive: Drive, recv: Receiver<Cmd>) {
        let mut engine = match self.open(drive) {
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
                    let ready = self.view.lock().unwrap().ready;
                    if ready {
                        self.pass(&mut engine)
                    } else {
                        self.prepare(&mut engine)
                    }
                }
                let v = self.view.lock().unwrap();
                // Seconds until the next pass. Offline: soon. A limit at
                // Google: later.
                let wait = if v.phase == Phase::Offline {
                    30
                } else {
                    v.every_min.max(1) * 60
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
                    Cmd::Start { excluded, folder } => {
                        // Made only here: a folder that vanishes later must not
                        // come back empty.
                        if let Err(e) = std::fs::create_dir_all(&folder) {
                            let why = format!("{}: {e}", folder.display());
                            self.set(|v| v.error = why);
                            continue;
                        }
                        engine.options.excluded = excluded.clone();
                        engine.set_folder(&folder);
                        self.set(|v| {
                            (v.excluded, v.folder, v.ready, v.phase) =
                                (excluded, folder, true, Phase::Idle)
                        });
                    }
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
                }
            }
        }
    }

    /// Lists the Drive, so that the user can choose what to sync.
    fn prepare(&self, engine: &mut Engine<Drive>) {
        self.set(|v| (v.phase, v.error) = (Phase::Setup, String::new()));
        let result = engine.folders();
        let about = engine.remote.about();
        self.set(|v| {
            if let Some(a) = about {
                v.about = a
            }
            match result {
                Ok(f) => v.folders = Arc::new(add_up(f)),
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
            v.phase = Phase::Syncing;
            v.progress = None;
        });
        let (view, wake) = (self.view.clone(), self.wake.clone());
        let halt = self.halt.clone();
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
            !halt.load(Relaxed)
        }));
        let result = engine.sync();
        engine.progress = None;
        let folders = if result.is_ok() {
            engine.folders().ok().map(add_up)
        } else {
            None
        };
        let about = if result.is_ok() {
            engine.remote.about()
        } else {
            None
        };
        let (mut message, mut ok) = (None, false);
        self.set(|v| {
            v.progress = None;
            v.error.clear();
            if let Some(a) = about {
                v.about = a
            }
            if let Some(f) = folders {
                v.files = f
                    .iter()
                    .filter(|r| !r.path.contains('/'))
                    .map(|r| r.files)
                    .sum();
                v.folders = Arc::new(f);
            }
            match result {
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
                    v.phase = if self.paused.load(Relaxed) {
                        Phase::Paused
                    } else {
                        Phase::Idle
                    };
                    ok = true;
                }
                Err(e) => self.failed(v, e),
            }
            if !v.notify {
                message = None
            }
        });
        // An answer to a large deletion counts once. The next one is asked
        // about again.
        if ok {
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
