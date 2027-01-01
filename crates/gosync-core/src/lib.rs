// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! GoSync's sync engine.
//!
//! Every pass compares three things: the local folder, Google Drive, and a
//! record of how each file looked when both sides last agreed (the "base").
//! The base is what tells "I edited this" apart from "Drive changed this".

pub mod engine;
pub mod local;
pub mod plan;
#[cfg(any(feature = "pretend", debug_assertions))]
pub mod pretend;
pub mod remote;
pub mod store;
pub mod sum;
pub mod turn;
pub mod unsent;

pub use engine::{
    Active, Deletes, Engine, FolderInfo, Known, Lanes, Mode, Options, Progress,
    Report, SyncError, Whole,
};
pub use local::{Look, Looking};
pub use plan::{
    is_kept, Action, BothChanged, NameRules, OneSide, Picks, Rules,
};
pub use remote::{Changes, Kind, Remote, RemoteError, RemoteFile, Transfer};
pub use sum::SumKind;
pub use unsent::{Sends, Unsent};
