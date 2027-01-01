// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Google sign-in and the parts of the Google Drive API (v3) that GoSync needs.

pub mod auth;
pub mod brake;
pub mod door;
mod drive;
pub mod text;
pub mod unfinished;

pub use auth::{sign_in, sign_in_with, Account, ClientKey, SignInError};
pub use brake::{Brake, Limits};
pub use drive::{About, Google, DRIVE_OFF};

/// Where Google lives. The tests point this at a server of their own.
#[derive(Clone, Debug)]
pub struct Endpoints {
    /// The page on which the user signs in.
    pub consent: String,
    /// Gives out tokens.
    pub token: String,
    /// Takes them back.
    pub revoke: String,
    /// The Drive API.
    pub api: String,
    /// The Drive API for uploads.
    pub upload: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Endpoints {
            consent: "https://accounts.google.com/o/oauth2/v2/auth".into(),
            token: "https://oauth2.googleapis.com/token".into(),
            revoke: "https://oauth2.googleapis.com/revoke".into(),
            api: "https://www.googleapis.com/drive/v3".into(),
            upload: "https://www.googleapis.com/upload/drive/v3".into(),
        }
    }
}

/// The HTTP client. All its waits have a limit, so that a dead connection is
/// noticed.
pub fn agent() -> ureq::Agent {
    use std::time::Duration;
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0) // 308 means "go on" in uploads
        .max_redirects_will_error(false)
        .user_agent("GoSync")
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(Duration::from_secs(120)))
        .timeout_per_read(Some(Duration::from_secs(60)))
        .timeout_per_write(Some(Duration::from_secs(60)))
        .build()
        .into()
}
