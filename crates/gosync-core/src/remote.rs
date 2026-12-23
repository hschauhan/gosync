//! What the engine needs from a cloud drive.

use std::fmt;
use std::fs::File;
use std::path::Path;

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
    /// Drive's checksum. Folders and Google Docs have none.
    pub md5: Option<String>,
    pub size: u64,
    /// Milliseconds since 1970.
    pub modified_ms: i64,
    /// In the trash, itself or with a folder above it.
    pub trashed: bool,
}

/// What can go wrong with a request, sorted by what to do about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteError {
    /// No connection: the pass stops and is tried again later.
    Offline,
    /// There is no such item, or we may not see it.
    NotFound,
    /// The ID of a new item is in use: an earlier try did get through.
    AlreadyExists,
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
            RemoteError::NotFound => write!(f, "not found on the drive"),
            RemoteError::AlreadyExists => {
                write!(f, "already exists on the drive")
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

/// A cloud drive. Google Drive is one, and the pretend one for tests another.
pub trait Remote {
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
    /// True if the folder holds anything that is not in the trash.
    fn has_children(&mut self, id: &str) -> Result<bool>;
    fn download(&mut self, id: &str, to: &mut File) -> Result<()>;
    /// Reserves an ID, so that a repeated create cannot make a duplicate.
    fn new_id(&mut self) -> Result<String>;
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
