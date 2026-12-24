<img src="assets/GoSyncIcon-64.png" alt="" align="left" hspace="8">

# GoSync

A Google Drive sync client, being rewritten in Rust to replace the Python version.
Meant for FreeBSD, Linux, Windows and macOS.

> [!WARNING]
> ## No warranty. Use at your own risk.
> GoSync is provided "as is", without warranty of any kind. As far as the law
> allows, the authors are not responsible for any damage from using it, including
> lost or damaged files. Syncing is not a backup: keep a separate copy of files
> you cannot lose. See sections 11 and 12 of the [LICENSE](LICENSE).

**Status: early.** Signing in and syncing are written and tested against a
stand-in for Google's servers, and are being tried with a real Google Drive.
So far GoSync has only been built and tested on FreeBSD.

    cargo run --release            # the window; closing it leaves the tray icon
    cargo run --release -- --demo  # a pretend Drive with made-up files

| Part | State |
|---|---|
| Sync engine (`crates/gosync-core`) | working |
| Google sign-in and Drive API v3 (`crates/gosync-google`) | working, on trial with a real Drive |
| Window and tray icon (`crates/gosync-app`) | working |
| Windows and macOS | written for, never tried |

## Without a window

For servers, and for computers without a desktop. Not on Windows yet.

    gosync login --key client_secret.json   # sign in, with a browser on any computer
    gosync setup                            # what to sync, and how
    gosync --headless                       # sync until stopped
    gosync status                           # also --watch and --json

The browser may be on another computer. It then ends on a page that cannot load;
paste the address of that page into the terminal. The exit code of `gosync status`
is 0 if all is well, 1 if GoSync needs you and 3 if it is not running. It also
works while the window is open. `gosync --help` lists the other commands.

## Not taking up the whole connection

Under Settings you choose how many files are downloaded at the same time (1 to
10), and a limit for all downloads and for all uploads together. Changes count at
once, also for files that are on their way. In a terminal:

    gosync limit                 # shows the limits
    gosync limit down 2M         # 2 MB/s; also 500K, or off
    gosync limit up 300K
    gosync limit files 6         # downloads at the same time

## The Google key

Every app needs a key from Google. To build GoSync with one, so that users only
have to sign in:

    GOSYNC_CLIENT_ID=... GOSYNC_CLIENT_SECRET=... cargo build --release

Without it, GoSync guides each user through making their own.
The sign-in is stored in the user's settings folder, in a file only they can read.

The Python version (0.53) is kept in the branch `python-0.x`.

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

## Tests

    cargo test --release

`tests/random.rs` makes random edits on both sides with crashes, lost connections
and edits in the middle of a sync, then checks that both sides match and that no
text was lost. Set `GOSYNC_RUNS=30000` for a longer run.

## License

Some libraries GoSync uses (winit, glutin) are under the Apache License 2.0, which
fits GPL version 3 but not version 2. So the source code is "version 2 or later",
and built programs that are passed on are under version 3 or later.

The Noto Sans fonts in `assets/fonts` are under the SIL Open Font License, see `OFL.txt` there.

GPL version 2 or later, see `LICENSE`.
Copyright (c) 2015 - 2026 Himanshu Chauhan
