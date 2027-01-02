# Changelog

Two things about each release: what's new, and what's fixed.

## 1.0.0-alpha.6 (not released yet)

### What's new

Nothing yet.

### What's fixed

- **The headline says "Downloading 12 of 340"** while a folder that you have marked
  as "Always available offline" is downloaded (#126). It jumped between "Looking
  for changes" and "Everything is up to date", and GoSync compared the whole
  folder again for the files that it had just downloaded itself.
- **"Always available offline" counts at once** (#126), and no longer only when
  everything has arrived. After a restart in between, the rest is downloaded.
- "Stop syncing" stops these downloads too (#126).

## 1.0.0-alpha.5 (2027-01-02)

### What's new

- The window always shows the version, below the account. A click copies it, for a
  report (#107).

### What's fixed

- **The window can be closed on Wayland** (#110), and the icon stays in the tray.
  If GoSync starts with the desktop, only the icon appears there.
- **Small files stay on Drive** when the file manager only looks at them (#111).
  Files with an ending that it does not know were downloaded again right after
  "Free up space", or when you opened their folder.
- **Folders show the cloud again** if they contain an empty file, or if there
  are more than 20,000 files (#109). Only the icon was missing.
- **Folders get their new icon by themselves** on Linux (#117), without F5.
- **Dolphin of KDE 5** shows the clouds and has the menu too (#118), for example
  on Zorin OS 18 and Ubuntu 24.04.
- **The icon in the tray is larger** (#112), with bolder arrows.
- **FreeBSD: the package says what files on demand need** (#122), and the service
  `gosyncd` loads the kernel module for them by itself.

## 1.0.0-alpha.4 (2026-12-31)

### What's new

- **Files on demand** (#91): all your files show up in the folder with their real
  size, but take no space until you open them. A program gets each part as soon
  as it has arrived, so a film can start while it is still being downloaded.
  The setup asks whether you want that, before anything is downloaded. If you use
  GoSync already, it is off until you switch it on, in the settings or with
  `gosync on-demand on`. FreeBSD has to allow it once; GoSync says how.
  - **Always available offline** and **Free up space** are in the list of folders
    in the window, and in the right-click menu of Thunar, Nautilus and Dolphin
    (#101).
  - **Deleting in the folder never deletes on Drive** while files on demand are on.
    It only makes room here, and the file shows up again. To delete on Drive,
    choose **Delete from Google Drive** in the same menus, or run `gosync delete
    --remote PATH`. It asks first.
  - **The file manager shows where a file is** (#98, #101): a small cloud on the
    icon means that it is only on Drive, a green tick that it is always here.
  - A look into a folder downloads nothing (#99). Programs that make small pictures of
    the files, or an index of their words, only get files that are here already.
  - **Free up space by itself** (#96): files that were not opened for 1, 3, 6 or 12
    months. It is off until you choose a time in the settings, or with `gosync
    free --auto MONTHS`.
  - `gosync fetch PATH` downloads files or folders now.
  - `gosync keep PATH` always keeps them on this computer, with everything that is
    added to them later.
  - `gosync free PATH` makes room. A file is only removed from this computer if
    Drive has exactly the same one at that moment, and no program is using it.
- `gosync --version` and the settings name the commit that GoSync was built from,
  also in released versions (#89).

### What's fixed

- A large upload goes on where it stopped, also after a restart (#100). Before, it
  began again after each stop, and after many changes in the settings. If the file
  has changed meanwhile, all of it is sent.
- A large file that is being copied into the folder is left alone until it is
  finished (#102). Before, GoSync read it again and again, and said that it "keeps
  changing".
- The upload of a file stops if you delete the file meanwhile, also while other
  files are being uploaded. If you rename it, it is uploaded once and not twice
  (#103).
- On FreeBSD and Linux, the window closed by itself when it was about to show a
  notification. The sync went on (#97).
- An edit that you had undone could come back if the connection was lost at the
  wrong moment (#92).
- After a power cut, files that had just been downloaded could end up in Drive's
  trash. This happened on FreeBSD with UFS; ZFS is safe (#94).

## 1.0.0-alpha.3 (2026-12-29)

### What's new

- **GoSync works in the background.** A new program, `gosyncd`, does the
  syncing. The window and the terminal only talk to it, so you can close them
  and the sync goes on. To stop it, choose "Stop syncing" or run `gosync stop`.
  (#82)
- **It starts with the computer**, also before anybody has signed in to the
  desktop. On FreeBSD it is a normal service: `sysrc gosyncd_enable=YES`, then
  `service gosyncd start`. After an update: `service gosyncd restart`.
- **A package for servers**, without graphics libraries (#73).
- **The setup asks one question at a time**, in the window and in the terminal.
  Nothing is chosen for you.
- **It asks before syncing into a folder that has files in it.**
- **It asks before the change from "Download only" to "Both ways"**, and shows
  what would go to Drive: new, changed, moved and deleted files. Before, all of
  that was sent at once.
- **Changes in your folder are noticed at once**, because the system reports them
  (FreeBSD 15 and Linux). GoSync no longer looks at every file again and again,
  which saves battery. A regular look stays, in case a report is lost.
- `gosync status` shows the storage used on Drive.
- `gosync status` says for each file whether it is downloading or uploading
  (#82).
- `gosync --version` and the settings show which version it is. If it isn't
  released yet, they say so, and name the commit it was built from.

### What's fixed

- Unplugging a drive that is mounted inside the synced folder deleted its files
  on Google Drive. Folders on another drive are not synced any more, and GoSync
  tells you so (#79). If you have such a folder, plug the drive in before you
  start this version for the first time.
- A click on "Sync now" could pause GoSync by accident, because another button
  moved into its place when a sync started by itself (#78).
- A file that you saved while many small files were being downloaded was only
  uploaded after the last of them (#80).
- If the disk was full when GoSync started, the sync stopped for good. Now it
  goes on by itself within half a minute when there is room again (#84).

## 1.0.0-alpha.2 (2026-12-27)

### What's new

Nothing. This version only fixes errors.

### What's fixed

- A replaced file with exactly the same size and time went unnoticed, and could
  be overwritten later (#75).
- "Please sign in again" although the sign-in was still valid (#76).
- Deleted folders came back if they contained `Thumbs.db` or a similar system
  file (#71).

## 1.0.0-alpha.1 (2026-12-26)

### What's new

- The first version of the new GoSync, for FreeBSD and Linux: a window, a tray
  icon, and a mode for servers without a screen.
- Syncs both ways, or download only. You choose the folders.
- Packages for FreeBSD, Debian, Ubuntu and Fedora.
- The license is MIT or Apache 2.0, whichever you prefer.

### What's fixed

Nothing. This is the first version.
