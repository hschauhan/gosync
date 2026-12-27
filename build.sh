#!/bin/sh
# Builds GoSync on Linux and FreeBSD, and installs it if you like.
set -eu
usage="usage: ./build.sh [--install | --uninstall]
  (nothing)     only build it
  --install     build it and put it into your menu, or update it there
  --uninstall   remove it again; your files and settings stay"

cd "$(dirname "$0")"
bin=$HOME/.local/bin
program=$bin/gosync
programs="gosync gosyncd gosync-window"
menu=$HOME/.local/share/applications
icons=$HOME/.local/share/icons/hicolor
built=${CARGO_TARGET_DIR:-target}/release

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

# The menu knows the whole path, but a terminal may not look in ~/.local/bin.
# Only says so: the files of the shell belong to the user.
check_path() {
    case :$PATH: in
    *":$bin:"* | *":$bin/:"*) return 0 ;;
    esac
    # Not expanded here: the shell does it each time it starts.
    line='export PATH="$PATH:$HOME/.local/bin"'
    then="open a new terminal"
    shell=${SHELL:-sh}
    case ${shell##*/} in
    bash) file='~/.bashrc' ;;
    zsh) file='~/.zshrc' ;;
    csh | tcsh) file='~/.cshrc' line='set path = ($path ~/.local/bin)' ;;
    fish) file= line='fish_add_path ~/.local/bin' ;;
    *) file='~/.profile' then="sign in again" ;;
    esac
    echo
    echo "Your terminal does not find the command gosync yet."
    if [ -n "$file" ]; then
        echo "Add this line to $file, and $then:"
    else
        echo "Run this once:"
    fi
    echo "  $line"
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
    r=0
    "$program" quit >/dev/null 2>&1 || r=$?
    # 2: an older one, which does not know this word.
    [ $r = 2 ] || return $r
    "$program" stop >/dev/null 2>&1 || return 1
    n=0
    while "$program" status >/dev/null 2>&1 || [ $? != 3 ]; do
        n=$((n + 1))
        [ $n -lt 60 ] || return 1
        sleep 1
    done
}

install_files() {
    # Swapped in at once, because an old one may be running.
    mkdir -p "$bin" "$menu"
    for f in $programs; do
        cp "$built/$f" "$bin/$f.new"
        chmod 755 "$bin/$f.new"
        mv -f "$bin/$f.new" "$bin/$f"
    done
    for s in 16 32 64 512; do
        from=assets/GoSyncIcon-$s.png
        [ $s != 512 ] || from=assets/GoSyncIcon.png
        mkdir -p "$icons/${s}x$s/apps"
        cp "$from" "$icons/${s}x$s/apps/gosync.png"
    done
    mkdir -p "$icons/scalable/apps"
    cp assets/gosync.svg "$icons/scalable/apps/gosync.svg"
    # The whole path, because ~/.local/bin is not in every PATH.
    sed "s,^Exec=.*,Exec=\"$program\"," assets/gosync.desktop \
        > "$menu/gosync.desktop"
    refresh
}

# Ends a GoSync that is running, before the files are swapped: the new version
# may not understand the old one. $was tells how to start it again.
end_old() {
    was=
    [ -x "$program" ] || return 0
    # A window that is a front end of gosyncd notices by itself.
    r=0
    "$program" quit >/dev/null 2>&1 || r=$?
    if [ $r = 0 ]; then
        was=background
        return
    fi
    [ $r = 2 ] || return 0
    state=$("$program" status --json 2>/dev/null) || [ $? != 3 ] || return 0
    case $state in
    *'"window": true'*) was=window ;;
    *) was=background ;;
    esac
    stop || fail "GoSync is running and does not stop. Please quit it, and" \
        "run this again. Nothing was changed."
}

start_new() {
    case $was in
    window)
        nohup "$program" --hidden >/dev/null 2>&1 &
        echo "The running GoSync was restarted. Look for it in the tray."
        ;;
    background) "$program" status >/dev/null || true ;;
    esac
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
        echo "GoSync is built, in $built"
        echo "To put it into your menu: ./build.sh --install"
    else
        end_old
        install_files
        echo "GoSync is installed. You find it in the menu, under Internet."
        start_new
        check_path
    fi
    check_window
    ;;
--uninstall)
    if [ -x "$program" ]; then
        stop || true
    fi
    for f in $programs; do rm -f "$bin/$f"; done
    rm -f "$menu/gosync.desktop" "$icons/scalable/apps/gosync.svg"
    for s in 16 32 64 512; do
        rm -f "$icons/${s}x$s/apps/gosync.png"
    done
    refresh
    echo "GoSync is removed. Your files and settings are still there."
    ;;
-h | --help) echo "$usage" ;;
*) fail "$usage" ;;
esac
