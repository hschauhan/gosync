// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The part that talks to the system: every request goes to the `Tree`.
//!
//! FreeBSD hands over one request at a time. So whatever may have to wait for
//! Drive is answered from a thread of its own.

use crate::echo::{self, Echo, Word};
use crate::reader;
use crate::tree::{Attr, Change, Tree, What, TOP};
use fuser::*;
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime};

/// How long the system may trust an answer. The engine works in the same
/// folder, so not for long.
const TTL: Duration = Duration::from_secs(1);

/// So much the system may read ahead of a program. Together with the read
/// itself it has to stay within `arrive::HEAD`.
const AHEAD: u32 = 64 * 1024;

/// The handles of the tree begin after this one.
const NO_HANDLE: u64 = 0;

/// For names in a listing that have no number yet.
const NO_NUMBER: u64 = 0xffff_ffff;

/// From here on numbers are for names that are gone, see `echo`.
const GONE: u64 = 1 << 62;

/// The name of the file system in the system's list of mounted ones.
pub const NAME: &str = "gosync";

/// A folder that is being listed. FreeBSD opens it once for a program, and
/// uses that again for every later listing. So each one from the beginning
/// looks anew. A name keeps its place, because somebody else may be in the
/// middle of it.
#[derive(Default)]
struct Listing {
    /// None: gone since then.
    names: Vec<Option<(OsString, What)>>,
}

impl Listing {
    fn renew(&mut self, now: Vec<(OsString, What)>) {
        let mut now: HashMap<_, _> = now.into_iter().collect();
        for place in &mut self.names {
            let old = place.take();
            *place = old.and_then(|(n, _)| now.remove_entry(&n));
        }
        self.names.extend(now.into_iter().map(Some))
    }

    /// What comes after so many places, with the number of the next one.
    fn from(
        &self,
        place: usize,
    ) -> impl Iterator<Item = (u64, &OsString, What)> {
        let all = self.names.iter().enumerate().skip(place);
        all.filter_map(|(i, n)| {
            n.as_ref().map(|(name, what)| (i as u64 + 1, name, *what))
        })
    }
}

/// Serves the folder until it is dropped.
pub type Session = BackgroundSession;

struct Shown {
    tree: Tree,
    /// Folders that are being listed.
    listings: Mutex<HashMap<u64, Listing>>,
    next: AtomicU64,
    echo: Arc<Echo>,
}

impl Shown {
    /// Whether this is one of our own requests, which change nothing. An error
    /// if it is, but does not fit any more.
    fn word(
        &self,
        q: &Request,
        up: INodeNo,
        name: &OsStr,
    ) -> io::Result<Option<Word>> {
        let word = self.echo.word(q.pid(), || self.tree.path(up.0), name);
        if word.is_none() && self.echo.speaks(q.pid()) {
            return Err(io::Error::from_raw_os_error(libc::ESTALE));
        }
        Ok(word)
    }

    /// A program itself has done something to this name.
    fn done<T>(&self, up: INodeNo, name: &OsStr, r: &io::Result<T>) {
        if let (Ok(_), Ok(dir)) = (r, self.tree.path(up.0)) {
            self.echo.done(&self.tree, &dir.join(name))
        }
    }

    /// What has been there until a moment ago.
    fn gone(&self, what: What) -> io::Result<Attr> {
        let ino = GONE + self.next.fetch_add(1, Relaxed);
        let mode = if what == What::Folder { 0o755 } else { 0o644 };
        let top = self.tree.attr(TOP)?;
        Ok(Attr {
            ino,
            what,
            mode,
            size: 0,
            links: 1,
            ..top
        })
    }

    /// Makes something, or only says so if it is there already.
    fn make(
        &self,
        q: &Request,
        up: INodeNo,
        name: &OsStr,
        what: What,
        f: impl FnOnce() -> io::Result<Attr>,
    ) -> io::Result<Attr> {
        match self.word(q, up, name)? {
            Some(_) => self.there(up, name, what),
            None => {
                let made = f();
                self.done(up, name, &made);
                made
            }
        }
    }

    fn there(&self, up: INodeNo, name: &OsStr, w: What) -> io::Result<Attr> {
        let a = self.tree.lookup(up.0, name)?;
        if a.what != w {
            self.tree.forget(a.ino, 1);
            return Err(io::Error::from_raw_os_error(libc::ESTALE));
        }
        Ok(a)
    }

    fn delete(
        &self,
        q: &Request,
        up: INodeNo,
        name: &OsStr,
        folder: bool,
    ) -> io::Result<()> {
        if self.word(q, up, name)?.is_some() {
            return Ok(());
        }
        let done = self.tree.delete(up.0, name, folder);
        self.done(up, name, &done);
        done
    }
}

/// Shows the folder at `at` and serves it on a thread of its own until it is
/// unmounted.
pub fn show(tree: Tree, at: &Path) -> io::Result<BackgroundSession> {
    let mut config = Config::default();
    config.mount_options = vec![
        MountOption::FSName(NAME.into()),
        MountOption::DefaultPermissions,
        MountOption::NoSuid,
        // FreeBSD has device files only in /dev, and no option for it.
        #[cfg(target_os = "linux")]
        MountOption::NoDev,
    ];
    let echo = Arc::new(Echo::default());
    let (weak, bell) = (tree.weak(), tree.on_change());
    let shown = Shown {
        tree,
        listings: Mutex::default(),
        next: AtomicU64::new(1),
        echo: echo.clone(),
    };
    let session = spawn_mount(shown, at, &config)?;
    let at = at.to_path_buf();
    thread::spawn(move || echo::run(echo, weak, at, bell));
    Ok(session)
}

fn kind(w: What) -> FileType {
    match w {
        What::Folder => FileType::Directory,
        What::File => FileType::RegularFile,
        What::Link => FileType::Symlink,
    }
}

fn attr(a: &Attr) -> FileAttr {
    FileAttr {
        ino: INodeNo(a.ino),
        size: a.size,
        blocks: a.blocks,
        atime: a.accessed,
        mtime: a.modified,
        ctime: a.changed,
        crtime: a.changed,
        kind: kind(a.what),
        perm: a.mode as u16,
        nlink: a.links,
        uid: a.uid,
        gid: a.gid,
        rdev: 0,
        blksize: 65536,
        flags: 0,
    }
}

/// The answer to a request for a name.
fn entry(found: io::Result<Attr>, r: ReplyEntry) {
    match found {
        Ok(a) => r.entry(&TTL, &attr(&a), Generation(0)),
        Err(e) => r.error(e.into()),
    }
}

fn empty(done: io::Result<()>, r: ReplyEmpty) {
    match done {
        Ok(()) => r.ok(),
        Err(e) => r.error(e.into()),
    }
}

fn writes(flags: OpenFlags) -> bool {
    !matches!(flags.acc_mode(), OpenAccMode::O_RDONLY)
}

impl Filesystem for Shown {
    fn init(&mut self, _: &Request, c: &mut KernelConfig) -> io::Result<()> {
        // The system reads ahead on its own. With more than this, a look at
        // the beginning of a file would download all of it.
        if let Err(most) = c.set_max_readahead(AHEAD) {
            let _ = c.set_max_readahead(most);
        }
        Ok(())
    }

    fn lookup(&self, q: &Request, up: INodeNo, name: &OsStr, r: ReplyEntry) {
        let found = match self.word(q, up, name) {
            Ok(Some(Word::Went(what))) => self.gone(what),
            Ok(Some(Word::Came(_) | Word::Hello)) => {
                Err(io::Error::from_raw_os_error(libc::ENOENT))
            }
            Ok(Some(Word::Changed) | None) => self.tree.lookup(up.0, name),
            Err(e) => Err(e),
        };
        entry(found, r)
    }

    fn forget(&self, _: &Request, ino: INodeNo, times: u64) {
        self.tree.forget(ino.0, times)
    }

    fn getattr(
        &self,
        _: &Request,
        ino: INodeNo,
        _: Option<FileHandle>,
        r: ReplyAttr,
    ) {
        match self.tree.attr(ino.0) {
            Ok(a) => r.attr(&TTL, &attr(&a)),
            Err(e) => r.error(e.into()),
        }
    }

    fn setattr(
        &self,
        q: &Request,
        ino: INodeNo,
        c: SetAttr,
        fh: Option<FileHandle>,
        _: bool,
        r: ReplyAttr,
    ) {
        if self.echo.speaks(q.pid()) {
            return match self.tree.attr(ino.0) {
                Ok(a) => r.attr(&TTL, &attr(&a)),
                Err(e) => r.error(e.into()),
            };
        }
        let when = |t: TimeOrNow| match t {
            TimeOrNow::SpecificTime(t) => t,
            TimeOrNow::Now => SystemTime::now(),
        };
        let change = Change {
            size: c.size,
            mode: c.mode.map(|m| u32::from(m.bits())),
            uid: c.uid,
            gid: c.gid,
            accessed: c.atime.map(when),
            modified: c.mtime.map(when),
        };
        let (tree, fh) = (self.tree.clone(), fh.map(|f| f.0));
        let waits = tree.change_waits(ino.0, &change);
        let go = move || match tree.change(ino.0, fh, &change) {
            Ok(a) => r.attr(&TTL, &attr(&a)),
            Err(e) => r.error(e.into()),
        };
        if waits {
            thread::spawn(go);
        } else {
            go()
        }
    }

    fn readlink(&self, _: &Request, ino: INodeNo, r: ReplyData) {
        match self.tree.read_link(ino.0) {
            Ok(p) => r.data(p.as_os_str().as_encoded_bytes()),
            Err(e) => r.error(e.into()),
        }
    }

    fn mkdir(
        &self,
        q: &Request,
        up: INodeNo,
        name: &OsStr,
        mode: Mode,
        _: Mode,
        _: Owner,
        _: &[SecurityContext<'_>],
        r: ReplyEntry,
    ) {
        let mode = u32::from(mode.bits());
        let make = || self.tree.make_folder(up.0, name, mode);
        entry(self.make(q, up, name, What::Folder, make), r)
    }

    fn symlink(
        &self,
        q: &Request,
        up: INodeNo,
        name: &OsStr,
        to: &Path,
        _: Owner,
        _: &[SecurityContext<'_>],
        r: ReplyEntry,
    ) {
        let make = || self.tree.make_link(up.0, name, to);
        entry(self.make(q, up, name, What::Link, make), r)
    }

    fn unlink(&self, q: &Request, up: INodeNo, name: &OsStr, r: ReplyEmpty) {
        empty(self.delete(q, up, name, false), r)
    }

    fn rmdir(&self, q: &Request, up: INodeNo, name: &OsStr, r: ReplyEmpty) {
        empty(self.delete(q, up, name, true), r)
    }

    fn rename(
        &self,
        _: &Request,
        up: INodeNo,
        name: &OsStr,
        up2: INodeNo,
        name2: &OsStr,
        flags: RenameFlags,
        _: Option<Owner>,
        r: ReplyEmpty,
    ) {
        #[cfg(target_os = "linux")]
        let (keep, other) = (
            flags.contains(RenameFlags::RENAME_NOREPLACE),
            !(flags - RenameFlags::RENAME_NOREPLACE).is_empty(),
        );
        #[cfg(not(target_os = "linux"))]
        let (keep, other) = (false, !flags.is_empty());
        if other {
            return r.error(Errno::EINVAL);
        }
        let from = self.tree.path(up.0).map(|p| p.join(name));
        let to = self.tree.path(up2.0).map(|p| p.join(name2));
        let done = self.tree.rename((up.0, name), (up2.0, name2), keep);
        if let (Ok(()), Ok(from), Ok(to)) = (&done, from, to) {
            self.echo.renamed(&from, &to);
        }
        self.done(up, name, &done);
        self.done(up2, name2, &done);
        empty(done, r)
    }

    fn link(
        &self,
        _: &Request,
        _: INodeNo,
        _: INodeNo,
        _: &OsStr,
        r: ReplyEntry,
    ) {
        // One file in two places does not exist on Drive.
        r.error(Errno::EPERM)
    }

    fn open(
        &self,
        q: &Request,
        ino: INodeNo,
        flags: OpenFlags,
        _: bool,
        r: ReplyOpen,
    ) {
        // It gets the picture of an unknown file, and nothing is downloaded.
        let away = self.tree.is_away(ino.0);
        if away && reader::by_itself(q.pid()) {
            return r.error(Errno::EACCES);
        }
        // To find out what kind of file it is, if the name does not say it.
        let manager = away && reader::is_file_manager(q.pid());
        match self.tree.open_for(ino.0, writes(flags), manager) {
            Ok(fh) => r.opened(FileHandle(fh), FopenFlags::empty()),
            Err(e) => r.error(e.into()),
        }
    }

    fn create(
        &self,
        q: &Request,
        up: INodeNo,
        name: &OsStr,
        mode: Mode,
        _: Mode,
        flags: OpenFlags,
        _: bool,
        _: Owner,
        _: &[SecurityContext<'_>],
        r: ReplyCreate,
    ) {
        let new = flags.0 & libc::O_EXCL != 0;
        let mode = u32::from(mode.bits());
        let made = match self.word(q, up, name) {
            // Nobody reads or writes it, so it needs no handle.
            Ok(Some(_)) => {
                self.there(up, name, What::File).map(|a| (a, NO_HANDLE))
            }
            Ok(None) => {
                let made = self.tree.create(up.0, name, mode, new);
                self.done(up, name, &made);
                made
            }
            Err(e) => Err(e),
        };
        match made {
            Ok((a, fh)) => r.created(
                &TTL,
                &attr(&a),
                Generation(0),
                FileHandle(fh),
                FopenFlags::empty(),
            ),
            Err(e) => r.error(e.into()),
        }
    }

    fn read(
        &self,
        _: &Request,
        _: INodeNo,
        fh: FileHandle,
        from: u64,
        len: u32,
        _: OpenFlags,
        _: Option<LockOwner>,
        r: ReplyData,
    ) {
        let tree = self.tree.clone();
        let waits = tree.waits(fh.0);
        let go = move || match tree.read(fh.0, from, len.into()) {
            Ok(d) => r.data(&d),
            Err(e) => r.error(e.into()),
        };
        if waits {
            thread::spawn(go);
        } else {
            go()
        }
    }

    fn write(
        &self,
        _: &Request,
        _: INodeNo,
        fh: FileHandle,
        from: u64,
        data: &[u8],
        _: WriteFlags,
        _: OpenFlags,
        _: Option<LockOwner>,
        r: ReplyWrite,
    ) {
        let (tree, len) = (self.tree.clone(), data.len() as u32);
        let go = move |data: &[u8]| match tree.write(fh.0, from, data) {
            Ok(()) => r.written(len),
            Err(e) => r.error(e.into()),
        };
        if self.tree.waits(fh.0) {
            let data = data.to_vec();
            thread::spawn(move || go(&data));
        } else {
            go(data)
        }
    }

    fn flush(
        &self,
        _: &Request,
        _: INodeNo,
        _: FileHandle,
        _: LockOwner,
        r: ReplyEmpty,
    ) {
        // Nothing is kept back here.
        r.ok()
    }

    fn release(
        &self,
        _: &Request,
        _: INodeNo,
        fh: FileHandle,
        _: OpenFlags,
        _: Option<LockOwner>,
        _: bool,
        r: ReplyEmpty,
    ) {
        self.tree.close(fh.0);
        r.ok()
    }

    fn fsync(
        &self,
        _: &Request,
        _: INodeNo,
        fh: FileHandle,
        _: bool,
        r: ReplyEmpty,
    ) {
        empty(self.tree.sync(fh.0), r)
    }

    fn opendir(&self, _: &Request, ino: INodeNo, _: OpenFlags, r: ReplyOpen) {
        // An error is told now. The list itself is made when somebody reads it.
        if let Err(e) = self.tree.attr(ino.0) {
            return r.error(e.into());
        }
        let fh = self.next.fetch_add(1, Relaxed);
        let mut all = self.listings.lock().unwrap();
        all.insert(fh, Listing::default());
        r.opened(FileHandle(fh), FopenFlags::empty())
    }

    fn readdir(
        &self,
        _: &Request,
        ino: INodeNo,
        fh: FileHandle,
        from: u64,
        mut r: ReplyDirectory,
    ) {
        let mut all = self.listings.lock().unwrap();
        let Some(list) = all.get_mut(&fh.0) else {
            return r.error(Errno::EBADF);
        };
        if from == 0 {
            // First, so that nothing is missed that comes in between.
            if let Ok(p) = self.tree.path(ino.0) {
                let names = || self.tree.names(&p).unwrap_or_default();
                self.echo.listed(p.clone(), names)
            }
            match self.tree.list(ino.0) {
                Ok(now) => list.renew(now),
                Err(e) => return r.error(e.into()),
            }
        }
        let folder = FileType::Directory;
        for (i, name) in [".", ".."].iter().enumerate().skip(from as usize) {
            let ino = if i == 0 { ino.0 } else { NO_NUMBER };
            if r.add(INodeNo(ino), i as u64 + 1, folder, name) {
                return r.ok();
            }
        }
        for (next, name, what) in list.from(from.saturating_sub(2) as usize) {
            if r.add(INodeNo(NO_NUMBER), next + 2, kind(what), name) {
                break;
            }
        }
        r.ok()
    }

    fn releasedir(
        &self,
        _: &Request,
        _: INodeNo,
        fh: FileHandle,
        _: OpenFlags,
        r: ReplyEmpty,
    ) {
        self.listings.lock().unwrap().remove(&fh.0);
        r.ok()
    }

    fn statfs(&self, _: &Request, _: INodeNo, r: ReplyStatfs) {
        // The types differ between the systems.
        #[allow(clippy::unnecessary_cast)]
        match self.tree.disk() {
            Ok(s) => r.statfs(
                s.f_blocks as u64,
                s.f_bfree as u64,
                s.f_bavail as u64,
                s.f_files as u64,
                s.f_ffree as u64,
                s.f_frsize as u32,
                255,
                s.f_frsize as u32,
            ),
            Err(e) => r.error(e.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_keeps_its_place_in_the_listing() {
        let names = |l: &[&str]| {
            l.iter().map(|n| (OsString::from(n), What::File)).collect()
        };
        let mut l = Listing::default();
        l.renew(names(&["a", "b", "c"]));
        let place = |l: &Listing, name: &str| {
            l.from(0).find(|f| f.1 == name).map(|f| f.0)
        };
        let (b, c) = (place(&l, "b"), place(&l, "c"));
        // Somebody has read up to b. Now a and b go, and d is new.
        l.renew(names(&["c", "d"]));
        assert_eq!((place(&l, "b"), place(&l, "c")), (None, c));
        let rest: Vec<_> = l.from(b.unwrap() as usize).collect();
        assert!(rest.iter().any(|f| f.1 == "d"), "{rest:?}");
        assert_eq!(l.from(0).count(), 2);
        l.renew(vec![]);
        assert_eq!(l.from(0).count(), 0);
    }
}
