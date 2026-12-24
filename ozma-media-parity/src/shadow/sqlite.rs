// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Synthetic databases in the test launcher's private working directory.
mod authorization;
mod browse;
mod playback;
#[cfg(test)]
mod progress_write_test;

/// Recheck a disposable handoff's exact binding in its write transaction.
/// This helper cannot grant access or mutate the index.
pub fn handoff_binding_active(
    tx: &rusqlite::Transaction<'_>,
    viewer: &super::ShadowViewerBinding,
    offer_id: &str,
    revision: &str,
    grant_id: &str,
) -> rusqlite::Result<bool> {
    let snapshot = authorization::load(tx, viewer)?;
    Ok(super::authorize_delivery_offer(
        &snapshot,
        &viewer.principal_scope,
        offer_id,
        snapshot.now_ms,
    )
    .is_some_and(|(offer, grant)| offer.source_revision == revision && grant.grant_id == grant_id))
}

use super::{
    append_continue_item, authorize_continue, continue_unavailable, project_progress_with,
    NativeProgress, ShadowCallAuth, ShadowProjectedResponse, ShadowSnapshot, MAX_CONTINUE_WATCHING,
};
use rusqlite::{config::DbConfig, Connection, OpenFlags, OptionalExtension};
use std::{fs, os::unix::fs::MetadataExt, time::Duration};

/// Launch-time identity of the synthetic index. No filename or URI input.
pub struct SyntheticIndex {
    device: u64,
    inode: u64,
    #[cfg(all(test, target_os = "linux"))]
    leased_progress: bool,
}

impl SyntheticIndex {
    pub fn new(device: u64, inode: u64) -> Self {
        Self {
            device,
            inode,
            #[cfg(all(test, target_os = "linux"))]
            leased_progress: false,
        }
    }

    #[cfg(all(test, target_os = "linux"))]
    fn worker_progress() -> std::io::Result<Self> {
        let file = fs::symlink_metadata("index/native.sqlite")?;
        Ok(Self {
            device: file.dev(),
            inode: file.ino(),
            leased_progress: true,
        })
    }

    pub fn project_progress(
        &self,
        snapshot: &ShadowSnapshot,
        auth: &ShadowCallAuth,
        query: &str,
    ) -> ShadowProjectedResponse {
        #[cfg(all(test, target_os = "linux"))]
        if self.leased_progress {
            return self.worker_progress_read(snapshot, auth, query);
        }
        project_progress_with(snapshot, auth, query, |scope, work, edition| {
            self.read_progress(|tx| Self::native(tx, scope, work, edition))
                .map_err(|_| ())
        })
    }

    fn native(
        tx: &rusqlite::Transaction<'_>,
        scope: &str,
        work: &str,
        edition: &str,
    ) -> rusqlite::Result<Option<NativeProgress>> {
        tx.query_row(
            "SELECT position_ms,duration_ms,watched,updated_at FROM main.media_playback_progress
             WHERE principal_scope COLLATE BINARY=?1 AND work_id COLLATE BINARY=?2 AND edition_id COLLATE BINARY=?3",
            [scope, work, edition], Self::decode_progress,
        ).optional()
    }

    #[cfg(all(test, target_os = "linux"))]
    fn provider_item(
        tx: &rusqlite::Transaction<'_>,
        scope: &str,
        id: &str,
    ) -> rusqlite::Result<Option<super::ShadowCatalogItem>> {
        let sql = format!(
            "SELECT {},observed_at FROM main.provider_media_items
            WHERE provider COLLATE BINARY='jellyfin' AND principal_scope COLLATE BINARY=?1
            AND provider_item_id COLLATE BINARY=?2 AND freshness COLLATE BINARY='fresh'",
            authorization::CATALOG_COLUMNS
        );
        tx.query_row(&sql, [scope, id], |row| {
            let mut item = authorization::catalog(row, scope)?;
            let raw = authorization::json(row, 7)?;
            if !raw.is_object() {
                return Err(rusqlite::Error::InvalidQuery);
            }
            let user = &raw["UserData"];
            item.observed_at = Some(row.get(10)?);
            item.provider_user_data =
                user["Played"]
                    .as_bool()
                    .map(|played| super::ShadowProviderUserData {
                        played,
                        position_ticks: user["PlaybackPositionTicks"].as_i64(),
                    });
            item.provider_runtime_ticks = raw["RunTimeTicks"].as_i64();
            Ok(item)
        })
        .optional()
    }

    #[cfg(all(test, target_os = "linux"))]
    fn worker_progress_read(
        &self,
        snapshot: &ShadowSnapshot,
        auth: &ShadowCallAuth,
        query: &str,
    ) -> ShadowProjectedResponse {
        use super::{provider_playback_progress, query_values};
        let provider = query_values(query, "provider_item_id")
            .pop()
            .unwrap_or_default();
        let id = provider.trim();
        // The projection invokes this lookup only after viewer and query validation.
        // Resolve both positions in one snapshot. Never forward raw provider JSON.
        let mut provider_progress = serde_json::Value::Null;
        let mut response = project_progress_with(snapshot, auth, query, |scope, work, edition| {
            self.read_progress(|tx| {
                let native = Self::native(tx, scope, work, edition)?;
                if !id.is_empty() {
                    if let Some(item) = Self::provider_item(tx, scope, id)? {
                        let mut live = snapshot.clone();
                        live.catalog_items = vec![item];
                        super::validate_snapshot(&live)
                            .map_err(|_| rusqlite::Error::InvalidQuery)?;
                        provider_progress = provider_playback_progress(&live, scope, work, id);
                    }
                }
                Ok(native)
            })
            .map_err(|_| ())
        });
        if response.status == 200 {
            response.body["provider_progress"] = provider_progress;
        }
        response
    }

    pub fn project_continue_watching(
        &self,
        snapshot: &ShadowSnapshot,
        auth: &ShadowCallAuth,
    ) -> ShadowProjectedResponse {
        if let Err(response) = authorize_continue(snapshot, auth) {
            return response;
        }
        self.read_progress(|tx| {
            let live = authorization::load(tx, &snapshot.viewer)?;
            // Limit eligible editions, not raw rows: newer entries may have stale offers.
            let mut statement = tx.prepare(
                "SELECT position_ms,duration_ms,watched,updated_at,work_id,edition_id
                 FROM main.media_playback_progress WHERE principal_scope COLLATE BINARY=?1
                 AND watched=0 AND position_ms>0 AND position_ms<duration_ms
                 ORDER BY updated_at COLLATE BINARY DESC,work_id COLLATE BINARY,edition_id COLLATE BINARY")?;
            let mut rows = statement.query([&snapshot.viewer.principal_scope])?;
            let mut entries = Vec::new();
            while let Some(row) = rows.next()? {
                let work: String = row.get(4)?;
                let edition: String = row.get(5)?;
                append_continue_item(&live, &mut entries, &work, &edition, &Self::decode_progress(row)?);
                if entries.len() == MAX_CONTINUE_WATCHING {
                    break;
                }
            }
            Ok(ShadowProjectedResponse::ok(serde_json::json!({"items": entries})))
        }).unwrap_or_else(|_| continue_unavailable())
    }

    fn read_progress<T>(
        &self,
        read: impl FnOnce(&rusqlite::Transaction<'_>) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<T> {
        let name = "progress.sqlite";
        #[cfg(all(test, target_os = "linux"))]
        let name = if self.leased_progress {
            "index/native.sqlite"
        } else {
            name
        };
        let mut db = self.open(name)?;
        let version = Self::version(&db)?;
        let tx = db.transaction()?;
        Self::check_progress_schema(&tx)?;
        let result = read(&tx)?;
        tx.commit()?;
        if Self::version(&db)? != version {
            return Err(rusqlite::Error::InvalidQuery);
        }
        Ok(result)
    }

    fn version(db: &Connection) -> rusqlite::Result<i64> {
        db.query_row("PRAGMA main.data_version", [], |row| row.get(0))
    }

    fn open(&self, db_name: &'static str) -> rusqlite::Result<Connection> {
        self.check_files(db_name)?;
        let db = Connection::open_with_flags(
            db_name,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.busy_timeout(Duration::from_millis(100))?;
        db.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?;
        db.pragma_update(None, "query_only", true)?;
        Ok(db)
    }

    fn check_files(&self, db_name: &'static str) -> rusqlite::Result<()> {
        let invalid = || rusqlite::Error::InvalidPath(db_name.into());
        let dir = fs::metadata(".").map_err(|_| invalid())?;
        if dir.mode() & 0o777 != 0o700 {
            return Err(invalid());
        }
        #[cfg(all(test, target_os = "linux"))]
        if self.leased_progress {
            let index = fs::symlink_metadata("index").map_err(|_| invalid())?;
            if !index.is_dir() || index.mode() & 0o777 != 0o700 || index.uid() != dir.uid() {
                return Err(invalid());
            }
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
        Ok(())
    }

    fn check_progress_schema(tx: &rusqlite::Transaction<'_>) -> rusqlite::Result<()> {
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
        Ok(())
    }

    fn decode_progress(row: &rusqlite::Row<'_>) -> rusqlite::Result<NativeProgress> {
        let position_ms = row.get::<_, u64>(0)?;
        let duration_ms = row.get::<_, u64>(1)?;
        let watched = row.get::<_, u8>(2)?;
        let updated_at = row.get::<_, String>(3)?;
        if duration_ms == 0
            || position_ms > duration_ms
            || watched > 1
            || updated_at.trim().is_empty()
        {
            return Err(rusqlite::Error::InvalidQuery);
        }
        Ok(NativeProgress {
            position_ms,
            duration_ms,
            watched: watched == 1,
            updated_at,
        })
    }
}
