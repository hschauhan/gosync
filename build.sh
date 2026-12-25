#!/bin/sh
# Builds GoSync on Linux and FreeBSD, and installs it if you like.
set -eu
usage="usage: ./build.sh [--install | --uninstall]
  (nothing)     only build it
  --install     build it and put it into your menu, or update it there
  --uninstall   remove it again; your files and settings stay"

cd "$(dirname "$0")"
program=$HOME/.local/bin/gosync
menu=$HOME/.local/share/applications
icons=$HOME/.local/share/icons/hicolor
built=${CARGO_TARGET_DIR:-target}/release/gosync

# The oldest Rust that can build GoSync.
rust=1.95

fail() {
    printf '%s\n' "$@" >&2
    exit 1
}

have() {
    command -v "$1" >/dev/null 2>&1
}

# Says how to get what is missing. Nothing is installed without the user.
packages() {
    system=
    if [ -r /etc/os-release ]; then
        system=$(. /etc/os-release && echo " ${ID:-} ${ID_LIKE:-} ")
    fi
    rustup="curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh"
    case $system in
    *" freebsd "*)
        echo "  pkg install rust libxkbcommon     (as root)"
        ;;
    *" debian "* | *" ubuntu "*)
        echo "  sudo apt install build-essential curl libxkbcommon-x11-0"
        echo "  $rustup"
        ;;
    *" fedora "*)
        echo "  sudo dnf install gcc curl libxkbcommon-x11"
        echo "  $rustup"
        ;;
    *" arch "*)
        echo "  sudo pacman -S base-devel rustup libxkbcommon-x11"
        echo "  rustup default stable"
        ;;
    *)
        echo "  a C compiler and libxkbcommon-x11, from your system"
        echo "  $rustup"
        ;;
    esac
}

# Stops with an explanation if GoSync cannot be built here.
check() {
    # rustup puts cargo here; terminals that are open already do not know it
    PATH=$PATH:$HOME/.cargo/bin
    have cargo && have rustc ||
        fail "Rust is missing. This installs all that GoSync needs:" \
            "$(packages)"
    now=$(rustc --version | cut -d' ' -f2)
    [ "${now%%.*}" -gt "${rust%%.*}" ] ||
        [ "$(echo "$now" | cut -d. -f2)" -ge "${rust#*.}" ] ||
        fail "GoSync needs Rust $rust or later, and this is $now." \
            "This installs all that GoSync needs:" "$(packages)"
    have cc ||
        fail "A C compiler is missing. This installs all that GoSync needs:" \
            "$(packages)"
}

# The window needs this library, which small desktops do not always have.
check_window() {
    all=-r
    [ "$(uname)" != Linux ] || all=-p
    list=$(PATH=$PATH:/sbin:/usr/sbin ldconfig $all 2>/dev/null) || return 0
    case $list in
    *xkbcommon-x11* | "") ;;
    *)
        echo "The window needs one more library, libxkbcommon:"
        packages
        ;;
    esac
}

# Desktops keep lists of programs and icons, and miss new ones without this.
refresh() {
    if have update-desktop-database; then
        update-desktop-database -q "$menu" || true
    fi
    for c in gtk4-update-icon-cache gtk-update-icon-cache; do
        if have $c; then
            $c -qtf "$icons" || true
            break
        fi
    done
}

# Ends the GoSync that is running, and waits for it. "gosync status" gives 3 if
# there is none.
stop() {
    "$program" stop >/dev/null 2>&1 || return 1
    n=0
    while "$program" status >/dev/null 2>&1 || [ $? != 3 ]; do
        n=$((n + 1))
        [ $n -lt 60 ] || return 1
        sleep 1
    done
}

install_files() {
    # Swapped in at once, because the old one may be running.
    mkdir -p "$(dirname "$program")" "$menu"
    cp "$built" "$program.new"
    chmod 755 "$program.new"
    mv -f "$program.new" "$program"
    for s in 16 32 64 512; do
        from=assets/GoSyncIcon-$s.png
        [ $s != 512 ] || from=assets/GoSyncIcon.png
        mkdir -p "$icons/${s}x$s/apps"
        cp "$from" "$icons/${s}x$s/apps/gosync.png"
    done
    mkdir -p "$icons/scalable/apps"
    cp assets/gosync.svg "$icons/scalable/apps/gosync.svg"
    cat > "$menu/gosync.desktop" <<END
[Desktop Entry]
Type=Application
Name=GoSync
GenericName=Google Drive Sync
Comment=Keep Google Drive in sync with this computer
Exec="$program"
Icon=gosync
Terminal=false
Categories=Network;FileTransfer;
Keywords=google;drive;cloud;sync;
StartupWMClass=gosync
END
    refresh
}

# A GoSync that is running is still the old version.
restart() {
    state=$("$program" status --json 2>/dev/null) || [ $? != 3 ] || return 0
    case $state in
    *'"window": true'*)
        if stop; then
            nohup "$program" --hidden >/dev/null 2>&1 &
            echo "The running GoSync was restarted. Look for it in the tray."
            return
        fi
        ;;
    esac
    echo "GoSync is still running in the old version. Please quit it and" \
        "start it again."
}

[ $# -le 1 ] || fail "$usage"
case ${1:-} in
"" | --install)
    [ "${1:-}" != --install ] || [ "$(id -u)" != 0 ] ||
        fail "Please run this as yourself, not as root: GoSync is installed" \
            "only for the user who runs it."
    check
    cargo build --release
    if [ $# = 0 ]; then
        echo "GoSync is built: $built"
        echo "To put it into your menu: ./build.sh --install"
    else
        install_files
        echo "GoSync is installed. You find it in the menu, under Internet."
        restart
    fi
    check_window
    ;;
--uninstall)
    if [ -x "$program" ]; then
        stop || true
    fi
    rm -f "$program" "$menu/gosync.desktop" "$icons/scalable/apps/gosync.svg"
    for s in 16 32 64 512; do
        rm -f "$icons/${s}x$s/apps/gosync.png"
    done
    refresh
    echo "GoSync is removed. Your files and settings are still there."
    ;;
-h | --help) echo "$usage" ;;
*) fail "$usage" ;;
esac
