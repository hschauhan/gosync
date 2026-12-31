// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Who opens a file. A look into a folder must not download all that is in it,
//! only because some program wants to draw small pictures of the files, or to
//! put their words into an index.

/// The beginnings of names, and parts of them. The system cuts long names off.
const BEGIN: [&str; 4] = ["localsearch", "tracker-", "baloo", "tumbler"];
const PART: [&str; 2] = ["thumb", "-thu"];

/// Whether a program with this name reads files without being asked to.
pub fn nobody_asked(name: &str) -> bool {
    BEGIN.iter().any(|b| name.starts_with(b))
        || PART.iter().any(|p| name.contains(p))
}

/// Programs that show folders and the desktop. If the name of a file does not
/// say what it is, they read its beginning.
const MANAGERS: [&str; 13] = [
    "thunar",
    "nautilus",
    "nemo",
    "nemo-desktop",
    "caja",
    "dolphin",
    "konqueror",
    "krusader",
    "plasmashell",
    "pcmanfm",
    "pcmanfm-qt",
    "io.elementary.f",
    "xfdesktop",
];

fn shows_folders(name: &str) -> bool {
    // The window in which other programs let the user choose a file.
    name.starts_with("xdg-desktop-por")
        || MANAGERS.contains(&name.to_lowercase().as_str())
}

/// Whether this program is a file manager.
pub fn is_file_manager(pid: u32) -> bool {
    name(pid).is_some_and(|n| shows_folders(&n))
}

/// Helpers of KDE. They have one name for all they do, also for copying. What it
/// is stands in the first arguments.
const HELPERS: [&str; 2] = ["kioworker", "kioslave5"];

fn draws_previews(args: &[u8]) -> bool {
    let mut first = args.split(|b| *b == 0).take(3);
    // The last is the socket, which has the name of the file manager in it.
    first.any(|a| a == b"thumbnail" || a.ends_with(b"/thumbnail.so"))
}

/// Whether this program reads files without being asked to.
pub fn by_itself(pid: u32) -> bool {
    let Some(name) = name(pid) else { return false };
    nobody_asked(&name)
        || HELPERS.contains(&&*name)
            && args(pid).is_some_and(|a| draws_previews(&a))
}

/// The arguments of a program that runs, each with a zero at its end.
#[cfg(target_os = "freebsd")]
fn args(pid: u32) -> Option<Vec<u8>> {
    let what = [
        libc::CTL_KERN,
        libc::KERN_PROC,
        libc::KERN_PROC_ARGS,
        pid.try_into().ok()?,
    ];
    let mut out = vec![0; 4096];
    let mut size = out.len();
    // SAFETY: the sizes belong to the places that are read and filled in.
    let r = unsafe {
        libc::sysctl(
            what.as_ptr(),
            what.len() as u32,
            out.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null(),
            0,
        )
    };
    out.truncate(size);
    (r == 0).then_some(out)
}

#[cfg(not(target_os = "freebsd"))]
fn args(pid: u32) -> Option<Vec<u8>> {
    std::fs::read(format!("/proc/{pid}/cmdline")).ok()
}

/// The name of a program that runs.
#[cfg(target_os = "freebsd")]
pub fn name(pid: u32) -> Option<String> {
    let mut what = [
        libc::CTL_KERN,
        libc::KERN_PROC,
        libc::KERN_PROC_PID,
        pid.try_into().ok()?,
    ];
    // SAFETY: only numbers, texts and pointers that nobody follows.
    let mut p: libc::kinfo_proc = unsafe { std::mem::zeroed() };
    let mut size = size_of_val(&p);
    // SAFETY: the sizes belong to the places that are read and filled in.
    let r = unsafe {
        libc::sysctl(
            what.as_mut_ptr(),
            what.len() as u32,
            (&raw mut p).cast(),
            &mut size,
            std::ptr::null(),
            0,
        )
    };
    if r != 0 || size != size_of_val(&p) {
        return None;
    }
    let text: Vec<u8> = p
        .ki_comm
        .iter()
        .take_while(|c| **c != 0)
        .map(|c| *c as u8)
        .collect();
    String::from_utf8(text).ok()
}

/// The name of a program that runs. The number may be that of a thread, which
/// has a name of its own.
#[cfg(not(target_os = "freebsd"))]
pub fn name(pid: u32) -> Option<String> {
    let read = |pid: &str, what: &str| {
        std::fs::read_to_string(format!("/proc/{pid}/{what}")).ok()
    };
    let status = read(&pid.to_string(), "status")?;
    let whole = status.lines().find_map(|l| l.strip_prefix("Tgid:"))?;
    Some(read(whole.trim(), "comm")?.trim_end().into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn who_reads_by_itself() {
        for n in [
            "tumblerd",
            "gdk-pixbuf-thumbnailer",
            "gdk-pixbuf-thum",
            "evince-thumbnai",
            "totem-video-thu",
            "ffmpegthumbnail",
            "localsearch-ext",
            "tracker-extract",
            "baloo_file_extr",
        ] {
            assert!(nobody_asked(n), "{n}")
        }
        for n in ["thunar", "nautilus", "cp", "evince", "firefox", "mpv"] {
            assert!(!nobody_asked(n), "{n}")
        }
    }

    #[test]
    fn who_is_a_file_manager() {
        for n in ["Thunar", "nautilus", "dolphin", "xdg-desktop-portal-gnome"] {
            assert!(shows_folders(n), "{n}")
        }
        for n in ["cp", "firefox", "mousepad", "nautilus-x", "kioworker", ""] {
            assert!(!shows_folders(n), "{n}")
        }
        assert!(!is_file_manager(std::process::id()));
    }

    #[test]
    fn what_helpers_of_kde_do() {
        let of = |s: &str| draws_previews(s.replace(' ', "\0").as_bytes());
        let dir = "/usr/lib/kf6/kioworker /usr/lib/qt6/plugins/kf6/kio/";
        let to = "local:/run/user/1/dolphin.1.kioworker.socket";
        assert!(of(&format!("{dir}thumbnail.so thumbnail {to}")));
        assert!(!of(&format!("{dir}file.so file {to}")));
        assert!(!of(&format!("{dir}file.so file local:/run/thumbnail.so")));
        assert!(!of(""));
        let mine = args(std::process::id()).unwrap();
        let first = mine.split(|b| *b == 0).next().unwrap();
        let me = std::env::args().next().unwrap();
        assert_eq!(first, me.as_bytes());
    }

    #[test]
    fn a_thread_has_the_name_of_its_program() {
        let me = std::env::current_exe().unwrap();
        let me = me.file_name().unwrap().to_str().unwrap().to_string();
        let found = name(std::process::id()).unwrap();
        assert!(found.len() > 5 && me.starts_with(&found), "{found} {me}");
        assert_eq!(name(u32::MAX - 1), None);
    }
}
