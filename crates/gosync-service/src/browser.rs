// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The browsers on this computer. The default one is not always the one where
//! the user is signed in to Google.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// A browser that can open a link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Browser {
    /// As the desktop's menu shows it.
    pub name: String,
    /// The program and what it wants to be told, with `%u` for the link.
    command: Vec<String>,
}

impl Browser {
    /// Opens a link. False if the browser could not be started.
    pub fn open(&self, url: &str) -> bool {
        let words = self.words(url);
        let mut c = Command::new(&words[0]);
        c.args(&words[1..])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // Ctrl+C in GoSync's terminal must not end the browser.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut c, 0);
        let Ok(mut child) = c.spawn() else {
            return false;
        };
        std::thread::spawn(move || child.wait());
        true
    }

    /// For tests: nothing is ever started.
    #[cfg(any(test, feature = "pretend"))]
    pub fn named(name: &str) -> Browser {
        Browser {
            name: name.into(),
            command: vec!["false".into()],
        }
    }

    /// The command with the link in its place.
    fn words(&self, url: &str) -> Vec<String> {
        let mut found = false;
        let mut words = vec![];
        for w in &self.command {
            match w.as_str() {
                "%u" | "%U" => {
                    found = true;
                    words.push(url.into())
                }
                // an icon, a file and the like: nothing to say about those
                w if w.len() == 2 && w.starts_with('%') => {}
                w => words.push(w.replace("%%", "%")),
            }
        }
        if !found {
            words.push(url.into())
        }
        words
    }
}

/// Splits a command into words. Quotes keep spaces together.
fn split(command: &str) -> Vec<String> {
    let (mut words, mut word) = (vec![], String::new());
    let (mut quoted, mut any) = (false, false);
    let mut chars = command.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true
            }
            '\\' if quoted => word.extend(chars.next()),
            ' ' if !quoted => {
                if any {
                    words.push(std::mem::take(&mut word))
                }
                any = false
            }
            c => {
                word.push(c);
                any = true
            }
        }
    }
    if any {
        words.push(word)
    }
    words
}

/// Reads a menu entry. None if it is no browser, or hidden from the menu.
fn parse(entry: &str) -> Option<Browser> {
    let (mut name, mut command, mut web) = (None, None, false);
    let lines = entry
        .lines()
        .skip_while(|l| l.trim() != "[Desktop Entry]")
        .skip(1)
        .take_while(|l| !l.starts_with('['));
    for l in lines {
        let Some((key, value)) = l.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "Name" => name = Some(value.to_string()),
            "Exec" => command = Some(split(value)),
            "MimeType" => {
                web = value.split(';').any(|m| m == "x-scheme-handler/https")
            }
            "Hidden" | "NoDisplay" if value == "true" => return None,
            _ => {}
        }
    }
    let command = command.filter(|c| web && !c.is_empty())?;
    Some(Browser {
        name: name?,
        command,
    })
}

/// True if the program is there and could be started.
fn exists(program: &str, path: &[PathBuf]) -> bool {
    if program.contains('/') {
        return Path::new(program).is_file();
    }
    path.iter().any(|d| d.join(program).is_file())
}

/// The browsers in these folders of menu entries. An entry in an earlier folder
/// replaces one of the same file name in a later folder.
fn find(folders: &[PathBuf], path: &[PathBuf]) -> Vec<Browser> {
    let mut seen = std::collections::HashSet::new();
    let mut all: Vec<Browser> = vec![];
    for entry in folders
        .iter()
        .filter_map(|d| std::fs::read_dir(d).ok())
        .flatten()
        .flatten()
    {
        let file = entry.file_name();
        if !file.to_string_lossy().ends_with(".desktop") || !seen.insert(file) {
            continue;
        }
        let Some(b) = std::fs::read_to_string(entry.path())
            .ok()
            .and_then(|t| parse(&t))
        else {
            continue;
        };
        if exists(&b.command[0], path) && all.iter().all(|o| o.name != b.name) {
            all.push(b)
        }
    }
    all.sort_by_key(|b| b.name.to_lowercase());
    all
}

/// All browsers in the desktop's menu. Empty on Windows and macOS, where only
/// the default browser is used.
pub fn installed() -> Vec<Browser> {
    if cfg!(any(windows, target_os = "macos")) {
        return vec![];
    }
    let list = |name: &str, default: &str| -> Vec<PathBuf> {
        let text = std::env::var_os(name)
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| default.into());
        std::env::split_paths(&text).collect()
    };
    let folders: Vec<PathBuf> = dirs::data_dir()
        .into_iter()
        .chain(list("XDG_DATA_DIRS", "/usr/local/share:/usr/share"))
        .map(|d| d.join("applications"))
        .collect();
    find(&folders, &list("PATH", "/usr/local/bin:/usr/bin:/bin"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FOX: &str = "# made up\n[Desktop Entry]\nName=Fox\nName[de]=Fuchs\n\
        Exec=fox --name \"my fox\" %u\n\
        MimeType=text/html;x-scheme-handler/http;x-scheme-handler/https;\n\
        [Desktop Action private]\nName=Private\nExec=fox -private\n";

    #[test]
    fn reads_menu_entries() {
        let b = parse(FOX).unwrap();
        assert_eq!(b.name, "Fox");
        assert_eq!(
            b.words("https://a/?b=c%20d"),
            ["fox", "--name", "my fox", "https://a/?b=c%20d"]
        );
        let plain = FOX.replace(" %u", " %i");
        assert_eq!(
            parse(&plain).unwrap().words("https://a").last().unwrap(),
            "https://a"
        );
        assert!(parse(&FOX.replace("handler/https", "handler/ftp")).is_none());
        let hidden = FOX.replace("Name=Fox", "NoDisplay=true\nName=Fox");
        assert!(parse(&hidden).is_none());
        assert!(parse("nonsense").is_none());
    }

    #[test]
    fn finds_what_is_installed() {
        let dir = tempfile::tempdir().unwrap();
        let (mine, all, bin) = (
            dir.path().join("mine"),
            dir.path().join("all"),
            dir.path().join("bin"),
        );
        for d in [&mine, &all, &bin] {
            std::fs::create_dir(d).unwrap()
        }
        std::fs::write(bin.join("fox"), "").unwrap();
        std::fs::write(all.join("fox.desktop"), FOX).unwrap();
        std::fs::write(
            mine.join("fox.desktop"),
            FOX.replace("Name=Fox", "Name=My Fox"),
        )
        .unwrap();
        std::fs::write(
            all.join("gone.desktop"),
            FOX.replace("Exec=fox", "Exec=gone"),
        )
        .unwrap();
        let names: Vec<_> = find(&[mine, all], &[bin])
            .into_iter()
            .map(|b| b.name)
            .collect();
        assert_eq!(names, ["My Fox"]);
    }
}
