// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The small pictures on the icons: a cloud on files that are only on Drive, a
//! tick on those that are always here.
//!
//! gosyncd says which file gets which. File managers draw what the desktop has
//! noted about a file, so it is noted there. They look again when the system
//! reports a change, so the time of the last use is set: that changes nothing
//! else.
//!
//! All of this happens on a thread of its own. The file manager never waits.

use crate::ask;
use serde_json::Value;
use std::ffi::OsStr;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Until the next try, if gosyncd is not there.
const PAUSE: Duration = Duration::from_secs(20);

/// No line of gosyncd is longer.
const LONGEST: u64 = 1024 * 1024;

/// Where the emblems are noted.
pub trait Emblems {
    /// False if it is like that already. The empty name removes it.
    fn set(&self, path: &Path, emblem: &str) -> bool;
    /// The first of them is set in this folder.
    fn begin(&self, root: &Path);
    /// Files on demand are off. Whether there is something to remove.
    fn end(&self, root: &Path) -> bool;
}

/// Makes file managers look at this file again: the rights it has are set once
/// more. A new time of the last use is not enough, for Linux reports that like
/// reading. In the shown folder this does not reach the disk.
#[cfg(target_os = "linux")]
fn look(path: &Path) {
    let Ok(m) = std::fs::symlink_metadata(path) else {
        return;
    };
    // It would change what the link leads to.
    if !m.is_symlink() {
        let _ = std::fs::set_permissions(path, m.permissions());
    }
}

/// Makes file managers look at this file again.
#[cfg(not(target_os = "linux"))]
fn look(path: &Path) {
    use std::os::unix::ffi::OsStrExt;
    let Ok(at) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return;
    };
    let time = |tv_nsec| libc::timespec { tv_sec: 0, tv_nsec };
    let times = [time(libc::UTIME_NOW), time(libc::UTIME_OMIT)];
    // SAFETY: both live until it returns. A link is not followed.
    unsafe {
        libc::utimensat(
            libc::AT_FDCWD,
            at.as_ptr(),
            times.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        );
    }
}

/// Removes them everywhere.
fn clean(to: &dyn Emblems, root: &Path) {
    let mut todo = vec![root.to_path_buf()];
    while let Some(dir) = todo.pop() {
        let Ok(all) = std::fs::read_dir(dir) else {
            continue;
        };
        for e in all.flatten() {
            let path = e.path();
            if to.set(&path, "") {
                look(&path)
            }
            if e.file_type().is_ok_and(|k| k.is_dir()) {
                todo.push(path)
            }
        }
    }
}

/// Does what one line of gosyncd says.
pub fn hear(to: &dyn Emblems, v: &Value) {
    let path = |name: &str| {
        let p = PathBuf::from(v[name].as_str()?);
        p.is_absolute().then_some(p)
    };
    if let Some(root) = path("off") {
        if to.end(&root) {
            clean(to, &root)
        }
        return;
    }
    let (Some(root), Some(dir)) = (path("root"), path("dir")) else {
        return;
    };
    for (name, emblem) in v["files"].as_object().into_iter().flatten() {
        let emblem = emblem.as_str().unwrap_or_default();
        // Only what is right in this folder.
        if name.contains('/') || name == ".." || name == "." {
            continue;
        }
        if !emblem.is_empty() {
            to.begin(&root)
        }
        let at = dir.join(OsStr::new(name));
        if to.set(&at, emblem) {
            look(&at)
        }
    }
}

/// Listens until gosyncd ends.
fn listen(at: &Path, to: &dyn Emblems) -> io::Result<()> {
    let mut s = UnixStream::connect(at)?;
    let mut from = BufReader::new(s.try_clone()?);
    let mut next = || -> io::Result<Value> {
        let mut line = String::new();
        if (&mut from).take(LONGEST).read_line(&mut line)? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(serde_json::from_str(&line)?)
    };
    if next()?["protocol"] != 1 {
        return Err(io::ErrorKind::Unsupported.into());
    }
    s.write_all(b"{\"do\": [\"emblems\"]}\n")?;
    loop {
        let v = next()?;
        let begin = Instant::now();
        hear(to, &v);
        // The file manager reads each of these files again. In a large folder
        // it needs time for other things too.
        std::thread::sleep(begin.elapsed().min(PAUSE))
    }
}

/// Never ends.
pub fn follow(to: &dyn Emblems) {
    loop {
        if let Some(at) = ask::socket() {
            let _ = listen(&at, to);
        }
        std::thread::sleep(PAUSE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::RefCell;
    use std::os::unix::fs::MetadataExt;

    #[derive(Default)]
    struct Paper(RefCell<Vec<String>>);

    impl Emblems for Paper {
        fn set(&self, path: &Path, emblem: &str) -> bool {
            let line = format!("{}={emblem}", path.display());
            self.0.borrow_mut().push(line);
            false
        }

        fn begin(&self, _: &Path) {}

        fn end(&self, _: &Path) -> bool {
            false
        }
    }

    #[test]
    fn only_in_the_folder() {
        let p = Paper::default();
        hear(
            &p,
            &json!({"root": "/d", "dir": "/d/a", "files": {
                "x.txt": "cloud", "../y": "cloud", "..": "", "z": ""
            }}),
        );
        hear(
            &p,
            &json!({"root": "d", "dir": "a", "files": {"x": "cloud"}}),
        );
        hear(&p, &json!({"status": {}}));
        hear(&p, &json!(7));
        assert_eq!(*p.0.borrow(), ["/d/a/x.txt=cloud", "/d/a/z="]);
    }

    /// A date that changes would count as an edit.
    #[test]
    fn a_look_changes_no_date() {
        let at = std::env::temp_dir()
            .join(format!("gosync-look-{}", std::process::id()));
        std::fs::write(&at, "x").unwrap();
        let before = std::fs::metadata(&at).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        look(&at);
        let after = std::fs::metadata(&at).unwrap();
        std::fs::remove_file(&at).unwrap();
        let time = |m: &std::fs::Metadata| (m.mtime(), m.mtime_nsec());
        assert_eq!(time(&before), time(&after));
        assert_eq!(before.mode(), after.mode());
        #[cfg(not(target_os = "linux"))]
        {
            let used = |m: &std::fs::Metadata| (m.atime(), m.atime_nsec());
            assert_ne!(used(&before), used(&after), "nothing was reported");
        }
    }

    /// File managers only listen to this kind of news. Otherwise, the new
    /// emblem of a folder is not seen until somebody presses F5.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_look_is_reported_as_a_change() {
        use std::io::Read;
        use std::os::fd::FromRawFd;
        use std::os::unix::ffi::OsStrExt;
        let top = std::env::temp_dir()
            .join(format!("gosync-news-{}", std::process::id()));
        std::fs::create_dir_all(top.join("folder")).unwrap();
        std::fs::write(top.join("file"), "x").unwrap();
        let at = std::ffi::CString::new(top.as_os_str().as_bytes()).unwrap();
        // SAFETY: the text lives long enough, and the number is a new file.
        let mut news = unsafe {
            let n = libc::inotify_init1(libc::IN_NONBLOCK);
            assert!(
                libc::inotify_add_watch(n, at.as_ptr(), libc::IN_ATTRIB) > 0
            );
            std::fs::File::from_raw_fd(n)
        };
        for name in ["file", "folder"] {
            look(&top.join(name));
            let mut b = [0; 256];
            let n = news.read(&mut b).expect("nothing was reported");
            let text = String::from_utf8_lossy(&b[16..n]).into_owned();
            assert_eq!(text.trim_end_matches('\0'), name);
        }
        std::fs::remove_dir_all(top).unwrap();
    }
}
