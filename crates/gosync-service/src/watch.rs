// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The system tells when something changes in the synced folder, so that nobody
//! has to look at every file again and again. This is inotify, which Linux has
//! and FreeBSD since version 15.
//!
//! It only ever means "look now". What has changed is always found out by
//! looking, and the regular passes find what was not reported.

use gosync_core::local::{disk, ignored, OWN_DIR};
use std::collections::HashMap;
use std::ffi::{CString, OsStr};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;
use std::thread::JoinHandle;

/// These numbers are the same on both systems.
const MODIFY: u32 = 0x2;
const ATTRIB: u32 = 0x4;
const CLOSE_WRITE: u32 = 0x8;
const MOVED_FROM: u32 = 0x40;
const MOVED_TO: u32 = 0x80;
const CREATE: u32 = 0x100;
const DELETE: u32 = 0x200;
const DELETE_SELF: u32 = 0x400;
const MOVE_SELF: u32 = 0x800;
const UNMOUNT: u32 = 0x2000;
const OVERFLOW: u32 = 0x4000;
const IGNORED: u32 = 0x8000;
const ONLYDIR: u32 = 0x0100_0000;
const DONT_FOLLOW: u32 = 0x0200_0000;
const ISDIR: u32 = 0x4000_0000;

const WANTED: u32 = MODIFY
    | ATTRIB
    | CLOSE_WRITE
    | MOVED_FROM
    | MOVED_TO
    | CREATE
    | DELETE
    | DELETE_SELF
    | MOVE_SELF
    | ONLYDIR
    | DONT_FOLLOW;

/// Reports changes until it is dropped.
pub struct Watch {
    works: Arc<AtomicBool>,
    /// Closing it ends the thread.
    end: Option<OwnedFd>,
    thread: Option<JoinHandle<()>>,
}

impl Watch {
    /// Watches a folder and everything below it. `tell` is called after a
    /// change, often several times for one. An error: this folder has to be
    /// looked at from time to time instead.
    pub fn new(
        root: &Path,
        tell: impl Fn() + Send + 'static,
    ) -> io::Result<Watch> {
        if elsewhere(root)? {
            return Err(io::Error::other("the folder is on a network disk"));
        }
        let mut list = List {
            queue: sys::init()?,
            root: root.into(),
            dirs: HashMap::new(),
        };
        list.add(root)?;
        let (stop, end) = pipe()?;
        let works = Arc::new(AtomicBool::new(true));
        let still = works.clone();
        let thread = std::thread::spawn(move || {
            while list.wait(&stop) {
                match list.read() {
                    Ok(true) => tell(),
                    Ok(false) => {}
                    // Something is not watched any more.
                    Err(_) => break,
                }
            }
            still.store(false, Relaxed);
            tell()
        });
        Ok(Watch {
            works,
            end: Some(end),
            thread: Some(thread),
        })
    }

    /// False: changes are not reported any more.
    pub fn works(&self) -> bool {
        self.works.load(Relaxed)
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.end = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// What is watched, on the thread.
struct List {
    queue: OwnedFd,
    root: PathBuf,
    /// Each folder, by the number that the system gave it.
    dirs: HashMap<i32, PathBuf>,
}

impl List {
    /// Adds a folder and all below it. One that has gone meanwhile is fine.
    fn add(&mut self, dir: &Path) -> io::Result<()> {
        let mut todo = vec![dir.to_path_buf()];
        while let Some(dir) = todo.pop() {
            if dir != self.root && self.other_disk(&dir) {
                continue;
            }
            // First watch, then look inside: what comes in between is seen
            // twice, and never missed.
            match sys::add(&self.queue, &dir, WANTED) {
                Ok(n) => self.dirs.insert(n, dir.clone()),
                Err(e) if dir != self.root && passing(&e) => continue,
                Err(e) => return Err(e),
            };
            let Ok(all) = std::fs::read_dir(&dir) else {
                continue;
            };
            for e in all.flatten() {
                let is_dir = e.file_type().is_ok_and(|t| t.is_dir());
                if is_dir && !self.skip(&dir, &e.file_name()) {
                    todo.push(e.path())
                }
            }
        }
        Ok(())
    }

    /// Another drive that is mounted here. It is not synced, and may have more
    /// folders than the system can watch.
    fn other_disk(&self, dir: &Path) -> bool {
        let of = |d: &Path| std::fs::symlink_metadata(d).map(|m| disk(d, &m));
        matches!((of(dir), of(&self.root)), (Ok(a), Ok(b)) if a != b)
    }

    /// GoSync's own folder, and names that are never synced.
    fn skip(&self, dir: &Path, name: &OsStr) -> bool {
        dir == self.root && name == OWN_DIR
            || name.to_str().is_some_and(ignored)
    }

    /// Forgets a folder that was moved away, with all below it. If it comes
    /// back at another place, it is added there.
    fn drop_below(&mut self, dir: &Path) {
        let gone: Vec<i32> = self
            .dirs
            .iter()
            .filter(|(_, d)| d.starts_with(dir))
            .map(|(n, _)| *n)
            .collect();
        for n in gone {
            self.dirs.remove(&n);
            sys::remove(&self.queue, n)
        }
    }

    /// Sleeps until there is something to read. False: it is over.
    fn wait(&self, stop: &OwnedFd) -> bool {
        let of = |fd: &OwnedFd| libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let mut both = [of(&self.queue), of(stop)];
        loop {
            // SAFETY: two valid entries, as said.
            let n = unsafe { libc::poll(both.as_mut_ptr(), 2, -1) };
            if n > 0 {
                return both[1].revents == 0;
            }
            if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                return false;
            }
        }
    }

    /// Reads what has come. True: something to look at.
    fn read(&mut self) -> io::Result<bool> {
        /// Number, what, cookie and length of the name.
        const HEAD: usize = 16;
        let mut buf = [0u8; 16 * 1024];
        // SAFETY: at most as many bytes as there is room for.
        let n = unsafe {
            libc::read(
                self.queue.as_raw_fd(),
                buf.as_mut_ptr().cast(),
                buf.len(),
            )
        };
        if n < 0 {
            let e = io::Error::last_os_error();
            return if passing(&e) { Ok(false) } else { Err(e) };
        }
        let mut rest = &buf[..n as usize];
        let mut news = false;
        while rest.len() >= HEAD {
            let part = |i: usize| {
                u32::from_ne_bytes(rest[i..i + 4].try_into().expect("4 bytes"))
            };
            let (id, what, len) = (part(0) as i32, part(4), part(12) as usize);
            let end = (HEAD + len).min(rest.len());
            let name = rest[HEAD..end].split(|b| *b == 0).next();
            let name = OsStr::from_bytes(name.unwrap_or_default());
            if what & OVERFLOW != 0 {
                // Some are lost, maybe also those of folders that are new or
                // were moved. So everything begins anew, and what is left of
                // the old queue means nothing any more.
                self.queue = sys::init()?;
                self.dirs.clear();
                let root = self.root.clone();
                self.add(&root)?;
                return Ok(true);
            }
            news |= self.one(id, what, name)?;
            rest = &rest[end..];
        }
        Ok(news)
    }

    /// One report.
    fn one(&mut self, id: i32, what: u32, name: &OsStr) -> io::Result<bool> {
        let Some(dir) = self.dirs.get(&id).cloned() else {
            return Ok(false);
        };
        if dir == self.root
            && what & (UNMOUNT | DELETE_SELF | MOVE_SELF | IGNORED) != 0
        {
            return Err(io::Error::other("the folder is gone"));
        }
        if what & IGNORED != 0 {
            self.dirs.remove(&id);
            return Ok(true);
        }
        if self.skip(&dir, name) {
            return Ok(false);
        }
        if what & ISDIR != 0 && !name.is_empty() {
            let at = dir.join(name);
            if what & MOVED_FROM != 0 {
                self.drop_below(&at)
            }
            // Or it could not be read until now.
            let opened =
                what & ATTRIB != 0 && !self.dirs.values().any(|d| *d == at);
            if what & (CREATE | MOVED_TO) != 0 || opened {
                self.add(&at)?
            }
        }
        Ok(true)
    }
}

/// Something that happens while people work with their files.
fn passing(e: &io::Error) -> bool {
    use io::ErrorKind::*;
    matches!(
        e.kind(),
        NotFound | NotADirectory | PermissionDenied | Interrupted | WouldBlock
    ) || e.raw_os_error() == Some(libc::ELOOP)
}

/// Whether changes can be made by another computer. Nobody reports those.
fn elsewhere(dir: &Path) -> io::Result<bool> {
    let path = CString::new(dir.as_os_str().as_bytes())?;
    // SAFETY: a path that ends with 0, and room for the answer.
    let s = unsafe {
        let mut s: libc::statfs = std::mem::zeroed();
        if libc::statfs(path.as_ptr(), &mut s) != 0 {
            return Err(io::Error::last_os_error());
        }
        s
    };
    Ok(sys::remote(&s))
}

/// Both ends. Reading ends when the second one is closed.
fn pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0; 2];
    // SAFETY: room for two, and each belongs to nobody else.
    unsafe {
        if libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])))
    }
}

#[cfg(target_os = "linux")]
mod sys {
    use super::*;

    pub fn init() -> io::Result<OwnedFd> {
        // SAFETY: the answer belongs to nobody else.
        unsafe {
            match libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) {
                -1 => Err(io::Error::last_os_error()),
                fd => Ok(OwnedFd::from_raw_fd(fd)),
            }
        }
    }

    pub fn add(queue: &OwnedFd, dir: &Path, what: u32) -> io::Result<i32> {
        let path = CString::new(dir.as_os_str().as_bytes())?;
        // SAFETY: a path that ends with 0.
        match unsafe {
            libc::inotify_add_watch(queue.as_raw_fd(), path.as_ptr(), what)
        } {
            -1 => Err(io::Error::last_os_error()),
            n => Ok(n),
        }
    }

    pub fn remove(queue: &OwnedFd, n: i32) {
        // SAFETY: only numbers.
        unsafe { libc::inotify_rm_watch(queue.as_raw_fd(), n) };
    }

    pub fn remote(s: &libc::statfs) -> bool {
        // NFS, SMB, CIFS, SMB2, FUSE, 9p, Ceph
        [
            0x6969,
            0x517B,
            0xFF53_4D42,
            0xFE53_4D42,
            0x6573_5546,
            0x0102_1997,
            0x00C3_6400,
        ]
        .contains(&(s.f_type as u32))
    }
}

/// FreeBSD before version 15 does not have these, and a program that names them
/// would not even start there. So they are asked for by name.
#[cfg(target_os = "freebsd")]
mod sys {
    use super::*;
    use libc::{c_char, c_int, c_void};
    use std::ffi::CStr;

    type Init = unsafe extern "C" fn(c_int) -> c_int;
    type Add = unsafe extern "C" fn(c_int, *const c_char, u32) -> c_int;
    type Remove = unsafe extern "C" fn(c_int, c_int) -> c_int;

    fn find(name: &CStr) -> io::Result<*mut c_void> {
        // SAFETY: a name that ends with 0.
        let f = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
        if f.is_null() {
            return Err(io::Error::other("this system has no inotify"));
        }
        Ok(f)
    }

    pub fn init() -> io::Result<OwnedFd> {
        find(c"inotify_add_watch")?;
        find(c"inotify_rm_watch")?;
        let f = find(c"inotify_init1")?;
        // SAFETY: the type is the one in sys/inotify.h, where the flags are
        // the same as for open(2). The answer belongs to nobody else.
        unsafe {
            let f = std::mem::transmute::<*mut c_void, Init>(f);
            match f(libc::O_NONBLOCK | libc::O_CLOEXEC) {
                -1 => Err(io::Error::last_os_error()),
                fd => Ok(OwnedFd::from_raw_fd(fd)),
            }
        }
    }

    pub fn add(queue: &OwnedFd, dir: &Path, what: u32) -> io::Result<i32> {
        let path = CString::new(dir.as_os_str().as_bytes())?;
        let f = find(c"inotify_add_watch")?;
        // SAFETY: the type is the one in sys/inotify.h, the path ends with 0.
        unsafe {
            let f = std::mem::transmute::<*mut c_void, Add>(f);
            match f(queue.as_raw_fd(), path.as_ptr(), what) {
                -1 => Err(io::Error::last_os_error()),
                n => Ok(n),
            }
        }
    }

    pub fn remove(queue: &OwnedFd, n: i32) {
        if let Ok(f) = find(c"inotify_rm_watch") {
            // SAFETY: the type is the one in sys/inotify.h.
            unsafe {
                std::mem::transmute::<*mut c_void, Remove>(f)(
                    queue.as_raw_fd(),
                    n,
                )
            };
        }
    }

    pub fn remote(s: &libc::statfs) -> bool {
        // SAFETY: the system ends the name with 0.
        let kind = unsafe { CStr::from_ptr(s.f_fstypename.as_ptr()) };
        let kind = kind.to_string_lossy();
        ["nfs", "smbfs", "p9fs"].contains(&&*kind) || kind.starts_with("fuse")
    }
}

#[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
mod sys {
    use super::*;

    pub fn init() -> io::Result<OwnedFd> {
        Err(io::Error::other("this system has no inotify"))
    }

    pub fn add(_: &OwnedFd, _: &Path, _: u32) -> io::Result<i32> {
        Err(io::Error::other("this system has no inotify"))
    }

    pub fn remove(_: &OwnedFd, _: i32) {}

    pub fn remote(_: &libc::statfs) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::mpsc::{channel, Receiver};
    use std::time::Duration;

    struct Heard(Receiver<()>);

    impl Heard {
        /// Everything has been said for now.
        fn calm(&self) {
            while self.0.recv_timeout(Duration::from_millis(150)).is_ok() {}
        }

        /// This is reported.
        fn after(&self, what: &str, f: impl FnOnce()) {
            self.calm();
            f();
            let r = self.0.recv_timeout(Duration::from_secs(5));
            assert!(r.is_ok(), "not reported: {what}");
        }

        /// This is nobody's business.
        fn silent(&self, what: &str, f: impl FnOnce()) {
            self.calm();
            f();
            let r = self.0.recv_timeout(Duration::from_millis(300));
            assert!(r.is_err(), "reported: {what}");
        }
    }

    #[test]
    fn reports_what_happens_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let (root, out) = (dir.path().join("sync"), dir.path().join("out"));
        for d in ["sync/a/b", "sync/.gosync", "out/x/y"] {
            fs::create_dir_all(dir.path().join(d)).unwrap()
        }
        let at = |p: &str| root.join(p);
        let (send, recv) = channel();
        let w = Watch::new(&root, move || {
            let _ = send.send(());
        });
        // A FreeBSD before 15 has to go on without it.
        let Ok(w) = w else { return };
        let h = Heard(recv);
        h.after("new", || fs::write(at("a/b/f"), "1").unwrap());
        h.after("changed", || fs::write(at("a/b/f"), "22").unwrap());
        h.after("renamed", || fs::rename(at("a/b/f"), at("a/g")).unwrap());
        h.after("deleted", || fs::remove_file(at("a/g")).unwrap());
        h.after("folders", || fs::create_dir_all(at("n/e/w")).unwrap());
        h.after("in them", || fs::write(at("n/e/w/f"), "1").unwrap());
        h.after("moved here", || fs::rename(out.join("x"), at("x")).unwrap());
        h.after("in that", || fs::write(at("x/y/f"), "1").unwrap());
        h.after("moved inside", || fs::rename(at("x"), at("n/x")).unwrap());
        h.after("there", || fs::write(at("n/x/y/f"), "2").unwrap());
        h.after("moved out", || {
            fs::rename(at("n/x"), out.join("x")).unwrap()
        });
        h.silent("outside", || fs::write(out.join("x/y/f"), "3").unwrap());
        h.silent("our own", || fs::write(at(".gosync/f"), "1").unwrap());
        h.silent("only read", || drop(fs::read(at("n/e/w/f"))));
        assert!(w.works());
        h.after("the end", || fs::rename(&root, out.join("r")).unwrap());
        h.calm();
        assert!(!w.works());
        drop(w); // and the thread ends
    }

    /// Reads everything that has come.
    fn catch_up(list: &mut List) {
        let mut quiet = 0;
        while quiet < 3 {
            match list.read() {
                Ok(true) => quiet = 0,
                Ok(false) => {
                    quiet += 1;
                    std::thread::sleep(Duration::from_millis(2))
                }
                Err(e) => panic!("{e}"),
            }
        }
    }

    /// Exactly the folders that are there are watched, each under the path
    /// that it has now.
    fn complete(list: &mut List, story: &[String]) {
        fn walk(dir: &Path, top: bool, out: &mut Vec<PathBuf>) {
            out.push(dir.into());
            for e in fs::read_dir(dir).unwrap().flatten() {
                let own = top && e.file_name() == OWN_DIR;
                if e.file_type().unwrap().is_dir() && !own {
                    walk(&e.path(), false, out)
                }
            }
        }
        let mut there = vec![];
        walk(&list.root, true, &mut there);
        let mut have: Vec<_> = list.dirs.values().cloned().collect();
        there.sort();
        have.sort();
        assert_eq!(have, there, "{story:#?}");
        // And the system means the same: one that is watched already keeps its
        // number.
        for d in there {
            let n = sys::add(&list.queue, &d, WANTED).unwrap();
            assert_eq!(list.dirs.get(&n), Some(&d), "{story:#?}");
        }
    }

    fn list(root: &Path) -> Option<List> {
        let mut l = List {
            queue: sys::init().ok()?,
            root: root.into(),
            dirs: HashMap::new(),
        };
        l.add(root).unwrap();
        Some(l)
    }

    /// Folders are made, moved, swapped and deleted at random, and reports are
    /// read in between, or much later.
    #[test]
    fn every_folder_is_watched_whatever_happens() {
        for seed in 0..150u64 {
            let mut state = seed;
            let mut below = |n: usize| {
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (state >> 33) as usize % n.max(1)
            };
            let dir = tempfile::tempdir().unwrap();
            let (root, out) = (dir.path().join("sync"), dir.path().join("o"));
            fs::create_dir_all(root.join(OWN_DIR)).unwrap();
            fs::create_dir(&out).unwrap();
            let Some(mut l) = list(&root) else { return };
            let mut story = vec![format!("seed {seed}")];
            for step in 0..60 {
                let mut all = vec![];
                let mut todo = vec![root.clone()];
                while let Some(d) = todo.pop() {
                    for e in fs::read_dir(&d).unwrap().flatten() {
                        if e.path().is_dir() && e.file_name() != OWN_DIR {
                            todo.push(e.path())
                        }
                    }
                    all.push(d)
                }
                let a = all[below(all.len())].clone();
                let b = all[below(all.len())].clone();
                let name = format!("{}", below(4));
                let to = b.join(&name);
                match below(8) {
                    0..=2 => {
                        story.push(format!("make {}", to.display()));
                        let _ = fs::create_dir_all(to.join("in/side"));
                    }
                    3 | 4 if a != root => {
                        // Not into itself, or onto one with something in it.
                        let r = fs::rename(&a, &to);
                        story.push(format!(
                            "move {} to {}: {r:?}",
                            a.display(),
                            to.display()
                        ));
                    }
                    5 if a != root => {
                        story.push(format!("delete {}", a.display()));
                        fs::remove_dir_all(&a).unwrap()
                    }
                    6 if a != root => {
                        story.push(format!("out and in {}", a.display()));
                        let o = out.join(format!("{step}"));
                        fs::rename(&a, &o).unwrap();
                        if below(2) == 0 {
                            catch_up(&mut l);
                        }
                        let _ = fs::rename(&o, root.join("back"));
                    }
                    _ => fs::write(a.join("file"), "x").unwrap(),
                }
                if below(3) == 0 {
                    story.push("read".into());
                    catch_up(&mut l)
                }
            }
            catch_up(&mut l);
            complete(&mut l, &story)
        }
    }

    /// More at once than the system keeps. Some reports are lost then, also
    /// those of new folders.
    #[test]
    fn a_flood_does_not_leave_a_folder_out() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("sync");
        fs::create_dir_all(root.join("old/inner")).unwrap();
        let Some(mut l) = list(&root) else { return };
        for i in 0..12_000 {
            fs::write(root.join(format!("old/{i}")), "x").unwrap();
        }
        fs::rename(root.join("old"), root.join("moved")).unwrap();
        fs::create_dir_all(root.join("late/and/deep")).unwrap();
        fs::remove_dir(root.join("moved/inner")).unwrap();
        catch_up(&mut l);
        complete(&mut l, &["flood".into()])
    }

    #[test]
    fn links_and_closed_folders_do_no_harm() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("sync");
        fs::create_dir_all(root.join("a")).unwrap();
        fs::create_dir_all(root.join("closed")).unwrap();
        fs::create_dir_all(dir.path().join("other/below")).unwrap();
        symlink(dir.path().join("other"), root.join("link")).unwrap();
        symlink(&root, root.join("a/round")).unwrap();
        let mode = |m| {
            let p = fs::Permissions::from_mode(m);
            fs::set_permissions(root.join("closed"), p).unwrap()
        };
        mode(0o000);
        let Some(mut l) = list(&root) else { return };
        symlink(dir.path().join("other"), root.join("later")).unwrap();
        fs::create_dir(root.join("b")).unwrap();
        catch_up(&mut l);
        mode(0o700);
        let has =
            |l: &List, p: &str| l.dirs.values().any(|d| *d == root.join(p));
        assert!(has(&l, "a") && has(&l, "b"));
        assert!(!has(&l, "link") && !has(&l, "later") && !has(&l, "a/round"));
        // It is open again, and not forgotten.
        catch_up(&mut l);
        fs::create_dir(root.join("closed/new")).unwrap();
        catch_up(&mut l);
        assert!(has(&l, "closed") && has(&l, "closed/new"));
    }

    /// Another drive below the folder is not synced, so nobody watches it.
    #[test]
    fn other_drives_are_not_watched() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("sync");
        fs::create_dir_all(root.join("a/drive/films")).unwrap();
        fs::create_dir_all(root.join("a/own")).unwrap();
        let plugged = vec![root.join("a/drive"), root.join("late")];
        gosync_core::local::PLUGGED.set(plugged);
        let l = list(&root);
        if let Some(mut l) = l {
            fs::create_dir_all(root.join("late/in")).unwrap();
            fs::create_dir(root.join("b")).unwrap();
            catch_up(&mut l);
            let mut have: Vec<_> = l.dirs.values().cloned().collect();
            have.sort();
            let own = ["", "a", "a/own", "b"].map(|p| match p {
                "" => root.clone(),
                p => root.join(p),
            });
            assert_eq!(have, own);
        }
        gosync_core::local::PLUGGED.set(vec![]);
    }

    /// A folder that is not there, or a file, is an error and no panic.
    #[test]
    fn nothing_to_watch_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Watch::new(&dir.path().join("none"), || {}).is_err());
        fs::write(dir.path().join("file"), "x").unwrap();
        assert!(Watch::new(&dir.path().join("file"), || {}).is_err());
    }
}

/// For tests: what a file manager hears about one folder.
#[cfg(test)]
pub struct Reports(OwnedFd);

#[cfg(test)]
impl Reports {
    pub fn of(dir: &Path) -> Reports {
        let queue = sys::init().unwrap();
        sys::add(&queue, dir, WANTED).unwrap();
        // It has looked into the folder too.
        let _ = std::fs::read_dir(dir).unwrap().count();
        Reports(queue)
    }

    /// Since the last time. `+` came, `-` went, `*` something about it is new.
    pub fn new(&self) -> Vec<String> {
        let mut buf = vec![0u8; 256 * 1024];
        // SAFETY: at most as many bytes as there is room for.
        let n = unsafe {
            libc::read(self.0.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len())
        };
        let mut rest = &buf[..n.max(0) as usize];
        let mut out = vec![];
        while !rest.is_empty() {
            let part = |i: usize| {
                u32::from_ne_bytes(rest[i..i + 4].try_into().unwrap())
            };
            let (what, end) = (part(4), 16 + part(12) as usize);
            let name = rest[16..end].split(|b| *b == 0).next().unwrap();
            let sign = match what {
                w if w & (CREATE | MOVED_TO) != 0 => "+",
                w if w & (DELETE | MOVED_FROM) != 0 => "-",
                w if w & ATTRIB != 0 => "*",
                _ => "",
            };
            if !sign.is_empty() && !name.is_empty() {
                out.push(format!("{sign}{}", String::from_utf8_lossy(name)))
            }
            rest = &rest[end..]
        }
        out
    }
}
