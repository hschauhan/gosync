// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The shown folder, the engine and a pretended Drive together. Nothing is
//! mounted here: the tests call what the system would call.
#![cfg(unix)]

use gosync_core::local::Mark;
use gosync_core::pretend::Fake;
use gosync_core::{Engine, Kind, Mode, Options, Report};
use gosync_folder::arrive::HEAD;
use gosync_folder::tree::{Attr, Change, Freed, What, TOP};
use gosync_folder::{Source, Tree};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// What came from Drive, and what goes wrong with it.
#[derive(Default)]
struct Net {
    pieces: Mutex<Vec<(u64, u64)>>,
    wholes: AtomicU64,
    /// So many bytes come, then the download waits. 0: no limit.
    gate: AtomicU64,
    offline: AtomicBool,
    garble: AtomicBool,
    /// Happens while Drive is asked whether it has a file.
    meanwhile: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

struct Pretended(Fake, Arc<Net>);

impl Pretended {
    fn content(&self, mark: &Mark) -> io::Result<Vec<u8>> {
        if self.1.offline.load(SeqCst) {
            return Err(io::Error::from_raw_os_error(libc::ENETUNREACH));
        }
        let d = self.0.d();
        match d.items.get(&mark.id) {
            Some((f, data)) if f.md5.as_ref() == Some(&mark.md5) => {
                Ok(data.clone())
            }
            _ => Err(io::Error::from_raw_os_error(libc::ESTALE)),
        }
    }
}

impl Source for Pretended {
    fn safe(&self, mark: &Mark) -> io::Result<bool> {
        if self.1.offline.load(SeqCst) {
            return Err(io::Error::from_raw_os_error(libc::ENETUNREACH));
        }
        let safe = self.0.d().is_safe(&mark.id, &mark.md5);
        if let Some(f) = self.1.meanwhile.lock().unwrap().take() {
            f()
        }
        Ok(safe)
    }

    fn piece(&self, mark: &Mark, from: u64, len: u64) -> io::Result<Vec<u8>> {
        let data = self.content(mark)?;
        self.1.pieces.lock().unwrap().push((from, len));
        Ok(data[from as usize..(from + len) as usize].to_vec())
    }

    fn whole(
        &self,
        mark: &Mark,
        to: &mut File,
        tell: &dyn Fn(u64),
    ) -> io::Result<()> {
        let mut data = self.content(mark)?;
        self.1.wholes.fetch_add(1, SeqCst);
        if self.1.garble.load(SeqCst) {
            data[0] ^= 1
        }
        let mut at = to.seek(SeekFrom::End(0))? as usize;
        while at < data.len() {
            let gate = self.1.gate.load(SeqCst) as usize;
            if gate > 0 && at >= gate {
                if self.1.offline.load(SeqCst) {
                    return Err(io::Error::from_raw_os_error(
                        libc::ENETUNREACH,
                    ));
                }
                std::thread::sleep(Duration::from_millis(1));
                continue;
            }
            let end = (at + 64 * 1024).min(data.len());
            to.write_all(&data[at..end])?;
            at = end;
            tell(at as u64)
        }
        Ok(())
    }
}

struct World {
    drive: Fake,
    net: Arc<Net>,
    dir: tempfile::TempDir,
    tree: Tree,
}

/// Content that is different everywhere.
fn big(seed: u8, len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| (i / 251) as u8 ^ (i % 253) as u8 ^ seed)
        .collect()
}

const MB: usize = 1024 * 1024;

impl World {
    /// Everything is on Drive only.
    fn new(files: &[(&str, &[u8])]) -> World {
        let drive = Fake::default();
        for (path, data) in files {
            let (up, name) = match path.split_once('/') {
                Some((up, name)) => {
                    let mut d = drive.d();
                    if !d.items.contains_key(up) {
                        d.put(up, "root", up, Kind::Folder, b"");
                    }
                    (up, name)
                }
                None => ("root", *path),
            };
            let id = path.replace('/', "-");
            drive.d().put(&id, up, name, Kind::File, data);
        }
        let dir = tempfile::tempdir().unwrap();
        let hidden = dir.path().join("hidden");
        fs::create_dir(&hidden).unwrap();
        engine(&drive, &dir).sync().unwrap();
        let net = Arc::new(Net::default());
        let from = Box::new(Pretended(drive.clone(), net.clone()));
        let tree = Tree::new(&hidden, from).unwrap();
        World {
            drive,
            net,
            dir,
            tree,
        }
    }

    fn hidden(&self, p: &str) -> PathBuf {
        self.dir.path().join("hidden").join(p)
    }

    fn sync(&self) -> Report {
        let r = engine(&self.drive, &self.dir).sync().unwrap();
        assert!(r.failed.is_empty(), "{r:?}");
        r
    }

    /// The folder that something is in, and its name.
    fn at<'a>(&self, path: &'a str) -> (u64, &'a OsStr) {
        let (up, name) = path.rsplit_once('/').unwrap_or(("", path));
        let mut ino = TOP;
        for part in up.split('/').filter(|p| !p.is_empty()) {
            ino = self.tree.lookup(ino, OsStr::new(part)).unwrap().ino
        }
        (ino, OsStr::new(name))
    }

    fn attr(&self, path: &str) -> io::Result<Attr> {
        let (up, name) = self.at(path);
        self.tree.lookup(up, name)
    }

    fn open(&self, path: &str, write: bool) -> u64 {
        let ino = self.attr(path).unwrap().ino;
        self.tree.open(ino, write).unwrap()
    }

    fn read(&self, path: &str) -> io::Result<Vec<u8>> {
        let size = self.attr(path)?.size;
        let fh = self.open(path, false);
        let mut out = vec![];
        let end = loop {
            match self.tree.read(fh, out.len() as u64, 100_000) {
                Ok(d) if d.is_empty() => break Ok(out),
                Ok(d) => out.extend(d),
                Err(e) => break Err(e),
            }
        };
        self.tree.close(fh);
        if let Ok(d) = &end {
            assert_eq!(d.len() as u64, size, "{path}")
        }
        end
    }

    /// As most programs save: a new file, or the old one made empty first.
    fn save(&self, path: &str, data: &[u8]) {
        let (up, name) = self.at(path);
        let fh = match self.tree.lookup(up, name) {
            Ok(a) => {
                let fh = self.tree.open(a.ino, true).unwrap();
                let c = Change {
                    size: Some(0),
                    ..Default::default()
                };
                assert!(!self.tree.change_waits(a.ino, &c));
                self.tree.change(a.ino, None, &c).unwrap();
                fh
            }
            Err(_) => match self.tree.create(up, name, 0o644, true) {
                Ok(new) => new.1,
                // It was deleted here, and just now it came back from Drive.
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    return self.save(path, data)
                }
                Err(e) => panic!("{path}: {e}"),
            },
        };
        self.tree.write(fh, 0, data).unwrap();
        self.tree.sync(fh).unwrap();
        self.tree.close(fh)
    }

    /// Frees a file that GoSync knows with this content.
    fn free(&self, path: &str, known: &[u8]) -> io::Result<Freed> {
        let id = path.replace('/', "-");
        let f = self.drive.d().items[&id].0.clone();
        let mark = Mark {
            id,
            md5: {
                let at = self.dir.path().join("known");
                fs::write(&at, known).unwrap();
                gosync_core::local::hash_file(&at).unwrap()
            },
            size: known.len() as u64,
            modified_ms: f.modified_ms,
        };
        self.tree.free(std::path::Path::new(path), &mark)
    }

    fn away(&self, path: &str) -> bool {
        Mark::read(&self.hidden(path)).is_some()
    }

    /// Bytes that came in pieces, and downloads of whole files.
    fn traffic(&self) -> (u64, u64) {
        let pieces = self.net.pieces.lock().unwrap();
        (
            pieces.iter().map(|p| p.1).sum(),
            self.net.wholes.load(SeqCst),
        )
    }

    /// What is in the folder, as a program sees it.
    fn all(&self) -> BTreeMap<String, Option<Vec<u8>>> {
        let mut out = BTreeMap::new();
        let mut todo = vec![String::new()];
        while let Some(dir) = todo.pop() {
            let ino = if dir.is_empty() {
                TOP
            } else {
                self.attr(&dir).unwrap().ino
            };
            for (name, what) in self.tree.list(ino).unwrap() {
                let name = name.into_string().unwrap();
                let p = gosync_core::local::join(&dir, &name);
                if what == What::Folder {
                    out.insert(p.clone(), None);
                    todo.push(p)
                } else {
                    out.insert(p.clone(), Some(self.read(&p).unwrap()));
                }
            }
        }
        out
    }

    /// The same for Drive.
    fn on_drive(&self) -> BTreeMap<String, Option<Vec<u8>>> {
        let d = self.drive.d();
        let path = |id: &str| {
            let (mut parts, mut at) = (vec![], id.to_string());
            while at != "root" {
                let f = &d.items[&at].0;
                parts.insert(0, f.name.clone());
                at = f.parent.clone().unwrap();
            }
            parts.join("/")
        };
        d.items
            .iter()
            .filter(|(id, _)| *id != "root" && !d.in_trash(id))
            .map(|(id, (f, data))| {
                let file = f.kind == Kind::File;
                (path(id), file.then(|| data.clone()))
            })
            .collect()
    }
}

fn engine(drive: &Fake, dir: &tempfile::TempDir) -> Engine<Fake> {
    let o = Options {
        mode: Mode::TwoWay,
        on_demand: true,
        ..Default::default()
    };
    let record = dir.path().join("record.db");
    Engine::new(drive.clone(), &record, &dir.path().join("hidden"), o).unwrap()
}

fn code<T: std::fmt::Debug>(r: io::Result<T>) -> i32 {
    r.unwrap_err().raw_os_error().unwrap()
}

/// Waits for something that another thread does.
fn until(what: &str, ok: impl Fn() -> bool) {
    let t = Instant::now();
    while !ok() {
        assert!(t.elapsed().as_secs() < 20, "waited too long: {what}");
        std::thread::sleep(Duration::from_millis(1))
    }
}

#[test]
fn shows_real_sizes_without_a_download() {
    let w = World::new(&[("a.txt", b"12345"), ("dir/big", &big(1, MB))]);
    let a = w.attr("a.txt").unwrap();
    assert_eq!((a.what, a.size), (What::File, 5));
    assert!(a.blocks > 0, "a file without a block looks like a hole");
    let ms = Mark::read(&w.hidden("a.txt")).unwrap().modified_ms;
    let shown = a.modified.duration_since(UNIX_EPOCH).unwrap();
    assert_eq!(shown.as_millis() as i64, ms);
    assert_eq!(w.attr("dir/big").unwrap().size, MB as u64);
    let mut names = w.tree.list(TOP).unwrap();
    names.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        names,
        [("a.txt".into(), What::File), ("dir".into(), What::Folder)]
    );
    assert_eq!(w.traffic(), (0, 0));
}

#[test]
fn a_look_at_the_beginning_downloads_nothing() {
    let data = big(2, MB);
    let w = World::new(&[("big", &data)]);
    for _ in 0..3 {
        let fh = w.open("big", false);
        assert_eq!(w.tree.read(fh, 0, 16384).unwrap(), data[..16384]);
        assert_eq!(
            w.tree.read(fh, 65536, 131072).unwrap(),
            data[65536..][..131072]
        );
        w.tree.close(fh);
    }
    assert_eq!(w.traffic(), (HEAD, 0), "and Drive is asked only once");
    assert!(w.away("big"));
}

/// It does not know every ending. The user has just freed such a file, or only
/// opens the folder.
#[test]
fn a_file_manager_brings_no_small_files() {
    let w = World::new(&[("a.gdb", b"set x = 1"), ("b", b"bb")]);
    let ino = w.attr("a.gdb").unwrap().ino;
    let look = || {
        let fh = w.tree.open_for(ino, false, true).unwrap();
        let all = w.tree.read(fh, 0, 131072);
        w.tree.close(fh);
        all
    };
    for _ in 0..3 {
        assert_eq!(look().unwrap(), b"set x = 1");
    }
    assert_eq!(w.traffic(), (9, 0), "and Drive is asked only once");
    std::thread::sleep(Duration::from_millis(300));
    assert!(w.away("a.gdb"));
    // Opened by a program, also while the file manager has it open.
    let fh = w.tree.open_for(ino, false, true).unwrap();
    assert_eq!(w.read("a.gdb").unwrap(), b"set x = 1");
    until("the file is here", || !w.away("a.gdb"));
    assert_eq!(w.tree.read(fh, 4, 100).unwrap(), b"x = 1");
    w.tree.close(fh);
    // Freed again: that is what it was about.
    assert!(matches!(w.free("a.gdb", b"set x = 1"), Ok(Freed::Yes(9))));
    assert_eq!(look().unwrap(), b"set x = 1");
    std::thread::sleep(Duration::from_millis(300));
    assert!(w.away("a.gdb"));
    // What it writes is an edit like any other.
    let ino = w.attr("b").unwrap().ino;
    let fh = w.tree.open_for(ino, true, true).unwrap();
    w.tree.write(fh, 0, b"B").unwrap();
    w.tree.close(fh);
    assert!(!w.away("b"));
    assert_eq!(w.read("b").unwrap(), b"Bb");
}

#[test]
fn a_file_that_was_read_is_here() {
    let data = big(3, 3 * MB + 7);
    let w = World::new(&[("big", &data), ("small", b"small"), ("0", b"")]);
    assert_eq!(w.read("big").unwrap(), data);
    until("the file is here", || !w.away("big"));
    assert_eq!(w.read("small").unwrap(), b"small");
    until("the small one too", || !w.away("small"));
    assert_eq!(w.read("0").unwrap(), b"");
    let wholes = w.traffic().1;
    w.net.offline.store(true, SeqCst);
    assert_eq!(w.read("big").unwrap(), data);
    let writes = w.drive.d().writes;
    w.sync();
    w.sync();
    assert_eq!(w.drive.d().writes, writes, "nothing to send");
    assert!(!w.away("big"), "it stays here");
    assert_eq!(w.traffic().1, wholes);
}

#[test]
fn gives_out_what_has_arrived() {
    let data = big(4, 20 * MB);
    let w = World::new(&[("film", &data)]);
    w.net.gate.store(MB as u64, SeqCst);
    let fh = w.open("film", false);
    let at = 512 * 1024;
    assert_eq!(
        w.tree.read(fh, at, 4096).unwrap(),
        data[at as usize..][..4096]
    );
    assert!(w.away("film"), "the rest is not here yet");
    // far ahead: only that piece, and what is next to it comes along
    let far = 15 * MB;
    for at in [far, far + 4096, 20 * MB - 10] {
        let end = (at + 4096).min(data.len());
        assert_eq!(w.tree.read(fh, at as u64, 4096).unwrap(), data[at..end]);
    }
    let pieces = w.net.pieces.lock().unwrap().clone();
    assert_eq!(pieces.len(), 2, "{pieces:?}");
    // past the end
    assert!(w.tree.read(fh, 20 * MB as u64, 10).unwrap().is_empty());
    w.net.gate.store(0, SeqCst);
    until("all of it", || !w.away("film"));
    assert_eq!(w.tree.read(fh, 0, 21 * MB as u64).unwrap(), data);
    assert_eq!(w.traffic().1, 1);
}

#[test]
fn an_edit_in_the_middle() {
    let mut data = big(5, 2 * MB);
    let w = World::new(&[("big", &data)]);
    let old = w.open("big", false);
    let fh = w.open("big", true);
    assert!(w.tree.waits(fh));
    w.tree.write(fh, MB as u64, b"edited").unwrap();
    data[MB..MB + 6].copy_from_slice(b"edited");
    assert!(!w.tree.waits(fh));
    // whoever had it open sees the edit
    assert_eq!(w.tree.read(old, MB as u64, 6).unwrap(), b"edited");
    w.tree.close(fh);
    w.tree.close(old);
    w.sync();
    assert_eq!(w.on_drive()["big"].as_ref(), Some(&data));
    assert_eq!(w.all(), w.on_drive());
}

#[test]
fn a_new_size() {
    let data = big(6, MB);
    let w = World::new(&[("a", &data), ("b", &data), ("c", &data)]);
    let size = |n: usize| Change {
        size: Some(n as u64),
        ..Default::default()
    };
    let ino = |p: &str| w.attr(p).unwrap().ino;
    let a = w.tree.change(ino("a"), None, &size(0)).unwrap();
    assert_eq!(a.size, 0);
    w.tree.change(ino("b"), None, &size(MB)).unwrap();
    assert_eq!(w.traffic(), (0, 0), "nothing is needed for that");
    assert!(w.tree.change_waits(ino("c"), &size(100)));
    assert_eq!(w.tree.change(ino("c"), None, &size(100)).unwrap().size, 100);
    w.sync();
    let d = w.on_drive();
    assert_eq!(d["a"].as_deref(), Some(&b""[..]));
    assert_eq!(d["b"].as_ref(), Some(&data));
    assert_eq!(d["c"].as_deref(), Some(&data[..100]));
}

#[test]
fn saving_over_it_needs_no_download() {
    let w = World::new(&[("a.txt", &big(7, MB)), ("b.txt", &big(8, MB))]);
    let id = w.drive.d().id("a.txt");
    w.save("a.txt", b"new");
    // or a second file that is renamed
    w.save("b.tmp", b"newer");
    let (from, to) = (w.at("b.tmp"), w.at("b.txt"));
    w.tree.rename(from, to, false).unwrap();
    assert_eq!(w.read("b.txt").unwrap(), b"newer");
    w.sync();
    assert_eq!(w.traffic(), (0, 0));
    assert_eq!(w.drive.d().id("a.txt"), id, "still the same file");
    assert_eq!(w.on_drive()["a.txt"].as_deref(), Some(&b"new"[..]));
    assert_eq!(w.all(), w.on_drive());
}

#[test]
fn moving_and_deleting_needs_no_download() {
    let w = World::new(&[
        ("a", b"a"),
        ("dir/b", b"b"),
        ("dir/c", b"c"),
        ("gone/d", b"d"),
    ]);
    let t = &w.tree;
    let new = t.make_folder(TOP, OsStr::new("new"), 0o755).unwrap();
    assert_eq!(new.what, What::Folder);
    t.rename(w.at("a"), w.at("new/a2"), false).unwrap();
    t.rename(w.at("dir"), w.at("new/dir"), false).unwrap();
    // not over something, if the program says so
    let (b, c) = (w.at("new/dir/b"), w.at("new/dir/c"));
    assert_eq!(code(t.rename(b, c, true)), libc::EEXIST);
    let (up, name) = w.at("gone/d");
    assert_eq!(
        code(t.delete(TOP, OsStr::new("gone"), true)),
        libc::ENOTEMPTY
    );
    t.delete(up, name, false).unwrap();
    assert_eq!(code(w.attr("gone/d")), libc::ENOENT);
    t.delete(TOP, OsStr::new("gone"), true).unwrap();
    w.sync();
    assert_eq!(w.traffic(), (0, 0));
    let names: Vec<_> = w.on_drive().into_keys().collect();
    assert_eq!(
        names,
        [
            "gone",
            "gone/d",
            "new",
            "new/a2",
            "new/dir",
            "new/dir/b",
            "new/dir/c"
        ]
    );
    // What was deleted here is on Drive only now.
    assert_eq!(w.drive.d().trashed(), 0);
    assert!(w.away("gone/d"));
    assert_eq!(w.all(), w.on_drive());
}

#[test]
fn moved_while_it_arrives() {
    let data = big(9, 2 * MB);
    let w = World::new(&[("dir/big", &data), ("gone", &data)]);
    w.net.gate.store(300_000, SeqCst);
    let (fh, gone) = (w.open("dir/big", true), w.open("gone", false));
    for f in [fh, gone] {
        assert_eq!(w.tree.read(f, 300_000, 10).unwrap(), data[300_000..][..10]);
    }
    w.tree.rename(w.at("dir"), w.at("dir2"), false).unwrap();
    w.tree.delete(TOP, OsStr::new("gone"), false).unwrap();
    w.net.gate.store(0, SeqCst);
    until("it is at the new place", || w.hidden("dir2/big").is_file());
    // It was deleted, but whoever has it open can read on.
    assert_eq!(w.tree.read(gone, 0, 3 * MB as u64).unwrap(), data);
    assert!(!w.hidden("gone").exists());
    w.tree.write(fh, 0, b"new").unwrap();
    w.sync();
    assert_eq!(&w.on_drive()["dir2/big"].as_ref().unwrap()[..3], b"new");
    assert!(w.on_drive()["gone"].as_ref() == Some(&data) && w.away("gone"));
}

#[test]
fn a_new_version_while_the_old_one_arrives() {
    let (old, new) = (big(10, 2 * MB), big(11, MB));
    let w = World::new(&[("big", &old)]);
    w.net.gate.store(300_000, SeqCst);
    let fh = w.open("big", true);
    let ino = w.attr("big").unwrap().ino;
    assert_eq!(w.tree.read(fh, 300_000, 9).unwrap(), old[300_000..][..9]);
    w.drive.d().edit("big", &new);
    w.sync();
    w.net.gate.store(0, SeqCst);
    // The old version must not take the place of the new one. And whoever
    // writes into the old one is told that this leads nowhere.
    assert_eq!(code(w.tree.write(fh, 0, b"x")), libc::ESTALE);
    assert_eq!(w.tree.read(fh, 0, 3 * MB as u64).unwrap(), old);
    assert_eq!(w.tree.attr(ino).unwrap().size, old.len() as u64);
    assert!(w.away("big"));
    let now = w.attr("big").unwrap();
    assert!(now.ino != ino && now.size == new.len() as u64);
    w.tree.close(fh);
    assert_eq!(w.read("big").unwrap(), new);
    let writes = w.drive.d().writes;
    w.sync();
    assert_eq!(w.drive.d().writes, writes);
}

/// Only the time is another one on Drive. Whoever has the file open does not
/// notice.
#[test]
fn a_new_time_while_it_is_open() {
    let data = big(14, MB);
    let w = World::new(&[("a", &data), ("b", &data)]);
    let open = [w.open("a", true), w.open("b", true)];
    let ino = w.attr("a").unwrap().ino;
    for p in ["a", "b"] {
        let mut mark = Mark::read(&w.hidden(p)).unwrap();
        mark.modified_ms += 5000;
        fs::remove_file(w.hidden(p)).unwrap();
        mark.write(&w.hidden(p)).unwrap();
    }
    assert_eq!(w.attr("a").unwrap().ino, ino);
    let c = Change {
        size: Some(0),
        ..Default::default()
    };
    w.tree.change(ino, None, &c).unwrap();
    w.tree.write(open[0], 0, b"new").unwrap();
    w.tree.write(open[1], 0, b"new").unwrap();
    assert_eq!(w.read("a").unwrap(), b"new");
    assert_eq!(w.read("b").unwrap()[..4], [b'n', b'e', b'w', data[3]]);
}

/// The engine gets the content between the opening and the writing.
#[test]
fn the_engine_was_quicker() {
    let data = big(15, MB);
    let w = World::new(&[("a", &data), ("b", &data)]);
    let (a, b) = (w.open("a", true), w.open("b", true));
    for (p, d) in [("a", &data), ("b", &big(16, MB))] {
        fs::write(w.hidden(".gosync/tmp/x"), d).unwrap();
        fs::rename(w.hidden(".gosync/tmp/x"), w.hidden(p)).unwrap();
    }
    w.tree.write(a, 0, b"new").unwrap();
    assert_eq!(w.read("a").unwrap()[..4], [b'n', b'e', b'w', data[3]]);
    // That was another file. What is written into the old one would be lost.
    assert_eq!(code(w.tree.write(b, 0, b"new")), libc::ESTALE);
    assert_eq!(w.read("b").unwrap(), big(16, MB));
}

#[test]
fn without_a_network() {
    let data = big(12, 20 * MB);
    let w = World::new(&[("a", b"a"), ("b", b"b"), ("big", &data)]);
    w.read("a").unwrap();
    until("a is here", || !w.away("a"));
    w.net.gate.store(MB as u64, SeqCst);
    let fh = w.open("big", false);
    w.tree.read(fh, 300_000, 10).unwrap();
    w.net.offline.store(true, SeqCst);
    let t = Instant::now();
    assert_eq!(code(w.read("b")), libc::ENETUNREACH);
    // the one that is on its way stops
    until("the error", || w.tree.read(fh, 0, 10).is_err());
    assert_eq!(code(w.tree.read(fh, 0, 10)), libc::ENETUNREACH);
    assert!(t.elapsed().as_secs() < 5);
    assert_eq!(w.read("a").unwrap(), b"a");
    w.net.offline.store(false, SeqCst);
    w.net.gate.store(0, SeqCst);
    until("b, when it is back", || w.read("b").is_ok());
    // and the big one goes on where it was
    until("big, too", || w.tree.read(fh, 0, 10).is_ok());
    assert_eq!(w.tree.read(fh, 0, 21 * MB as u64).unwrap(), data);
}

#[test]
fn a_damaged_download_is_never_put_in_place() {
    let w = World::new(&[("a", b"right")]);
    w.net.garble.store(true, SeqCst);
    let fh = w.open("a", false);
    let _ = w.tree.read(fh, 0, 10);
    until("the error", || w.tree.read(fh, 0, 10).is_err());
    assert_eq!(code(w.tree.read(fh, 0, 10)), libc::EIO);
    assert!(w.away("a"));
    assert!(w.tree.write(fh, 0, b"x").is_err());
    w.net.garble.store(false, SeqCst);
    until("the right one", || {
        w.tree.read(fh, 0, 10).is_ok_and(|d| d == b"right")
    });
}

/// What is left from another time is used, but only if it is good.
#[test]
fn goes_on_after_a_restart() {
    for good in [true, false] {
        let data = big(13, 3 * MB);
        let w = World::new(&[("big", &data)]);
        let mark = Mark::read(&w.hidden("big")).unwrap();
        let name = gosync_core::engine::part_name(&mark.id, &mark.md5);
        let mut part = data[..2 * MB].to_vec();
        if !good {
            part[5] ^= 1
        }
        fs::write(w.hidden(".gosync/open").join(name), part).unwrap();
        // Nobody gets anything from there before it is checked.
        w.net.gate.store(1, SeqCst);
        let fh = w.open("big", false);
        assert_eq!(w.tree.read(fh, 0, 300_000).unwrap(), data[..300_000]);
        w.net.gate.store(0, SeqCst);
        if good {
            until("the rest", || !w.away("big"));
        } else {
            until("the error", || w.tree.read(fh, 0, 9).is_err());
            assert!(w.away("big"));
            until("again", || w.tree.read(fh, 0, 9).is_ok());
        }
        assert_eq!(w.tree.read(fh, 0, 4 * MB as u64).unwrap(), data);
    }
}

/// A file was read, edited and then is only on Drive again, in the version
/// from before.
#[test]
fn an_edited_file_is_not_the_one_from_drive() {
    let w = World::new(&[("a", b"from drive")]);
    let mark = Mark::read(&w.hidden("a")).unwrap();
    let first = w.open("a", false);
    assert_eq!(w.tree.read(first, 0, 99).unwrap(), b"from drive");
    until("it is here", || !w.away("a"));
    let fh = w.open("a", true);
    w.tree.write(fh, 0, b"EDIT").unwrap();
    w.tree.close(fh);
    fs::remove_file(w.hidden("a")).unwrap();
    mark.write(&w.hidden("a")).unwrap();
    assert_eq!(w.read("a").unwrap(), b"from drive");
    assert_eq!(w.tree.read(first, 0, 99).unwrap(), b"EDIT drive");
}

#[test]
fn nobody_gets_at_the_inside() {
    let w = World::new(&[("a", b"a")]);
    let own = OsStr::new(".gosync");
    let t = &w.tree;
    assert_eq!(code(t.lookup(TOP, own)), libc::ENOENT);
    assert_eq!(code(t.make_folder(TOP, own, 0o755)), libc::EPERM);
    assert_eq!(code(t.create(TOP, own, 0o644, false)), libc::EPERM);
    assert_eq!(code(t.delete(TOP, own, true)), libc::EPERM);
    let a = OsStr::new("a");
    assert_eq!(code(t.rename((TOP, own), (TOP, a), false)), libc::EPERM);
    assert_eq!(code(t.rename((TOP, a), (TOP, own), false)), libc::EPERM);
    for name in ["", ".", "..", "x/y", "../a"] {
        assert!(t.lookup(TOP, OsStr::new(name)).is_err(), "{name}");
    }
    // a mark that somebody makes by hand
    let text = Mark::read(&w.hidden("a")).unwrap().text();
    let link = OsStr::new("link");
    assert_eq!(code(t.make_link(TOP, link, text.as_ref())), libc::EPERM);
    let l = t.make_link(TOP, link, "/etc/passwd".as_ref()).unwrap();
    assert_eq!(l.what, What::Link);
    assert_eq!(t.read_link(l.ino).unwrap().to_str(), Some("/etc/passwd"));
    assert_eq!(code(t.open(l.ino, false)), libc::ELOOP);
    // the mark itself is no link for anybody
    let ino = w.attr("a").unwrap().ino;
    assert_eq!(code(t.read_link(ino)), libc::EINVAL);
    // a second program for the same folder
    let from = Box::new(Pretended(w.drive.clone(), w.net.clone()));
    assert!(Tree::new(&w.hidden(""), from).is_err());
}

#[test]
fn rights_and_times() {
    let w = World::new(&[("away", b"1")]);
    w.save("here", b"2");
    let at = UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    let c = Change {
        mode: Some(0o4700),
        modified: Some(at),
        ..Default::default()
    };
    let ino = |p: &str| w.attr(p).unwrap().ino;
    let a = w.tree.change(ino("here"), None, &c).unwrap();
    assert_eq!((a.mode, a.modified), (0o700, at), "never with s-rights");
    let before = w.attr("away").unwrap().modified;
    let a = w.tree.change(ino("away"), None, &c).unwrap();
    assert_eq!((a.mode, a.modified), (0o644, before));
    let other = Change {
        uid: Some(a.uid + 1),
        ..Default::default()
    };
    assert_eq!(code(w.tree.change(ino("here"), None, &other)), libc::EPERM);
    assert_eq!(w.traffic(), (0, 0));
}

#[test]
fn numbers_are_given_back() {
    let w = World::new(&[("a", b"a"), ("b", b"b")]);
    let a = w.attr("a").unwrap().ino;
    assert_eq!(w.attr("a").unwrap().ino, a);
    w.tree.forget(a, 1);
    assert!(w.tree.attr(a).is_ok(), "still known once");
    w.tree.forget(a, 1);
    assert_eq!(code(w.tree.attr(a)), libc::ENOENT);
    assert!(w.attr("a").unwrap().ino != a);
}

/// A user works in the folder while the engine syncs. At the end both sides
/// have exactly what the user has made of it, and nothing else.
#[test]
fn working_while_it_syncs() {
    let get = |name: &str, or: u64| {
        std::env::var(name).map_or(or, |v| v.parse().unwrap())
    };
    let first = get("GOSYNC_SEED", get("GOSYNC_FIRST", 0));
    let one = std::env::var_os("GOSYNC_SEED").is_some();
    let runs = if one { 1 } else { get("GOSYNC_RUNS", 40) };
    for seed in first..first + runs {
        work(seed)
    }
}

/// Lets the other thread end.
struct End<'a>(&'a AtomicBool);

impl Drop for End<'_> {
    fn drop(&mut self) {
        self.0.store(true, SeqCst)
    }
}

fn work(seed: u64) {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut below = move |n: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 20) as usize % n
    };
    let names = ["a", "b", "x/a", "x/b", "y/a", "y/b"];
    let start: Vec<(&str, Vec<u8>)> = names
        .iter()
        .map(|n| (*n, format!("{n} from drive").into_bytes()))
        .collect();
    let files: Vec<_> = start.iter().map(|(n, d)| (*n, &d[..])).collect();
    let w = World::new(&files);
    // What the user has made of it.
    let mut mine: BTreeMap<String, Option<Vec<u8>>> = w.on_drive();
    let stop = AtomicBool::new(false);
    let mut story = vec![];
    std::thread::scope(|s| {
        s.spawn(|| {
            while !stop.load(SeqCst) {
                let r = engine(&w.drive, &w.dir).sync().unwrap();
                // Moved away just when it was to be sent. The next pass sends
                // it.
                let gone = |why: &str| why.contains("(os error 2)");
                assert!(
                    r.failed.iter().all(|f| gone(&f.1.to_string())),
                    "seed {seed}: {r:?}"
                );
            }
        });
        // Also after a failure, or nobody would ever see it.
        let _end = End(&stop);
        for n in 0..25 {
            let files: Vec<String> = mine
                .iter()
                .filter(|(_, d)| d.is_some())
                .map(|(p, _)| p.clone())
                .collect();
            let to = names[below(names.len())].to_string();
            match below(6) {
                0 => {
                    let data = format!("{seed}-{n}").into_bytes();
                    story.push(format!("save {to}"));
                    w.save(&to, &data);
                    mine.insert(to, Some(data));
                }
                1..=3 if !files.is_empty() => {
                    let from = files[below(files.len())].clone();
                    story.push(format!("rename {from} {to}"));
                    w.tree.rename(w.at(&from), w.at(&to), false).unwrap();
                    let data = mine.remove(&from).unwrap();
                    mine.insert(to, data);
                }
                4 if !files.is_empty() => {
                    let p = files[below(files.len())].clone();
                    story.push(format!("delete {p}"));
                    let (up, name) = w.at(&p);
                    w.tree.delete(up, name, false).unwrap();
                    mine.remove(&p);
                }
                5 if !files.is_empty() => {
                    let p = files[below(files.len())].clone();
                    story.push(format!("read {p}"));
                    let got = w.read(&p).map(Some);
                    assert_eq!(
                        got.ok().as_ref(),
                        mine.get(&p),
                        "seed {seed} {p} {story:#?}"
                    );
                }
                _ => {}
            }
            std::thread::sleep(Duration::from_micros(below(1500) as u64));
        }
    });
    for _ in 0..4 {
        w.sync();
    }
    let show = |t: &BTreeMap<String, Option<Vec<u8>>>| {
        t.iter()
            .map(|(p, d)| {
                let d = d.as_deref().map(String::from_utf8_lossy);
                format!("{p}: {}", d.unwrap_or_default())
            })
            .collect::<Vec<_>>()
    };
    let (here, there) = (w.all(), w.on_drive());
    // Drive has deleted nothing. So a file may be back that was deleted here,
    // or that was moved over another one. But only with a name it had.
    let more = here.keys().filter(|p| !mine.contains_key(*p));
    let known = more.clone().all(|p| names.contains(&p.as_str()));
    assert!(known, "seed {seed}: {:?} {story:#?}", show(&here));
    for (p, d) in &mine {
        assert_eq!(here.get(p), Some(d), "seed {seed} {p} {story:#?}");
    }
    assert_eq!(show(&here), show(&there), "seed {seed}: {story:#?}");
    assert_eq!(w.drive.d().trashed(), 0, "seed {seed}: {story:#?}");
}

/// A file that is here and on Drive.
fn here(data: &[u8]) -> World {
    let w = World::new(&[("dir/a", data), ("b", b"other")]);
    assert_eq!(w.read("dir/a").unwrap(), data);
    until("the file is in its place", || !w.away("dir/a"));
    w.sync();
    w
}

#[test]
fn frees_the_space_and_nothing_else() {
    let data = big(3, 3 * MB);
    let w = here(&data);
    let before = w.on_drive();
    let size = data.len() as u64;
    assert_eq!(w.free("dir/a", &data).unwrap(), Freed::Yes(size));
    assert!(w.away("dir/a"));
    assert_eq!(w.free("dir/a", &data).unwrap(), Freed::Already);
    // For the engine nothing has happened, and Drive is as before.
    assert!(w.sync().done.is_empty());
    assert_eq!(w.on_drive(), before);
    assert_eq!(w.attr("dir/a").unwrap().size, data.len() as u64);
    assert_eq!(w.read("dir/a").unwrap(), data);
    until("the file is in its place", || !w.away("dir/a"));
    assert!(w.sync().done.is_empty());
}

#[test]
fn an_open_file_stays() {
    let data = big(4, MB);
    let w = here(&data);
    for write in [false, true] {
        let fh = w.open("dir/a", write);
        assert_eq!(w.free("dir/a", &data).unwrap(), Freed::Open);
        w.tree.close(fh)
    }
    // Opened while Drive was asked.
    let w = Arc::new(w);
    let fh = Arc::new(AtomicU64::new(0));
    let (other, to) = (w.clone(), fh.clone());
    *w.net.meanwhile.lock().unwrap() = Some(Box::new(move || {
        to.store(other.open("dir/a", true), SeqCst)
    }));
    assert_eq!(w.free("dir/a", &data).unwrap(), Freed::Open);
    let fh = fh.load(SeqCst);
    w.tree.write(fh, 0, b"new").unwrap();
    w.tree.close(fh);
    assert_eq!(&w.read("dir/a").unwrap()[..3], b"new");
}

#[test]
fn an_edited_file_stays() {
    let data = big(5, MB);
    let w = here(&data);
    let at = w.hidden("dir/a");
    let time = fs::metadata(&at).unwrap().modified().unwrap();
    let mut new = data.clone();
    new[MB / 2] ^= 1;
    // The same size and time as before, so only the content tells.
    let edit = move |to: &[u8]| {
        fs::write(&at, to).unwrap();
        let f = File::options().write(true).open(&at).unwrap();
        f.set_modified(time).unwrap()
    };
    edit(&new);
    assert_eq!(w.free("dir/a", &data).unwrap(), Freed::Changed);
    edit(&data);
    // The same again, but while Drive was asked.
    let late = new.clone();
    *w.net.meanwhile.lock().unwrap() = Some(Box::new(move || edit(&late)));
    assert_eq!(w.free("dir/a", &data).unwrap(), Freed::Changed);
    assert_eq!(fs::read(w.hidden("dir/a")).unwrap(), new);
}

/// UFS notes a rename in the file some seconds later. Nobody has changed it.
#[test]
fn a_late_note_of_the_system_is_no_edit() {
    let data = big(5, MB);
    let w = here(&data);
    let at = w.hidden("dir/a");
    let stamp = {
        use std::os::unix::fs::MetadataExt;
        |at: &PathBuf| {
            let m = fs::metadata(at).unwrap();
            (m.ctime(), m.ctime_nsec())
        }
    };
    let before = stamp(&at);
    *w.net.meanwhile.lock().unwrap() = Some(Box::new(move || {
        std::thread::sleep(Duration::from_millis(20));
        let same = fs::metadata(&at).unwrap().permissions();
        fs::set_permissions(&at, same).unwrap();
        assert_ne!(stamp(&at), before, "this would prove nothing");
    }));
    let size = data.len() as u64;
    assert_eq!(w.free("dir/a", &data).unwrap(), Freed::Yes(size));
    assert_eq!(w.read("dir/a").unwrap(), data);
}

#[test]
fn what_drive_does_not_have_stays() {
    let data = big(6, MB);
    let w = here(&data);
    w.net.offline.store(true, SeqCst);
    assert_eq!(code(w.free("dir/a", &data)), libc::ENETUNREACH);
    w.net.offline.store(false, SeqCst);
    w.drive.d().trash_it("dir");
    assert_eq!(w.free("dir/a", &data).unwrap(), Freed::NotOnDrive);
    let w = here(&data);
    w.drive.d().edit("dir-a", b"newer");
    assert_eq!(w.free("dir/a", &data).unwrap(), Freed::NotOnDrive);
    assert_eq!(fs::read(w.hidden("dir/a")).unwrap(), data);
}

#[test]
fn a_program_stays() {
    use std::os::unix::fs::PermissionsExt;
    let w = here(b"#!/bin/sh");
    let rights = fs::Permissions::from_mode(0o755);
    fs::set_permissions(w.hidden("dir/a"), rights).unwrap();
    assert_eq!(w.free("dir/a", b"#!/bin/sh").unwrap(), Freed::Program);
    assert!(!w.away("dir/a"));
}

#[test]
fn finds_what_was_not_opened_for_long() {
    use gosync_folder::tree::DAYS_AHEAD;
    let w = World::new(&[("a", b"aaa"), ("b", b"bbb"), ("dir/c", b"ccc")]);
    for p in ["a", "b", "dir/c"] {
        w.read(p).unwrap();
    }
    until("all are here", || {
        ["a", "b", "dir/c"].iter().all(|p| !w.away(p))
    });
    let unused = |days: u32| {
        let mut all = w.tree.files("".as_ref()).unwrap();
        all.retain(|p| w.tree.is_unused(p, days).unwrap());
        all.sort();
        all.iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
    };
    let go = |days: u32| DAYS_AHEAD.store(days, SeqCst);
    assert!(unused(1).is_empty());
    go(80);
    assert!(unused(90).is_empty());
    assert_eq!(unused(80).len(), 3);
    // One is read, one is moved, and that is no reason to forget it.
    w.read("a").unwrap();
    let (from, to) = (w.at("dir/c"), w.at("c"));
    w.tree.rename(from, to, false).unwrap();
    go(100);
    assert_eq!(unused(90), ["b", "c"]);
    // Open all the time, and closed only now.
    let fh = w.open("b", false);
    go(300);
    assert_eq!(unused(90), ["a", "c"]);
    w.tree.close(fh);
    assert_eq!(unused(90), ["a", "c"]);
    go(0);
}

/// For the emblems of file managers.
#[test]
fn what_is_here_and_what_is_not() {
    use gosync_folder::tree::Near;
    use std::os::unix::fs::MetadataExt;
    let w = World::new(&[("a", b"aaa"), ("dir/b", b"b"), ("dir/c", b"c")]);
    let news = Arc::new(AtomicUsize::new(0));
    let heard = news.clone();
    w.tree.on_news(Box::new(move || {
        heard.fetch_add(1, SeqCst);
    }));
    let near = |dir: &str, mut most: usize| {
        let all = w.tree.near(dir.as_ref(), &mut most).unwrap();
        let all = all.into_iter().map(|(n, near)| {
            let short = match (near.here, near.away) {
                (true, false) => "here",
                (false, true) => "away",
                (true, true) => "both",
                _ => "none",
            };
            (n.into_string().unwrap(), short)
        });
        all.collect::<BTreeMap<_, _>>()
    };
    let is = |all: &[(&str, &'static str)]| -> BTreeMap<String, &str> {
        all.iter().map(|(n, s)| (n.to_string(), *s)).collect()
    };
    // Nobody has looked yet. Our own look does not count.
    assert_eq!(near("", 99), is(&[("a", "away"), ("dir", "away")]));
    assert!(w.tree.listed().is_empty());
    let (up, name) = w.at("dir");
    let dir = w.tree.lookup(up, name).unwrap().ino;
    w.tree.list(TOP).unwrap();
    w.tree.list(dir).unwrap();
    w.tree.list(dir).unwrap();
    let listed = [PathBuf::from("dir"), PathBuf::new()];
    assert_eq!((w.tree.listed(), news.load(SeqCst)), (listed.into(), 2));

    w.read("dir/b").unwrap();
    until("it is here", || !w.away("dir/b"));
    until("a file that arrives is news", || news.load(SeqCst) > 2);
    assert_eq!(near("", 99), is(&[("a", "away"), ("dir", "both")]));
    assert_eq!(near("dir", 99), is(&[("b", "here"), ("c", "away")]));
    let before = news.load(SeqCst);
    assert!(matches!(w.free("dir/b", b"b"), Ok(Freed::Yes(1))));
    assert!(news.load(SeqCst) > before, "and one that goes");
    assert_eq!(near("dir", 99), is(&[("b", "away"), ("c", "away")]));
    std::fs::create_dir(w.hidden("empty")).unwrap();
    assert_eq!(near("", 99)["empty"], "none");
    // An empty file is always here. In a folder it says nothing.
    std::fs::write(w.hidden("dir/nothing"), "").unwrap();
    assert_eq!(near("", 99)["dir"], "away");
    assert_eq!(near("dir", 99)["nothing"], "here");
    std::fs::write(w.hidden("empty/nothing"), "").unwrap();
    assert_eq!(near("", 99)["empty"], "none");
    std::fs::write(w.hidden("dir/some"), "some").unwrap();
    assert_eq!(near("", 99)["dir"], "both");
    std::fs::remove_file(w.hidden("dir/some")).unwrap();
    // Too much in it: it says nothing, rather than something wrong.
    assert!(!near("", 1).contains_key("dir"));
    assert_eq!(
        Near::default(),
        Near {
            here: false,
            away: false
        }
    );

    // Large folders do not use up what the small ones need, in any order.
    for name in ["0-large", "a-large", "z-large"] {
        std::fs::create_dir(w.hidden(name)).unwrap();
        for i in 0..1500 {
            std::fs::create_dir(w.hidden(&format!("{name}/{i}"))).unwrap()
        }
    }
    let all = near("", 8000);
    assert_eq!((all["dir"], all.contains_key("a-large")), ("away", true));
    let all = near("", 3500);
    assert_eq!(all["dir"], "away");
    assert!(all.keys().filter(|n| n.ends_with("-large")).count() == 0);

    // Only the time of the last use: the file does not count as changed.
    w.read("a").unwrap();
    until("it is here", || !w.away("a"));
    let times = |p| {
        let m = std::fs::metadata(w.hidden(p)).unwrap();
        (m.mtime_nsec(), m.ctime(), m.ctime_nsec())
    };
    let old = times("a");
    let used = Change {
        accessed: Some(SystemTime::now()),
        ..Default::default()
    };
    let ino = w.attr("a").unwrap().ino;
    w.tree.change(ino, None, &used).unwrap();
    assert_eq!(times("a"), old);
    // The same for the rights that it has already.
    let rights = |mode| Change {
        mode: Some(mode),
        ..Default::default()
    };
    let mode = w.attr("a").unwrap().mode;
    w.tree.change(ino, None, &rights(mode)).unwrap();
    assert_eq!(times("a"), old);
    // Linux moves this clock forward only every few milliseconds.
    std::thread::sleep(Duration::from_millis(20));
    w.tree.change(ino, None, &rights(mode ^ 0o100)).unwrap();
    assert_ne!(times("a"), old);
}

/// What a file manager puts there would be moved on Drive.
#[test]
fn no_trash_inside() {
    let w = World::new(&[("a", b"aaa"), ("dir/b", b"bbb")]);
    for name in [".Trash", ".Trash-1001"] {
        let made = w.tree.make_folder(TOP, OsStr::new(name), 0o700);
        assert_eq!(code(made), libc::EPERM);
        let moved = w.tree.rename(w.at("dir"), (TOP, OsStr::new(name)), false);
        assert_eq!(code(moved), libc::EPERM);
    }
    // Only there: anywhere else it is a name like others.
    let dir = w.at("dir/.Trash");
    w.tree.make_folder(dir.0, dir.1, 0o700).unwrap();
}
