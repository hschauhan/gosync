#!/bin/sh
# Makes the pictures for the README, with an account that does not exist. Needs
# a screen (X11), xwininfo, xprop, xwd and ffmpeg. Your own GoSync, its settings
# and your files are not touched.
set -eu
cd "$(dirname "$0")/.."
cargo build --features gosync-app/pictures -p gosync-app
gosync=${CARGO_TARGET_DIR:-target}/debug/gosync
home=$(mktemp -d)
trap 'rm -rf "$home"' EXIT

# picture NAME WORDS: starts GoSync with these words and saves its window. One
# after the other, because a window that covers another would be in the picture.
picture() {
    env HOME="$home" XDG_CONFIG_HOME="$home/config" \
        XDG_DATA_HOME="$home/data" XDG_CACHE_HOME="$home/cache" \
        XAUTHORITY="${XAUTHORITY:-$HOME/.Xauthority}" \
        WINIT_X11_SCALE_FACTOR=1.5 GOSYNC_SHOW="real $2" \
        "$gosync" --demo &
    pid=$!
    sleep 6 # until the speed is known
    for id in $(xwininfo -root -tree | awk '/"GoSync"/ { print $1 }'); do
        if xprop -id "$id" _NET_WM_PID 2>/dev/null | grep -qw "$pid"; then
            xwd -silent -id "$id" | ffmpeg -loglevel error -y \
                -f xwd_pipe -i - -pix_fmt rgb24 "docs/pictures/$1.png"
        fi
    done
    kill "$pid"
    wait "$pid" 2>/dev/null || true
}

picture downloading "light downloading"
picture uploading "light uploading"
picture done "light done"
picture asking "light asking"
picture folders "light done folders"
picture account "light done account"
picture settings "light done settings"
picture dark "dark downloading"
ls -l docs/pictures
