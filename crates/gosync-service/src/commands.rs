// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `gosync` in a terminal: a front end that asks gosyncd to do things.

use crate::account::{free_space, read_key};
use crate::autostart;
use crate::cloud::Cloud;
use crate::control::{Choices, Status};
use crate::daemon::NO_APP;
use crate::files::{Far, Outcome};
use crate::link::{call, call_with, stop_old, Link};
use crate::place::{meaning, Place};
use crate::questions::{self, Answers, Choice, Step, FILES, WAYS};
use crate::settings::{Env, Settings};
use crate::to_send::ToSend;
use crate::tree::{pick, Chosen};
use crate::words::{count, size};
use crate::worker::{FolderRow, Question};
use gosync_core::Picks;
use serde_json::{json, Value};
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Mutex;
use std::time::{Duration, Instant};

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
    fn choose<T: Copy>(
        &self,
        all: &[Choice<T>],
        cloud: Cloud,
    ) -> Result<Option<T>, String> {
        let names: Vec<_> = all.iter().map(|c| cloud.say(c.1)).collect();
        let wide = names.iter().map(String::len).max().unwrap_or(0);
        for (i, (name, c)) in names.iter().zip(all).enumerate() {
            let about = cloud.say(c.2);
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
    // Needs no gosyncd, and starts none.
    if words == ["--version"] || words == ["-V"] {
        println!("gosync {}", crate::VERSION);
        return Some(0);
    }
    let drive = words.len() > 1 && which(words[0]).is_some();
    if words.first().is_none_or(|w| w.starts_with('-'))
        && !words.contains(&"--headless")
        && !drive
    {
        return None;
    }
    Some(run(&words, &Env::real(), &Io::terminal()))
}

/// The drive that an option is for.
fn which(option: &str) -> Option<Cloud> {
    match option {
        "--google" => Some(Cloud::Google),
        "--onedrive" => Some(Cloud::OneDrive),
        _ => None,
    }
}

/// How to say which drive is meant.
fn option(cloud: Cloud) -> &'static str {
    match cloud {
        Cloud::Google => "--google",
        Cloud::OneDrive => "--onedrive",
    }
}

/// A drive that somebody is signed in to, and how it is.
struct Used {
    env: Env,
    status: Status,
}

/// The drives in use. gosyncd runs already.
fn used(env: &Env) -> Vec<Used> {
    [Cloud::Google, Cloud::OneDrive]
        .into_iter()
        .filter_map(|c| {
            let env = env.of(c);
            let v = call(&env, &["status"]).ok()?;
            let status: Status = serde_json::from_value(v).ok()?;
            (!status.account.is_empty()).then_some(Used { env, status })
        })
        .collect()
}

/// Commands that make sense for both drives at once.
fn for_both(words: &[&str]) -> bool {
    matches!(
        words,
        ["start" | "stop" | "pause" | "resume"]
            | ["sync" | "log", ..]
            | ["folders" | "limit" | "deletions" | "on-demand"]
            | ["free", "--unused" | "--auto"]
    )
}

/// The drive that these paths belong to. None: to neither.
fn owner<'a>(
    all: &'a [Used],
    paths: &[&str],
) -> Result<Option<&'a Used>, String> {
    let mut found: Option<&Used> = None;
    for p in paths.iter().filter(|p| !p.starts_with("--")) {
        let p = full(p)?;
        let of = all.iter().find(|u| {
            let f = &u.status.folder;
            let real = f.canonicalize();
            p.starts_with(f) || real.is_ok_and(|f| p.starts_with(f))
        });
        let Some(of) = of else { continue };
        if found.is_some_and(|f| f.env.cloud != of.env.cloud) {
            return Err("these are in the folders of two drives. Please do \
                one after the other"
                .into());
        }
        found = Some(of)
    }
    Ok(found)
}

/// Finds out which drive a command is for, and carries it out there.
fn run(words: &[&str], env: &Env, io: &Io) -> i32 {
    let env = &env.of(Cloud::Google);
    let (said, words) = match words {
        [o, rest @ ..] if which(o).is_some() && !rest.is_empty() => {
            (which(o), rest)
        }
        ["login", o] if which(o).is_some() => (which(o), &words[..1]),
        _ => (None, words),
    };
    // Those are about gosyncd itself, or only about Google.
    if matches!(
        words,
        ["--headless", ..]
            | ["--demo", ..]
            | ["quit" | "autostart", ..]
            | ["login", "--key", _]
    ) || !is_known(words)
    {
        return carry_out(words, env, io);
    }
    if let Err(e) = wake(env) {
        io.say(&format!("gosync: {e}"));
        return if words[0] == "status" { NOT_RUNNING } else { 1 };
    }
    let fail = |e: &str| {
        io.say(&format!("gosync: {e}"));
        1
    };
    if let Some(c) = said {
        let env = env.of(c);
        if c == Cloud::OneDrive && Link::open(&env).is_err() {
            return fail(NO_APP);
        }
        return carry_out(words, &env, io);
    }
    let all = used(env);
    if words == ["login"] {
        // Whoever was signed out means that one.
        let out = all.iter().find(|u| u.status.state == "signed-out");
        return carry_out(words, out.map_or(env, |u| &u.env), io);
    }
    let [first, second] = &all[..] else {
        let env = all.first().map_or(env, |u| &u.env);
        return carry_out(words, env, io);
    };
    match words {
        ["status"] => return both(&all, io),
        ["status", "--watch"] => return watch_both(&all, io),
        ["status", "--json"] => {
            // As it always was, with the second drive inside the first.
            let mut v = json!(first.status);
            v["also"] = json!([second.status]);
            io.say(&serde_json::to_string_pretty(&v).unwrap_or_default());
            return all.iter().any(|u| u.status.needs_you) as i32;
        }
        _ if for_both(words) => {
            let mut code = 0;
            for (i, u) in all.iter().enumerate() {
                io.say(&head(u.env.cloud, i));
                code = code.max(carry_out(words, &u.env, io))
            }
            return code;
        }
        ["setup"] => {
            // The one that waits for it.
            let mut new = all.iter().filter(|u| !u.status.ready);
            if let (Some(u), None) = (new.next(), new.next()) {
                return carry_out(words, &u.env, io);
            }
        }
        ["fetch" | "keep" | "free" | "delete", paths @ ..]
            if !paths.contains(&"--auto") =>
        {
            return match owner(&all, paths) {
                // Neither: then it says so.
                Ok(u) => carry_out(words, &u.unwrap_or(first).env, io),
                Err(e) => fail(&e),
            };
        }
        _ => {}
    }
    let all: String = all
        .iter()
        .map(|u| {
            format!("\n  gosync {} {}", option(u.env.cloud), words.join(" "))
        })
        .collect();
    fail(&format!(
        "you use Google Drive and OneDrive. Please say which one:{all}"
    ))
}

/// The name of a drive above what is said about it.
fn head(cloud: Cloud, i: usize) -> String {
    let name = cloud.name();
    let space = if i == 0 { "" } else { "\n" };
    format!("{space}{name}\n{}", "-".repeat(name.len()))
}

/// Prints the state of both drives.
fn both(all: &[Used], io: &Io) -> i32 {
    let mut code = 0;
    for (i, u) in all.iter().enumerate() {
        io.say(&head(u.env.cloud, i));
        code = code.max(show(&u.status, io))
    }
    io.say(&format!("\n{}", version(&all[0].status.version)));
    code
}

/// `gosync status --watch` with two drives: both again when one has news.
fn watch_both(all: &[Used], io: &Io) -> i32 {
    let (send, news) = channel();
    for (i, u) in all.iter().enumerate() {
        let (env, send) = (u.env.clone(), send.clone());
        std::thread::spawn(move || {
            let e = listen(&env, |s| send.send((i, Ok(s))).is_ok());
            let _ = send.send((i, Err(e)));
        });
    }
    drop(send);
    let mut now: Vec<Used> = all
        .iter()
        .map(|u| Used {
            env: u.env.clone(),
            status: Status::default(),
        })
        .collect();
    let mut heard = vec![false; all.len()];
    for (i, s) in news {
        match s {
            Ok(s) => (now[i].status, heard[i]) = (s, true),
            Err(e) => {
                io.say(&ended(&e));
                break;
            }
        }
        if heard.iter().all(|h| *h) {
            clear(io);
            both(&now, io);
        }
    }
    NOT_RUNNING
}

fn is_known(words: &[&str]) -> bool {
    matches!(
        words,
        ["login"]
            | ["login", "--key", _]
            | ["setup" | "logout" | "start" | "stop" | "pause" | "resume"]
            | ["sync" | "log" | "autostart" | "limit" | "deletions", ..]
            | ["folders" | "status" | "on-demand", ..]
            | ["fetch" | "keep" | "free" | "delete", ..]
    )
}

/// Finds the function for a command and turns its result into an exit code.
/// `env` is the one of the drive that it is for.
fn carry_out(words: &[&str], env: &Env, io: &Io) -> i32 {
    let known = is_known(words);
    // gosyncd knows everything, so it has to be there before it is asked.
    if known {
        if let Err(e) = wake(env) {
            io.say(&format!("gosync: {e}"));
            return if words[0] == "status" { NOT_RUNNING } else { 1 };
        }
    }
    let result = match words {
        ["--headless"] => stay(env, io, false),
        #[cfg(any(test, feature = "pretend", debug_assertions))]
        ["--headless", "--demo"] | ["--demo", "--headless"] => {
            stay(env, io, true)
        }
        ["login"] => login(env, io, Value::Null),
        // The file is looked for here: gosyncd is in another folder.
        ["login", "--key", key] => {
            read_key(key).and_then(|k| login(env, io, json!(k)))
        }
        ["quit"] => quit(env, io),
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
        ["status", "--watch"] => return watch(env, io),
        ["free", "--unused"] => return on_files(env, io, "unused", &[]),
        ["free", "--auto"] => ask(env, io, &["free-after"]),
        ["free", "--auto", n] => ask(env, io, &["free-after", n]),
        ["delete", "--remote", "--yes", paths @ ..] => {
            return on_files(env, io, "delete", paths)
        }
        ["delete", "--remote", paths @ ..] => {
            match ask_to_delete(env, io, paths) {
                Ok(true) => return on_files(env, io, "delete", paths),
                Ok(false) => {
                    io.say("Nothing was deleted.");
                    return 1;
                }
                Err(e) => Err(e),
            }
        }
        ["delete", ..] => Err("this deletes online too, so please say it: \
            gosync delete --remote PATH\nOnly to make room on this \
            computer: gosync free PATH"
            .into()),
        ["keep", "--off", paths @ ..] => {
            return on_files(env, io, "unkeep", paths)
        }
        [how @ ("fetch" | "keep" | "free"), paths @ ..] => {
            return on_files(env, io, how, paths)
        }
        ["status", ..] => Err("please run: gosync --help".into()),
        _ if known => ask(env, io, words),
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
            "GoSync is not running.".into()
        }
        io::ErrorKind::Unsupported => format!(
            "An older GoSync is still running, but {} is installed. To use it, \
                run: gosync quit && gosync status",
            crate::VERSION
        ),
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

/// `gosync fetch`, `keep` and `free`. The exit code tells scripts whether all of
/// it was done.
fn on_files(env: &Env, io: &Io, how: &str, paths: &[&str]) -> i32 {
    let go = || -> Result<Outcome, String> {
        let paths: Vec<PathBuf> =
            paths.iter().map(|p| full(p)).collect::<Result<_, _>>()?;
        let lost = |e: io::Error| unreachable(&e);
        let mut l = Link::open(env).map_err(lost)?;
        l.patient().map_err(lost)?;
        l.ask(&["files", how], json!({ "paths": paths }))
            .map_err(lost)?;
        let (shows, mut shown) = (io::stdout().is_terminal(), false);
        loop {
            let mut v = l.next().map_err(lost)?;
            if let Ok(f) = serde_json::from_value::<Far>(v["far"].take()) {
                if shows && f.of > 0 {
                    print!(
                        "\r\x1b[K{} of {}, {} of {}",
                        f.files,
                        count(f.of, "file", "files"),
                        size(f.bytes),
                        size(f.of_bytes)
                    );
                    let _ = io::stdout().flush();
                    shown = true
                }
                continue;
            }
            if shown {
                print!("\r\x1b[K")
            }
            if let Some(e) = v["error"].as_str() {
                return Err(e.into());
            }
            return serde_json::from_value(v["done"].take())
                .map_err(|e| e.to_string());
        }
    };
    match go() {
        Ok(o) => {
            for (path, why) in &o.skipped {
                io.say(&format!("Not done: {path}: {why}"))
            }
            io.say(&o.text);
            !o.skipped.is_empty() as i32
        }
        Err(e) => {
            io.say(&format!("gosync: {e}"));
            1
        }
    }
}

/// A path from the terminal, without following it at the end.
fn full(path: &str) -> Result<PathBuf, String> {
    let p = std::path::Path::new(path);
    let bad = |e: io::Error| format!("{path}: {e}");
    match (p.parent(), p.file_name()) {
        (Some(up), Some(name)) => {
            let up = if up.as_os_str().is_empty() {
                std::path::Path::new(".")
            } else {
                up
            };
            match up.canonicalize() {
                Ok(up) => Ok(up.join(name)),
                // gosyncd knows better what is wrong with it.
                Err(_) if p.is_absolute() => Ok(p.into()),
                Err(e) => Err(bad(e)),
            }
        }
        _ => p.canonicalize().map_err(bad),
    }
}

/// `gosync status`
fn status(env: &Env, io: &Io) -> i32 {
    match call(env, &["status"]).and_then(|v| Ok(serde_json::from_value(v)?)) {
        Ok(s) => {
            let s: Status = s;
            let code = show(&s, io);
            io.say(&version(&s.version));
            code
        }
        Err(e) => {
            io.say(&unreachable(&e));
            NOT_RUNNING
        }
    }
}

/// `gosync status --watch`: gosyncd tells when something changes.
fn watch(env: &Env, io: &Io) -> i32 {
    let e = listen(env, |s| {
        clear(io);
        show(&s, io);
        io.say(&version(&s.version));
        true
    });
    io.say(&ended(&e));
    NOT_RUNNING
}

/// Hears each new state, until gosyncd ends or `news` has had enough.
fn listen(env: &Env, mut news: impl FnMut(Status) -> bool) -> io::Error {
    let mut go = || -> io::Result<()> {
        let mut l = Link::open(env)?;
        l.patient()?;
        l.ask(&["watch"], Value::Null)?;
        while news(serde_json::from_value(l.next()?["status"].take())?) {}
        Ok(())
    };
    go().err().unwrap_or(io::ErrorKind::UnexpectedEof.into())
}

/// Why there is no more news.
fn ended(e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::UnexpectedEof => "GoSync has ended.".into(),
        _ => unreachable(e),
    }
}

/// An empty screen, if it is one.
fn clear(io: &Io) {
    if io::stdout().is_terminal() {
        io.say("\x1b[H\x1b[2J")
    }
}

/// Prints the state, without the version. The result is the exit code.
fn show(s: &Status, io: &Io) -> i32 {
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
        io.say(&format!("  {}  {}{how}", a.what, a.path));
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
    if !s.account.is_empty() {
        io.say(&format!(
            "\n{}   {}   {}",
            s.account,
            s.folder.display(),
            match (s.two_way, s.on_demand) {
                (true, false) => "both ways",
                (false, false) => "download only",
                (true, true) => "both ways, files on demand",
                (false, true) => "download only, files on demand",
            }
        ));
    }
    if !s.on_demand_ends.is_empty() {
        io.say(&s.on_demand_ends)
    }
    match (s.drive_used, s.drive_limit) {
        (Some(used), Some(limit)) => io.say(&format!(
            "{}: {} of {} used",
            s.cloud.say("Drive storage"),
            size(used),
            size(limit)
        )),
        (Some(used), None) => {
            let what = s.cloud.say("Drive storage");
            io.say(&format!("{what}: {} used", size(used)))
        }
        _ => {}
    }
    s.needs_you as i32
}

/// Which GoSync is running. After an update, the old one goes on until it is
/// ended. `status` starts the new one, and unlike `start` it does not turn on a
/// sync that the user has stopped.
pub fn version(running: &str) -> String {
    let here = crate::VERSION;
    if running == here {
        return format!("GoSync {here}");
    }
    format!(
        "GoSync {running} is running, but {here} is installed. To use it, run: \
            gosync quit && gosync status"
    )
}

/// Starts gosyncd, unless GoSync is running. It lives on when the terminal is
/// closed.
pub fn wake(env: &Env) -> Result<(), String> {
    let gone = |e: &io::Error| {
        use io::ErrorKind::{ConnectionRefused, NotFound};
        [NotFound, ConnectionRefused].contains(&e.kind())
    };
    match Link::open(env) {
        Ok(_) => return Ok(()),
        Err(e) if gone(&e) => {}
        Err(e) => return Err(unreachable(&e)),
    }
    let up = |most: u64| {
        let begin = Instant::now();
        while begin.elapsed() < Duration::from_secs(most) {
            if Link::open(env).is_ok() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50))
        }
        false
    };
    // Where systemd can do it, it does it always, so it knows about it.
    if autostart::start() && up(5) {
        return Ok(());
    }
    let program = autostart::gosyncd();
    let log = env.data.join("gosyncd.log");
    let failed = |e: io::Error| format!("{}: {e}", program.display());
    let out = env
        .private_file("gosyncd.log")
        .map_err(|e| format!("{}: {e}", log.display()))?;
    let mut child = Command::new(&program)
        .arg("--detach")
        .stdin(Stdio::null())
        .stdout(out.try_clone().map_err(failed)?)
        .stderr(out)
        .spawn()
        .map_err(failed)?;
    let begin = Instant::now();
    while begin.elapsed() < Duration::from_secs(10) {
        if Link::open(env).is_ok() {
            return Ok(());
        }
        if let Ok(Some(_)) = child.try_wait() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50))
    }
    Err(format!("gosyncd did not start. See {}", log.display()))
}

/// `gosync quit`
fn quit(env: &Env, io: &Io) -> Result<(), String> {
    end(env)?;
    io.say("GoSync has ended.");
    Ok(())
}

/// Ends gosyncd, and waits until it has, so that another can start at once.
pub fn end(env: &Env) -> Result<(), String> {
    let env = &env.of(Cloud::Google); // it holds the lock for both
    match call(env, &["quit"]) {
        Err(e) if e.kind() == io::ErrorKind::Unsupported => stop_old(env),
        r => r.map(|_| ()),
    }
    .map_err(|e| unreachable(&e))?;
    let begin = Instant::now();
    while begin.elapsed() < Duration::from_secs(60) {
        // The socket goes first, and the lock when everything is closed.
        if matches!(env.lock(), Ok(Some(_))) && Link::open(env).is_err() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50))
    }
    Err("it has not ended yet, after a minute".into())
}

/// `gosync login`: signs in with a browser that may be on another computer.
/// `how`: see `Daemon::login`.
fn login(env: &Env, io: &Io, how: Value) -> Result<(), String> {
    let lost = |e: io::Error| unreachable(&e);
    let mut l = Link::open(env).map_err(lost)?;
    l.ask(&["login"], how).map_err(lost)?;
    let mut to = l.patient().map_err(lost)?;
    // The news come in on a thread, while this one passes on what the user
    // types.
    let (send, news) = channel();
    std::thread::spawn(move || loop {
        let v = l.next();
        let last = v.is_err();
        if send.send(v).is_err() || last {
            break;
        }
    });
    let who = loop {
        for text in io.input.try_iter() {
            let _ = writeln!(to, "{}", json!({"typed": text}));
        }
        let v = match news.recv_timeout(Duration::from_millis(50)) {
            Ok(v) => v.map_err(|e| unreachable(&e))?,
            Err(_) => continue,
        };
        if let Some(url) = v["link"].as_str() {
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
        } else if let Some(why) = v["refused"].as_str() {
            io.say(&format!("{why}\n"))
        } else if let Some(page) = v["enable"].as_str() {
            io.say(&format!(
                "You are signed in, but your key may not use Google Drive \
                        yet. Open this page and press \"Enable\":\n\n{page}\n\n\
                        GoSync goes on by itself after that."
            ))
        } else if let Some(e) = v["error"].as_str() {
            return Err(e.into());
        } else {
            break v["done"].clone();
        }
    };
    // The link above fills half the screen: this has to stand out.
    io.say(&format!(
        "\n\nSigned in as {}\n\n",
        who["email"].as_str().unwrap_or_default()
    ));
    io.say(if who["ready"] == true {
        "GoSync goes on in the background. See what it does with: gosync \
                status"
    } else {
        "Now choose what to sync: gosync setup"
    });
    Ok(())
}

/// Waits until gosyncd has read the Drive.
fn choices(env: &Env) -> Result<Choices, String> {
    loop {
        let v = call(env, &["choices"]).map_err(|e| unreachable(&e))?;
        if v["error"].is_string() {
            return Err(if v["error"] == "Nobody is signed in." {
                "please sign in first: gosync login".into()
            } else {
                v["error"].as_str().unwrap_or_default().into()
            });
        }
        let c: Choices =
            serde_json::from_value(v).map_err(|e| e.to_string())?;
        if !c.rows.is_empty() {
            return Ok(c);
        }
        if !c.trouble.is_empty() {
            return Err(c.trouble);
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// `gosync setup`: asks the same questions as the window does before the first
/// sync.
fn setup(env: &Env, io: &Io) -> Result<(), String> {
    let status = call(env, &["status"]).map_err(|e| unreachable(&e))?;
    let email = status["account"].as_str().unwrap_or_default();
    if email.is_empty() {
        return Err("please sign in first: gosync login".into());
    }
    io.say(&format!(
        "{NO_WARRANTY}\n\n\nSigned in as {email}\n\n\n\
            Reading the list of your files. This can take a minute for a \
            large Drive.\n",
    ));
    let Choices {
        cloud,
        again,
        folder,
        rows,
        ..
    } = choices(env)?;
    let mut s = Settings {
        folder,
        ..Default::default()
    };

    let mut picks = Picks::default();
    if s.folder.as_os_str().is_empty() {
        s.folder = env.folder.clone()
    }
    let mut a = Answers::default();
    let mut place = Place::default();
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
            cloud.say(step.question())
        ));
        let answered = match step {
            Step::Way => io.choose(WAYS, cloud)?.map(|v| a.two_way = Some(v)),
            Step::Files => {
                let answer = io.choose(FILES, cloud)?;
                if answer == Some(true) {
                    if let Err(why) = crate::worker::can_show() {
                        io.say(&format!("\n{why}"));
                        continue;
                    }
                }
                answer.map(|v| a.on_demand = Some(v))
            }
            Step::Folders => {
                ask_folders(io, &rows)?.map(|chosen| picks = chosen)
            }
            Step::Place => {
                let two_way = a.two_way == Some(true);
                ask_place(env, io, &s.folder, two_way, email, cloud)?.map(|p| {
                    a.taken = p.taken;
                    a.keep = p.taken.then_some(two_way);
                    s.folder = p.folder.clone();
                    place = p
                })
            }
            Step::Edited => io
                .choose(&questions::edited(), cloud)?
                .map(|v| a.edited = Some(v)),
            Step::DeletedHere => io
                .choose(&questions::deleted_here(), cloud)?
                .map(|v| a.deleted_here = Some(v)),
            Step::DeletedOnDrive => io
                .choose(
                    &questions::deleted_on_drive(a.two_way == Some(true)),
                    cloud,
                )?
                .map(|v| a.deleted_on_drive = Some(v)),
            Step::Summary => {
                steps.pop(); // the summary itself
                let chosen = Chosen::new(&rows, &picks);
                for (n, q) in steps.iter().enumerate() {
                    let text = match q {
                        Step::Folders => chosen.names(&rows),
                        Step::Place if place.taken => format!(
                            "{} (already has {})",
                            s.folder.display(),
                            place.number()
                        ),
                        Step::Place => s.folder.display().to_string(),
                        other => cloud.say(&a.told(*other)),
                    };
                    io.say(&format!(
                        "  {}) {:20} {text}",
                        n + 1,
                        cloud.say(q.short())
                    ))
                }
                let (need, free) = (chosen.total(), free_space(&s.folder));
                io.say(&questions::room(need, free, a.demand(), cloud));
                // Better to say it now than to stop half way.
                let fits = again || a.demand() || questions::fits(need, free);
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
    (s.two_way, s.rules, s.on_demand) = (two_way, rules, a.on_demand);
    (s.excluded, s.included) = (picks.off, picks.on);
    let mut with = json!(s);
    with["keep"] = json!(a.keeps());
    let v = call_with(env, &["begin"], with).map_err(|e| unreachable(&e))?;
    if let Some(e) = v["error"].as_str() {
        return Err(e.into());
    }
    let two_way = ask_to_send(env, io, &v["to_send"], cloud)?;
    if !two_way {
        io.say("Nothing is sent. It stays with \"Download only\".")
    }
    io.say(
        "\nSaved. GoSync syncs in the background now, and you can close this \
            window.\n  gosync status --watch    see what it does\n  gosync \
            stop              stop it",
    );
    if let Some(text) = v.as_str() {
        io.say(&format!("\n{text}"))
    }
    Ok(())
}

/// Shows what would be sent, and asks. False: the user does not want that.
fn ask_to_send(
    env: &Env,
    io: &Io,
    v: &Value,
    cloud: Cloud,
) -> Result<bool, String> {
    let mut v = v.clone();
    while !v.is_null() {
        let q: ToSend = serde_json::from_value(v).map_err(|e| e.to_string())?;
        if !q.trouble.is_empty() {
            io.say(&format!("\nChanges here cannot be listed: {}", q.trouble));
            tell(env, &["keep"], Value::Null)?;
            return Ok(false);
        }
        io.say(if q.changed {
            "\nSomething has changed since then. Now it is:"
        } else {
            "\nThese changes were made here while it only downloaded:"
        });
        for l in &q.lines {
            let deep = if l.what.is_some() { "  " } else { "      " };
            let (text, note) = (cloud.say(&l.text), cloud.say(&l.note));
            io.say(format!("{deep}{text:24} {note}").trim_end())
        }
        let yes = loop {
            let text =
                cloud.say("Send them to Drive now? [y/N, or \"show\"]\n> ");
            // Whoever just presses Enter sends nothing. The same without an
            // answer at all.
            let answer = io.ask(&text).unwrap_or_default().to_lowercase();
            if answer == "show" {
                for (what, path) in &q.paths {
                    io.say(&format!("  {what}: {path}"))
                }
                if q.more > 0 {
                    io.say(&format!("  and {} more", q.more))
                }
                continue;
            }
            break matches!(answer.as_str(), "y" | "yes");
        };
        if !yes {
            tell(env, &["keep"], Value::Null)?;
            return Ok(false);
        }
        v = tell(env, &["send"], json!({ "seen": q.seen }))?["to_send"].take();
    }
    Ok(true)
}

/// Says what would be deleted. Only a clear yes counts.
fn ask_to_delete(env: &Env, io: &Io, paths: &[&str]) -> Result<bool, String> {
    let paths: Vec<PathBuf> =
        paths.iter().map(|p| full(p)).collect::<Result<_, _>>()?;
    let with = json!({ "paths": paths });
    let v = tell(env, &["files", "ask-delete"], with)?;
    let q: Question = serde_json::from_value(v).map_err(|e| e.to_string())?;
    for n in &q.names {
        io.say(&format!("  {n}"))
    }
    let text = format!(
        "{}, {} ({})? {} [y/N]\n> ",
        q.cloud.say("Delete this here and on Google Drive"),
        count(q.files, "file", "files"),
        size(q.bytes),
        q.cloud.say("It goes to Drive's trash.")
    );
    let answer = io.ask(&text).unwrap_or_default().to_lowercase();
    Ok(matches!(answer.as_str(), "y" | "yes"))
}

/// An order to gosyncd, with its answer.
fn tell(env: &Env, words: &[&str], with: Value) -> Result<Value, String> {
    let v = call_with(env, words, with).map_err(|e| unreachable(&e))?;
    match v["error"].as_str() {
        Some(e) => Err(e.into()),
        None => Ok(v),
    }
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

/// The folder on this computer, and what is in it. None: back.
fn ask_place(
    env: &Env,
    io: &Io,
    now: &Path,
    two_way: bool,
    email: &str,
    cloud: Cloud,
) -> Result<Option<Place>, String> {
    let mut usual = now.to_path_buf();
    loop {
        let t = io.ask(&format!(
            "Press Enter for {}, or type another folder:\n> ",
            usual.display()
        ))?;
        let to = match t.strip_prefix("~/") {
            _ if t.is_empty() => usual.clone(),
            _ if is_back(&t) => return Ok(None),
            Some(rest) => dirs::home_dir().unwrap_or_default().join(rest),
            None => PathBuf::from(&t),
        };
        if !to.is_absolute() {
            io.say("Please type a full path, starting with / or ~/");
            continue;
        }
        let v = call_with(env, &["place"], json!({ "folder": to }))
            .map_err(|e| unreachable(&e))?;
        if let Some(e) = v["error"].as_str() {
            return Err(e.into());
        }
        let p: Place = serde_json::from_value(v).map_err(|e| e.to_string())?;
        if !p.trouble.is_empty() {
            io.say(&p.trouble);
            continue;
        }
        if !p.taken {
            return Ok(Some(p));
        }
        io.say(&format!(
            "\n{} already has {}.\n{}\n\n  1) Use this folder     keep its \
                files and sync them\n  2) Use another folder  {}, or type one",
            to.display(),
            p.holds(),
            meaning(two_way, email, cloud),
            p.other.display()
        ));
        // Enter chooses nothing: neither answer is harmless for everybody.
        loop {
            match io.ask("> ")?.as_str() {
                "1" => return Ok(Some(p)),
                "2" => break,
                t if is_back(t) => return Ok(None),
                _ => io.say("Please type 1 or 2."),
            }
        }
        usual = p.other
    }
}

/// `gosync --headless`: the same as gosyncd, but in this terminal.
fn stay(env: &Env, io: &Io, demo: bool) -> Result<(), String> {
    crate::daemon::run(env, demo, &AtomicBool::new(false), |l| io.say(l))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::Transfer;
    use crate::server::{pairs, Server};
    use crate::server_onedrive as microsoft;
    use crate::settings::SignedIn;
    use crate::worker::Row;
    use gosync_core::Action;
    use std::sync::mpsc::Sender;
    use std::sync::Arc;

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

    #[test]
    fn the_storage_is_shown_as_far_as_it_is_known() {
        let shown = |drive_used, drive_limit| {
            let (_keep, paper, io) = io();
            let s = Status {
                drive_used,
                drive_limit,
                ..Status::default()
            };
            show(&s, &io);
            paper.text()
        };
        let (tb, all) = (1_200_000_000_000, 5_500_000_000_000);
        assert!(shown(Some(tb), Some(all))
            .contains("\nDrive storage: 1.2 TB of 5.5 TB used\n"));
        // an account without a limit
        assert!(
            shown(Some(tb), None).contains("\nDrive storage: 1.2 TB used\n")
        );
        // before Google has answered
        assert!(!shown(None, None).contains("storage"));
    }

    #[test]
    fn each_transfer_says_which_way_it_goes() {
        let (_keep, paper, io) = io();
        let one = |a: Action, path: &str, moved| Transfer {
            what: Row::new(&a, 0, Default::default()).doing().into(),
            path: path.into(),
            moved,
            size: 8_000_000,
        };
        let down = Action::Download {
            id: "1".into(),
            path: "in.jpg".into(),
        };
        let up = Action::UploadNew {
            path: "out.jpg".into(),
        };
        let s = Status {
            active: vec![
                one(down, "in.jpg", 3_100_000),
                one(up, "out.jpg", 8_000_000),
            ],
            ..Status::default()
        };
        show(&s, &io);
        let text = paper.text();
        for line in [
            "\n  Downloading  in.jpg   3.1 MB of 8.0 MB\n",
            "\n  Uploading  out.jpg   checking\n",
        ] {
            assert!(text.contains(line), "{text}");
        }
    }

    /// GoSync up to 1.0.0-alpha.2 waited for the question, and did not greet.
    #[test]
    fn a_gosync_from_before_gosyncd_is_noticed_and_ended() {
        use std::io::{BufRead, BufReader};
        let dir = tempfile::tempdir().unwrap();
        let env = Env {
            config: dir.path().join("config"),
            data: dir.path().join("data"),
            folder: dir.path().join("Google Drive"),
            ..Env::real()
        };
        let lock = env.lock().unwrap().expect("nobody holds the lock");
        let at = crate::link::socket(&env);
        let door = std::os::unix::net::UnixListener::bind(&at).unwrap();
        let old = std::thread::spawn(move || {
            for s in door.incoming().flatten() {
                s.set_read_timeout(Some(Duration::from_millis(200)))
                    .unwrap();
                let mut line = String::new();
                if BufReader::new(&s).read_line(&mut line).is_err() {
                    continue;
                }
                assert_eq!(line, "[\"stop\"]\n");
                write!(&s, "\"GoSync stops.\"").unwrap();
                break;
            }
            // it finishes what it is doing
            std::thread::sleep(Duration::from_millis(300));
            std::fs::remove_file(at).unwrap();
            drop(lock);
        });
        for c in [&["status"][..], &["start"], &["status", "--json"]] {
            let (code, text) = go(&env, c, &[]);
            assert!(
                code != 0 && text.contains("An older GoSync is still running"),
                "{c:?}: {text}"
            );
        }
        let (code, text) = go(&env, &["quit"], &[]);
        assert!(code == 0 && text.contains("has ended"), "{text}");
        // it has really ended by now
        assert!(old.is_finished());
        old.join().unwrap();
        assert!(env.lock().unwrap().is_some());
    }

    #[test]
    fn an_old_gosyncd_after_an_update_is_noticed() {
        let shown = |version: &str| {
            let (_keep, paper, io) = io();
            let s = Status {
                version: version.into(),
                ..Status::default()
            };
            show(&s, &io);
            io.say(&super::version(&s.version));
            paper.text()
        };
        let same = shown(crate::VERSION);
        assert!(!same.contains("installed"), "{same}");
        let old = shown("0.9.0");
        assert!(
            old.contains("GoSync 0.9.0 is running")
                && old.contains(&format!("{} is installed", crate::VERSION))
                && old.contains("gosync quit && gosync status"),
            "{old}"
        );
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
            let _ = call(self.0, &["quit"]);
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
            cloud: Cloud::Google,
            google: s.endpoints(),
            microsoft: Default::default(),
            app: None,
            open: Arc::new(|_| panic!("there is no browser here")),
            open_in: Arc::new(|_, _| panic!("there is no browser here")),
            browsers: vec![],
            config: dir.path().join("config"),
            data: dir.path().join("data"),
            folder: dir.path().join("Google Drive"),
            downloads: None,
        };
        // not running, and there is no gosyncd next to the test
        assert_eq!(go(&env, &["status"], &[]).0, NOT_RUNNING);
        assert!(go(&env, &["quit"], &[]).1.contains("not running"));
        assert!(go(&env, &["start"], &[]).1.contains("gosyncd"));
        assert_eq!(go(&env, &["dance"], &[]).0, 2);

        std::thread::scope(|t| {
            let (_keep, paper, io) = io();
            let e = &env;
            let run = t.spawn(move || super::run(&["--headless"], e, &io));
            let _end = Stop(e);
            // it waits for the user, and says so
            paper.wait("Waiting for a sign-in");
            let (code, text) = go(e, &["status"], &[]);
            assert!(code == 1 && text.contains("gosync login"), "{text}");
            // The same version runs, so there is nothing to tell about it.
            assert!(!text.contains("installed"), "{text}");
            assert!(go(e, &["setup"], &[]).1.contains("gosync login"));
            assert!(go(e, &["start"], &[]).1.contains("gosync login"));
            let (code, text) = go(e, &["login"], &[]);
            assert!(code == 1 && text.contains("--key FILE"), "{text}");
            first_run(&s, e, dir.path());
            use_it(&s, e, &paper);
            // stopped, and asked to stay so after a restart
            assert_eq!(go(e, &["stop"], &[]).0, 0);
            assert_eq!(go(e, &["autostart", "off"], &[]).0, 0);
            assert_eq!(go(e, &["quit"], &[]).0, 0);
            // it has really ended by now
            assert_eq!(go(e, &["status"], &[]).0, NOT_RUNNING);
            drop(e.lock().unwrap().expect("nobody holds the lock"));
            assert_eq!(run.join().unwrap(), 0);
        });
        // what was chosen counts after a restart too
        std::thread::scope(|t| {
            let (_keep, paper, io) = io();
            let e = &env;
            let run = t.spawn(move || super::run(&["--headless"], e, &io));
            let _end = Stop(e);
            // it begins as it was left, and touches nothing
            paper.wait("Stopped");
            std::fs::write(e.folder.join("Keep/later.txt"), "later").unwrap();
            let (code, text) = go(e, &["status"], &[]);
            assert!(
                code == 0
                    && text.contains("Stopped\nAutostart is off. Run: gosync")
                    && text.contains("test@example.com"),
                "{text}"
            );
            // there is no list of folders now, and it says so
            for c in ["setup", "folders"] {
                assert!(go(e, &[c], &[]).1.contains("Run first: gosync start"));
            }
            assert!(!s.drive.d().tree().contains_key("Keep/later.txt"));
            assert!(go(e, &["autostart"], &[]).1.contains("autostart on"));
            assert!(go(e, &["start"], &[]).1.contains("syncs in the"));
            assert!(go(e, &["start"], &[]).1.contains("syncing already"));
            paper.wait("Everything is up to date");
            until("the later file on Drive", || {
                s.drive.d().tree().contains_key("Keep/later.txt")
            });
            on_demand(&s, e);
            assert_eq!(go(e, &["logout"], &[]).0, 0);
            paper.wait("Waiting for a sign-in");
            assert_eq!(go(e, &["logout"], &[]).0, 1);
            assert_eq!(go(e, &["quit"], &[]).0, 0);
            assert_eq!(run.join().unwrap(), 0);
        });
        assert!(
            env.load_account().is_none()
                && !env.load_settings().ready
                && s.state.lock().unwrap().revoked
                && env.folder.join("Keep/a0.txt").exists()
        );
    }

    /// Google Drive and OneDrive at the same time. Each has its own folder, and
    /// nothing of one ever gets to the other.
    #[test]
    fn both_drives_at_once() {
        let (g, o) = (Server::start(), microsoft::Server::start());
        g.drive.d().add("root", "from google.txt", "google");
        o.drive.d().add("root", "from microsoft.txt", "microsoft");
        let dir = tempfile::tempdir().unwrap();
        let env = Env {
            google: g.endpoints(),
            microsoft: o.endpoints(),
            app: Some(gosync_onedrive::AppId("x".into())),
            open: Arc::new(|_| panic!("there is no browser here")),
            config: dir.path().join("config"),
            data: dir.path().join("data"),
            folder: dir.path().join("Google Drive"),
            ..Env::real()
        };
        let second = env.of(Cloud::OneDrive);
        let key = gosync_google::ClientKey {
            id: "x".into(),
            secret: None,
        };
        env.save_key(&key).unwrap();
        // The same address at both.
        env.save_account(&SignedIn {
            account: gosync_google::Account {
                key,
                refresh_token: "refresh-1".into(),
            }
            .into(),
            email: "john@example.org".into(),
            name: "John Doe".into(),
        })
        .unwrap();
        env.save_settings(&Settings {
            folder: env.folder.clone(),
            two_way: true,
            ready: true,
            ..Default::default()
        })
        .unwrap();
        std::fs::create_dir(&env.folder).unwrap();
        let go = |words: &[&str], typed: &[&str]| go(&env, words, typed);
        let (e, two) = (&env, &second);
        let has = |p: &std::path::Path, name: &str| p.join(name).exists();
        std::thread::scope(|t| {
            let (_keep, paper, io) = io();
            let run = t.spawn(move || super::run(&["--headless"], e, &io));
            let _end = Stop(e);
            until("google", || has(&e.folder, "from google.txt"));
            // With one drive, nobody is asked which one.
            assert_eq!(go(&["limit", "files", "3"], &[]).0, 0);
            assert!(!go(&["status"], &[]).1.contains("Google Drive\n---"));

            // The second one comes, and the first goes on.
            let (send, paper2, io2) = super::tests::io();
            let login =
                t.spawn(move || super::run(&["login", "--onedrive"], e, &io2));
            let text = paper2.wait("press Enter.");
            let link = text.lines().find(|l| l.contains("/consent?"));
            let q = pairs(link.unwrap().split_once('?').unwrap().1);
            o.code("good", &q["code_challenge"], &q["redirect_uri"]);
            let (back, state) = (&q["redirect_uri"], &q["state"]);
            send.send(format!("{back}/?code=good&state={state}"))
                .unwrap();
            assert_eq!(login.join().unwrap(), 0, "{}", paper2.text());
            assert!(e.load_account().is_some());

            // Not into the folder of the other, in it or above it.
            let inside = e.folder.join("deep").display().to_string();
            let above = dir.path().display().to_string();
            let same = e.folder.display().to_string();
            let typed = [
                "1", "2", "all", &inside, &above, &same, "", "1", "1", "1",
                "save",
            ];
            let (code, text) = go(&["setup"], &typed);
            assert_eq!(code, 0, "{text}");
            assert_eq!(text.matches("is used for Google Drive").count(), 3);
            // Also if somebody does not ask first.
            let bad = Settings {
                folder: two.folder.join("../Google Drive/x"),
                ..Default::default()
            };
            for (of, folder) in [(e, &two.folder), (two, &bad.folder)] {
                let p = call_with(of, &["place"], json!({"folder": folder}))
                    .unwrap();
                assert!(p["trouble"].as_str().unwrap().contains("is used for"))
            }
            until("onedrive", || has(&two.folder, "from microsoft.txt"));

            // Each to its own.
            std::fs::write(e.folder.join("a.txt"), "a").unwrap();
            std::fs::write(two.folder.join("b.txt"), "b").unwrap();
            let there = |s: &gosync_core::pretend::Fake, n: &str| {
                s.d().tree().contains_key(n)
            };
            until("both are sent", || {
                there(&g.drive, "a.txt") && there(&o.drive, "b.txt")
            });
            assert!(!there(&g.drive, "b.txt") && !there(&o.drive, "a.txt"));
            assert!(!has(&e.folder, "from microsoft.txt"));
            assert!(!has(&two.folder, "from google.txt"));
            paper.wait("OneDrive: ");
            paper.wait("Google Drive: ");

            // Commands for both, and for one.
            let (code, text) = go(&["status"], &[]);
            assert!(
                code == 0
                    && text.contains("Google Drive\n---")
                    && text.contains("OneDrive\n---")
                    && text.matches("GoSync ").count() == 1,
                "{text}"
            );
            let (_, text) = go(&["status", "--json"], &[]);
            let v: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(v["cloud"], "google");
            assert_eq!(v["also"][0]["cloud"], "onedrive");
            let (code, text) = go(&["limit", "down", "2M"], &[]);
            assert!(
                code == 1 && text.contains("gosync --onedrive limit down 2M"),
                "{text}"
            );
            for c in [&["logout"][..], &["on-demand", "on"], &["setup"]] {
                let (code, text) = go(c, &[]);
                assert!(code == 1 && text.contains("which one"), "{text}");
            }
            assert_eq!(go(&["--onedrive", "limit", "down", "2M"], &[]).0, 0);
            until("only there", || two.load_settings().limit_down > 0);
            assert_eq!(e.load_settings().limit_down, 0);
            // A path says by itself which one it is.
            let at =
                |f: &std::path::Path, n: &str| f.join(n).display().to_string();
            let (a, b) = (at(&e.folder, "a.txt"), at(&two.folder, "b.txt"));
            let (code, text) = go(&["delete", "--remote", "--yes", &b], &[]);
            assert_eq!(code, 0, "{text}");
            assert!(!there(&o.drive, "b.txt") && there(&g.drive, "a.txt"));
            let (code, text) =
                go(&["delete", "--remote", "--yes", &a, &b], &[]);
            assert!(code == 1 && text.contains("two drives"), "{text}");
            assert!(there(&g.drive, "a.txt"));

            // Stop, start and autostart are for both.
            let state =
                |e: &Env| call(e, &["status"]).unwrap()["state"].clone();
            assert_eq!(go(&["stop"], &[]).0, 0);
            until("both stop", || {
                state(e) == "stopped" && state(two) == "stopped"
            });
            assert_eq!(go(&["start"], &[]).0, 0);
            assert_eq!(go(&["--google", "stop"], &[]).0, 0);
            until("only one stops", || {
                state(e) == "stopped" && state(two) == "idle"
            });
            assert_eq!(go(&["start"], &[]).0, 0);
            go(&["autostart", "off"], &[]);
            assert!(
                !e.load_switch().unwrap().autostart
                    && !two.load_switch().unwrap().autostart
            );

            // One is signed out. The other does not notice.
            let (code, text) = go(&["--google", "logout"], &[]);
            assert_eq!(code, 0, "{text}");
            assert!(e.load_account().is_none() && two.load_account().is_some());
            std::fs::write(two.folder.join("c.txt"), "c").unwrap();
            until("it goes on", || there(&o.drive, "c.txt"));
            assert!(has(&e.folder, "a.txt") && there(&g.drive, "a.txt"));
            assert!(!go(&["status"], &[]).1.contains("Google"));
            assert_eq!(go(&["quit"], &[]).0, 0);
            assert_eq!(run.join().unwrap(), 0);
        });
        assert_eq!(g.drive.d().trashed(), 0);
        assert_eq!(o.drive.d().trashed(), 1);
    }

    /// The same with OneDrive, from the sign-in to the sign-out. Google is not
    /// mentioned anywhere.
    #[test]
    fn everything_with_onedrive() {
        let s = microsoft::Server::start();
        s.state.lock().unwrap().token_uses = 10;
        {
            let mut d = s.drive.d();
            let a = d.mkdir("root", "Keep");
            for i in 0..15 {
                d.add(&a, &format!("a{i}.txt"), &format!("aaa{i}"));
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let env = Env {
            cloud: Cloud::Google,
            google: gosync_google::Endpoints {
                token: "http://127.0.0.1:1/nobody".into(),
                ..Default::default()
            },
            microsoft: s.endpoints(),
            app: Some(gosync_onedrive::AppId("x".into())),
            open: Arc::new(|_| panic!("there is no browser here")),
            open_in: Arc::new(|_, _| panic!("there is no browser here")),
            browsers: vec![],
            config: dir.path().join("config"),
            data: dir.path().join("data"),
            folder: dir.path().join("Google Drive"),
            downloads: None,
        };
        // The user's files for Google, from before.
        std::fs::create_dir(&env.folder).unwrap();
        std::fs::write(env.folder.join("old.txt"), "old").unwrap();
        let top = dir.path().join("OneDrive");
        let said = Mutex::new(String::new());
        let go = |words: &[&str], typed: &[&str]| {
            let (code, text) = go(&env, words, typed);
            *said.lock().unwrap() += &text;
            (code, text)
        };
        let run = |act: &(dyn Fn(&Paper) + Sync)| {
            std::thread::scope(|t| {
                let (_keep, paper, io) = io();
                let e = &env;
                let run = t.spawn(move || super::run(&["--headless"], e, &io));
                let _end = Stop(e);
                paper.wait("GoSync is running");
                act(&paper);
                assert_eq!(go(&["quit"], &[]).0, 0);
                assert_eq!(run.join().unwrap(), 0);
                *said.lock().unwrap() += &paper.text()
            })
        };
        let tree = || s.drive.d().tree();
        let sign_in = |words: &[&str]| {
            std::thread::scope(|t| {
                let (send, paper, io) = io();
                let e = &env;
                let run = t.spawn(move || super::run(words, e, &io));
                let text = paper.wait("press Enter.");
                let link = text.lines().find(|l| l.contains("/consent?"));
                let q = pairs(link.unwrap().split_once('?').unwrap().1);
                s.code("good", &q["code_challenge"], &q["redirect_uri"]);
                let (back, state) = (&q["redirect_uri"], &q["state"]);
                send.send(format!("{back}/?code=good&state={state}"))
                    .unwrap();
                assert_eq!(run.join().unwrap(), 0, "{}", paper.text());
                assert!(paper.text().contains("Signed in as john@example.org"))
            })
        };
        run(&|paper| {
            sign_in(&["login", "--onedrive"]);
            // Both ways, everything here, all folders, the usual place.
            let typed = ["1", "2", "all", "", "1", "1", "1", "save"];
            let (code, text) = go(&["setup"], &typed);
            assert!(code == 0 && text.contains("OneDrive"), "{text}");
            paper.wait("Everything is up to date");
            assert_eq!(
                std::fs::read(top.join("Keep/a7.txt")).unwrap(),
                b"aaa7"
            );
            std::fs::write(top.join("new.txt"), "new").unwrap();
            until("the new file there", || tree().contains_key("new.txt"));
            std::fs::remove_file(top.join("Keep/a3.txt")).unwrap();
            until("the deletion", || !tree().contains_key("Keep/a3.txt"));
            assert_eq!(s.drive.d().trashed(), 1);
            assert!(go(&["status"], &[]).1.contains("OneDrive storage: "));
            until("the log", || {
                go(&["log"], &[])
                    .1
                    .contains("Moved to OneDrive's recycle bin")
            });
        });
        // Each token was good for one time. So this only works if the newest
        // one was saved.
        assert!(env.load_account().is_none(), "nothing in Google's place");
        assert!(env.of(Cloud::OneDrive).load_account().is_some());
        let on_drive = top.join("Keep/a1.txt").display().to_string();
        run(&|paper| {
            paper.wait("Everything is up to date");
            let (code, text) = go(&["on-demand", "on"], &[]);
            assert!(
                code == 0 && text.contains("nothing on OneDrive"),
                "{text}"
            );
            until("it is idle", || {
                go(&["status"], &[]).1.contains("up to date")
            });
            let (code, text) = go(&["free", &on_drive], &[]);
            assert!(code == 0 && text.contains("on OneDrive only"), "{text}");
            let real = crate::demand::hidden(&top).join("Keep/a1.txt");
            let mark = gosync_core::local::Mark::read(&real);
            assert_eq!(mark.unwrap().size, 4);
            let (code, text) = go(&["fetch", &on_drive], &[]);
            assert_eq!(code, 0, "{text}");
            assert_eq!(std::fs::read(&real).unwrap(), b"aaa1");
            let (code, text) = go(&["delete", "--remote", &on_drive], &["y"]);
            assert!(
                code == 0
                    && text.contains("here and on OneDrive")
                    && text.contains("OneDrive's recycle bin for 30 days"),
                "{text}"
            );
            assert!(!tree().contains_key("Keep/a1.txt"));
            // Microsoft ends the sign-in. The next one is there too.
            s.state.lock().unwrap().revoked = true;
            until("it says so", || {
                let _ = go(&["sync"], &[]);
                go(&["status"], &[]).1.contains("sign in again")
            });
            s.state.lock().unwrap().revoked = false;
            sign_in(&["login"]);
            paper.wait("Everything is up to date");
        });
        let said = said.into_inner().unwrap();
        for word in ["Google", "on Drive", "Drive's trash", "refresh-"] {
            let line = said.lines().find(|l| l.contains(word));
            assert_eq!(line, None, "{word}")
        }
        let old = std::fs::read(env.folder.join("old.txt")).unwrap();
        assert_eq!(old, b"old");
        assert_eq!(std::fs::read_dir(&env.folder).unwrap().count(), 1);
        assert!(!tree().contains_key("old.txt"));
    }

    /// Files on demand, with the commands. Nothing is shown here, so the files
    /// are looked at where they really are.
    fn on_demand(s: &Server, env: &Env) {
        let go = |words: &[&str]| go(env, words, &[]);
        let real = crate::demand::hidden(&env.folder);
        let here = |p: &str| real.join(p).exists();
        let away =
            |p: &str| gosync_core::local::Mark::read(&real.join(p)).is_some();
        let path = |p: &str| env.folder.join(p).to_str().unwrap().to_string();
        let (one, dir) = (path("Keep/a1.txt"), path("Keep"));
        let (code, text) = go(&["free", &one]);
        assert!(code == 1 && text.contains("on-demand on"), "{text}");
        assert!(go(&["on-demand"]).1.contains("are off"));
        let (code, text) = go(&["on-demand", "on"]);
        assert!(code == 0 && text.contains("are on"), "{text}");
        assert!(go(&["on-demand", "on"]).1.contains("on already"));
        let settled =
            || until("it is idle", || go(&["status"]).1.contains("up to date"));
        settled();
        assert!(go(&["status"]).1.contains("files on demand"));
        assert!(here("Keep/a1.txt") && !env.folder.join("Keep").exists());

        // One file, and then the folder with a file that Drive does not have.
        let before = s.drive.d().tree();
        let (code, text) = go(&["free", &one]);
        assert!(code == 0 && text.contains("Freed: 1 file"), "{text}");
        assert!(away("Keep/a1.txt") && here("Keep/a2.txt"));
        // The menu of a file manager: only what makes sense there.
        let can_free = |all: &[&str]| {
            let all: Vec<_> = all.iter().map(|p| path(p)).collect();
            let ask = serde_json::json!({ "paths": all });
            let menu = crate::link::call_with(env, &["menu"], ask).unwrap();
            let menu = menu.to_string();
            assert!(menu.contains("\"keep\""), "{menu}");
            assert!(menu.contains("\"free\""), "{menu}");
            !menu.contains("\"off\":true")
        };
        assert!(!can_free(&["Keep/a1.txt"]) && can_free(&["Keep/a2.txt"]));
        assert!(
            can_free(&["Keep"]) && can_free(&["Keep/a1.txt", "Keep/a2.txt"])
        );
        let (code, text) = go(&["free", &one]);
        assert!(code == 0 && text.contains("No space"), "{text}");
        assert_eq!(go(&["stop"]).0, 0);
        std::fs::write(real.join("Keep/unsent.txt"), "unsent").unwrap();
        std::fs::write(real.join("Keep/a2.txt"), "edit").unwrap();
        let (code, text) = go(&["free", &dir]);
        assert!(
            code == 1
                && text.contains("Keep/unsent.txt: it is not on Drive yet")
                && text.contains("Keep/a2.txt: it has changes"),
            "{text}"
        );
        assert!(here("Keep/unsent.txt") && here("Keep/a2.txt"));
        assert!(away("Keep/a0.txt") && away("Keep/a9.txt"));
        assert_eq!(s.drive.d().tree(), before);

        // Also while nothing is synced.
        let (code, text) = go(&["fetch", &one]);
        assert!(code == 0 && text.contains("Downloaded: 1 file"), "{text}");
        let read = |p: &str| std::fs::read_to_string(real.join(p)).unwrap();
        assert_eq!(read("Keep/a1.txt"), "aaa1");
        assert!(go(&["fetch", &one]).1.contains("here already"));
        for (bad, why) in [
            (dir_beside(env), "is not in"),
            (env.folder.join("nope"), "not synced yet"),
            (env.folder.join(".gosync"), "is not synced"),
        ] {
            let (code, text) = go(&["fetch", bad.to_str().unwrap()]);
            assert!(code == 1 && text.contains(why), "{text}");
        }
        assert_eq!(go(&["fetch"]).0, 1);

        // Always here, with what comes later.
        let (code, text) = go(&["keep", &dir]);
        assert!(code == 0 && text.contains("stays here"), "{text}");
        assert!(here("Keep/a0.txt") && here("Keep/a9.txt"));
        until("it is known", || {
            !env.load_settings().always_here.is_empty()
        });
        let (code, text) = go(&["free", &one]);
        assert!(code == 1 && text.contains("always kept"), "{text}");
        let (code, text) = go(&["keep", "--off", &one]);
        assert!(code == 1 && text.contains("in a folder"), "{text}");
        assert_eq!(go(&["start"]).0, 0);
        let new = |name: &str| {
            let mut d = s.drive.d();
            let all = d.items.values();
            let up = all.map(|f| &f.0).find(|f| f.name == "Keep");
            let up = up.unwrap().id.clone();
            d.add(&up, name, name);
            drop(d);
            go(&["sync"]);
        };
        new("kept.txt");
        until("the new file", || here("Keep/kept.txt"));
        assert_eq!(go(&["keep", "--off", &dir]).0, 0);
        new("late.txt");
        until("its mark", || away("Keep/late.txt"));

        // Deleting here only makes room.
        until("the edits are on Drive", || {
            let t = s.drive.d().tree();
            t.contains_key("Keep/unsent.txt")
                && t["Keep/a2.txt"].as_deref() == Some("edit")
        });
        settled();
        let all = s.drive.d().tree();
        std::fs::remove_file(real.join("Keep/a1.txt")).unwrap();
        std::fs::remove_file(real.join("Keep/late.txt")).unwrap();
        go(&["sync"]);
        until("they are back", || {
            away("Keep/a1.txt") && away("Keep/late.txt")
        });
        assert_eq!(s.drive.d().tree(), all);

        // On Drive it needs the word for it, and a yes.
        let (code, text) = go(&["delete", &one]);
        assert!(code == 1 && text.contains("--remote PATH"), "{text}");
        for no in [&[][..], &["n"], &[""], &["maybe"]] {
            let (code, text) = self::go(env, &["delete", "--remote", &one], no);
            assert!(
                code == 1
                    && text.contains("1 file (")
                    && text.contains("Nothing was deleted"),
                "{text}"
            );
        }
        for bad in [path(""), path("nope")] {
            assert_eq!(go(&["delete", "--remote", "--yes", &bad]).0, 1);
        }
        assert_eq!(s.drive.d().tree(), all);
        let del = ["delete", "--remote", one.as_str()];
        let (code, text) = self::go(env, &del, &["y"]);
        assert!(code == 0 && text.contains("Deleted: 1 file"), "{text}");
        assert!(!here("Keep/a1.txt") && !away("Keep/a1.txt"));
        let (_, text) = go(&["log"]);
        let first = text.lines().next().unwrap_or_default();
        let told = "Moved to Drive's trash: Keep/a1.txt";
        assert!(first.contains(told), "{text}");
        let mut left = all.clone();
        assert!(left.remove("Keep/a1.txt").is_some());
        settled();
        assert!(s.drive.d().tree() == left && !away("Keep/a1.txt"));

        // A window hears of the end, also if nothing else happens.
        let far = crate::mirror::Far::new(env.clone(), Arc::new(|| {}));
        let w = far.handle();
        until("a window", || far.out().seen);
        settled();
        assert_eq!(go(&["stop"]).0, 0);
        for (how, end) in [("free", "Freed: 1"), ("fetch", "Downloaded")] {
            w.files(how, vec![env.folder.join("Keep/a5.txt")]);
            until(how, || {
                let v = w.view();
                let done = v.handled.as_ref();
                v.handling.is_none()
                    && done.is_some_and(|d| d.1.text.starts_with(end))
            });
        }
        drop(far);
        assert_eq!(go(&["start"]).0, 0);
        settled();

        // What was not opened for long goes by itself, but only then.
        use gosync_folder::tree::DAYS_AHEAD;
        use std::sync::atomic::Ordering::Relaxed;
        assert!(go(&["free", "--auto"]).1.contains("not freed by itself"));
        assert_eq!(go(&["free", "--auto", "2"]).0, 1);
        assert_eq!(go(&["free", "--unused"]).0, 1);
        go(&["fetch", &path("Keep/a3.txt")]);
        assert_eq!(go(&["keep", &path("Keep/a4.txt")]).0, 0);
        let (code, text) = go(&["free", "--auto", "3"]);
        assert!(code == 0 && text.contains("3 months"), "{text}");
        settled();
        let (code, text) = go(&["free", "--unused"]);
        assert!(code == 0 && text.contains("last 3 months"), "{text}");
        assert!(here("Keep/a3.txt"));
        DAYS_AHEAD.store(91, Relaxed);
        assert_eq!(go(&["free", "--auto", "3"]).0, 0);
        until("it is freed", || away("Keep/a3.txt"));
        assert!(!away("Keep/a4.txt"));
        until("it is remembered", || env.load_settings().free_after == 3);
        go(&["free", "--auto", "off"]);
        DAYS_AHEAD.store(0, Relaxed);
        assert_eq!(s.drive.d().tree(), left);

        // Nobody signs out while something is only on Drive.
        let (code, text) = go(&["logout"]);
        assert!(code == 1 && text.contains("on-demand off"), "{text}");
        assert!(env.load_account().is_some());
        let (code, text) = go(&["on-demand", "off"]);
        assert!(code == 0 && text.contains("downloaded"), "{text}");
        until("it is off", || !real.exists());
        settled();
        assert_eq!(
            std::fs::read_to_string(env.folder.join("Keep/late.txt")).unwrap(),
            "late.txt"
        );
        assert_eq!(s.drive.d().tree()["Keep/a2.txt"].as_deref(), Some("edit"));
    }

    /// Signs in and chooses, while gosyncd is running.
    fn first_run(s: &Server, env: &Env, dir: &std::path::Path) {
        let key = dir.join("client_secret_1.json");
        std::fs::write(
            &key,
            r#"{"installed": {
                "client_id": "x.apps.googleusercontent.com",
                "client_secret": "y"
            }}"#,
        )
        .unwrap();
        let (code, text) =
            sign_in(s, env, &["login", "--key", key.to_str().unwrap()]);
        assert!(
            code == 0
                && text.contains("\n\n\nSigned in as test@example.com\n\n\n")
                && text.contains("gosync setup"),
            "{text}"
        );
        assert!(!text.contains("refresh-"), "no tokens on the screen");
        until("the way to go on", || {
            let (code, text) = go(env, &["status"], &[]);
            code == 1 && text.contains("gosync setup")
        });

        // no answer, no start
        let (code, text) = go(env, &["setup"], &["", "7"]);
        assert!(
            code == 1
                && text.contains("No warranty")
                && text.contains("Please type a number from 1 to 2"),
            "{text}"
        );
        assert!(!env.load_settings().ready && !env.folder.exists());

        // Files on demand, but the system does not allow them: it says what to
        // do, and asks again. They need no room, and nothing is asked about
        // deleting here.
        use crate::demand::pretend::NOT_ALLOWED;
        NOT_ALLOWED.set(true);
        let (_, text) = go(env, &["setup"], &["1", "1"]);
        assert!(
            text.contains("has to allow this once")
                && text.matches("Where should your files be?").count() == 2,
            "{text}"
        );
        NOT_ALLOWED.set(false);
        let answers = ["1", "1", "all", "", "1", "1", "quit"];
        let (code, text) = go(env, &["setup"], &answers);
        assert!(
            code == 1
                && text.contains("Step 7 of 7: Ready to start")
                && text.contains("Download when I open them")
                && text.contains("downloaded only when you open it")
                && !text.contains("If you delete a file"),
            "{text}"
        );
        assert!(!env.load_settings().ready && !env.folder.exists());

        // There are files already: Enter decides nothing, and "back" goes back.
        std::fs::create_dir(&env.folder).unwrap();
        std::fs::write(env.folder.join("mine.txt"), "mine").unwrap();
        let (code, text) = go(
            env,
            &["setup"],
            &[
                "2",
                "2",
                "all",
                "",
                "",
                "yes",
                "back",
                "all",
                "",
                "2",
                "",
                "1",
                "1",
                "1",
                "",
                "1",
                "1",
                "4",
                env.folder.to_str().unwrap(),
                "1",
                "quit",
            ],
        );
        assert!(
            code == 1
                && text.contains("Google Drive already has 1 file (0 KB).")
                && text.contains("Files that are only here stay here.")
                && text.contains("will be uploaded to test@example.com")
                && text.contains("(already has 1 file)")
                && text.matches("Please type 1 or 2.").count() == 2,
            "{text}"
        );
        // and nobody gets around the question
        let mut with = json!(Settings {
            folder: env.folder.clone(),
            ..Default::default()
        });
        let v = call_with(env, &["begin"], with.clone()).unwrap();
        assert!(v["error"].as_str().unwrap().contains("already has files"));
        with["folder"] = json!("Google Drive");
        with["keep"] = json!(true);
        assert!(call_with(env, &["begin"], with).unwrap()["error"].is_string());
        assert!(!env.load_settings().ready);
        std::fs::remove_dir_all(&env.folder).unwrap();
        let (code, text) = go(
            env,
            &["setup"],
            &[
                "2",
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
            text.contains("Step 7 of 7: Ready to start")
                && text.contains("Step 6 of 8: If you delete a file")
                && text.contains("Step 8 of 8: Ready to start")
                && text.contains("Keep, Skip/Inner"),
            "{text}"
        );
        assert!(
            text.contains("There is no folder \"9\"")
                && text.contains("Please type a full path"),
            "{text}"
        );
    }

    /// A folder that nobody has chosen.
    fn dir_beside(env: &Env) -> PathBuf {
        env.folder.with_file_name("Another")
    }

    /// Every command, while GoSync syncs.
    fn use_it(s: &Server, e: &Env, paper: &Paper) {
        {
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
                    && text.contains("both ways")
                    && text.contains("Drive storage: ")
                    && text.ends_with(&format!("GoSync {}\n", crate::VERSION)),
                "{text}"
            );
            let (code, text) = go(e, &["status", "--json"], &[]);
            assert!(
                code == 0 && text.contains("\"state\": \"idle\""),
                "{text}"
            );
            let v: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(v["version"], crate::VERSION);
            // one at a time
            for c in ["--headless"] {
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
            // live news, for as long as somebody listens
            let mut l = Link::open(e).unwrap();
            l.ask(&["watch"], Value::Null).unwrap();
            assert_eq!(l.next().unwrap()["status"]["state"], "idle");
            go(e, &["pause"], &[]);
            while l.next().unwrap()["status"]["state"] != "stopped" {}
            go(e, &["resume"], &[]);
            while l.next().unwrap()["status"]["state"] != "idle" {}
            drop(l);
            // other choices, without a stop; the folder is not asked about
            let (code, text) = go(
                e,
                &["setup"],
                &["2", "2", "1, skip/inner", "2", "1", "save"],
            );
            assert!(
                code == 0
                    && text.contains("Step 6 of 6: Ready to start")
                    && !text.contains("Where on this computer"),
                "{text}"
            );
            until("the saved way", || !e.load_settings().two_way);
            // Both ways again: what was changed meanwhile is asked about, and
            // whoever just presses Enter sends nothing.
            let keep = |p: &str| e.folder.join("Keep").join(p);
            std::fs::write(keep("mine.txt"), "mine").unwrap();
            std::fs::remove_file(keep("a13.txt")).unwrap();
            let tree = s.drive.d().tree();
            let writes = s.drive.d().writes;
            let again = ["1", "2", "1, skip/inner", "1", "1", "1", "save"];
            for no in [&["", ""][..], &["show", "n"], &["maybe"], &[]] {
                let lines = [&again[..], no].concat();
                let (mut code, mut text) = go(e, &["setup"], &lines);
                // Until now it only downloads, so it may have been quick and
                // bring the deleted file back, as it should.
                for _ in 0..5 {
                    if text.contains("1 deleted here") {
                        break;
                    }
                    until("the file is back", || keep("a13.txt").exists());
                    std::fs::remove_file(keep("a13.txt")).unwrap();
                    (code, text) = go(e, &["setup"], &lines);
                }
                assert!(
                    code == 0
                        && text.contains("1 new file")
                        && text.contains("1 deleted here")
                        && text.contains("Nothing is sent"),
                    "{no:?} {text}"
                );
                assert_eq!(
                    text.contains("deleted here: Keep/a13.txt"),
                    no.contains(&"show")
                );
                go(e, &["sync"], &[]);
                until("idle", || go(e, &["status"], &[]).0 == 0);
                assert!(!e.load_settings().two_way);
                assert_eq!(s.drive.d().tree(), tree);
                assert_eq!(s.drive.d().writes, writes);
            }
            let (code, text) =
                go(e, &["setup"], &[&again[..], &["y"]].concat());
            assert!(code == 0 && !text.contains("Nothing is sent"), "{text}");
            until("sent", || {
                let t = s.drive.d().tree();
                t.contains_key("Keep/mine.txt")
                    && !t.contains_key("Keep/a13.txt")
            });
            let (code, _) = go(
                e,
                &["setup"],
                &["2", "2", "1, skip/inner", "2", "1", "save"],
            );
            assert_eq!(code, 0);
            until("the saved way", || !e.load_settings().two_way);
            let mut to = e.load_settings();
            to.folder = dir_beside(e);
            let v = call_with(e, &["begin"], json!(to)).unwrap();
            assert!(v["error"].as_str().unwrap().contains("cannot be"), "{v}");
            assert!(!to.folder.exists());
            let (code, text) = go(
                e,
                &["setup"],
                &["1", "2", "1, skip/inner", "1", "1", "1", "save"],
            );
            assert_eq!(code, 0, "{text}");
            until("both ways again", || e.load_settings().two_way);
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
            assert!(go(e, &["status"], &[]).1.contains("Stopped"));
            go(e, &["sync"], &[]);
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
            assert_eq!(sign_in(s, e, &["login"]).0, 0);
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
        }
    }
}
