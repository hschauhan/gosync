// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What programs can do in the shown folder, without the part that talks to
//! the system. Every call works on the hidden folder at once: nothing is kept
//! back that could get lost.

use crate::arrive::{read_at, Source, Way};
use crate::echo::{Found, Names};
use crate::opened::{day, Day, Opened};
use gosync_core::engine::part_name;
use gosync_core::local::{Mark, OWN_DIR};
use gosync_core::sum::fits;
use gosync_core::turn::Turn;
use std::collections::{HashMap, VecDeque};
use std::ffi::{CString, OsStr, OsString};
use std::fs::{self, File, Metadata};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{
    DirBuilderExt, DirEntryExt, FileExt, MetadataExt, OpenOptionsExt,
    PermissionsExt,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The number of the top folder.
pub const TOP: u64 = 1;

/// The beginnings of so many files are kept in memory.
const LOOKED_AT: usize = 64;

/// Unfinished downloads are kept so long, to go on with them.
const PARTS_KEPT: Duration = Duration::from_secs(7 * 24 * 3600);

/// Downloads leave so much free on the disk.
const KEEP_FREE: u64 = 500 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum What {
    Folder,
    File,
    Link,
}

/// What the system wants to know about a file.
#[derive(Clone, Debug)]
pub struct Attr {
    pub ino: u64,
    pub what: What,
    pub size: u64,
    pub blocks: u64,
    pub accessed: SystemTime,
    pub modified: SystemTime,
    pub changed: SystemTime,
    pub mode: u32,
    pub links: u32,
    pub uid: u32,
    pub gid: u32,
}

/// Changes to what `Attr` says. None: stays as it is.
#[derive(Clone, Copy, Debug, Default)]
pub struct Change {
    pub size: Option<u64>,
    pub mode: Option<u32>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    pub accessed: Option<SystemTime>,
    pub modified: Option<SystemTime>,
}

/// What became of a file whose space should be freed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Freed {
    /// Only on Drive now. The file has so many bytes.
    Yes(u64),
    /// It was only on Drive already.
    Already,
    /// A program has it open.
    Open,
    /// It is not what Drive has, or it changed a moment ago.
    Changed,
    /// Drive does not have this version, or has it in the trash.
    NotOnDrive,
    /// It is a program. Drive does not keep that right.
    Program,
}

/// Which file is behind a name.
#[derive(Clone, Debug)]
enum Who {
    Mark(Mark),
    /// Disk and number.
    Real(u64, u64),
}

impl PartialEq for Who {
    /// The engine renews a mark when only the time has changed on Drive. That
    /// is still the same file, and whoever has it open can go on.
    fn eq(&self, other: &Who) -> bool {
        match (self, other) {
            (Who::Mark(a), Who::Mark(b)) => same(a, b),
            (Who::Real(d, i), Who::Real(e, j)) => (d, i) == (e, j),
            _ => false,
        }
    }
}

/// Whether two marks stand for the same content.
fn same(a: &Mark, b: &Mark) -> bool {
    (&a.id, &a.md5) == (&b.id, &b.md5)
}

/// Something the system knows by its number.
struct Node {
    /// None: deleted, but maybe still open.
    path: Option<PathBuf>,
    who: Who,
    /// How often its number was given out and not yet given back.
    known: u64,
}

#[derive(Default)]
struct Nodes {
    all: HashMap<u64, Node>,
    by_path: HashMap<PathBuf, u64>,
    last: u64,
}

/// A file that a program has opened.
struct Handle {
    ino: u64,
    /// None as long as the content is not here.
    file: Mutex<Option<Arc<File>>>,
    /// Where it comes from, if it was not here at first.
    way: Option<Arc<Way>>,
    /// A file manager has it open.
    manager: bool,
}

/// Hears that a folder was looked into, or that a file came or went.
type News = Box<dyn Fn() + Send + Sync>;

/// Rings when something may have changed behind the shown folder.
type Bell = SyncSender<()>;

/// So often a file is looked at, if the system moves its times meanwhile.
const LOOKS: usize = 5;

/// So many folders are remembered: about what is on the screen.
const LISTED: usize = 8;

/// `near` looks at so many files in every folder first, and only then at the
/// rest of the large ones.
const FIRST: usize = 1000;

/// Whether files are on this computer. Both for a folder that has some of each,
/// none for an empty one. Empty files in a folder do not count: they are always
/// here, for there is nothing to download.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Near {
    pub here: bool,
    pub away: bool,
}

struct Inner {
    root: PathBuf,
    source: Box<dyn Source>,
    nodes: Mutex<Nodes>,
    open: Mutex<HashMap<u64, Arc<Handle>>>,
    ways: Mutex<HashMap<(String, String), Weak<Way>>>,
    /// So that a second look at a file does not ask Drive again.
    looked_at: Mutex<VecDeque<Arc<Way>>>,
    next: AtomicU64,
    keep_free: u64,
    /// See `free_nothing`.
    no_free: AtomicBool,
    opened: Mutex<Opened>,
    /// The folders that programs looked into last, the newest first.
    listed: Mutex<VecDeque<PathBuf>>,
    news: OnceLock<News>,
    bell: OnceLock<Bell>,
    /// Only one program may show this folder.
    _only: File,
}

/// The shown folder.
#[derive(Clone)]
pub struct Tree(Arc<Inner>);

/// The same, but it does not keep the folder from ending.
#[derive(Clone, Default)]
pub struct WeakTree(Weak<Inner>);

impl WeakTree {
    pub fn get(&self) -> Option<Tree> {
        self.0.upgrade().map(Tree)
    }
}

fn err<T>(code: i32) -> io::Result<T> {
    Err(io::Error::from_raw_os_error(code))
}

/// An answer about a time before or after 1970.
fn time(s: i64, ns: i64) -> SystemTime {
    let t = if s < 0 {
        UNIX_EPOCH.checked_sub(Duration::from_secs(s.unsigned_abs()))
    } else {
        UNIX_EPOCH.checked_add(Duration::from_secs(s as u64))
    };
    t.unwrap_or(UNIX_EPOCH) + Duration::from_nanos(ns.max(0) as u64)
}

/// Tests can go into the future with this.
#[cfg(any(test, feature = "pretend"))]
pub static DAYS_AHEAD: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(0);

fn today() -> Day {
    let today = day(SystemTime::now());
    #[cfg(any(test, feature = "pretend"))]
    let today = today + DAYS_AHEAD.load(Relaxed);
    today
}

/// File managers take the shown folder for a disk of its own, and make a trash
/// at its top. What they put there would be moved on Drive too. Without one,
/// they offer to delete the file, or use the trash of the user.
fn no_trash(path: &Path) -> io::Result<()> {
    let name = path.as_os_str().as_bytes();
    if name == b".Trash" || name.starts_with(b".Trash-") {
        return err(libc::EPERM);
    }
    Ok(())
}

impl Near {
    /// Looks at the disk only if the answer can change something.
    fn add(&mut self, at: &Path, kind: fs::FileType) {
        if kind.is_file() && !self.here {
            self.here = fs::symlink_metadata(at).is_ok_and(|m| m.len() > 0)
        } else if kind.is_symlink() && !self.away {
            self.away = Mark::read(at).is_some()
        }
    }
}

fn who(m: &Metadata) -> Who {
    Who::Real(m.dev(), m.ino())
}

/// Nobody has changed anything. The system sets the time of the last change
/// itself, and no program can set it back.
fn untouched(a: &Metadata, b: &Metadata) -> bool {
    let time = |m: &Metadata| (m.ctime(), m.ctime_nsec());
    looks_untouched(a, b) && time(a) == time(b)
}

/// The same, as far as a program can set it.
fn looks_untouched(a: &Metadata, b: &Metadata) -> bool {
    let all = |m: &Metadata| (m.len(), m.mode(), m.mtime(), m.mtime_nsec());
    all(a) == all(b)
}

fn attr(ino: u64, m: &Metadata) -> Attr {
    Attr {
        ino,
        what: if m.is_dir() {
            What::Folder
        } else if m.is_symlink() {
            What::Link
        } else {
            What::File
        },
        size: m.len(),
        blocks: m.blocks(),
        accessed: time(m.atime(), m.atime_nsec()),
        modified: time(m.mtime(), m.mtime_nsec()),
        changed: time(m.ctime(), m.ctime_nsec()),
        mode: m.mode() & 0o7777,
        links: m.nlink() as u32,
        uid: m.uid(),
        gid: m.gid(),
    }
}

/// A file that is only on Drive. `m` is the mark itself.
fn attr_away(ino: u64, mark: &Mark, m: &Metadata) -> Attr {
    let ms = mark.modified_ms;
    let at = time(
        ms.div_euclid(1000),
        ms.rem_euclid(1000).saturating_mul(1_000_000),
    );
    Attr {
        what: What::File,
        size: mark.size,
        // It takes no space. But a file with a size and without any block
        // counts as one big hole for some backup programs, and they would save
        // zeros without reading it.
        blocks: mark.size.min(1),
        accessed: at,
        modified: at,
        mode: 0o644,
        links: 1,
        ..attr(ino, m)
    }
}

impl Nodes {
    /// The number for what is at this path. A new one if somebody has the file
    /// open that was there before, for they still mean that one.
    fn number(
        &mut self,
        path: &Path,
        who: Who,
        busy: impl Fn(u64) -> bool,
    ) -> u64 {
        if path.as_os_str().is_empty() {
            return TOP;
        }
        if let Some(ino) = self.by_path.get(path).copied() {
            let node = self.all.get_mut(&ino).unwrap();
            if node.who == who || !busy(ino) {
                node.who = who;
                return ino;
            }
            node.path = None;
        }
        self.last += 1;
        let ino = self.last;
        self.by_path.insert(path.into(), ino);
        self.all.insert(
            ino,
            Node {
                path: Some(path.into()),
                who,
                known: 0,
            },
        );
        ino
    }

    fn deleted(&mut self, path: &Path) {
        if let Some(ino) = self.by_path.remove(path) {
            self.all.get_mut(&ino).unwrap().path = None
        }
    }

    /// Everything below it moves along.
    fn renamed(&mut self, from: &Path, to: &Path) {
        self.deleted(to);
        let moved: Vec<PathBuf> = self
            .by_path
            .keys()
            .filter(|p| p.starts_with(from))
            .cloned()
            .collect();
        for old in moved {
            let ino = self.by_path.remove(&old).unwrap();
            let rest = old.strip_prefix(from).unwrap();
            let new = if rest.as_os_str().is_empty() {
                to.to_path_buf()
            } else {
                to.join(rest)
            };
            self.all.get_mut(&ino).unwrap().path = Some(new.clone());
            self.by_path.insert(new, ino);
        }
    }
}

impl Tree {
    /// `root` is the hidden folder.
    pub fn new(root: &Path, source: Box<dyn Source>) -> io::Result<Tree> {
        let parts = root.join(OWN_DIR).join("open");
        fs::create_dir_all(&parts)?;
        let only = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .open(root.join(OWN_DIR).join("shown"))?;
        only.try_lock().map_err(|_| {
            io::Error::new(
                io::ErrorKind::AddrInUse,
                "another program shows this folder already",
            )
        })?;
        for old in fs::read_dir(&parts)?.flatten() {
            let kept = old
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|t| t.elapsed().is_ok_and(|e| e < PARTS_KEPT));
            if !kept {
                fs::remove_file(old.path())?
            }
        }
        let m = fs::metadata(root)?;
        let top = Node {
            path: Some(PathBuf::new()),
            who: who(&m),
            known: 1,
        };
        let nodes = Nodes {
            all: HashMap::from([(TOP, top)]),
            by_path: HashMap::new(),
            last: TOP,
        };
        Ok(Tree(Arc::new(Inner {
            root: root.into(),
            source,
            nodes: Mutex::new(nodes),
            open: Mutex::default(),
            ways: Mutex::default(),
            looked_at: Mutex::default(),
            next: AtomicU64::new(1),
            keep_free: if cfg!(any(test, debug_assertions)) {
                0
            } else {
                KEEP_FREE
            },
            no_free: AtomicBool::new(false),
            opened: Mutex::new(Opened::new(
                root.join(OWN_DIR).join("opened"),
                today(),
            )),
            listed: Mutex::default(),
            news: OnceLock::new(),
            bell: OnceLock::new(),
            _only: only,
        })))
    }

    fn full(&self, path: &Path) -> PathBuf {
        self.0.root.join(path)
    }

    /// Where something is now, below the hidden folder.
    pub(crate) fn path(&self, ino: u64) -> io::Result<PathBuf> {
        let nodes = self.0.nodes.lock().unwrap();
        match nodes.all.get(&ino).and_then(|n| n.path.clone()) {
            Some(p) => Ok(p),
            None => err(libc::ENOENT),
        }
    }

    /// The path for a name in a folder. GoSync's own folder is not shown, and
    /// nobody can make another one.
    fn child(&self, up: u64, name: &OsStr) -> io::Result<PathBuf> {
        let b = name.as_bytes();
        if b.is_empty() || b == b"." || b == b".." || b.contains(&b'/') {
            return err(libc::EINVAL);
        }
        if up == TOP && name == OWN_DIR {
            return err(libc::EPERM);
        }
        Ok(self.path(up)?.join(name))
    }

    /// What is at a path right now.
    fn see(&self, path: &Path) -> io::Result<(Who, Metadata)> {
        let full = self.full(path);
        let m = fs::symlink_metadata(&full)?;
        Ok(match m.is_symlink().then(|| Mark::read(&full)).flatten() {
            Some(mark) => (Who::Mark(mark), m),
            None => (who(&m), m),
        })
    }

    fn describe(ino: u64, who: &Who, m: &Metadata) -> Attr {
        match who {
            Who::Mark(mark) => attr_away(ino, mark, m),
            Who::Real(..) => attr(ino, m),
        }
    }

    fn handle(&self, fh: u64) -> io::Result<Arc<Handle>> {
        match self.0.open.lock().unwrap().get(&fh) {
            Some(h) => Ok(h.clone()),
            None => err(libc::EBADF),
        }
    }

    /// All handles of one file.
    fn handles(&self, ino: u64) -> Vec<Arc<Handle>> {
        let open = self.0.open.lock().unwrap();
        open.values().filter(|h| h.ino == ino).cloned().collect()
    }

    /// The number and the attributes of what is at a path.
    fn number(&self, path: &Path, known: u64) -> io::Result<Attr> {
        let (who, m) = self.see(path)?;
        let mut nodes = self.0.nodes.lock().unwrap();
        let ino = nodes.number(path, who.clone(), |ino| {
            self.0.open.lock().unwrap().values().any(|h| h.ino == ino)
        });
        nodes.all.get_mut(&ino).unwrap().known += known;
        Ok(Self::describe(ino, &who, &m))
    }

    /// Finds a name in a folder. The system keeps the number until `forget`.
    pub fn lookup(&self, up: u64, name: &OsStr) -> io::Result<Attr> {
        if up == TOP && name == OWN_DIR {
            return err(libc::ENOENT);
        }
        self.number(&self.child(up, name)?, 1)
    }

    /// The system does not need a number any more.
    pub fn forget(&self, ino: u64, times: u64) {
        let mut nodes = self.0.nodes.lock().unwrap();
        let Some(n) = nodes.all.get_mut(&ino) else {
            return;
        };
        n.known = n.known.saturating_sub(times);
        if n.known > 0 || ino == TOP {
            return;
        }
        if let Some(p) = nodes.all.remove(&ino).unwrap().path {
            nodes.by_path.remove(&p);
        }
    }

    pub fn attr(&self, ino: u64) -> io::Result<Attr> {
        let open = self.handles(ino);
        let there = self.path(ino).and_then(|p| self.see(&p));
        if let Ok((now, m)) = there {
            let mut nodes = self.0.nodes.lock().unwrap();
            let known = nodes.all.get(&ino).is_some_and(|n| n.who == now);
            if known || open.is_empty() {
                if let Some(n) = nodes.all.get_mut(&ino) {
                    n.who = now.clone()
                }
                return Ok(Self::describe(ino, &now, &m));
            }
        }
        // It was deleted or replaced, but somebody has it open.
        for h in &open {
            if let Some(f) = &*h.file.lock().unwrap() {
                return Ok(attr(ino, &f.metadata()?));
            }
        }
        match open.iter().find_map(|h| h.way.as_ref()) {
            Some(w) => {
                let m = fs::metadata(&self.0.root)?;
                Ok(attr_away(ino, &w.mark, &m))
            }
            None => err(libc::ENOENT),
        }
    }

    /// Whether the content of this file would have to come from Drive.
    pub fn is_away(&self, ino: u64) -> bool {
        self.path(ino)
            .and_then(|p| self.see(&p))
            .is_ok_and(|(w, _)| matches!(w, Who::Mark(_)))
    }

    pub fn weak(&self) -> WeakTree {
        WeakTree(Arc::downgrade(&self.0))
    }

    /// Who hears about news. Only the first one counts.
    pub fn on_news(&self, tell: News) {
        let _ = self.0.news.set(tell);
    }

    fn news(&self) {
        if let Some(tell) = self.0.news.get() {
            tell()
        }
    }

    /// To be called after the engine has done something to the files, so that
    /// open file managers hear of it.
    pub fn changed(&self) {
        if let Some(bell) = self.0.bell.get() {
            // If it is full, then it rings already.
            let _ = bell.try_send(());
        }
    }

    pub(crate) fn on_change(&self) -> Receiver<()> {
        let (bell, rings) = sync_channel(1);
        let _ = self.0.bell.set(bell);
        rings
    }

    /// The folders that programs looked into last, the newest first.
    pub fn listed(&self) -> Vec<PathBuf> {
        self.0.listed.lock().unwrap().iter().cloned().collect()
    }

    fn note_list(&self, path: &Path) {
        let mut all = self.0.listed.lock().unwrap();
        let known = all.iter().position(|p| p == path);
        if known == Some(0) {
            return;
        }
        if let Some(i) = known {
            all.remove(i);
        }
        all.push_front(path.into());
        all.truncate(LISTED);
        drop(all);
        self.news()
    }

    /// What is in this folder, and whether that is on this computer. It looks
    /// at `most` files, and leaves out the large folders it did not get
    /// through.
    pub fn near(
        &self,
        dir: &Path,
        most: &mut usize,
    ) -> io::Result<Vec<(OsString, Near)>> {
        let (mut out, mut large) = (vec![], vec![]);
        for e in fs::read_dir(self.full(dir))? {
            let e = e?;
            let (name, kind) = (e.file_name(), e.file_type()?);
            if dir == Path::new("") && name == OWN_DIR {
                continue;
            }
            let mut near = Near::default();
            if !kind.is_dir() {
                near.add(&e.path(), kind);
                // An empty file has nothing around it that could say more.
                near.here |= kind.is_file();
                out.push((name, near));
                continue;
            }
            let mut first = FIRST.min(*most);
            *most -= first;
            let whole = self.look(e.path(), &mut near, &mut first)?;
            *most += first;
            if whole {
                out.push((name, near))
            } else {
                large.push((name, e.path()))
            }
        }
        for (name, at) in large {
            let mut near = Near::default();
            if self.look(at, &mut near, most)? {
                out.push((name, near))
            }
        }
        Ok(out)
    }

    /// The same for one file or folder. None: there is too much in it.
    pub fn near_one(&self, path: &Path, mut most: usize) -> Option<Near> {
        let full = self.full(path);
        let kind = fs::symlink_metadata(&full).ok()?.file_type();
        let mut near = Near::default();
        if !kind.is_dir() {
            near.add(&full, kind);
            return Some(near);
        }
        let whole = self.look(full, &mut near, &mut most).ok()?;
        (whole || near.here).then_some(near)
    }

    /// False: there is too much in it.
    fn look(
        &self,
        dir: PathBuf,
        near: &mut Near,
        most: &mut usize,
    ) -> io::Result<bool> {
        let mut todo = vec![dir];
        while let Some(dir) = todo.pop() {
            for e in fs::read_dir(dir)? {
                if near.here && near.away {
                    return Ok(true);
                }
                if *most == 0 {
                    return Ok(false);
                }
                *most -= 1;
                let e = e?;
                let kind = e.file_type()?;
                if kind.is_dir() {
                    todo.push(e.path())
                } else {
                    near.add(&e.path(), kind)
                }
            }
        }
        Ok(true)
    }

    /// The names in a folder.
    pub fn list(&self, ino: u64) -> io::Result<Vec<(OsString, What)>> {
        let path = self.path(ino)?;
        let names = self.names(&path)?;
        self.note_list(&path);
        Ok(names.into_iter().map(|(n, f)| (n, f.0)).collect())
    }

    /// The same with the numbers of the files on the disk.
    pub(crate) fn names(&self, path: &Path) -> io::Result<Names> {
        let mut out = Names::new();
        for e in fs::read_dir(self.full(path))? {
            let e = e?;
            let name = e.file_name();
            if path.as_os_str().is_empty() && name == OWN_DIR {
                continue;
            }
            let kind = e.file_type()?;
            let what = if kind.is_dir() {
                What::Folder
            } else if kind.is_symlink() && Mark::read(&e.path()).is_none() {
                What::Link
            } else {
                What::File
            };
            out.insert(name, (what, e.ino()));
        }
        Ok(out)
    }

    /// The same for one name.
    pub(crate) fn found(&self, path: &Path) -> Option<Found> {
        let (who, m) = self.see(path).ok()?;
        let what = match who {
            Who::Mark(_) => What::File,
            _ => attr(0, &m).what,
        };
        Some((what, m.ino()))
    }

    /// When something came to a folder or went from it.
    pub(crate) fn time(&self, path: &Path) -> Option<SystemTime> {
        let m = fs::symlink_metadata(self.full(path)).ok()?;
        m.is_dir().then(|| m.modified().ok())?
    }

    /// The content of a mark, shared by everybody who wants it.
    fn way(&self, mark: &Mark) -> Arc<Way> {
        let mut ways = self.0.ways.lock().unwrap();
        let key = (mark.id.clone(), mark.md5.clone());
        if let Some(w) = ways.get(&key).and_then(Weak::upgrade) {
            return w;
        }
        ways.retain(|_, w| w.strong_count() > 0);
        let w = Arc::new(Way::new(mark.clone()));
        ways.insert(key, Arc::downgrade(&w));
        w
    }

    fn add(
        &self,
        ino: u64,
        file: Option<Arc<File>>,
        way: Option<Arc<Way>>,
        manager: bool,
    ) -> u64 {
        let fh = self.0.next.fetch_add(1, Relaxed);
        let file = Mutex::new(file);
        let handle = Arc::new(Handle {
            ino,
            file,
            way,
            manager,
        });
        self.0.open.lock().unwrap().insert(fh, handle);
        fh
    }

    /// Opens what is really here.
    fn open_here(&self, path: &Path, write: bool) -> io::Result<File> {
        let at = self.full(path);
        let open = |r: bool, w: bool| {
            File::options()
                .read(r)
                .write(w)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&at)
        };
        match open(true, write) {
            // May be written, but not read.
            Err(e) if write && e.kind() == io::ErrorKind::PermissionDenied => {
                open(false, true)
            }
            r => r,
        }
    }

    /// Opens a file. This never waits for Drive.
    pub fn open(&self, ino: u64, write: bool) -> io::Result<u64> {
        self.open_for(ino, write, false)
    }

    /// The same. What a file manager only reads, stays on Drive if it is small.
    pub fn open_for(
        &self,
        ino: u64,
        write: bool,
        manager: bool,
    ) -> io::Result<u64> {
        // Nobody may replace the file between the look and the opening.
        let _turn = Turn::take(&self.0.root)?;
        let path = self.path(ino)?;
        let (now, m) = self.see(&path)?;
        {
            let busy = !self.handles(ino).is_empty();
            let mut nodes = self.0.nodes.lock().unwrap();
            let Some(n) = nodes.all.get_mut(&ino) else {
                return err(libc::ENOENT);
            };
            if n.who != now && busy {
                // The system has to look up the name once more.
                return err(libc::ESTALE);
            }
            n.who = now.clone()
        }
        match now {
            Who::Mark(mark) => {
                let way = Some(self.way(&mark));
                Ok(self.add(ino, None, way, manager))
            }
            _ if m.is_dir() => err(libc::EISDIR),
            _ if !m.is_file() => err(libc::ELOOP),
            _ => {
                let f = self.open_here(&path, write)?;
                self.used(&f);
                Ok(self.add(ino, Some(Arc::new(f)), None, manager))
            }
        }
    }

    /// Makes a file and opens it.
    pub fn create(
        &self,
        up: u64,
        name: &OsStr,
        mode: u32,
        new: bool,
    ) -> io::Result<(Attr, u64)> {
        let path = self.child(up, name)?;
        let made = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(mode & 0o777)
            .open(self.full(&path));
        match made {
            Ok(f) => {
                let a = self.number(&path, 1)?;
                let fh = self.add(a.ino, Some(Arc::new(f)), None, false);
                Ok((a, fh))
            }
            // It came from Drive a moment ago.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && !new => {
                let a = self.number(&path, 1)?;
                match self.open(a.ino, true) {
                    Ok(fh) => Ok((a, fh)),
                    Err(e) => {
                        self.forget(a.ino, 1);
                        Err(e)
                    }
                }
            }
            Err(e) => Err(e),
        }
    }

    /// Whether a read or a write may have to wait for Drive.
    pub fn waits(&self, fh: u64) -> bool {
        self.handle(fh)
            .is_ok_and(|h| h.file.lock().unwrap().is_none())
    }

    /// Whether this change may have to wait for Drive.
    pub fn change_waits(&self, ino: u64, c: &Change) -> bool {
        c.size.is_some_and(|s| s > 0) && self.is_away(ino)
    }

    pub fn read(&self, fh: u64, from: u64, len: u64) -> io::Result<Vec<u8>> {
        let h = self.handle(fh)?;
        let here = h.file.lock().unwrap().clone();
        match (here, &h.way) {
            (Some(f), _) => read_at(&f, from, len),
            (None, Some(way)) => {
                if way.only_a_look(from, len, h.manager) {
                    self.remember(way)
                } else {
                    self.begin(way)
                }
                way.read(&*self.0.source, from, len)
            }
            (None, None) => err(libc::EBADF),
        }
    }

    pub fn write(&self, fh: u64, from: u64, data: &[u8]) -> io::Result<()> {
        let h = self.handle(fh)?;
        self.content(&h)?.write_all_at(data, from)
    }

    pub fn sync(&self, fh: u64) -> io::Result<()> {
        // Without a file nothing was written.
        match &*self.handle(fh)?.file.lock().unwrap() {
            Some(f) => f.sync_all(),
            None => Ok(()),
        }
    }

    /// A program has closed the file.
    pub fn close(&self, fh: u64) {
        let mut open = self.0.open.lock().unwrap();
        let Some(h) = open.remove(&fh) else { return };
        // It may have been open for months.
        if let Some(f) = &*h.file.lock().unwrap() {
            self.used(f)
        }
        if let Some(way) = &h.way {
            let used = |o: &Arc<Handle>| {
                o.way.as_ref().is_some_and(|w| Arc::ptr_eq(w, way))
            };
            if !open.values().any(used) {
                way.rest()
            }
        }
    }

    /// Keeps the beginning of this file for a while.
    fn remember(&self, way: &Arc<Way>) {
        let mut all = self.0.looked_at.lock().unwrap();
        all.retain(|w| !Arc::ptr_eq(w, way));
        all.push_back(way.clone());
        if all.len() > LOOKED_AT {
            all.pop_front();
        }
    }

    /// The file behind a handle, for writing. Gets all of it first.
    fn content(&self, h: &Handle) -> io::Result<Arc<File>> {
        if let Some(f) = &*h.file.lock().unwrap() {
            return Ok(f.clone());
        }
        let Some(way) = &h.way else {
            return err(libc::EBADF);
        };
        self.begin(way);
        way.wait()?;
        if h.file.lock().unwrap().is_none() {
            self.brought(h.ino, &way.mark)?
        }
        match &*h.file.lock().unwrap() {
            Some(f) => Ok(f.clone()),
            // Drive has a newer version, or the file was deleted. What is
            // written now would be lost, so say so.
            None => err(libc::ESTALE),
        }
    }

    /// Begins to get the whole file, if nobody has yet.
    fn begin(&self, way: &Arc<Way>) {
        if !way.begin() {
            return;
        }
        let (tree, way) = (self.clone(), way.clone());
        std::thread::spawn(move || {
            let end = tree.get(&way);
            way.finish(&end);
        });
    }

    /// Gets the whole file and puts it in the place of its mark.
    fn get(&self, way: &Way) -> io::Result<Arc<File>> {
        let me = Who::Mark(way.mark.clone());
        let path = {
            let nodes = self.0.nodes.lock().unwrap();
            let mut all = nodes.all.values().filter(|n| n.who == me);
            all.find_map(|n| n.path.clone()).unwrap_or_default()
        };
        let source = &self.0.source;
        let moved = source.begins(&path, &way.mark);
        let done = self.get_and_place(way, &moved);
        let here = done.as_ref().is_ok_and(|d| d.1);
        source.ends(&path, &way.mark, here);
        done.map(|d| d.0)
    }

    /// The file, and whether its mark was still there.
    fn get_and_place(
        &self,
        way: &Way,
        moved: &AtomicU64,
    ) -> io::Result<(Arc<File>, bool)> {
        let mark = &way.mark;
        let parts = self.0.root.join(OWN_DIR).join("open");
        let part = parts.join(part_name(&mark.id, &mark.md5));
        let mut f = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&part)?;
        let mut have = f.metadata()?.len();
        if have > mark.size {
            f.set_len(0)?;
            have = 0
        }
        let need = (mark.size - have).saturating_add(self.0.keep_free);
        if fs4::available_space(&parts)? < need {
            return err(libc::ENOSPC);
        }
        // A power cut may have damaged what is left from another time.
        if have == 0 {
            way.grows(Arc::new(f.try_clone()?))
        } else {
            way.goes_on()
        }
        if have < mark.size {
            moved.store(have, Relaxed);
            let tell = |n| {
                moved.store(n, Relaxed);
                way.arrived(n)
            };
            self.0.source.whole(mark, &mut f, &tell)?
        }
        f.set_modified(time(
            mark.modified_ms.div_euclid(1000),
            mark.modified_ms.rem_euclid(1000) * 1_000_000,
        ))?;
        f.sync_all()?;
        if f.metadata()?.len() != mark.size || !fits(&part, &mark.md5)? {
            fs::remove_file(&part)?;
            return err(libc::EIO);
        }
        let f = Arc::new(f);
        let here = self.place(&part, mark, &f)?;
        if !here {
            // Whoever reads it can go on until they close it.
            fs::remove_file(&part)?
        }
        Ok((f, here))
    }

    /// Puts a file in the place of its mark, wherever that is now. False if
    /// the mark is gone, or stands for another version by now.
    fn place(
        &self,
        part: &Path,
        mark: &Mark,
        file: &Arc<File>,
    ) -> io::Result<bool> {
        let _turn = Turn::take(&self.0.root)?;
        let mut nodes = self.0.nodes.lock().unwrap();
        // The file may be edited from now on. Whoever opens such a mark later
        // must not get this one.
        let key = (mark.id.clone(), mark.md5.clone());
        self.0.ways.lock().unwrap().remove(&key);
        let me = Who::Mark(mark.clone());
        let here = nodes.all.iter().find_map(|(ino, n)| {
            let path = n.path.as_ref().filter(|_| n.who == me)?;
            let full = self.full(path);
            Mark::read(&full)
                .is_some_and(|m| same(&m, mark))
                .then_some((*ino, full))
        });
        let Some((ino, full)) = here else {
            return Ok(false);
        };
        fs::rename(part, full)?;
        self.now_here(&mut nodes, ino, file)
    }

    /// From now on this is the file behind a number, also for those who have
    /// it open already.
    fn now_here(
        &self,
        nodes: &mut Nodes,
        ino: u64,
        file: &Arc<File>,
    ) -> io::Result<bool> {
        nodes.all.get_mut(&ino).unwrap().who = who(&file.metadata()?);
        for h in self.handles(ino) {
            let mut f = h.file.lock().unwrap();
            if f.is_none() {
                *f = Some(file.clone())
            }
        }
        self.news();
        self.changed();
        Ok(true)
    }

    /// Makes a file empty that was only a mark a moment ago. Nothing has to
    /// come from Drive for that.
    fn empty(&self, ino: u64) -> io::Result<()> {
        let n = self.0.next.fetch_add(1, Relaxed);
        let parts = self.0.root.join(OWN_DIR).join("open");
        let new = parts.join(format!("empty-{n}"));
        let _turn = Turn::take(&self.0.root)?;
        let mut nodes = self.0.nodes.lock().unwrap();
        let Some(path) = nodes.all.get(&ino).and_then(|n| n.path.clone())
        else {
            return err(libc::ENOENT);
        };
        let f = match self.see(&path)?.0 {
            Who::Mark(_) => {
                let f = File::options()
                    .read(true)
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .open(&new)?;
                fs::rename(new, self.full(&path))?;
                f
            }
            // The engine was quicker, and the content is here now.
            Who::Real(..) => {
                let f = self.open_here(&path, true)?;
                f.set_len(0)?;
                f
            }
        };
        self.now_here(&mut nodes, ino, &Arc::new(f))?;
        Ok(())
    }

    /// The engine gets files too. If it has put the content of this mark in its
    /// place, that is the file.
    fn brought(&self, ino: u64, mark: &Mark) -> io::Result<()> {
        let path = self.path(ino)?;
        let (Who::Real(..), m) = self.see(&path)? else {
            return Ok(());
        };
        if !m.is_file() || m.len() != mark.size {
            return Ok(());
        }
        let f = self.open_here(&path, true)?;
        if !fits(&self.full(&path), &mark.md5)? {
            return Ok(());
        }
        let _turn = Turn::take(&self.0.root)?;
        let mut nodes = self.0.nodes.lock().unwrap();
        let here = nodes.all.get(&ino).and_then(|n| n.path.clone());
        if here.as_ref() == Some(&path)
            && self.see(&path)?.0 == who(&f.metadata()?)
        {
            self.now_here(&mut nodes, ino, &Arc::new(f))?;
        }
        Ok(())
    }

    /// Removes the content of a file that Drive has too, and leaves its mark.
    /// In doubt, the file stays. `path` is a file in the hidden folder, and
    /// `mark` says what GoSync knows to be on Drive.
    pub fn free(&self, path: &Path, mark: &Mark) -> io::Result<Freed> {
        for _ in 0..LOOKS {
            if let Some(end) = self.try_to_free(path, mark)? {
                return Ok(end);
            }
        }
        Ok(Freed::Changed)
    }

    /// None: only the time of the last change is another one. UFS sets it when
    /// it writes out a rename, some seconds after that. But it could also be
    /// somebody who has set the date back, so all of it has to be read again.
    fn try_to_free(
        &self,
        path: &Path,
        mark: &Mark,
    ) -> io::Result<Option<Freed>> {
        let before = match self.see(path)? {
            (Who::Mark(_), _) => return Ok(Some(Freed::Already)),
            (_, m) => m,
        };
        if !before.is_file() || before.len() != mark.size {
            return Ok(Some(Freed::Changed));
        }
        if before.mode() & 0o111 != 0 {
            return Ok(Some(Freed::Program));
        }
        if self.is_open(path) {
            return Ok(Some(Freed::Open));
        }
        // What is in it now, and not what was noted at some time.
        if !fits(&self.full(path), &mark.md5)? {
            return Ok(Some(Freed::Changed));
        }
        if !self.0.source.safe(mark)? {
            return Ok(Some(Freed::NotOnDrive));
        }
        let n = self.0.next.fetch_add(1, Relaxed);
        let new = self.0.root.join(OWN_DIR).join("open");
        let new = new.join(format!("mark-{n}"));
        let _ = fs::remove_file(&new);
        // From here on nobody can open, rename or change it.
        let _turn = Turn::take(&self.0.root)?;
        if self.0.no_free.load(Relaxed) {
            return err(libc::ECANCELED);
        }
        let mut nodes = self.0.nodes.lock().unwrap();
        if self.open_at(&nodes, path) {
            return Ok(Some(Freed::Open));
        }
        let (now, m) = self.see(path)?;
        if now != who(&before) || !looks_untouched(&before, &m) {
            return Ok(Some(Freed::Changed));
        }
        if !untouched(&before, &m) {
            return Ok(None);
        }
        mark.write(&new)?;
        if let Err(e) = fs::rename(&new, self.full(path)) {
            let _ = fs::remove_file(&new);
            return Err(e);
        }
        if let Some(ino) = nodes.by_path.get(path).copied() {
            nodes.all.get_mut(&ino).unwrap().who = Who::Mark(mark.clone())
        }
        self.news();
        self.changed();
        Ok(Some(Freed::Yes(mark.size)))
    }

    /// The mark at this path, if the file is only on Drive.
    pub fn away(&self, path: &Path) -> Option<Mark> {
        Mark::read(&self.full(path))
    }

    /// The files that are here, at this path or below it.
    pub fn files(&self, path: &Path) -> io::Result<Vec<PathBuf>> {
        let m = fs::symlink_metadata(self.full(path))?;
        if !m.is_dir() {
            return Ok(m.is_file().then(|| path.into()).into_iter().collect());
        }
        let (mut out, mut todo) = (vec![], vec![path.to_path_buf()]);
        while let Some(dir) = todo.pop() {
            for e in fs::read_dir(self.full(&dir))? {
                let e = e?;
                let (p, kind) = (dir.join(e.file_name()), e.file_type()?);
                if p == Path::new(OWN_DIR) {
                    continue;
                } else if kind.is_dir() {
                    todo.push(p)
                } else if kind.is_file() {
                    out.push(p)
                }
            }
        }
        Ok(out)
    }

    fn used(&self, f: &File) {
        if let Ok(m) = f.metadata() {
            self.0.opened.lock().unwrap().note(m.ino(), today())
        }
    }

    /// Whether this file was neither opened nor changed for so many days.
    pub fn is_unused(&self, path: &Path, days: Day) -> io::Result<bool> {
        let m = fs::symlink_metadata(self.full(path))?;
        // A program cannot set this time, and a new file has it from today.
        let changed = day(time(m.ctime(), m.ctime_nsec()));
        let opened = self.0.opened.lock().unwrap().last(m.ino());
        let last = changed.max(opened);
        Ok(m.is_file()
            && m.len() > 0
            && last.saturating_add(days) <= today()
            && !self.is_open(path))
    }

    /// Bytes that are free on the disk of the hidden folder.
    pub fn free_space(&self) -> io::Result<u64> {
        fs4::available_space(&self.0.root)
    }

    /// While this is on, no file becomes a mark.
    pub fn free_nothing(&self, on: bool) -> io::Result<()> {
        // Whoever is about to do it has finished then.
        let _turn = Turn::take(&self.0.root)?;
        self.0.no_free.store(on, Relaxed);
        Ok(())
    }

    /// Gets a whole file, if it is not here yet, and waits for it. `tell` hears
    /// how many bytes of how many are here, and can end the waiting.
    pub fn fetch(
        &self,
        path: &Path,
        tell: &dyn Fn(u64, u64) -> bool,
    ) -> io::Result<()> {
        let ino = self.number(path, 1)?.ino;
        let done = self.open(ino, false).and_then(|fh| {
            let done = self.fetch_open(fh, tell);
            self.close(fh);
            done
        });
        self.forget(ino, 1);
        done
    }

    fn fetch_open(
        &self,
        fh: u64,
        tell: &dyn Fn(u64, u64) -> bool,
    ) -> io::Result<()> {
        let h = self.handle(fh)?;
        if let Some(way) = &h.way {
            self.begin(way);
            while !way.is_over() {
                if !tell(way.have(), way.mark.size) {
                    return err(libc::ECANCELED);
                }
            }
        }
        self.content(&h).map(|_| ())
    }

    fn is_open(&self, path: &Path) -> bool {
        self.open_at(&self.0.nodes.lock().unwrap(), path)
    }

    fn open_at(&self, nodes: &Nodes, path: &Path) -> bool {
        let ino = nodes.by_path.get(path);
        ino.is_some_and(|ino| !self.handles(*ino).is_empty())
    }

    /// Changes the size, the rights or the times.
    pub fn change(
        &self,
        ino: u64,
        fh: Option<u64>,
        c: &Change,
    ) -> io::Result<Attr> {
        let now = self.attr(ino)?;
        if c.uid.is_some_and(|u| u != now.uid)
            || c.gid.is_some_and(|g| g != now.gid)
        {
            return err(libc::EPERM);
        }
        if let Some(size) = c.size {
            self.resize(ino, fh, size)?
        }
        // A mark has no rights and no time of its own: Drive has the time, and
        // the rights are not synced. Like `cp -p`, nobody needs an error here.
        let Ok(path) = self.path(ino) else {
            return self.attr(ino);
        };
        if let (Who::Real(..), m) = self.see(&path)? {
            let full = self.full(&path);
            // Not if it has these rights already, as when a file manager only
            // has to look again: the file would count as changed.
            let mode = c.mode.map(|n| n & 0o777);
            let mode = mode.filter(|n| *n != m.mode() & 0o777);
            if let (Some(mode), false) = (mode, m.is_symlink()) {
                let mode = fs::Permissions::from_mode(mode);
                fs::set_permissions(&full, mode)?
            }
            // Only the time of the last use: nobody needs that, and the file
            // would count as changed today.
            if c.modified.is_some() {
                set_times(&full, c.accessed, c.modified)?
            }
        }
        self.attr(ino)
    }

    fn resize(&self, ino: u64, fh: Option<u64>, size: u64) -> io::Result<()> {
        if let Some(Ok(h)) = fh.map(|fh| self.handle(fh)) {
            if let Some(f) = h.file.lock().unwrap().clone() {
                return f.set_len(size);
            }
        }
        let path = self.path(ino)?;
        match self.see(&path)?.0 {
            Who::Real(..) => self.open_here(&path, true)?.set_len(size),
            Who::Mark(_) if size == 0 => self.empty(ino),
            Who::Mark(mark) if size == mark.size => Ok(()),
            Who::Mark(_) => {
                let fh = self.open(ino, true)?;
                let done = self
                    .handle(fh)
                    .and_then(|h| self.content(&h))
                    .and_then(|f| f.set_len(size));
                self.close(fh);
                done
            }
        }
    }

    pub fn make_folder(
        &self,
        up: u64,
        name: &OsStr,
        mode: u32,
    ) -> io::Result<Attr> {
        let path = self.child(up, name)?;
        no_trash(&path)?;
        fs::DirBuilder::new()
            .mode(mode & 0o777)
            .create(self.full(&path))?;
        self.number(&path, 1)
    }

    /// An ordinary link. It is not synced, as in every folder of GoSync.
    pub fn make_link(
        &self,
        up: u64,
        name: &OsStr,
        to: &Path,
    ) -> io::Result<Attr> {
        let path = self.child(up, name)?;
        // Nobody may make a mark by hand.
        if to.as_os_str().as_bytes().starts_with(b"gosync-on-drive:") {
            return err(libc::EPERM);
        }
        std::os::unix::fs::symlink(to, self.full(&path))?;
        self.number(&path, 1)
    }

    pub fn read_link(&self, ino: u64) -> io::Result<PathBuf> {
        let path = self.path(ino)?;
        match self.see(&path)?.0 {
            Who::Mark(_) => err(libc::EINVAL),
            _ => fs::read_link(self.full(&path)),
        }
    }

    /// Deletes a file, or an empty folder. What is only on Drive does not have
    /// to come here for that.
    pub fn delete(
        &self,
        up: u64,
        name: &OsStr,
        folder: bool,
    ) -> io::Result<()> {
        let path = self.child(up, name)?;
        let _turn = Turn::take(&self.0.root)?;
        let mut nodes = self.0.nodes.lock().unwrap();
        if folder {
            fs::remove_dir(self.full(&path))?
        } else {
            fs::remove_file(self.full(&path))?
        }
        nodes.deleted(&path);
        Ok(())
    }

    /// Moves or renames. `keep`: not over something else.
    pub fn rename(
        &self,
        from: (u64, &OsStr),
        to: (u64, &OsStr),
        keep: bool,
    ) -> io::Result<()> {
        let from = self.child(from.0, from.1)?;
        let to = self.child(to.0, to.1)?;
        no_trash(&to)?;
        let turn = Turn::take(&self.0.root)?;
        let mut nodes = self.0.nodes.lock().unwrap();
        fs::symlink_metadata(self.full(&from))?;
        if keep && fs::symlink_metadata(self.full(&to)).is_ok() {
            return err(libc::EEXIST);
        }
        if from == to {
            return Ok(());
        }
        turn.count_rename()?;
        fs::rename(self.full(&from), self.full(&to))?;
        nodes.renamed(&from, &to);
        Ok(())
    }

    /// The disk that the hidden folder is on.
    pub fn disk(&self) -> io::Result<libc::statvfs> {
        let path = CString::new(self.0.root.as_os_str().as_bytes())?;
        let mut s = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        // SAFETY: the path ends with a zero, and `s` is large enough.
        if unsafe { libc::statvfs(path.as_ptr(), s.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the call has filled it.
        Ok(unsafe { s.assume_init() })
    }
}

fn set_times(
    path: &Path,
    accessed: Option<SystemTime>,
    modified: Option<SystemTime>,
) -> io::Result<()> {
    let spec = |t: Option<SystemTime>| {
        let Some(t) = t else {
            return libc::timespec {
                tv_sec: 0,
                tv_nsec: libc::UTIME_OMIT,
            };
        };
        let ns = match t.duration_since(UNIX_EPOCH) {
            Ok(d) => d.as_nanos() as i128,
            Err(e) => -(e.duration().as_nanos() as i128),
        };
        libc::timespec {
            tv_sec: ns.div_euclid(1_000_000_000) as libc::time_t,
            tv_nsec: ns.rem_euclid(1_000_000_000) as _,
        }
    };
    let times = [spec(accessed), spec(modified)];
    let path = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: the path ends with a zero, and there are two times.
    let r = unsafe {
        libc::utimensat(
            libc::AT_FDCWD,
            path.as_ptr(),
            times.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if r != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
