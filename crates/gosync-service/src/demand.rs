// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Files on demand, switched on and off.
//!
//! The real files move to a hidden folder beside the synced one, which is a
//! rename, and the synced folder shows them. What is on the disk tells which
//! of the two it is, not the settings: so it can go on after a crash at any
//! moment. The hidden folder is there: it is on, or being switched off.
#![cfg(unix)]

use crate::drives::Drive;
use crate::worker::{Row, View, Wake};
use gosync_core::local::{Arrivals, Mark, OWN_DIR};
use gosync_core::{Action, Engine, Remote, RemoteError};
use gosync_folder::opened::Opened;
use gosync_folder::{serve, Source, Tree};
use std::fs::{self, File};
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

/// Connections that are kept for the next file.
const KEPT: usize = 4;

/// Switching off leaves so much free on the disk, as the engine does.
pub const KEEP_FREE: u64 = 500_000_000;

/// The content of files, from the drive in use.
struct Content {
    first: Mutex<Drive>,
    idle: Mutex<Vec<Drive>>,
    /// Breaks off everything. "Stop syncing" does not: files can be opened
    /// then too.
    over: Arc<AtomicBool>,
    seen: Seen,
    /// The hidden folder.
    root: PathBuf,
    arrivals: Arc<Arrivals>,
}

/// Where it is told which files arrive. The view knows the tree, so the tree
/// must not hold the view.
#[derive(Clone, Default)]
pub struct Seen(pub Option<(Weak<Mutex<View>>, Wake)>);

impl Seen {
    fn change(&self, f: impl FnOnce(&mut View)) {
        let Some((view, wake)) = &self.0 else { return };
        let Some(view) = view.upgrade() else { return };
        f(&mut view.lock().unwrap());
        wake()
    }
}

/// A file that was opened, in the words of the engine.
fn arrival(path: &Path, mark: &Mark) -> Action {
    Action::Download {
        id: mark.id.clone(),
        path: path.to_string_lossy().into(),
    }
}

impl Content {
    fn ask<T>(
        &self,
        f: impl FnOnce(&mut Drive) -> Result<T, RemoteError>,
    ) -> io::Result<T> {
        let idle = self.idle.lock().unwrap().pop();
        let mut d = idle.unwrap_or_else(|| {
            self.first.lock().unwrap().another(self.over.clone())
        });
        let answer = f(&mut d);
        let mut idle = self.idle.lock().unwrap();
        if idle.len() < KEPT {
            idle.push(d)
        }
        answer.map_err(|e| {
            io::Error::from_raw_os_error(match e {
                RemoteError::Offline => libc::ENETUNREACH,
                // Another version by now, or deleted.
                RemoteError::NotFound => libc::ESTALE,
                RemoteError::SignedOut => libc::EACCES,
                RemoteError::Busy => libc::EBUSY,
                _ => libc::EIO,
            })
        })
    }
}

impl Source for Content {
    fn piece(&self, mark: &Mark, from: u64, len: u64) -> io::Result<Vec<u8>> {
        self.ask(|d| d.piece(&mark.id, &mark.md5, from, len))
    }

    fn whole(
        &self,
        mark: &Mark,
        to: &mut File,
        tell: &dyn Fn(u64),
    ) -> io::Result<()> {
        self.ask(|d| d.version(&mark.id, &mark.md5, to, &mut |n| tell(n)))
    }

    fn safe(&self, mark: &Mark) -> io::Result<bool> {
        self.ask(|d| match d.get(&mark.id) {
            Ok(f) => Ok(!f.trashed && f.md5.as_ref() == Some(&mark.md5)),
            Err(RemoteError::NotFound) => Ok(false),
            Err(e) => Err(e),
        })
    }

    fn begins(&self, path: &Path, mark: &Mark) -> Arc<AtomicU64> {
        self.arrivals.begins(&self.root.join(path));
        let moved = Arc::new(AtomicU64::new(0));
        let row = Row::new(&arrival(path, mark), mark.size, moved.clone());
        self.seen.change(|v| v.arriving.push(row));
        moved
    }

    fn ends(&self, path: &Path, mark: &Mark, here: bool) {
        self.arrivals.ends(&self.root.join(path), mark, here);
        let what = arrival(path, mark);
        self.seen.change(|v| {
            v.arriving.retain(|r| r.what != what);
            if here {
                v.usage.arrived(&path.to_string_lossy(), mark.size);
                v.log(what)
            }
        })
    }
}

/// Shows a tree in a folder.
pub trait Show: Send {
    /// Whether this computer can do it, or what is missing.
    fn ready(&self) -> Result<(), String>;
    fn show(&self, tree: Tree, at: &Path) -> io::Result<Box<dyn Window>>;
}

/// A folder that is being shown. Dropping it ends that.
pub trait Window: Send {
    fn alive(&self) -> bool;
    /// Ends it, unless a program is using it.
    fn close(&mut self) -> io::Result<()>;
}

/// Through the system.
pub struct Fuse;

struct Served {
    at: PathBuf,
    _session: gosync_folder::serve::Session,
}

impl Show for Fuse {
    fn ready(&self) -> Result<(), String> {
        #[cfg(target_os = "freebsd")]
        {
            let device = Path::new("/dev/fuse").exists();
            if !device || !users_may_mount() {
                return Err("FreeBSD has to allow this once. Run as root:\n  \
                    sysrc kld_list+=fusefs\n  \
                    kldload -n fusefs\n  \
                    echo vfs.usermount=1 >> /etc/sysctl.conf\n  \
                    sysctl vfs.usermount=1"
                    .into());
            }
        }
        #[cfg(target_os = "linux")]
        if !Path::new("/dev/fuse").exists() || helper().is_none() {
            return Err("Files on demand need the package fuse3. Please \
                install it, and try again."
                .into());
        }
        Ok(())
    }

    fn show(&self, tree: Tree, at: &Path) -> io::Result<Box<dyn Window>> {
        let _session = serve::show(tree, at)?;
        let at = at.to_path_buf();
        Ok(Box::new(Served { at, _session }))
    }
}

impl Window for Served {
    fn alive(&self) -> bool {
        is_mounted(&self.at).unwrap_or(false)
    }

    fn close(&mut self) -> io::Result<()> {
        if self.alive() {
            unmount(&self.at, false)?
        }
        Ok(())
    }
}

#[cfg(target_os = "freebsd")]
fn users_may_mount() -> bool {
    let (mut on, mut size) = (0 as libc::c_int, 4);
    // SAFETY: the size belongs to the value that is filled in.
    let r = unsafe {
        libc::sysctlbyname(
            c"vfs.usermount".as_ptr(),
            (&raw mut on).cast(),
            &mut size,
            std::ptr::null(),
            0,
        )
    };
    r == 0 && on == 1
}

/// Users may only unmount with this program.
#[cfg(target_os = "linux")]
fn helper() -> Option<PathBuf> {
    ["fusermount3", "fusermount"].iter().find_map(|name| {
        ["/usr/bin", "/bin", "/usr/local/bin"]
            .iter()
            .map(|dir| Path::new(dir).join(name))
            .find(|p| p.exists())
    })
}

/// `force`: nobody serves it any more, so nobody can lose anything.
fn unmount(at: &Path, force: bool) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    let mut c = {
        let mut c = std::process::Command::new(
            helper().ok_or(io::ErrorKind::NotFound)?,
        );
        c.arg(if force { "-uz" } else { "-u" });
        c
    };
    #[cfg(not(target_os = "linux"))]
    let mut c = {
        let mut c = std::process::Command::new("/sbin/umount");
        if force {
            c.arg("-f");
        }
        c
    };
    let why = match within(c.arg("--").arg(at), PATIENCE)? {
        Some((true, _)) => return Ok(()),
        Some((false, why)) => why,
        None => format!(
            "A program still holds {} from before. GoSync goes on as soon as \
                that program lets go of it, or is closed.",
            at.display()
        ),
    };
    Err(io::Error::new(io::ErrorKind::ResourceBusy, why))
}

/// If a GoSync is killed right after it has begun to show the folder, FreeBSD
/// can wait without end for a program that has opened it at that moment. The
/// worker must not wait with it.
const PATIENCE: Duration = Duration::from_secs(5);

/// Runs a program: whether it worked, and what it said. None if it needs too
/// long. Then it goes on alone.
fn within(
    c: &mut std::process::Command,
    most: Duration,
) -> io::Result<Option<(bool, String)>> {
    use std::process::Stdio;
    let (send, done) = std::sync::mpsc::channel();
    let child = c
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    // It also waits for the end of a late one, whose number would stay taken.
    std::thread::spawn(move || {
        let _ = send.send(child.wait_with_output());
    });
    let Ok(out) = done.recv_timeout(most) else {
        return Ok(None);
    };
    let out = out?;
    let said = String::from_utf8_lossy(&out.stderr).trim().to_string();
    Ok(Some((out.status.success(), said)))
}

/// Whether a file system begins at this folder.
fn is_mounted(at: &Path) -> io::Result<bool> {
    let up = at.parent().ok_or(io::ErrorKind::InvalidInput)?;
    Ok(fs::symlink_metadata(at)?.dev() != fs::metadata(up)?.dev())
}

/// Whether a GoSync has shown something there, says the system. If nobody holds
/// the lock of the tree, that one has crashed.
fn is_ours(at: &Path) -> bool {
    let up = at.parent().and_then(|up| up.canonicalize().ok());
    let (Some(up), Some(name)) = (up, at.file_name()) else {
        return false;
    };
    mounted().contains(&up.join(name))
}

/// The places of all file systems with our name.
#[cfg(target_os = "freebsd")]
fn mounted() -> Vec<PathBuf> {
    use std::ffi::{CStr, OsStr};
    use std::os::unix::ffi::OsStrExt;
    let mut all: Vec<libc::statfs> = vec![];
    loop {
        let size = all.capacity() * std::mem::size_of::<libc::statfs>();
        let to = match size {
            0 => std::ptr::null_mut(),
            _ => all.as_mut_ptr(),
        };
        // Without a wait: a dead one would not answer.
        // SAFETY: the size belongs to the list, and only what was filled in is
        // used.
        let n = unsafe {
            libc::getfsstat(to, size as libc::c_long, libc::MNT_NOWAIT)
        };
        let Ok(n) = usize::try_from(n) else {
            return vec![];
        };
        if n < all.capacity() {
            // SAFETY: the system has filled in so many.
            unsafe { all.set_len(n) };
            break;
        }
        all.reserve(n + 8)
    }
    // SAFETY: the system ends both with a zero.
    let text = |c: &[libc::c_char]| unsafe { CStr::from_ptr(c.as_ptr()) };
    all.iter()
        .filter(|m| {
            text(&m.f_fstypename).to_bytes().starts_with(b"fusefs")
                && text(&m.f_mntfromname).to_bytes() == serve::NAME.as_bytes()
        })
        .map(|m| OsStr::from_bytes(text(&m.f_mntonname).to_bytes()).into())
        .collect()
}

#[cfg(not(target_os = "freebsd"))]
fn mounted() -> Vec<PathBuf> {
    parse(&fs::read("/proc/self/mountinfo").unwrap_or_default())
}

/// Linux writes a space as \040 in this list.
#[cfg(any(test, not(target_os = "freebsd")))]
fn parse(list: &[u8]) -> Vec<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let plain = |s: &[u8]| {
        let (mut out, mut i) = (vec![], 0);
        while i < s.len() {
            let code = s.get(i + 1..i + 4).filter(|_| s[i] == b'\\');
            let code = code.and_then(|c| std::str::from_utf8(c).ok());
            match code.and_then(|c| u8::from_str_radix(c, 8).ok()) {
                Some(c) => {
                    out.push(c);
                    i += 4
                }
                None => {
                    out.push(s[i]);
                    i += 1
                }
            }
        }
        PathBuf::from(std::ffi::OsString::from_vec(out))
    };
    list.split(|b| *b == b'\n')
        .filter_map(|l| {
            let f: Vec<&[u8]> = l.split(|b| *b == b' ').collect();
            let end = f.iter().position(|w| *w == b"-")?;
            let ours = f.get(end + 1)?.starts_with(b"fuse")
                && *f.get(end + 2)? == serve::NAME.as_bytes();
            ours.then(|| plain(f.get(4)?).into())?
        })
        .collect()
}

/// Where the real files are.
pub fn hidden(folder: &Path) -> PathBuf {
    let mut name = std::ffi::OsString::from(".");
    name.push(folder.file_name().unwrap_or_default());
    name.push(".gosync");
    folder.with_file_name(name)
}

/// Whether the real files are in the hidden folder.
pub fn is_moved(folder: &Path) -> bool {
    hidden(folder).is_dir()
}

/// Names on the disk are safe only after this.
fn settle(folder: &Path) -> io::Result<()> {
    File::open(folder.parent().ok_or(io::ErrorKind::InvalidInput)?)?.sync_all()
}

/// While nothing is shown there, nobody should put anything into it.
fn lock(folder: &Path, on: bool) {
    let mode = if on { 0o500 } else { 0o700 };
    let _ = fs::set_permissions(folder, fs::Permissions::from_mode(mode));
}

/// The first step of switching on.
fn move_away(folder: &Path) -> io::Result<()> {
    let to = hidden(folder);
    // A rename could replace an empty folder.
    if fs::symlink_metadata(&to).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} is in the way", to.display()),
        ));
    }
    fs::rename(folder, to)?;
    settle(folder)
}

/// The last step of switching off. This replaces the folder only if there is
/// nothing in it.
fn move_back(folder: &Path) -> io::Result<()> {
    // Nobody notes from now on what is opened.
    Opened::forget(&hidden(folder));
    lock(folder, false);
    let done = fs::rename(hidden(folder), folder);
    if done.is_err() {
        lock(folder, true)
    }
    done?;
    settle(folder)
}

/// An empty folder to show the files in.
fn make_room(folder: &Path) -> io::Result<()> {
    // Several, if it has crashed more than once.
    for _ in 0..10 {
        if !is_ours(folder) {
            break;
        }
        unmount(folder, true)?
    }
    match fs::create_dir(folder) {
        Ok(()) => settle(folder)?,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    if is_mounted(folder)? {
        return Err(io::Error::other(format!(
            "another drive is mounted at {}",
            folder.display()
        )));
    }
    if fs::read_dir(folder)?.next().is_some() {
        return Err(io::Error::other(format!(
            "There are files in {} that do not belong there. Your own ones are \
                safe in {}. Please move the others somewhere else",
            folder.display(),
            hidden(folder).display()
        )));
    }
    Ok(())
}

/// All marks in a folder: where they are, from there on, and their files.
pub fn marks(top: &Path) -> io::Result<Vec<(PathBuf, Mark)>> {
    let (mut out, mut todo) = (vec![], vec![PathBuf::new()]);
    while let Some(dir) = todo.pop() {
        for e in fs::read_dir(top.join(&dir))? {
            let e = e?;
            let (path, kind) = (dir.join(e.file_name()), e.file_type()?);
            if path == Path::new(OWN_DIR) {
                continue;
            } else if kind.is_dir() {
                todo.push(path)
            } else if kind.is_symlink() {
                out.extend(Mark::read(&e.path()).map(|m| (path, m)))
            }
        }
    }
    Ok(out)
}

/// Whether everything has room here. If not, what is missing in bytes.
pub fn room_for_all(folder: &Path) -> io::Result<Result<(), u64>> {
    let top = hidden(folder);
    let need: u64 = marks(&top)?.iter().map(|(_, m)| m.size).sum();
    let free = fs4::available_space(&top)?.saturating_sub(KEEP_FREE);
    Ok(if need > free {
        Err(need - free)
    } else {
        Ok(())
    })
}

struct Shown {
    folder: PathBuf,
    tree: Tree,
    window: Option<Box<dyn Window>>,
    over: Arc<AtomicBool>,
}

impl Drop for Shown {
    fn drop(&mut self) {
        self.over.store(true, Relaxed);
        self.window = None;
        if !is_mounted(&self.folder).unwrap_or(true) && is_moved(&self.folder) {
            lock(&self.folder, true)
        }
    }
}

/// Why the folder cannot be shown.
#[derive(Debug)]
pub enum Trouble {
    /// Everything is as it was before switching on.
    Undone(String),
    /// The files are in the hidden folder, and nothing may be synced now.
    Stuck(String),
}

/// The folder of one worker.
pub struct Demand {
    show: Box<dyn Show>,
    seen: Seen,
    shown: Option<Shown>,
}

impl Demand {
    pub fn new(show: Box<dyn Show>, seen: Seen) -> Demand {
        let shown = None;
        Demand { show, seen, shown }
    }

    pub fn ready(&self) -> Result<(), String> {
        self.show.ready()
    }

    pub fn tree(&self) -> Option<Tree> {
        self.shown.as_ref().map(|s| s.tree.clone())
    }

    /// Before each pass: makes the disk as it should be, and tells the engine
    /// where the files are.
    pub fn arrange(
        &mut self,
        engine: &mut Engine<Drive>,
        folder: &Path,
        want: bool,
    ) -> Result<(), Trouble> {
        let moved = is_moved(folder);
        engine.options.on_demand = want;
        if !moved {
            self.shown = None;
            engine.set_folder(folder);
            engine.options.shown = false;
            if !want {
                return Ok(());
            }
            let undone = |e: String| Trouble::Undone(e);
            self.show.ready().map_err(undone)?;
            // Not an empty folder whose disk is unplugged.
            engine
                .check_folder()
                .map_err(|e| Trouble::Undone(e.to_string()))?;
            move_away(folder).map_err(|e| {
                Trouble::Undone(match e.raw_os_error() {
                    Some(libc::EBUSY | libc::EXDEV) => format!(
                        "{} is a drive of its own. Files on demand need a \
                            normal folder",
                        folder.display()
                    ),
                    _ => format!("{}: {e}", folder.display()),
                })
            })?
        }
        engine.set_folder(&hidden(folder));
        engine.options.shown = true;
        let alive = |s: &Shown| s.window.as_ref().is_some_and(|w| w.alive());
        if self.shown.as_ref().is_some_and(alive) {
            return Ok(());
        }
        self.shown = None;
        match self.open(engine, folder) {
            Ok(s) => {
                self.shown = Some(s);
                Ok(())
            }
            Err(e) if !moved && move_back(folder).is_ok() => {
                engine.set_folder(folder);
                engine.options.shown = false;
                Err(Trouble::Undone(e))
            }
            Err(e) => Err(Trouble::Stuck(e)),
        }
    }

    fn open(
        &self,
        engine: &Engine<Drive>,
        folder: &Path,
    ) -> Result<Shown, String> {
        self.show.ready()?;
        let text = |e: io::Error| e.to_string();
        let over = Arc::new(AtomicBool::new(false));
        let begin = Instant::now();
        let tree = loop {
            let content = Content {
                first: Mutex::new(engine.remote.another(over.clone())),
                idle: Mutex::default(),
                over: over.clone(),
                seen: self.seen.clone(),
                root: hidden(folder),
                arrivals: engine.arrivals.clone(),
            };
            match Tree::new(&hidden(folder), Box::new(content)) {
                // Downloads of the last one need a moment to end.
                Err(e)
                    if e.kind() == io::ErrorKind::AddrInUse
                        && begin.elapsed() < Duration::from_secs(5) =>
                {
                    std::thread::sleep(Duration::from_millis(50))
                }
                t => break t.map_err(text)?,
            }
        };
        // Only now, for nobody else can be showing it.
        make_room(folder).map_err(text)?;
        lock(folder, false);
        let window = self.show.show(tree.clone(), folder).map_err(|e| {
            lock(folder, true);
            format!("{} cannot be shown: {e}", folder.display())
        })?;
        Ok(Shown {
            folder: folder.into(),
            tree,
            window: Some(window),
            over,
        })
    }

    /// After a complete pass without marks: the last step of switching off.
    /// False if a program is using the folder. Then it is tried again later.
    pub fn finish(
        &mut self,
        engine: &mut Engine<Drive>,
        folder: &Path,
        go_on: &dyn Fn() -> bool,
    ) -> Result<bool, String> {
        let Some(s) = &mut self.shown else {
            return Ok(false);
        };
        let text = |e: io::Error| e.to_string();
        // What the engine leaves alone, such as a folder that is not synced.
        let (mut left, mut why) = (0, String::new());
        for (path, _) in marks(&hidden(folder)).map_err(text)? {
            let done = s.tree.fetch(&path, &|_, _| go_on());
            if !go_on() {
                return Ok(false);
            }
            if let Err(e) = done {
                left += 1;
                why = format!("{}: {e}", path.display())
            }
        }
        if left > 0 {
            return Err(format!(
                "Files on demand stay on, because {left} files could not be \
                    downloaded. The last one is {why}"
            ));
        }
        s.tree.free_nothing(true).map_err(text)?;
        let gone = marks(&hidden(folder)).map_err(text)?.is_empty();
        let window = s.window.as_mut();
        if !gone || window.is_some_and(|w| w.close().is_err()) {
            s.tree.free_nothing(false).map_err(text)?;
            return Ok(false);
        }
        self.shown = None;
        move_back(folder).map_err(text)?;
        engine.set_folder(folder);
        engine.options.shown = false;
        Ok(true)
    }
}

/// For tests: shows nothing, but behaves like it.
#[cfg(any(test, feature = "pretend"))]
pub mod pretend {
    use super::*;

    thread_local! {
        /// What goes wrong on this thread.
        pub static BUSY: std::cell::Cell<bool> =
            const { std::cell::Cell::new(false) };
        pub static REFUSED: std::cell::Cell<bool> =
            const { std::cell::Cell::new(false) };
        pub static NOT_ALLOWED: std::cell::Cell<bool> =
            const { std::cell::Cell::new(false) };
    }

    pub struct Nothing;

    impl Show for Nothing {
        fn ready(&self) -> Result<(), String> {
            if NOT_ALLOWED.get() {
                return Err("FreeBSD has to allow this once.".into());
            }
            Ok(())
        }

        fn show(&self, _: Tree, at: &Path) -> io::Result<Box<dyn Window>> {
            // The system wants this too.
            assert_eq!(fs::read_dir(at)?.count(), 0);
            if REFUSED.get() {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            Ok(Box::new(Nothing))
        }
    }

    impl Window for Nothing {
        fn alive(&self) -> bool {
            true
        }

        fn close(&mut self) -> io::Result<()> {
            if BUSY.get() {
                return Err(io::ErrorKind::ResourceBusy.into());
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gosync_core::pretend::Fake;
    use gosync_core::{Deletes, Mode, Options};
    use std::collections::BTreeMap;

    struct World {
        dir: tempfile::TempDir,
        drive: Fake,
    }

    /// As after a start of gosyncd.
    struct Run {
        e: Engine<Drive>,
        d: Demand,
        folder: PathBuf,
    }

    impl World {
        /// Two files and a folder with one more, all of them here.
        fn new() -> World {
            let w = World {
                dir: tempfile::tempdir().unwrap(),
                drive: Fake::default(),
            };
            {
                let mut d = w.drive.d();
                d.add("root", "a.txt", "aaa");
                d.add("root", "b.txt", "bbb");
                let sub = d.mkdir("root", "sub");
                d.add(&sub, "c.txt", "ccc");
            }
            fs::create_dir(w.folder()).unwrap();
            w.run().pass(false).unwrap();
            assert_eq!(w.here(), w.there());
            w
        }

        fn folder(&self) -> PathBuf {
            self.dir.path().join("Google Drive")
        }

        fn run(&self) -> Run {
            let o = Options {
                mode: Mode::TwoWay,
                deletes: Deletes::Allow,
                ..Default::default()
            };
            let record = self.dir.path().join("record.db");
            let drive = Drive::Demo(self.drive.clone());
            Run {
                e: Engine::new(drive, &record, &self.folder(), o).unwrap(),
                d: Demand::new(Box::new(pretend::Nothing), Seen::default()),
                folder: self.folder(),
            }
        }

        /// The files as the user sees them when nothing is shown.
        fn here(&self) -> BTreeMap<String, String> {
            read(&self.folder())
        }

        fn there(&self) -> BTreeMap<String, String> {
            let d = self.drive.d();
            d.tree()
                .into_iter()
                .filter_map(|(p, c)| Some((p, c?)))
                .collect()
        }
    }

    fn read(top: &Path) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        let mut todo = vec![PathBuf::new()];
        while let Some(dir) = todo.pop() {
            for e in fs::read_dir(top.join(&dir)).unwrap().flatten() {
                let p = dir.join(e.file_name());
                if p == Path::new(OWN_DIR) {
                    continue;
                }
                if e.file_type().unwrap().is_dir() {
                    todo.push(p);
                    continue;
                }
                let text = fs::read_to_string(e.path())
                    .unwrap_or_else(|_| "only a mark".into());
                out.insert(p.to_str().unwrap().into(), text);
            }
        }
        out
    }

    impl Run {
        fn pass(&mut self, want: bool) -> Result<(), Trouble> {
            self.d.arrange(&mut self.e, &self.folder, want)?;
            let r = self.e.sync().unwrap();
            assert!(r.failed.is_empty(), "{r:?}");
            Ok(())
        }

        fn finish(&mut self) -> Result<bool, String> {
            self.d.finish(&mut self.e, &self.folder, &|| true)
        }

        fn off(&mut self) {
            self.pass(false).unwrap();
            assert_eq!(self.finish(), Ok(true));
        }
    }

    fn undone(r: Result<(), Trouble>) -> String {
        match r {
            Err(Trouble::Undone(why)) => why,
            r => panic!("{r:?}"),
        }
    }

    fn stuck(r: Result<(), Trouble>) -> String {
        match r {
            Err(Trouble::Stuck(why)) => why,
            r => panic!("{r:?}"),
        }
    }

    #[test]
    fn finds_what_a_crash_has_left() {
        let list = br"36 35 0:3 / / rw - ext4 /dev/vda1 rw
40 36 0:50 / /home/john/Google\040Drive rw,nosuid shared:2 - fuse gosync rw
41 36 0:51 / /home/john/other rw - fuse.sshfs gosync:/x rw
42 36 0:52 / /home/john/gosync rw - ext4 gosync rw
";
        let found = parse(list);
        assert_eq!(found, [Path::new("/home/john/Google Drive")]);
        assert!(!is_ours(Path::new("/")) && parse(b"\n- -\n").is_empty());
    }

    #[test]
    fn on_and_off() {
        let w = World::new();
        let mut r = w.run();
        r.pass(true).unwrap();
        assert!(w.here().is_empty() && is_moved(&w.folder()));
        assert_eq!(read(&hidden(&w.folder())), w.there(), "nothing is lost");
        w.drive.d().add("root", "new.txt", "new");
        r.pass(true).unwrap();
        assert_eq!(marks(&hidden(&w.folder())).unwrap().len(), 1);
        r.off();
        assert!(!is_moved(&w.folder()));
        assert_eq!(w.here(), w.there());
        // It can be used as before.
        fs::write(w.folder().join("mine.txt"), "mine").unwrap();
        r.pass(false).unwrap();
        assert_eq!(w.there()["mine.txt"], "mine");
    }

    /// The computer can stop at any moment, also before the settings are saved.
    #[test]
    fn goes_on_after_a_crash() {
        for want in [true, false] {
            for step in 0..4 {
                let w = World::new();
                let f = w.folder();
                match step {
                    0 => fs::rename(&f, hidden(&f)).unwrap(),
                    1 => {
                        fs::rename(&f, hidden(&f)).unwrap();
                        fs::create_dir(&f).unwrap();
                        lock(&f, true)
                    }
                    2 => w.run().pass(true).unwrap(),
                    _ => {
                        let mut r = w.run();
                        r.pass(true).unwrap();
                        w.drive.d().add("root", "new.txt", "new");
                        r.pass(true).unwrap();
                        // Only a part of it has come back.
                        let mut left = 4;
                        r.e.crash = Some(Box::new(move || {
                            left -= 1;
                            left < 0
                        }));
                        r.d.arrange(&mut r.e, &f, false).unwrap();
                        let _ = r.e.sync();
                    }
                }
                let writes = w.drive.d().writes;
                let mut r = w.run();
                r.pass(want).unwrap();
                if want {
                    assert!(w.here().is_empty(), "{step}");
                    r.off()
                } else {
                    assert_eq!(r.finish(), Ok(true), "{step}")
                }
                assert_eq!(w.here(), w.there(), "{step} {want}");
                assert_eq!(w.drive.d().writes, writes, "Drive is as before");
            }
        }
    }

    #[test]
    fn a_file_in_the_wrong_place_is_not_lost() {
        let w = World::new();
        w.run().pass(true).unwrap();
        let f = w.folder();
        lock(&f, false);
        fs::write(f.join("mine.txt"), "mine").unwrap();
        for want in [true, false] {
            let mut r = w.run();
            let why = stuck(r.d.arrange(&mut r.e, &f, want));
            assert!(why.contains("do not belong"), "{why}");
        }
        assert_eq!(w.here()["mine.txt"], "mine");
        assert_eq!(read(&hidden(&f)), w.there());
        fs::remove_file(f.join("mine.txt")).unwrap();
        w.run().pass(true).unwrap();
    }

    /// The place of a disk that is not plugged in is an empty folder.
    #[test]
    fn another_folder_is_not_moved() {
        let w = World::new();
        let (f, disk) = (w.folder(), w.dir.path().join("disk"));
        fs::rename(&f, &disk).unwrap();
        fs::create_dir(&f).unwrap();
        let mut r = w.run();
        undone(r.d.arrange(&mut r.e, &f, true));
        assert!(!is_moved(&f));
        // Something has the name already.
        fs::remove_dir(&f).unwrap();
        fs::rename(&disk, &f).unwrap();
        fs::write(hidden(&f), "mine").unwrap();
        let why = undone(r.d.arrange(&mut r.e, &f, true));
        assert!(why.contains("in the way"), "{why}");
        assert_eq!(fs::read(hidden(&f)).unwrap(), b"mine");
        assert_eq!(w.here(), w.there());
    }

    #[test]
    fn what_cannot_be_shown_comes_back() {
        let w = World::new();
        let mut r = w.run();
        pretend::REFUSED.set(true);
        undone(r.d.arrange(&mut r.e, &r.folder, true));
        assert_eq!(w.here(), w.there());
        pretend::REFUSED.set(false);
        r.pass(true).unwrap();
        // Later there may be marks, so it stays.
        drop(r);
        let mut r = w.run();
        pretend::REFUSED.set(true);
        stuck(r.d.arrange(&mut r.e, &r.folder, true));
        pretend::REFUSED.set(false);
        assert!(is_moved(&w.folder()));
        let locked = fs::metadata(w.folder()).unwrap().mode() & 0o777;
        assert_eq!(locked, 0o500, "nobody can put anything there");
    }

    #[test]
    fn waits_for_programs() {
        let w = World::new();
        let mut r = w.run();
        r.pass(true).unwrap();
        pretend::BUSY.set(true);
        r.pass(false).unwrap();
        assert_eq!(r.finish(), Ok(false));
        assert!(is_moved(&w.folder()) && r.d.tree().is_some());
        pretend::BUSY.set(false);
        r.off();
        assert_eq!(w.here(), w.there());
    }

    /// The engine leaves such a folder as it is.
    #[test]
    fn a_folder_that_is_not_synced_comes_too() {
        let w = World::new();
        let mut r = w.run();
        r.pass(true).unwrap();
        let sub = r.e.known("sub").unwrap()[0].id.clone();
        w.drive.d().add(&sub, "d.txt", "ddd");
        r.pass(true).unwrap();
        r.e.options.picks.off.insert(sub);
        r.pass(false).unwrap();
        assert_eq!(marks(&hidden(&w.folder())).unwrap().len(), 1);
        assert_eq!(r.finish(), Ok(true));
        assert_eq!(w.here()["sub/d.txt"], "ddd");
    }

    #[test]
    fn stays_on_if_something_is_missing() {
        let w = World::new();
        let mut r = w.run();
        r.pass(true).unwrap();
        let lost = Mark {
            id: "gone".into(),
            md5: "0".repeat(32),
            size: 1 << 50,
            modified_ms: 0,
        };
        lost.write(&hidden(&w.folder()).join("lost.txt")).unwrap();
        let missing = room_for_all(&w.folder()).unwrap().unwrap_err();
        assert!(missing > 1 << 40);
        r.d.arrange(&mut r.e, &w.folder(), false).unwrap();
        let why = r.finish().unwrap_err();
        assert!(why.contains("lost.txt"), "{why}");
        assert!(is_moved(&w.folder()) && r.d.tree().is_some());
    }

    #[test]
    fn errors_that_programs_understand() {
        let w = World::new();
        w.drive.d().add("root", "new.txt", "new");
        let mut r = w.run();
        r.pass(true).unwrap();
        w.drive.d().add("root", "later.txt", "later");
        r.pass(true).unwrap();
        let tree = r.d.tree().unwrap();
        let get = || {
            // The last error is remembered for a second.
            std::thread::sleep(Duration::from_millis(1100));
            tree.fetch(Path::new("later.txt"), &|_, _| true)
                .map_err(|e| e.raw_os_error().unwrap())
        };
        w.drive.d().fail_in = Some(0);
        assert_eq!(get(), Err(libc::ENETUNREACH));
        w.drive.d().fail_in = None;
        let id = r.e.known("later.txt").unwrap()[0].id.clone();
        w.drive.d().edit(&id, b"newer");
        assert_eq!(get(), Err(libc::ESTALE));
        r.pass(true).unwrap();
        assert_eq!(get(), Ok(()));
        let at = hidden(&w.folder()).join("later.txt");
        assert_eq!(fs::read(at).unwrap(), b"newer");
    }

    #[test]
    fn does_not_wait_for_ever_for_a_program() {
        let run = |text: &str, most| {
            let mut c = std::process::Command::new("/bin/sh");
            within(c.args(["-c", text]), Duration::from_millis(most)).unwrap()
        };
        assert_eq!(run("exit 0", 9000), Some((true, "".into())));
        let no = run("echo busy >&2; exit 1", 9000);
        assert_eq!(no, Some((false, "busy".into())));
        let begin = Instant::now();
        assert_eq!(run("exec sleep 6", 200), None);
        assert!(begin.elapsed() < Duration::from_secs(4));
    }
}
