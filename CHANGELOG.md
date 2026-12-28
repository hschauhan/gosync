# Changelog

Two things about each release: what's new, and what's fixed.

## 1.0.0-alpha.3 (not released yet)

### What's new

Nothing so far.

### What's fixed

Nothing so far.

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
