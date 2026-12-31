// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Files on demand.
//!
//! The real files are in a hidden folder, which the engine syncs. What is only
//! on Drive has a mark there. This crate shows that folder to the user, with
//! every file in its real size, and gets the content when a program reads it.
#![cfg(unix)]

pub mod arrive;
mod echo;
pub mod opened;
mod reader;
pub mod serve;
pub mod tree;

pub use arrive::Source;
pub use tree::Tree;
