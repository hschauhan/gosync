#!/bin/sh
# Makes a package of GoSync: for FreeBSD on FreeBSD, for Debian and Fedora on
# Linux. Build it first: cargo build --release
#
# With "server", it makes gosync-server, for computers without a screen: GoSync
# without gosync-window. It needs none of the libraries of the window, and has no
# menu entry.
# Only one of the two can be installed.
#
# The plugins for Dolphin need KDE Frameworks to be built, maybe on another
# computer with the same system:
#     cmake -S dolphin -B target/dolphin -DCMAKE_BUILD_TYPE=Release \
#         -DCMAKE_INSTALL_PREFIX=/usr      (on FreeBSD: /usr/local)
#     cmake --build target/dolphin
#     DESTDIR=$PWD/target/dolphin-files cmake --install target/dolphin
# The packages for Linux also need those for KDE Frameworks 5: the same again, in
# target/dolphin5 and with -DKF=5. Build them on the oldest system.
# The package takes them from target/dolphin-files, or from the folder in DOLPHIN.
# KDE is not needed to install the package.
set -eu
usage="usage: packages/make.sh pkg | deb | rpm [server]"
cd "$(dirname "$0")/.."
top=$PWD
built=${CARGO_TARGET_DIR:-target}/release
out=$top/target/packages
dolphin=${DOLPHIN:-$top/target/dolphin-files}
site=https://github.com/hschauhan/gosync
who="Himanshu Chauhan <himanshu@thechauhan.dev>"
short="Keeps Google Drive in sync with this computer"
long="GoSync syncs both ways or only downloads, and you choose the folders. It \
has a window, a tray icon, and a mode for servers without a screen."

fail() {
    printf '%s\n' "$@" >&2
    exit 1
}

case $#,${2:-} in
1,) name=gosync other=gosync-server programs="gosync gosyncd gosync-window" ;;
2,server)
    name=gosync-server other=gosync programs="gosync gosyncd"
    short="Keeps Google Drive in sync with this server"
    long="GoSync syncs both ways or only downloads, and you choose the \
folders. This package is for computers without a screen: you use it in the \
terminal, for example over ssh. The package gosync also has a window."
    ;;
*) fail "$usage" ;;
esac
menu=libgosync_menu.so
for f in $programs $menu; do
    [ -x "$built/$f" ] || fail "Build it first: cargo build --release"
done

# 1.0.0-alpha.1 has to count as older than 1.0.0. Every system writes that in
# its own way.
version=$(sed -n 's/^version = "\(.*\)"/\1/p' crates/gosync-app/Cargo.toml |
    head -n 1)
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
mkdir -p "$out"

# Puts all files below $root$1, for example /usr. $2 is the folder of the
# licenses there, and $lib the one of the libraries.
files() {
    p=$root$1
    install -d "$p/bin" "$p/$2"
    for f in $programs; do
        install -m 755 "$built/$f" "$p/bin/"
        strip "$p/bin/$f"
    done
    install -m 644 LICENSE-MIT LICENSE-APACHE "$p/$2/"
    case $1 in
    /usr/local)
        install -d "$p/etc/rc.d"
        install -m 755 packages/gosyncd.rc "$p/etc/rc.d/gosyncd"
        ;;
    *)
        install -d "$p/lib/systemd/user"
        install -m 644 packages/gosyncd.service "$p/lib/systemd/user/"
        ;;
    esac
    [ $name = gosync ] || return 0
    # The right-click menu: one file for all file managers. Each looks for it in
    # a folder of its own.
    install -d "$p/$lib/gosync"
    install -m 755 "$built/$menu" "$p/$lib/gosync/"
    strip "$p/$lib/gosync/$menu"
    for at in thunarx-3 nautilus/extensions-4 nautilus/extensions-3.0; do
        install -d "$p/$lib/$at"
        ln -s "$1/$lib/gosync/$menu" "$p/$lib/$at/gosync-menu.so"
    done
    if [ -d "$dolphin$1" ]; then
        # FreeBSD only has the Dolphin of KDE Frameworks 6.
        versions="5 6"
        [ "$1" != /usr/local ] || versions=6
        for kf in $versions; do
            for f in overlayicon/gosync_emblems \
                kfileitemaction/gosync_actions; do
                from=$(cd "$dolphin$1" && find . -path "*/kf$kf/$f.so")
                [ -n "$from" ] || fail "kf$kf/$f.so is missing in $dolphin"
                # Not always where the system that built them has its plugins.
                to=$p/$lib/qt$kf/plugins/kf$kf/$f.so
                install -d "$(dirname "$to")"
                install -m 755 "$dolphin$1/$from" "$to"
                strip "$to"
            done
        done
    else
        echo "Without the plugins for Dolphin: see the top of make.sh" >&2
    fi
    install -m 644 assets/fonts/OFL.txt "$p/$2/LICENSE-FONTS"
    install -d "$p/share/applications"
    install -m 644 assets/gosync.desktop "$p/share/applications/"
    for s in 16 32 64 512; do
        from=assets/GoSyncIcon-$s.png
        [ $s != 512 ] || from=assets/GoSyncIcon.png
        install -d "$p/share/icons/hicolor/${s}x$s/apps"
        install -m 644 "$from" "$p/share/icons/hicolor/${s}x$s/apps/gosync.png"
    done
    install -d "$p/share/icons/hicolor/scalable/apps"
    install -m 644 assets/gosync.svg "$p/share/icons/hicolor/scalable/apps/"
    # What the file managers draw on the icons.
    for e in cloud keep; do
        e=emblem-gosync-$e
        for s in 16 24 32 48 64; do
            d="$p/share/icons/hicolor/${s}x$s/emblems"
            install -d "$d"
            install -m 644 "assets/emblems/$e-$s.png" "$d/$e.png"
        done
        d="$p/share/icons/hicolor/scalable/emblems"
        install -d "$d"
        install -m 644 "assets/emblems/$e.svg" "$d/"
    done
}

# The oldest glibc that has all GoSync needs.
glibc() {
    for f in $programs $menu; do objdump -T "$built/$f"; done | grep -o 'GLIBC_[0-9.]*' | sort -Vu | tail -n 1 |
        cut -d_ -f2
}

freebsd() {
    lib=lib
    files /usr/local share/licenses/$name
    meta=$root/meta
    mkdir "$meta"
    {
        echo "name: $name"
        echo "origin: net/$name"
        echo "version: \"$(echo "$version" | sed 's/-alpha\./.a/;s/-beta\./.b/')\""
        echo "comment: \"$short\""
        echo "desc: \"$long\""
        echo "maintainer: himanshu@thechauhan.dev"
        echo "www: $site"
        echo "prefix: /usr/local"
        echo "categories: [net]"
        echo "licenselogic: or"
        echo "licenses: [MIT, APACHE20]"
        how=" with"
        [ $name != gosync ] || window_on_freebsd
        [ $name != gosync ] || how=", in the window or with"
        demand="Files on demand are off until you switch them on. They need no \
other package,
only two things:

- The kernel module fusefs. It is part of FreeBSD, and the service gosyncd loads
  it. Without the service:

    sysrc kld_list+=fusefs
    kldload -n fusefs

- Users have to be allowed to mount file systems. This is not changed for you,
  because it is then allowed to every user of this computer, not only to GoSync:

    echo vfs.usermount=1 >> /etc/sysctl.conf
    sysctl vfs.usermount=1"
        cat <<END
messages: [{
  type: install
  message: <<EOS
To let GoSync start with this computer, for every user who sets it up:

    sysrc gosyncd_enable=YES
    service gosyncd start

Each user then signs in$how: gosync login

$demand
EOS
}, {
  type: upgrade
  message: <<EOS
If gosyncd runs as a service, change it to the new version with:

    service gosyncd restart

If not, this lets GoSync start with this computer, for every user who has set
it up:

    sysrc gosyncd_enable=YES
    service gosyncd start

$demand
EOS
}]
END
    } > "$meta/+MANIFEST"
    (cd "$root" && find usr -type f -o -type l | sed 's,^,/,') > "$root/plist"
    # Only Dolphin loads its plugins, and it brings these libraries.
    pkg -o 'SHLIB_REQUIRE_IGNORE_GLOB=libKF6*,libQt6*' \
        create -q -m "$meta" -r "$root" -p "$root/plist" -o "$out"
}

# What only the package with the window needs.
window_on_freebsd() {
    echo "deps: {"
    for d in libX11 libXcursor libXi libXrender libxcb libxkbcommon \
        libglvnd mesa-dri wayland; do
        pkg query '  "%n": {origin: "%o", version: "%v"}' "$d" ||
            fail "Please install $d first."
    done
    echo "}"
    cat <<'END'
scripts: {
  post-install: <<EOS
for c in "update-desktop-database -q /usr/local/share/applications" \
    "gtk-update-icon-cache -qtf /usr/local/share/icons/hicolor"; do
	command -v ${c%% *} >/dev/null 2>&1 && $c || true
done
EOS
  post-deinstall: <<EOS
for c in "update-desktop-database -q /usr/local/share/applications" \
    "gtk-update-icon-cache -qtf /usr/local/share/icons/hicolor"; do
	command -v ${c%% *} >/dev/null 2>&1 && $c || true
done
EOS
}
END
}

debian() {
    lib=lib/$(uname -m)-linux-gnu
    files /usr share/doc/$name
    mkdir "$root/DEBIAN"
    v=$(echo "$version" | sed 's/-/~/')-1
    cat > "$root/usr/share/doc/$name/copyright" <<END
GoSync, $site
Copyright (c) 2026 Himanshu Chauhan
License: MIT or Apache-2.0, see LICENSE-MIT and LICENSE-APACHE here.
END
    [ $name != gosync ] ||
        cat >> "$root/usr/share/doc/$name/copyright" <<END
The fonts inside the program are under the SIL Open Font License, see
LICENSE-FONTS here.
END
    needs="libc6 (>= $(glibc)), libgcc-s1"
    # For files on demand.
    likes="fuse3"
    # The libraries are loaded when the window opens. No tool finds them. Only
    # Dolphin loads its plugins, and it brings what they need.
    [ $name != gosync ] || needs="$needs, libx11-6, libx11-xcb1, libxcb1,
 libxcursor1, libxi6, libxrender1, libxkbcommon0, libxkbcommon-x11-0,
 libwayland-client0, libwayland-egl1, libegl1, libgl1"
    [ $name != gosync ] || likes="$likes, xdg-utils"
    cat > "$root/DEBIAN/control" <<END
Package: $name
Version: $v
Architecture: $(dpkg --print-architecture)
Maintainer: $who
Installed-Size: $(du -sk "$root/usr" | cut -f1)
Depends: $needs
Recommends: $likes
Conflicts: $other
Replaces: $other
Section: net
Priority: optional
Homepage: $site
Description: $short
 $long
END
    {
        printf '#!/bin/sh\nset -e\n'
        cat packages/service.sh
        echo '[ "$1" != configure ] || service_on'
    } > "$root/DEBIAN/postinst"
    {
        printf '#!/bin/sh\nset -e\n'
        cat packages/service.sh
        echo '[ "$1" != remove ] || service_off'
    } > "$root/DEBIAN/prerm"
    chmod 755 "$root/DEBIAN/postinst" "$root/DEBIAN/prerm"
    find "$root" -type d -exec chmod 755 {} +
    dpkg-deb --root-owner-group --build "$root" "$out" >/dev/null
}

fedora() {
    lib=lib64
    files /usr share/licenses/$name
    v=$(echo "$version" | sed 's/-/~/')
    needs="Recommends: fuse3" license="MIT OR Apache-2.0"
    more=
    # posttrans: at the change from gosync to gosync-server or back, the old
    # package goes after post, and switches the service off.
    scripts="%posttrans
$(cat packages/service.sh)
service_on

%preun
$(cat packages/service.sh)
[ \$1 != 0 ] || service_off
"
    # Fedora and openSUSE name packages differently, but not the files in them.
    [ $name != gosync ] || {
        needs="$needs
Requires: libX11.so.6()(64bit) libX11-xcb.so.1()(64bit)
Requires: libxcb.so.1()(64bit) libXcursor.so.1()(64bit)
Requires: libXi.so.6()(64bit) libXrender.so.1()(64bit)
Requires: libxkbcommon.so.0()(64bit) libxkbcommon-x11.so.0()(64bit)
Requires: libwayland-client.so.0()(64bit) libwayland-egl.so.1()(64bit)
Requires: libEGL.so.1()(64bit) libGL.so.1()(64bit)
Recommends: xdg-utils"
        license="(MIT OR Apache-2.0) AND OFL-1.1"
        more="/usr/bin/gosync-window
/usr/share/applications/gosync.desktop
/usr/share/icons/hicolor/*/apps/gosync.*
/usr/share/icons/hicolor/*/emblems/emblem-gosync-*
/usr/$lib/gosync
/usr/$lib/thunarx-3/gosync-menu.so
/usr/$lib/nautilus/extensions-4/gosync-menu.so
/usr/$lib/nautilus/extensions-3.0/gosync-menu.so"
        [ ! -d "$dolphin/usr" ] || more="$more
/usr/$lib/qt5/plugins/kf5/*/gosync_*.so
/usr/$lib/qt6/plugins/kf6/*/gosync_*.so"
    }
    cat > "$root.spec" <<END
Name: $name
Version: $v
Release: 1
Summary: $short
License: $license
URL: $site
Conflicts: $other
$needs

%description
$long

$scripts
%install
mkdir -p %{buildroot}
cp -a $root/usr %{buildroot}/

%files
%license /usr/share/licenses/$name
/usr/bin/gosync
/usr/bin/gosyncd
/usr/lib/systemd/user/gosyncd.service
$more
END
    rpmbuild -bb --quiet --buildroot "$root/build" \
        --define "_rpmdir $out" --define "_build_id_links none" \
        --define "_rpmfilename %{NAME}-%{VERSION}-%{RELEASE}.%{ARCH}.rpm" \
        --define "__os_install_post %{nil}" \
        --define "__requires_exclude_from ^.*/kf[56]/.*$" \
        --define "__provides_exclude_from ^.*/kf[56]/.*$" "$root.spec"
    rm -f "$root.spec"
}

case $1 in
pkg) freebsd ;;
deb) debian ;;
rpm) fedora ;;
*) fail "$usage" ;;
esac
ls -l "$out"
