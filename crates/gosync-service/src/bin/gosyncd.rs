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
    use gosync_service::{daemon, settings::Env};
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

    const USAGE: &str = "usage: gosyncd
Syncs in the background until it is told to stop. It asks nothing: sign in and
choose what to sync with gosync.";

    static STOP: AtomicBool = AtomicBool::new(false);

    /// The system or Ctrl+C wants it to end: finish cleanly.
    extern "C" fn end(_: libc::c_int) {
        STOP.store(true, Relaxed)
    }

    pub fn main() {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let detach = args == ["--detach"];
        if !args.is_empty() && !detach {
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
        let env = Env::real();
        // Not a failure: or a service would try it again and again.
        if matches!(env.lock(), Ok(None)) {
            return say("GoSync is running already.");
        }
        if let Err(e) = daemon::run(&env, false, &STOP, say) {
            eprintln!("gosyncd: {e}");
            std::process::exit(1);
        }
    }
}
