// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Reading the local folder.

use crate::store::{Base, BaseEntry};
use crate::sum::{self, SumKind, Sums};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, Metadata};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;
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
    /// A second checksum, if the first is a weak one, see `sum`. Empty: not
    /// needed, or not known.
    pub strong: String,
    pub size: u64,
    pub mtime_ns: i64,
    /// When size and time were read.
    pub checked_ns: i64,
    /// Only a mark is here, the content is on Drive under this ID.
    pub away: Option<String>,
}

/// Stands for a file whose content is only on Drive: a link that leads
/// nowhere, in the place of the file. So it moves and disappears with its
/// folder like a file, no program can take it for the content, and what is not
/// there was really deleted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mark {
    pub id: String,
    pub md5: String,
    pub size: u64,
    pub modified_ms: i64,
}

impl Mark {
    /// Where the link leads. No other link begins like this.
    pub fn text(&self) -> String {
        let Mark {
            id,
            md5,
            size,
            modified_ms,
        } = self;
        format!("gosync-on-drive:{id}:{md5}:{size}:{modified_ms}")
    }

    /// None if this is any other link.
    pub fn parse(text: &str) -> Option<Mark> {
        let mut parts = text.strip_prefix("gosync-on-drive:")?.split(':');
        let mark = Mark {
            id: parts.next()?.into(),
            md5: parts.next()?.into(),
            size: parts.next()?.parse().ok()?,
            modified_ms: parts.next()?.parse().ok()?,
        };
        // Only what `text` would write, to the last letter.
        (mark.text() == text && !mark.id.is_empty() && sum::is_sum(&mark.md5))
            .then_some(mark)
    }

    /// The mark at this path, if there is one.
    pub fn read(path: &Path) -> Option<Mark> {
        Mark::parse(fs::read_link(path).ok()?.to_str()?)
    }

    /// Makes the mark. Fails if there is anything at this path.
    pub fn write(&self, path: &Path) -> io::Result<()> {
        #[cfg(unix)]
        return std::os::unix::fs::symlink(self.text(), path);
        #[cfg(not(unix))]
        {
            let _ = path;
            Err(io::ErrorKind::Unsupported.into())
        }
    }

    /// As the scan finds it.
    pub fn entry(&self) -> LocalEntry {
        LocalEntry {
            is_dir: false,
            md5: self.md5.clone(),
            strong: String::new(),
            size: self.size,
            mtime_ns: self.modified_ms.saturating_mul(1_000_000),
            checked_ns: 0,
            away: Some(self.id.clone()),
        }
    }
}

/// Everything in the synced folder, by path. Paths are relative and use "/".
#[derive(Clone, Debug, Default)]
pub struct Local {
    pub entries: BTreeMap<String, LocalEntry>,
    /// Paths that could not be read, or are not plain files. Nothing at or
    /// below them is touched, and they never count as deleted.
    pub unreadable: BTreeMap<String, String>,
    /// Files that somebody is still writing. Their content is not known, so
    /// nothing may be done to them in this round.
    pub writing: BTreeSet<String>,
    /// Folders where another disk is mounted. They are in `unreadable` too.
    pub disks: Vec<String>,
}

/// Shown for such a folder.
const OTHER_DISK: &str = "another drive is mounted here, so it is not synced";

/// Which disk something is on. A folder on another one than the folder above it
/// is empty as soon as that disk is unplugged, and that must not look as if
/// somebody had deleted everything in it.
pub fn disk(path: &Path, m: &Metadata) -> u64 {
    #[cfg(any(feature = "pretend", debug_assertions))]
    if PLUGGED.with_borrow(|all| all.iter().any(|d| path.starts_with(d))) {
        return u64::MAX;
    }
    let _ = path;
    #[cfg(unix)]
    return std::os::unix::fs::MetadataExt::dev(m);
    #[cfg(not(unix))]
    {
        let _ = m;
        0
    }
}

#[cfg(any(feature = "pretend", debug_assertions))]
thread_local! {
    /// Folders that count as other disks on this thread, for tests.
    pub static PLUGGED: std::cell::RefCell<Vec<PathBuf>> =
        const { std::cell::RefCell::new(vec![]) };
}

/// The disk of the synced folder itself.
fn own_disk(root: &Path) -> io::Result<u64> {
    Ok(disk(root, &fs::metadata(root)?))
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

/// When anything about a file was last changed, also its name, its time or
/// the file behind the name. No program can set this back. 0 if the system
/// does not tell.
pub fn touched_ns(m: &Metadata) -> i64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        m.ctime()
            .saturating_mul(1_000_000_000)
            .saturating_add(m.ctime_nsec())
    }
    #[cfg(not(unix))]
    {
        let _ = m;
        0
    }
}

/// Whether files with this name are never synced.
pub fn ignored(name: &str) -> bool {
    IGNORED.contains(&name)
}

/// Whether a program makes such a file next to a document only while it is
/// open: LibreOffice, Microsoft Office, vim, and programs of GNOME.
pub fn is_lock(path: &str) -> bool {
    let n = name(path);
    let vim = n.rsplit_once(".sw").is_some_and(|(of, end)| {
        of.len() > 1 && of.starts_with('.') && matches!(end, "p" | "o" | "x")
    });
    n.starts_with(".~lock.") && n.ends_with('#')
        || n.starts_with("~$")
        || n.starts_with(".goutputstream-")
        || vim
}

/// The path on disk for a path in the synced folder.
pub fn full(root: &Path, rel: &str) -> PathBuf {
    let mut p = root.to_path_buf();
    p.extend(rel.split('/').filter(|s| !s.is_empty()));
    p
}

/// What a pass is busy with before its first step, for whoever wants to show
/// it.
#[derive(Default)]
pub struct Looking(Mutex<Look>);

/// What `Looking` says at one moment.
#[derive(Clone, Copy, Debug, Default)]
pub struct Look {
    /// Since when Google has been asked for its files. None: this computer's
    /// files are being read.
    pub asking: Option<Instant>,
    /// Files whose contents were read in this look, and their size.
    pub files: usize,
    pub bytes: u64,
}

impl Looking {
    /// What is going on right now.
    pub fn get(&self) -> Look {
        *self.0.lock().unwrap()
    }

    /// From now on Google is being asked.
    pub fn ask(&self) {
        *self.0.lock().unwrap() = Look {
            asking: Some(Instant::now()),
            files: 0,
            bytes: 0,
        }
    }

    /// From now on local files are being read.
    pub fn read(&self) {
        *self.0.lock().unwrap() = Look::default()
    }

    /// For a copy of one that is somewhere else.
    pub fn set(&self, l: Look) {
        *self.0.lock().unwrap() = l
    }

    fn add(&self, files: usize, bytes: u64) {
        let mut l = self.0.lock().unwrap();
        l.files += files;
        l.bytes += bytes;
    }
}

/// The disk and the number of a file. It keeps them when it is renamed. None if
/// there is no file, or the system does not tell.
pub fn number(path: &Path) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = fs::symlink_metadata(path).ok()?;
        m.is_file().then(|| (m.dev(), m.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// Whether the file with this number is anywhere in the folder. Also true if a
/// part of the folder could not be read.
pub fn has_number(root: &Path, wanted: (u64, u64)) -> bool {
    let mut todo = vec![root.to_path_buf()];
    while let Some(dir) = todo.pop() {
        let list = match fs::read_dir(&dir) {
            Ok(l) => l,
            // Deleted since then.
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => return true,
        };
        for e in list.flatten() {
            if dir == root && e.file_name() == OWN_DIR {
                continue;
            }
            match e.file_type() {
                Ok(t) if t.is_dir() => todo.push(e.path()),
                Ok(t) if t.is_file() && number(&e.path()) == Some(wanted) => {
                    return true
                }
                _ => {}
            }
        }
    }
    false
}

/// Whether somebody is probably still writing a file. `calm` is how long it has
/// to rest, `now` and `mtime` are nanoseconds.
fn is_fresh(mtime: i64, now: i64, calm: i64) -> bool {
    calm > 0 && (now - calm..=now).contains(&mtime)
}

/// Changes whenever a file is added, edited, renamed or deleted. Much cheaper
/// than a scan. A file that is still being written only counts once it rests;
/// the second answer is whether there is one.
pub fn fingerprint(root: &Path, calm: i64) -> (u64, bool) {
    /// One folder, and everything below it.
    fn walk(
        dir: &Path,
        top: bool,
        own: Option<u64>,
        calm: i64,
        writing: &mut bool,
        h: &mut impl std::hash::Hasher,
    ) {
        use std::hash::Hash;
        let Ok(list) = fs::read_dir(dir) else { return };
        for e in list.flatten() {
            let name = e.file_name();
            if top && name == OWN_DIR || name.to_str().is_some_and(ignored) {
                continue;
            }
            let Ok(m) = e.metadata() else { continue }; // does not follow links
            if m.is_file() && is_fresh(mtime_ns(&m), now_ns(), calm) {
                *writing = true;
                continue;
            }
            (&name, m.is_dir()).hash(h);
            if m.is_dir() {
                let same = own == Some(disk(&e.path(), &m));
                same.hash(h);
                if same {
                    walk(&e.path(), false, own, calm, writing, h)
                }
            } else {
                (m.len(), mtime_ns(&m), touched_ns(&m)).hash(h)
            }
            0u8.hash(h);
        }
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let mut writing = false;
    walk(root, true, own_disk(root).ok(), calm, &mut writing, &mut h);
    (std::hash::Hasher::finish(&h), writing)
}

/// Reads the whole folder. Only files that look changed are opened; for the
/// others the known checksum is used. One that was written less than `calm`
/// nanoseconds ago is not read: a large one would have changed again before the
/// end, every time.
pub fn scan(
    root: &Path,
    base: &Base,
    cache: &mut HashCache,
    looking: &Looking,
    calm: i64,
    kind: SumKind,
) -> io::Result<Local> {
    let mut out = Local::default();
    let own = own_disk(root)?;
    walk(root, "", own, base, cache, looking, calm, kind, &mut out)?;
    cache.retain(|p, _| out.entries.contains_key(p));
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn walk(
    root: &Path,
    rel: &str,
    own: u64,
    base: &Base,
    cache: &mut HashCache,
    looking: &Looking,
    calm: i64,
    kind: SumKind,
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
        let meta = match fs::symlink_metadata(item.path()) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => {
                out.unreadable.insert(path, e.to_string());
                continue;
            }
        };
        // Only now: UFS may write down the time of a change when it is asked
        // for it. The file is read after this, so nothing is missed.
        let checked_ns = now_ns();
        if meta.is_dir() && disk(&item.path(), &meta) != own {
            out.unreadable.insert(path.clone(), OTHER_DISK.into());
            out.disks.push(path);
        } else if meta.is_dir() {
            out.entries.insert(
                path.clone(),
                LocalEntry {
                    is_dir: true,
                    md5: String::new(),
                    strong: String::new(),
                    size: 0,
                    mtime_ns: 0,
                    checked_ns,
                    away: None,
                },
            );
            if let Err(e) =
                walk(root, &path, own, base, cache, looking, calm, kind, out)
            {
                out.unreadable.insert(path, e.to_string());
            }
        } else if meta.is_file() {
            let (size, mtime) = (meta.len(), mtime_ns(&meta));
            // Same size and time as before, and the file was already at rest
            // when that was noted. If it had just been written, it could have
            // changed again within the same tick of the clock. Size and time
            // alone are not enough: another file can have the same.
            let touched = touched_ns(&meta);
            let settled = |s: u64, m: i64, c: i64| {
                s == size && m == mtime && mtime < c - FRESH_NS && touched <= c
            };
            let old = base.by_path.get(&path).filter(|b| !b.is_dir);
            // The checksum, if there is no need to read the file.
            if let Some(b) =
                old.filter(|b| settled(b.size, b.mtime_ns, b.checked_ns))
            {
                let e = LocalEntry {
                    is_dir: false,
                    md5: b.md5.clone(),
                    strong: b.strong.clone(),
                    size,
                    mtime_ns: mtime,
                    checked_ns: b.checked_ns,
                    away: None,
                };
                out.entries.insert(path, e);
                continue;
            }
            let known = cache
                .get(&path)
                .filter(|c| settled(c.size, c.mtime_ns, c.checked_ns))
                .map(|c| {
                    let sums = Sums {
                        sum: c.md5.clone(),
                        strong: c.strong.clone(),
                    };
                    (sums, c.checked_ns)
                });
            let (sums, checked_ns) = match known {
                Some(k) => k,
                None if is_fresh(mtime, checked_ns, calm) => {
                    out.writing.insert(path);
                    continue;
                }
                None => {
                    let tell = |n| looking.add(0, n);
                    match sum::of_file(&item.path(), kind, tell) {
                        Ok(h) => {
                            looking.add(1, 0);
                            (h, checked_ns)
                        }
                        Err(e) if e.kind() == io::ErrorKind::NotFound => {
                            continue
                        }
                        Err(e) => {
                            out.unreadable.insert(path, e.to_string());
                            continue;
                        }
                    }
                }
            };
            let mut e = LocalEntry {
                is_dir: false,
                md5: sums.sum,
                strong: sums.strong,
                size,
                mtime_ns: mtime,
                checked_ns,
                away: None,
            };
            cache.insert(path.clone(), e.clone());
            if let Some(b) = old {
                e.md5 = version(&e, b)
            }
            out.entries.insert(path, e);
        } else if let Some(mark) = Mark::read(&item.path()) {
            out.entries.insert(path, mark.entry());
        } else {
            out.unreadable
                .insert(path, "links and special files are not synced".into());
        }
    }
    Ok(())
}

/// The checksum of a file that was read, as the planner has to see it. If it is
/// a weak one and the same as before, only the strong one can tell whether the
/// content is. In doubt it counts as edited: to send a file once more does no
/// harm, but an edit that nobody notices does.
fn version(e: &LocalEntry, old: &BaseEntry) -> String {
    if e.strong.is_empty() || e.size != old.size || !sum::same(&e.md5, &old.md5)
    {
        e.md5.clone()
    } else if e.strong == old.strong
        // Opened with files on demand: that checks the content and sets the
        // date, and an edit changes it.
        || old.strong.is_empty() && e.mtime_ns == old.mtime_ns
    {
        old.md5.clone()
    } else {
        format!("{}~{}", e.md5, e.strong)
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_our_own_links_are_marks() {
        let mark = Mark {
            id: "1aB_-9".into(),
            md5: "0123456789abcdef0123456789abcdef".into(),
            size: 12,
            modified_ms: -5,
        };
        let text = mark.text();
        assert_eq!(Mark::parse(&text), Some(mark.clone()));
        for other in [
            "",
            "/etc/passwd",
            "gosync-on-drive:",
            &text.replace("1aB_-9", ""),
            &text.replace(":12:", ":+12:"),
            &text.replace(":12:", ":-12:"),
            &text.replace("0123", "012"),
            &text.replace("abc", "ABC"),
            &format!("{text}:"),
            &format!("{text} "),
            &format!("/{text}"),
        ] {
            assert_eq!(Mark::parse(other), None, "{other}");
        }
    }

    #[test]
    fn counts_only_what_is_read() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("a")).unwrap();
        fs::write(dir.path().join("a/one"), vec![1; 600_000]).unwrap();
        fs::write(dir.path().join("two"), b"12345").unwrap();
        for p in ["a/one", "two"] {
            fs::File::options()
                .write(true)
                .open(dir.path().join(p))
                .unwrap()
                .set_modified(
                    std::time::SystemTime::now()
                        - std::time::Duration::from_secs(3600),
                )
                .unwrap();
        }
        let (mut cache, looking) = (HashCache::new(), Looking::default());
        looking.ask();
        assert!(looking.get().asking.is_some());
        looking.read();
        scan(
            dir.path(),
            &Base::default(),
            &mut cache,
            &looking,
            0,
            SumKind::Md5,
        )
        .unwrap();
        let l = looking.get();
        assert!(l.asking.is_none());
        assert_eq!((l.files, l.bytes), (2, 600_005));
        looking.read();
        scan(
            dir.path(),
            &Base::default(),
            &mut cache,
            &looking,
            0,
            SumKind::Md5,
        )
        .unwrap();
        assert_eq!(
            (looking.get().files, looking.get().bytes),
            (0, 0),
            "known files are not read again"
        );
    }
}
