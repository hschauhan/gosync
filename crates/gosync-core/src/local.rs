//! Reading the local folder.

use crate::store::Base;
use md5::{Digest, Md5};
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File, Metadata};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// GoSync's own folder inside the synced folder: marker, unfinished downloads,
/// trash.
pub const OWN_DIR: &str = ".gosync";

/// A file changed this recently may change again without its time moving.
const FRESH_NS: i64 = 2_000_000_000;

/// Files that Windows and macOS leave everywhere. They are never synced.
const IGNORED: &[&str] = &[".DS_Store", "Thumbs.db", "desktop.ini"];

/// A file or folder as the last scan found it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalEntry {
    pub is_dir: bool,
    pub md5: String,
    pub size: u64,
    pub mtime_ns: i64,
    /// When size and time were read.
    pub checked_ns: i64,
}

/// Everything in the synced folder, by path. Paths are relative and use "/".
#[derive(Clone, Debug, Default)]
pub struct Local {
    pub entries: BTreeMap<String, LocalEntry>,
    /// Paths that could not be read, or are not plain files. Nothing at or
    /// below them is touched, and they never count as deleted.
    pub unreadable: BTreeMap<String, String>,
}

/// Hashes of files that are not in the base, kept between scans.
pub type HashCache = HashMap<String, LocalEntry>;

/// Nanoseconds since 1970.
pub fn now_ns() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0)
}

/// When a file was last changed. Negative before 1970, 0 if unknown.
pub fn mtime_ns(m: &Metadata) -> i64 {
    match m.modified().ok().map(|t| t.duration_since(UNIX_EPOCH)) {
        Some(Ok(d)) => d.as_nanos() as i64,
        Some(Err(e)) => -(e.duration().as_nanos() as i64),
        None => 0,
    }
}

/// Whether files with this name are never synced.
pub fn ignored(name: &str) -> bool {
    IGNORED.contains(&name)
}

/// The path on disk for a path in the synced folder.
pub fn full(root: &Path, rel: &str) -> PathBuf {
    let mut p = root.to_path_buf();
    p.extend(rel.split('/').filter(|s| !s.is_empty()));
    p
}

/// Reads in small pieces, so that large files need no more memory than small
/// ones.
pub fn hash_file(path: &Path) -> io::Result<String> {
    let mut f = File::open(path)?;
    let mut h = Md5::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        match f.read(&mut buf)? {
            0 => {
                return Ok(h
                    .finalize()
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect())
            }
            n => h.update(&buf[..n]),
        }
    }
}

/// Reads the whole folder. Only files that look changed are opened; for the
/// others the known checksum is used.
pub fn scan(
    root: &Path,
    base: &Base,
    cache: &mut HashCache,
) -> io::Result<Local> {
    let mut out = Local::default();
    walk(root, "", base, cache, &mut out)?;
    cache.retain(|p, _| out.entries.contains_key(p));
    Ok(out)
}

/// One folder, and everything below it.
fn walk(
    root: &Path,
    rel: &str,
    base: &Base,
    cache: &mut HashCache,
    out: &mut Local,
) -> io::Result<()> {
    for item in fs::read_dir(full(root, rel))? {
        let item = item?;
        let raw = item.file_name();
        let Some(name) = raw.to_str() else {
            let lossy = join(rel, &raw.to_string_lossy());
            out.unreadable
                .insert(lossy, "the name is not valid UTF-8".into());
            continue;
        };
        if (rel.is_empty() && name == OWN_DIR) || ignored(name) {
            continue;
        }
        let path = join(rel, name);
        let checked_ns = now_ns();
        let meta = match fs::symlink_metadata(item.path()) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => {
                out.unreadable.insert(path, e.to_string());
                continue;
            }
        };
        if meta.is_dir() {
            out.entries.insert(
                path.clone(),
                LocalEntry {
                    is_dir: true,
                    md5: String::new(),
                    size: 0,
                    mtime_ns: 0,
                    checked_ns,
                },
            );
            if let Err(e) = walk(root, &path, base, cache, out) {
                out.unreadable.insert(path, e.to_string());
            }
        } else if meta.is_file() {
            let (size, mtime) = (meta.len(), mtime_ns(&meta));
            // Same size and time as before, and the file was already at rest
            // when that was noted. If it had just been written, it could have
            // changed again within the same tick of the clock.
            let settled = |s: u64, m: i64, c: i64| {
                s == size && m == mtime && mtime < c - FRESH_NS
            };
            // The checksum, if there is no need to read the file.
            let known = match base.by_path.get(&path) {
                Some(b)
                    if !b.is_dir
                        && settled(b.size, b.mtime_ns, b.checked_ns) =>
                {
                    Some((b.md5.clone(), b.checked_ns))
                }
                _ => cache
                    .get(&path)
                    .filter(|c| settled(c.size, c.mtime_ns, c.checked_ns))
                    .map(|c| (c.md5.clone(), c.checked_ns)),
            };
            let (md5, checked_ns) = match known {
                Some(k) => k,
                None => match hash_file(&item.path()) {
                    Ok(h) => (h, checked_ns),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(e) => {
                        out.unreadable.insert(path, e.to_string());
                        continue;
                    }
                },
            };
            let e = LocalEntry {
                is_dir: false,
                md5,
                size,
                mtime_ns: mtime,
                checked_ns,
            };
            cache.insert(path.clone(), e.clone());
            out.entries.insert(path, e);
        } else {
            out.unreadable
                .insert(path, "links and special files are not synced".into());
        }
    }
    Ok(())
}

/// "docs" and "a.txt" make "docs/a.txt". The top folder is "".
pub fn join(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_string()
    } else {
        format!("{parent}/{name}")
    }
}

/// The folder a path is in: "" for the top folder.
pub fn parent(path: &str) -> &str {
    path.rfind('/').map_or("", |i| &path[..i])
}

/// The last part of a path.
pub fn name(path: &str) -> &str {
    path.rfind('/').map_or(path, |i| &path[i + 1..])
}

/// True if `path` is `top` or lies below it.
pub fn within(path: &str, top: &str) -> bool {
    path == top
        || (path.len() > top.len()
            && path.starts_with(top)
            && path.as_bytes()[top.len()] == b'/')
}
