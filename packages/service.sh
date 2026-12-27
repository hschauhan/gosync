# For the packages on Linux: gosyncd runs for every user who
# is signed in, and waits until they have set it up.
each_user() {
    # Not every system has a D-Bus for each user, but systemd has this socket.
    loginctl list-users --no-legend 2>/dev/null | while read -r id who _; do
        [ "$id" != 0 ] && [ -S "/run/user/$id/systemd/private" ] || continue
        runuser -u "$who" -- env XDG_RUNTIME_DIR="/run/user/$id" \
            systemctl --user "$@" >/dev/null 2>&1 || true
    done
}
service_on() {
    [ -d /run/systemd/system ] || return 0
    each_user daemon-reload
    # Only once: whoever switches it off later has the last word.
    if [ -e /var/lib/gosync/enabled ]; then
        each_user try-restart gosyncd.service
    else
        systemctl --global enable gosyncd.service >/dev/null 2>&1 || true
        mkdir -p /var/lib/gosync
        : > /var/lib/gosync/enabled
        each_user start gosyncd.service
    fi
}
service_off() {
    [ -d /run/systemd/system ] || return 0
    each_user stop gosyncd.service
    systemctl --global disable gosyncd.service >/dev/null 2>&1 || true
    rm -rf /var/lib/gosync
}
