// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A look into the folder that is about to be synced for the first time.
//! Files that are there already may go up to Drive, so the user has to agree.
//! Nothing is ever changed here.

use crate::cloud::Cloud;
use crate::words::{count, size};
use gosync_core::local::{ignored, OWN_DIR};
use serde::{Deserialize, Serialize};
use std::fs::DirEntry;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

/// Counting a very large folder ends after this time.
const LONG: Duration = Duration::from_secs(2);

/// What is in a folder.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Place {
    pub folder: PathBuf,
    /// There is something in it already.
    pub taken: bool,
    pub files: usize,
    pub folders: usize,
    pub bytes: u64,
    /// There is even more, but counting took too long.
    pub more: bool,
    /// A folder beside it that is free.
    pub other: PathBuf,
    /// Why nobody can look into it.
    pub trouble: String,
}

/// What is in a folder, without what GoSync never syncs. A folder that is not
/// there is empty.
fn inside(folder: &Path) -> std::io::Result<Vec<DirEntry>> {
    let all = match std::fs::read_dir(folder) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(vec![])
        }
        all => all?,
    };
    Ok(all
        .flatten()
        .filter(|e| {
            let name = e.file_name();
            name != OWN_DIR && !name.to_str().is_some_and(ignored)
        })
        .collect())
}

/// Goes through the folder and counts. Links are not followed.
pub fn look(folder: &Path) -> Place {
    let mut p = Place {
        folder: folder.into(),
        ..Default::default()
    };
    let mut open = match inside(folder) {
        Ok(all) => all,
        Err(e) => {
            p.trouble = format!("{}: {e}", folder.display());
            return p;
        }
    };
    if open.is_empty() {
        return p;
    }
    p.taken = true;
    p.other = beside(folder);
    let begin = Instant::now();
    while let Some(e) = open.pop() {
        if begin.elapsed() > LONG {
            p.more = true;
            break;
        }
        // Of the entry itself, not of what a link leads to.
        let Ok(m) = e.metadata() else { continue };
        if m.is_dir() {
            p.folders += 1;
            open.extend(inside(&e.path()).unwrap_or_default())
        } else {
            p.files += 1;
            p.bytes += m.len()
        }
    }
    p
}

/// "Google Drive 2", or the next number that is free.
fn beside(folder: &Path) -> PathBuf {
    let name = folder.file_name().unwrap_or_default().to_string_lossy();
    (2..1000)
        .map(|n| folder.with_file_name(format!("{name} {n}")))
        .find(|p| inside(p).is_ok_and(|all| all.is_empty()))
        .unwrap_or_default()
}

/// Where this really is, as far as it is there already.
fn real(path: &Path) -> PathBuf {
    for up in path.ancestors() {
        if let Ok(at) = up.canonicalize() {
            let rest = path.strip_prefix(up).unwrap_or(Path::new(""));
            // These are not there yet, so no link can lead anywhere else.
            return rest.components().fold(at, |mut at, c| {
                match c {
                    Component::ParentDir => {
                        at.pop();
                    }
                    c => at.push(c),
                }
                at
            });
        }
    }
    path.into()
}

/// Two drives never share a folder, and none is inside the other: each would
/// take the files of the other for new ones. `cloud` syncs `other`.
pub fn apart(folder: &Path, other: &Path, cloud: Cloud) -> Result<(), String> {
    // There are disks that take "Letters" and "letters" for the same.
    let plain = |p: PathBuf| PathBuf::from(p.to_string_lossy().to_lowercase());
    // With files on demand, the files are in a hidden folder beside it.
    let all = |p: &Path| {
        let p = real(p);
        #[cfg(unix)]
        return vec![plain(crate::demand::hidden(&p)), plain(p)];
        #[cfg(not(unix))]
        vec![plain(p)]
    };
    for a in all(folder) {
        for b in all(other) {
            if a.starts_with(&b) || b.starts_with(&a) {
                return Err(format!(
                    "{} is used for {}. Please choose a folder outside of it, \
                        and not one above it.",
                    other.display(),
                    cloud.name()
                ));
            }
        }
    }
    Ok(())
}

/// Whether the first sync may begin here. `keep`: the user knows that there is
/// something in it, and wants to keep that.
pub fn check(folder: &Path, keep: bool) -> Result<(), String> {
    match inside(folder) {
        Err(e) => Err(format!("{}: {e}", folder.display())),
        Ok(all) if keep || all.is_empty() => Ok(()),
        Ok(_) => Err(format!(
            "{} already has files in it. Please say whether to use it.",
            folder.display()
        )),
    }
}

impl Place {
    /// "214 files (3.0 GB)"
    pub fn holds(&self) -> String {
        match self.files {
            0 => self.number(),
            _ => format!("{} ({})", self.number(), size(self.bytes)),
        }
    }

    /// "214 files"
    pub fn number(&self) -> String {
        let n = match self.files {
            0 => count(self.folders, "folder", "folders"),
            n => count(n, "file", "files"),
        };
        format!("{}{n}", if self.more { "more than " } else { "" })
    }
}

/// What happens to files that are there already.
pub fn meaning(two_way: bool, email: &str, cloud: Cloud) -> String {
    let only_here = if two_way {
        format!("will be uploaded to {email}")
    } else {
        "stay here".into()
    };
    let same = cloud.say(
        "Files that are the same on Drive are kept as they are, and not \
            copied again.",
    );
    format!("{same} Files that are only here {only_here}.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn two_drives_stay_apart() {
        let dir = tempfile::tempdir().unwrap();
        let google = dir.path().join("Google Drive");
        fs::create_dir(&google).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&google, &link).unwrap();
        let ok = |p: &str| {
            let p = dir.path().join(p);
            let there = apart(&p, &google, Cloud::Google);
            // The same from the other side
            let back = apart(&google, &p, Cloud::OneDrive);
            assert_eq!(there.is_ok(), back.is_ok(), "{p:?}");
            there.is_ok()
        };
        assert!(ok("OneDrive") && ok("Google Drive 2") && ok("a/b/c"));
        for p in [
            "Google Drive",
            "Google Drive/",
            "google drive",
            "Google Drive/not/there/yet",
            "OneDrive/../Google Drive",
            "link",
            "link/deep",
            "",
            ".Google Drive.gosync",
            ".Google Drive.gosync/x",
        ] {
            assert!(!ok(p), "{p}")
        }
        assert!(apart(Path::new("/"), &google, Cloud::Google).is_err());
    }

    #[test]
    fn counts_and_finds_a_free_one() {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path().join("Google Drive");
        assert!(!look(&at).taken && check(&at, false).is_ok());
        // GoSync's own things are not the user's
        fs::create_dir_all(at.join(".gosync/trash")).unwrap();
        fs::write(at.join(".gosync/trash/old.txt"), "old").unwrap();
        assert!(!look(&at).taken && check(&at, false).is_ok());

        fs::create_dir(at.join("empty")).unwrap();
        let p = look(&at);
        assert!(p.taken && p.holds() == "1 folder", "{p:?}");
        fs::write(at.join("empty/a.txt"), vec![0; 5000]).unwrap();
        // a link to a folder is one thing, whatever is behind it
        std::os::unix::fs::symlink("/", at.join("link")).unwrap();
        let p = look(&at);
        assert_eq!((p.files, p.folders, p.more), (2, 1, false));
        assert!(check(&at, false).is_err() && check(&at, true).is_ok());

        // the next one has files too
        assert_eq!(p.other, dir.path().join("Google Drive 2"));
        fs::create_dir(&p.other).unwrap();
        assert_eq!(look(&at).other, p.other, "empty is good enough");
        fs::write(p.other.join("x"), "x").unwrap();
        assert_eq!(look(&at).other, dir.path().join("Google Drive 3"));

        // a file is no folder, and nobody can agree to that
        let file = at.join("empty/a.txt");
        assert!(!look(&file).trouble.is_empty());
        assert!(check(&file, true).is_err());
    }
}
