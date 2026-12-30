// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Files on demand in the right-click menu of Thunar and Nautilus.
//!
//! The file manager loads this library into itself. So it is small, never waits
//! long, and knows nothing: it asks gosyncd what to offer, and tells it what was
//! chosen. The functions of the file manager are looked up while it runs, so
//! that one library fits both, and nothing else is needed to build it.
#![cfg(unix)]

mod ask;
mod host;
