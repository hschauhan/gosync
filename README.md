<img src="assets/GoSyncIcon-64.png" alt="" align="left" hspace="8">

# GoSync

**Google Drive or OneDrive on your computer, for FreeBSD and Linux.** Free software, with a
window, a tray icon, and a mode for servers without a screen.

![GoSync downloading four files at once](docs/pictures/downloading.png)

- **Both ways, or download only.** Download only never changes anything on Drive.
- **You choose the folders,** down to single subfolders.
- **Several files at once,** 1 to 10, with speed limits for down and up.
- **Goes on where it stopped** after a restart or a lost connection.
- **Checks every file** against Drive's checksum, in both directions.
- **Asks before it does harm:** a large deletion waits for your answer, and
  deleted files go to the trash.
- **Works without a window,** for example over ssh on a server.

**This is an early version (1.0 alpha).** It has synced a large real Drive with
tens of thousands of files, but hardly anybody has tried it yet. So please start
with "Download only", and [report](https://github.com/hschauhan/gosync/issues)
what goes wrong. There is [no warranty](#no-warranty-and-license).

The newest release is **1.0.0-alpha.4**. `master` is the coming
**1.0.0-alpha.5**, which is not released yet. What's new and what's fixed in each
version is in the [changelog](CHANGELOG.md).

## Install it

**The easy way:** download the package for your system from the
[release page](https://github.com/hschauhan/gosync/releases), then run this in
the folder where it is. The package installs everything GoSync needs, and puts
it into your menu, under **Internet**.

| System | Command |
|---|---|
| FreeBSD 15 | `pkg install ./gosync-1*.pkg` (as root) |
| Debian, Ubuntu, Linux Mint | `sudo apt install ./gosync_*_amd64.deb` |
| Fedora | `sudo dnf install ./gosync-1*.x86_64.rpm` |

**For a server without a screen,** take the package `gosync-server` instead. It
has the same commands, but does not install any graphics libraries:

| System | Command |
|---|---|
| FreeBSD 15 | `pkg install ./gosync-server-*.pkg` (as root) |
| Debian, Ubuntu | `sudo apt install ./gosync-server_*_amd64.deb` |
| Fedora | `sudo dnf install ./gosync-server-*.x86_64.rpm` |

Then go on [here](#without-a-window). Only one of the two packages can be
installed. To change from one to the other, remove the first one (on Debian and
Ubuntu, that happens by itself). Your settings, the sign-in and the files stay.

The packages are for 64-bit Intel and AMD computers. Everywhere else, and for the
newest code, build it yourself:

## Build it yourself

### 1. Install Rust and a C compiler

GoSync needs **Rust 1.95 or later**.

| System | Command |
|---|---|
| FreeBSD | `pkg install git rust libxkbcommon` |
| Debian, Ubuntu | `sudo apt install git build-essential curl libxkbcommon-x11-0` |
| Fedora | `sudo dnf install git gcc curl libxkbcommon-x11` |
| Arch | `sudo pacman -S git base-devel rustup libxkbcommon-x11 && rustup default stable` |

`libxkbcommon` is for the window. Most desktops have it already, but a small one
may not, and then the window does not open.

The Rust in Debian, Ubuntu and Fedora is often too old. Get it from
[rustup.rs](https://rustup.rs) there, and open a new terminal afterwards:

    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh

`rustc --version` shows which one you have.

### 2. Build and install GoSync

    git clone https://github.com/hschauhan/gosync.git
    cd gosync
    ./build.sh --install

If you have installed the package, remove that first. This builds GoSync and puts
it into your menu, under **Internet**. The first time takes a while: about 5 minutes on a fast laptop, longer on an older one. It needs
about 1 GB of disk space.

| | |
|---|---|
| Update | `git pull && ./build.sh --install` |
| Remove | `./build.sh --uninstall` (your files and settings stay) |
| Only build | `./build.sh` |

## Use it with your Google Drive

Google wants a key for every app. You make your own: it is free, takes a minute,
and you do it once.

1. Press **Sign in with Google**, then **Open Google's page**. If that opens in the
   wrong browser, click the right one in GoSync. Be signed in there with the
   account whose Drive you want to sync: the key works only with that one.
2. On Google's page, choose **Desktop app**, accept the terms, and press
   **Continue**, then **Download JSON**.
3. GoSync finds the file in your downloads and opens the sign-in. Allow access to
   Google Drive.
4. If the Drive API is not switched on for your key, GoSync says so and opens the
   page where you press **Enable**.
5. GoSync asks what to sync and how, one question at a time. Nothing is
   downloaded until you press **Start** at the end.

Something wrong? **Use another key** is on every page of the sign-in, and
**Sign out** lets you start over with another account.

### Or with OneDrive

Press **Sign in with Microsoft**, or run `gosync login --onedrive`. You need no key.
It works with personal Microsoft accounts, not with those of a company or a school.

### Or with both

Press **Add OneDrive** (or **Add Google Drive**) in the sidebar. Each drive has its own
folder, account and settings, and you switch between them at the top of the sidebar.
Neither folder can be inside the other. In a terminal, most commands are for both;
where GoSync has to know which one, it says so:

    gosync --onedrive limit down 2M

Closing the window leaves GoSync in the tray. **Close GoSync** there takes the icon
away too, and the sync goes on. To stop that, choose **Stop syncing**.

GNOME has no tray unless you add one. There, closing the window closes it for good,
and the sync goes on without messages. Open GoSync again to see how it is doing.

## Pictures

The account in these pictures is made up.

| | |
|---|---|
| ![Uploading](docs/pictures/uploading.png) **Uploads,** with speed and progress for each file | ![Up to date](docs/pictures/done.png) **What fills your Drive,** and how much of it is here |
| ![Folders](docs/pictures/folders.png) **What to sync?** Tick folders and subfolders | ![Settings](docs/pictures/settings.png) **Settings:** direction, limits, and what happens in a conflict |
| ![Asking](docs/pictures/asking.png) **A large deletion** waits for your decision | ![Dark](docs/pictures/dark.png) **Dark,** if your desktop is |

## Without a window

For servers, and for computers without a desktop. The program is
`~/.local/bin/gosync`; if your terminal does not find `gosync`, use that path.

    gosync login --key client_secret.json   # sign in, with a browser on any computer
    gosync setup                            # what to sync, and how
    gosync status                           # also --watch and --json
    gosync stop                             # stop syncing; and: gosync start

The work is done by `gosyncd`, a small program that is always there in the
background. `gosync` is its front end: it asks `gosyncd` for everything, and starts it
if it is missing. You can close the terminal, and the sync goes on. Until you have
signed in and chosen what to sync, and after `gosync stop`, `gosyncd` just waits.
`gosync quit` ends it.

On FreeBSD, the service works like `sshd`: one `gosyncd` runs as root. It syncs
nothing itself, and starts one for each user who uses GoSync, which gives up root
and becomes that user.

The window is a front end too. It shows the same as `gosync status`, and what you
change in one place shows up in the other.

**Starting with the computer** comes with the packages:

| System | |
|---|---|
| Linux with systemd | On by itself: `gosync setup` arranges it. The log is in `journalctl --user -u gosyncd` |
| FreeBSD | As root, once for all users: `sysrc gosyncd_enable=YES`, then `service gosyncd start` |

After `gosync autostart off`, GoSync waits after a restart until you run `gosync
start`. Each user decides that.

The browser may be on another computer. It then ends on a page that cannot load;
paste the address of that page into the terminal. The exit code of `gosync status`
is 0 if all is well, 1 if GoSync needs you and 3 if `gosyncd` cannot be started.

These work while the window is open too:

    gosync stop                  # and: gosync start
    gosync limit down 2M         # 2 MB/s; also 500K, or off
    gosync limit up 300K
    gosync limit files 6         # downloads at the same time
    gosync folders remove Videos # stop syncing a folder; the files stay

`gosync --help` lists all commands.

## Files on demand

Your Drive is larger than your disk? Then switch this on. All files show up in the
folder with their real size, but take no space until you open them.

The setup asks about it before anything is downloaded, in the window and with
`gosync setup`. Later, the switch is in the settings. When it is on, each folder in "What to
sync?" has a menu with **Always available offline**, **Free up space** and **Delete
from Google Drive**. The same three are in the right-click menu of Thunar (Xfce),
Nautilus (GNOME) and Dolphin (KDE), for files too. They come with the packages; start
the file manager again after the installation.

In the terminal:

    gosync on-demand on
    gosync fetch Videos/2025     # download it now
    gosync keep Documents        # always keep it here, also what is added later
    gosync keep --off Documents
    gosync free Videos           # have it on Drive only
    gosync free --auto 3         # do that by itself: not opened for 3 months
    gosync delete --remote Old   # delete it here and on Drive
    gosync on-demand off         # downloads everything that is missing

**FreeBSD** has to allow it once. As root:

    sysrc kld_list+=fusefs
    kldload -n fusefs
    echo vfs.usermount=1 >> /etc/sysctl.conf
    sysctl vfs.usermount=1

The last two lines let every user of this computer mount file systems, not only
GoSync. **Linux** needs the package `fuse3`, which comes with GoSync's packages.

Good to know:

- **Deleting in the folder deletes nothing on Drive.** It only makes room here: the
  file shows up again and takes no space. To delete it on Drive too, choose
  "Delete from Google Drive" or run `gosync delete --remote PATH`. It asks first,
  and Google keeps the file in Drive's trash for 30 days. After you switch files
  on demand off, deleting still leaves Drive alone, until you change that in the
  settings.
- In Thunar and Nautilus, a small dashed cloud on the icon means that a file is only on
  Drive. A green tick means "Always available offline". A folder has the cloud if
  nothing in it is here.
- Files that are only on Drive have no preview picture, and a search of the desktop
  does not know their words. Otherwise a look into a folder would download all of
  it.
- What you have opened stays here until you free it. GoSync can do that by itself
  with files that were not opened for 1, 3, 6 or 12 months: see "Free up space by
  itself" in the settings. It counts from the day files on demand were switched
  on. A backup or a search opens files too.
- Lock files that programs make next to an open document are not sent.
- The folder has no trash of its own.
- Without a connection, everything that is here works. Opening anything else gives
  an error at once.
- `gosync free` removes a file only if Drive has exactly the same one at that
  moment, and no program is using it. Otherwise it stays, and GoSync says why.
- Programs that read every file download every file: searching inside files,
  backups, and previews of pictures in a file manager.
- The real files are in a hidden folder beside the synced one, for example in
  `~/.Google Drive.gosync`. Do not change anything there. While `gosyncd` is not
  running, the synced folder is empty; your files are safe in the hidden one.
- Before you sign out or remove GoSync, run `gosync on-demand off`.

## How it keeps files safe

- It remembers how every file looked when both sides last agreed, so it can tell
  "edited here" from "changed on Drive".
- If a file was changed on both sides, you decide what happens: keep both versions, the newer one, or always the one from one side. GoSync asks before the first sync.
- An edit wins over a deletion.
- Deleted files go to Drive's trash, or to `.gosync/trash` in the synced folder.
  That folder is not emptied automatically yet.
- Downloads replace the old file only once they are complete and their checksum is right.
- After an upload, Drive's checksum is compared with the file. If it differs, the file is sent again.
- Deleting more than 10 items and a fifth of everything waits for approval.
- If the synced folder is missing or its disk is not mounted, nothing happens.
- A folder inside it that is on another drive is not synced, and neither are links.
  So nothing is deleted on Drive when that drive is unplugged.
- Before the first sync it asks whether to only download, which never changes anything on Drive.

One gap cannot be closed fully: Google Drive has no "replace only if unchanged". If a file
is edited on Drive in the instant between the last check and an upload, the upload
wins. The other version should still be in Drive's version history. OneDrive does
have it, so there this cannot happen.

OneDrive does not allow every name, and takes "Letter" and "letter" for the same.
Such files stay on this computer, and GoSync says which. It never renames a file by
itself.

## Run the tests

    cargo test --release

They need no account, no network and no screen. They use a pretend Drive and
stand-ins for the servers of Google and Microsoft on your own computer.

`random.rs` makes random edits on both sides with crashes, lost connections and
edits in the middle of a sync, then checks that both sides match and that no text
was lost. A longer run:

    GOSYNC_RUNS=30000 cargo test --release --test random

## What works where

| System | State |
|---|---|
| FreeBSD 15 | passes all tests, syncs a real Drive with the window |
| Linux | tried on CachyOS (Arch): passes all tests, syncs a real Drive without a window, and the window opens on Wayland |
| macOS | written for, never tried |
| Windows | not yet: `gosyncd` needs a Unix so far |

Google Docs, Sheets and Slides stay online: they are not files that can be
copied.

## Report a problem

Please open an [issue](https://github.com/hschauhan/gosync/issues) with your
system, what you did, and what the window or `gosync status` says. Look through
the text first: it can contain names of your files. Never post your key file or
anything from `~/.config/gosync`.

## For developers

| Folder | What is in it |
|---|---|
| `crates/gosync-core` | the sync engine; knows nothing about Google |
| `crates/gosync-google` | sign-in and Drive API v3 |
| `crates/gosync-onedrive` | sign-in with Microsoft, and the OneDrive part of Microsoft Graph |
| `crates/gosync-folder` | Files on demand: shows files that are only on Drive |
| `crates/gosync-menu` | the right-click menu of Thunar and Nautilus |
| `crates/gosync-service` | `gosyncd` and the commands of `gosync`; knows nothing about windows |
| `crates/gosync-app` | `gosync-window`: window and tray icon |

The code is formatted with `cargo fmt`. A debug build can play with a pretend
Drive: `cargo run --bin gosync-window -- --demo`. A release build does not have that. `docs/pictures.sh` makes the pictures
above.

To build GoSync with a key inside, so that users only have to sign in:

    GOSYNC_CLIENT_ID=... GOSYNC_CLIENT_SECRET=... cargo build --release

Signing in with Microsoft needs the ID of a registration. Without it, there is no
button for OneDrive:

    GOSYNC_ONEDRIVE_ID=... cargo build --release

## Thanks

Many thanks to the two developers who helped GoSync in its earlier years:

- [Alain Robillard](https://github.com/arentoine)
- [Elichai Turkel](https://github.com/elichai)

## No warranty and license

**NO WARRANTY.** This is alpha software, provided "as is", without warranty of any
kind. To the extent permitted by law, the developers are not liable for any
damages, including loss of data. The two licenses below say the same in more
detail.

**License.** GoSync is free software. You can use it under either of these two
licenses, whichever you prefer:

- [MIT license](LICENSE-MIT)
- [Apache License, version 2.0](LICENSE-APACHE)

The Noto Sans fonts in `assets/fonts` are under the SIL Open Font License, see
`OFL.txt` there.

**Contributions** are welcome, see [CONTRIBUTING.md](CONTRIBUTING.md). Unless you
say otherwise, whatever you send for GoSync is under both licenses as well,
without any further conditions.

Copyright (c) 2026 Himanshu Chauhan
