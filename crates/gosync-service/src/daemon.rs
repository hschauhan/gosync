// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! gosyncd: does all the work, and asks nobody. What it needs to know comes
//! through the socket. Until somebody has signed in and chosen what to sync, it
//! waits.

use crate::account::{look, Answer};
use crate::control::Control;
use crate::link::read;
use crate::settings::{Env, Settings, SignedIn};
use crate::switch::Switch;
use crate::worker::{describe, Handle, Phase, Worker};
use gosync_google::{sign_in_with, ClientKey};
use serde_json::{json, Value};
use std::io::{self, BufReader};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// Sends a line to the front end.
type Tell<'a> = &'a dyn Fn(Value) -> io::Result<()>;

/// Who is signed in, and the worker that syncs for them.
pub struct Daemon {
    env: Env,
    state: Mutex<State>,
    /// Somebody is signing in. The next one has to wait.
    signing: Mutex<()>,
    /// Locked after `state`, if both are needed.
    switch: Mutex<Switch>,
    /// The demo leaves nothing behind.
    demo: bool,
}

#[derive(Default)]
struct State {
    /// None: nobody is signed in.
    worker: Option<Worker>,
    /// Goes up with every new worker.
    turn: usize,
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
        if let Some(who) = self.env.load_account() {
            let s = self.env.load_settings();
            // Without choices nothing is synced anyway, and the list of folders
            // is needed for them.
            let stopped = s.ready && self.switch().stopped;
            let w =
                Worker::google(&self.env, &who, &s, stopped, Arc::new(|| {}));
            w.view().headless = true;
            set(Some(w.handle()));
            st.worker = Some(w);
        }
    }

    /// Whether it syncs or waits.
    pub fn switch(&self) -> Switch {
        self.switch
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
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

    /// Signs in with a browser, which may be on another computer. The front end
    /// shows the link and may send the address that the browser ended on.
    pub fn login(
        &self,
        mut from: BufReader<UnixStream>,
        key: &Value,
        tell: Tell,
        set: impl Fn(Option<Handle>),
    ) -> Result<Value, String> {
        let _one = self
            .signing
            .try_lock()
            .map_err(|_| "Somebody is signing in already.")?;
        let env = &self.env;
        if !key.is_null() {
            let key: ClientKey = serde_json::from_value(key.clone())
                .map_err(|_| "This is not a key from Google")?;
            env.save_key(&key).map_err(|e| e.to_string())?
        }
        let key = env.load_key().or_else(ClientKey::builtin).ok_or(NO_KEY)?;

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
        let account = sign_in_with(
            &key,
            &env.google,
            |url| news(json!({"link": url})),
            &gone,
            &typed,
            |why| news(json!({"refused": why})),
        )
        .map_err(|e| e.to_string())?;
        let who = self.may_use_drive(account, &gone, &news)?;
        if let Some(before) =
            env.load_account().filter(|b| b.email != who.email)
        {
            return Err(format!(
                "you signed in as {}, but the synced folder belongs to {}. To \
                    change accounts, run first: gosync logout",
                who.email, before.email
            ));
        }
        env.save_account(&who)
            .map_err(|e| format!("the sign-in could not be saved: {e}"))?;
        self.renew(&set);
        Ok(json!({"email": who.email, "ready": env.load_settings().ready}))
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
            set(None);
            st.worker = None;
            st.turn += 1;
            env.save_settings(&env.load_settings().without_account())
                .map_err(|e| e.to_string())?;
            env.forget(&who.email);
        }
        gosync_google::auth::sign_out(&who.account, &env.google);
        Ok(json!("Signed out. The synced files stay on this computer."))
    }
}

const NO_KEY: &str =
    "GoSync needs a key from Google first. Make one of the type \"Desktop \
        app\" at
https://console.cloud.google.com/auth/clients, download its file, and run:
  gosync login --key FILE";

/// What has been said in the log about a worker.
struct Heard {
    turn: usize,
    logged: usize,
    state: String,
    saved: Settings,
}

/// Runs until it is told to stop. What happens goes to `say`, for the log of a
/// service.
pub fn run(
    env: &Env,
    demo: bool,
    stop: &AtomicBool,
    say: impl Fn(&str),
) -> Result<(), String> {
    let _lock = match env.lock() {
        Ok(Some(f)) => f,
        Ok(None) => return Err("GoSync is running already.".into()),
        Err(e) => return Err(format!("{}: {e}", env.data.display())),
    };
    let daemon = Arc::new(Daemon {
        env: env.clone(),
        state: Default::default(),
        signing: Default::default(),
        switch: Mutex::new(if demo {
            Switch::default()
        } else {
            Switch::load(env)
        }),
        demo,
    });
    let control = Control::open(env, Some(daemon.clone()))
        .map_err(|e| format!("{}: {e}", env.data.display()))?;
    #[cfg(any(test, feature = "pretend", debug_assertions))]
    let home = std::env::temp_dir()
        .join(format!("gosync-demo-{}", std::process::id()));
    if demo {
        #[cfg(any(test, feature = "pretend", debug_assertions))]
        {
            let w = Worker::demo(
                crate::demo::drive(),
                home.clone(),
                Arc::new(|| {}),
            );
            w.view().headless = true;
            control.set(Some(w.handle()));
            daemon.state().worker = Some(w);
        }
    } else {
        daemon.renew(&|h| control.set(h))
    }
    say("GoSync is running.");
    let mut heard = Heard {
        turn: usize::MAX,
        logged: 0,
        state: String::new(),
        saved: env.load_settings(),
    };
    while !control.stop.load(Relaxed) && !stop.load(Relaxed) {
        for l in daemon.news(&mut heard, demo) {
            say(&l)
        }
        std::thread::sleep(Duration::from_millis(
            if cfg!(any(test, feature = "pretend")) {
                5
            } else {
                500
            },
        ));
    }
    // What was changed in the last moment.
    for l in daemon.news(&mut heard, demo) {
        say(&l)
    }
    control.close();
    daemon.state().worker = None;
    // only the demo's own made-up files
    #[cfg(any(test, feature = "pretend", debug_assertions))]
    if demo {
        let _ = std::fs::remove_dir_all(home);
    }
    say("GoSync has stopped.");
    Ok(())
}

impl Daemon {
    /// What happened since the last time, in lines for the log. Also saves
    /// changed settings.
    fn news(&self, h: &mut Heard, demo: bool) -> Vec<String> {
        // Held all the time: nobody may sign out between looking and saving.
        let st = self.state();
        let mut lines = vec![];
        if h.turn != st.turn {
            (h.turn, h.logged) = (st.turn, 0);
            h.saved = self.env.load_settings();
            h.state.clear();
            if st.worker.is_none() {
                lines.push("Waiting for a sign-in: gosync login".into())
            }
        }
        let Some(w) = &st.worker else { return lines };
        let mut now = h.saved.clone();
        {
            let v = w.view();
            let new = (v.logged - h.logged).min(v.events.len());
            lines.extend(
                v.events
                    .iter()
                    .take(new)
                    .rev()
                    .filter_map(|e| describe(&e.what))
                    .map(|(_, what, path)| format!("{what}: {path}")),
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
        if now != h.saved {
            if let Err(e) = self.env.save_settings(&now) {
                lines.push(format!("The settings could not be saved: {e}"))
            }
            h.saved = now;
        }
        lines
    }
}
