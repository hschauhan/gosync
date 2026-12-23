<img src="assets/GoSyncIcon-64.png" alt="" align="left" hspace="8">

# GoSync

A Google Drive sync client, being rewritten in Rust to replace the Python version.
Meant for FreeBSD, Linux, Windows and macOS.

**Status: demo only.** The window, the tray icon and the sync engine work, but only
with a pretend Drive and made-up files. It cannot talk to Google yet.
So far it has only been built and tested on FreeBSD.

    cargo run --release            # the window; closing it leaves the tray icon
    cargo run --release -- --hidden

| Part | State |
|---|---|
| Sync engine (`crates/gosync-core`) | working, tested |
| Google Drive connection (API v3) | next |
| Window and tray icon (`crates/gosync-app`) | working as a demo |
| Choosing which folders to sync | working |
| Windows and macOS | written for, never tried |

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

The Noto Sans fonts in `assets/fonts` are under the SIL Open Font License, see `OFL.txt` there.

GPL version 2 or later, see `LICENSE`.
Copyright (c) 2015 - 2026 Himanshu Chauhan, Alain Robillard
