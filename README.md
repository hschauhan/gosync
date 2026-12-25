<img src="assets/GoSyncIcon-64.png" alt="" align="left" hspace="8">

# GoSync

**Google Drive on your computer, for FreeBSD and Linux.** Free software, with a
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

This is a complete rewrite in Rust. The Python version (2015-2022) is deprecated
and no longer here; [this is where to find it](#the-old-python-version).

> [!WARNING]
> ## No warranty. Use at your own risk.
> GoSync is provided "as is", without warranty of any kind. As far as the law
> allows, the authors are not responsible for any damage from using it,
> including lost or damaged files. Syncing is not a backup: keep a separate copy
> of files you cannot lose. See sections 11 and 12 of the [LICENSE](LICENSE).

**This is an early version (1.0 alpha).** It has synced a large real Drive with
tens of thousands of files, but hardly anybody has tried it yet. So please start with "Download only", and [report](https://github.com/hschauhan/gosync/issues)
what goes wrong.

## Try it, without a Google account

The demo has a pretend Drive with made-up files.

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

### 2. Get GoSync and build it

    git clone https://github.com/hschauhan/gosync.git
    cd gosync
    cargo build --release

The first build downloads the libraries and takes a while: about 5 minutes on a
fast laptop, longer on an older one. It needs about 1 GB of disk space.

### 3. Start the demo

    ./target/release/gosync --demo

Press the buttons under "Try it out" to add files, edit one on both sides, delete
a lot, or lose the connection, and watch what GoSync does.

## Use it with your Google Drive

Google wants every app to have a key. GoSync does not come with one yet, so you
make your own. It is free, and you do it once.

1. Start `./target/release/gosync` and press **Use my own Google key**.
2. Press **Open Google's page**, and sign in there with the account whose Drive
   you want to sync. Create a key; if Google asks for a type, choose **Desktop
   app**. Download the key file (`client_secret_….json`).
3. Load that file in GoSync. Your browser opens for the sign-in. If it is not the
   browser you use for Google, click the right one in GoSync. Google warns
   that it has not verified the app: that is your own key. Continue, and tick the
   box for Google Drive.
4. If the Drive API is not switched on for your key, GoSync says so and opens the
   page where you press **Enable**.
   Wrong key? **Use another key** is on every page of the sign-in.
5. Answer the questions about what to sync, and press **Start**.

If Google signs you out after seven days, your key is still in testing. Open
[Audience](https://console.cloud.google.com/auth/audience) at Google and press
**Publish app**.

Closing the window leaves GoSync in the tray. To have the command `gosync`
everywhere, install it to `~/.cargo/bin`:

    cargo install --path crates/gosync-app

## Pictures

The account in these pictures is made up.

| | |
|---|---|
| ![Uploading](docs/pictures/uploading.png) **Uploads,** with speed and progress for each file | ![Up to date](docs/pictures/done.png) **What fills your Drive,** and how much of it is here |
| ![Folders](docs/pictures/folders.png) **What to sync?** Tick folders and subfolders | ![Settings](docs/pictures/settings.png) **Settings:** direction, limits, and what happens in a conflict |
| ![Asking](docs/pictures/asking.png) **A large deletion** waits for your decision | ![Dark](docs/pictures/dark.png) **Dark,** if your desktop is |

## Without a window

For servers, and for computers without a desktop:

    gosync login --key client_secret.json   # sign in, with a browser on any computer
    gosync setup                            # what to sync, and how
    gosync --headless                       # sync until stopped
    gosync status                           # also --watch and --json

The browser may be on another computer. It then ends on a page that cannot load;
paste the address of that page into the terminal. The exit code of `gosync status`
is 0 if all is well, 1 if GoSync needs you and 3 if it is not running.

These work while the window is open too:

    gosync pause                 # and: gosync resume
    gosync limit down 2M         # 2 MB/s; also 500K, or off
    gosync limit up 300K
    gosync limit files 6         # downloads at the same time
    gosync folders remove Videos # stop syncing a folder; the files stay

`gosync --help` lists all commands.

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
- Before the first sync it asks whether to only download, which never changes anything on Drive.

One gap cannot be closed fully: Drive has no "replace only if unchanged". If a file
is edited on Drive in the instant between the last check and an upload, the upload
wins. The other version should still be in Drive's version history.

## Run the tests

    cargo test --release

They need no Google account, no network and no screen. They use a pretend Drive
and a stand-in for Google's servers on your own computer.

`random.rs` makes random edits on both sides with crashes, lost connections and
edits in the middle of a sync, then checks that both sides match and that no text
was lost. A longer run:

    GOSYNC_RUNS=30000 cargo test --release --test random

## What works where

| System | State |
|---|---|
| FreeBSD 15 | passes all tests, syncs a real Drive with the window |
| Linux | tried on CachyOS (Arch): passes all tests, syncs a real Drive without a window, and the window opens on Wayland |
| Windows, macOS | written for, never tried |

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
| `crates/gosync-app` | window, tray icon and commands |

The code is formatted with `cargo fmt`. `docs/pictures.sh` makes the pictures
above.

To build GoSync with a key inside, so that users only have to sign in:

    GOSYNC_CLIENT_ID=... GOSYNC_CLIENT_SECRET=... cargo build --release

## The old Python version

GoSync was a Python program from 2015 to 2022. That version is **deprecated**: it
is no longer developed, and it has been removed from the main branch. This one is
a new program, written from scratch in Rust.

The old code is still in the branch
[`python-0.x`](https://github.com/hschauhan/gosync/tree/python-0.x):

    git clone -b python-0.x https://github.com/hschauhan/gosync.git gosync-python

or, if you have cloned GoSync already:

    git switch python-0.x      # and back: git switch master

Many thanks to the two developers who helped with the Python version:

- [Alain Robillard](https://github.com/arentoine), who wrote a large part of it
- [Elichai Turkel](https://github.com/elichai), who corrected the instructions

## License

Some libraries GoSync uses (winit, glutin) are under the Apache License 2.0, which
fits GPL version 3 but not version 2. So the source code is "version 2 or later",
and built programs that are passed on are under version 3 or later.

The Noto Sans fonts in `assets/fonts` are under the SIL Open Font License, see `OFL.txt` there.

GPL version 2 or later, see `LICENSE`.
Copyright (c) 2015 - 2026 Himanshu Chauhan
