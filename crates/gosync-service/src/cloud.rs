// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Whose drive it is, and how to talk about it.

use serde::{Deserialize, Serialize};

/// Where the files are.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Cloud {
    #[default]
    Google,
    OneDrive,
}

impl Cloud {
    /// Also the name of the folder on this computer.
    pub fn name(self) -> &'static str {
        match self {
            Cloud::Google => "Google Drive",
            Cloud::OneDrive => "OneDrive",
        }
    }

    /// All texts are written for Google Drive. This puts in the words for the
    /// drive in use. Never for anything with the name of a file in it: those
    /// must stay as they are.
    pub fn say(self, text: &str) -> String {
        match self {
            Cloud::Google => text.into(),
            Cloud::OneDrive => text
                .replace("Google Drive", "Drive")
                .replace("Drive's trash", "Drive's recycle bin")
                .replace("Google", "Microsoft")
                .replace("Drive", "OneDrive"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words() {
        let t = "On Google Drive. Google keeps it in Drive's trash. Drive.";
        assert_eq!(Cloud::Google.say(t), t);
        assert_eq!(
            Cloud::OneDrive.say(t),
            "On OneDrive. Microsoft keeps it in OneDrive's recycle bin. \
                OneDrive."
        );
    }
}
