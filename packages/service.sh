# For the packages of gosync-server on Linux: gosyncd runs for every user who
# is signed in, and waits until they have set it up.
each_user() {
    loginctl list-users --no-legend 2>/dev/null | while read -r id who _; do
        [ "$id" != 0 ] && [ -S "/run/user/$id/bus" ] || continue
        runuser -u "$who" -- env XDG_RUNTIME_DIR="/run/user/$id" \
            systemctl --user "$@" >/dev/null 2>&1 || true
    done
}
service_on() {
    [ -d /run/systemd/system ] || return 0
    each_user daemon-reload
    # Only once: whoever switches it off later has the last word.
    if [ -e /var/lib/gosync-server/enabled ]; then
        each_user try-restart gosyncd.service
    else
        systemctl --global enable gosyncd.service >/dev/null 2>&1 || true
        mkdir -p /var/lib/gosync-server
        : > /var/lib/gosync-server/enabled
        each_user start gosyncd.service
    fi
}
service_off() {
    [ -d /run/systemd/system ] || return 0
    each_user stop gosyncd.service
    systemctl --global disable gosyncd.service >/dev/null 2>&1 || true
    rm -rf /var/lib/gosync-server
}
