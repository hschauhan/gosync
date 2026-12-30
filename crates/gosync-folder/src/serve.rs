// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The part that talks to the system: every request goes to the `Tree`.
//!
//! FreeBSD hands over one request at a time. So whatever may have to wait for
//! Drive is answered from a thread of its own.

use crate::tree::{Attr, Change, Tree, What};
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

/// For names in a listing that have no number yet.
const NO_NUMBER: u64 = 0xffff_ffff;

type Listing = Arc<Vec<(OsString, What)>>;

/// Serves the folder until it is dropped.
pub type Session = BackgroundSession;

struct Shown {
    tree: Tree,
    /// Folders that are being listed, as they were at the beginning.
    listings: Mutex<HashMap<u64, Listing>>,
    next: AtomicU64,
}

/// Shows the folder at `at` and serves it on a thread of its own until it is
/// unmounted.
pub fn show(tree: Tree, at: &Path) -> io::Result<BackgroundSession> {
    let mut config = Config::default();
    config.mount_options = vec![
        MountOption::FSName("gosync".into()),
        MountOption::DefaultPermissions,
        MountOption::NoSuid,
        // FreeBSD has device files only in /dev, and no option for it.
        #[cfg(target_os = "linux")]
        MountOption::NoDev,
    ];
    let shown = Shown {
        tree,
        listings: Mutex::default(),
        next: AtomicU64::new(1),
    };
    spawn_mount(shown, at, &config)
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

    fn lookup(&self, _: &Request, up: INodeNo, name: &OsStr, r: ReplyEntry) {
        entry(self.tree.lookup(up.0, name), r)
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
        _: &Request,
        ino: INodeNo,
        c: SetAttr,
        fh: Option<FileHandle>,
        _: bool,
        r: ReplyAttr,
    ) {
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
        _: &Request,
        up: INodeNo,
        name: &OsStr,
        mode: Mode,
        _: Mode,
        _: Owner,
        _: &[SecurityContext<'_>],
        r: ReplyEntry,
    ) {
        let mode = u32::from(mode.bits());
        entry(self.tree.make_folder(up.0, name, mode), r)
    }

    fn symlink(
        &self,
        _: &Request,
        up: INodeNo,
        name: &OsStr,
        to: &Path,
        _: Owner,
        _: &[SecurityContext<'_>],
        r: ReplyEntry,
    ) {
        entry(self.tree.make_link(up.0, name, to), r)
    }

    fn unlink(&self, _: &Request, up: INodeNo, name: &OsStr, r: ReplyEmpty) {
        empty(self.tree.delete(up.0, name, false), r)
    }

    fn rmdir(&self, _: &Request, up: INodeNo, name: &OsStr, r: ReplyEmpty) {
        empty(self.tree.delete(up.0, name, true), r)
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
        empty(self.tree.rename((up.0, name), (up2.0, name2), keep), r)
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
        _: &Request,
        ino: INodeNo,
        flags: OpenFlags,
        _: bool,
        r: ReplyOpen,
    ) {
        match self.tree.open(ino.0, writes(flags)) {
            Ok(fh) => r.opened(FileHandle(fh), FopenFlags::empty()),
            Err(e) => r.error(e.into()),
        }
    }

    fn create(
        &self,
        _: &Request,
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
        match self.tree.create(up.0, name, mode, new) {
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
        match self.tree.list(ino.0) {
            Ok(l) => {
                let fh = self.next.fetch_add(1, Relaxed);
                self.listings.lock().unwrap().insert(fh, Arc::new(l));
                r.opened(FileHandle(fh), FopenFlags::empty())
            }
            Err(e) => r.error(e.into()),
        }
    }

    fn readdir(
        &self,
        _: &Request,
        ino: INodeNo,
        fh: FileHandle,
        from: u64,
        mut r: ReplyDirectory,
    ) {
        let found = self.listings.lock().unwrap().get(&fh.0).cloned();
        let Some(list) = found else {
            return r.error(Errno::EBADF);
        };
        let dots = [
            (ino.0, FileType::Directory, OsStr::new(".")),
            (NO_NUMBER, FileType::Directory, OsStr::new("..")),
        ];
        let names = list.iter().map(|(n, w)| (NO_NUMBER, kind(*w), &**n));
        let all = dots.into_iter().chain(names).enumerate();
        for (i, (ino, kind, name)) in all.skip(from as usize) {
            if r.add(INodeNo(ino), i as u64 + 1, kind, name) {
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
