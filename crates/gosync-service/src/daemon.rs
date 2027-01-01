// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! gosyncd: does all the work, and asks nobody. What it needs to know comes
//! through the socket. Until somebody has signed in and chosen what to sync, it
//! waits.

use crate::account::{look, look_onedrive, Answer};
use crate::cloud::Cloud;
use crate::control::Control;
use crate::link::read;
use crate::mirror::{Bell, Beside};
use crate::place;
use crate::settings::{Access, Env, Settings, SignedIn};
use crate::switch::Switch;
use crate::worker::{describe, Handle, Phase, Worker};
use gosync_google::{sign_in_with, ClientKey};
use serde_json::{json, Value};
use std::io::{self, BufReader};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, TryLockError, Weak};
use std::time::{Duration, Instant};

/// Sends a line to the front end.
type Tell<'a> = &'a dyn Fn(Value) -> io::Result<()>;

/// Who is signed in, and the worker that syncs for them. There is one of these
/// for Google Drive and one for OneDrive.
pub struct Daemon {
    env: Env,
    /// The one for the other drive. Never called while anything here is
    /// locked: it may be calling this one.
    other: OnceLock<Weak<Daemon>>,
    state: Mutex<State>,
    /// Somebody is signing in. The next one has to wait.
    signing: Mutex<()>,
    /// Whoever needs more than one lock takes them in this order: `state`,
    /// `switch`, and then the view of the worker.
    switch: Mutex<Switch>,
    /// The demo leaves nothing behind.
    demo: bool,
    /// Rings at every change.
    pub bell: Arc<Bell>,
}

#[derive(Default)]
struct State {
    /// None: nobody is signed in.
    worker: Option<Worker>,
    /// Goes up with every new worker.
    turn: usize,
    /// As on the disk.
    saved: Settings,
    /// The name of the user's own key.
    key: Option<String>,
}

impl Daemon {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Starts over with the sign-in and the settings on the disk.
    fn renew(&self, set: &dyn Fn(Option<Handle>)) {
        let mut st = self.state();
        set(None);
        st.worker = None; // ends before the new one opens the same record
        st.turn += 1;
        st.saved = self.env.load_settings();
        st.key = self.env.load_key().map(|k| k.id);
        if let Some(who) = self.env.load_account() {
            let s = st.saved.clone();
            // Without choices nothing is synced anyway, and the list of folders
            // is needed for them.
            let stopped = s.ready && self.switch().stopped;
            let bell = self.bell.clone();
            let ring = Arc::new(move || bell.ring());
            let w = Worker::real(&self.env, &who, &s, stopped, ring);
            set(Some(w.handle()));
            st.worker = Some(w);
        }
        drop(st);
        self.bell.ring()
    }

    /// What a window shows beside the view of the worker, and that.
    pub fn picture(&self) -> (Beside, Option<Handle>) {
        let st = self.state();
        let b = Beside {
            turn: st.turn,
            can_sign_in: st.key.is_some() || ClientKey::builtin().is_some(),
            can_onedrive: self.env.app.is_some(),
            key: st.key.clone(),
            theme: st.saved.theme.clone(),
            browser: st.saved.browser.clone(),
            shows: 0,
        };
        (b, st.worker.as_ref().map(|w| w.handle()))
    }

    /// The one for the other drive.
    fn other(&self) -> Option<Arc<Daemon>> {
        self.other.get()?.upgrade()
    }

    /// The drive that this is for.
    pub fn cloud(&self) -> Cloud {
        self.env.cloud
    }

    /// Whether this folder has nothing to do with the one of the other drive.
    pub fn apart(&self, folder: &Path) -> Result<(), String> {
        let Some(other) = self.other() else {
            return Ok(());
        };
        let theirs: Option<PathBuf> = {
            let st = other.state();
            st.worker.as_ref().and_then(|w| {
                let v = w.view();
                v.ready.then(|| v.folder.clone())
            })
        };
        match theirs {
            Some(f) => place::apart(folder, &f, other.cloud()),
            None => Ok(()),
        }
    }

    /// Keeps how the window looks. There is one window for both drives.
    pub fn looks(&self, theme: String, browser: String) -> Result<(), String> {
        if let Some(o) = self.other() {
            o.keep_looks(theme.clone(), browser.clone())?;
            o.bell.ring()
        }
        self.keep_looks(theme, browser)
    }

    fn keep_looks(&self, theme: String, browser: String) -> Result<(), String> {
        let mut st = self.state();
        (st.saved.theme, st.saved.browser) = (theme, browser);
        self.env
            .save_settings(&st.saved)
            .map_err(|e| format!("the settings could not be saved: {e}"))
    }

    /// Whether it syncs or waits.
    pub fn switch(&self) -> Switch {
        self.switch
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Whether it starts with the computer. For both drives.
    pub fn autostart(&self, on: bool) -> Result<(), String> {
        if let Some(o) = self.other() {
            o.turn(|s| s.autostart = on)?
        }
        self.turn(|s| s.autostart = on)
    }

    /// Turns the switch, for good. The worker follows it.
    pub fn turn(&self, change: impl FnOnce(&mut Switch)) -> Result<(), String> {
        let st = self.state();
        let mut s = self.switch.lock().unwrap_or_else(|e| e.into_inner());
        let mut new = s.clone();
        change(&mut new);
        if !self.demo {
            new.save(&self.env)
                .map_err(|e| format!("this could not be saved: {e}"))?
        }
        if let Some(w) = &st.worker {
            if w.paused() != new.stopped {
                w.pause(new.stopped)
            }
        }
        *s = new;
        Ok(())
    }

    /// The user's own key, a new one if there is one in `how`, or the one that
    /// came with GoSync.
    fn key(&self, how: &Value) -> Result<ClientKey, String> {
        let env = &self.env;
        if !how.is_null() {
            let key: ClientKey = serde_json::from_value(how.clone())
                .map_err(|_| "This is not a key from Google")?;
            env.save_key(&key).map_err(|e| e.to_string())?;
            self.state().key = Some(key.id);
            self.bell.ring()
        }
        let key = env.load_key().or_else(ClientKey::builtin);
        Ok(key.ok_or(NO_KEY)?)
    }

    /// Signs in with a browser, which may be on another computer. The front end
    /// shows the link and may send the address that the browser ended on. `how`
    /// is a key from Google, or nothing: as before.
    pub fn login(
        &self,
        mut from: BufReader<UnixStream>,
        how: &Value,
        tell: Tell,
        set: impl Fn(Option<Handle>),
    ) -> Result<Value, String> {
        // One that was just given up needs a moment to end.
        let begin = Instant::now();
        let _one = loop {
            match self.signing.try_lock() {
                Ok(l) => break l,
                Err(TryLockError::Poisoned(e)) => break e.into_inner(),
                Err(_) if begin.elapsed() > Duration::from_secs(3) => {
                    return Err("Somebody is signing in already.".into())
                }
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        };
        let env = &self.env;
        let (key, app) = match env.cloud {
            Cloud::Google => (Some(self.key(how)?), None),
            Cloud::OneDrive => (None, Some(env.app.as_ref().ok_or(NO_APP)?)),
        };

        // Whoever leaves gives up.
        let gone = Arc::new(AtomicBool::new(false));
        let (send, typed) = channel();
        let left = gone.clone();
        std::thread::spawn(move || {
            while let Ok(Some(v)) = read(&mut from) {
                if let Some(t) = v["typed"].as_str() {
                    let _ = send.send(t.to_string());
                }
            }
            left.store(true, Relaxed)
        });
        let news = |v: Value| {
            if tell(v).is_err() {
                gone.store(true, Relaxed)
            }
        };
        let link = |url: &str| news(json!({"link": url}));
        let refused = |why: &str| news(json!({"refused": why}));
        let who = if let Some(key) = key {
            let account =
                sign_in_with(&key, &env.google, link, &gone, &typed, refused)
                    .map_err(|e| e.to_string())?;
            self.may_use_drive(account, &gone, &news)?
        } else {
            let account = gosync_onedrive::sign_in_with(
                app.ok_or(NO_APP)?,
                &env.microsoft,
                link,
                &gone,
                &typed,
                refused,
            )
            .map_err(|e| e.to_string())?;
            look_onedrive(account, env.microsoft.clone())?
        };
        if let Some(before) = env.load_account() {
            if before.email != who.email {
                return Err(format!(
                    "you signed in as {}, but the synced folder belongs to \
                        {}. To change accounts, sign out first",
                    who.email, before.email
                ));
            }
        }
        env.save_account(&who)
            .map_err(|e| format!("the sign-in could not be saved: {e}"))?;
        self.renew(&set);
        let st = self.state();
        Ok(json!({
            "email": who.email,
            "ready": st.saved.ready,
            "turn": st.turn,
        }))
    }

    /// Signed in. Now waits until the key may use Drive.
    fn may_use_drive(
        &self,
        account: gosync_google::Account,
        gone: &AtomicBool,
        news: &dyn Fn(Value),
    ) -> Result<SignedIn, String> {
        let mut told = false;
        loop {
            match look(account.clone(), self.env.google.clone()) {
                Answer::Yes(who) => return Ok(who),
                // A lost connection is no reason to start over.
                Answer::No(_) if told => {}
                Answer::No(e) => return Err(e),
                Answer::DriveOff(a) => {
                    if !told {
                        news(json!({"enable": a.key.drive_page()}))
                    }
                    told = true;
                }
            }
            for _ in 0..if cfg!(any(test, feature = "pretend")) {
                1
            } else {
                100
            } {
                if gone.load(Relaxed) {
                    return Err("stopped".into());
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }

    /// Forgets the account. The synced files stay.
    pub fn logout(
        &self,
        set: impl Fn(Option<Handle>),
    ) -> Result<Value, String> {
        let env = &self.env;
        let who = env.load_account().ok_or("nobody is signed in")?;
        {
            let mut st = self.state();
            // Nobody could get the files then that are only on Drive.
            if crate::demand::is_moved(&st.saved.folder) {
                return Err(who.cloud().say(
                    "some files may be on Drive only. Please switch files on \
                        demand off first: gosync on-demand off",
                ));
            }
            set(None);
            st.worker = None;
            st.turn += 1;
            st.saved = st.saved.clone().without_account();
            env.save_settings(&st.saved).map_err(|e| e.to_string())?;
            env.forget(&who);
        }
        self.bell.ring();
        // Microsoft has no such request for apps. The token is deleted here, and
        // ends by itself when nobody uses it.
        if let Access::Google(a) = &who.account {
            gosync_google::auth::sign_out(a, &env.google);
        }
        Ok(json!("Signed out. The synced files stay on this computer."))
    }
}

/// Said when there is no way to sign in with Microsoft.
pub const NO_APP: &str = "this copy of GoSync was built without OneDrive";

const NO_KEY: &str =
    "GoSync needs a key from Google first. Make one of the type \"Desktop \
        app\" at
https://console.cloud.google.com/auth/clients, download its file, and run:
  gosync login --key FILE";

/// Between two looks at the state.
pub const CALM: Duration =
    Duration::from_millis(if cfg!(any(test, feature = "pretend")) {
        5
    } else {
        100
    });

/// What has been said in the log about a worker.
#[derive(Default)]
struct Heard {
    /// None: nothing yet.
    turn: Option<usize>,
    logged: usize,
    state: String,
}

/// Runs until it is told to stop. What happens goes to `say`, for the log of a
/// service.
pub fn run(
    env: &Env,
    demo: bool,
    stop: &AtomicBool,
    say: impl Fn(&str),
) -> Result<(), String> {
    let env = &env.of(Cloud::Google);
    let _lock = match env.lock() {
        Ok(Some(f)) => f,
        Ok(None) => return Err("GoSync is running already.".into()),
        Err(e) => return Err(format!("{}: {e}", env.data.display())),
    };
    // It waits for both drives at once.
    let bell: Arc<Bell> = Default::default();
    let open = |env: &Env| {
        let daemon = Arc::new(Daemon {
            env: env.clone(),
            other: Default::default(),
            state: Default::default(),
            signing: Default::default(),
            switch: Mutex::new(if demo {
                Switch::default()
            } else {
                Switch::load(env)
            }),
            demo,
            bell: bell.clone(),
        });
        env.make_data()
            .and_then(|_| Control::open(env, daemon.clone()))
            .map(|control| (daemon, control))
            .map_err(|e| format!("{}: {e}", env.data.display()))
    };
    let (daemon, control) = open(env)?;
    let second = env.of(Cloud::OneDrive);
    let second =
        match !demo && (env.app.is_some() || second.load_account().is_some()) {
            true => Some(open(&second)?),
            false => None,
        };
    if let Some((other, _)) = &second {
        let _ = daemon.other.set(Arc::downgrade(other));
        let _ = other.other.set(Arc::downgrade(&daemon));
    }
    #[cfg(any(test, feature = "pretend", debug_assertions))]
    let home = std::env::temp_dir()
        .join(format!("gosync-demo-{}", std::process::id()));
    if demo {
        #[cfg(any(test, feature = "pretend", debug_assertions))]
        {
            let bell = daemon.bell.clone();
            let ring = Arc::new(move || bell.ring());
            let w = Worker::demo(crate::demo::drive(), home.clone(), ring);
            control.set(Some(w.handle()));
            daemon.state().worker = Some(w);
        }
    } else {
        daemon.renew(&|h| control.set(h))
    }
    if let Some((d, c)) = &second {
        d.renew(&|h| c.set(h));
        // The window looks the same with both. This one may be new.
        let now = daemon.state().saved.clone();
        let old = d.state().saved.clone();
        if (&old.theme, &old.browser) != (&now.theme, &now.browser) {
            d.keep_looks(now.theme, now.browser)?
        }
    }
    say("GoSync is running.");
    let mut all = vec![(daemon, control, Heard::default())];
    all.extend(second.map(|(d, c)| (d, c, Heard::default())));
    let mut waits = false;
    // Says what is new, and which drive it is about if there are two.
    let mut news = |all: &mut Vec<(Arc<Daemon>, _, Heard)>| {
        let used = all.iter().filter(|a| a.0.is_used()).count();
        for (d, _, heard) in all {
            for l in d.news(heard, demo) {
                match used {
                    2 => say(&format!("{}: {l}", d.cloud().name())),
                    _ => say(&l),
                }
            }
        }
        if used == 0 && !std::mem::replace(&mut waits, true) {
            say("Waiting for a sign-in: gosync login")
        }
        waits = used == 0
    };
    let mut rung = 0;
    let mut look = Instant::now() + Duration::from_secs(5);
    while !all.iter().any(|(_, c, _)| c.stop.load(Relaxed))
        && !stop.load(Relaxed)
    {
        news(&mut all);
        // Many changes at once are one. And a signal does not ring.
        std::thread::sleep(CALM);
        bell.wait(&mut rung, Duration::from_secs(1));
        // The service may have been switched on in the meantime.
        if !demo && Instant::now() >= look {
            crate::master::register();
            look = Instant::now() + Duration::from_secs(60)
        }
    }
    // What was changed in the last moment.
    news(&mut all);
    for (_, control, _) in &all {
        control.close()
    }
    // Each breaks off its transfers first.
    std::thread::scope(|t| {
        for (daemon, ..) in &all {
            t.spawn(|| daemon.state().worker = None);
        }
    });
    // only the demo's own made-up files
    #[cfg(any(test, feature = "pretend", debug_assertions))]
    if demo {
        let _ = std::fs::remove_dir_all(home);
    }
    say("GoSync has stopped.");
    Ok(())
}

impl Daemon {
    /// Whether somebody is signed in.
    fn is_used(&self) -> bool {
        self.state().worker.is_some()
    }

    /// What happened since the last time, in lines for the log. Also saves
    /// changed settings.
    fn news(&self, h: &mut Heard, demo: bool) -> Vec<String> {
        // Held all the time: nobody may sign out between looking and saving.
        let mut st = self.state();
        let mut lines = vec![];
        if h.turn != Some(st.turn) {
            (h.turn, h.logged) = (Some(st.turn), 0);
            h.state.clear()
        }
        let Some(w) = &st.worker else { return lines };
        let mut now = st.saved.clone();
        {
            let v = w.view();
            let new = (v.logged - h.logged).min(v.events.len());
            lines.extend(
                v.events
                    .iter()
                    .take(new)
                    .rev()
                    .filter_map(|e| describe(&e.what))
                    .map(|(_, what, path)| {
                        format!("{}: {path}", v.cloud.say(what))
                    }),
            );
            h.logged = v.logged;
            let state = match v.phase {
                Phase::Syncing => h.state.clone(),
                Phase::Setup => "Waiting for choices: gosync setup".into(),
                Phase::Paused => "Stopped. It waits for: gosync start".into(),
                _ => crate::words::headline(&v).0,
            };
            if state != h.state {
                lines.push(state.clone())
            }
            h.state = state;
            if !demo {
                v.keep(&mut now)
            }
        }
        if now != st.saved {
            if let Err(e) = self.env.save_settings(&now) {
                lines.push(format!("The settings could not be saved: {e}"))
            }
            st.saved = now;
        }
        lines
    }
}
