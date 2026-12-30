// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What GoSync remembers between runs, and where.

use crate::browser::Browser;
use gosync_google::{About, Account, ClientKey, Endpoints};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Places and services outside the app. The tests bring their own.
#[derive(Clone)]
pub struct Env {
    pub google: Endpoints,
    /// Opens a link in the default browser.
    pub open: Arc<dyn Fn(&str) + Send + Sync>,
    /// Opens a link in one of `browsers`. False if that did not work.
    pub open_in: Arc<dyn Fn(&Browser, &str) -> bool + Send + Sync>,
    /// The browsers the user can choose from.
    pub browsers: Vec<Browser>,
    /// For the settings and the sign-in.
    pub config: PathBuf,
    /// For the sync record.
    pub data: PathBuf,
    /// The synced folder, unless the user chooses another.
    pub folder: PathBuf,
    /// Where a key file is likely to be.
    pub downloads: Option<PathBuf>,
}

impl Env {
    /// The usual places on this system.
    pub fn real() -> Env {
        let home = dirs::home_dir().unwrap_or_default();
        Env {
            google: Endpoints::default(),
            open: Arc::new(|url| {
                let _ = open::that_detached(url);
            }),
            open_in: Arc::new(|browser, url| browser.open(url)),
            browsers: crate::browser::installed(),
            config: dirs::config_dir()
                .unwrap_or_else(|| home.join(".config"))
                .join("gosync"),
            data: dirs::data_local_dir()
                .unwrap_or_else(|| home.join(".local/share"))
                .join("gosync"),
            folder: home.join("Google Drive"),
            downloads: dirs::download_dir()
                .or_else(|| Some(home.join("Downloads"))),
        }
    }

    /// Opens a link in the browser of that name, or else in the default one.
    pub fn browse(&self, name: &str, url: &str) {
        let chosen = self.browsers.iter().find(|b| b.name == name);
        if !chosen.is_some_and(|b| (self.open_in)(b, url)) {
            (self.open)(url)
        }
    }

    /// The sync record of one account.
    pub fn record(&self, email: &str) -> PathBuf {
        let safe: String = email
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || "@.-_".contains(c) {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        self.data.join(format!("{safe}.db"))
    }

    /// Makes a new file beside the sync record. Only the user can read it.
    pub fn private_file(&self, name: &str) -> io::Result<File> {
        private_dir(&self.data)?;
        File::create(self.data.join(name))
    }

    /// Held while GoSync runs, so that two copies never sync the same folder.
    pub fn lock(&self) -> io::Result<Option<File>> {
        self.hold("lock")
    }

    /// Held while there is a window: one is enough.
    pub fn window_lock(&self) -> io::Result<Option<File>> {
        self.hold("window.lock")
    }

    fn hold(&self, name: &str) -> io::Result<Option<File>> {
        private_dir(&self.data)?;
        let f = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.data.join(name))?;
        match f.try_lock() {
            Ok(()) => Ok(Some(f)),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(e)) => Err(e),
        }
    }
}

/// What the user has chosen. Missing values get their default, so files from
/// older versions keep working.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// The synced folder.
    pub folder: PathBuf,
    /// Off: only download, never change Drive.
    pub two_way: bool,
    /// Minutes between two passes.
    pub every_min: u64,
    pub notify: bool,
    /// Downloads at the same time, from 1 to 10.
    pub lanes: usize,
    /// Limits for all transfers together, in bytes a second; 0 is no limit.
    pub limit_down: u64,
    pub limit_up: u64,
    /// Folders that are unticked, and ticked ones inside those.
    pub excluded: HashSet<String>,
    pub included: HashSet<String>,
    pub rules: gosync_core::Rules,
    /// Files are downloaded when they are opened. None: an older version has
    /// saved the settings and did not know this. Then the folder decides.
    pub on_demand: Option<bool>,
    /// Free up space by itself after so many months. 0: never.
    pub free_after: u32,
    /// Files and folders that are always here nevertheless, by ID.
    pub always_here: HashSet<String>,
    /// The user has chosen folders and pressed Start.
    pub ready: bool,
    /// "system", "light" or "dark".
    pub theme: String,
    /// The name of the browser for signing in. Empty: the default one.
    pub browser: String,
}

impl Settings {
    /// What stays after signing out: how this computer is set up.
    pub fn without_account(self) -> Settings {
        Settings {
            theme: self.theme,
            browser: self.browser,
            ..Default::default()
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            folder: PathBuf::new(),
            two_way: false,
            every_min: 5,
            notify: true,
            lanes: 4,
            limit_down: 0,
            limit_up: 0,
            excluded: HashSet::new(),
            included: HashSet::new(),
            rules: Default::default(),
            on_demand: None,
            free_after: 0,
            always_here: HashSet::new(),
            ready: false,
            theme: "system".into(),
            browser: String::new(),
        }
    }
}

/// After how many months without use a file may be freed. 0: never.
pub const MONTHS: [u32; 5] = [0, 1, 3, 6, 12];

/// More downloads than this at the same time only annoy Google.
pub const MOST_LANES: usize = 10;

/// Who is signed in. Kept apart from the settings because it gives access to
/// the Drive.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SignedIn {
    pub account: Account,
    pub email: String,
    pub name: String,
}

impl SignedIn {
    /// From a fresh sign-in.
    pub fn new(account: Account, a: &About) -> SignedIn {
        SignedIn {
            account,
            email: a.email.clone(),
            name: a.name.clone(),
        }
    }
}

/// Makes a folder that only this user can open.
fn private_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    fs::set_permissions(
        dir,
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )?;
    Ok(())
}

/// Written beside the old file and swapped in, readable only by this user.
fn write(path: &Path, value: &impl Serialize) -> io::Result<()> {
    private_dir(path.parent().unwrap_or(Path::new(".")))?;
    let tmp = path.with_extension("new");
    let _ = fs::remove_file(&tmp);
    let mut o = OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let mut f = o.open(&tmp)?;
    f.write_all(&serde_json::to_vec_pretty(value)?)?;
    f.sync_all()?;
    fs::rename(tmp, path)
}

/// None if the file is missing or damaged.
fn read<T: DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

impl Env {
    /// The saved settings, or the defaults.
    pub fn load_settings(&self) -> Settings {
        let mut s: Settings =
            read(&self.config.join("settings.json")).unwrap_or_default();
        if s.folder.as_os_str().is_empty() {
            s.folder = self.folder.clone()
        }
        s.every_min = s.every_min.clamp(1, 60);
        if !MONTHS.contains(&s.free_after) {
            s.free_after = 0
        }
        s.lanes = s.lanes.clamp(1, MOST_LANES);
        s
    }

    /// Keeps the settings for the next run.
    pub fn save_settings(&self, s: &Settings) -> io::Result<()> {
        write(&self.config.join("settings.json"), s)
    }

    /// Whether it syncs or waits. None: nobody has changed it.
    #[cfg(unix)]
    pub fn load_switch(&self) -> Option<crate::switch::Switch> {
        read(&self.config.join("service.json"))
    }

    #[cfg(unix)]
    pub fn save_switch(&self, s: &crate::switch::Switch) -> io::Result<()> {
        write(&self.config.join("service.json"), s)
    }

    /// Who is signed in, if anybody.
    pub fn load_account(&self) -> Option<SignedIn> {
        read(&self.config.join("account.json"))
    }

    /// Keeps the sign-in for the next run.
    pub fn save_account(&self, a: &SignedIn) -> io::Result<()> {
        write(&self.config.join("account.json"), a)
    }

    /// The user's own app key, if they brought one.
    pub fn load_key(&self) -> Option<ClientKey> {
        read(&self.config.join("key.json"))
    }

    /// Keeps the user's own app key.
    pub fn save_key(&self, k: &ClientKey) -> io::Result<()> {
        write(&self.config.join("key.json"), k)
    }

    /// Forgets the account and its record. The synced files stay.
    pub fn forget(&self, email: &str) {
        let _ = fs::remove_file(self.config.join("account.json"));
        let db = self.record(email);
        for end in ["", "-wal", "-shm"] {
            let _ = fs::remove_file(format!("{}{end}", db.display()));
        }
    }
}
