// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! With files on demand two programs work in the same folder: the engine, and
//! the one that shows the folder to the user. Whoever looks at a file and then
//! does something to it takes a turn first, so that nothing happens in between.

use crate::local::OWN_DIR;
use std::fs::File;
use std::io;
use std::path::Path;

/// Held for a moment only, never while waiting for the network. It ends when
/// this is dropped, also if the program crashes.
pub struct Turn(File);

impl Turn {
    /// Waits until nobody else has it.
    pub fn take(root: &Path) -> io::Result<Turn> {
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(root.join(OWN_DIR).join("turn"))?;
        file.lock()?;
        Ok(Turn(file))
    }

    /// How often something was renamed in the shown folder. A scan during which
    /// this changes may have seen a file twice, or not at all.
    pub fn renames(&self) -> io::Result<u64> {
        // Anything else in the file cannot come from us; it counts as 0.
        Ok(io::read_to_string(&self.0)?.trim().parse().unwrap_or(0))
    }

    /// Counts a rename. This comes before the rename itself, in the same turn.
    pub fn count_rename(&self) -> io::Result<()> {
        use std::io::{Seek, Write};
        let mut f = &self.0;
        f.rewind()?;
        let n = self.renames()?.wrapping_add(1);
        f.rewind()?;
        // Always the same length, so that nothing old is left behind it.
        write!(f, "{n:020}")
    }
}
