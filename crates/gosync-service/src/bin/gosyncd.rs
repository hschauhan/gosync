// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! GoSync in the background. `gosync` is its front end.

fn main() {
    #[cfg(unix)]
    unix::main();
    #[cfg(not(unix))]
    eprintln!("gosyncd does not exist for this system yet.");
}

#[cfg(unix)]
mod unix {
    use gosync_service::{autostart, daemon, master, settings::Env};
    use std::io::Write;
    use std::os::fd::AsRawFd;
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

    const USAGE: &str = "usage: gosyncd
Syncs in the background until it is told to stop. It asks nothing: sign in and
choose what to sync with gosync.

As root, it syncs nothing itself: it starts a gosyncd for each user who uses
GoSync, also after a restart of the computer.";

    static STOP: AtomicBool = AtomicBool::new(false);

    /// The system or Ctrl+C wants it to end: finish cleanly.
    extern "C" fn end(_: libc::c_int) {
        STOP.store(true, Relaxed)
    }

    pub fn main() {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let is = |what: &str| args == [what];
        let detach = is("--detach");
        // From the one that runs as root: a user came, or the computer started.
        let (asked, boot) = (is("--asked"), is("--boot"));
        if !args.is_empty() && !detach && !asked && !boot {
            let help = args == ["--help"] || args == ["-h"];
            println!("{USAGE}");
            std::process::exit(if help { 0 } else { 2 });
        }
        // SAFETY: plain system calls before any thread is started. The handler
        // only sets a flag.
        unsafe {
            if detach {
                // Away from the terminal, so that closing it ends nothing.
                libc::setsid();
            }
            let f = end as extern "C" fn(libc::c_int);
            for s in [libc::SIGTERM, libc::SIGINT] {
                libc::signal(s, f as libc::sighandler_t);
            }
        }
        let say = |l: &str| {
            let mut o = std::io::stdout();
            // It does not matter if nobody reads it.
            let _ = writeln!(o, "{l}").and_then(|_| o.flush());
        };
        if args.is_empty() && master::is_root() {
            if let Err(e) = master::run(say) {
                eprintln!("gosyncd: {e}");
                std::process::exit(1);
            }
            return;
        }
        let env = Env::real();
        if boot && !autostart::wanted(&env) {
            return;
        }
        // Not a failure: or a service would try it again and again.
        if matches!(env.lock(), Ok(None)) {
            return say("GoSync is running already.");
        }
        if asked || boot {
            // The log belongs to the user, so it is opened only now.
            if let Ok(f) = env.private_file("gosyncd.log") {
                // SAFETY: both are open. The copies stay open for good.
                unsafe {
                    libc::dup2(f.as_raw_fd(), 1);
                    libc::dup2(f.as_raw_fd(), 2);
                }
            }
        }
        if let Err(e) = daemon::run(&env, false, &STOP, say) {
            eprintln!("gosyncd: {e}");
            std::process::exit(1);
        }
    }
}
