// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! gosyncd as root, for systems whose services belong to root. It works like
//! sshd: it syncs nothing itself, and starts a gosyncd for each user who comes,
//! which gives up root and becomes that user.
//!
//! Every user can reach it, so it reads nothing from them. A connection means
//! "start mine", and the kernel tells who it is from. It also never looks into
//! the home of a user: what is there is up to the gosyncd of that user.

use std::collections::BTreeMap;
use std::ffi::{CStr, CString, OsStr};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// Only root can make files here, so nobody else can answer in its place.
const SOCKET: &str = "/var/run/gosyncd.sock";
/// The users to start with the computer: those who have come once.
const USERS: &str = if cfg!(target_os = "linux") {
    "/var/lib/gosyncd/users"
} else {
    "/var/db/gosyncd/users"
};
/// People have numbers from here on. Below are the users of services.
const PEOPLE: libc::uid_t = 1000;
const NOBODY: libc::uid_t = 65534;
/// How long to wait before a gosyncd that crashed is started again.
const AGAIN: Duration = Duration::from_secs(10);

/// Asks the one that runs as root to start the gosyncd of this user, and to do
/// so after each restart too. False if there is none, or it refused.
pub fn call() -> bool {
    if cfg!(any(test, feature = "pretend")) {
        return false;
    }
    let ask = || -> io::Result<bool> {
        let mut s = UnixStream::connect(SOCKET)?;
        s.set_read_timeout(Some(Duration::from_secs(10)))?;
        let mut text = String::new();
        s.read_to_string(&mut text)?;
        Ok(text == "ok\n")
    };
    ask().unwrap_or(false)
}

/// For a gosyncd that was there before the service: once it is known, it starts
/// with the computer.
pub fn register() {
    // SAFETY: only returns a number.
    let me = unsafe { libc::getuid() };
    let known = || {
        parse(&std::fs::read_to_string(USERS).unwrap_or_default()).contains(&me)
    };
    if Path::new(SOCKET).exists() && !known() {
        call();
    }
}

/// Whether this process may do everything.
pub fn is_root() -> bool {
    // SAFETY: only returns a number.
    unsafe { libc::geteuid() == 0 }
}

/// Somebody from the list of users of this computer.
struct User {
    name: CString,
    uid: libc::uid_t,
    gid: libc::gid_t,
    home: CString,
    shell: CString,
}

impl User {
    /// None if there is no such user, or if it is not a person who may sign in.
    fn find(uid: libc::uid_t) -> Option<User> {
        if uid < PEOPLE || uid == NOBODY {
            return None;
        }
        // SAFETY: there is only one thread, and everything is copied before the
        // next call.
        unsafe {
            let p = libc::getpwuid(uid).as_ref()?;
            let copy = |s: *const libc::c_char| {
                (!s.is_null()).then(|| CStr::from_ptr(s).to_owned())
            };
            let shell = copy(p.pw_shell)?;
            if !may_sign_in(&shell) {
                return None;
            }
            Some(User {
                name: copy(p.pw_name)?,
                uid: p.pw_uid,
                gid: p.pw_gid,
                home: copy(p.pw_dir)?,
                shell,
            })
        }
    }

    /// Starts gosyncd as this user, with nothing left of root.
    fn start(&self, program: &Path) -> io::Result<Child> {
        let text = |c: &CString| OsStr::from_bytes(c.as_bytes()).to_owned();
        let mut c = Command::new(program);
        c.arg("--user")
            .env_clear()
            .env("HOME", text(&self.home))
            .env("USER", text(&self.name))
            .env("LOGNAME", text(&self.name))
            .env("SHELL", text(&self.shell))
            .env("PATH", "/sbin:/bin:/usr/sbin:/usr/bin:/usr/local/bin")
            .env("LANG", "C.UTF-8")
            .current_dir("/")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let (name, uid, gid) = (self.name.clone(), self.uid, self.gid);
        // SAFETY: there is only one thread, so nothing is locked in the child.
        unsafe {
            c.pre_exec(move || {
                let ok = |r: libc::c_int| match r {
                    0 => Ok(()),
                    _ => Err(io::Error::last_os_error()),
                };
                libc::setsid();
                #[cfg(target_os = "freebsd")]
                ok(libc::setlogin(name.as_ptr()))?;
                libc::umask(0o022);
                // The groups first: afterwards it is not allowed any more.
                ok(libc::initgroups(name.as_ptr(), gid as _))?;
                ok(libc::setgid(gid))?;
                ok(libc::setuid(uid))?;
                // There must be no way back.
                if libc::setuid(0) == 0 || libc::geteuid() != uid {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
                Ok(())
            });
        }
        c.spawn()
    }
}

/// Accounts that are closed, or belong to a service, have such a shell.
fn may_sign_in(shell: &CStr) -> bool {
    let last = shell.to_bytes().rsplit(|b| *b == b'/').next();
    !matches!(last, Some(b"nologin" | b"false"))
}

/// Who is at the other end. The kernel knows, so nobody can pretend.
#[cfg(not(target_os = "linux"))]
fn caller(s: &UnixStream) -> io::Result<libc::uid_t> {
    let (mut uid, mut gid) = (0, 0);
    // SAFETY: both numbers live until the call is over.
    match unsafe { libc::getpeereid(s.as_raw_fd(), &mut uid, &mut gid) } {
        0 => Ok(uid),
        _ => Err(io::Error::last_os_error()),
    }
}

#[cfg(target_os = "linux")]
fn caller(s: &UnixStream) -> io::Result<libc::uid_t> {
    let mut c = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut size = std::mem::size_of_val(&c) as libc::socklen_t;
    // SAFETY: the size belongs to the value that is filled in.
    let r = unsafe {
        libc::getsockopt(
            s.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut c).cast(),
            &mut size,
        )
    };
    match r {
        0 => Ok(c.uid),
        _ => Err(io::Error::last_os_error()),
    }
}

/// The numbers in the file with the users.
fn parse(text: &str) -> Vec<libc::uid_t> {
    text.lines().filter_map(|l| l.trim().parse().ok()).collect()
}

/// A user who has come, and their gosyncd.
#[derive(Default)]
struct Seat {
    child: Option<Child>,
    /// It crashed, and starts again at this time.
    again: Option<Instant>,
}

/// Remembers who has come, for the next start of the computer.
fn remember(seats: &BTreeMap<libc::uid_t, Seat>) -> io::Result<()> {
    let file = Path::new(USERS);
    if let Some(d) = file.parent() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o755)
            .create(d)?
    }
    let text: String = seats.keys().map(|u| format!("{u}\n")).collect();
    let new = file.with_extension("new");
    std::fs::write(&new, text)?;
    std::fs::rename(new, file)
}

static STOP: AtomicBool = AtomicBool::new(false);
/// Written to when a signal comes, so that waiting ends.
static BELL: AtomicI32 = AtomicI32::new(-1);

extern "C" fn signal(s: libc::c_int) {
    if s != libc::SIGCHLD {
        STOP.store(true, Relaxed)
    }
    // SAFETY: write is allowed in a signal handler.
    unsafe {
        libc::write(BELL.load(Relaxed), [1u8].as_ptr().cast(), 1);
    }
}

/// Waits for a caller, a signal, or until the time is up.
fn wait(fds: [RawFd; 2], most: Option<Duration>) {
    let mut p = fds.map(|fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    });
    let ms = most.map_or(-1, |d| d.as_millis() as libc::c_int + 1);
    // SAFETY: the list lives until the call is over.
    unsafe {
        libc::poll(p.as_mut_ptr(), 2, ms);
    }
}

/// Runs until the system ends it. `say` is for the log of the system.
pub fn run(say: impl Fn(&str)) -> io::Result<()> {
    // Now, because an update replaces the file, and then the system does not
    // know its name any more. From then on, this starts the new version.
    let program = std::env::current_exe()?;
    if UnixStream::connect(SOCKET).is_ok() {
        return Err(io::Error::other("it is running already"));
    }
    let _ = std::fs::remove_file(SOCKET);
    let door = UnixListener::bind(SOCKET)?;
    door.set_nonblocking(true)?;
    std::fs::set_permissions(SOCKET, PermissionsExt::from_mode(0o666))?;
    let (mut hear, ring) = UnixStream::pair()?;
    hear.set_nonblocking(true)?;
    ring.set_nonblocking(true)?;
    BELL.store(ring.as_raw_fd(), Relaxed);
    let f = signal as extern "C" fn(libc::c_int);
    for s in [libc::SIGTERM, libc::SIGINT, libc::SIGCHLD] {
        // SAFETY: the handler only sets a flag and writes a byte.
        unsafe {
            libc::signal(s, f as libc::sighandler_t);
        }
    }

    let mut seats: BTreeMap<libc::uid_t, Seat> = BTreeMap::new();
    let start = |uid: libc::uid_t, seat: &mut Seat| {
        seat.again = None;
        let Some(u) = User::find(uid) else {
            return false;
        };
        let name = u.name.to_string_lossy();
        match u.start(&program) {
            Ok(c) => {
                seat.child = Some(c);
                true
            }
            Err(e) => {
                say(&format!("gosyncd for {name} does not start: {e}"));
                false
            }
        }
    };
    for uid in parse(&std::fs::read_to_string(USERS).unwrap_or_default()) {
        if User::find(uid).is_some() {
            start(uid, seats.entry(uid).or_default());
        }
    }
    while !STOP.load(Relaxed) {
        let next = seats.values().filter_map(|s| s.again).min();
        wait(
            [door.as_raw_fd(), hear.as_raw_fd()],
            next.map(|t| t.saturating_duration_since(Instant::now())),
        );
        let _ = hear.read(&mut [0; 64]);
        // Who has ended? After a crash it starts again, but not if the user
        // has ended it.
        for (uid, seat) in &mut seats {
            let end = seat.child.as_mut().and_then(|c| c.try_wait().ok()?);
            if let Some(end) = end {
                seat.child = None;
                if !end.success() {
                    say(&format!("gosyncd of user {uid} ended: {end}"));
                    seat.again = Some(Instant::now() + AGAIN)
                }
            }
            if seat.again.is_some_and(|t| t <= Instant::now()) {
                start(*uid, seat);
            }
        }
        // Not without end: a flood of callers must not keep it from the rest.
        for (mut s, _) in std::iter::from_fn(|| door.accept().ok()).take(32) {
            let _ = s.set_write_timeout(Some(Duration::from_secs(1)));
            let Ok(uid) = caller(&s) else { continue };
            if User::find(uid).is_none() {
                let _ = s.write_all(b"no\n");
                continue;
            }
            let new = !seats.contains_key(&uid);
            let seat = seats.entry(uid).or_default();
            let ok = seat.child.is_some() || start(uid, seat);
            if new {
                if let Err(e) = remember(&seats) {
                    say(&format!("{USERS}: {e}"))
                }
            }
            let _ = s.write_all(if ok { b"ok\n" } else { b"no\n" });
        }
    }
    let _ = std::fs::remove_file(SOCKET);
    end(seats);
    Ok(())
}

/// Lets each of them finish cleanly.
fn end(seats: BTreeMap<libc::uid_t, Seat>) {
    let mut all: Vec<Child> =
        seats.into_values().filter_map(|s| s.child).collect();
    for c in &all {
        // SAFETY: it has not been waited for, so the number is still its own.
        unsafe {
            libc::kill(c.id() as libc::pid_t, libc::SIGTERM);
        }
    }
    let begin = Instant::now();
    while !all.is_empty() && begin.elapsed() < Duration::from_secs(20) {
        all.retain_mut(|c| matches!(c.try_wait(), Ok(None)));
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_people() {
        assert_eq!(parse("1001\n\nx\n-3\n 1002 \n"), [1001, 1002]);
        for service in [0, 80, 999, NOBODY] {
            assert!(User::find(service).is_none(), "{service}");
        }
        assert!(may_sign_in(c"/bin/sh"));
        assert!(!may_sign_in(c"/usr/sbin/nologin"));
        assert!(!may_sign_in(c"/usr/bin/false"));
    }
}
