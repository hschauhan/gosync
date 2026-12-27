// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `gosync`: the commands for a terminal, and the way to the window.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    #[cfg(unix)]
    if let Some(code) = gosync_service::commands::command(&args) {
        std::process::exit(code)
    }
    let window = std::env::current_exe()
        .map(|me| {
            let end = std::env::consts::EXE_SUFFIX;
            me.with_file_name(format!("gosync-window{end}"))
        })
        .ok()
        .filter(|w| w.is_file());
    let Some(window) = window else {
        eprintln!(
            "This GoSync has no window. Sign in with: gosync login\n\n{}",
            gosync_service::USAGE
        );
        std::process::exit(2)
    };
    let mut c = std::process::Command::new(&window);
    c.args(&args);
    // Becomes the window, instead of waiting for it.
    #[cfg(unix)]
    let e = std::os::unix::process::CommandExt::exec(&mut c);
    #[cfg(not(unix))]
    let e = match c.spawn() {
        Ok(_) => return,
        Err(e) => e,
    };
    eprintln!("gosync: {}: {e}", window.display());
    std::process::exit(1)
}
