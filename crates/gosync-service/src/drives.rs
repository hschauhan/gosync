// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The drive in use: Google, or the pretend one of the demo and the tests.

#[cfg(any(test, feature = "pretend", debug_assertions))]
use gosync_core::pretend::Fake;
use gosync_core::remote::{Changes, Remote, RemoteFile, Result, Transfer};
use gosync_google::{About, Google};
use std::fs::File;
use std::path::Path;

/// The engine works with one type. This one can be either of the two.
pub enum Drive {
    #[cfg(any(test, feature = "pretend", debug_assertions))]
    Demo(Fake),
    Google(Box<Google>),
}

impl Drive {
    /// Whose Drive it is and how full. None if Google cannot be asked now.
    pub fn about(&mut self) -> Option<About> {
        match self {
            #[cfg(any(test, feature = "pretend", debug_assertions))]
            Drive::Demo(f) => Some(About {
                picture: Default::default(),
                name: "Demo account".into(),
                email: "someone.long.name@example.com".into(),
                used: f.d().live().iter().map(|f| f.size).sum(),
                limit: Some(1_000_000),
            }),
            Drive::Google(g) => g.about().ok(),
        }
    }

    /// Whichever drive it is.
    fn on(&mut self) -> &mut dyn Remote {
        match self {
            #[cfg(any(test, feature = "pretend", debug_assertions))]
            Drive::Demo(d) => d,
            Drive::Google(g) => &mut **g,
        }
    }
}

// Every call is passed on unchanged.
impl Remote for Drive {
    fn helper(&self, t: &Transfer) -> Box<dyn Remote + Send> {
        match self {
            #[cfg(any(test, feature = "pretend", debug_assertions))]
            Drive::Demo(d) => d.helper(t),
            Drive::Google(g) => g.helper(t),
        }
    }

    fn root_id(&mut self) -> Result<String> {
        self.on().root_id()
    }

    fn start_token(&mut self) -> Result<String> {
        self.on().start_token()
    }

    fn list_all(&mut self) -> Result<Vec<RemoteFile>> {
        self.on().list_all()
    }

    fn changes(&mut self, token: &str) -> Result<Changes> {
        self.on().changes(token)
    }

    fn get(&mut self, id: &str) -> Result<RemoteFile> {
        self.on().get(id)
    }

    fn has_children(&mut self, id: &str) -> Result<bool> {
        self.on().has_children(id)
    }

    fn download(&mut self, id: &str, to: &mut File) -> Result<()> {
        self.on().download(id, to)
    }

    fn new_id(&mut self) -> Result<String> {
        self.on().new_id()
    }

    fn create_folder(
        &mut self,
        id: &str,
        parent: &str,
        name: &str,
    ) -> Result<RemoteFile> {
        self.on().create_folder(id, parent, name)
    }

    fn create_file(
        &mut self,
        id: &str,
        parent: &str,
        name: &str,
        from: &Path,
    ) -> Result<RemoteFile> {
        self.on().create_file(id, parent, name, from)
    }

    fn update_file(&mut self, id: &str, from: &Path) -> Result<RemoteFile> {
        self.on().update_file(id, from)
    }

    fn move_to(
        &mut self,
        id: &str,
        parent: &str,
        name: &str,
    ) -> Result<RemoteFile> {
        self.on().move_to(id, parent, name)
    }

    fn trash(&mut self, id: &str) -> Result<RemoteFile> {
        self.on().trash(id)
    }
}
