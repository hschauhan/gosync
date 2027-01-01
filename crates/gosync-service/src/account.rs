// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Signing in, and the key for it.

use crate::settings::SignedIn;
use gosync_core::remote::RemoteError;
use gosync_core::{BothChanged, OneSide};
use gosync_google::{Account, ClientKey, Google, DRIVE_OFF};
use gosync_onedrive::OneDrive;
use std::path::Path;
use std::sync::{Arc, Mutex};

/// What came of a sign-in.
pub enum Answer {
    Yes(SignedIn),
    /// Signed in, but Google Drive is not switched on for the key.
    DriveOff(Account),
    /// It did not work. An empty text: the user cancelled it.
    No(String),
}

/// The choices, in the same words everywhere.
pub const EDITED_ON_BOTH: &[(BothChanged, &str)] = &[
    (BothChanged::KeepBoth, "Keep both versions"),
    (BothChanged::Newest, "Keep the newer one"),
    (BothChanged::Drive, "Keep Drive's"),
    (BothChanged::Here, "Keep this computer's"),
];

pub const DELETED_HERE: &[(OneSide, &str)] = &[
    (OneSide::DeleteToo, "Delete it on Drive too"),
    (OneSide::BringBack, "Bring it back"),
];

pub const DELETED_ON_DRIVE: &[(OneSide, &str)] = &[
    (OneSide::DeleteToo, "Delete it here too"),
    (OneSide::BringBack, "Bring it back"),
];

/// Asks Google whose Drive it is.
pub fn look(account: Account, ep: gosync_google::Endpoints) -> Answer {
    match Google::new(account.clone(), ep).about() {
        Ok(about) => Answer::Yes(SignedIn::new(account, &about)),
        Err(RemoteError::Other(e)) if e == DRIVE_OFF => {
            Answer::DriveOff(account)
        }
        Err(e) => Answer::No(e.to_string()),
    }
}

/// Asks Microsoft whose drive it is. The token is another one after that.
pub fn look_onedrive(
    account: gosync_onedrive::Account,
    ep: gosync_onedrive::Endpoints,
) -> Result<SignedIn, String> {
    let newest = Arc::new(Mutex::new(account.clone()));
    let mut d = OneDrive::new(account, ep);
    let to = newest.clone();
    d.renewed = Some(Arc::new(move |a| *to.lock().unwrap() = a.clone()));
    let about = d.about().map_err(|e| e.to_string())?;
    let account = newest.lock().unwrap().clone();
    Ok(SignedIn::new(account, &about))
}

/// Text or the path of a file, as typed, pasted or dropped.
pub fn read_key(text: &str) -> Result<ClientKey, String> {
    let t = text.trim().trim_matches('"');
    let path = t.strip_prefix("file://").unwrap_or(t);
    if !t.starts_with('{') && Path::new(path).is_file() {
        let is_small = std::fs::metadata(path).is_ok_and(|m| m.len() < 100_000);
        let inside = if is_small {
            std::fs::read_to_string(path).ok()
        } else {
            None
        };
        return ClientKey::parse(
            &inside.ok_or("This is not a key file from Google")?,
        );
    }
    ClientKey::parse(t)
}

/// Room on the disk that will hold `folder`, which may not exist yet.
pub fn free_space(folder: &Path) -> Option<u64> {
    folder
        .ancestors()
        .find(|p| p.is_dir())
        .and_then(|p| fs4::available_space(p).ok())
}
