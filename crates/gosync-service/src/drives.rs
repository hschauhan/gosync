// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The drive in use: Google, OneDrive, or the pretend one of the demo and the tests.

#[cfg(any(test, feature = "pretend", debug_assertions))]
use gosync_core::pretend::Fake;
use gosync_core::remote::{Changes, Remote, RemoteFile, Result, Transfer};
use gosync_core::SumKind;
use gosync_google::{About, Google};
use gosync_onedrive::OneDrive;
use std::fs::File;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

/// The engine works with one type. This one can be any of them.
pub enum Drive {
    #[cfg(any(test, feature = "pretend", debug_assertions))]
    Demo(Fake),
    Google(Box<Google>),
    OneDrive(Box<OneDrive>),
}

impl Drive {
    /// Whose Drive it is and how full. None if it cannot be asked now.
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
            Drive::OneDrive(o) => o.about().ok(),
        }
    }

    /// Another connection. `stop` breaks it off, and nothing else does.
    pub fn another(&self, stop: Arc<AtomicBool>) -> Drive {
        match self {
            #[cfg(any(test, feature = "pretend", debug_assertions))]
            Drive::Demo(f) => Drive::Demo(f.clone()),
            Drive::Google(g) => {
                let mut g = g.another(&Transfer::default());
                g.stop = stop;
                Drive::Google(Box::new(g))
            }
            Drive::OneDrive(o) => {
                let mut o = o.another(&Transfer::default());
                o.stop = stop;
                Drive::OneDrive(Box::new(o))
            }
        }
    }

    /// A part of a file in exactly this version, or `NotFound`.
    pub fn piece(
        &mut self,
        id: &str,
        md5: &str,
        from: u64,
        len: u64,
    ) -> Result<Vec<u8>> {
        match self {
            #[cfg(any(test, feature = "pretend", debug_assertions))]
            Drive::Demo(f) => {
                let all = f.version(id, md5)?;
                let end = (from + len).min(all.len() as u64);
                Ok(all[from.min(end) as usize..end as usize].to_vec())
            }
            Drive::Google(g) => g.piece(id, md5, from, len),
            Drive::OneDrive(o) => o.piece(id, md5, from, len),
        }
    }

    /// The whole file. Goes on after what is in `to`.
    pub fn version(
        &mut self,
        id: &str,
        md5: &str,
        to: &mut File,
        tell: &mut dyn FnMut(u64),
    ) -> Result<()> {
        match self {
            #[cfg(any(test, feature = "pretend", debug_assertions))]
            Drive::Demo(f) => {
                use std::io::{Seek, SeekFrom, Write};
                let all = f.version(id, md5)?;
                let bad = |e: std::io::Error| {
                    gosync_core::RemoteError::Other(e.to_string())
                };
                let at = to.seek(SeekFrom::End(0)).map_err(bad)?;
                let at = at.min(all.len() as u64) as usize;
                to.write_all(&all[at..]).map_err(bad)?;
                tell(all.len() as u64);
                Ok(())
            }
            Drive::Google(g) => g.version(id, md5, to, tell),
            Drive::OneDrive(o) => o.version(id, md5, to, tell),
        }
    }

    /// Whichever drive it is.
    fn on(&mut self) -> &mut dyn Remote {
        match self {
            #[cfg(any(test, feature = "pretend", debug_assertions))]
            Drive::Demo(d) => d,
            Drive::Google(g) => &mut **g,
            Drive::OneDrive(o) => &mut **o,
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
            Drive::OneDrive(o) => o.helper(t),
        }
    }

    fn sums(&self) -> SumKind {
        match self {
            #[cfg(any(test, feature = "pretend", debug_assertions))]
            Drive::Demo(d) => d.sums(),
            Drive::Google(g) => g.sums(),
            Drive::OneDrive(o) => o.sums(),
        }
    }

    fn made(
        &mut self,
        id: &str,
        parent: &str,
        name: &str,
    ) -> Result<RemoteFile> {
        self.on().made(id, parent, name)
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
