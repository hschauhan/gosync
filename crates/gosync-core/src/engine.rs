//! Carrying out the plan. Every step checks that nothing changed since the
//! plan was made, and can be interrupted at any point without losing a file.

use crate::local::{
    self, full, join, name, parent, Local, LocalEntry, OWN_DIR,
};
use crate::plan::{plan, Action, NameRules, RemoteView};
use crate::remote::{Remote, RemoteError, RemoteFile};
use crate::store::{Base, BaseEntry, Store};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};
use std::{fmt, io};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    /// IDs of Drive folders that are not synced. Copies already here stay.
    pub excluded: HashSet<String>,
    /// Downloads stop when the disk would have less than this many bytes left.
    pub keep_free: u64,
}

/// What to do with deletions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

/// Passed to `Engine::progress` before every step.
#[derive(Clone, Debug)]
pub struct Progress {
    pub done: usize,
    /// Can grow: new work may turn up on the way.
    pub total: usize,
    pub next: Action,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            mode: Mode::DownloadOnly,
            names: NameRules::default(),
            delete_limit: 10,
            deletes: Deletes::Ask,
            excluded: HashSet::new(),
            keep_free: 500_000_000,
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
}

/// How a single step ended.
enum Outcome {
    Done,
    Changed,
}

use Outcome::{Changed, Done};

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
    /// Checksums of files that are not in the base yet.
    cache: local::HashCache,
    /// Called before every step; returning false stops the pass safely.
    pub progress: Option<Box<dyn FnMut(Progress) -> bool + Send>>,
    /// Tests return true to stop at a step, as a crash would.
    pub crash: Option<Box<dyn FnMut() -> bool + Send>>,
}

/// Both sides and the base, all read at one moment. Plans are made from this.
struct Now {
    base: Base,
    mirror: HashMap<String, RemoteFile>,
    view: RemoteView,
    local: Local,
}

impl<R: Remote> Engine<R> {
    /// Opens the record. Nothing is synced before `sync` is called.
    pub fn new(
        remote: R,
        record: &Path,
        folder: &Path,
        options: Options,
    ) -> Result<Self> {
        Ok(Engine {
            remote,
            options,
            store: Store::open(record)?,
            root: folder.to_path_buf(),
            root_id: String::new(),
            cache: HashMap::new(),
            progress: None,
            crash: None,
        })
    }

    /// Before the first pass only: where the files go.
    pub fn set_folder(&mut self, folder: &Path) {
        self.root = folder.to_path_buf();
    }

    /// One complete pass. Stops early only when offline or when it is unsafe to
    /// go on.
    pub fn sync(&mut self) -> Result<Report> {
        self.check_folder()?;
        self.finish_rename()?;
        self.fetch()?;
        let mut report = Report::default();
        let mut skip: HashSet<String> = HashSet::new();
        let mut changed: HashMap<String, u32> = HashMap::new();
        let mut deleted = 0;
        for _ in 0..10_000 {
            let now = self.look()?;
            let plan = plan(
                &now.base,
                &now.mirror,
                &now.view,
                &now.local,
                &self.root_id,
            );
            let total = plan.deletions + deleted;
            let too_many = self.options.deletes == Deletes::Ask
                && total > self.options.delete_limit
                && total * 5 > now.base.by_path.len() + deleted;
            report.held.clear();
            report.not_sent = 0;

            let mut todo = vec![];
            let mut later = 0;
            for phase in plan.phases {
                // Only the first phase with something to do runs now. The later
                // ones are planned again once it is done.
                let current = todo.is_empty();
                for a in phase {
                    let a = match a {
                        Action::TrashLocal { id, path }
                        | Action::TrashRemote { id, path }
                            if self.options.deletes == Deletes::Restore =>
                        {
                            Action::Forget { id, path }
                        }
                        a => a,
                    };
                    if a.changes_remote()
                        && self.options.mode == Mode::DownloadOnly
                    {
                        report.not_sent += 1;
                    } else if a.deletes() && too_many {
                        report.held.push(a);
                    } else if !skip.contains(&format!("{a:?}")) {
                        if current {
                            todo.push(a)
                        } else {
                            later += 1
                        }
                    }
                }
            }
            if todo.is_empty() && !too_many && report.failed.is_empty() {
                todo.extend(
                    plan.untangle.filter(|a| !skip.contains(&format!("{a:?}"))),
                );
            }
            // Nothing left to do: the pass is complete.
            if todo.is_empty() {
                report.issues = now.view.issues.clone();
                report.issues.extend(
                    now.local
                        .unreadable
                        .iter()
                        .map(|(p, why)| format!("{p}: {why}")),
                );
                return Ok(report);
            }
            let planned = todo.len();
            for (i, a) in todo.into_iter().enumerate() {
                if let Some(tell) = &mut self.progress {
                    let done = report.done.len();
                    if !tell(Progress {
                        done,
                        total: done + planned - i + later,
                        next: a.clone(),
                    }) {
                        return Err(SyncError::Stopped);
                    }
                }
                match self.run(&a, &now) {
                    Ok(Done) => {
                        deleted += a.deletes() as usize;
                        report.done.push(a);
                    }
                    Ok(Changed) => {
                        let key = format!("{a:?}");
                        let n = changed.entry(key.clone()).or_default();
                        *n += 1;
                        if *n > 3 {
                            skip.insert(key);
                            report.failed.push((
                                a,
                                "keeps changing, will try again later".into(),
                            ));
                        }
                    }
                    Err(SyncError::Remote(RemoteError::Stopped)) => {
                        return Err(SyncError::Stopped)
                    }
                    Err(
                        e @ (SyncError::Interrupted
                        | SyncError::Record(_)
                        | SyncError::Remote(
                            RemoteError::Offline | RemoteError::SignedOut,
                        )),
                    ) => return Err(e),
                    Err(e) => {
                        skip.insert(format!("{a:?}"));
                        report.failed.push((a, e.to_string()));
                    }
                }
            }
        }
        Ok(report)
    }

    /// A place where the tests can pretend a crash.
    fn step(&mut self) -> Result<()> {
        if self.crash.as_mut().is_some_and(|f| f()) {
            return Err(SyncError::Interrupted);
        }
        Ok(())
    }

    /// An unmounted disk looks like an empty folder. The marker tells them
    /// apart.
    fn check_folder(&mut self) -> Result<()> {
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
            &HashSet::new(),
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

    /// Brings the record of Drive up to date. Normally that is a short list of
    /// changes; the first time, or if the token is too old, it is the full
    /// list.
    fn fetch(&mut self) -> Result<()> {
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

    /// Reads the record and scans the local folder.
    fn look(&mut self) -> Result<Now> {
        let base = self.store.base()?;
        let mirror = self.store.remote()?;
        let view = RemoteView::build(
            &mirror,
            &self.root_id,
            &base,
            self.options.names,
            &self.options.excluded,
        );
        let local = local::scan(&self.root, &base, &mut self.cache)?;
        // Files that had to be read again but are the same as before: remember
        // that, so the next scan can trust their size and time.
        self.store.confirm(base.by_path.values().filter_map(|b| {
            let e = local.entries.get(&b.path)?;
            (!e.is_dir
                && !b.is_dir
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
        fs::symlink_metadata(self.full(path)).is_ok_and(|m| {
            m.is_file()
                && m.len() == seen.size
                && local::mtime_ns(&m) == seen.mtime_ns
        })
    }

    /// Asks Drive whether an item is still as we know it.
    fn unchanged_on_drive(&mut self, known: &RemoteFile) -> Result<bool> {
        match self.remote.get(&known.id) {
            Ok(f) => {
                // The time alone does not count: Google changes it without a
                // new version.
                let same = RemoteFile {
                    modified_ms: known.modified_ms,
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
        Ok(self.store.agree(&BaseEntry {
            id: id.into(),
            path: path.into(),
            is_dir: e.is_dir,
            md5: md5.into(),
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
            Action::MakeRemoteFolder { path } => self.create(path, None),
            Action::UploadNew { path } => {
                self.create(path, Some(&now.local.entries[path]))
            }
            Action::UploadEdit { id, path } => {
                let seen = &now.local.entries[path];
                if !self.untouched(path, seen)
                    || !self.unchanged_on_drive(&now.mirror[id])?
                {
                    return Ok(Changed);
                }
                let f = self.remote.update_file(id, &self.full(path))?;
                self.step()?;
                self.store.put_remote(&f)?;
                self.agree(
                    id,
                    path,
                    f.md5.as_deref().unwrap_or(""),
                    &recheck(seen),
                )?;
                Ok(Done)
            }
            Action::Download { id, path } => self.download(id, path, now),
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
                let f = self.remote.move_to(id, &home, name(to))?;
                self.step()?;
                self.store.put_remote(&f)?;
                self.store.move_base(from, to)?;
                Ok(Done)
            }
            Action::TrashLocal { id, path } => {
                let safe = match now.local.entries.get(path) {
                    Some(e) if e.is_dir => empty(&self.full(path))?,
                    Some(e) => self.untouched(path, e),
                    None => false,
                };
                if !safe {
                    return Ok(Changed);
                }
                let to = self.trash_name(path)?;
                fs::rename(self.full(path), to)?;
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
                let f = self.remote.trash(id)?;
                self.step()?;
                self.store.put_remote(&f)?;
                self.store.forget(id)?;
                Ok(Done)
            }
        }
    }

    /// Creates a file (or a folder, if `seen` is None) on Drive. The ID is
    /// recorded first: if the answer gets lost, the retry finds the same file.
    fn create(
        &mut self,
        path: &str,
        seen: Option<&LocalEntry>,
    ) -> Result<Outcome> {
        let Some(home) = self.folder_id(parent(path))? else {
            return Ok(Changed);
        };
        match seen {
            Some(e) if !self.untouched(path, e) => return Ok(Changed),
            None if !self.full(path).is_dir() => return Ok(Changed),
            _ => {}
        }
        let id = match self.store.pending_create(path)? {
            Some(id) => id,
            None => {
                let id = self.remote.new_id()?;
                self.store.set_pending_create(path, &id)?;
                id
            }
        };
        self.step()?;
        let made = match seen {
            Some(_) => self.remote.create_file(
                &id,
                &home,
                name(path),
                &self.full(path),
            ),
            None => self.remote.create_folder(&id, &home, name(path)),
        };
        let f = match made {
            Err(RemoteError::AlreadyExists) => {
                // Made earlier. Let the planner compare it like any other file.
                let f = self.remote.get(&id);
                self.store.clear_pending_create(path)?;
                self.store.put_remote(&f?)?;
                return Ok(Changed);
            }
            r => r?,
        };
        self.step()?;
        self.store.put_remote(&f)?;
        let e = seen.map_or_else(folder, recheck);
        self.agree(&id, path, f.md5.as_deref().unwrap_or(""), &e)?;
        Ok(Done)
    }

    /// Downloads beside the real file and swaps it in only once it is complete.
    fn download(&mut self, id: &str, path: &str, now: &Now) -> Result<Outcome> {
        let known = &now.mirror[id];
        if fs4::available_space(&self.root)?
            < known.size.saturating_add(self.options.keep_free)
        {
            return Err(RemoteError::Other(
                "not enough free space on this disk".into(),
            )
            .into());
        }
        let tmp = self.root.join(OWN_DIR).join("tmp").join("download");
        self.step()?;
        {
            let mut f = File::create(&tmp)?;
            self.remote.download(id, &mut f)?;
            // The local file gets the time it has on Drive.
            f.set_modified(
                UNIX_EPOCH
                    + Duration::from_millis(known.modified_ms.max(0) as u64),
            )?;
            f.sync_all()?;
        }
        let md5 = local::hash_file(&tmp)?;
        if Some(&md5) != known.md5.as_ref() {
            fs::remove_file(&tmp)?;
            if !self.unchanged_on_drive(known)? {
                return Ok(Changed);
            }
            return Err(
                RemoteError::Other("the download was damaged".into()).into()
            );
        }
        let m = fs::metadata(&tmp)?;
        let entry = LocalEntry {
            is_dir: false,
            md5: md5.clone(),
            size: m.len(),
            mtime_ns: local::mtime_ns(&m),
            checked_ns: local::now_ns(),
        };
        self.step()?;
        match now.local.entries.get(path) {
            Some(seen) if self.untouched(path, seen) => {
                fs::rename(&tmp, self.full(path))?
            }
            Some(_) => return Ok(Changed),
            None if !rename_new(&tmp, &self.full(path))? => return Ok(Changed),
            None => {}
        }
        self.step()?;
        self.agree(id, path, &md5, &entry)?;
        Ok(Done)
    }

    /// Renames locally, never over something else.
    fn rename(&mut self, from: &str, to: &str) -> Result<Outcome> {
        if !self.exists(from) || self.exists(to) {
            return Ok(Changed);
        }
        self.store.set_pending_rename(from, to)?;
        self.step()?;
        if !rename_new(&self.full(from), &self.full(to))? {
            self.store.clear_pending_rename()?;
            return Ok(Changed);
        }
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
            a.is_file() && (a.dev(), a.ino()) == (b.dev(), b.ino())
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
        size: 0,
        mtime_ns: 0,
        checked_ns: 0,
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
