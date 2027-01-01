// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A pretend Google Drive in memory, with faults on request.
//! Used by the tests, and by the app's demo mode.

use crate::remote::*;
use crate::sum::{self, Hasher, SumKind};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// What is on the pretend Drive, and which faults it should have.
#[derive(Default)]
pub struct Drive {
    /// Behaves like OneDrive: its checksum, no reserved IDs, and never two
    /// items with one name in a folder.
    pub like_onedrive: bool,
    /// What `get` last said about a file, and versions that an upload replaced
    /// although they were newer than that. Drive cannot prevent this.
    pub checked: BTreeMap<String, Vec<u8>>,
    pub raced: Vec<Vec<u8>>,
    /// All items by ID, with their content.
    pub items: BTreeMap<String, (RemoteFile, Vec<u8>)>,
    /// IDs in the order they were changed. A token is a place in this list.
    pub log: Vec<String>,
    /// IDs that were deleted for good.
    pub removed: Vec<String>,
    /// For new IDs and times.
    pub next: u64,
    /// The next token is refused as too old.
    pub expired: bool,
    /// Counts down on each request; at 0 the connection drops.
    pub fail_in: Option<u32>,
    /// The request is carried out, but the answer is lost.
    pub fail_after: bool,
    /// Requests that changed something.
    pub writes: usize,
    /// Makes every request take this long.
    pub delay: Duration,
    /// An upload takes so much longer.
    pub slow: Duration,
    /// So many uploads arrive with a wrong byte.
    pub garble: usize,
    /// Bytes handed out in downloads.
    pub sent: usize,
    /// Transfers that were broken off on their way.
    pub broken: usize,
    /// Downloads that are running, and the most at the same time.
    pub running: usize,
    pub most: usize,
}

/// The checksum, as Drive gives it.
fn checksum(data: &[u8], kind: SumKind) -> String {
    sum::of_data(data, kind).sum
}

/// The checksum of something that comes in pieces.
#[derive(Clone)]
pub struct Sum(Hasher);

impl Default for Sum {
    fn default() -> Sum {
        Sum(Hasher::new(SumKind::Md5))
    }
}

impl Sum {
    pub fn add(&mut self, data: &[u8]) {
        self.0.update(data)
    }

    pub fn text(&self) -> String {
        self.0.finish().sum
    }
}

impl Drive {
    /// The checksum that its files have.
    pub fn sums(&self) -> SumKind {
        if self.like_onedrive {
            SumKind::QuickXor
        } else {
            SumKind::Md5
        }
    }

    /// What OneDrive says if the name is taken in this folder by something
    /// other than `id`.
    fn name_is_free(&self, id: &str, parent: &str, name: &str) -> Result<()> {
        let taken = self.like_onedrive
            && self.child(parent, name).is_some_and(|f| f.id != id);
        if taken {
            Err(RemoteError::AlreadyExists)
        } else {
            Ok(())
        }
    }

    /// The item with this name, in whatever letters.
    fn child(&self, parent: &str, name: &str) -> Option<RemoteFile> {
        let name = name.to_lowercase();
        self.live().into_iter().find(|f| {
            f.parent.as_deref() == Some(parent) && f.name.to_lowercase() == name
        })
    }

    /// Reads a file that is being uploaded, and damages it if asked to.
    fn receive(&mut self, mut from: fs::File) -> Result<Vec<u8>> {
        let mut data = vec![];
        std::io::Read::read_to_end(&mut from, &mut data)
            .map_err(|e| RemoteError::Other(e.to_string()))?;
        if self.garble > 0 && !data.is_empty() {
            self.garble -= 1;
            data[0] ^= 1;
        }
        Ok(data)
    }

    /// A time that is later than all before it.
    fn stamp(&mut self) -> i64 {
        self.next += 1;
        1_600_000_000_000 + self.next as i64
    }

    /// Notes a change and returns the item as Drive would show it.
    fn touched(&mut self, id: &str) -> RemoteFile {
        self.log.push(id.into());
        self.effective(id)
    }

    /// How many items are in the trash.
    pub fn trashed(&self) -> usize {
        self.items.keys().filter(|i| self.in_trash(i)).count()
    }

    /// Whether an item, or a folder above it, is in the trash.
    pub fn in_trash(&self, id: &str) -> bool {
        let mut at = Some(id.to_string());
        while let Some(i) = at {
            let Some((f, _)) = self.items.get(&i) else {
                return i != "root";
            };
            if f.trashed {
                return true;
            }
            at = f.parent.clone();
        }
        false
    }

    /// The item as Drive shows it: what is in a trashed folder is trashed too.
    fn effective(&self, id: &str) -> RemoteFile {
        RemoteFile {
            trashed: self.in_trash(id),
            ..self.items[id].0.clone()
        }
    }

    /// Adds an item with a given ID.
    pub fn put(
        &mut self,
        id: &str,
        parent: &str,
        name: &str,
        kind: Kind,
        data: &[u8],
    ) -> RemoteFile {
        let modified_ms = self.stamp();
        let f = RemoteFile {
            id: id.into(),
            name: name.into(),
            parent: Some(parent.into()),
            kind,
            size: data.len() as u64,
            modified_ms,
            md5: (kind == Kind::File).then(|| checksum(data, self.sums())),
            trashed: false,
        };
        self.items.insert(id.into(), (f, data.to_vec()));
        self.touched(id)
    }

    /// The ID for something new, if there is a place for it.
    fn place(&mut self, id: &str, home: &str, name: &str) -> Result<String> {
        self.name_is_free("", home, name)?;
        if self.items.contains_key(id) {
            return Err(RemoteError::AlreadyExists);
        }
        Ok(if self.like_onedrive {
            self.fresh_id()
        } else {
            id.into()
        })
    }

    /// An ID that was never used.
    pub fn fresh_id(&mut self) -> String {
        self.next += 1;
        format!("id{:05}", self.next)
    }

    /// Adds a file as another user of the Drive would, and returns its ID.
    pub fn add(&mut self, parent: &str, name: &str, data: &str) -> String {
        let id = self.fresh_id();
        self.put(&id, parent, name, Kind::File, data.as_bytes());
        id
    }

    /// Adds a folder and returns its ID.
    pub fn mkdir(&mut self, parent: &str, name: &str) -> String {
        let id = self.fresh_id();
        self.put(&id, parent, name, Kind::Folder, b"");
        id
    }

    /// Gives a file new content.
    pub fn edit(&mut self, id: &str, data: &[u8]) -> RemoteFile {
        let modified_ms = self.stamp();
        let hash = checksum(data, self.sums());
        let (f, d) = self.items.get_mut(id).unwrap();
        (f.md5, f.size, f.modified_ms) =
            (Some(hash), data.len() as u64, modified_ms);
        *d = data.to_vec();
        self.touched(id)
    }

    /// Moves or renames an item.
    pub fn mv(&mut self, id: &str, parent: &str, name: &str) -> RemoteFile {
        let f = &mut self.items.get_mut(id).unwrap().0;
        (f.parent, f.name) = (Some(parent.into()), name.into());
        self.touched(id)
    }

    /// Moves an item to the trash.
    pub fn trash_it(&mut self, id: &str) -> RemoteFile {
        self.items.get_mut(id).unwrap().0.trashed = true;
        self.touched(id)
    }

    /// Deletes everything in the trash for good.
    pub fn empty_trash(&mut self) {
        let ids: Vec<String> = self
            .items
            .keys()
            .filter(|i| self.in_trash(i))
            .cloned()
            .collect();
        for id in ids {
            self.items.remove(&id);
            self.removed.push(id)
        }
    }

    /// All items that are not in the trash.
    pub fn live(&self) -> Vec<RemoteFile> {
        self.items
            .keys()
            .filter(|i| !self.in_trash(i))
            .map(|i| self.items[i].0.clone())
            .collect()
    }

    /// Whether a file is there in this version, and not in the trash.
    pub fn is_safe(&self, id: &str, md5: &str) -> bool {
        let f = self.items.get(id).filter(|_| !self.in_trash(id));
        f.and_then(|f| f.0.md5.as_deref())
            .is_some_and(|m| sum::same(m, md5))
    }

    /// Where an item is, with the names of the folders above it.
    pub fn path(&self, id: &str) -> String {
        if id == "root" {
            return String::new();
        }
        let f = &self.items[id].0;
        crate::local::join(&self.path(f.parent.as_ref().unwrap()), &f.name)
    }

    /// path -> content, or None for folders
    pub fn tree(&self) -> BTreeMap<String, Option<String>> {
        let live = self.live();
        let n = live.len();
        let t: BTreeMap<_, _> = live
            .iter()
            .map(|f| {
                let text = (f.kind == Kind::File).then(|| {
                    String::from_utf8(self.items[&f.id].1.clone()).unwrap()
                });
                (self.path(&f.id), text)
            })
            .collect();
        assert_eq!(t.len(), n, "two items with one name on Drive");
        t
    }

    /// The ID of the item at a path. Panics if there is none.
    pub fn id(&self, path: &str) -> String {
        self.live()
            .into_iter()
            .find(|f| self.path(&f.id) == path)
            .unwrap_or_else(|| panic!("no {path}"))
            .id
    }
}

/// A connection to the pretend Drive. Copies lead to the same one.
#[derive(Clone, Default)]
pub struct Fake(pub Arc<Mutex<Drive>>, Transfer);

impl Fake {
    /// Direct access, to change things behind GoSync's back.
    pub fn d(&self) -> MutexGuard<'_, Drive> {
        self.0.lock().unwrap()
    }

    /// The content of a file in exactly this version.
    pub fn version(&self, id: &str, md5: &str) -> Result<Vec<u8>> {
        self.call(false, |d| {
            let found = d.items.get(id).map(|f| f.1.clone());
            let data = found.filter(|_| {
                let there = d.items[id].0.md5.as_deref();
                there.is_some_and(|m| sum::same(m, md5))
            });
            let data = data.ok_or(RemoteError::NotFound)?;
            d.sent += data.len();
            Ok(data)
        })
    }

    /// Until it is broken off.
    fn wait(&self, delay: Duration) -> Result<()> {
        let end = Instant::now() + delay;
        while Instant::now() < end {
            if self.1.cancel.load(Relaxed) {
                self.d().broken += 1;
                return Err(RemoteError::Stopped);
            }
            let left = end.saturating_duration_since(Instant::now());
            std::thread::sleep(left.min(Duration::from_millis(20)))
        }
        Ok(())
    }

    /// Carries out a request with the delays and faults that were asked for.
    fn call<T>(
        &self,
        write: bool,
        f: impl FnOnce(&mut Drive) -> Result<T>,
    ) -> Result<T> {
        let delay = self.d().delay;
        self.wait(delay)?;
        let mut d = self.d();
        let failing = match &mut d.fail_in {
            Some(0) => true,
            Some(n) => {
                *n -= 1;
                false
            }
            None => false,
        };
        if failing && !d.fail_after {
            return Err(RemoteError::Offline);
        }
        d.writes += write as usize;
        let r = f(&mut d);
        if failing {
            Err(RemoteError::Offline)
        } else {
            r
        }
    }
}

/// At the start of an upload, as the real one does. Whatever becomes of the
/// name after that, the content stays.
fn open(from: &Path) -> Result<fs::File> {
    fs::File::open(from).map_err(|e| RemoteError::Other(e.to_string()))
}

impl Remote for Fake {
    fn sums(&self) -> SumKind {
        self.d().sums()
    }

    fn made(
        &mut self,
        id: &str,
        parent: &str,
        name: &str,
    ) -> Result<RemoteFile> {
        if !self.d().like_onedrive {
            return self.get(id);
        }
        self.call(false, |d| {
            let f = d.child(parent, name).ok_or(RemoteError::NotFound)?;
            Ok(d.effective(&f.id))
        })
    }
    fn helper(&self, t: &Transfer) -> Box<dyn Remote + Send> {
        Box::new(Fake(self.0.clone(), t.clone()))
    }

    fn root_id(&mut self) -> Result<String> {
        self.call(false, |_| Ok("root".into()))
    }

    fn start_token(&mut self) -> Result<String> {
        self.call(false, |d| {
            Ok(format!("{},{}", d.log.len(), d.removed.len()))
        })
    }

    fn list_all(&mut self) -> Result<Vec<RemoteFile>> {
        self.call(false, |d| {
            d.expired = false;
            Ok(d.live())
        })
    }

    fn changes(&mut self, token: &str) -> Result<Changes> {
        self.call(false, |d| {
            if d.expired {
                return Err(RemoteError::TokenExpired);
            }
            let (a, b) = token.split_once(',').unwrap();
            let mut ids: Vec<String> =
                d.log[a.parse::<usize>().unwrap()..].to_vec();
            ids.sort();
            ids.dedup();
            Ok(Changes {
                updated: ids
                    .iter()
                    .filter(|i| d.items.contains_key(*i))
                    .map(|i| d.effective(i))
                    .collect(),
                removed: d.removed[b.parse::<usize>().unwrap()..].to_vec(),
                token: format!("{},{}", d.log.len(), d.removed.len()),
            })
        })
    }

    fn get(&mut self, id: &str) -> Result<RemoteFile> {
        self.call(false, |d| {
            let Some(data) = d.items.get(id).map(|f| f.1.clone()) else {
                return Err(RemoteError::NotFound);
            };
            d.checked.insert(id.into(), data);
            Ok(d.effective(id))
        })
    }

    fn has_children(&mut self, id: &str) -> Result<bool> {
        self.call(false, |d| {
            Ok(d.live().iter().any(|f| {
                f.parent.as_deref() == Some(id) && !f.is_system_file()
            }))
        })
    }

    fn download(&mut self, id: &str, to: &mut File) -> Result<()> {
        // If the connection is about to drop, only half of the file arrives.
        let cut = {
            let d = self.d();
            d.fail_in == Some(0) && d.fail_after
        };
        {
            let mut d = self.d();
            d.running += 1;
            d.most = d.most.max(d.running)
        }
        let done = self.call(false, |d| {
            let other = |e: std::io::Error| RemoteError::Other(e.to_string());
            let data = &d.items.get(id).ok_or(RemoteError::NotFound)?.1;
            let at = to.seek(SeekFrom::End(0)).map_err(other)? as usize;
            let rest = data.get(at..).unwrap_or_default();
            d.sent += rest.len();
            to.write_all(if cut { &rest[..rest.len() / 2] } else { rest })
                .map_err(other)
        });
        self.d().running -= 1;
        done
    }

    fn new_id(&mut self) -> Result<String> {
        self.call(false, |d| {
            Ok(if d.like_onedrive {
                String::new()
            } else {
                d.fresh_id()
            })
        })
    }

    fn create_folder(
        &mut self,
        id: &str,
        parent: &str,
        name: &str,
    ) -> Result<RemoteFile> {
        self.call(true, |d| {
            let id = d.place(id, parent, name)?;
            Ok(d.put(&id, parent, name, Kind::Folder, b""))
        })
    }

    fn create_file(
        &mut self,
        id: &str,
        parent: &str,
        name: &str,
        from: &Path,
    ) -> Result<RemoteFile> {
        let from = open(from)?;
        let slow = self.d().slow;
        self.wait(slow)?;
        self.call(true, |d| {
            let id = d.place(id, parent, name)?;
            let data = d.receive(from)?;
            Ok(d.put(&id, parent, name, Kind::File, &data))
        })
    }

    fn update_file(&mut self, id: &str, from: &Path) -> Result<RemoteFile> {
        let from = open(from)?;
        let slow = self.d().slow;
        self.wait(slow)?;
        self.call(true, |d| {
            let data = d.receive(from)?;
            let was = d.items.get(id).map(|f| f.1.clone()).unwrap_or_default();
            if d.checked.get(id) != Some(&was) {
                d.raced.push(was)
            }
            Ok(d.edit(id, &data))
        })
    }

    fn move_to(
        &mut self,
        id: &str,
        parent: &str,
        name: &str,
    ) -> Result<RemoteFile> {
        self.call(true, |d| {
            d.name_is_free(id, parent, name)?;
            Ok(d.mv(id, parent, name))
        })
    }

    fn trash(&mut self, id: &str) -> Result<RemoteFile> {
        self.call(true, |d| Ok(d.trash_it(id)))
    }
}
