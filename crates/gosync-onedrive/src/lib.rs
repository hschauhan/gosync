// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Microsoft sign-in and the parts of Microsoft Graph (v1.0) that GoSync needs
//! for OneDrive. What is the same for every drive comes from `gosync_google`.

pub mod auth;
mod drive;

pub use auth::{sign_in, sign_in_with, Account, AppId};
pub use drive::OneDrive;

/// Where Microsoft lives. The tests point this at a server of their own.
#[derive(Clone, Debug)]
pub struct Endpoints {
    /// The page on which the user signs in.
    pub consent: String,
    /// Gives out tokens.
    pub token: String,
    /// Microsoft Graph.
    pub api: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        // Personal accounts only: the servers for companies change Office
        // files after the upload.
        let login = "https://login.microsoftonline.com/consumers/oauth2/v2.0";
        Endpoints {
            consent: format!("{login}/authorize"),
            token: format!("{login}/token"),
            api: "https://graph.microsoft.com/v1.0".into(),
        }
    }
}
