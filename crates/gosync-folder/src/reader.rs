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
    fn a_thread_has_the_name_of_its_program() {
        let me = std::env::current_exe().unwrap();
        let me = me.file_name().unwrap().to_str().unwrap().to_string();
        let found = name(std::process::id()).unwrap();
        assert!(found.len() > 5 && me.starts_with(&found), "{found} {me}");
        assert_eq!(name(u32::MAX - 1), None);
    }
}
