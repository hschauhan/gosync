// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The part of GoSync that has no window: the sync in the background, the
//! settings, and the commands for a terminal.

pub mod account;
#[cfg(unix)]
pub mod autostart;
#[cfg(all(test, unix))]
mod big;
pub mod browser;
pub mod cloud;
#[cfg(unix)]
pub mod commands;
#[cfg(unix)]
pub mod control;
#[cfg(unix)]
pub mod daemon;
#[cfg(unix)]
pub mod demand;
#[cfg(any(test, feature = "pretend", debug_assertions))]
pub mod demo;
mod drives;
#[cfg(unix)]
mod emblems;
#[cfg(unix)]
pub mod files;
#[cfg(unix)]
pub mod link;
#[cfg(unix)]
pub mod master;
#[cfg(unix)]
pub mod mirror;
pub mod place;
pub mod questions;
#[cfg(all(test, unix))]
mod real;
#[cfg(debug_assertions)]
pub mod scene;
#[cfg(test)]
#[path = "../../gosync-google/tests/server/mod.rs"]
mod server;
#[cfg(test)]
#[path = "../../gosync-onedrive/tests/server/mod.rs"]
mod server_onedrive;
pub mod settings;
#[cfg(unix)]
pub mod switch;
pub mod to_send;
pub mod transfer;
pub mod tree;
pub mod usage;
pub mod watch;
pub mod words;
pub mod worker;

/// Of the installed programs. The running gosyncd can still be an older one,
/// see `control::Status::version`. For example "1.0.0-alpha.3", or before its
/// release "1.0.0-alpha.3, not released, 1a2b3c4", see build.rs.
pub const VERSION: &str = env!("GOSYNC_VERSION");

pub const USAGE: &str = "usage: gosync [--hidden]              the window
  --hidden    start in the tray
  --version   which version this is

without a window:
  gosync login [--key FILE]             sign in, with a browser on any computer
  gosync login --onedrive               the same for OneDrive, also if you use
                                        Google Drive already
  gosync setup                          choose what to sync, and how
  gosync start | stop                   sync in the background, or not
  gosync --headless                     sync in this terminal
  gosync status [--watch | --json]      what is going on
  gosync sync                           look for changes at once
  gosync folders [add | remove PATH]    show or change what is synced
  gosync on-demand [on | off]           download files when they are opened
  gosync fetch PATH...                  download these now
  gosync keep [--off] PATH...           always keep these on this computer
  gosync free PATH...                   have these on Drive only
  gosync free --auto [MONTHS | off]     do it by itself with files that were
                                        not opened for 1, 3, 6 or 12 months
  gosync free --unused                  do that now
  gosync delete --remote PATH...        delete here and on Drive
  gosync limit [down | up SPEED]        slow it down: 500K, 2M or off
  gosync limit files NUMBER             downloads at the same time, 1 to 10
  gosync deletions [allow | restore]    a large deletion that waits for you
  gosync log                            the latest changes
  gosync autostart [on | off]           start with this computer
  gosync logout                         sign out; synced files stay
  gosync quit                           end the program in the background
  gosync --version                      which GoSync is installed

With Google Drive and OneDrive, most of this is for both. To say which one:
  gosync --google | --onedrive limit down 2M";
