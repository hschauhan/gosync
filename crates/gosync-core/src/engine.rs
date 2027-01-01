// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Carrying out the plan. Every step checks that nothing changed since the
//! plan was made, and can be interrupted at any point without losing a file.

use crate::local::{
    self, full, join, name, parent, Local, LocalEntry, Mark, OWN_DIR,
};
use crate::plan::{plan, Action, NameRules, Picks, RemoteView, Rules};
use crate::remote::{Remote, RemoteError, RemoteFile, Transfer};
use crate::store::{self, Base, BaseEntry, Store};
use crate::sum::{self, SumKind, Sums};
use crate::turn::Turn;
use crate::unsent::{Paper, Unsent};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, UNIX_EPOCH};
use std::{fmt, io};

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize,
)]
pub enum Mode {
    /// Drive to computer only. Nothing on Drive is ever changed.
    DownloadOnly,
    TwoWay,
}

#[derive(Clone, Debug)]
pub struct Options {
    pub mode: Mode,
    pub names: NameRules,
    /// Deleting more than this many items, and more than a fifth of
    /// everything, is a large deletion.
    pub delete_limit: usize,
    pub deletes: Deletes,
    pub rules: Rules,
    /// How many files may be downloaded at the same time. With more than one,
    /// half as many again may be uploaded beside them.
    pub lanes: Lanes,
    /// How often to look for changes in the folder, and on Drive, while files
    /// are on their way.
    pub look_every: Duration,
    pub ask_every: Duration,
    /// A file edited this recently is left alone: whoever writes it may not be
    /// done. The same goes for deletions, or a large one would slip through as
    /// several small ones.
    pub calm: Duration,
    /// The folders to sync. Copies of others that are already here stay.
    pub picks: Picks,
    /// Downloads stop when the disk would have less than this many bytes left.
    pub keep_free: u64,
    /// Files that are not here yet get a mark only, see `local::Mark`. If this
    /// is off, all marks are replaced by the files.
    pub on_demand: bool,
    /// Files and folders that are always here nevertheless, by ID.
    pub keep: HashSet<String>,
    /// Another program shows the folder. Also true while marks are still being
    /// replaced after `on_demand` was switched off.
    pub shown: bool,
}

/// A file or folder that is the same on both sides, says the record.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Known {
    /// Empty for the whole folder.
    pub path: String,
    pub id: String,
    /// See `Options::keep`.
    pub kept: bool,
    /// What stands for a file. None for a folder.
    pub mark: Option<Mark>,
}

/// The number of transfers at the same time. All copies share it, so it can be
/// changed while a pass runs: files that are on their way are finished first.
#[derive(Clone, Debug)]
pub struct Lanes(Arc<AtomicUsize>);

impl Lanes {
    /// At least one.
    pub fn get(&self) -> usize {
        self.0.load(Relaxed).max(1)
    }

    /// Changes it everywhere.
    pub fn set(&self, n: usize) {
        self.0.store(n, Relaxed)
    }
}

impl From<usize> for Lanes {
    fn from(n: usize) -> Lanes {
        Lanes(Arc::new(AtomicUsize::new(n)))
    }
}

/// What to do with deletions.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize,
)]
pub enum Deletes {
    /// Hold back large deletions and report them.
    Ask,
    Allow,
    /// Bring back whatever is missing on one side.
    Restore,
}

/// A Drive folder and what lies directly in it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FolderInfo {
    pub id: String,
    pub path: String,
    pub files: usize,
    pub bytes: u64,
}

/// How far the first full sync of the chosen folders is, over all passes and
/// restarts.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize,
)]
pub struct Whole {
    pub files_done: usize,
    pub files: usize,
    pub bytes_done: u64,
    pub bytes: u64,
}

/// A transfer that is running.
#[derive(Clone, Debug)]
pub struct Active {
    pub action: Action,
    pub size: u64,
    pub moved: Arc<AtomicU64>,
}

/// Passed to `Engine::progress` before every step, and about once a second
/// while files are on their way.
#[derive(Clone, Debug)]
pub struct Progress {
    pub done: usize,
    /// Can grow: new work may turn up on the way.
    pub total: usize,
    pub next: Action,
    /// Size of the file that is transferred next; 0 if it is not a transfer.
    pub size: u64,
    /// The same count as `done` and `total`, in bytes to transfer.
    pub bytes_done: u64,
    pub bytes_total: u64,
    /// None once everything chosen has been synced; passes are then small.
    pub whole: Option<Whole>,
    /// What was done since the last call.
    pub finished: Vec<Action>,
    /// The files on their way, `next` among them. Empty during other steps.
    pub active: Vec<Active>,
}

impl Options {
    /// What the planner wants to know about marks.
    fn keeps(&self) -> Option<&HashSet<String>> {
        self.on_demand.then_some(&self.keep)
    }
}

impl Default for Options {
    fn default() -> Self {
        Options {
            mode: Mode::DownloadOnly,
            names: NameRules::default(),
            delete_limit: 10,
            deletes: Deletes::Ask,
            rules: Rules::default(),
            lanes: 1.into(),
            look_every: Duration::from_secs(3),
            ask_every: Duration::from_secs(60),
            calm: Duration::ZERO,
            picks: Picks::default(),
            keep_free: 500_000_000,
            on_demand: false,
            keep: HashSet::new(),
            shown: false,
        }
    }
}

/// Why a pass ended early. Trouble with a single file is not in here: that goes
/// to `Report::failed`, and the pass goes on.
#[derive(Debug)]
pub enum SyncError {
    /// The record could not be read or written.
    Record(rusqlite::Error),
    /// Something about the local disk.
    Io(io::Error),
    /// Something about Drive or the connection.
    Remote(RemoteError),
    /// The synced folder is not the one we know, for example an unmounted disk.
    FolderMissing(PathBuf),
    /// Signed in to another account than the one this record is for.
    OtherAccount,
    /// `Engine::progress` asked to stop.
    Stopped,
    /// Only in tests: stands for a crash.
    Interrupted,
}

impl fmt::Display for SyncError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SyncError::Record(e) => write!(f, "sync record: {e}"),
            SyncError::Io(e) => write!(f, "{e}"),
            SyncError::Remote(e) => write!(f, "{e}"),
            SyncError::FolderMissing(p) => write!(
                f,
                "{} is missing, or is not the folder that was synced before",
                p.display()
            ),
            SyncError::OtherAccount => {
                write!(f, "this folder belongs to a different Drive account")
            }
            SyncError::Stopped => write!(f, "stopped"),
            SyncError::Interrupted => write!(f, "interrupted"),
        }
    }
}

impl std::error::Error for SyncError {}

/// Removes the marks in a folder that is in GoSync's trash. They are worth
/// nothing there.
fn drop_marks(dir: &Path) -> io::Result<()> {
    for e in fs::read_dir(dir)? {
        let (at, kind) = {
            let e = e?;
            (e.path(), e.file_type()?)
        };
        if kind.is_dir() {
            drop_marks(&at)?
        } else if kind.is_symlink() && Mark::read(&at).is_some() {
            fs::remove_file(at)?
        }
    }
    Ok(())
}

impl From<rusqlite::Error> for SyncError {
    fn from(e: rusqlite::Error) -> Self {
        SyncError::Record(e)
    }
}

impl From<io::Error> for SyncError {
    fn from(e: io::Error) -> Self {
        SyncError::Io(e)
    }
}

impl From<RemoteError> for SyncError {
    fn from(e: RemoteError) -> Self {
        SyncError::Remote(e)
    }
}

pub type Result<T> = std::result::Result<T, SyncError>;

/// What a pass did, and what it left undone.
#[derive(Debug, Default)]
pub struct Report {
    pub done: Vec<Action>,
    /// Steps that failed and will be tried again in the next pass.
    pub failed: Vec<(Action, String)>,
    /// Items that cannot be synced, and why.
    pub issues: Vec<String>,
    /// Deletions held back until the user agrees.
    pub held: Vec<Action>,
    /// Local changes not sent because of `Mode::DownloadOnly`.
    pub not_sent: usize,
    /// Files that were being edited just now. They need another pass soon.
    pub fresh: usize,
    /// Files that somebody is still writing. `Engine::peek` tells when they are
    /// finished.
    pub writing: usize,
}

/// How a single step ended.
enum Outcome {
    Done,
    /// Something was not as planned. The next look decides anew.
    Changed,
    /// Drive has something else than what was sent. The next look sends it
    /// again.
    Damaged,
}

use Outcome::{Changed, Damaged, Done};

/// Keeps one local folder and one Drive in step.
///
/// It compares three things: the folder, Drive, and the base, which is what
/// both sides last agreed on. Whatever differs from the base has changed on
/// that side. Every step is recorded right after it was done, so a crash at any
/// point loses nothing: the next pass sees what is there and decides anew.
pub struct Engine<R: Remote> {
    pub remote: R,
    pub options: Options,
    /// The record on disk: Drive as last seen, and the base.
    store: Store,
    /// The local folder.
    root: PathBuf,
    /// The ID of "My Drive".
    root_id: String,
    /// What `peek` said right before the last comparison.
    pub looked: u64,
    /// What is gone from the folder but still on Drive, and when the last one
    /// was noticed.
    gone: (HashSet<String>, Instant),
    /// Checksums of files that are not in the base yet.
    cache: local::HashCache,
    /// What a pass is doing before its first step, for the window.
    pub looking: Arc<local::Looking>,
    /// Called before every step; returning false stops the pass safely.
    pub progress: Option<Box<dyn FnMut(Progress) -> bool + Send>>,
    /// Told about all files whenever a pass has compared them.
    pub files: Option<Listener>,
    /// Tests return true to stop at a step, as a crash would.
    pub crash: Option<Box<dyn FnMut() -> bool + Send>>,
}

/// Calls `f` with every file on Drive: name, size, and whether it is here too.
fn each(
    mirror: &HashMap<String, RemoteFile>,
    base: &Base,
    f: &mut dyn FnMut(&str, u64, bool),
) {
    for x in mirror
        .values()
        .filter(|x| !x.trashed && x.kind == crate::remote::Kind::File)
    {
        f(&x.name, x.size, base.path_of.contains_key(&x.id));
    }
}

/// A function that is called with a list of all files, as `Engine::each_file`
/// gives them.
pub type Listener =
    Box<dyn FnMut(&dyn Fn(&mut dyn FnMut(&str, u64, bool))) + Send>;

/// Both sides and the base, all read at one moment. Plans are made from this.
struct Now {
    base: Base,
    mirror: HashMap<String, RemoteFile>,
    view: RemoteView,
    local: Local,
}

impl Now {
    /// Files that both sides have, out of all that should be there.
    fn whole(&self) -> Whole {
        let mut w = Whole {
            files_done: 0,
            files: 0,
            bytes_done: 0,
            bytes: 0,
        };
        for f in self
            .view
            .by_path
            .values()
            .map(|id| &self.mirror[id])
            .filter(|f| f.kind == crate::remote::Kind::File)
        {
            w.files += 1;
            w.bytes += f.size;
            if self.base.path_of.contains_key(&f.id) {
                w.files_done += 1;
                w.bytes_done += f.size;
            }
        }
        for (path, e) in &self.local.entries {
            if !e.is_dir
                && !self.base.by_path.contains_key(path)
                && !self.view.by_path.contains_key(path)
            {
                w.files += 1;
                w.bytes += e.size;
            }
        }
        w
    }

    /// Bytes to transfer for this step.
    fn size(&self, a: &Action) -> u64 {
        match a {
            Action::Download { id, .. } => {
                self.mirror.get(id).map_or(0, |f| f.size)
            }
            Action::UploadNew { path }
            | Action::UploadEdit { path, .. }
            | Action::Bring { path } => {
                self.local.entries.get(path).map_or(0, |e| e.size)
            }
            _ => 0,
        }
    }
}

/// The counts of a pass.
#[derive(Default)]
struct Pass {
    report: Report,
    /// Steps that failed, by their debug text. Not tried again in this pass.
    skip: HashSet<String>,
    /// How often a step was not as planned. After a few times it is skipped.
    changed: HashMap<String, u32>,
    /// Deletions done so far. They count towards the limit for asking.
    deleted: usize,
    /// Steps and bytes that are planned, the running ones included.
    left: usize,
    bytes_left: u64,
    bytes_done: u64,
    whole: Option<Whole>,
    /// How much of `report.done` was passed on.
    told: usize,
    /// What the current plan is based on.
    now: Option<Now>,
}

impl Pass {
    /// Books the result of a step. An error here ends the pass.
    fn settle(
        &mut self,
        a: Action,
        size: u64,
        result: Result<Outcome>,
    ) -> Result<()> {
        // What was planned may have changed while a file was on its way.
        self.left = self.left.saturating_sub(1);
        self.bytes_left = self.bytes_left.saturating_sub(size);
        match result {
            Ok(Done) => {
                self.deleted += a.deletes() as usize;
                self.bytes_done += size;
                if let (
                    Some(w),
                    Action::Download { .. } | Action::UploadNew { .. },
                ) = (&mut self.whole, &a)
                {
                    w.files_done += 1;
                    w.bytes_done += size;
                }
                self.report.done.push(a);
            }
            Ok(o @ (Changed | Damaged)) => {
                let key = format!("{a:?}");
                let n = self.changed.entry(key.clone()).or_default();
                *n += 1;
                if *n > 3 {
                    self.skip.insert(key);
                    let why = if matches!(o, Damaged) {
                        "was damaged on the way to Drive, will be sent again \
                            later"
                    } else {
                        "keeps changing, will try again later"
                    };
                    self.report.failed.push((a, why.into()));
                }
            }
            Err(SyncError::Remote(RemoteError::Stopped)) => {
                return Err(SyncError::Stopped)
            }
            Err(
                e @ (SyncError::Interrupted
                | SyncError::Record(_)
                | SyncError::Remote(
                    RemoteError::Offline
                    | RemoteError::Busy
                    | RemoteError::SignedOut,
                )),
            ) => return Err(e),
            Err(e) => {
                self.skip.insert(format!("{a:?}"));
                self.report.failed.push((a, e.to_string()));
            }
        }
        Ok(())
    }
}

/// A download that is ready to go. Fetching it touches nothing but `tmp`.
struct Fetch {
    known: RemoteFile,
    path: String,
    md5: String,
    tmp: PathBuf,
    have: u64,
    seen: Option<LocalEntry>,
    /// False for the content of a mark: the planner decides what it is.
    record: bool,
}

/// An upload that is ready to go: a new file or folder in `home`, or an edited
/// file.
struct Post {
    id: String,
    path: String,
    file: PathBuf,
    home: Option<String>,
    seen: LocalEntry,
    /// Which file on the disk that is, whatever its name becomes.
    number: Option<(u64, u64)>,
}

/// The work of one thread.
#[derive(Clone)]
enum Job {
    Fetch(Arc<Fetch>),
    Post(Arc<Post>),
}

/// What a thread brings back: a checksum, or Drive's answer to an upload.
enum Got {
    Fetched(Sums),
    Sent(std::result::Result<RemoteFile, RemoteError>),
}

/// A transfer and the thread that does it.
struct Running {
    n: usize,
    action: Action,
    size: u64,
    job: Job,
    t: Transfer,
    thread: Option<JoinHandle<()>>,
    /// When its file was last found under another name.
    moved: Option<Instant>,
    /// It was broken off, because its file was deleted.
    over: bool,
}

/// A renamed file is looked for this often while it is being sent.
const SEARCH: Duration = Duration::from_secs(10);

/// The files on their way. Letting go of it breaks them off and waits for the
/// threads.
struct Pool {
    active: Vec<Running>,
    count: usize,
    send: mpsc::Sender<(usize, Result<Got>)>,
    ended: mpsc::Receiver<(usize, Result<Got>)>,
}

impl Pool {
    fn new() -> Pool {
        let (send, ended) = mpsc::channel();
        Pool {
            active: vec![],
            count: 0,
            send,
            ended,
        }
    }

    /// Whether this step is on its way already.
    fn has(&self, a: &Action) -> bool {
        self.active.iter().any(|r| r.action == *a)
    }

    /// Whether this file is on its way to Drive already, under whatever name.
    fn sends(&self, file: &Path) -> bool {
        let number = local::number(file);
        number.is_some()
            && self.active.iter().any(|r| match &r.job {
                Job::Post(s) => s.number == number && !r.over,
                Job::Fetch(_) => false,
            })
    }

    /// Uploads on their way, new folders included.
    fn sending(&self) -> usize {
        self.active
            .iter()
            .filter(|r| matches!(r.job, Job::Post(_)))
            .count()
    }

    /// Whether one more transfer may start. Uploads get half of the lanes on
    /// top, so that a long download does not hold up what the user just saved.
    fn room(&self, lanes: usize, up: bool) -> bool {
        if lanes <= 1 {
            return self.active.is_empty();
        }
        if up {
            self.sending() < lanes.div_ceil(2)
        } else {
            self.active.len() - self.sending() < lanes
        }
    }

    /// For the window.
    fn show(&self) -> Vec<Active> {
        self.active
            .iter()
            .map(|r| Active {
                action: r.action.clone(),
                size: r.size,
                moved: r.t.moved.clone(),
            })
            .collect()
    }

    /// Runs the transfer on a thread of its own. A panic in there must not
    /// leave the pass waiting for ever, so it is turned into an error.
    fn start(&mut self, n: usize, mut remote: Box<dyn Remote + Send>) {
        let Some(r) = self.active.iter_mut().find(|r| r.n == n) else {
            return;
        };
        let (job, send) = (r.job.clone(), self.send.clone());
        r.thread = Some(std::thread::spawn(move || {
            let got =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    match &job {
                        Job::Fetch(f) => {
                            fetch_file(&mut *remote, f).map(Got::Fetched)
                        }
                        Job::Post(s) => Ok(Got::Sent(match &s.home {
                            Some(home) if s.seen.is_dir => {
                                remote.create_folder(&s.id, home, name(&s.path))
                            }
                            Some(home) => remote.create_file(
                                &s.id,
                                home,
                                name(&s.path),
                                &s.file,
                            ),
                            None => remote.update_file(&s.id, &s.file),
                        })),
                    }
                }));
            let _ = send.send((
                n,
                got.unwrap_or_else(|_| {
                    Err(RemoteError::Other("the transfer failed".into()).into())
                }),
            ));
        }));
    }
}

impl Drop for Pool {
    /// First tell all of them, then wait: this way they stop at the same time.
    fn drop(&mut self) {
        for r in &self.active {
            r.t.cancel.store(true, Relaxed)
        }
        for r in &mut self.active {
            if let Some(t) = r.thread.take() {
                let _ = t.join();
            }
        }
    }
}

/// So many marks are recorded at once.
const MARKS: usize = 1000;

/// Named after its content, so that a download that was cut off can go on
/// later.
pub fn part_name(id: &str, md5: &str) -> String {
    format!(
        "{}-{md5}.part",
        id.replace(
            |c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_',
            "_"
        )
    )
}

/// Returns the checksums of what is in the file at the end.
fn fetch_file(remote: &mut dyn Remote, job: &Fetch) -> Result<Sums> {
    let size = job.known.size;
    let mut f = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&job.tmp)?;
    // Longer than the file on Drive: this cannot be the start of it.
    if job.have > size {
        f.set_len(0)?
    }
    if job.have != size || job.have == 0 {
        remote.download(&job.known.id, &mut f)?
    }
    // The local file gets the time it has on Drive.
    f.set_modified(
        UNIX_EPOCH + Duration::from_millis(job.known.modified_ms.max(0) as u64),
    )?;
    f.sync_all()?;
    Ok(sum::of_file(&job.tmp, SumKind::of(&job.md5), |_| {})?)
}

/// What the record says to those who only ask.
impl Store {
    /// Where the files and folders are that are always kept here.
    pub fn kept_paths(
        &self,
        keep: &HashSet<String>,
    ) -> store::Result<HashSet<String>> {
        if keep.is_empty() {
            return Ok(HashSet::new());
        }
        let mut out: HashSet<_> = self
            .base()?
            .by_path
            .values()
            .filter(|b| keep.contains(&b.id))
            .map(|b| b.path.clone())
            .collect();
        if self.meta("root")?.is_some_and(|r| keep.contains(&r)) {
            out.insert(String::new());
        }
        Ok(out)
    }

    /// What the record says about a path and everything below it. An empty path
    /// is the whole folder.
    pub fn known(
        &self,
        keep: &HashSet<String>,
        path: &str,
    ) -> store::Result<Vec<Known>> {
        let (base, mirror) = (self.base()?, self.remote()?);
        let start = format!("{path}/");
        let mut out = vec![];
        if path.is_empty() {
            if let Some(id) = self.meta("root")? {
                out.push(Known {
                    id,
                    ..Default::default()
                })
            }
        }
        out.extend(
            base.by_path
                .values()
                .filter(|b| {
                    path.is_empty()
                        || b.path == path
                        || b.path.starts_with(&start)
                })
                .map(|b| Known {
                    path: b.path.clone(),
                    id: b.id.clone(),
                    kept: crate::plan::is_kept(keep, &mirror, &b.id),
                    mark: (!b.is_dir).then(|| Mark {
                        id: b.id.clone(),
                        md5: b.md5.clone(),
                        size: b.size,
                        modified_ms: mirror
                            .get(&b.id)
                            .map_or(0, |f| f.modified_ms),
                    }),
                }),
        );
        Ok(out)
    }
}

impl<R: Remote> Engine<R> {
    /// Opens the record. Nothing is synced before `sync` is called.
    pub fn new(
        remote: R,
        record: &Path,
        folder: &Path,
        options: Options,
    ) -> Result<Self> {
        let store = Store::open(record)?;
        Ok(Self::with(remote, store, folder, options))
    }

    /// With a record that is open already.
    pub fn with(
        remote: R,
        store: Store,
        folder: &Path,
        options: Options,
    ) -> Self {
        Engine {
            remote,
            options,
            store,
            root: folder.to_path_buf(),
            root_id: String::new(),
            looked: 0,
            gone: (HashSet::new(), Instant::now()),
            cache: HashMap::new(),
            looking: Arc::default(),
            progress: None,
            files: None,
            crash: None,
        }
    }

    /// Where the files are.
    pub fn folder(&self) -> &Path {
        &self.root
    }

    /// Between two passes only: the files are somewhere else now.
    pub fn set_folder(&mut self, folder: &Path) {
        self.root = folder.to_path_buf();
    }

    /// One complete pass. Stops early only when offline or when it is unsafe to
    /// go on.
    pub fn sync(&mut self) -> Result<Report> {
        self.check_folder()?;
        self.finish_rename()?;
        self.fetch()?;
        let mut pass = Pass::default();
        // "Complete" is remembered together with the choice of folders. When
        // the user picks more of them, the progress of the whole counts again.
        let choice = self.options.picks.name();
        let first_time = self.store.meta("complete")?.as_ref() != Some(&choice);
        let mut pool = Pool::new();
        let (mut down, mut up, mut make) =
            (VecDeque::new(), VecDeque::new(), VecDeque::new());
        let mut dirs = HashSet::new();
        let (mut stale, mut asked, mut look_at, mut swept) =
            (true, Instant::now(), Instant::now(), false);
        loop {
            // Look at everything and plan again.
            if stale {
                stale = false;
                let begin = Instant::now();
                let (now, todo, later) =
                    self.plan_ahead(&mut pass, first_time)?;
                // Nothing left to do: the pass is complete.
                if todo.is_empty() {
                    let mut report = std::mem::take(&mut pass.report);
                    report.issues = now.view.issues.clone();
                    report.issues.extend(
                        now.local
                            .unreadable
                            .iter()
                            .map(|(p, why)| format!("{p}: {why}")),
                    );
                    if first_time
                        && report.failed.is_empty()
                        && report.fresh + report.writing == 0
                    {
                        self.store.set_meta("complete", &choice)?
                    }
                    return Ok(report);
                }
                pass.left = todo.len() + later;
                pass.bytes_left = todo.iter().map(|a| now.size(a)).sum();
                (down, up, make) = Default::default();
                dirs = now
                    .base
                    .by_path
                    .values()
                    .filter(|b| b.is_dir)
                    .map(|b| b.path.clone())
                    .chain([String::new()])
                    .collect();
                // Transfers run side by side. All other steps are quick and are
                // done right here, one after the other.
                let mut others = vec![];
                for a in todo {
                    match a {
                        _ if pool.has(&a) => {}
                        Action::MakeRemoteFolder { .. } => make.push_back(a),
                        Action::Download { .. } | Action::Bring { .. } => {
                            down.push_back(a)
                        }
                        // Renamed while it is being sent. That ends first, and
                        // then it gets the new name on Drive.
                        Action::UploadNew { ref path }
                            if pool.sends(&self.full(path)) => {}
                        Action::UploadNew { .. }
                        | Action::UploadEdit { .. } => up.push_back(a),
                        a => others.push(a),
                    }
                }
                if !swept && !down.is_empty() && pool.active.is_empty() {
                    self.sweep(&down, &now)?;
                    swept = true;
                }
                // Folders and names must not change under an upload.
                if !others.is_empty() && pool.sending() > 0 {
                    (down, up, make) = Default::default();
                } else {
                    let mut others = others.into_iter().peekable();
                    while let Some(a) = others.next() {
                        self.tell(&mut pass, &a, now.size(&a), vec![])?;
                        if !matches!(a, Action::Show { .. }) {
                            let result = self.run(&a, &now);
                            pass.settle(a.clone(), now.size(&a), result)?;
                            continue;
                        }
                        // There can be very many of these.
                        let mut some = vec![a];
                        while some.len() < MARKS {
                            let next = others
                                .next_if(|a| matches!(a, Action::Show { .. }));
                            let Some(a) = next else { break };
                            some.push(a)
                        }
                        let results = self.show(&some, &now)?;
                        for (a, result) in some.into_iter().zip(results) {
                            pass.settle(a, 0, result)?
                        }
                    }
                }
                pass.now = Some(now);
                // On a slow disk, looking must not take up all the time.
                look_at = Instant::now()
                    + self.options.look_every.max(begin.elapsed() * 20);
            }
            let lanes = self.options.lanes.get();
            // Folders first, but only those whose parent is there. When nothing
            // else runs, the check in `prepare` finds out what is wrong with
            // the parent.
            let next = if pool.active.is_empty()
                || lanes > 1 && pool.sending() < lanes
            {
                let ready = make.iter().position(|a| match a {
                    Action::MakeRemoteFolder { path } => {
                        dirs.contains(parent(path))
                    }
                    _ => false,
                });
                ready
                    .or_else(|| {
                        (!make.is_empty()
                            && pool.active.is_empty()
                            && up.is_empty()
                            && down.is_empty())
                        .then_some(0)
                    })
                    .and_then(|i| make.remove(i))
            } else {
                None
            };
            let next = next.or_else(|| {
                if pool.room(lanes, true) {
                    up.pop_front()
                } else {
                    None
                }
            });
            let next = next.or_else(|| {
                if pool.room(lanes, false) {
                    down.pop_front()
                } else {
                    None
                }
            });
            if let Some(a) = next {
                let now = pass.now.take().expect("there is a plan");
                let size = now.size(&a);
                let result = self.prepare(&a, &now, &pool);
                pass.now = Some(now);
                match result {
                    Ok(Some(job)) => {
                        // A download that goes on starts with what is there
                        // already.
                        let md5 = match &job {
                            Job::Post(s) => s.seen.md5.clone(),
                            Job::Fetch(_) => String::new(),
                        };
                        let t = Transfer {
                            md5,
                            ..Default::default()
                        };
                        if let Job::Fetch(f) = &job {
                            t.moved.store(
                                if f.have > size { 0 } else { f.have },
                                Relaxed,
                            )
                        }
                        // Start it, and go round again to fill the next lane.
                        pool.count += 1;
                        let n = pool.count;
                        pool.active.push(Running {
                            n,
                            action: a.clone(),
                            size,
                            job,
                            t: t.clone(),
                            thread: None,
                            moved: None,
                            over: false,
                        });
                        self.tell(&mut pass, &a, size, pool.show())?;
                        pool.start(n, self.remote.helper(&t));
                    }
                    Ok(None) => pass.settle(a, size, Ok(Changed))?,
                    Err(e) => pass.settle(a, size, Err(e))?,
                }
                continue;
            }
            if pool.active.is_empty() {
                stale = true;
                continue;
            }
            // All lanes are busy. Wait for one to end, but wake up every second
            // to report progress.
            let wait = look_at
                .saturating_duration_since(Instant::now())
                .min(Duration::from_secs(1));
            if let Ok((n, got)) = pool.ended.recv_timeout(wait) {
                if let Some(i) = pool.active.iter().position(|r| r.n == n) {
                    let r = pool.active.remove(i);
                    let result = match got.and_then(|g| self.arrange(&r.job, g))
                    {
                        Err(SyncError::Remote(RemoteError::Stopped))
                            if r.over =>
                        {
                            Ok(Changed)
                        }
                        r => r,
                    };
                    if let (Ok(Done), Action::MakeRemoteFolder { path }) =
                        (&result, &r.action)
                    {
                        dirs.insert(path.clone());
                        if make.is_empty() {
                            look_at = Instant::now()
                        } // its files can go up now
                    }
                    pass.settle(r.action, r.size, result)?;
                }
                // The next start tells about it. But a look that is due comes
                // first: with many small files there is always a next start,
                // and what the user just saved would wait for all of them.
                let more = !up.is_empty()
                    || !down.is_empty()
                    || !make.is_empty()
                    || pool.active.is_empty();
                if more && Instant::now() < look_at {
                    continue;
                }
            }
            for r in &mut pool.active {
                self.stop_if_deleted(r)
            }
            let shown = pool.show();
            if let Some(first) = shown.first() {
                let (action, size) = (first.action.clone(), first.size);
                self.tell(&mut pass, &action, size, shown)?;
            }
            if Instant::now() >= look_at {
                // The local folder is cheap to look at, Google is asked less
                // often.
                if asked.elapsed() >= self.options.ask_every {
                    self.fetch()?;
                    asked = Instant::now();
                }
                stale = true;
            }
        }
    }

    /// Compares everything. Returns the steps that can be done now, and the
    /// number of those that have to wait for them.
    fn plan_ahead(
        &mut self,
        pass: &mut Pass,
        first_time: bool,
    ) -> Result<(Now, Vec<Action>, usize)> {
        let now = self.look(self.calm())?;
        let mut plan = plan(
            &now.base,
            &now.mirror,
            &now.view,
            &now.local,
            &self.root_id,
            &self.rules(),
            self.options.keeps(),
        );
        // Many deletions at once are more likely an accident than a wish.
        let total = plan.deletions + pass.deleted;
        if first_time {
            pass.whole = Some(now.whole())
        }
        if let Some(tell) = &mut self.files {
            tell(&|f| each(&now.mirror, &now.base, f))
        }
        let too_many = self.options.deletes == Deletes::Ask
            && total > self.options.delete_limit
            && total * 5 > now.base.by_path.len() + pass.deleted;
        pass.report.held.clear();
        (pass.report.not_sent, pass.report.fresh) = (0, 0);
        // Those in folders that are not synced do not count.
        pass.report.writing = now
            .local
            .writing
            .iter()
            .filter(|p| !now.view.excluded.iter().any(|x| local::within(p, x)))
            .count();
        let calm = self.calm();
        let time = local::now_ns();
        let writing = |a: &Action| {
            let (Action::UploadNew { path } | Action::UploadEdit { path, .. }) =
                a
            else {
                return false;
            };
            let Some(e) = now.local.entries.get(path) else {
                return false;
            };
            calm > 0 && (time - calm..=time).contains(&e.mtime_ns)
        };

        // A folder that is being deleted looks half deleted for a while. Wait
        // until nothing more disappears, or a large deletion would pass as many
        // small ones and never be asked about.
        let gone: HashSet<String> = plan
            .phases
            .iter()
            .flatten()
            .filter_map(|a| match a {
                Action::TrashRemote { path, .. } => Some(path.clone()),
                _ => None,
            })
            .collect();
        if !gone.is_subset(&self.gone.0) {
            self.gone.1 = Instant::now()
        }
        self.gone.0 = gone;
        let deleting = self.gone.1.elapsed() < self.options.calm;
        if self.keeps_drive() && !deleting {
            self.bring_back(&mut plan.phases, &now)
        }

        let rules = self.rules();
        let mut todo = vec![];
        let mut later = 0;
        // Making folders on Drive takes long. Files that do not wait for them
        // go on meanwhile.
        let mut beside = vec![];
        for phase in plan.phases {
            // Only the first phase with something to do runs now. The later
            // ones are planned again once it is done.
            let current = todo.is_empty();
            let along = !current
                && beside.is_empty()
                && later == 0
                && todo.iter().all(|a| {
                    matches!(
                        a,
                        Action::MakeRemoteFolder { .. }
                            | Action::MakeLocalFolder { .. }
                            | Action::Adopt { .. }
                    )
                });
            for a in phase {
                // Also if it will be brought back: not while somebody is still
                // deleting around it.
                let removal = matches!(a, Action::TrashRemote { .. });
                let a = match a {
                    Action::TrashLocal { id, path }
                    | Action::TrashRemote { id, path }
                        if self.options.deletes == Deletes::Restore =>
                    {
                        Action::Forget { id, path }
                    }
                    a => a.chosen(&rules),
                };
                // Only a mark is here, and Drive wants the content of it.
                let a = match a {
                    Action::UploadNew { path }
                    | Action::UploadEdit { path, .. }
                        if now
                            .local
                            .entries
                            .get(&path)
                            .is_some_and(|e| e.away.is_some()) =>
                    {
                        Action::Bring { path }
                    }
                    a => a,
                };
                // Not now: count it, hold it back, or leave it for later.
                // The content of a mark is only brought here to change Drive,
                // or because no marks are wanted any more.
                let bring = matches!(a, Action::Bring { .. });
                if (a.changes_remote() || bring && self.options.on_demand)
                    && self.options.mode == Mode::DownloadOnly
                {
                    pass.report.not_sent += 1;
                    continue;
                } else if deleting && removal {
                    pass.report.fresh += 1;
                    continue;
                } else if a.deletes() && too_many {
                    pass.report.held.push(a);
                    continue;
                } else if writing(&a) {
                    pass.report.fresh += 1;
                    continue;
                }
                let twice = bring && todo.contains(&a);
                if !twice && !pass.skip.contains(&format!("{a:?}")) {
                    match a {
                        a if current => todo.push(a),
                        Action::Download { .. }
                        | Action::Bring { .. }
                        | Action::UploadNew { .. }
                        | Action::UploadEdit { .. }
                            if along =>
                        {
                            beside.push(a)
                        }
                        _ => later += 1,
                    }
                }
            }
        }
        todo.append(&mut beside);
        if todo.is_empty()
            && !too_many
            && pass.report.failed.is_empty()
            && pass.report.fresh + pass.report.writing == 0
        {
            todo.extend(
                plan.untangle
                    .filter(|a| !pass.skip.contains(&format!("{a:?}"))),
            );
        }
        Ok((now, todo, later))
    }

    /// Something that changes when the folder does, for a quick look between
    /// passes.
    pub fn peek(&self) -> (u64, bool) {
        local::fingerprint(&self.root, self.calm())
    }

    /// `Options::calm` in nanoseconds.
    fn calm(&self) -> i64 {
        self.options.calm.as_nanos() as i64
    }

    /// Reports progress to the window. An error here means that the user wants
    /// to stop.
    fn tell(
        &mut self,
        pass: &mut Pass,
        next: &Action,
        size: u64,
        active: Vec<Active>,
    ) -> Result<()> {
        let Some(tell) = &mut self.progress else {
            return Ok(());
        };
        let done = pass.report.done.len();
        let finished = pass.report.done[pass.told..].to_vec();
        pass.told = done;
        let p = Progress {
            done,
            total: done + pass.left,
            next: next.clone(),
            size,
            bytes_done: pass.bytes_done,
            bytes_total: pass.bytes_done + pass.bytes_left,
            whole: pass.whole,
            finished,
            active,
        };
        if tell(p) {
            Ok(())
        } else {
            Err(SyncError::Stopped)
        }
    }

    /// A place where the tests can pretend a crash.
    fn step(&mut self) -> Result<()> {
        if self.crash.as_mut().is_some_and(|f| f()) {
            return Err(SyncError::Interrupted);
        }
        Ok(())
    }

    /// Whether this computer and Drive have ever had anything in common here.
    pub fn was_synced(&self) -> Result<bool> {
        Ok(!self.store.base()?.by_path.is_empty())
    }

    /// An unmounted disk looks like an empty folder. The marker tells them
    /// apart.
    pub fn check_folder(&mut self) -> Result<()> {
        let marker = self.root.join(OWN_DIR).join("marker");
        let found = fs::read_to_string(&marker).ok().filter(|s| !s.is_empty());
        match (self.store.meta("marker")?, found) {
            (Some(a), Some(b)) if a == b => {}
            (Some(_), _) => {
                return Err(SyncError::FolderMissing(self.root.clone()))
            }
            (None, Some(b)) => self.store.set_meta("marker", &b)?,
            (None, None) => {
                if !self.root.is_dir() {
                    return Err(SyncError::FolderMissing(self.root.clone()));
                }
                fs::create_dir_all(self.root.join(OWN_DIR))?;
                let id =
                    format!("{:x}-{:x}", local::now_ns(), std::process::id());
                fs::write(&marker, &id)?;
                self.store.set_meta("marker", &id)?;
            }
        }
        fs::create_dir_all(self.root.join(OWN_DIR).join("tmp"))?;
        Ok(())
    }

    /// Completes a local rename that was cut off before it was recorded.
    fn finish_rename(&mut self) -> Result<()> {
        if let Some((src, dst)) = self.store.pending_rename()? {
            if same_file(&self.full(&src), &self.full(&dst)) {
                fs::remove_file(self.full(&src))?;
            }
            if !self.exists(&src) && self.exists(&dst) {
                self.store.move_base(&src, &dst)?;
            } else {
                self.store.clear_pending_rename()?;
            }
        }
        Ok(())
    }

    /// All Drive folders, whether synced or not. The first one, with an empty
    /// path, stands for the files that are in no folder.
    pub fn folders(&mut self) -> Result<Vec<FolderInfo>> {
        self.fetch()?;
        let mirror = self.store.remote()?;
        let view = RemoteView::build(
            &mirror,
            &self.root_id,
            &self.store.base()?,
            self.options.names,
            &Picks::default(),
        );
        let mut out = vec![FolderInfo {
            id: self.root_id.clone(),
            ..Default::default()
        }];
        let mut at: HashMap<&str, usize> = HashMap::from([("", 0)]);
        for (path, id) in &view.by_path {
            let f = &mirror[id];
            if f.kind == crate::remote::Kind::Folder {
                at.insert(path, out.len());
                out.push(FolderInfo {
                    id: id.clone(),
                    path: path.clone(),
                    ..Default::default()
                });
            }
        }
        for (path, id) in &view.by_path {
            if let (crate::remote::Kind::File, Some(i)) =
                (mirror[id].kind, at.get(parent(path)))
            {
                out[*i].files += 1;
                out[*i].bytes += mirror[id].size;
            }
        }
        Ok(out)
    }

    /// Whether deleting here never deletes on Drive.
    fn keeps_drive(&self) -> bool {
        self.options.on_demand || self.options.shown
    }

    /// Puts what was deleted here back into its place, as far as Drive would
    /// have to delete it. It is not forgotten in between: if a program writes a
    /// new file with the same name at that moment, that is an edit, and not a
    /// second file.
    fn bring_back(&self, phases: &mut [Vec<Action>], now: &Now) {
        let mut folders = BTreeMap::new();
        for phase in phases.iter_mut() {
            phase.retain_mut(|a| {
                let Action::TrashRemote { id, path } = a else {
                    return true;
                };
                let (id, path) = (id.clone(), path.clone());
                let (mut at, mut above) = (path.as_str(), vec![]);
                while !at.is_empty() {
                    match (now.local.entries.get(at), now.base.by_path.get(at))
                    {
                        // Something else has this name now: a file where a
                        // folder was, or the other way round. Then these are
                        // two things, and both are kept.
                        (Some(e), _) if at == path || !e.is_dir => {
                            *a = Action::Forget { id, path };
                            return true;
                        }
                        (None, Some(b)) if b.is_dir => {
                            above.push((at.to_string(), b.id.clone()))
                        }
                        _ => {}
                    }
                    at = parent(at)
                }
                folders.extend(above);
                let known = &now.mirror[&id];
                if known.kind == crate::remote::Kind::Folder {
                    return false;
                }
                let keep = self.options.keeps();
                let away = known.size > 0
                    && keep.is_some_and(|k| {
                        !crate::plan::is_kept(k, &now.mirror, &id)
                    });
                *a = if away {
                    Action::Show { id, path }
                } else {
                    Action::Download { id, path }
                };
                true
            });
        }
        // Those above come first.
        let folders = folders
            .into_iter()
            .map(|(path, id)| Action::MakeLocalFolder { id, path });
        phases[1].splice(0..0, folders);
    }

    /// The rules that count now. With files on demand, nothing is deleted on
    /// Drive because it is gone here: that only makes room, and it is shown
    /// again. See `delete`.
    fn rules(&self) -> Rules {
        let mut rules = self.options.rules;
        if self.keeps_drive() {
            rules.deleted_here = crate::OneSide::BringBack
        }
        rules
    }

    /// Deletes a file or folder on both sides, because the user has asked for
    /// exactly that. It goes to Drive's trash, and what is here to GoSync's
    /// trash. Returns the number of files that were known in it.
    pub fn delete(&mut self, path: &str) -> Result<usize> {
        let no = |why: &str| {
            let why = format!("\"{path}\" {why}");
            Err(SyncError::Io(io::Error::new(io::ErrorKind::NotFound, why)))
        };
        self.check_folder()?;
        self.finish_rename()?;
        let all = self.known(path)?;
        let top = all.iter().find(|k| !path.is_empty() && k.path == path);
        let Some(top) = top else {
            return no("is not on the drive, or was not synced yet");
        };
        // First there: if that does not work, nothing has happened here.
        let f = self.remote.trash(&top.id)?;
        self.step()?;
        self.store.put_remote(&f)?;
        let turn = self.turn()?;
        let from = self.full(path);
        match fs::symlink_metadata(&from) {
            Ok(m) if m.is_symlink() => fs::remove_file(&from)?,
            Ok(m) => {
                let to = self.trash_name(path)?;
                fs::rename(&from, &to)?;
                if m.is_dir() {
                    drop_marks(&to)?
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        drop(turn);
        self.step()?;
        for k in &all {
            self.store.forget(&k.id)?
        }
        Ok(all.iter().filter(|k| k.mark.is_some()).count())
    }

    /// See `Store::kept_paths`.
    pub fn kept_paths(&self) -> Result<HashSet<String>> {
        Ok(self.store.kept_paths(&self.options.keep)?)
    }

    /// See `Store::known`.
    pub fn known(&self, path: &str) -> Result<Vec<Known>> {
        Ok(self.store.known(&self.options.keep, path)?)
    }

    /// Every file on Drive that is not in its trash: name, size, and whether it
    /// is on this computer too.
    pub fn each_file(&self, mut f: impl FnMut(&str, u64, bool)) -> Result<()> {
        each(&self.store.remote()?, &self.store.base()?, &mut f);
        Ok(())
    }

    /// Brings the record of Drive up to date. Normally that is a short list of
    /// changes; the first time, or if the token is too old, it is the full
    /// list.
    fn fetch(&mut self) -> Result<()> {
        self.looking.ask();
        let root = self.remote.root_id()?;
        match self.store.meta("root")? {
            None => self.store.set_meta("root", &root)?,
            Some(known) if known != root => {
                return Err(SyncError::OtherAccount)
            }
            Some(_) => {}
        }
        self.root_id = root;
        // The usual case: only what has changed since the last time.
        if let Some(token) = self.store.meta("token")? {
            match self.remote.changes(&token) {
                Ok(c) => {
                    return Ok(self
                        .store
                        .apply_changes(&c.updated, &c.removed, &c.token)?)
                }
                Err(RemoteError::TokenExpired) => {}
                Err(e) => return Err(e.into()),
            }
        }
        // The token comes first: what changes while the list is being read then
        // turns up in the next list of changes.
        let token = self.remote.start_token()?;
        let mut all = self.remote.list_all()?;
        // A file missing from the list is only treated as deleted if Drive says
        // so.
        let listed: HashSet<String> =
            all.iter().map(|f| f.id.clone()).collect();
        let before = self.store.remote()?;
        for id in self
            .store
            .base()?
            .path_of
            .keys()
            .filter(|id| !listed.contains(*id))
        {
            match self.remote.get(id) {
                Ok(f) => all.push(f),
                Err(RemoteError::NotFound) => all.extend(
                    before
                        .get(id)
                        .cloned()
                        .map(|f| RemoteFile { trashed: true, ..f }),
                ),
                Err(e) => return Err(e.into()),
            }
        }
        Ok(self.store.replace_remote(&all, &token)?)
    }

    /// What would go to Drive if the changes from here were sent too. Changes
    /// nothing on either side.
    pub fn unsent(&mut self) -> Result<Vec<Unsent>> {
        self.check_folder()?;
        self.finish_rename()?;
        // Without a connection: compared with Drive as it was last seen.
        match self.fetch() {
            Ok(_) | Err(SyncError::Remote(_) | SyncError::Stopped) => {}
            Err(e) => return Err(e),
        }
        // Also what was written a moment ago: nothing may be sent later that
        // was not in the list.
        let now = self.look(0)?;
        let paper = Paper {
            base: now.base,
            mirror: now.mirror,
            local: now.local,
            root: &self.root_id,
            names: self.options.names,
            picks: &self.options.picks,
            rules: self.rules(),
            keep: self.options.keeps(),
            renamed: HashMap::new(),
        };
        let no_end = io::Error::other("the changes could not be listed");
        paper.list().ok_or(SyncError::Io(no_end))
    }

    /// Reads the record and scans the local folder.
    /// Files that were written less than `calm` nanoseconds ago are left out.
    fn look(&mut self, calm: i64) -> Result<Now> {
        self.store.finish_edits()?;
        let mut base = self.store.base()?;
        let mirror = self.store.remote()?;
        self.looked = self.peek().0;
        self.looking.read();
        let local = self.scan(&base, calm)?;
        // Another disk is in the way now. When it is gone again, the folder may
        // be empty. Without a record that is no deletion: what is on Drive is
        // downloaded.
        let hidden = |p: &str| {
            let below = |d: &String| {
                p.strip_prefix(d.as_str())
                    .is_some_and(|r| r.starts_with('/'))
            };
            local.disks.iter().any(below)
        };
        let gone: Vec<String> = base
            .by_path
            .values()
            .filter(|b| hidden(&b.path))
            .map(|b| b.id.clone())
            .collect();
        if !gone.is_empty() {
            for id in &gone {
                self.store.forget(id)?
            }
            base = self.store.base()?
        }
        let view = RemoteView::build(
            &mirror,
            &self.root_id,
            &base,
            self.options.names,
            &self.options.picks,
        );
        // Files that had to be read again but are the same as before: remember
        // that, so the next scan can trust their size and time.
        self.store.confirm(base.by_path.values().filter_map(|b| {
            let e = local.entries.get(&b.path)?;
            (!e.is_dir
                && !b.is_dir
                && e.away.is_none()
                && e.md5 == b.md5
                && e.checked_ns != b.checked_ns)
                .then_some((b.id.as_str(), e))
        }))?;
        Ok(Now {
            base,
            mirror,
            view,
            local,
        })
    }

    /// Reads the folder. A file that is renamed at that moment could be missed,
    /// and then it would look as if nothing needed its content any more. So the
    /// folder is read again after a rename.
    fn scan(&mut self, base: &Base, calm: i64) -> Result<Local> {
        let renames =
            |turn: &Option<Turn>| turn.as_ref().map(Turn::renames).transpose();
        // Files that were read once are not read again, so this gets quicker.
        for _ in 0..4 {
            let before = renames(&self.turn()?)?;
            let found = local::scan(
                &self.root,
                base,
                &mut self.cache,
                &self.looking,
                calm,
                self.remote.sums(),
            )?;
            if renames(&self.turn()?)? == before {
                return Ok(found);
            }
        }
        // Somebody renames all the time. They wait for this one.
        let _turn = self.turn()?;
        Ok(local::scan(
            &self.root,
            base,
            &mut self.cache,
            &self.looking,
            calm,
            self.remote.sums(),
        )?)
    }

    /// Between a last look at a file and what is done to it, the program that
    /// shows the folder must not do anything. Without files on demand there is
    /// no such program.
    fn turn(&self) -> Result<Option<Turn>> {
        Ok(if self.options.on_demand || self.options.shown {
            Some(Turn::take(&self.root)?)
        } else {
            None
        })
    }

    /// The path on disk for a path in the synced folder.
    fn full(&self, path: &str) -> PathBuf {
        full(&self.root, path)
    }

    /// Whether anything is there, even a link that leads nowhere.
    fn exists(&self, path: &str) -> bool {
        fs::symlink_metadata(self.full(path)).is_ok()
    }

    /// Whether a file is still as the scan saw it. Checked right before
    /// anything is done to it, because people go on working during a pass.
    fn untouched(&self, path: &str, seen: &LocalEntry) -> bool {
        if seen.away.is_some() {
            return Mark::read(&self.full(path))
                .is_some_and(|m| m.entry() == *seen);
        }
        fs::symlink_metadata(self.full(path)).is_ok_and(|m| {
            m.is_file()
                && m.len() == seen.size
                && local::mtime_ns(&m) == seen.mtime_ns
                && local::touched_ns(&m) <= seen.checked_ns
        })
    }

    /// Asks Drive whether an item is still as we know it.
    fn unchanged_on_drive(&mut self, known: &RemoteFile) -> Result<bool> {
        match self.remote.get(&known.id) {
            Ok(f) => {
                // The time alone does not count: Google changes it without a
                // new version.
                let version = match &known.md5 {
                    Some(m) => f.has_version(m, known.modified_ms),
                    None => f.md5.is_none(),
                };
                let same = version
                    && RemoteFile {
                        modified_ms: known.modified_ms,
                        md5: known.md5.clone(),
                        ..f.clone()
                    } == *known;
                if !same {
                    self.store.put_remote(&f)?;
                }
                Ok(same)
            }
            Err(RemoteError::NotFound) => {
                self.store.mark_gone(&known.id)?;
                Ok(false)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// The ID of a synced folder. None if it is not on both sides yet.
    fn folder_id(&self, path: &str) -> Result<Option<String>> {
        if path.is_empty() {
            return Ok(Some(self.root_id.clone()));
        }
        Ok(self
            .store
            .base()?
            .by_path
            .get(path)
            .filter(|b| b.is_dir)
            .map(|b| b.id.clone()))
    }

    /// Records that both sides now have the same at this path.
    fn agree(
        &mut self,
        id: &str,
        path: &str,
        md5: &str,
        e: &LocalEntry,
    ) -> Result<()> {
        // What a program has just written may not be on the disk either.
        on_disk(&self.full(path))?;
        on_disk(&self.full(parent(path)))?;
        Ok(self.store.agree(&BaseEntry {
            id: id.into(),
            path: path.into(),
            is_dir: e.is_dir,
            md5: md5.into(),
            strong: e.strong.clone(),
            size: e.size,
            mtime_ns: e.mtime_ns,
            checked_ns: e.checked_ns,
        })?)
    }

    /// Does one step that is not a transfer. Whoever planned it saw the world a
    /// moment ago, so each step checks again, and does nothing if it changed.
    fn run(&mut self, action: &Action, now: &Now) -> Result<Outcome> {
        self.step()?;
        match action {
            Action::Forget { id, .. } => {
                self.store.forget(id)?;
                Ok(Done)
            }
            Action::Adopt { id, path } => {
                let seen = &now.local.entries[path];
                self.agree(id, path, &seen.md5, seen)?;
                Ok(Done)
            }
            Action::MakeLocalFolder { id, path } => {
                match fs::create_dir(self.full(path)) {
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                        return Ok(Changed)
                    }
                    r => r?,
                }
                self.step()?;
                self.agree(id, path, "", &folder())?;
                Ok(Done)
            }
            Action::Show { .. } => unreachable!("done many at a time"),
            Action::Download { .. }
            | Action::Bring { .. }
            | Action::UploadNew { .. }
            | Action::UploadEdit { .. }
            | Action::MakeRemoteFolder { .. } => {
                unreachable!("transfers run side by side")
            }
            Action::MoveLocal { id, to } => {
                let base = self.store.base()?;
                let Some(from) = base.path_of.get(id) else {
                    return Ok(Changed);
                };
                self.rename(from, to)
            }
            Action::KeepBoth { path } => {
                let to = self.conflict_name(path, now)?;
                self.rename(path, &to)
            }
            // Never planned.
            Action::Free { .. } => Ok(Outcome::Changed),
            // The user's version is moved to the trash, never deleted.
            Action::SetAside { path } => {
                let _turn = self.turn()?;
                if !now
                    .local
                    .entries
                    .get(path)
                    .is_some_and(|e| self.untouched(path, e))
                {
                    return Ok(Changed);
                }
                self.put_away(path, &now.local.entries[path])?;
                Ok(Done)
            }
            Action::MoveRemote { id, to } => {
                let base = self.store.base()?;
                let (Some(from), Some(home)) =
                    (base.path_of.get(id), self.folder_id(parent(to))?)
                else {
                    return Ok(Changed);
                };
                if !self.exists(to)
                    || self.exists(from)
                    || !self.unchanged_on_drive(&now.mirror[id])?
                {
                    return Ok(Changed);
                }
                let f = match self.remote.move_to(id, &home, name(to)) {
                    // Somebody has just made something with this name there.
                    Err(RemoteError::AlreadyExists) => return Ok(Changed),
                    r => r?,
                };
                self.step()?;
                self.store.put_remote(&f)?;
                self.store.move_base(from, to)?;
                Ok(Done)
            }
            Action::TrashLocal { id, path } => {
                let turn = self.turn()?;
                let safe = match now.local.entries.get(path) {
                    Some(e) if e.is_dir => empty(&self.full(path))?,
                    Some(e) => self.untouched(path, e),
                    None => false,
                };
                if !safe {
                    return Ok(Changed);
                }
                self.put_away(path, &now.local.entries[path])?;
                drop(turn);
                self.step()?;
                self.store.forget(id)?;
                Ok(Done)
            }
            Action::TrashRemote { id, path } => {
                let known = &now.mirror[id];
                if self.exists(path) && now.local.entries.get(path).is_none()
                    || !self.unchanged_on_drive(known)?
                {
                    return Ok(Changed);
                }
                // Drive would throw away the content with the folder. Something
                // new may have appeared in it.
                if known.kind == crate::remote::Kind::Folder
                    && self.remote.has_children(id)?
                {
                    return Ok(Changed);
                }
                let f = match self.remote.trash(id) {
                    Err(RemoteError::Changed) => return Ok(Changed),
                    r => r?,
                };
                self.step()?;
                self.store.put_remote(&f)?;
                self.store.forget(id)?;
                Ok(Done)
            }
        }
    }

    /// Moves something to GoSync's own trash. A mark is worth nothing there.
    fn put_away(&self, path: &str, seen: &LocalEntry) -> Result<()> {
        let from = self.full(path);
        if seen.away.is_some() {
            fs::remove_file(from)?
        } else {
            fs::rename(from, self.trash_name(path)?)?
        }
        Ok(())
    }

    /// Makes marks for files that are only on Drive, and records them.
    fn show(
        &mut self,
        all: &[Action],
        now: &Now,
    ) -> Result<Vec<Result<Outcome>>> {
        let (mut results, mut made) = (vec![], vec![]);
        for a in all {
            let Action::Show { id, path } = a else {
                unreachable!("only marks")
            };
            self.step()?;
            results.push(self.make_mark(id, path, now).map(|m| match m {
                Some(entry) => {
                    made.push(entry);
                    Done
                }
                None => Changed,
            }))
        }
        // First the marks have to be on the disk, then the record. After a
        // power cut a mark that is recorded but not there would look as if the
        // user had deleted the file.
        let dirs: HashSet<&str> =
            made.iter().map(|b| parent(&b.path)).collect();
        for d in dirs {
            on_disk(&self.full(d))?
        }
        self.step()?;
        self.store.agree_all(&made)?;
        Ok(results)
    }

    /// Makes one mark, or puts it in the place of an older mark. Never in the
    /// place of anything else. Returns what is to be recorded.
    fn make_mark(
        &mut self,
        id: &str,
        path: &str,
        now: &Now,
    ) -> Result<Option<BaseEntry>> {
        let known = &now.mirror[id];
        let mark = Mark {
            id: id.into(),
            md5: known.md5.clone().unwrap_or_default(),
            size: known.size,
            modified_ms: known.modified_ms,
        };
        let to = self.full(path);
        let turn = self.turn()?;
        // The folder may have been moved or deleted meanwhile.
        if !self.full(parent(path)).is_dir() {
            return Ok(None);
        }
        match now.local.entries.get(path) {
            None => match mark.write(&to) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    return Ok(None)
                }
                r => r?,
            },
            Some(e) if e.away.is_some() => {
                let tmp = self.root.join(OWN_DIR).join("tmp").join("mark");
                match fs::remove_file(&tmp) {
                    Err(e) if e.kind() != io::ErrorKind::NotFound => {
                        return Err(e.into())
                    }
                    _ => {}
                }
                mark.write(&tmp)?;
                if !self.untouched(path, e) {
                    return Ok(None);
                }
                fs::rename(&tmp, &to)?
            }
            Some(_) => return Ok(None),
        }
        drop(turn);
        let e = mark.entry();
        Ok(Some(BaseEntry {
            id: id.into(),
            path: path.into(),
            is_dir: false,
            md5: mark.md5,
            strong: String::new(),
            size: e.size,
            mtime_ns: e.mtime_ns,
            checked_ns: e.checked_ns,
        }))
    }

    /// Where the content of a mark is. Usually that is the file it names, also
    /// in Drive's trash. None: Drive does not have this content any more.
    fn source(
        &mut self,
        e: &LocalEntry,
        now: &Now,
    ) -> Result<Option<RemoteFile>> {
        let good = |f: &RemoteFile| {
            f.has_version(&e.md5, e.mtime_ns.div_euclid(1_000_000))
        };
        match self.remote.get(e.away.as_deref().unwrap_or_default()) {
            Ok(f) if good(&f) => return Ok(Some(f)),
            Ok(_) | Err(RemoteError::NotFound) => {}
            Err(e) => return Err(e.into()),
        }
        let mut twins: Vec<_> =
            now.mirror.values().filter(|f| good(f)).cloned().collect();
        twins.sort_by(|a, b| (a.trashed, &a.id).cmp(&(b.trashed, &b.id)));
        for f in twins {
            match self.remote.get(&f.id) {
                Ok(f) if good(&f) => return Ok(Some(f)),
                Ok(_) | Err(RemoteError::NotFound) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(None)
    }

    /// The ID for something new on Drive. It is recorded first: if the answer
    /// to the request gets lost, the retry finds the same item.
    fn reserve(&mut self, path: &str) -> Result<String> {
        if let Some(id) = self.store.pending_create(path)? {
            return Ok(id);
        }
        let id = self.remote.new_id()?;
        self.store.set_pending_create(path, &id)?;
        Ok(id)
    }

    /// Made earlier. Let the planner compare it like any other item.
    fn made_before(&mut self, s: &Post) -> Result<Outcome> {
        let home = s.home.as_deref().unwrap_or_default();
        let f = self.remote.made(&s.id, home, name(&s.path));
        self.store.clear_pending_create(&s.path)?;
        self.store.put_remote(&f?)?;
        Ok(Changed)
    }

    /// Compares Drive's checksum with the file that was sent. What Drive has is
    /// in the record already, so if it is something else, the file here counts
    /// as edited and is sent again.
    fn arrived(
        &self,
        path: &str,
        seen: &LocalEntry,
        f: &RemoteFile,
    ) -> Outcome {
        // A file that was edited meanwhile differs for a good reason.
        if f.md5.as_ref().is_some_and(|m| !sum::same(m, &seen.md5))
            && self.untouched(path, seen)
        {
            Damaged
        } else {
            Done
        }
    }

    /// Removes what is left of downloads that nobody wants any more.
    fn sweep(&self, todo: &VecDeque<Action>, now: &Now) -> Result<()> {
        let wanted: HashSet<String> = todo
            .iter()
            .filter_map(|a| match a {
                Action::Download { id, .. } => Some(part_name(
                    id,
                    now.mirror[id].md5.as_deref().unwrap_or_default(),
                )),
                Action::Bring { path } => {
                    let e = &now.local.entries[path];
                    Some(part_name(e.away.as_deref()?, &e.md5))
                }
                _ => None,
            })
            .collect();
        for old in fs::read_dir(self.root.join(OWN_DIR).join("tmp"))?.flatten()
        {
            if old.file_name().to_str().is_none_or(|n| !wanted.contains(n)) {
                let _ = fs::remove_file(old.path());
            }
        }
        Ok(())
    }

    /// The checks before a transfer. None if something is not as planned.
    fn prepare(
        &mut self,
        a: &Action,
        now: &Now,
        pool: &Pool,
    ) -> Result<Option<Job>> {
        self.step()?;
        let (id, path) = match a {
            Action::Download { path, .. } | Action::Bring { path } => {
                let known = if let Action::Download { id, .. } = a {
                    now.mirror[id].clone()
                } else {
                    let seen = &now.local.entries[path];
                    if !self.untouched(path, seen) {
                        return Ok(None);
                    }
                    match self.source(seen, now)? {
                        Some(f) => f,
                        // It has another version now, or was deleted for good.
                        // So there is nothing left that this could stand for.
                        // First the record: nobody has deleted the file that
                        // was at this path before.
                        None => {
                            if let Some(b) = now.base.by_path.get(path) {
                                self.store.forget(&b.id)?
                            }
                            self.step()?;
                            // Asking Drive took a while.
                            let _turn = self.turn()?;
                            if self.untouched(path, seen) {
                                fs::remove_file(self.full(path))?
                            }
                            return Ok(None);
                        }
                    }
                };
                let id = &known.id;
                let md5 = known.md5.clone().unwrap_or_default();
                let tmp = self
                    .root
                    .join(OWN_DIR)
                    .join("tmp")
                    .join(part_name(id, &md5));
                let have = fs::metadata(&tmp).map_or(0, |m| m.len());
                // Room that the running ones still need.
                let promised: u64 = pool
                    .active
                    .iter()
                    .filter(|r| matches!(r.job, Job::Fetch(_)))
                    .map(|r| r.size.saturating_sub(r.t.moved.load(Relaxed)))
                    .sum();
                let need = known
                    .size
                    .saturating_sub(have)
                    .saturating_add(promised)
                    .saturating_add(self.options.keep_free);
                if fs4::available_space(&self.root)? < need {
                    return Err(RemoteError::Other(
                        "not enough free space on this disk".into(),
                    )
                    .into());
                }
                let seen = now.local.entries.get(path).cloned();
                return Ok(Some(Job::Fetch(Arc::new(Fetch {
                    known,
                    path: path.clone(),
                    md5,
                    tmp,
                    have,
                    seen,
                    record: matches!(a, Action::Download { .. }),
                }))));
            }
            Action::UploadEdit { id, path } => (Some(id), path),
            Action::UploadNew { path } | Action::MakeRemoteFolder { path } => {
                (None, path)
            }
            _ => unreachable!("not a transfer"),
        };
        let seen = now.local.entries[path].clone();
        if !(if seen.is_dir {
            self.full(path).is_dir()
        } else {
            // The planner never sends a mark. It has no content to send.
            seen.away.is_none() && self.untouched(path, &seen)
        }) {
            return Ok(None);
        }
        // An edit goes to the known file, if nobody changed it on Drive
        // meanwhile. Something new gets its ID here and now.
        let (id, home) = match id {
            Some(id) if self.unchanged_on_drive(&now.mirror[id])? => {
                self.store.set_pending_edit(id, &seen.md5, &seen.strong)?;
                (id.clone(), None)
            }
            Some(_) => return Ok(None),
            None => {
                let Some(home) = self.folder_id(parent(path))? else {
                    return Ok(None);
                };
                let id = self.reserve(path)?;
                self.step()?;
                (id, Some(home))
            }
        };
        // Nothing may come between these checks and the upload.
        Ok(Some(Job::Post(Arc::new(Post {
            id,
            path: path.clone(),
            file: self.full(path),
            number: local::number(&self.full(path)),
            home,
            seen,
        }))))
    }

    /// Nobody wants a file on Drive that was deleted here before all of it was
    /// sent. The system keeps the content for as long as we read it, so the
    /// upload itself does not notice. A file that only has another name goes on.
    fn stop_if_deleted(&self, r: &mut Running) {
        let Job::Post(s) = &r.job else { return };
        let Some(number) = s.number.filter(|_| !r.over) else {
            return;
        };
        if self.exists(&s.path) || r.moved.is_some_and(|t| t.elapsed() < SEARCH)
        {
            return;
        }
        if local::has_number(&self.root, number) {
            r.moved = Some(Instant::now())
        } else {
            r.over = true;
            r.t.cancel.store(true, Relaxed)
        }
    }

    /// Finishes a transfer: the record, and the file in its place.
    fn arrange(&mut self, job: &Job, got: Got) -> Result<Outcome> {
        match (job, got) {
            (Job::Fetch(f), Got::Fetched(sums)) => self.put_in_place(f, &sums),
            (Job::Post(s), Got::Sent(answer)) => {
                let f = match answer {
                    Err(RemoteError::AlreadyExists) if s.home.is_some() => {
                        return self.made_before(s)
                    }
                    Err(RemoteError::Changed) => return Ok(Changed),
                    r => r?,
                };
                self.step()?;
                self.store.put_remote(&f)?;
                // Not every drive lets us choose the ID.
                self.agree(
                    &f.id,
                    &s.path,
                    f.md5.as_deref().unwrap_or(""),
                    &if s.seen.is_dir {
                        folder()
                    } else {
                        recheck(&s.seen)
                    },
                )?;
                Ok(self.arrived(&s.path, &s.seen, &f))
            }
            _ => unreachable!("an upload is no download"),
        }
    }

    /// Swaps a complete download in for the real file.
    fn put_in_place(&mut self, job: &Fetch, found: &Sums) -> Result<Outcome> {
        let Fetch {
            known,
            path,
            md5,
            tmp,
            have,
            seen,
            record,
        } = job;
        if found.sum != sum::plain(md5) {
            fs::remove_file(tmp)?;
            // After a power cut the first part may be damaged: once more, from
            // the start.
            if *have > 0 || !self.unchanged_on_drive(known)? {
                return Ok(Changed);
            }
            return Err(
                RemoteError::Other("the download was damaged".into()).into()
            );
        }
        let m = fs::metadata(tmp)?;
        let mut entry = LocalEntry {
            is_dir: false,
            md5: md5.clone(),
            strong: found.strong.clone(),
            size: m.len(),
            mtime_ns: local::mtime_ns(&m),
            checked_ns: local::now_ns(),
            away: None,
        };
        self.step()?;
        let turn = self.turn()?;
        // The folder may have been moved or deleted meanwhile.
        if !self.full(parent(path)).is_dir() {
            return Ok(Changed);
        }
        match seen {
            Some(seen) if self.untouched(path, seen) => {
                fs::rename(tmp, self.full(path))?
            }
            Some(_) => return Ok(Changed),
            None if !rename_new(tmp, &self.full(path))? => return Ok(Changed),
            None => {}
        }
        drop(turn);
        // The new name counts as a change, but it was ours. UFS moves that
        // time once more a moment later. Then the file is read once again: a
        // tolerance could hide a real change.
        entry.checked_ns = local::now_ns();
        self.step()?;
        if *record {
            self.agree(&known.id, path, md5, &entry)?
        }
        Ok(Done)
    }

    /// Renames locally, never over something else.
    fn rename(&mut self, from: &str, to: &str) -> Result<Outcome> {
        let turn = self.turn()?;
        if !self.exists(from) || self.exists(to) {
            return Ok(Changed);
        }
        self.store.set_pending_rename(from, to)?;
        self.step()?;
        if !rename_new(&self.full(from), &self.full(to))? {
            self.store.clear_pending_rename()?;
            return Ok(Changed);
        }
        drop(turn);
        on_disk(&self.full(parent(to)))?;
        on_disk(&self.full(parent(from)))?;
        self.step()?;
        self.store.move_base(from, to)?;
        Ok(Done)
    }

    /// A free name for the local copy, like "Letter (conflict
    /// 2026-12-24).docx".
    fn conflict_name(&self, path: &str, now: &Now) -> Result<String> {
        let old = name(path);
        let (stem, ext) = match old.rfind('.') {
            Some(i) if i > 0 => old.split_at(i),
            _ => (old, ""),
        };
        let day = today();
        for n in 1.. {
            let nth = if n == 1 {
                String::new()
            } else {
                format!(" {n}")
            };
            let to = join(
                parent(path),
                &format!("{stem} (conflict {day}{nth}){ext}"),
            );
            if !self.exists(&to)
                && !now.view.by_path.contains_key(&to)
                && !now.base.by_path.contains_key(&to)
            {
                return Ok(to);
            }
        }
        unreachable!()
    }

    /// Where a file goes in GoSync's own trash: a folder for each day, with the
    /// same path below it. A second file with that path gets the folder "day
    /// 2".
    fn trash_name(&self, path: &str) -> Result<PathBuf> {
        let trash = self.root.join(OWN_DIR).join("trash");
        for n in 1.. {
            let day = if n == 1 {
                today()
            } else {
                format!("{} {n}", today())
            };
            let to = full(&trash.join(day), path);
            match fs::create_dir_all(to.parent().unwrap_or(&trash)) {
                Ok(()) if fs::symlink_metadata(&to).is_err() => return Ok(to),
                Ok(()) => {}
                // An earlier file has the name of a folder needed now.
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::AlreadyExists
                            | io::ErrorKind::NotADirectory
                    ) => {}
                Err(e) => return Err(e.into()),
            }
        }
        unreachable!()
    }
}

/// Waits until a file, or the names in a folder, are on the disk. Some systems
/// do that only much later on their own, but the record is there at once. After
/// a power cut in between, a file that is recorded but not there would look as
/// if the user had deleted it.
fn on_disk(path: &Path) -> io::Result<()> {
    #[cfg(any(feature = "pretend", debug_assertions))]
    ON_DISK.with_borrow_mut(|all| all.push(path.into()));
    if cfg!(unix) {
        match File::open(path).and_then(|f| f.sync_all()) {
            // Moved or deleted just now, or not ours to read. The next pass
            // sees to it.
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
                ) => {}
            r => r?,
        }
    }
    Ok(())
}

#[cfg(any(feature = "pretend", debug_assertions))]
thread_local! {
    /// What this thread has waited for, for tests.
    pub static ON_DISK: std::cell::RefCell<Vec<PathBuf>> =
        const { std::cell::RefCell::new(vec![]) };
}

/// Renames, but never replaces a file, even one that appears at the last
/// moment. Returns false if the name is taken.
fn rename_new(from: &Path, to: &Path) -> io::Result<bool> {
    if fs::symlink_metadata(to).is_ok() {
        return Ok(false);
    }
    // A plain rename replaces files on Unix. A hard link never does. Folders
    // are safe: they cannot replace a file, or a folder with something in it.
    if cfg!(unix) && !from.is_dir() {
        match fs::hard_link(from, to) {
            Ok(()) => return fs::remove_file(from).map(|_| true),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                return Ok(false)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(e),
            Err(_) => {} // no hard links here, for example on a USB stick
        }
    }
    match fs::rename(from, to) {
        Err(_) if from.exists() && to.exists() => Ok(false),
        r => r.map(|_| true),
    }
}

/// Two names for one file: a rename that was cut off half way.
#[cfg(unix)]
fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (fs::symlink_metadata(a), fs::symlink_metadata(b)) {
        (Ok(a), Ok(b)) => {
            !a.is_dir() && (a.dev(), a.ino()) == (b.dev(), b.ino())
        }
        _ => false,
    }
}

#[cfg(not(unix))]
fn same_file(_: &Path, _: &Path) -> bool {
    false
}

/// What the base says about folders: they have no content of their own.
fn folder() -> LocalEntry {
    LocalEntry {
        is_dir: true,
        md5: String::new(),
        strong: String::new(),
        size: 0,
        mtime_ns: 0,
        checked_ns: 0,
        away: None,
    }
}

/// After an upload the file may have changed while it was being read, so its
/// content is read once more in the next round instead of being trusted.
fn recheck(e: &LocalEntry) -> LocalEntry {
    LocalEntry {
        checked_ns: 0,
        ..e.clone()
    }
}

/// Whether a folder has nothing in it but files that are never synced.
fn empty(dir: &Path) -> io::Result<bool> {
    for e in fs::read_dir(dir)? {
        if !e?.file_name().to_str().is_some_and(local::ignored) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Today's date (UTC) as YYYY-MM-DD.
fn today() -> String {
    // Days since 1970 to a calendar date, by Howard Hinnant's algorithm. It
    // counts in eras of 400 years, with March as the first month.
    let z = local::now_ns() / 86_400_000_000_000 + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (
        doy - (153 * mp + 2) / 5 + 1,
        if mp < 10 { mp + 3 } else { mp - 9 },
    );
    format!("{:04}-{m:02}-{d:02}", yoe + era * 400 + (m <= 2) as i64)
}
