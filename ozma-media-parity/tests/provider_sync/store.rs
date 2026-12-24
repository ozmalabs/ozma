// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Fixed, marked MediaIndex in the test parent's private directory.
use super::*;
use chrono::{DateTime, TimeDelta};
use ozma_media_parity::shadow::ShadowCatalogItem;
use rusqlite::{
    params, Connection, Error::InvalidQuery, OpenFlags, OptionalExtension, Result, Transaction,
    TransactionBehavior,
};
use std::{
    fs,
    net::SocketAddr,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::io::{AsyncBufReadExt, BufReader, Lines};

struct Private(PathBuf);
impl Drop for Private {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub struct Store {
    child: tokio::process::Child,
    lines: Lines<BufReader<tokio::process::ChildStdout>>,
    root: Private,
    marker: String,
    identity: (u64, u64),
}

impl Store {
    pub async fn new() -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("ozma-sync-{}-{nonce}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        let root = Private(path);
        let mut child = fixture()
            .arg("readback")
            .current_dir(&root.0)
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let marker = lines.next_line().await.unwrap().unwrap();
        assert!(marker.len() == 64 && marker.bytes().all(|b| b.is_ascii_hexdigit()));
        let meta = root.0.join("sync.sqlite").symlink_metadata().unwrap();
        Self {
            child,
            lines,
            root,
            marker,
            identity: (meta.dev(), meta.ino()),
        }
    }

    fn open(&self) -> Result<Connection> {
        let dir = self.root.0.symlink_metadata().map_err(|_| InvalidQuery)?;
        if !dir.is_dir() || dir.mode() & 0o777 != 0o700 {
            return Err(InvalidQuery);
        }
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let path = self.root.0.join(format!("sync.sqlite{suffix}"));
            let file = match path.symlink_metadata() {
                Ok(file) => file,
                Err(e) if !suffix.is_empty() && e.kind() == std::io::ErrorKind::NotFound => {
                    continue
                }
                Err(_) => return Err(InvalidQuery),
            };
            if !file.is_file()
                || file.uid() != dir.uid()
                || file.nlink() != 1
                || file.mode() & 0o077 != 0
                || (suffix.is_empty() && (file.dev(), file.ino()) != self.identity)
            {
                return Err(InvalidQuery);
            }
            assert!(contained(&fs::read(path).unwrap()));
        }
        let db = Connection::open_with_flags(
            self.root.0.join("sync.sqlite"),
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.pragma_update(None, "trusted_schema", false)?;
        db.pragma_update(None, "foreign_keys", true)?;
        self.check(&db)?;
        Ok(db)
    }

    fn check(&self, db: &Connection) -> Result<()> {
        let valid: bool = db.query_row(
            "SELECT count(*)=1 AND min(run_id)=? FROM main.ozma_parity_provider_sync",
            [&self.marker],
            |r| r.get(0),
        )?;
        if !valid {
            return Err(InvalidQuery);
        }
        Ok(())
    }

    pub async fn run(&self, addr: SocketAddr, viewer: Viewer, force_full: bool) -> Value {
        let mut db = self.open().unwrap();
        let scope = viewer.scope();
        let cursor: Option<String> = db.query_row(
            "SELECT cursor FROM media_sync_state WHERE provider='jellyfin' AND principal_scope=?
             AND state='complete' AND last_full_scan_at IS NOT NULL AND cursor IS NOT NULL",
            [&scope], |r| r.get(0),
        ).optional().unwrap();
        let since = cursor
            .filter(|_| !force_full)
            .and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
            .map(|t| (t - TimeDelta::seconds(300)).to_rfc3339());
        let full = since.is_none();
        let mut stage = Stage {
            store: self,
            db: &mut db,
            scope,
        };
        let outcome = reader::fetch(addr, viewer, since, &mut stage).await;
        stage.finish(full, outcome).unwrap()
    }

    pub async fn readback(&mut self) -> Value {
        // Check the committed files before the Python constructor opens them.
        drop(self.open().unwrap());
        self.child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(b"read\n")
            .await
            .unwrap();
        let line = self.lines.next_line().await.unwrap().unwrap();
        assert!(contained(line.as_bytes()));
        let observed: Value = serde_json::from_str(&line).unwrap();
        let db = self.open().unwrap();
        for viewer in [Viewer::Alice, Viewer::Bob] {
            reader::check_projection(&db, viewer, &observed[viewer.name()]);
        }
        observed
    }

    pub async fn close(mut self) {
        drop(self.child.stdin.take());
        let output = self.child.wait_with_output().await.unwrap();
        assert!(output.status.success() && contained(&output.stderr));
    }
}

pub struct Stage<'a> {
    store: &'a Store,
    db: &'a mut Connection,
    scope: String,
}
impl Stage<'_> {
    fn write<T>(&mut self, f: impl FnOnce(&Transaction<'_>, &str, &str) -> Result<T>) -> Result<T> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        self.store.check(&tx)?;
        let result = f(&tx, &self.scope, &self.store.marker)?;
        tx.commit()?;
        Ok(result)
    }

    pub fn begin(&mut self, count: usize) -> Result<()> {
        self.write(|tx, scope, run| {
            tx.execute(
                "INSERT INTO media_scan_generations(provider,principal_scope,generation_id,expected_count,started_at)
                 VALUES('jellyfin',?,?,?,?)", params![scope, run, count, NOW],
            )?;
            Ok(())
        })
    }

    pub fn push(&mut self, item: &ShadowCatalogItem, saved: Option<&str>) -> Result<()> {
        let user = item.provider_user_data.as_ref().ok_or(InvalidQuery)?;
        let ids = json!({"Tmdb":item.work_id.strip_prefix("movie:tmdb:").ok_or(InvalidQuery)?});
        let mut raw = json!({"Id":item.provider_item_id,"Name":item.title,"Type":"Movie","ProviderIds":ids,
            "UserData":{"Played":user.played,"PlaybackPositionTicks":user.position_ticks},"RunTimeTicks":item.provider_runtime_ticks});
        if let Some(date) = saved {
            raw["DateLastSaved"] = json!(date);
        }
        assert!(contained(raw.to_string().as_bytes()));
        self.write(|tx, scope, run| {
            if item.principal_scope != scope { return Err(InvalidQuery); }
            tx.execute(
                "INSERT INTO media_scan_items(provider,principal_scope,generation_id,provider_item_id,
                 title,title_key,media_type,provider_ids,raw_reference,source_revision,observed_at)
                 VALUES('jellyfin',?,?,?,?,?,'movie',?,?,?,?)",
                params![scope, run, item.provider_item_id, item.title, item.title.to_ascii_lowercase(),
                    ids.to_string(), raw.to_string(), item.source_revision, NOW],
            )?;
            Ok(())
        })
    }

    fn finish(
        &mut self,
        full: bool,
        outcome: std::result::Result<String, reader::Failure>,
    ) -> Result<Value> {
        self.write(|tx, scope, run| {
            let (summary, changed) = match outcome {
                Ok(cursor) => publish(tx, scope, run, full, &cursor)?,
                Err(error) => {
                    let (state, reason) = match error {
                        reader::Failure::Revoked => ("revoked", "credential_revoked"),
                        reader::Failure::Unavailable => ("unavailable", "provider_unavailable"),
                    };
                    tx.execute("UPDATE provider_media_items SET freshness='unknown'
                        WHERE provider='jellyfin' AND principal_scope=? AND freshness='fresh'",[scope])?;
                    tx.execute("INSERT INTO media_sync_state(provider,principal_scope,checked_at,state,error,snapshot_revision)
                        VALUES('jellyfin',?,?,?,?,1) ON CONFLICT(provider,principal_scope) DO UPDATE SET
                        checked_at=excluded.checked_at,state=excluded.state,error=excluded.error,snapshot_revision=snapshot_revision+1",
                        params![scope,NOW,state,reason])?;
                    (Value::Null, true)
                }
            };
            tx.execute("INSERT INTO media_scope_revisions(principal_scope,revision) VALUES(?,1)
                ON CONFLICT(principal_scope) DO UPDATE SET revision=revision+?",params![scope,changed])?;
            tx.execute("DELETE FROM media_scan_generations WHERE provider='jellyfin'
                        AND principal_scope=? AND generation_id=?", [scope, run])?;
            Ok(summary)
        })
    }
}

fn publish(
    tx: &Transaction<'_>,
    scope: &str,
    run: &str,
    full: bool,
    cursor: &str,
) -> Result<(Value, bool)> {
    let expected: usize = tx.query_row(
        "SELECT expected_count FROM media_scan_generations
        WHERE provider='jellyfin' AND principal_scope=? AND generation_id=?",
        [scope, run],
        |r| r.get(0),
    )?;
    let received: usize = tx.query_row(
        "SELECT count(*) FROM media_scan_items
        WHERE provider='jellyfin' AND principal_scope=? AND generation_id=?",
        [scope, run],
        |r| r.get(0),
    )?;
    if received != expected {
        return Err(InvalidQuery);
    }
    let changed = full
        || tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM media_scan_items s LEFT JOIN provider_media_items p
         USING(provider,principal_scope,provider_item_id)
         WHERE s.provider='jellyfin' AND s.principal_scope=? AND s.generation_id=?
         AND (p.freshness IS NOT 'fresh' OR p.raw_reference IS NOT s.raw_reference
              OR p.source_revision IS NOT s.source_revision))",
            [scope, run],
            |r| r.get::<_, bool>(0),
        )?;
    tx.execute("INSERT INTO provider_media_items(provider,principal_scope,provider_item_id,title,title_key,media_type,provider_ids,raw_reference,source_revision,observed_at,freshness)
        SELECT provider,principal_scope,provider_item_id,title,title_key,media_type,provider_ids,raw_reference,source_revision,observed_at,'fresh'
        FROM media_scan_items WHERE provider='jellyfin' AND principal_scope=? AND generation_id=?
        ON CONFLICT(provider,principal_scope,provider_item_id) DO UPDATE SET title=excluded.title,title_key=excluded.title_key,
        provider_ids=excluded.provider_ids,raw_reference=excluded.raw_reference,source_revision=excluded.source_revision,
        observed_at=excluded.observed_at,freshness='fresh'",[scope,run])?;
    let stale = if full {
        tx.execute("UPDATE provider_media_items SET freshness='stale' WHERE provider='jellyfin'
        AND principal_scope=?1 AND freshness!='stale' AND provider_item_id NOT IN
        (SELECT provider_item_id FROM media_scan_items WHERE provider='jellyfin' AND principal_scope=?1 AND generation_id=?2)",[scope,run])?
    } else {
        0
    };
    tx.execute("INSERT INTO media_sync_state(provider,principal_scope,cursor,completed_at,last_full_scan_at,last_full_scan_started_at,checked_at,state,snapshot_revision)
        VALUES('jellyfin',?1,?2,?3,?4,?4,?3,'complete',1) ON CONFLICT(provider,principal_scope) DO UPDATE SET
        cursor=?2,completed_at=?3,last_full_scan_at=coalesce(?4,last_full_scan_at),last_full_scan_started_at=coalesce(?4,last_full_scan_started_at),
        checked_at=?3,state='complete',error=NULL,snapshot_revision=snapshot_revision+?5",params![scope,cursor,NOW,full.then_some(NOW),changed])?;
    Ok((json!([full, received, stale]), changed))
}

#[tokio::test]
async fn staged_rows_and_failed_commit_never_replace_the_live_snapshot() {
    let mut store = Store::new().await;
    let viewer = Viewer::Alice;
    let movie =
        |key: &str, tmdb: &str, ticks: i64| {
            reader::convert(viewer,&json!({
        "Id":key,"Name":key,"Type":"Movie","ProviderIds":{"Tmdb":tmdb},
        "UserData":{"Played":false,"PlaybackPositionTicks":ticks},"RunTimeTicks":10_000_000
    })).unwrap()
        };
    {
        let mut db = store.open().unwrap();
        let mut stage = Stage {
            store: &store,
            db: &mut db,
            scope: viewer.scope(),
        };
        stage.begin(2).unwrap();
        stage.push(&movie("a", "101", 3_219_999), None).unwrap();
        assert!(stage.finish(true, Ok(NOW.into())).is_err());
        stage.push(&movie("b", "102", 3_219_999), None).unwrap();
        stage.finish(true, Ok(NOW.into())).unwrap();
    }
    let original = store.readback().await;
    {
        let mut db = store.open().unwrap();
        // A deferred violation fires at COMMIT, after the item, freshness,
        // cursor, revision and staging cleanup statements have succeeded.
        db.execute_batch(
            "CREATE TABLE fault(id INTEGER REFERENCES media_scope_revisions(principal_scope)
            DEFERRABLE INITIALLY DEFERRED);
            CREATE TRIGGER fail_commit AFTER UPDATE ON media_sync_state
            BEGIN INSERT INTO fault VALUES(42); END;",
        )
        .unwrap();
        let mut stage = Stage {
            store: &store,
            db: &mut db,
            scope: viewer.scope(),
        };
        stage.begin(1).unwrap();
        stage.push(&movie("a", "101", 9_999_999), None).unwrap();
        let check = || {
            let reopened = store.open().unwrap();
            let actual:(String,i64,i64,i64,i64)=reopened.query_row("SELECT cursor,snapshot_revision,
                (SELECT count(*) FROM provider_media_items WHERE freshness='fresh'),
                (SELECT json_extract(raw_reference,'$.UserData.PlaybackPositionTicks') FROM provider_media_items WHERE provider_item_id='a'),
                (SELECT count(*) FROM media_scan_items) FROM media_sync_state",[],
                |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).unwrap();
            assert_eq!(actual, (NOW.into(), 1, 2, 3_219_999, 1));
        };
        check();
        let failure = stage.finish(true, Ok(SAVED.into())).unwrap_err();
        assert_eq!(
            failure.sqlite_error().unwrap().extended_code,
            rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY
        );
        check();
        db.execute_batch("DROP TRIGGER fail_commit; DROP TABLE fault;")
            .unwrap();
        // Explicitly discard the unpublished generation, without a network retry.
        db.execute(
            "DELETE FROM media_scan_generations WHERE generation_id=?",
            [&store.marker],
        )
        .unwrap();
    }
    assert_eq!(store.readback().await, original);
    store.marker.push('0');
    assert!(store.open().is_err());
    store.close().await;
}
