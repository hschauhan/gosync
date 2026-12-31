// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! For test computers only: shows a folder whose files are on a pretended
//! Drive, and syncs it with the real engine.
//!
//! trial CLOUD WORK SHOWN MB_PER_SECOND
//!
//! CLOUD: a folder with the files that are on Drive at the beginning.
//! WORK gets the hidden folder and the record. While WORK/offline exists there
//! is no network. What is put into WORK/edit replaces files on Drive. Making
//! WORK/dump writes everything that is on Drive to WORK/drive.

use gosync_core::local::{fingerprint, Mark};
use gosync_core::pretend::{Drive, Fake};
use gosync_core::{Engine, Kind, Mode, Options};
use gosync_folder::{serve, Source, Tree};
use std::fs::{self, File};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

struct Slow {
    drive: Fake,
    offline: PathBuf,
    speed: u64,
    start: Instant,
}

impl Slow {
    fn say(&self, text: String) {
        println!("{:8.2} {text}", self.start.elapsed().as_secs_f32())
    }

    fn content(&self, mark: &Mark) -> io::Result<Vec<u8>> {
        self.online()?;
        match self.drive.d().items.get(&mark.id) {
            Some((f, d)) if f.md5.as_ref() == Some(&mark.md5) => Ok(d.clone()),
            _ => Err(io::Error::from_raw_os_error(libc::ESTALE)),
        }
    }

    /// About what Google takes for a request. Not while WORK/fast exists.
    fn answer(&self) {
        if !self.offline.with_file_name("fast").exists() {
            std::thread::sleep(Duration::from_millis(200))
        }
    }

    fn online(&self) -> io::Result<()> {
        if self.offline.exists() {
            return Err(io::Error::from_raw_os_error(libc::ENETUNREACH));
        }
        Ok(())
    }
}

impl Source for Slow {
    fn safe(&self, mark: &Mark) -> io::Result<bool> {
        self.online()?;
        Ok(self.drive.d().is_safe(&mark.id, &mark.md5))
    }

    fn piece(&self, mark: &Mark, from: u64, len: u64) -> io::Result<Vec<u8>> {
        self.say(format!("piece {} at {from}, {len}", mark.id));
        self.answer();
        let d = self.content(mark)?;
        Ok(d[from as usize..(from + len) as usize].to_vec())
    }

    fn whole(
        &self,
        mark: &Mark,
        to: &mut File,
        tell: &dyn Fn(u64),
    ) -> io::Result<()> {
        self.say(format!("whole {} {}", mark.id, mark.size));
        self.answer();
        let d = self.content(mark)?;
        let mut at = to.seek(SeekFrom::End(0))? as usize;
        let (begin, first) = (Instant::now(), at);
        while at < d.len() {
            self.online()?;
            let end = (at + 256 * 1024).min(d.len());
            to.write_all(&d[at..end])?;
            at = end;
            tell(at as u64);
            let due = (at - first) as f64 / self.speed as f64;
            std::thread::sleep(
                Duration::from_secs_f64(due).saturating_sub(begin.elapsed()),
            )
        }
        Ok(())
    }
}

/// Puts a folder on Drive.
fn fill(drive: &mut Drive, from: &Path, up: &str) -> io::Result<()> {
    for e in fs::read_dir(from)? {
        let e = e?;
        let name = e.file_name().into_string().unwrap();
        let id = drive.fresh_id();
        if e.file_type()?.is_dir() {
            drive.put(&id, up, &name, Kind::Folder, b"");
            fill(drive, &e.path(), &id)?
        } else {
            let data = fs::read(e.path())?;
            drive.put(&id, up, &name, Kind::File, &data);
        }
    }
    Ok(())
}

/// Keeps what is on Drive for the next start. Drive does not forget either.
fn save(d: &Drive, to: &Path) -> io::Result<()> {
    let _ = fs::remove_dir_all(to);
    fs::create_dir(to)?;
    let mut index = String::new();
    for (id, (f, data)) in &d.items {
        let up = f.parent.as_deref().unwrap_or("-");
        let folder = f.kind == Kind::Folder;
        index += &format!(
            "{id}\t{up}\t{folder}\t{}\t{}\t{}\n",
            f.trashed, f.modified_ms, f.name
        );
        fs::write(to.join(id), data)?;
    }
    fs::write(to.join("index"), index)?;
    fs::write(to.join("log"), d.log.join("\n"))?;
    fs::write(to.join("next"), d.next.to_string())
}

fn load(d: &mut Drive, from: &Path) -> io::Result<()> {
    for line in fs::read_to_string(from.join("index"))?.lines() {
        let p: Vec<_> = line.splitn(6, '\t').collect();
        let kind = if p[2] == "true" {
            Kind::Folder
        } else {
            Kind::File
        };
        d.put(p[0], p[1], p[5], kind, &fs::read(from.join(p[0]))?);
        let f = &mut d.items.get_mut(p[0]).unwrap().0;
        f.trashed = p[3] == "true";
        f.modified_ms = p[4].parse().unwrap();
        if p[1] == "-" {
            f.parent = None
        }
    }
    let log = fs::read_to_string(from.join("log"))?;
    d.log = log.lines().map(String::from).collect();
    d.next = fs::read_to_string(from.join("next"))?.parse().unwrap();
    Ok(())
}

fn dump(drive: &Drive, to: &Path) -> io::Result<()> {
    let _ = fs::remove_dir_all(to);
    fs::create_dir(to)?;
    for f in drive.live().iter().filter(|f| f.id != "root") {
        let at = to.join(drive.path(&f.id));
        if f.kind == Kind::Folder {
            fs::create_dir_all(at)?
        } else {
            fs::create_dir_all(at.parent().unwrap())?;
            fs::write(at, &drive.items[&f.id].1)?
        }
    }
    Ok(())
}

fn main() -> io::Result<()> {
    let a: Vec<PathBuf> = std::env::args_os().skip(1).map(Into::into).collect();
    let [cloud, work, shown, speed] = &a[..] else {
        eprintln!("trial CLOUD WORK SHOWN MB_PER_SECOND");
        std::process::exit(2);
    };
    let (drive, hidden) = (Fake::default(), work.join("hidden"));
    let (last, state) = (work.join("drive"), work.join("state"));
    if state.exists() {
        load(&mut drive.d(), &state)?
    } else {
        fill(&mut drive.d(), cloud, "root")?
    }
    fs::create_dir_all(&hidden)?;
    let o = Options {
        mode: Mode::TwoWay,
        on_demand: true,
        ..Default::default()
    };
    let record = work.join("record.db");
    let mut e = Engine::new(drive.clone(), &record, &hidden, o).unwrap();
    let t = Instant::now();
    e.sync().unwrap();
    println!("{:.2} s for all marks", t.elapsed().as_secs_f32());
    let source = Slow {
        drive: drive.clone(),
        offline: work.join("offline"),
        speed: speed.to_str().unwrap().parse::<u64>().unwrap() * 1_000_000,
        start: Instant::now(),
    };
    let tree = Tree::new(&hidden, Box::new(source))?;
    let session = serve::show(tree, shown)?;
    let session = std::thread::spawn(|| session.join());
    println!("ready");
    let mut seen = 0;
    while !session.is_finished() {
        std::thread::sleep(Duration::from_millis(100));
        for f in fs::read_dir(work.join("edit")).into_iter().flatten() {
            let f = f?;
            let id = drive.d().id(f.file_name().to_str().unwrap());
            drive.d().edit(&id, &fs::read(f.path())?);
            fs::remove_file(f.path())?;
            seen = 0;
        }
        let now = fingerprint(&hidden, 0).0;
        if now != seen && !work.join("offline").exists() {
            seen = now;
            match e.sync() {
                Ok(r) if r.failed.is_empty() => {}
                r => println!("sync: {r:?}"),
            }
        }
        if work.join("dump").exists() {
            for _ in 0..3 {
                e.sync().unwrap();
            }
            dump(&drive.d(), &last)?;
            save(&drive.d(), &state)?;
            fs::remove_file(work.join("dump"))?
        }
    }
    session.join().unwrap()
}
