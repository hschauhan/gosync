// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! GoSync without a window: the commands for a terminal.

use crate::control::{call, Control, Status};
use crate::settings::{Env, Settings};
use crate::tree::{pick, Chosen};
use crate::ui::size;
use crate::welcome::{free_space, look, read_key, Answer};
use crate::wizard::{self, Answers, Choice, Step, WAYS};
use crate::worker::{describe, FolderRow, Phase, Worker};
use gosync_core::Picks;
use gosync_google::{sign_in_with, ClientKey};
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The exit code of `gosync status` when GoSync is not running, as services do
/// it.
const NOT_RUNNING: i32 = 3;
const NO_WARRANTY: &str = "No warranty. Use at your own risk.
GoSync is free software, provided \"as is\", without warranty of any kind. As \
    far as the
law allows, the authors are not responsible for any damage from using it, \
    including lost
or damaged files. Syncing is not a backup: keep a separate copy of files you \
    cannot lose.";

/// The terminal, or what a test puts in its place.
pub struct Io {
    /// Lines typed by the user.
    input: Receiver<String>,
    out: Mutex<Box<dyn Write + Send>>,
}

impl Io {
    /// Reads the terminal on a thread, so that a sign-in can wait for the
    /// browser and for typed text at the same time.
    fn terminal() -> Io {
        let (send, input) = channel();
        std::thread::spawn(move || {
            for l in io::stdin().lines() {
                let Ok(l) = l else { break };
                if send.send(l).is_err() {
                    break;
                }
            }
        });
        Io {
            input,
            out: Mutex::new(Box::new(io::stdout())),
        }
    }

    /// Prints a line. It does not matter if nobody reads it.
    fn say(&self, text: &str) {
        let mut o = self.out.lock().unwrap();
        let _ = writeln!(o, "{text}").and_then(|_| o.flush());
    }

    /// Prints a question and waits for the answer.
    fn ask(&self, text: &str) -> Result<String, String> {
        {
            let mut o = self.out.lock().unwrap();
            let _ = write!(o, "{text}").and_then(|_| o.flush());
        }
        self.input
            .recv()
            .map(|l| l.trim().to_string())
            .map_err(|_| "stopped: no answer".into())
    }

    /// Asks until one of the choices is picked. There is no default. None: the
    /// user wants to go back.
    fn choose<T: Copy>(&self, all: &[Choice<T>]) -> Result<Option<T>, String> {
        let wide = all.iter().map(|c| c.1.len()).max().unwrap_or(0);
        for (i, (_, name, about)) in all.iter().enumerate() {
            self.say(&format!("  {}) {name:wide$}  {about}", i + 1))
        }
        loop {
            let text = self.ask("> ")?;
            if is_back(&text) {
                return Ok(None);
            }
            let n = text
                .parse::<usize>()
                .ok()
                .and_then(|n| all.get(n.checked_sub(1)?));
            if let Some((v, ..)) = n {
                return Ok(Some(*v));
            }
            self.say(&format!("Please type a number from 1 to {}.", all.len()));
        }
    }
}

/// The user wants the question before this one.
fn is_back(text: &str) -> bool {
    text.eq_ignore_ascii_case("back")
}

/// Runs a command, if there is one, and returns the exit code.
pub fn command(args: &[String]) -> Option<i32> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    if words == ["--help"] || words == ["-h"] {
        println!("{}", crate::USAGE);
        return Some(0);
    }
    if words.first().is_none_or(|w| w.starts_with('-'))
        && !words.contains(&"--headless")
    {
        return None;
    }
    Some(run(&words, &Env::real(), &Io::terminal()))
}

/// Finds the function for a command and turns its result into an exit code.
fn run(words: &[&str], env: &Env, io: &Io) -> i32 {
    let result = match words {
        ["--headless"] => sync(env, io, false),
        #[cfg(any(test, debug_assertions))]
        ["--headless", "--demo"] | ["--demo", "--headless"] => {
            sync(env, io, true)
        }
        ["login"] => login(env, io, None),
        ["login", "--key", key] => login(env, io, Some(key)),
        ["logout"] => logout(env, io),
        ["setup"] => setup(env, io),
        ["status"] => return status(env, io),
        ["status", "--json"] => {
            return match call(env, &["status"]) {
                Ok(v) => {
                    io.say(
                        &serde_json::to_string_pretty(&v).unwrap_or_default(),
                    );
                    (v["needs_you"] == true) as i32
                }
                Err(e) => {
                    eprintln!("gosync: {}", unreachable(&e));
                    NOT_RUNNING
                }
            }
        }
        ["status", "--watch"] => loop {
            if io::stdout().is_terminal() {
                io.say("\x1b[H\x1b[2J")
            }
            match status(env, io) {
                NOT_RUNNING => return NOT_RUNNING,
                _ => std::thread::sleep(Duration::from_secs(1)),
            }
        },
        ["pause" | "resume" | "sync" | "stop" | "log" | "limit"
        | "deletions" | "folders", ..] => ask(env, io, words),
        _ => {
            eprintln!(
                "gosync: unknown command {}\n{}",
                words.join(" "),
                crate::USAGE
            );
            return 2;
        }
    };
    match result {
        Ok(()) => 0,
        Err(e) => {
            io.say(&format!("gosync: {e}"));
            1
        }
    }
}

/// Why the running GoSync does not answer.
fn unreachable(e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => {
            "GoSync is not running. Start it with: gosync --headless".into()
        }
        _ => format!("the running GoSync does not answer: {e}"),
    }
}

/// Sends a command to the running GoSync and prints the answer.
fn ask(env: &Env, io: &Io, words: &[&str]) -> Result<(), String> {
    let v = call(env, words).map_err(|e| unreachable(&e))?;
    if let Some(e) = v["error"].as_str() {
        return Err(e.into());
    }
    if let Some(s) = v.as_str() {
        io.say(s)
    }
    let list = v.as_array().map(Vec::as_slice).unwrap_or_default();
    if words == ["folders"] {
        // A folder is listed if the one above it is only partly synced, or is
        // the Drive itself.
        let mut open: Vec<String> = vec![];
        for r in list {
            let (path, text) =
                (r[0].as_str().unwrap_or(""), r[1].as_str().unwrap_or(""));
            let up = path.rsplit_once('/').map_or("", |p| p.0);
            if !up.is_empty() && !open.iter().any(|o| o == up) {
                continue;
            }
            if text.starts_with("[-]") {
                open.push(path.into())
            }
            io.say(&format!(
                "{}{text}",
                "  ".repeat(if path.is_empty() {
                    0
                } else {
                    path.matches('/').count() + 1
                })
            ));
        }
        return Ok(());
    }
    for l in list.iter().filter_map(|l| l.as_str()) {
        io.say(l)
    }
    match (words, list.len()) {
        (["log"], 0) => io.say("Nothing has changed since GoSync was started."),
        (["deletions"], 0) => io.say("No deletion is waiting."),
        (["deletions"], _) => io.say(
            "\nTo move them to the trash:  gosync deletions allow\nTo bring \
                them back:         gosync deletions restore",
        ),
        _ => {}
    }
    Ok(())
}

/// `gosync status`
fn status(env: &Env, io: &Io) -> i32 {
    let s: Status = match call(env, &["status"])
        .and_then(|v| Ok(serde_json::from_value(v)?))
    {
        Ok(s) => s,
        Err(e) => {
            io.say(&unreachable(&e));
            return NOT_RUNNING;
        }
    };
    let speed = s
        .bytes_per_second
        .filter(|b| *b >= 1000)
        .map_or(String::new(), |b| format!(", {}/s", size(b)));
    let part = s
        .percent
        .as_ref()
        .map_or(String::new(), |p| format!(" ({p})"));
    io.say(&format!("{}{part}\n{}{speed}", s.headline, s.detail));
    if !s.active.is_empty() {
        io.say("")
    }
    for a in &s.active {
        let how = match a.size {
            0 => String::new(),
            n if n == a.moved => "   checking".into(),
            n => format!("   {} of {}", size(a.moved), size(n)),
        };
        io.say(&format!("  {}{how}", a.path));
    }
    if !s.problems.is_empty() {
        io.say("\nCould not be synced:")
    }
    for p in s.problems.iter().take(20) {
        io.say(&format!("  {p}"))
    }
    if s.problems.len() > 20 {
        io.say(&format!("  and {} more", s.problems.len() - 20))
    }
    if s.waiting_deletions > 0 {
        io.say(&format!(
            "\nNeeds you: {} items are about to be deleted. Run: gosync \
                deletions",
            s.waiting_deletions
        ))
    }
    match s.state.as_str() {
        "signed-out" if s.window => {
            io.say("\nNeeds you: please sign in, in the GoSync window")
        }
        "signed-out" => {
            io.say("\nNeeds you: please sign in again. Run: gosync login")
        }
        "setup" => io.say(
            "\nNeeds you: please choose what to sync, in the GoSync window",
        ),
        _ => {}
    }
    if !s.account.is_empty() {
        io.say(&format!(
            "\n{}   {}   {}",
            s.account,
            s.folder.display(),
            if s.two_way {
                "both ways"
            } else {
                "download only"
            }
        ));
    }
    s.needs_you as i32
}

/// `gosync login`: signs in with a browser that may be on another computer.
fn login(env: &Env, io: &Io, key: Option<&str>) -> Result<(), String> {
    if let Ok(v) = call(env, &["status"]) {
        if v["window"] == true {
            return Err(
                "GoSync is running with a window. Please sign in there".into(),
            );
        }
    }
    if let Some(k) = key {
        env.save_key(&read_key(k)?).map_err(|e| e.to_string())?
    }
    let key = env.load_key().or_else(ClientKey::builtin).ok_or(
        "GoSync needs a key from Google first. Make one of the type \"Desktop \
            app\" at
https://console.cloud.google.com/auth/clients, download its file, and run:
  gosync login --key FILE",
    )?;
    let account = sign_in_with(
        &key,
        &env.google,
        |url| {
            io.say(&format!(
                "
1. Open this link in a browser, on any computer, and sign in:

{url}

2. On another computer, the browser then says that it is \"Unable to \
                    connect\". That is
   expected. Copy the whole address from its address bar, paste it here and \
                    press Enter.
"
            ))
        },
        &AtomicBool::new(false),
        &io.input,
        |why| io.say(&format!("{why}\n")),
    )
    .map_err(|e| e.to_string())?;
    let mut told = false;
    // Signed in. Now wait until the key may use Drive.
    let who = loop {
        match look(account.clone(), env.google.clone()) {
            Answer::Yes(who) => break who,
            Answer::No(e) => return Err(e),
            Answer::DriveOff(a) => {
                if !told {
                    io.say(&format!(
                        "You are signed in, but your key may not use Google \
                            Drive yet. Open this page and press \
                            \"Enable\":\n\n{}\n\nGoSync goes on by itself \
                            after that.",
                        a.key.drive_page()
                    ))
                }
                told = true;
                std::thread::sleep(Duration::from_secs(if cfg!(test) {
                    0
                } else {
                    10
                }));
            }
        }
    };
    if let Some(before) = env.load_account().filter(|b| b.email != who.email) {
        return Err(format!(
            "you signed in as {}, but the synced folder belongs to {}. To \
                change accounts, run first: gosync logout",
            who.email, before.email
        ));
    }
    env.save_account(&who)
        .map_err(|e| format!("the sign-in could not be saved: {e}"))?;
    // The link above fills half the screen: this has to stand out.
    io.say(&format!("\n\nSigned in as {}\n\n", who.email));
    if call(env, &["reload"]).is_err() {
        io.say(if env.load_settings().ready {
            "Start syncing with: gosync --headless"
        } else {
            "Now choose what to sync: gosync setup"
        });
    }
    Ok(())
}

/// Only one GoSync at a time may touch the record.
fn alone(env: &Env) -> Result<std::fs::File, String> {
    match env.lock() {
        Ok(Some(f)) => Ok(f),
        Ok(None) => {
            Err("GoSync is running. Please stop it first: gosync stop".into())
        }
        Err(e) => Err(format!("{}: {e}", env.data.display())),
    }
}

/// `gosync logout`
fn logout(env: &Env, io: &Io) -> Result<(), String> {
    let _lock = alone(env)?;
    let who = env.load_account().ok_or("nobody is signed in")?;
    env.save_settings(&env.load_settings().without_account())
        .map_err(|e| e.to_string())?;
    env.forget(&who.email);
    gosync_google::auth::sign_out(&who.account, &env.google);
    io.say("Signed out. The synced files stay on this computer.");
    Ok(())
}

/// `gosync setup`: asks the same questions as the window does before the first
/// sync.
fn setup(env: &Env, io: &Io) -> Result<(), String> {
    let _lock = alone(env)?;
    let who = env
        .load_account()
        .ok_or("please sign in first: gosync login")?;
    let mut s = env.load_settings();
    let again = s.ready;
    io.say(&format!(
        "{NO_WARRANTY}\n\n\nSigned in as {}\n\n\n\
            Reading the list of your files. This can take a minute for a \
            large Drive.\n",
        who.email
    ));
    let rows = {
        let w = Worker::google(
            env,
            &who,
            &Settings {
                ready: false,
                ..s.clone()
            },
            Arc::new(|| {}),
        );
        loop {
            let v = w.view();
            if !v.folders.is_empty() {
                break v.folders.clone();
            }
            match v.phase {
                Phase::Offline => {
                    return Err(
                        "Google cannot be reached. Please try again later"
                            .into(),
                    )
                }
                Phase::SignedOut => {
                    return Err(
                        "Google signed you out. Please run: gosync login"
                            .into(),
                    )
                }
                Phase::Stuck => return Err(v.error.clone()),
                _ => {}
            }
            drop(v);
            std::thread::sleep(Duration::from_millis(100));
        }
    };

    let mut picks = Picks::default();
    if s.folder.as_os_str().is_empty() {
        s.folder = env.folder.clone()
    }
    let mut a = Answers::default();
    let (mut step, mut changing) = (Step::Way, false);
    io.say("Type \"back\" to return to the question before.");
    let (two_way, rules) = loop {
        let mut steps = a.steps();
        // The record belongs to the folder, so that one stays when setup is run
        // again.
        steps.retain(|s| !again || *s != Step::Place);
        let at = steps.iter().position(|s| *s == step).unwrap_or(0);
        io.say(&format!(
            "\nStep {} of {}: {}",
            at + 1,
            steps.len(),
            step.question()
        ));
        let answered = match step {
            Step::Way => io.choose(WAYS)?.map(|v| a.two_way = Some(v)),
            Step::Folders => {
                ask_folders(io, &rows)?.map(|chosen| picks = chosen)
            }
            Step::Place => ask_place(env, io)?.map(|to| s.folder = to),
            Step::Edited => {
                io.choose(&wizard::edited())?.map(|v| a.edited = Some(v))
            }
            Step::DeletedHere => io
                .choose(&wizard::deleted_here())?
                .map(|v| a.deleted_here = Some(v)),
            Step::DeletedOnDrive => io
                .choose(&wizard::deleted_on_drive(a.two_way == Some(true)))?
                .map(|v| a.deleted_on_drive = Some(v)),
            Step::Summary => {
                steps.pop(); // the summary itself
                let chosen = Chosen::new(&rows, &picks);
                for (n, q) in steps.iter().enumerate() {
                    let text = match q {
                        Step::Folders => chosen.names(&rows),
                        Step::Place => s.folder.display().to_string(),
                        other => a.told(*other),
                    };
                    io.say(&format!("  {}) {:18} {text}", n + 1, q.short()))
                }
                let (need, free) = (chosen.total(), free_space(&s.folder));
                io.say(&wizard::room(need, free));
                // Better to say it now than to stop half way.
                let fits = again || wizard::fits(need, free);
                if !fits {
                    io.say("That does not fit. Choose less, or another disk.")
                }
                match ask_summary(io, &steps, fits)? {
                    Next::Save => match a.all() {
                        Some(all) => break all,
                        None => step = a.after_change(),
                    },
                    Next::Back => step = steps[steps.len() - 1],
                    Next::Change(to) => (step, changing) = (to, true),
                }
                continue;
            }
        };
        step = if changing {
            // Whether it was changed or not: on to what is still open.
            let next = a.after_change();
            changing = next != Step::Summary;
            next
        } else if answered.is_none() {
            steps[at.saturating_sub(1)]
        } else {
            let mut steps = a.steps();
            steps.retain(|s| !again || *s != Step::Place);
            steps[at + 1]
        };
    };
    (s.two_way, s.rules) = (two_way, rules);
    std::fs::create_dir_all(&s.folder)
        .map_err(|e| format!("{}: {e}", s.folder.display()))?;
    (s.excluded, s.included, s.ready) = (picks.off, picks.on, true);
    env.save_settings(&s)
        .map_err(|e| format!("the settings could not be saved: {e}"))?;
    io.say("\nSaved. Start syncing with: gosync --headless");
    Ok(())
}

/// What to do after the summary.
enum Next {
    Save,
    Back,
    Change(Step),
}

/// Waits for a decision about the summary.
fn ask_summary(io: &Io, steps: &[Step], fits: bool) -> Result<Next, String> {
    loop {
        let text = io.ask(
            "Type a number to change it, \"save\" to finish, or \"quit\":\n> ",
        )?;
        let n = text.parse::<usize>().ok().and_then(|n| n.checked_sub(1));
        match text.to_lowercase().as_str() {
            "save" if fits => return Ok(Next::Save),
            "quit" => return Err("stopped: nothing was saved".into()),
            "back" => return Ok(Next::Back),
            _ => {}
        }
        if let Some(s) = n.and_then(|n| steps.get(n)) {
            return Ok(Next::Change(*s));
        }
    }
}

/// What to sync: numbers from the list, or paths. None: back.
fn ask_folders(io: &Io, rows: &[FolderRow]) -> Result<Option<Picks>, String> {
    let c = Chosen::new(rows, &Picks::default());
    let top: Vec<usize> = (1..rows.len())
        .filter(|i| !rows[*i].path.contains('/'))
        .collect();
    for (n, i) in top.iter().enumerate() {
        io.say(&format!("  {}) {}  ({})", n + 1, rows[*i].path, c.note(*i)))
    }
    io.say(&format!(
        "Type \"all\" for everything ({}), or numbers separated by commas. A \
            folder inside\nanother works too, for example: 1, 3, Photos/2024",
        c.note(0)
    ));
    'again: loop {
        let text = io.ask("> ")?;
        if is_back(&text) {
            return Ok(None);
        }
        if text.eq_ignore_ascii_case("all") {
            return Ok(Some(Picks::default()));
        }
        let mut picks = Picks {
            off: [rows[0].id.clone()].into(),
            on: Default::default(),
        };
        for t in text.split(',').map(str::trim).filter(|t| !t.is_empty()) {
            let path = t
                .parse::<usize>()
                .ok()
                .and_then(|n| top.get(n.checked_sub(1)?))
                .map_or(t.trim_matches('/'), |i| &rows[*i].path);
            if path.is_empty() || !pick(rows, &mut picks, path, true) {
                io.say(&format!("There is no folder \"{t}\" on your Drive."));
                continue 'again;
            }
        }
        if !Chosen::new(rows, &picks).nothing() {
            return Ok(Some(picks));
        }
    }
}

/// The folder on this computer. None: back.
fn ask_place(env: &Env, io: &Io) -> Result<Option<PathBuf>, String> {
    loop {
        let t = io.ask(&format!(
            "Press Enter for {}, or type another folder:\n> ",
            env.folder.display()
        ))?;
        let to = match t.strip_prefix("~/") {
            _ if t.is_empty() => env.folder.clone(),
            _ if is_back(&t) => return Ok(None),
            Some(rest) => dirs::home_dir().unwrap_or_default().join(rest),
            None => PathBuf::from(&t),
        };
        if to.is_absolute() {
            return Ok(Some(to));
        }
        io.say("Please type a full path, starting with / or ~/");
    }
}

/// Syncs until it is told to stop. What happens goes to the output, for the log
/// of a service.
fn sync(env: &Env, io: &Io, demo: bool) -> Result<(), String> {
    let _lock = alone(env)?;
    #[cfg(any(test, debug_assertions))]
    let home = std::env::temp_dir()
        .join(format!("gosync-demo-{}", std::process::id()));
    let start = || -> Result<Worker, String> {
        let wake: crate::worker::Wake = Arc::new(|| {});
        #[cfg(any(test, debug_assertions))]
        if demo {
            let w = Worker::demo(crate::demo::drive(), home.clone(), wake);
            w.view().headless = true;
            return Ok(w);
        }
        let w = {
            let who = env
                .load_account()
                .ok_or("please sign in first: gosync login")?;
            let s = env.load_settings();
            if !s.ready {
                return Err(
                    "please choose first what to sync: gosync setup".into()
                );
            }
            Worker::google(env, &who, &s, wake)
        };
        w.view().headless = true;
        Ok(w)
    };
    let mut w = start()?;
    let control = Control::open(env, false)
        .map_err(|e| format!("{}: {e}", env.data.display()))?;
    control.set(Some(w.handle()));
    io.say(&format!("GoSync syncs {}", w.view().folder.display()));
    let (mut logged, mut state, mut saved) =
        (0, String::new(), env.load_settings());
    let mut on_disk = saved.clone();
    while !control.stop.load(Relaxed) {
        std::thread::sleep(Duration::from_millis(if cfg!(test) {
            5
        } else {
            500
        }));
        if control.reload.swap(false, Relaxed) {
            control.set(None);
            drop(w); // ends before the new one opens the same record
            w = start()?;
            logged = 0;
            control.set(Some(w.handle()));
        }
        // Collected first and printed later, so that a slow terminal does not
        // hold the lock.
        let mut lines = vec![];
        {
            let v = w.view();
            let new = (v.logged - logged).min(v.events.len());
            lines.extend(
                v.events
                    .iter()
                    .take(new)
                    .rev()
                    .filter_map(|e| describe(&e.what))
                    .map(|(_, what, path)| format!("{what}: {path}")),
            );
            logged = v.logged;
            let now = if v.phase == Phase::Syncing {
                state.clone()
            } else {
                crate::ui::headline(&v).0
            };
            if now != state {
                lines.push(now.clone())
            }
            state = now;
            if !demo {
                v.keep(&mut saved)
            }
        }
        for l in lines {
            io.say(&l)
        }
        if saved != on_disk {
            if let Err(e) = env.save_settings(&saved) {
                io.say(&format!("The settings could not be saved: {e}"))
            }
            on_disk = saved.clone();
        }
    }
    control.close();
    drop(w);
    // only the demo's own made-up files
    #[cfg(any(test, debug_assertions))]
    if demo {
        let _ = std::fs::remove_dir_all(home);
    }
    io.say("GoSync has stopped.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::{pairs, Server};
    use std::sync::mpsc::Sender;
    use std::time::Instant;

    #[derive(Clone, Default)]
    struct Paper(Arc<Mutex<Vec<u8>>>);

    impl Write for Paper {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend(b);
            Ok(b.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Paper {
        fn text(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }

        fn wait(&self, what: &str) -> String {
            let t = Instant::now();
            while !self.text().contains(what) {
                assert!(
                    t.elapsed().as_secs() < 20,
                    "waited too long for {what:?}: {}",
                    self.text()
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            self.text()
        }
    }

    fn io() -> (Sender<String>, Paper, Io) {
        let ((send, input), paper) = (channel(), Paper::default());
        (
            send,
            paper.clone(),
            Io {
                input,
                out: Mutex::new(Box::new(paper)),
            },
        )
    }

    /// Runs a command with these lines typed in.
    fn go(env: &Env, words: &[&str], typed: &[&str]) -> (i32, String) {
        let (send, paper, io) = io();
        for t in typed {
            send.send(t.to_string()).unwrap()
        }
        drop(send);
        (run(words, env, &io), paper.text())
    }

    fn until(what: &str, ok: impl Fn() -> bool) {
        let t = Instant::now();
        while !ok() {
            assert!(t.elapsed().as_secs() < 20, "waited too long: {what}");
            std::thread::sleep(Duration::from_millis(5))
        }
    }

    /// A failed test must not leave the sync running.
    struct Stop<'a>(&'a Env);

    impl Drop for Stop<'_> {
        fn drop(&mut self) {
            let _ = call(self.0, &["stop"]);
        }
    }

    /// Signs in with a browser on another computer: only the address comes
    /// back.
    fn sign_in(s: &Server, env: &Env, words: &[&str]) -> (i32, String) {
        std::thread::scope(|t| {
            let (send, paper, io) = io();
            let run = t.spawn(move || run(words, env, &io));
            let text = paper.wait("press Enter.");
            let q = pairs(
                text.lines()
                    .find(|l| l.contains("/consent?"))
                    .unwrap()
                    .split_once('?')
                    .unwrap()
                    .1,
            );
            s.code("good", &q["code_challenge"], &q["redirect_uri"]);
            send.send("yes, done".into()).unwrap();
            paper.wait("not the whole address");
            send.send(format!("{}/?state=other&code=evil", q["redirect_uri"]))
                .unwrap();
            paper.wait("earlier sign-in");
            send.send(format!(
                "{}/?state={}&co\n  de=good&scope=x",
                q["redirect_uri"], q["state"]
            ))
            .unwrap();
            (run.join().unwrap(), paper.text())
        })
    }

    #[test]
    fn from_login_to_logout() {
        let s = Server::start();
        s.state.lock().unwrap().token_uses = 25;
        {
            let mut d = s.drive.d();
            let (a, b) = (d.mkdir("root", "Keep"), d.mkdir("root", "Skip"));
            let c = d.mkdir(&b, "Inner");
            for i in 0..15 {
                d.add(&a, &format!("a{i}.txt"), &format!("aaa{i}"));
            }
            d.add(&b, "no.txt", "no");
            d.add(&c, "b.txt", "bbb");
            d.add("root", "loose.txt", "ccc");
        }
        let dir = tempfile::tempdir().unwrap();
        let env = Env {
            google: s.endpoints(),
            open: Arc::new(|_| panic!("there is no browser here")),
            open_in: Arc::new(|_, _| panic!("there is no browser here")),
            browsers: vec![],
            config: dir.path().join("config"),
            data: dir.path().join("data"),
            folder: dir.path().join("Google Drive"),
            downloads: None,
        };
        // too early
        assert_eq!(go(&env, &["status"], &[]).0, NOT_RUNNING);
        assert!(go(&env, &["--headless"], &[]).1.contains("gosync login"));
        assert!(go(&env, &["setup"], &[]).1.contains("gosync login"));
        let (code, text) = go(&env, &["login"], &[]);
        assert!(code == 1 && text.contains("--key FILE"), "{text}");
        assert_eq!(go(&env, &["dance"], &[]).0, 2);

        let key = dir.path().join("client_secret_1.json");
        std::fs::write(
            &key,
            r#"{"installed": {
                "client_id": "x.apps.googleusercontent.com",
                "client_secret": "y"
            }}"#,
        )
        .unwrap();
        let (code, text) =
            sign_in(&s, &env, &["login", "--key", key.to_str().unwrap()]);
        assert!(
            code == 0
                && text.contains("\n\n\nSigned in as test@example.com\n\n\n")
                && text.contains("gosync setup"),
            "{text}"
        );
        assert!(!text.contains("refresh-"), "no tokens on the screen");
        assert!(go(&env, &["--headless"], &[]).1.contains("gosync setup"));

        // no answer, no start
        let (code, text) = go(&env, &["setup"], &["", "7"]);
        assert!(
            code == 1
                && text.contains("No warranty")
                && text.contains("Please type a number from 1 to 2"),
            "{text}"
        );
        assert!(!env.load_settings().ready && !env.folder.exists());
        let (code, text) = go(
            &env,
            &["setup"],
            &[
                "2",
                "",
                "9",
                "back",
                "2",
                "1, skip/inner",
                "nowhere",
                "",
                "1",
                "1", // download only: that was the last question
                "save it",
                "1",
                "1",
                "1",
                "save",
            ],
        );
        assert_eq!(code, 0, "{text}");
        assert!(
            text.contains("Step 6 of 6: Ready to start")
                && text.contains("Step 5 of 7: If you delete a file")
                && text.contains("Step 7 of 7: Ready to start")
                && text.contains("Keep, Skip/Inner"),
            "{text}"
        );
        assert!(
            text.contains("There is no folder \"9\"")
                && text.contains("Please type a full path"),
            "{text}"
        );

        std::thread::scope(|t| {
            let (_keep, paper, io) = io();
            let e = &env;
            let run = t.spawn(move || super::run(&["--headless"], e, &io));
            let _end = Stop(e);
            paper.wait("Everything is up to date");
            let there = |p: &str| e.folder.join(p).exists();
            assert!(
                there("Keep/a0.txt")
                    && there("Skip/Inner/b.txt")
                    && !there("Skip/no.txt")
                    && !there("loose.txt")
            );
            assert!(paper.text().contains("Downloaded: Keep/a0.txt"));
            let (code, text) = go(e, &["status"], &[]);
            assert!(
                code == 0
                    && text.contains("Everything is up to date")
                    && text.contains("test@example.com")
                    && text.contains("both ways"),
                "{text}"
            );
            let (code, text) = go(e, &["status", "--json"], &[]);
            assert!(
                code == 0 && text.contains("\"state\": \"idle\""),
                "{text}"
            );
            // one at a time
            for c in ["--headless", "setup", "logout"] {
                assert!(
                    go(e, &[c], &[]).1.contains("GoSync is running"),
                    "{c}"
                );
            }

            let (_, text) = go(e, &["folders"], &[]);
            assert!(
                text.contains("[x] Keep")
                    && text.contains("[-] Skip")
                    && text.contains("[x] Skip/Inner"),
                "{text}"
            );
            assert_eq!(go(e, &["folders", "add", "Nope"], &[]).0, 1);
            assert_eq!(go(e, &["folders", "add", "Skip"], &[]).0, 0);
            until("the added folder", || there("Skip/no.txt"));
            until("the saved choice", || e.load_settings().included.len() == 2);

            // limits, from the terminal
            let (_, text) = go(e, &["limit"], &[]);
            assert!(text.contains("Download limit: No limit"), "{text}");
            assert!(text.contains("same time: 4"), "{text}");
            assert_eq!(go(e, &["limit", "down", "2.5M"], &[]).0, 0);
            assert_eq!(go(e, &["limit", "up", "300K"], &[]).0, 0);
            assert_eq!(go(e, &["limit", "files", "10"], &[]).0, 0);
            for bad in [["up", "5"], ["files", "0"], ["files", "11"]] {
                assert_eq!(go(e, &["limit", bad[0], bad[1]], &[]).0, 1);
            }
            let (_, text) = go(e, &["limit"], &[]);
            assert!(text.contains("Download limit: 2.5 MB/s"), "{text}");
            until("the saved limits", || {
                let s = e.load_settings();
                (s.lanes, s.limit_down, s.limit_up) == (10, 2_500_000, 300_000)
            });

            // a new file goes up by itself
            std::fs::write(e.folder.join("Keep/typed.txt"), "typed").unwrap();
            until("the new file on Drive", || {
                s.drive.d().tree().contains_key("Keep/typed.txt")
            });

            // a large deletion waits, and says so
            std::fs::remove_dir_all(e.folder.join("Keep")).unwrap();
            go(e, &["sync"], &[]);
            until("the question", || go(e, &["status"], &[]).0 == 1);
            assert!(go(e, &["status"], &[])
                .1
                .contains("Run: gosync deletions"));
            assert!(go(e, &["deletions"], &[])
                .1
                .contains("gone from this computer: Keep/a0.txt"));
            assert_eq!(go(e, &["deletions", "restore"], &[]).0, 0);
            until("the files", || {
                there("Keep/a14.txt") && go(e, &["status"], &[]).0 == 0
            });
            assert_eq!(go(e, &["deletions", "allow"], &[]).0, 1);
            assert!(go(e, &["log"], &[]).1.contains("Downloaded: Keep/"));

            go(e, &["pause"], &[]);
            assert!(go(e, &["status"], &[]).1.contains("Paused"));
            go(e, &["resume"], &[]);
            until("going on", || {
                go(e, &["status"], &[]).1.contains("up to date")
            });

            // Google ends the sign-in; a new one is picked up without a restart
            s.state.lock().unwrap().revoked = true;
            until("signed out", || {
                go(e, &["sync"], &[]);
                std::thread::sleep(Duration::from_millis(50));
                go(e, &["status"], &[]).1.contains("gosync login")
            });
            {
                let mut st = s.state.lock().unwrap();
                st.revoked = false;
                st.token_uses = u32::MAX;
            }
            assert_eq!(sign_in(&s, e, &["login"]).0, 0);
            until("back", || go(e, &["status"], &[]).1.contains("up to date"));

            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(e.data.join("control"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
            assert_eq!(go(e, &["stop"], &[]).0, 0);
            assert_eq!(run.join().unwrap(), 0);
        });
        assert_eq!(go(&env, &["status"], &[]).0, NOT_RUNNING);
        assert_eq!(go(&env, &["logout"], &[]).0, 0);
        assert!(
            env.load_account().is_none()
                && s.state.lock().unwrap().revoked
                && env.folder.join("Keep/a0.txt").exists()
        );
    }
}
