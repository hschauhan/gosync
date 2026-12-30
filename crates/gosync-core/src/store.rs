// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The local record (SQLite): Drive as last seen, and the base.

use crate::remote::{Kind, RemoteFile};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, Row};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

pub type Result<T> = rusqlite::Result<T>;

/// One item as it was when both sides last agreed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BaseEntry {
    pub id: String,
    pub path: String,
    pub is_dir: bool,
    pub md5: String,
    pub size: u64,
    pub mtime_ns: i64,
    /// When size and mtime were read; 0 forces the content to be read again.
    pub checked_ns: i64,
}

/// The base, by path and by ID.
#[derive(Clone, Debug, Default)]
pub struct Base {
    pub by_path: BTreeMap<String, BaseEntry>,
    /// From an ID to its path, which leads to the entry in `by_path`.
    pub path_of: HashMap<String, String>,
}

impl Base {
    /// The entry with this Drive ID.
    pub fn by_id(&self, id: &str) -> Option<&BaseEntry> {
        self.path_of.get(id).and_then(|p| self.by_path.get(p))
    }
}

/// The database with everything GoSync has to remember about one account.
pub struct Store {
    db: Connection,
}

/// `meta` holds single values, such as the token for changes. `remote` is Drive
/// as last seen, `base` what both sides agreed on. The three `pending` tables
/// note what is about to be done, so that it can be completed after a crash.
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS remote(
  id TEXT PRIMARY KEY, name TEXT NOT NULL, parent TEXT, kind INTEGER NOT NULL,
  md5 TEXT, size INTEGER NOT NULL, modified_ms INTEGER NOT NULL,
  trashed INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS base(
  id TEXT PRIMARY KEY, path TEXT NOT NULL UNIQUE, is_dir INTEGER NOT NULL,
  md5 TEXT NOT NULL, size INTEGER NOT NULL, mtime_ns INTEGER NOT NULL,
  checked_ns INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS pending_create(
  path TEXT PRIMARY KEY, id TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS pending_edit(
  id TEXT PRIMARY KEY, md5 TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS pending_rename(
  one INTEGER PRIMARY KEY CHECK(one=1), src TEXT NOT NULL, dst TEXT NOT NULL);
";

/// Adds or replaces an item on Drive, inside a transaction or not.
fn put_remote(db: &Connection, f: &RemoteFile) -> Result<()> {
    let kind = match f.kind {
        Kind::Folder => 0,
        Kind::File => 1,
        Kind::Other => 2,
    };
    db.execute(
        "INSERT OR REPLACE INTO remote VALUES(?,?,?,?,?,?,?,?)",
        params![
            f.id,
            f.name,
            f.parent,
            kind,
            f.md5,
            f.size as i64,
            f.modified_ms,
            f.trashed
        ],
    )?;
    Ok(())
}

/// Sets a single value, inside a transaction or not.
fn put_meta(db: &Connection, key: &str, value: &str) -> Result<()> {
    db.execute(
        "INSERT OR REPLACE INTO meta VALUES(?,?)",
        params![key, value],
    )?;
    Ok(())
}

/// A row of `base`. The order has to be that of the table.
fn read_base(r: &Row) -> Result<BaseEntry> {
    Ok(BaseEntry {
        id: r.get(0)?,
        path: r.get(1)?,
        is_dir: r.get(2)?,
        md5: r.get(3)?,
        size: r.get::<_, i64>(4)? as u64,
        mtime_ns: r.get(5)?,
        checked_ns: r.get(6)?,
    })
}

impl Store {
    /// Opens the database, or makes a new one.
    pub fn open(path: &Path) -> Result<Store> {
        let db = Connection::open(path)?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        // FULL: what was recorded must still be there after a power cut.
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;")?;
        db.execute_batch(SCHEMA)?;
        let s = Store { db };
        // Older versions noted a file just before it got its name, and naming
        // it counts as a change now. UFS moves that time up to a minute
        // later. Without this, all files would be read once more after
        // the update.
        if s.meta("change_times")?.is_none() {
            let tx = s.db.unchecked_transaction()?;
            tx.execute(
                "UPDATE base SET checked_ns = checked_ns + 60000000000",
                [],
            )?;
            put_meta(&tx, "change_times", "1")?;
            tx.commit()?;
        }
        Ok(s)
    }

    /// Only to look, while somebody else may be writing: he is not disturbed,
    /// and what is read is from one moment.
    pub fn look<T>(
        path: &Path,
        ask: impl FnOnce(&Store) -> Result<T>,
    ) -> Result<T> {
        let db = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        db.execute_batch("BEGIN")?;
        ask(&Store { db })
    }

    /// A single value, if it was ever set.
    pub fn meta(&self, key: &str) -> Result<Option<String>> {
        self.db
            .query_row("SELECT value FROM meta WHERE key=?", [key], |r| {
                r.get(0)
            })
            .optional()
    }

    /// Sets a single value.
    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        put_meta(&self.db, key, value)
    }

    /// Records changes and the token that follows them, together or not at all.
    pub fn apply_changes(
        &mut self,
        updated: &[RemoteFile],
        removed: &[String],
        token: &str,
    ) -> Result<()> {
        let tx = self.db.transaction()?;
        for f in updated {
            put_remote(&tx, f)?;
        }
        for id in removed {
            tx.execute("UPDATE remote SET trashed=1 WHERE id=?", [id])?;
        }
        put_meta(&tx, "token", token)?;
        tx.commit()
    }

    /// Records a full listing in place of everything known before.
    pub fn replace_remote(
        &mut self,
        all: &[RemoteFile],
        token: &str,
    ) -> Result<()> {
        let tx = self.db.transaction()?;
        tx.execute("DELETE FROM remote", [])?;
        for f in all {
            put_remote(&tx, f)?;
        }
        put_meta(&tx, "token", token)?;
        tx.commit()
    }

    /// Records what Drive just said about one item.
    pub fn put_remote(&self, f: &RemoteFile) -> Result<()> {
        put_remote(&self.db, f)
    }

    /// Drive does not have this item any more.
    pub fn mark_gone(&self, id: &str) -> Result<()> {
        self.db
            .execute("UPDATE remote SET trashed=1 WHERE id=?", [id])?;
        Ok(())
    }

    /// Drive as last seen, by ID.
    pub fn remote(&self) -> Result<HashMap<String, RemoteFile>> {
        let mut q = self.db.prepare(
            "SELECT id,name,parent,kind,md5,size,modified_ms,trashed FROM \
                remote",
        )?;
        let rows = q.query_map([], |r| {
            Ok(RemoteFile {
                id: r.get(0)?,
                name: r.get(1)?,
                parent: r.get(2)?,
                kind: match r.get::<_, i64>(3)? {
                    0 => Kind::Folder,
                    1 => Kind::File,
                    _ => Kind::Other,
                },
                md5: r.get(4)?,
                size: r.get::<_, i64>(5)? as u64,
                modified_ms: r.get(6)?,
                trashed: r.get(7)?,
            })
        })?;
        rows.map(|f| f.map(|f| (f.id.clone(), f))).collect()
    }

    /// What both sides last agreed on.
    pub fn base(&self) -> Result<Base> {
        let mut base = Base::default();
        let mut q = self.db.prepare(
            "SELECT id,path,is_dir,md5,size,mtime_ns,checked_ns FROM base",
        )?;
        for e in q.query_map([], read_base)? {
            let e = e?;
            base.path_of.insert(e.id.clone(), e.path.clone());
            base.by_path.insert(e.path.clone(), e);
        }
        Ok(base)
    }

    /// Both sides now agree on this item. Also clears a reserved ID for it.
    pub fn agree(&mut self, e: &BaseEntry) -> Result<()> {
        self.agree_all(std::slice::from_ref(e))
    }

    /// The same for many items at once. The disk has to be waited for only
    /// once then.
    pub fn agree_all(&mut self, all: &[BaseEntry]) -> Result<()> {
        let tx = self.db.transaction()?;
        for e in all {
            tx.execute("DELETE FROM base WHERE id=?", [&e.id])?;
            tx.execute(
                "INSERT INTO base VALUES(?,?,?,?,?,?,?)",
                params![
                    e.id,
                    e.path,
                    e.is_dir,
                    e.md5,
                    e.size as i64,
                    e.mtime_ns,
                    e.checked_ns
                ],
            )?;
            tx.execute("DELETE FROM pending_create WHERE path=?", [&e.path])?;
            tx.execute("DELETE FROM pending_edit WHERE id=?", [&e.id])?;
        }
        tx.commit()
    }

    /// The content was read again and is still the same: remember when.
    pub fn confirm<'e>(
        &mut self,
        seen: impl Iterator<Item = (&'e str, &'e crate::local::LocalEntry)>,
    ) -> Result<()> {
        let tx = self.db.transaction()?;
        for (id, e) in seen {
            tx.execute(
                "UPDATE base SET size=?, mtime_ns=?, checked_ns=? WHERE id=?",
                params![e.size as i64, e.mtime_ns, e.checked_ns, id],
            )?;
        }
        tx.commit()
    }

    /// Drops an item from the base. Files are not touched.
    pub fn forget(&self, id: &str) -> Result<()> {
        self.db.execute("DELETE FROM base WHERE id=?", [id])?;
        self.clear_pending_edit(id)
    }

    /// Moves an item, and everything below it, to a new path in the base.
    pub fn move_base(&mut self, src: &str, dst: &str) -> Result<()> {
        let base = self.base()?;
        let tx = self.db.transaction()?;
        let below = format!("{src}/");
        let hit: Vec<_> = base
            .by_path
            .values()
            .filter(|e| e.path == src || e.path.starts_with(&below))
            .collect();
        // All old rows go first, or a new path could clash with an old one.
        for e in &hit {
            tx.execute("DELETE FROM base WHERE id=?", [&e.id])?;
        }
        for e in &hit {
            let path = format!("{dst}{}", &e.path[src.len()..]);
            tx.execute(
                "INSERT INTO base VALUES(?,?,?,?,?,?,?)",
                params![
                    e.id,
                    path,
                    e.is_dir,
                    e.md5,
                    e.size as i64,
                    e.mtime_ns,
                    e.checked_ns
                ],
            )?;
        }
        tx.execute("DELETE FROM pending_rename", [])?;
        tx.commit()
    }

    /// A local rename that was begun but not recorded.
    pub fn pending_rename(&self) -> Result<Option<(String, String)>> {
        self.db
            .query_row("SELECT src,dst FROM pending_rename", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()
    }

    /// Notes a local rename before it is done.
    pub fn set_pending_rename(&self, src: &str, dst: &str) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO pending_rename VALUES(1,?,?)",
            [src, dst],
        )?;
        Ok(())
    }

    /// The noted rename is off.
    pub fn clear_pending_rename(&self) -> Result<()> {
        self.db.execute("DELETE FROM pending_rename", [])?;
        Ok(())
    }

    /// Notes the content of an edit before it is sent.
    pub fn set_pending_edit(&self, id: &str, md5: &str) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO pending_edit VALUES(?,?)",
            [id, md5],
        )?;
        Ok(())
    }

    /// The edit is recorded, or is not what Drive has.
    fn clear_pending_edit(&self, id: &str) -> Result<()> {
        self.db
            .execute("DELETE FROM pending_edit WHERE id=?", [id])?;
        Ok(())
    }

    /// Edits that have arrived on Drive without being recorded: a crash, or the
    /// answer got lost. Both sides had that content, so it belongs in the base.
    /// Otherwise it would look like an edit that somebody made on Drive.
    pub fn finish_edits(&mut self) -> Result<()> {
        let tx = self.db.transaction()?;
        // `checked_ns` 0: the content here is read again.
        tx.execute(
            "UPDATE base SET md5=r.md5, size=r.size, checked_ns=0 \
                FROM remote r JOIN pending_edit p ON p.id=r.id \
                WHERE base.id=r.id AND r.md5=p.md5 AND base.md5<>r.md5",
            [],
        )?;
        // Not needed any more: it is in the base now, or Drive has something
        // else. As long as Drive has the version before it, it may still come.
        tx.execute(
            "DELETE FROM pending_edit WHERE NOT EXISTS(\
                SELECT 1 FROM remote r JOIN base b ON b.id=r.id \
                WHERE r.id=pending_edit.id AND r.md5=b.md5 \
                AND r.md5<>pending_edit.md5)",
            [],
        )?;
        tx.commit()
    }

    /// The ID reserved for a new item at this path, if there is one.
    pub fn pending_create(&self, path: &str) -> Result<Option<String>> {
        self.db
            .query_row(
                "SELECT id FROM pending_create WHERE path=?",
                [path],
                |r| r.get(0),
            )
            .optional()
    }

    /// Notes a reserved ID before it is used.
    pub fn set_pending_create(&self, path: &str, id: &str) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO pending_create VALUES(?,?)",
            [path, id],
        )?;
        Ok(())
    }

    /// The reserved ID has been used, or is of no use.
    pub fn clear_pending_create(&self, path: &str) -> Result<()> {
        self.db
            .execute("DELETE FROM pending_create WHERE path=?", [path])?;
        Ok(())
    }
}
