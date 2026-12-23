//! A pretend Google Drive in memory, with faults on request.
#![allow(dead_code)]

use gosync_core::remote::*;
use gosync_core::{Engine, Mode, Options};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

/// A small random generator (SplitMix64). The same seed gives the same run, so
/// every failure can be repeated.
pub struct Rng(pub u64);

impl Rng {
    /// The next number.
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A number from 0 to n - 1.
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }

    /// True once in n times on average.
    pub fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }

    /// Any one of them.
    pub fn pick<'a, T>(&mut self, v: &'a [T]) -> Option<&'a T> {
        if v.is_empty() {
            None
        } else {
            Some(&v[self.below(v.len())])
        }
    }
}

#[derive(Default)]
pub struct Drive {
    pub items: BTreeMap<String, (RemoteFile, Vec<u8>)>,
    pub log: Vec<String>,
    pub removed: Vec<String>,
    next: u64,
    pub expired: bool,
    /// Counts down on each request; at 0 the connection drops.
    pub fail_in: Option<u32>,
    /// The request is carried out, but the answer is lost.
    pub fail_after: bool,
    pub writes: usize,
}

pub fn md5(data: &[u8]) -> String {
    let mut f = tempfile::NamedTempFile::new().unwrap();
    f.write_all(data).unwrap();
    gosync_core::local::hash_file(f.path()).unwrap()
}

impl Drive {
    fn stamp(&mut self) -> i64 {
        self.next += 1;
        1_600_000_000_000 + self.next as i64
    }

    fn touched(&mut self, id: &str) -> RemoteFile {
        self.log.push(id.into());
        self.effective(id)
    }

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

    fn effective(&self, id: &str) -> RemoteFile {
        RemoteFile {
            trashed: self.in_trash(id),
            ..self.items[id].0.clone()
        }
    }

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
            md5: (kind == Kind::File).then(|| md5(data)),
            trashed: false,
        };
        self.items.insert(id.into(), (f, data.to_vec()));
        self.touched(id)
    }

    pub fn fresh_id(&mut self) -> String {
        self.next += 1;
        format!("id{:05}", self.next)
    }

    pub fn add(&mut self, parent: &str, name: &str, data: &str) -> String {
        let id = self.fresh_id();
        self.put(&id, parent, name, Kind::File, data.as_bytes());
        id
    }

    pub fn mkdir(&mut self, parent: &str, name: &str) -> String {
        let id = self.fresh_id();
        self.put(&id, parent, name, Kind::Folder, b"");
        id
    }

    pub fn edit(&mut self, id: &str, data: &[u8]) -> RemoteFile {
        let modified_ms = self.stamp();
        let hash = md5(data);
        let (f, d) = self.items.get_mut(id).unwrap();
        (f.md5, f.size, f.modified_ms) =
            (Some(hash), data.len() as u64, modified_ms);
        *d = data.to_vec();
        self.touched(id)
    }

    pub fn mv(&mut self, id: &str, parent: &str, name: &str) -> RemoteFile {
        let f = &mut self.items.get_mut(id).unwrap().0;
        (f.parent, f.name) = (Some(parent.into()), name.into());
        self.touched(id)
    }

    pub fn trash_it(&mut self, id: &str) -> RemoteFile {
        self.items.get_mut(id).unwrap().0.trashed = true;
        self.touched(id)
    }

    pub fn live(&self) -> Vec<RemoteFile> {
        self.items
            .keys()
            .filter(|i| !self.in_trash(i))
            .map(|i| self.items[i].0.clone())
            .collect()
    }

    pub fn path(&self, id: &str) -> String {
        if id == "root" {
            return String::new();
        }
        let f = &self.items[id].0;
        gosync_core::local::join(
            &self.path(f.parent.as_ref().unwrap()),
            &f.name,
        )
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

    /// The Drive ID of the item at a path.
    pub fn id(&self, path: &str) -> String {
        self.live()
            .into_iter()
            .find(|f| self.path(&f.id) == path)
            .unwrap_or_else(|| panic!("no {path}"))
            .id
    }
}

#[derive(Clone, Default)]
pub struct Fake(pub Arc<Mutex<Drive>>);

impl Fake {
    pub fn d(&self) -> MutexGuard<'_, Drive> {
        self.0.lock().unwrap()
    }

    fn call<T>(
        &self,
        write: bool,
        f: impl FnOnce(&mut Drive) -> Result<T>,
    ) -> Result<T> {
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

impl Remote for Fake {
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
            if d.items.contains_key(id) {
                Ok(d.effective(id))
            } else {
                Err(RemoteError::NotFound)
            }
        })
    }

    fn has_children(&mut self, id: &str) -> Result<bool> {
        self.call(false, |d| {
            Ok(d.live().iter().any(|f| f.parent.as_deref() == Some(id)))
        })
    }

    fn download(&mut self, id: &str, to: &mut File) -> Result<()> {
        self.call(false, |d| {
            let data = &d.items.get(id).ok_or(RemoteError::NotFound)?.1;
            to.write_all(data)
                .map_err(|e| RemoteError::Other(e.to_string()))
        })
    }

    fn new_id(&mut self) -> Result<String> {
        self.call(false, |d| Ok(d.fresh_id()))
    }

    fn create_folder(
        &mut self,
        id: &str,
        parent: &str,
        name: &str,
    ) -> Result<RemoteFile> {
        self.call(true, |d| {
            if d.items.contains_key(id) {
                return Err(RemoteError::AlreadyExists);
            }
            Ok(d.put(id, parent, name, Kind::Folder, b""))
        })
    }

    fn create_file(
        &mut self,
        id: &str,
        parent: &str,
        name: &str,
        from: &Path,
    ) -> Result<RemoteFile> {
        self.call(true, |d| {
            if d.items.contains_key(id) {
                return Err(RemoteError::AlreadyExists);
            }
            let data = fs::read(from)
                .map_err(|e| RemoteError::Other(e.to_string()))?;
            Ok(d.put(id, parent, name, Kind::File, &data))
        })
    }

    fn update_file(&mut self, id: &str, from: &Path) -> Result<RemoteFile> {
        self.call(true, |d| {
            let data = fs::read(from)
                .map_err(|e| RemoteError::Other(e.to_string()))?;
            Ok(d.edit(id, &data))
        })
    }

    fn move_to(
        &mut self,
        id: &str,
        parent: &str,
        name: &str,
    ) -> Result<RemoteFile> {
        self.call(true, |d| Ok(d.mv(id, parent, name)))
    }

    fn trash(&mut self, id: &str) -> Result<RemoteFile> {
        self.call(true, |d| Ok(d.trash_it(id)))
    }
}

/// A folder and a Drive, both empty at the start.
pub struct World {
    pub drive: Fake,
    pub dir: tempfile::TempDir,
}

impl World {
    /// In a temporary folder, which is removed at the end.
    pub fn new() -> World {
        let w = World {
            drive: Fake::default(),
            dir: tempfile::tempdir().unwrap(),
        };
        fs::create_dir(w.folder()).unwrap();
        w
    }

    /// The synced folder.
    pub fn folder(&self) -> PathBuf {
        self.dir.path().join("sync")
    }

    /// A path in the synced folder.
    pub fn at(&self, p: &str) -> PathBuf {
        self.folder().join(p)
    }

    /// A new engine on the same record, like a restart of GoSync.
    pub fn engine(&self) -> Engine<Fake> {
        let o = Options {
            mode: Mode::TwoWay,
            ..Default::default()
        };
        Engine::new(
            self.drive.clone(),
            &self.dir.path().join("record.db"),
            &self.folder(),
            o,
        )
        .unwrap()
    }

    pub fn id(&self, path: &str) -> String {
        self.drive.d().id(path)
    }

    /// Writes a file, with the folders it needs.
    pub fn write(&self, p: &str, data: &str) {
        fs::create_dir_all(self.at(p).parent().unwrap()).unwrap();
        fs::write(self.at(p), data).unwrap();
    }

    /// The content of a file.
    pub fn read(&self, p: &str) -> String {
        fs::read_to_string(self.at(p)).unwrap()
    }

    /// What is in the synced folder.
    pub fn tree(&self) -> BTreeMap<String, Option<String>> {
        tree(&self.folder())
    }

    /// The same, without the content.
    pub fn paths(&self) -> Vec<String> {
        self.tree().into_keys().collect()
    }
}

/// All paths with their content, or None for folders.
pub fn tree(root: &Path) -> BTreeMap<String, Option<String>> {
    fn walk(dir: &Path, rel: &str, out: &mut BTreeMap<String, Option<String>>) {
        for e in fs::read_dir(dir).unwrap() {
            let e = e.unwrap();
            let name = e.file_name().into_string().unwrap();
            if rel.is_empty() && name == ".gosync" {
                continue;
            }
            let p = gosync_core::local::join(rel, &name);
            if e.file_type().unwrap().is_dir() {
                out.insert(p.clone(), None);
                walk(&e.path(), &p, out);
            } else if e.file_type().unwrap().is_file() {
                out.insert(p, Some(fs::read_to_string(e.path()).unwrap()));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, "", &mut out);
    out
}
