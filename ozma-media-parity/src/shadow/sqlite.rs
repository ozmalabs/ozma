// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Synthetic databases in the test launcher's private working directory.
mod playback;

use super::{
    project_progress_with, NativeProgress, ShadowCallAuth, ShadowProjectedResponse, ShadowSnapshot,
};
use rusqlite::{config::DbConfig, Connection, OpenFlags, OptionalExtension};
use std::{fs, os::unix::fs::MetadataExt, time::Duration};

/// Launch-time identity of the synthetic index. No filename or URI input.
pub struct SyntheticIndex {
    device: u64,
    inode: u64,
}

impl SyntheticIndex {
    pub fn new(device: u64, inode: u64) -> Self {
        Self { device, inode }
    }

    pub fn project_progress(
        &self,
        snapshot: &ShadowSnapshot,
        auth: &ShadowCallAuth,
        query: &str,
    ) -> ShadowProjectedResponse {
        project_progress_with(snapshot, auth, query, |scope, work, edition| {
            self.read(scope, work, edition).map_err(|_| ())
        })
    }

    fn read(
        &self,
        scope: &str,
        work: &str,
        edition: &str,
    ) -> rusqlite::Result<Option<NativeProgress>> {
        let mut db = self.open("progress.sqlite")?;
        let tx = db.transaction()?;
        let result = Self::progress(&tx, scope, work, edition)?;
        tx.commit()?;
        Ok(result)
    }

    fn open(&self, db_name: &'static str) -> rusqlite::Result<Connection> {
        let invalid = || rusqlite::Error::InvalidPath(db_name.into());
        let dir = fs::metadata(".").map_err(|_| invalid())?;
        if dir.mode() & 0o777 != 0o700 {
            return Err(invalid());
        }
        // The Python writer holds WAL open. Refuse to bootstrap sidecars or
        // follow links, including after the fixture is removed/replaced.
        for name in [
            db_name,
            &format!("{db_name}-wal"),
            &format!("{db_name}-shm"),
        ] {
            let file = fs::symlink_metadata(name).map_err(|_| invalid())?;
            if !file.is_file()
                || file.nlink() != 1
                || file.uid() != dir.uid()
                || (name == db_name && (file.dev(), file.ino()) != (self.device, self.inode))
            {
                return Err(invalid());
            }
        }
        let db = Connection::open_with_flags(
            db_name,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.busy_timeout(Duration::from_millis(100))?;
        db.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?;
        db.pragma_update(None, "query_only", true)?;
        Ok(db)
    }

    fn progress(
        tx: &rusqlite::Transaction<'_>,
        scope: &str,
        work: &str,
        edition: &str,
    ) -> rusqlite::Result<Option<NativeProgress>> {
        // Check the controller's key and column layout in the same snapshot
        // as the read. A view or missing key must not look like a row miss.
        let layout: String = tx.query_row(
            "SELECT group_concat(name || ':' || type || ':' || pk, ',' ORDER BY cid)
             FROM pragma_table_xinfo('media_playback_progress')
             WHERE \"notnull\" AND hidden=0 AND EXISTS (
                SELECT 1 FROM main.sqlite_schema WHERE type='table' AND name='media_playback_progress')",
            [], |r| r.get(0))?;
        if layout
            != concat!(
                "principal_scope:TEXT:1,work_id:TEXT:2,edition_id:TEXT:3,",
                "position_ms:INTEGER:0,duration_ms:INTEGER:0,watched:INTEGER:0,updated_at:TEXT:0"
            )
        {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let result = tx.query_row(
            "SELECT position_ms,duration_ms,watched,updated_at FROM main.media_playback_progress
             WHERE principal_scope COLLATE BINARY=?1 AND work_id COLLATE BINARY=?2 AND edition_id COLLATE BINARY=?3",
            [scope, work, edition], |row| {
                let position_ms = row.get::<_, u64>(0)?;
                let duration_ms = row.get::<_, u64>(1)?;
                let watched = row.get::<_, u8>(2)?;
                let updated_at = row.get::<_, String>(3)?;
                if duration_ms == 0 || position_ms > duration_ms || watched > 1 || updated_at.trim().is_empty() {
                    return Err(rusqlite::Error::InvalidQuery);
                }
                Ok(NativeProgress { position_ms, duration_ms, watched: watched == 1, updated_at })
            }).optional()?;
        Ok(result)
    }
}
