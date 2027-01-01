// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The way to gosyncd. See `link.rs` in gosync-service for the protocol.

use serde_json::{json, Value};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The file manager stands still for so long, if gosyncd does not answer.
const PATIENCE: Duration = Duration::from_millis(150);

/// After that it is not asked again for a while: a file manager asks several
/// times for one menu.
const PAUSE: Duration = Duration::from_secs(10);

/// When gosyncd did not answer in time.
static SILENT: Mutex<Option<Instant>> = Mutex::new(None);

/// More than this is no answer of gosyncd.
const LONGEST: u64 = 64 * 1024;

/// An entry in the menu.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub how: String,
    pub text: String,
    /// Shown grey: it cannot be chosen.
    pub off: bool,
}

/// The sockets of this user's gosyncd: one for Google Drive, one for OneDrive.
/// See `Env::of` in gosync-service.
pub fn sockets() -> Vec<PathBuf> {
    let absolute = |name| {
        let at = PathBuf::from(std::env::var_os(name)?);
        at.is_absolute().then_some(at)
    };
    let data = absolute("XDG_DATA_HOME")
        .or_else(|| Some(absolute("HOME")?.join(".local/share")));
    data.into_iter()
        .flat_map(|d| {
            ["gosync/control", "gosync/onedrive/control"].map(|s| d.join(s))
        })
        .collect()
}

/// The drive that has something to offer for these files, and what. They are
/// never in the folders of both.
pub fn offer(
    at: &[PathBuf],
    paths: &[String],
) -> Option<(PathBuf, Vec<Entry>)> {
    at.iter().find_map(|at| {
        let all = entries(at, paths);
        (!all.is_empty()).then(|| (at.clone(), all))
    })
}

/// Asks one thing.
fn call(at: &Path, words: &[&str], paths: &[String]) -> io::Result<Value> {
    let mut to = UnixStream::connect(at)?;
    to.set_read_timeout(Some(PATIENCE))?;
    to.set_write_timeout(Some(PATIENCE))?;
    let mut from = BufReader::new(to.try_clone()?.take(LONGEST));
    let mut next = || -> io::Result<Value> {
        let mut line = String::new();
        from.read_line(&mut line)?;
        Ok(serde_json::from_str(&line)?)
    };
    if next()?["protocol"] != 1 {
        return Err(io::ErrorKind::Unsupported.into());
    }
    let question = json!({"do": words, "with": {"paths": paths}});
    to.write_all(format!("{question}\n").as_bytes())?;
    let mut answer = next()?;
    match answer.get_mut("done") {
        Some(d) => Ok(d.take()),
        None => Err(io::Error::other("refused")),
    }
}

/// What to offer for these files. Nothing if gosyncd is not there, or if they
/// are not in its folder.
pub fn entries(at: &Path, paths: &[String]) -> Vec<Entry> {
    let mut silent = SILENT.lock().unwrap_or_else(|e| e.into_inner());
    if silent.is_some_and(|s| s.elapsed() < PAUSE) {
        return vec![];
    }
    let begin = Instant::now();
    let found = call(at, &["menu"], paths).unwrap_or_default();
    *silent = (begin.elapsed() >= PATIENCE).then(Instant::now);
    drop(silent);
    let one = |e: &Value| {
        let text = e["text"].as_str()?;
        Some(Entry {
            how: e["how"].as_str()?.into(),
            text: match e["on"].as_bool() {
                Some(true) => format!("✓ {text}"),
                _ => text.into(),
            },
            off: e["off"] == true,
        })
    };
    let all = found.as_array().into_iter().flatten();
    all.filter_map(one).take(5).collect()
}

/// Tells what was chosen. gosyncd does it in the background.
pub fn chosen(at: &Path, how: &str, paths: &[String]) -> bool {
    call(at, &["menu", how], paths).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    /// A gosyncd that says these lines, and what it was asked.
    fn with(lines: &'static [&str], ask: impl FnOnce(&Path)) -> String {
        // One after the other: the pause is for all.
        static ONE: Mutex<()> = Mutex::new(());
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        *SILENT.lock().unwrap() = None;
        let dir = std::env::temp_dir().join(format!(
            "gosync-menu-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir(&dir).unwrap();
        let at = dir.join("control");
        let l = UnixListener::bind(&at).unwrap();
        let t = std::thread::spawn(move || {
            let mut s = l.accept().unwrap().0;
            let mut heard = String::new();
            for (i, line) in lines.iter().enumerate() {
                if i == 1 {
                    let mut from = BufReader::new(s.try_clone().unwrap());
                    from.read_line(&mut heard).unwrap();
                }
                writeln!(s, "{line}").unwrap();
            }
            // Until the other side has given up.
            let _ = s.read(&mut [0; 9]);
            heard
        });
        ask(&at);
        let heard = t.join().unwrap();
        std::fs::remove_file(&at).unwrap();
        std::fs::remove_dir(&dir).unwrap();
        heard
    }

    const HELLO: &str = r#"{"gosync": "1.0.0", "protocol": 1}"#;

    #[test]
    fn asks_and_understands() {
        let paths = ["/home/john/Google Drive/a \"b\"".to_string()];
        let answer = r#"{"done": [{"how": "unkeep", "text": "Always", "on":
            true}, {"how": "free", "text": "Free", "on": false,
            "off": true}, 7]}"#;
        let answer: &'static str = answer.replace('\n', "").leak();
        let lines: &'static [&str] = vec![HELLO, answer].leak();
        let heard = with(lines, |at| {
            let e = entries(at, &paths);
            let texts: Vec<_> = e.iter().map(|e| &*e.text).collect();
            assert_eq!(texts, ["✓ Always", "Free"]);
            assert_eq!(e[1].how, "free");
            assert!(e[1].off && !e[0].off);
        });
        let heard: Value = serde_json::from_str(&heard).unwrap();
        assert_eq!(heard["do"], json!(["menu"]));
        assert_eq!(heard["with"]["paths"], json!(paths));
        with(&[HELLO, r#"{"done": null}"#], |at| {
            assert!(chosen(at, "keep", &paths))
        });
        with(&[HELLO, r#"{"error": "busy"}"#], |at| {
            assert!(!chosen(at, "keep", &paths))
        });
    }

    /// Files of the second drive, while the first does not know them.
    #[test]
    fn the_right_drive_is_asked() {
        let paths = ["/home/john/OneDrive/a".to_string()];
        let nowhere = PathBuf::from("/nowhere/control");
        let answer = r#"{"done": [{"how": "free", "text": "Free"}]}"#;
        let lines: &'static [&str] = vec![HELLO, answer].leak();
        with(lines, |at| {
            let all = [nowhere.clone(), at.to_path_buf()];
            let (from, e) = offer(&all, &paths).unwrap();
            assert_eq!((from.as_path(), e.len()), (at, 1));
        });
        with(&[HELLO, r#"{"done": []}"#], |at| {
            assert!(offer(&[at.to_path_buf(), nowhere], &paths).is_none())
        });
    }

    #[test]
    fn never_waits_long() {
        assert!(entries(Path::new("/nowhere/control"), &[]).is_empty());
        let begin = Instant::now();
        with(&[], |at| assert!(entries(at, &[]).is_empty()));
        with(&["{\"protocol\": 2}"], |at| {
            assert!(entries(at, &[]).is_empty())
        });
        with(&["no answer"], |at| assert!(entries(at, &[]).is_empty()));
        assert!(begin.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn asks_a_silent_one_only_once() {
        // In a process of its own, because the pause is for all.
        if std::env::var_os("GOSYNC_ALONE").is_none() {
            let me = std::env::current_exe().unwrap();
            let done = std::process::Command::new(me)
                .env("GOSYNC_ALONE", "1")
                .args(["--exact", "ask::tests::asks_a_silent_one_only_once"])
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&done.stdout);
            return assert!(done.status.success(), "{said}");
        }
        let dir = std::env::temp_dir()
            .join(format!("gosync-silent-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let at = dir.join("control");
        let _nobody_answers = UnixListener::bind(&at).unwrap();
        let took = || {
            let begin = Instant::now();
            assert!(entries(&at, &[]).is_empty());
            begin.elapsed()
        };
        let (first, second) = (took(), took());
        std::fs::remove_file(&at).unwrap();
        std::fs::remove_dir(&dir).unwrap();
        assert!(first >= PATIENCE, "{first:?}");
        assert!(second < PATIENCE / 3, "{second:?}");
    }
}
