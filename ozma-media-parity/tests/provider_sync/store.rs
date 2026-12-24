// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Fixed, marked MediaIndex in the test parent's private directory.
include!("stage.rs");
#[path = "discovery.rs"]
mod discovery;
#[path = "projection.rs"]
mod projection;
use rusqlite::OpenFlags;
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
        let since = since(&db, &scope, force_full).unwrap();
        let full = since.is_none();
        let mut stage = Stage {
            check: &|db| self.check(db),
            run: &self.marker,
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
            projection::check_projection(&db, viewer, &observed[viewer.name()]);
        }
        observed
    }

    pub async fn close(mut self) {
        drop(self.child.stdin.take());
        let output = self.child.wait_with_output().await.unwrap();
        assert!(output.status.success() && contained(&output.stderr));
    }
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
            check: &|db| store.check(db),
            run: &store.marker,
            db: &mut db,
            scope: viewer.scope(),
        };
        stage.begin(2).unwrap();
        stage
            .push(&movie("a", "101", 3_219_999), None, None)
            .unwrap();
        assert!(stage.finish(true, Ok(NOW.into())).is_err());
        stage
            .push(&movie("b", "102", 3_219_999), None, None)
            .unwrap();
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
            check: &|db| store.check(db),
            run: &store.marker,
            db: &mut db,
            scope: viewer.scope(),
        };
        stage.begin(1).unwrap();
        stage
            .push(&movie("a", "101", 9_999_999), None, None)
            .unwrap();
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
