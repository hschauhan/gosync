// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `gosync fetch`, `keep` and `free`: what gosyncd does for them.
#![cfg(unix)]

use crate::demand::KEEP_FREE;
use crate::words::{count, size};
use crate::worker::{Cmd, Found, Handle};
use gosync_core::local::{Mark, OWN_DIR};
use gosync_folder::tree::Freed;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::channel;
use std::sync::Mutex;
use std::time::Duration;

/// How often the front end hears how far it is.
const NEWS: Duration = Duration::from_millis(500);

/// How far it is. The front end gets one of these every now and then.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Far {
    pub files: usize,
    pub of: usize,
    pub bytes: u64,
    pub of_bytes: u64,
}

/// What came out of it.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Outcome {
    pub text: String,
    /// What was not done: which file, and why.
    pub skipped: Vec<(String, String)>,
}

type Tell<'a> = &'a (dyn Fn(Value) -> io::Result<()> + Sync);

/// The path as it is written on Drive.
fn below(folder: &Path, path: &Path) -> Result<String, String> {
    // Not of the folder itself: that would ask ourselves.
    let real = folder
        .parent()
        .and_then(|up| up.canonicalize().ok())
        .map(|up| up.join(folder.file_name().unwrap_or_default()));
    let rest = path
        .strip_prefix(folder)
        .ok()
        .or_else(|| path.strip_prefix(real?).ok());
    let rest = rest.ok_or_else(|| {
        format!("{} is not in {}", path.display(), folder.display())
    })?;
    let text = rest.to_str().ok_or("This name cannot be on Drive.")?;
    if text.split('/').any(|p| p == OWN_DIR || p == "..") {
        return Err(format!("{} is not on Drive.", path.display()));
    }
    Ok(text.into())
}

/// Does something with many files at the same time. `work` gets each one, and a
/// function that tells how many more bytes are done and whether to go on.
fn each<T: Sync>(
    all: &[(String, u64, T)],
    lanes: usize,
    tell: Tell,
    work: impl Fn(&str, &T, &dyn Fn(u64) -> bool) -> Result<(), String> + Sync,
) -> Result<Vec<(String, String)>, String> {
    let (next, over) = (AtomicUsize::new(0), AtomicBool::new(false));
    let far = Mutex::new(Far {
        of: all.len(),
        of_bytes: all.iter().map(|a| a.1).sum(),
        ..Default::default()
    });
    let (skipped, gone) = (Mutex::new(vec![]), AtomicBool::new(false));
    std::thread::scope(|t| {
        let work = &work;
        let workers: Vec<_> = (0..lanes.clamp(1, all.len().max(1)))
            .map(|_| {
                t.spawn(|| {
                    while !gone.load(Relaxed) {
                        let Some((path, size, x)) =
                            all.get(next.fetch_add(1, Relaxed))
                        else {
                            return;
                        };
                        let counted = std::cell::Cell::new(0);
                        let count = |now: u64| {
                            let now = now.min(*size).max(counted.get());
                            let more = now - counted.replace(now);
                            far.lock().unwrap().bytes += more;
                            !gone.load(Relaxed)
                        };
                        if let Err(why) = work(path, x, &count) {
                            skipped.lock().unwrap().push((path.clone(), why))
                        }
                        count(*size);
                        far.lock().unwrap().files += 1;
                    }
                })
            })
            .collect();
        let news = t.spawn(|| {
            // Whoever leaves gives up.
            while !over.load(Relaxed) {
                let now = json!({"far": *far.lock().unwrap()});
                if tell(now).is_err() {
                    gone.store(true, Relaxed)
                }
                std::thread::park_timeout(NEWS)
            }
        });
        for w in workers {
            let _ = w.join();
        }
        over.store(true, Relaxed);
        news.thread().unpark()
    });
    if gone.load(Relaxed) {
        return Err("given up".into());
    }
    let mut skipped = skipped.into_inner().unwrap();
    skipped.sort();
    Ok(skipped)
}

/// In words that help.
fn reason(e: &io::Error) -> String {
    match e.raw_os_error() {
        Some(libc::ENETUNREACH) => "there is no connection to Drive".into(),
        Some(libc::ESTALE) => "it has just changed on Drive".into(),
        Some(libc::EACCES) => "Google signed you out".into(),
        Some(libc::EBUSY) => "Google allows no more requests for now".into(),
        Some(libc::ECANCELED) => "it was stopped".into(),
        _ => e.to_string(),
    }
}

/// Asks the worker what the record says.
fn known(w: &Handle, paths: &[String]) -> Result<Found, String> {
    let (to, answer) = channel();
    w.send(Cmd::Known(paths.to_vec(), to));
    let found = answer
        .recv_timeout(Duration::from_secs(120))
        .map_err(|_| "GoSync does not answer.")??;
    for (p, f) in paths.iter().zip(&found.files) {
        if f.is_empty() {
            return Err(format!(
                "\"{p}\" is not on Drive, or was not synced yet."
            ));
        }
    }
    Ok(found)
}

/// Gets everything in these places that is only on Drive.
fn fetch(w: &Handle, found: &Found, tell: Tell) -> Result<Outcome, String> {
    let mut all = BTreeMap::new();
    for k in found.files.iter().flatten().filter(|k| k.mark.is_some()) {
        if let Some(m) = found.tree.away(Path::new(&k.path)) {
            all.insert(k.path.clone(), m.size);
        }
    }
    let need: u64 = all.values().sum();
    let free = found.tree.free_space().map_err(|e| e.to_string())?;
    if need.saturating_add(KEEP_FREE) > free {
        return Err(format!(
            "This needs {}, but only {} are free on this computer.",
            size(need),
            size(free.saturating_sub(KEEP_FREE))
        ));
    }
    let all: Vec<_> = all.into_iter().map(|(p, n)| (p, n, ())).collect();
    let lanes = w.view().pace.lanes.get();
    let skipped = each(&all, lanes, tell, |path, _, count| {
        let news = |have, _| count(have);
        let done = found.tree.fetch(Path::new(path), &news);
        done.map_err(|e| reason(&e))
    })?;
    let missing: u64 = all
        .iter()
        .filter(|a| skipped.iter().any(|s| s.0 == a.0))
        .map(|a| a.1)
        .sum();
    let n = all.len() - skipped.len();
    Ok(Outcome {
        text: match (all.len(), n) {
            (0, _) => "Everything is here already.".into(),
            _ => format!(
                "Downloaded: {} ({}).",
                count(n, "file", "files"),
                size(need - missing)
            ),
        },
        skipped,
    })
}

/// Removes what is safe on Drive.
fn free(w: &Handle, found: &Found, tell: Tell) -> Result<Outcome, String> {
    let mut all: BTreeMap<String, Option<Mark>> = BTreeMap::new();
    let mut skipped = vec![];
    for files in &found.files {
        // What is there, also if Drive does not have it yet.
        let top = files[0].path.clone();
        let here = found.tree.files(Path::new(&top));
        for path in here.map_err(|e| e.to_string())? {
            let Some(path) = path.to_str() else { continue };
            all.insert(path.into(), None);
        }
        for k in files {
            if !all.contains_key(&k.path) {
                continue;
            }
            if k.kept {
                all.remove(&k.path);
                skipped.push((k.path.clone(), "it is always kept here".into()))
            } else {
                all.insert(k.path.clone(), k.mark.clone());
            }
        }
    }
    let all: Vec<_> = all
        .into_iter()
        .map(|(p, m)| (p, m.as_ref().map_or(0, |m| m.size), m))
        // There is nothing to gain.
        .filter(|a| a.2.is_none() || a.1 > 0)
        .collect();
    let (files, bytes) = (AtomicUsize::new(0), Mutex::new(0));
    let lanes = w.view().pace.lanes.get();
    let mut more = each(&all, lanes, tell, |path, mark, go_on| {
        if !go_on(0) {
            return Ok(());
        }
        let no = |why: &str| Err(why.to_string());
        let Some(mark) = mark else {
            return no("it is not on Drive yet");
        };
        match found.tree.free(Path::new(path), mark) {
            Ok(Freed::Yes(n)) => {
                files.fetch_add(1, Relaxed);
                *bytes.lock().unwrap() += n;
                Ok(())
            }
            Ok(Freed::Already) => Ok(()),
            Ok(Freed::Open) => no("a program has it open"),
            Ok(Freed::Changed) => no("it has changes that are not on Drive"),
            Ok(Freed::NotOnDrive) => {
                no("Drive has another version, or has it in the trash")
            }
            Ok(Freed::Program) => {
                no("it is a program, and Drive does not remember that")
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(reason(&e)),
        }
    })?;
    skipped.append(&mut more);
    skipped.sort();
    let n = files.into_inner();
    Ok(Outcome {
        text: match n {
            0 => "No space was freed.".into(),
            n => format!(
                "Freed: {} ({}). They are on Drive only now.",
                count(n, "file", "files"),
                size(bytes.into_inner().unwrap())
            ),
        },
        skipped,
    })
}

/// Carries out one of the commands. The paths are full ones.
pub fn run(
    w: &Handle,
    how: &str,
    with: &Value,
    tell: Tell,
) -> Result<Value, String> {
    let folder = w.view().folder.clone();
    let paths: Vec<PathBuf> = serde_json::from_value(with["paths"].clone())
        .map_err(|e| e.to_string())?;
    let paths = paths
        .iter()
        .map(|p| below(&folder, p))
        .collect::<Result<Vec<_>, _>>()?;
    if paths.is_empty() {
        return Err("Please name a file or folder.".into());
    }
    let found = known(w, &paths)?;
    let ids = || found.files.iter().map(|f| f[0].id.clone()).collect();
    let done = match how {
        "fetch" => fetch(w, &found, tell)?,
        "keep" => {
            let mut done = fetch(w, &found, tell)?;
            // Afterwards, or the sync would get the same files too. What did
            // not come now, it gets later.
            w.send(Cmd::Keep(ids(), true));
            done.text += " From now on it stays here.";
            done
        }
        "unkeep" => {
            let keep = w.view().keep.clone();
            for (p, f) in paths.iter().zip(&found.files) {
                if f[0].kept && !keep.contains(&f[0].id) {
                    return Err(format!(
                        "\"{p}\" is in a folder that is always kept here."
                    ));
                }
            }
            w.send(Cmd::Keep(ids(), false));
            Outcome {
                text: "It is still here. To remove it from this computer: \
                    gosync free PATH"
                    .into(),
                ..Default::default()
            }
        }
        "free" => free(w, &found, tell)?,
        _ => return Err("Please run: gosync --help".into()),
    };
    Ok(json!(done))
}

/// `gosync on-demand on` and `off`
pub fn switch(w: &Handle, on: bool) -> Result<String, String> {
    {
        let mut v = w.view();
        if !v.ready {
            return Err("please choose what to sync first: gosync setup".into());
        }
        if v.on_demand == on && !v.leaving {
            let now = if on { "on" } else { "off" };
            return Ok(format!("Files on demand are {now} already."));
        }
        v.demand_trouble.clear();
    }
    w.send(Cmd::OnDemand(on));
    for _ in 0..6000 {
        std::thread::sleep(Duration::from_millis(20));
        let v = w.view();
        if !v.demand_trouble.is_empty() {
            return Err(v.demand_trouble.clone());
        }
        if on && v.on_demand && v.shown {
            return Ok(
                "Files on demand are on. New files are downloaded when \
                you open them.\nFiles that are here stay here. To make room: \
                gosync free PATH"
                    .into(),
            );
        }
        if !on && !v.on_demand {
            return Ok("Files on demand end as soon as everything is \
                downloaded. See how far it is with: gosync status"
                .into());
        }
    }
    Err("GoSync does not answer.".into())
}
