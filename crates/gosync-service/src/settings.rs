// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What GoSync remembers between runs, and where.

use crate::browser::Browser;
use crate::cloud::Cloud;
use gosync_google::{About, ClientKey, Endpoints};
use gosync_onedrive::AppId;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

/// Places and services outside the app. The tests bring their own.
#[derive(Clone)]
pub struct Env {
    /// The drive that the rest is for. Each has places of its own, so nothing
    /// of one is ever used for the other. See `of`.
    pub cloud: Cloud,
    pub google: Endpoints,
    pub microsoft: gosync_onedrive::Endpoints,
    /// For signing in with Microsoft. None: this copy cannot do it.
    pub app: Option<AppId>,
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
            cloud: Cloud::Google,
            google: Endpoints::default(),
            microsoft: Default::default(),
            app: AppId::builtin(),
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

    /// The same for one of the two drives. Google Drive was there first, so its
    /// files are where they always were. Those of OneDrive are in a folder
    /// beside them.
    pub fn of(&self, cloud: Cloud) -> Env {
        let mut e = self.clone();
        if cloud == self.cloud {
            return e;
        }
        e.cloud = cloud;
        e.folder = self.folder.with_file_name(cloud.name());
        for dir in [&mut e.config, &mut e.data] {
            match cloud {
                Cloud::OneDrive => dir.push(SECOND),
                Cloud::Google => {
                    dir.pop();
                }
            }
        }
        e
    }

    /// Opens a link in the browser of that name, or else in the default one.
    pub fn browse(&self, name: &str, url: &str) {
        let chosen = self.browsers.iter().find(|b| b.name == name);
        if !chosen.is_some_and(|b| (self.open_in)(b, url)) {
            (self.open)(url)
        }
    }

    /// The sync record of whoever is signed in. The same address can have an
    /// account at Google and one at Microsoft.
    pub fn record_of(&self, who: &SignedIn) -> PathBuf {
        match who.cloud() {
            Cloud::Google => self.record(&who.email),
            Cloud::OneDrive => self.record(&format!("onedrive-{}", who.email)),
        }
    }

    /// The sync record of a Google account.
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

    /// Makes the folder for the sync record. Only the user can open it.
    pub fn make_data(&self) -> io::Result<()> {
        private_dir(&self.data)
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

/// The folder in the other folders for what belongs to OneDrive.
const SECOND: &str = "onedrive";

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

/// What the files can be reached with. Older versions only knew Google, and
/// their files look the same.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Access {
    Google(gosync_google::Account),
    OneDrive(gosync_onedrive::Account),
}

impl From<gosync_google::Account> for Access {
    fn from(a: gosync_google::Account) -> Access {
        Access::Google(a)
    }
}

impl From<gosync_onedrive::Account> for Access {
    fn from(a: gosync_onedrive::Account) -> Access {
        Access::OneDrive(a)
    }
}

/// Who is signed in. Kept apart from the settings because it gives access to
/// the Drive.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SignedIn {
    pub account: Access,
    pub email: String,
    pub name: String,
}

impl SignedIn {
    /// From a fresh sign-in.
    pub fn new(account: impl Into<Access>, a: &About) -> SignedIn {
        SignedIn {
            account: account.into(),
            email: a.email.clone(),
            name: a.name.clone(),
        }
    }

    pub fn cloud(&self) -> Cloud {
        match self.account {
            Access::Google(_) => Cloud::Google,
            Access::OneDrive(_) => Cloud::OneDrive,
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

/// Held while the file with the sign-in changes.
fn one_account() -> MutexGuard<'static, ()> {
    static ONE: Mutex<()> = Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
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
            .filter(|a: &SignedIn| a.cloud() == self.cloud)
    }

    /// Keeps the sign-in for the next run.
    pub fn save_account(&self, a: &SignedIn) -> io::Result<()> {
        let _one = one_account();
        write(&self.config.join("account.json"), a)
    }

    /// Microsoft gave a new token for this account. Somebody may have signed
    /// out in the meantime, or signed in as somebody else: then it is not
    /// needed any more.
    pub fn renew_account(
        &self,
        email: &str,
        new: &gosync_onedrive::Account,
    ) -> io::Result<()> {
        let _one = one_account();
        let Some(mut a) = self.load_account() else {
            return Ok(());
        };
        if a.email != email || self.cloud != Cloud::OneDrive {
            return Ok(());
        }
        a.account = new.clone().into();
        write(&self.config.join("account.json"), &a)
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
    pub fn forget(&self, who: &SignedIn) {
        let _one = one_account();
        let _ = fs::remove_file(self.config.join("account.json"));
        let db = self.record_of(who);
        for end in ["", "-wal", "-shm"] {
            let _ = fs::remove_file(format!("{}{end}", db.display()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(dir: &Path) -> Env {
        Env {
            config: dir.join("config"),
            data: dir.join("data"),
            folder: dir.join("Google Drive"),
            ..Env::real()
        }
    }

    fn microsoft(token: &str) -> gosync_onedrive::Account {
        gosync_onedrive::Account {
            app: AppId("x".into()),
            refresh_token: token.into(),
        }
    }

    /// As alpha.4 wrote it.
    #[test]
    fn a_sign_in_from_an_older_version() {
        let dir = tempfile::tempdir().unwrap();
        let e = env(dir.path());
        fs::create_dir_all(&e.config).unwrap();
        fs::write(
            e.config.join("account.json"),
            r#"{"account": {"key": {"id": "x", "secret": "y"},
                "refresh_token": "z"}, "email": "a@b", "name": "John Doe"}"#,
        )
        .unwrap();
        let who = e.load_account().unwrap();
        assert_eq!(who.cloud(), Cloud::Google);
        assert_eq!(e.record_of(&who), e.data.join("a@b.db"));
    }

    /// One address, two accounts: nothing of one is used for the other.
    #[test]
    fn google_and_microsoft_have_their_own_records() {
        let dir = tempfile::tempdir().unwrap();
        let e = env(dir.path());
        let who = SignedIn {
            account: microsoft("1").into(),
            email: "a@b".into(),
            name: String::new(),
        };
        assert_ne!(e.record_of(&who), e.record("a@b"));
        let o = e.of(Cloud::OneDrive);
        for (a, b) in [
            (&e.folder, &o.folder),
            (&e.config, &o.config),
            (&e.data, &o.data),
        ] {
            assert_ne!(a, b)
        }
        // There and back
        let g = o.of(Cloud::Google);
        assert_eq!((&g.config, &g.data), (&e.config, &e.data));
        assert_eq!(g.folder, e.folder);
        assert_eq!(o.of(Cloud::OneDrive).data, o.data);
        // A sign-in is only good in its own place.
        o.save_account(&who).unwrap();
        assert!(o.load_account().is_some() && e.load_account().is_none());
        e.save_account(&who).unwrap();
        assert!(e.load_account().is_none());
        // Signing out of one leaves the other alone.
        o.save_settings(&Settings::default()).unwrap();
        e.forget(&who);
        assert!(o.load_account().is_some());
    }

    #[test]
    fn a_late_token_brings_no_sign_in_back() {
        let dir = tempfile::tempdir().unwrap();
        let e = env(dir.path()).of(Cloud::OneDrive);
        let who = SignedIn {
            account: microsoft("1").into(),
            email: "a@b".into(),
            name: String::new(),
        };
        let token = || match e.load_account()?.account {
            Access::OneDrive(a) => Some(a.refresh_token),
            _ => None,
        };
        e.save_account(&who).unwrap();
        e.renew_account("a@b", &microsoft("2")).unwrap();
        assert_eq!(token().as_deref(), Some("2"));
        e.renew_account("c@d", &microsoft("3")).unwrap();
        assert_eq!(token().as_deref(), Some("2"));
        e.forget(&who);
        e.renew_account("a@b", &microsoft("4")).unwrap();
        assert!(token().is_none());
    }
}
