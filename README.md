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
stand-in for Google's servers. They have not been used with the real Google Drive yet.
So far GoSync has only been built and tested on FreeBSD.

    cargo run --release            # the window; closing it leaves the tray icon
    cargo run --release -- --demo  # a pretend Drive with made-up files

| Part | State |
|---|---|
| Sync engine (`crates/gosync-core`) | working |
| Google sign-in and Drive API v3 (`crates/gosync-google`) | written, not tried with Google |
| Window and tray icon (`crates/gosync-app`) | working |
| Windows and macOS | written for, never tried |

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
- If a file was changed on both sides, both versions are kept.
- An edit wins over a deletion.
- Deleted files go to Drive's trash, or to `.gosync/trash` in the synced folder.
  That folder is not emptied automatically yet.
- Downloads replace the old file only once they are complete and verified.
- Deleting more than 10 items and a fifth of everything waits for approval.
- If the synced folder is missing or its disk is not mounted, nothing happens.
- It starts in download-only mode, which never changes anything on Drive.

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
