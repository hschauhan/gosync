// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the window needs from the desktop. These libraries are loaded when the
//! window opens, and without this check GoSync would just end if one is missing.

use std::ffi::CString;

/// What is said when there is no screen, or no window can be opened.
const NO_WINDOW: &str = "GoSync also works without a window:
  gosync login         sign in, with a browser on any computer
  gosync start         sync in the background";

/// One library, or two of which one is enough, and the packages that have it.
struct Lib {
    files: &'static [&'static str],
    freebsd: &'static str,
    debian: &'static str,
    fedora: &'static str,
    arch: &'static str,
}

const XKB: Lib = Lib {
    files: &["libxkbcommon.so.0"],
    freebsd: "libxkbcommon",
    debian: "libxkbcommon0",
    fedora: "libxkbcommon",
    arch: "libxkbcommon",
};

/// Either way to draw is enough.
const GL: Lib = Lib {
    files: &["libEGL.so.1", "libGL.so.1"],
    freebsd: "libglvnd mesa-dri",
    debian: "libegl1 libgl1",
    fedora: "libglvnd-egl libglvnd-glx",
    arch: "libglvnd mesa",
};

const X11: &[Lib] = &[
    Lib {
        files: &["libX11.so.6"],
        freebsd: "libX11",
        debian: "libx11-6",
        fedora: "libX11",
        arch: "libx11",
    },
    Lib {
        files: &["libX11-xcb.so.1"],
        freebsd: "libX11",
        debian: "libx11-xcb1",
        fedora: "libX11-xcb",
        arch: "libx11",
    },
    Lib {
        // Linux looks for the first one, FreeBSD for the second.
        files: if cfg!(target_os = "linux") {
            &["libxcb.so.1"]
        } else {
            &["libxcb.so"]
        },
        freebsd: "libxcb",
        debian: "libxcb1",
        fedora: "libxcb",
        arch: "libxcb",
    },
    Lib {
        files: &["libXcursor.so.1"],
        freebsd: "libXcursor",
        debian: "libxcursor1",
        fedora: "libXcursor",
        arch: "libxcursor",
    },
    Lib {
        files: &["libXi.so.6"],
        freebsd: "libXi",
        debian: "libxi6",
        fedora: "libXi",
        arch: "libxi",
    },
    Lib {
        files: &["libXrender.so.1"],
        freebsd: "libXrender",
        debian: "libxrender1",
        fedora: "libXrender",
        arch: "libxrender",
    },
    XKB,
    Lib {
        files: &["libxkbcommon-x11.so.0"],
        freebsd: "libxkbcommon",
        debian: "libxkbcommon-x11-0",
        fedora: "libxkbcommon-x11",
        arch: "libxkbcommon-x11",
    },
    GL,
];

const WAYLAND: &[Lib] = &[
    Lib {
        files: &["libwayland-client.so.0"],
        freebsd: "wayland",
        debian: "libwayland-client0",
        fedora: "libwayland-client",
        arch: "wayland",
    },
    Lib {
        files: &["libwayland-egl.so.1"],
        freebsd: "wayland",
        debian: "libwayland-egl1",
        fedora: "libwayland-egl",
        arch: "wayland",
    },
    XKB,
    Lib {
        files: &["libEGL.so.1"],
        ..GL
    },
];

/// Says what is missing for the window, and how to get it. None: all is there.
pub fn missing() -> Option<String> {
    let set = |k: &str| std::env::var_os(k).is_some_and(|v| !v.is_empty());
    let libs = if set("WAYLAND_DISPLAY") || set("WAYLAND_SOCKET") {
        WAYLAND
    } else if set("DISPLAY") {
        X11
    } else {
        return Some(format!(
            "There is no screen here, so the window cannot open.\n{NO_WINDOW}"
        ));
    };
    let system = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
    explain(libs, &system, loads)
}

/// `system` is the text of /etc/os-release, and `there` finds a library.
fn explain(
    libs: &[Lib],
    system: &str,
    there: impl Fn(&str) -> bool,
) -> Option<String> {
    let gone: Vec<&Lib> = libs
        .iter()
        .filter(|l| !l.files.iter().any(|f| there(f)))
        .collect();
    let files: Vec<&str> = gone.iter().map(|l| l.files[0]).collect();
    let what = match files.len() {
        0 => return None,
        1 => "a library is missing",
        _ => "some libraries are missing",
    };
    let (install, pick): (_, fn(&Lib) -> &'static str) = match kind(system) {
        "freebsd" => ("pkg install", |l| l.freebsd),
        "debian" => ("sudo apt install", |l| l.debian),
        "fedora" => ("sudo dnf install", |l| l.fedora),
        "arch" => ("sudo pacman -S", |l| l.arch),
        _ => ("", |_| ""),
    };
    let mut names: Vec<&str> =
        gone.iter().flat_map(|l| pick(l).split(' ')).collect();
    names.sort_unstable();
    names.dedup();
    let how = if install.is_empty() {
        "Please install them with the package manager of your system.".into()
    } else {
        let root = if install.starts_with("pkg") {
            "     (as root)"
        } else {
            ""
        };
        format!("This installs it:\n  {install} {}{root}", names.join(" "))
    };
    Some(format!(
        "The window of GoSync cannot open, because {what}: {}\n{how}",
        files.join(", ")
    ))
}

/// The family of the system, which decides about the names of packages.
fn kind(system: &str) -> &'static str {
    let words: Vec<&str> = system
        .lines()
        .filter_map(|l| l.strip_prefix("ID=").or(l.strip_prefix("ID_LIKE=")))
        .flat_map(|v| v.trim_matches(['"', '\'']).split(' '))
        .collect();
    ["freebsd", "debian", "fedora", "arch"]
        .into_iter()
        .find(|k| words.contains(k))
        .unwrap_or(if words.contains(&"ubuntu") {
            "debian"
        } else {
            ""
        })
}

/// Whether the system can load this library.
fn loads(file: &str) -> bool {
    CString::new(file).is_ok_and(|f| {
        // It stays loaded: the window needs it in a moment.
        !unsafe { libc::dlopen(f.as_ptr(), libc::RTLD_LAZY) }.is_null()
    })
}

/// What is said if the window does not open for another reason.
pub fn failed(why: &str) -> String {
    let why = if why.contains("NoGlutinConfigs") || why.contains("OpenGL") {
        "the graphics driver offers no OpenGL".to_string()
    } else {
        why.chars().take(300).collect()
    };
    format!("The window of GoSync cannot open: {why}\n{NO_WINDOW}")
}

/// Tells it in the terminal, and as a message on the desktop: whoever starts
/// GoSync from the menu sees no terminal.
pub fn say(text: &str) {
    eprintln!("{text}");
    let _ = notify_rust::Notification::new()
        .summary("GoSync")
        .appname("GoSync")
        .body(text)
        .timeout(notify_rust::Timeout::Never)
        .show();
}

#[cfg(test)]
mod tests {
    use super::*;

    const UBUNTU: &str = "NAME=\"Foo\"\nID=foo\nID_LIKE=\"ubuntu debian\"\n";

    #[test]
    fn nothing_is_said_when_all_is_there() {
        assert_eq!(explain(X11, UBUNTU, |_| true), None);
        // One way to draw is enough.
        assert_eq!(explain(X11, UBUNTU, |f| f != "libEGL.so.1"), None);
        assert_eq!(explain(X11, UBUNTU, |f| f != "libGL.so.1"), None);
    }

    #[test]
    fn says_which_package_is_missing() {
        let no_xkb = |f: &str| !f.starts_with("libxkbcommon");
        let on = |system| explain(X11, system, no_xkb).unwrap();
        assert_eq!(
            on(UBUNTU),
            "The window of GoSync cannot open, because some libraries are \
                missing: libxkbcommon.so.0, libxkbcommon-x11.so.0\nThis \
                installs it:\n  sudo apt install libxkbcommon-x11-0 \
                libxkbcommon0"
        );
        // Both are in one package there.
        assert!(on("ID=freebsd\n")
            .ends_with("\n  pkg install libxkbcommon     (as root)"));
        assert!(on("ID=fedora").contains("dnf install libxkbcommon lib"));
        assert!(on("ID=arch").contains("pacman -S libxkbcommon lib"));
        assert!(on("ID=gentoo").contains("package manager of your system"));
    }

    #[test]
    fn a_missing_driver_is_explained() {
        let t = failed("NoGlutinConfigs(ConfigTemplate { .. })");
        assert!(t.contains("no OpenGL") && t.contains("gosync start"));
        assert!(!t.contains("ConfigTemplate"));
    }

    #[test]
    fn finds_libraries() {
        assert!(!loads("libthis-does-not-exist.so.1"));
        let c = if cfg!(target_os = "freebsd") {
            "libc.so.7"
        } else {
            "libc.so.6"
        };
        assert!(loads(c));
    }
}
