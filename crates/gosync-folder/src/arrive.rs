// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Content that is on its way from Drive, and who waits for it.

use gosync_core::local::Mark;
use gosync_core::sum::data_fits;
use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// File managers read the beginning of every file to find out what it is. The
/// system asks for more than they do: FreeBSD for 192 KB when a program reads
/// 16. This much never starts a download.
pub const HEAD: u64 = 256 * 1024;

/// What is read far ahead of the download comes in pieces of this size.
const PIECE: u64 = 2 * 1024 * 1024;

/// So far ahead of the download it is worth asking for a piece alone.
const AHEAD: u64 = 4 * PIECE;

/// Pieces of one file that are kept in memory.
const KEPT: usize = 4;

/// After an error the next one who asks gets the same answer for a while.
/// Otherwise a program that reads on and on would try every time.
const PATIENCE: Duration = Duration::from_secs(1);

/// Where the content comes from.
pub trait Source: Send + Sync {
    /// A part of the file. It must be from exactly this version, or an error.
    fn piece(&self, mark: &Mark, from: u64, len: u64) -> io::Result<Vec<u8>>;

    /// The whole file. Goes on after what is in `to` already, writes from the
    /// front to the end, and tells how much is there each time that changes.
    fn whole(
        &self,
        mark: &Mark,
        to: &mut File,
        tell: &dyn Fn(u64),
    ) -> io::Result<()>;

    /// Whether the file is on Drive now, in exactly this version and not in
    /// the trash. An error if that cannot be found out.
    fn safe(&self, mark: &Mark) -> io::Result<bool>;

    /// A whole file is on its way now. How much of it is here is written into
    /// what this returns.
    fn begins(&self, _path: &Path, _mark: &Mark) -> Arc<AtomicU64> {
        Default::default()
    }

    /// The end of that. `here`: it is in its place.
    fn ends(&self, _path: &Path, _mark: &Mark, _here: bool) {}
}

/// An error that can be told to several programs.
#[derive(Clone, Copy, Debug)]
struct Failed(i32, Instant);

impl Failed {
    fn new(e: &io::Error) -> Failed {
        Failed(e.raw_os_error().unwrap_or(libc::EIO), Instant::now())
    }

    fn error(self) -> io::Error {
        io::Error::from_raw_os_error(self.0)
    }

    fn over(self) -> bool {
        self.1.elapsed() > PATIENCE
    }
}

/// How far the whole file is.
#[derive(Default)]
enum Whole {
    /// Nobody wanted it yet.
    #[default]
    Not,
    /// So many bytes are in the file.
    Coming(u64, Option<Arc<File>>),
    /// It goes on with what is left from another time. That is checked only at
    /// the end, so nobody gets anything of it before.
    Unchecked,
    /// All of it, and the checksum is right.
    Here(Arc<File>),
    Failed(Failed),
}

enum Piece {
    Coming,
    Here(Arc<Vec<u8>>),
    Failed(Failed),
}

#[derive(Default)]
struct State {
    whole: Whole,
    /// By number, and in the order they were asked for.
    pieces: HashMap<u64, Piece>,
    order: Vec<u64>,
}

/// The content of one version of one file.
pub struct Way {
    pub mark: Mark,
    state: Mutex<State>,
    news: Condvar,
}

impl Way {
    pub fn new(mark: Mark) -> Way {
        Way {
            mark,
            state: Mutex::default(),
            news: Condvar::new(),
        }
    }

    /// True if the caller has to get the whole file now. Everybody else only
    /// waits for it.
    pub fn begin(&self) -> bool {
        let mut s = self.state.lock().unwrap();
        let start = match s.whole {
            Whole::Not => true,
            Whole::Failed(f) => f.over(),
            _ => false,
        };
        if start {
            s.whole = Whole::Coming(0, None)
        }
        start
    }

    /// From now on this file grows.
    pub fn grows(&self, file: Arc<File>) {
        self.state.lock().unwrap().whole = Whole::Coming(0, Some(file));
    }

    /// The beginning is from another time.
    pub fn goes_on(&self) {
        self.state.lock().unwrap().whole = Whole::Unchecked;
        self.news.notify_all()
    }

    /// So much of it is there.
    pub fn arrived(&self, bytes: u64) {
        if let Whole::Coming(n, _) = &mut self.state.lock().unwrap().whole {
            *n = bytes
        }
        self.news.notify_all()
    }

    /// The end, good or bad.
    pub fn finish(&self, end: &io::Result<Arc<File>>) {
        self.state.lock().unwrap().whole = match end {
            Ok(f) => Whole::Here(f.clone()),
            Err(e) => Whole::Failed(Failed::new(e)),
        };
        self.news.notify_all()
    }

    /// So many bytes are here. Also a moment later, if nothing arrives.
    pub fn have(&self) -> u64 {
        let s = self.state.lock().unwrap();
        let (s, _) = self
            .news
            .wait_timeout(s, Duration::from_millis(200))
            .unwrap();
        match &s.whole {
            Whole::Coming(n, _) => *n,
            Whole::Here(_) => self.mark.size,
            _ => 0,
        }
    }

    /// Whether it has ended, good or bad.
    pub fn is_over(&self) -> bool {
        let s = self.state.lock().unwrap();
        matches!(s.whole, Whole::Here(_) | Whole::Failed(_))
    }

    /// Waits for all of it.
    pub fn wait(&self) -> io::Result<Arc<File>> {
        let mut s = self.state.lock().unwrap();
        loop {
            match &s.whole {
                Whole::Here(f) => return Ok(f.clone()),
                Whole::Failed(f) => return Err(f.error()),
                // Whoever waits has begun it before.
                Whole::Not => return Err(io::ErrorKind::Interrupted.into()),
                Whole::Coming(..) | Whole::Unchecked => {
                    s = self.news.wait(s).unwrap()
                }
            }
        }
    }

    /// Whether such a read is only somebody who looks what kind of file it is.
    /// A file that is not longer than that comes as a whole and stays, unless
    /// it is read by a file manager: that would look into every small file.
    pub fn only_a_look(&self, from: u64, len: u64, manager: bool) -> bool {
        let small = self.mark.size <= HEAD;
        (manager && small || !small && from.saturating_add(len) <= HEAD)
            && matches!(self.state.lock().unwrap().whole, Whole::Not)
    }

    /// A read, as soon as it can be answered. Never waits for more of the file
    /// than it needs: the system holds the file meanwhile, and everybody who
    /// lists the folder would hang.
    pub fn read(
        &self,
        source: &dyn Source,
        from: u64,
        len: u64,
    ) -> io::Result<Vec<u8>> {
        let end = from.saturating_add(len).min(self.mark.size);
        if from >= end {
            return Ok(vec![]);
        }
        let mut s = self.state.lock().unwrap();
        loop {
            match &s.whole {
                Whole::Here(f) => {
                    let f = f.clone();
                    drop(s);
                    return read_at(&f, from, end - from);
                }
                Whole::Failed(f) => return Err(f.error()),
                Whole::Coming(n, Some(f)) if *n >= end => {
                    let f = f.clone();
                    drop(s);
                    return read_at(&f, from, end - from);
                }
                Whole::Coming(n, _) if end <= n.saturating_add(AHEAD) => {
                    s = self.news.wait(s).unwrap()
                }
                _ => break,
            }
        }
        drop(s);
        // Pieces, one after the other.
        let mut out = Vec::with_capacity((end - from) as usize);
        let mut at = from;
        while at < end {
            // The first one is small, for whoever only takes a look.
            let (number, start, size) = if at < HEAD {
                (0, 0, HEAD)
            } else {
                (at / PIECE + 1, at / PIECE * PIECE, PIECE)
            };
            let data = self.piece(source, number, start, size)?;
            let skip = (at - start) as usize;
            let take = (data.len() - skip).min((end - at) as usize);
            out.extend_from_slice(&data[skip..skip + take]);
            at += take as u64;
        }
        Ok(out)
    }

    /// Nobody has it open now. Only the beginning stays in memory.
    pub fn rest(&self) {
        let s = &mut *self.state.lock().unwrap();
        s.order.retain(|n| *n == 0);
        s.pieces
            .retain(|n, p| *n == 0 || matches!(p, Piece::Coming));
    }

    /// One piece, from memory if it is there.
    fn piece(
        &self,
        source: &dyn Source,
        number: u64,
        start: u64,
        size: u64,
    ) -> io::Result<Arc<Vec<u8>>> {
        let size = size.min(self.mark.size - start);
        let mut s = self.state.lock().unwrap();
        loop {
            match s.pieces.get(&number) {
                Some(Piece::Here(d)) => return Ok(d.clone()),
                Some(Piece::Failed(f)) if !f.over() => return Err(f.error()),
                Some(Piece::Coming) => s = self.news.wait(s).unwrap(),
                _ => break,
            }
        }
        s.pieces.insert(number, Piece::Coming);
        drop(s);
        let got = source.piece(&self.mark, start, size).and_then(|d| {
            // Less than asked for would look like the end of the file.
            // A whole file may be copied from here, so it is checked.
            let whole = size == self.mark.size;
            if d.len() as u64 == size
                && (!whole || data_fits(&d, &self.mark.md5))
            {
                Ok(Arc::new(d))
            } else {
                Err(io::Error::from_raw_os_error(libc::EIO))
            }
        });
        let mut s = self.state.lock().unwrap();
        s.pieces.insert(
            number,
            match &got {
                Ok(d) => Piece::Here(d.clone()),
                Err(e) => Piece::Failed(Failed::new(e)),
            },
        );
        s.order.retain(|n| *n != number);
        s.order.push(number);
        if s.order.len() > KEPT {
            let old = s.order.remove(0);
            s.pieces.remove(&old);
        }
        drop(s);
        self.news.notify_all();
        got
    }
}

/// Reads as much as there is, up to `len`.
pub fn read_at(f: &File, from: u64, len: u64) -> io::Result<Vec<u8>> {
    let (mut buf, mut have) = (vec![0; len as usize], 0);
    while have < buf.len() {
        match f.read_at(&mut buf[have..], from + have as u64) {
            Ok(0) => break,
            Ok(n) => have += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    buf.truncate(have);
    Ok(buf)
}
