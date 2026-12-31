// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Tells file managers what GoSync itself has changed.
//!
//! They ask the system to report changes, and the system only sees what goes
//! through the shown folder. The engine works behind it. So once more, a thread
//! does through the shown folder what has happened already: it "deletes" a name
//! that is gone, or "makes" one that has come. We know these requests, answer
//! that it is done, and change nothing.
//!
//! Such a request must never reach real files. So the thread works only in an
//! opened folder that the system says is ours, and only after a test has shown
//! that we recognize it.

use crate::serve::NAME;
use crate::tree::{Tree, WeakTree, What};
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{CString, OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime};

/// So many folders are remembered: more than anybody has open.
const FOLDERS: usize = 64;

/// Changes are collected for so long.
const PAUSE: Duration = Duration::from_millis(300);

/// Longer than the system trusts an answer.
const FORGOTTEN: Duration = Duration::from_millis(1200);

/// The times of a folder can be this coarse.
const COARSE: Duration = Duration::from_secs(2);

/// So often it looks again whether something has happened meanwhile.
const ROUNDS: usize = 5;

/// What is behind a name, and the number of its file on the disk.
pub type Found = (What, u64);
pub type Names = HashMap<OsString, Found>;

/// What a request of ours means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Word {
    /// Only to see whether we recognize it.
    Hello,
    Came(What),
    Went(What),
    Changed,
}

/// A folder that a program has looked into.
struct Seen {
    path: PathBuf,
    /// The folder's own time, and when we looked.
    time: Option<(SystemTime, SystemTime)>,
    /// What the programs know about.
    names: Names,
}

#[derive(Default)]
pub struct Echo {
    /// The one that was looked into last is the first.
    seen: Mutex<VecDeque<Seen>>,
    /// What the thread is saying right now.
    word: Mutex<Option<(PathBuf, OsString, Word)>>,
    /// The number of our thread, as the system gives it with a request.
    me: AtomicU32,
    heard: AtomicBool,
}

impl Echo {
    /// Whether a request is one of ours. Then it must not change anything.
    pub fn word(
        &self,
        pid: u32,
        up: impl FnOnce() -> io::Result<PathBuf>,
        name: &OsStr,
    ) -> Option<Word> {
        if pid != self.me.load(Relaxed) {
            return None;
        }
        let word = self.word.lock().unwrap();
        let (dir, n, w) = word.as_ref()?;
        if n != name || up().ok()? != *dir {
            return None;
        }
        if *w == Word::Hello {
            self.heard.store(true, Relaxed)
        }
        Some(*w)
    }

    /// Whether this could be a request of ours, for whatever name. The folder
    /// may have been renamed since the thread has opened it.
    pub fn speaks(&self, pid: u32) -> bool {
        pid == self.me.load(Relaxed) && self.word.lock().unwrap().is_some()
    }

    /// A program has listed this folder. If somebody has done so before, then
    /// they may still have to hear about changes since then.
    pub fn listed(&self, path: PathBuf, names: impl FnOnce() -> Names) {
        let mut all = self.seen.lock().unwrap();
        let known = all.iter().position(|s| s.path == path);
        let seen = known.and_then(|i| all.remove(i)).unwrap_or_else(|| Seen {
            path,
            time: None,
            names: names(),
        });
        all.push_front(seen);
        all.truncate(FOLDERS)
    }

    /// A program has done something to this name itself. The system has
    /// reported that.
    pub fn done(&self, tree: &Tree, path: &Path) {
        let (Some(up), Some(name)) = (path.parent(), path.file_name()) else {
            return;
        };
        let mut all = self.seen.lock().unwrap();
        let Some(s) = all.iter_mut().find(|s| s.path == up) else {
            return;
        };
        match tree.found(path) {
            Some(f) => s.names.insert(name.into(), f),
            None => s.names.remove(name),
        };
    }

    /// A folder has another name now, and whoever looks at it sees the same.
    pub fn renamed(&self, from: &Path, to: &Path) {
        let mut all = self.seen.lock().unwrap();
        all.retain(|s| !s.path.starts_with(to));
        for s in all.iter_mut() {
            if s.path == from {
                s.path = to.into()
            } else if let Ok(rest) = s.path.strip_prefix(from) {
                s.path = to.join(rest)
            }
        }
    }

    /// What the programs have not heard about yet.
    fn news(
        &self,
        tree: &Tree,
    ) -> Vec<(PathBuf, OsString, Word, Option<Found>)> {
        let mut out = vec![];
        let folders: Vec<_> = {
            let all = self.seen.lock().unwrap();
            all.iter().map(|s| (s.path.clone(), s.time)).collect()
        };
        for (path, last) in folders {
            let now = SystemTime::now();
            let time = tree.time(&path);
            if let (Some(t), Some((old, looked))) = (time, last) {
                let sure = t + COARSE < looked;
                if t == old && sure {
                    continue;
                }
            }
            let names = tree.names(&path);
            let mut all = self.seen.lock().unwrap();
            let Some(i) = all.iter().position(|s| s.path == path) else {
                continue;
            };
            let (Some(time), Ok(names)) = (time, names) else {
                // The folder is gone. The one above it tells that.
                all.remove(i);
                continue;
            };
            all[i].time = Some((time, now));
            for (name, word, found) in differences(&all[i].names, &names) {
                out.push((path.clone(), name, word, found))
            }
        }
        out
    }

    /// From now on the programs know this.
    fn told(&self, up: &Path, name: &OsStr, found: Option<Found>) {
        let mut all = self.seen.lock().unwrap();
        if let Some(s) = all.iter_mut().find(|s| s.path == up) {
            match found {
                Some(f) => s.names.insert(name.into(), f),
                None => s.names.remove(name),
            };
        }
    }
}

/// What went comes first: a name can be free for something else then.
fn differences(
    old: &Names,
    new: &Names,
) -> Vec<(OsString, Word, Option<Found>)> {
    let (mut went, mut came) = (vec![], vec![]);
    for (name, (what, _)) in old {
        if new.get(name).is_none_or(|n| n.0 != *what) {
            went.push((name.clone(), Word::Went(*what), None))
        }
    }
    for (name, found) in new {
        let word = match old.get(name) {
            Some(o) if o == found => continue,
            // A folder tells about itself, and a link has nothing to tell.
            Some(o) if o.0 == found.0 => Word::Changed,
            _ => Word::Came(found.0),
        };
        came.push((name.clone(), word, Some(*found)))
    }
    went.append(&mut came);
    went
}

/// Does it until the folder is not shown any more. `at` is where that is.
pub fn run(echo: Arc<Echo>, tree: WeakTree, at: PathBuf, bell: Receiver<()>) {
    let me = my_number();
    echo.me.store(me, Relaxed);
    let mut speaker: Option<Speaker> = None;
    let mut pause = PAUSE;
    while bell.recv().is_ok() {
        thread::sleep(pause);
        while bell.try_recv().is_ok() {}
        let begin = std::time::Instant::now();
        for _ in 0..ROUNDS {
            // Not longer than needed: the folder can be closed meanwhile.
            let Some(news) = tree.get().map(|t| echo.news(&t)) else {
                return;
            };
            if news.is_empty() {
                break;
            }
            if speaker.is_none() {
                match Speaker::new(&echo, &at) {
                    Ok(s) => speaker = Some(s),
                    // Then a file manager needs F5, and nothing else is wrong.
                    Err(_) => return,
                }
            }
            speaker.as_ref().unwrap().tell(news)
        }
        // A large folder costs time with every look.
        pause = PAUSE.max(begin.elapsed() * 5).min(Duration::from_secs(10))
    }
}

/// Linux says which thread asks, FreeBSD only which program.
fn my_number() -> u32 {
    #[cfg(target_os = "linux")]
    // SAFETY: it only returns a number.
    let n = unsafe { libc::gettid() };
    #[cfg(not(target_os = "linux"))]
    // SAFETY: it only returns a number.
    let n = unsafe { libc::getpid() };
    n as u32
}

/// Says it to the system.
struct Speaker<'a> {
    echo: &'a Echo,
    at: &'a Path,
    disk: u64,
}

impl<'a> Speaker<'a> {
    fn new(echo: &'a Echo, at: &'a Path) -> io::Result<Speaker<'a>> {
        let top = open(at)?;
        if !is_ours(&top)? {
            return Err(io::ErrorKind::NotFound.into());
        }
        let disk = top.metadata()?.dev();
        let s = Speaker { echo, at, disk };
        // Nobody has asked for this name a moment ago.
        let name = OsString::from(".gosync-hello");
        echo.heard.store(false, Relaxed);
        s.with(Path::new(""), &name, Word::Hello, |dir, n| {
            // SAFETY: the name ends with a zero, and nobody uses the zeroed
            // answer.
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            check(unsafe {
                libc::fstatat(
                    dir,
                    n.as_ptr(),
                    &mut st,
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            })
        })
        .ok();
        match echo.heard.load(Relaxed) {
            true => Ok(s),
            false => Err(io::ErrorKind::Unsupported.into()),
        }
    }

    /// Opens the folder and makes sure that it is the shown one. After that it
    /// cannot become another one.
    fn with(
        &self,
        up: &Path,
        name: &OsStr,
        word: Word,
        f: impl FnOnce(i32, &CString) -> io::Result<()>,
    ) -> io::Result<()> {
        let dir = open(&self.at.join(up))?;
        if dir.metadata()?.dev() != self.disk || !is_ours(&dir)? {
            return Err(io::ErrorKind::NotFound.into());
        }
        let n = CString::new(name.as_bytes())?;
        let now = (up.to_path_buf(), name.to_os_string(), word);
        *self.echo.word.lock().unwrap() = Some(now);
        let done = f(dir.as_raw_fd(), &n);
        *self.echo.word.lock().unwrap() = None;
        done
    }

    fn say(&self, up: &Path, name: &OsStr, word: Word) -> io::Result<()> {
        // SAFETY, for all of them: the texts end with a zero, and the folder
        // stays open until the call is over.
        self.with(up, name, word, |dir, n| match word {
            Word::Hello => Ok(()),
            Word::Went(what) => {
                let how = match what {
                    What::Folder => libc::AT_REMOVEDIR,
                    _ => 0,
                };
                check(unsafe { libc::unlinkat(dir, n.as_ptr(), how) })
            }
            Word::Came(What::Folder) => {
                check(unsafe { libc::mkdirat(dir, n.as_ptr(), 0o700) })
            }
            Word::Came(What::Link) => check(unsafe {
                libc::symlinkat(c"gosync".as_ptr(), dir, n.as_ptr())
            }),
            Word::Came(What::File) => {
                let how = libc::O_CREAT
                    | libc::O_EXCL
                    | libc::O_WRONLY
                    | libc::O_NOFOLLOW
                    | libc::O_CLOEXEC;
                let mode: libc::c_uint = 0o600;
                let fd = unsafe { libc::openat(dir, n.as_ptr(), how, mode) };
                check(fd)?;
                drop(unsafe { File::from_raw_fd(fd) });
                Ok(())
            }
            Word::Changed => check(unsafe {
                // The answer is what the file really has.
                libc::fchmodat(dir, n.as_ptr(), 0o644, 0)
            }),
        })
    }

    fn tell(&self, news: Vec<(PathBuf, OsString, Word, Option<Found>)>) {
        let mut later = vec![];
        for (up, name, word, found) in news {
            // The permissions of these say nothing about their content.
            let quiet = word == Word::Changed
                && found.is_some_and(|f| f.0 != What::File);
            let done = match quiet {
                true => Ok(()),
                false => self.say(&up, &name, word),
            };
            self.echo.told(&up, &name, found);
            // Somebody has asked for this name a moment ago, so the system
            // knows better than we do for now.
            if done.is_err_and(|e| {
                matches!(e.raw_os_error(), Some(libc::EEXIST | libc::ENOENT))
            }) {
                later.push((up, name, word))
            }
        }
        if later.is_empty() {
            return;
        }
        thread::sleep(FORGOTTEN);
        let mut gone = HashSet::new();
        for (up, name, word) in later {
            if !gone.contains(&up) && self.say(&up, &name, word).is_err() {
                // One try is enough for a folder that is not there.
                if open(&self.at.join(&up)).is_err() {
                    gone.insert(up);
                }
            }
        }
    }
}

fn open(at: &Path) -> io::Result<File> {
    File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(at)
}

fn check(r: i32) -> io::Result<()> {
    match r {
        -1 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// Whether an opened folder is one that GoSync shows, says the system.
#[cfg(target_os = "freebsd")]
fn is_ours(dir: &File) -> io::Result<bool> {
    // SAFETY: the system fills it in, and ends the texts with a zero.
    let mut s: libc::statfs = unsafe { std::mem::zeroed() };
    check(unsafe { libc::fstatfs(dir.as_raw_fd(), &mut s) })?;
    let text = |c: &[libc::c_char]| {
        let c = unsafe { std::ffi::CStr::from_ptr(c.as_ptr()) };
        c.to_bytes().to_vec()
    };
    Ok(text(&s.f_fstypename).starts_with(b"fusefs")
        && text(&s.f_mntfromname) == NAME.as_bytes())
}

#[cfg(target_os = "linux")]
fn is_ours(dir: &File) -> io::Result<bool> {
    // The number that Linux gives to every FUSE file system. Its name is only
    // in the list of mounted ones.
    const FUSE: i64 = 0x6573_5546;
    // SAFETY: the system fills it in.
    let mut s: libc::statfs = unsafe { std::mem::zeroed() };
    check(unsafe { libc::fstatfs(dir.as_raw_fd(), &mut s) })?;
    if s.f_type as i64 != FUSE {
        return Ok(false);
    }
    let dev = dir.metadata()?.dev();
    let dev = format!("{}:{}", libc::major(dev), libc::minor(dev));
    let list = std::fs::read_to_string("/proc/self/mountinfo")?;
    Ok(list.lines().any(|l| {
        let mut rest = l.split(' ').skip_while(|w| *w != "-").skip(2);
        l.split(' ').nth(2) == Some(&dev) && rest.next() == Some(NAME)
    }))
}

/// Not tried on other systems.
#[cfg(not(any(target_os = "freebsd", target_os = "linux")))]
fn is_ours(_: &File) -> io::Result<bool> {
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(all: &[(&str, What, u64)]) -> Names {
        all.iter().map(|(n, w, i)| (n.into(), (*w, *i))).collect()
    }

    #[test]
    fn tells_what_is_different() {
        use What::*;
        let old = names(&[
            ("same", File, 1),
            ("gone", File, 2),
            ("other content", File, 3),
            ("was a file", File, 4),
        ]);
        let new = names(&[
            ("same", File, 1),
            ("other content", File, 5),
            ("was a file", Folder, 6),
            ("new", File, 7),
        ]);
        let mut all: Vec<_> = differences(&old, &new)
            .into_iter()
            .map(|(n, w, _)| (n.into_string().unwrap(), w))
            .collect();
        // What went is told before anything that came.
        let first: Vec<_> =
            all.iter().map(|a| matches!(a.1, Word::Went(_))).collect();
        assert_eq!(first, [true, true, false, false, false]);
        all.sort_by(|a, b| a.0.cmp(&b.0));
        all.dedup_by(|b, a| a == b);
        let want = [
            ("gone", Word::Went(File)),
            ("new", Word::Came(File)),
            ("other content", Word::Changed),
            ("was a file", Word::Went(File)),
            ("was a file", Word::Came(Folder)),
        ];
        assert_eq!(all, want.map(|(n, w)| (n.to_string(), w)));
        assert!(differences(&new, &new).is_empty());
    }

    #[test]
    fn a_normal_folder_is_not_ours() {
        // Not even if somebody calls it so: there, a request would be real.
        let t = tempfile::tempdir().unwrap();
        std::fs::write(t.path().join("a"), "a").unwrap();
        assert!(!is_ours(&open(t.path()).unwrap()).unwrap());
        let echo = Echo::default();
        assert!(Speaker::new(&echo, t.path()).is_err());
        let disk = t.path().metadata().unwrap().dev();
        let s = Speaker {
            echo: &echo,
            at: t.path(),
            disk,
        };
        let top = Path::new("");
        assert!(s.say(top, "a".as_ref(), Word::Went(What::File)).is_err());
        assert!(s.say(top, "b".as_ref(), Word::Came(What::File)).is_err());
        assert!(t.path().join("a").exists() && !t.path().join("b").exists());
    }

    #[test]
    fn only_our_own_requests_are_known() {
        let echo = Echo::default();
        echo.me.store(7, Relaxed);
        let up = || Ok(PathBuf::from("docs"));
        let w = |pid, name: &str| echo.word(pid, up, name.as_ref());
        assert_eq!(w(7, "a"), None);
        let now = ("docs".into(), "a".into(), Word::Went(What::File));
        *echo.word.lock().unwrap() = Some(now);
        assert_eq!(w(7, "a"), Some(Word::Went(What::File)));
        assert_eq!((w(8, "a"), w(7, "b")), (None, None));
        let other = echo.word(7, || Ok("other".into()), "a".as_ref());
        assert_eq!(other, None);
        // Such a one is refused, and does not go to the files.
        assert!(echo.speaks(7) && !echo.speaks(8));
    }
}
