// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the engine needs from a cloud drive.

use crate::sum::{self, SumKind};
use std::fmt;
use std::fs::File;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::Arc;

/// What an item on Drive is, as far as syncing is concerned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Folder,
    File,
    /// Google Docs, shortcuts and anything else without plain file content.
    Other,
}

/// An item on Drive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteFile {
    pub id: String,
    pub name: String,
    /// The ID of the folder it is in. None if it lies outside "My Drive".
    pub parent: Option<String>,
    pub kind: Kind,
    /// The checksum, of the kind that this drive has. Folders and Google Docs
    /// have none.
    pub md5: Option<String>,
    pub size: u64,
    /// Milliseconds since 1970.
    pub modified_ms: i64,
    /// In the trash, itself or with a folder above it.
    pub trashed: bool,
}

impl RemoteFile {
    /// Whether the content is still the one that was noted with this checksum
    /// and this date.
    pub fn has_version(&self, sum: &str, modified_ms: i64) -> bool {
        self.md5.as_deref().is_some_and(|m| {
            // The date only counts beside a weak checksum: Google changes it
            // without a new version.
            m == sum && !sum::is_weak(sum)
                || sum::is_weak(sum)
                    && sum::same(m, sum)
                    && self.modified_ms == modified_ms
        })
    }

    /// A file such as Thumbs.db, which is never synced. Nobody misses it when
    /// its folder is deleted.
    pub fn is_system_file(&self) -> bool {
        self.kind == Kind::File && crate::local::ignored(&self.name)
    }
}

/// What can go wrong with a request, sorted by what to do about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteError {
    /// No connection: the pass stops and is tried again later.
    Offline,
    /// Too many requests for now: the pass stops and is tried again later.
    Busy,
    /// There is no such item, or we may not see it.
    NotFound,
    /// The ID of a new item is in use: an earlier try did get through.
    AlreadyExists,
    /// The item is not as it was when it was last asked for. Nothing was done.
    Changed,
    /// The change token is too old: a full listing is needed.
    TokenExpired,
    /// The user has to sign in again.
    SignedOut,
    /// The user asked to stop in the middle of a transfer.
    Stopped,
    Other(String),
}

impl fmt::Display for RemoteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RemoteError::Offline => write!(f, "no connection to the drive"),
            RemoteError::Busy => {
                write!(f, "Google's limit for requests is used up for now")
            }
            RemoteError::NotFound => write!(f, "not found on the drive"),
            RemoteError::AlreadyExists => {
                write!(f, "already exists on the drive")
            }
            RemoteError::Changed => {
                write!(f, "it was changed on the drive meanwhile")
            }
            RemoteError::TokenExpired => {
                write!(f, "the change token has expired")
            }
            RemoteError::SignedOut => write!(f, "signed out of the drive"),
            RemoteError::Stopped => write!(f, "stopped"),
            RemoteError::Other(s) => write!(f, "{s}"),
        }
    }
}

impl std::error::Error for RemoteError {}

pub type Result<T> = std::result::Result<T, RemoteError>;

/// What happened on Drive since a token was given out.
#[derive(Clone, Debug, Default)]
pub struct Changes {
    pub updated: Vec<RemoteFile>,
    /// Permanently deleted, or no longer accessible.
    pub removed: Vec<String>,
    /// For the next request.
    pub token: String,
}

/// One file on its way.
#[derive(Clone, Debug, Default)]
pub struct Transfer {
    /// Bytes of the file that are through.
    pub moved: Arc<AtomicU64>,
    /// Set to break it off.
    pub cancel: Arc<AtomicBool>,
    /// The checksum of what is sent. With it, an upload that was broken off
    /// can go on. Empty: it is not known.
    pub md5: String,
}

/// A cloud drive. Google Drive is one, and the pretend one for tests another.
pub trait Remote {
    /// Which checksum its files have.
    fn sums(&self) -> SumKind {
        SumKind::Md5
    }
    /// A second connection to the same drive, for one transfer beside others.
    fn helper(&self, t: &Transfer) -> Box<dyn Remote + Send>;
    /// The ID of the top folder.
    fn root_id(&mut self) -> Result<String>;
    /// A token that stands for now. `changes` lists what comes after it.
    fn start_token(&mut self) -> Result<String>;
    /// Everything that is not in the trash.
    fn list_all(&mut self) -> Result<Vec<RemoteFile>>;
    /// Everything that changed since the token was given out.
    fn changes(&mut self, token: &str) -> Result<Changes>;
    /// One item, as it is at this moment.
    fn get(&mut self, id: &str) -> Result<RemoteFile>;
    /// True if the folder holds anything that is not in the trash. System files
    /// do not count, see `RemoteFile::is_system_file`.
    fn has_children(&mut self, id: &str) -> Result<bool>;
    /// Goes on after what is in the file already. What arrived stays there if
    /// this fails.
    fn download(&mut self, id: &str, to: &mut File) -> Result<()>;
    /// Reserves an ID, so that a repeated create cannot make a duplicate.
    /// Empty: this drive gives the ID later. Then it must refuse a second item
    /// with the same name in a folder.
    fn new_id(&mut self) -> Result<String>;
    /// What is there after `AlreadyExists`, for the same item.
    fn made(
        &mut self,
        id: &str,
        _parent: &str,
        _name: &str,
    ) -> Result<RemoteFile> {
        self.get(id)
    }
    /// Makes a folder with a reserved ID.
    fn create_folder(
        &mut self,
        id: &str,
        parent: &str,
        name: &str,
    ) -> Result<RemoteFile>;
    /// Uploads a new file with a reserved ID.
    fn create_file(
        &mut self,
        id: &str,
        parent: &str,
        name: &str,
        from: &Path,
    ) -> Result<RemoteFile>;
    /// Uploads new content for a file. Drive keeps the old version for a while.
    fn update_file(&mut self, id: &str, from: &Path) -> Result<RemoteFile>;
    /// Moves or renames an item, or both.
    fn move_to(
        &mut self,
        id: &str,
        parent: &str,
        name: &str,
    ) -> Result<RemoteFile>;
    /// Moves to the drive's trash. There is deliberately no permanent delete.
    fn trash(&mut self, id: &str) -> Result<RemoteFile>;
}
