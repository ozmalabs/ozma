// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! The fixture owns the directory for its entire lifetime. SQLite never supplies a path.
use super::*;
use rusqlite::{params, Connection, OpenFlags};
use std::fs::File;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

impl From<rusqlite::Error> for Failure {
    fn from(_: rusqlite::Error) -> Self {
        Self::Io
    }
}

const DB: &str = "reservations.sqlite";

pub(super) fn open(root: &Path) -> Result<Connection> {
    let db = Connection::open_with_flags(
        root.join(DB),
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.execute_batch("PRAGMA synchronous=FULL; PRAGMA trusted_schema=OFF;")?;
    Ok(db)
}

pub(super) fn initialize(root: &Path) -> Result<()> {
    File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(root.join(DB))?;
    open(root)?.execute_batch(
        "CREATE TABLE reservations (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        grant_id INTEGER NOT NULL, revision INTEGER NOT NULL, source BLOB NOT NULL,
        budget INTEGER NOT NULL, seal BLOB,
        UNIQUE(grant_id, revision)) STRICT;",
    )?;
    Ok(())
}

// A seal commits to each file in profile order, including its length. Reopening
// never repairs permissions or parses an untrusted playlist with FFmpeg.
pub(super) fn seal(dir: &Path, budget: u64, sync: bool) -> Result<[u8; 32]> {
    let variant = dir.join("720p");
    for (path, count) in [(dir, 2), (variant.as_path(), 3)] {
        let info = path.symlink_metadata()?;
        if !info.is_dir() || info.mode() & 0o077 != 0 || fs::read_dir(path)?.count() != count {
            return Err(Failure::InvalidMedia);
        }
    }
    let mut hash = Sha256::new();
    let mut remaining = budget;
    for name in [
        "master.m3u8",
        "720p/index.m3u8",
        "720p/segment_00000.ts",
        "720p/segment_00001.ts",
    ] {
        let path = dir.join(name);
        let info = path.symlink_metadata()?;
        if !info.is_file() || info.mode() & 0o077 != 0 || info.nlink() != 1 {
            return Err(Failure::InvalidMedia);
        }
        remaining = remaining.checked_sub(info.len()).ok_or(Failure::TooLarge)?;
        hash.update(info.len().to_be_bytes());
        hash.update(digest(&path)?);
        if sync {
            File::open(path)?.sync_all()?;
        }
    }
    if sync {
        File::open(variant)?.sync_all()?;
        File::open(dir)?.sync_all()?;
    }
    Ok(hash.finalize().into())
}

impl Queue {
    pub(super) fn reserve(&self, grant: &Grant) -> Result<i64> {
        let db = open(self.directory())?;
        db.execute(
            "INSERT INTO reservations(grant_id,revision,source,budget) VALUES(?,?,?,?)",
            params![grant.id, grant.revision, self.source.digest, self.max_bytes],
        )?;
        Ok(db.last_insert_rowid())
    }

    /// Stop workers without normal cancellation cleanup, leaving their on-disk
    /// reservations and partial output for the next queue to reconcile.
    pub async fn interrupt(self) -> Restart {
        self.online.store(false, Ordering::Release);
        let jobs = self.jobs.into_inner().unwrap();
        for job in jobs.values() {
            job.state.send_if_modified(|state| {
                if matches!(state, State::Ready | State::Failed(_)) {
                    return false;
                }
                *state = State::Interrupting;
                true
            });
        }
        for job in jobs.into_values() {
            let _ = Job(job).wait().await;
        }
        Restart {
            source: self.source,
            parallelism: self.parallelism,
            capacity: self.capacity,
            max_bytes: self.max_bytes,
        }
    }

    /// Look up a committed result without submitting replacement work.
    pub fn published(&self, grant: &Grant) -> Result<Job> {
        let jobs = self.jobs.lock().unwrap();
        let job = jobs
            .get(&(grant.id, grant.revision))
            .ok_or(Failure::Denied)?;
        if !grant.active() || *job.state.borrow() != State::Ready {
            return Err(Failure::Denied);
        }
        Ok(Job(job.clone()))
    }
}

impl Inner {
    pub(super) fn publish(
        &self,
        stage: &Path,
        seal: &[u8; 32],
        checkpoint: fn(Boundary) -> Result<()>,
    ) -> Result<()> {
        let root = &self.source.root.0;
        let mut db = open(root)?;
        let tx = db.transaction()?;
        if tx.execute(
            "UPDATE reservations SET seal=? WHERE id=? AND grant_id=? AND revision=?
                        AND source=? AND budget=? AND seal IS NULL",
            params![
                seal,
                self.id,
                self.grant.id,
                self.grant.revision,
                self.source.digest,
                self.max_bytes
            ],
        )? != 1
        {
            return Err(Failure::Denied);
        }
        fs::rename(stage, &self.package)?;
        File::open(root)?.sync_all()?;
        checkpoint(Boundary::BeforeCommit)?;
        tx.commit()?;
        checkpoint(Boundary::AfterCommit)
    }

    pub(super) fn discard(&self) -> Result<()> {
        remove(&self.package.with_extension("building"))?;
        remove(&self.package)?;
        open(&self.source.root.0)?.execute("DELETE FROM reservations WHERE id=?", [self.id])?;
        Ok(())
    }
}

fn remove(path: &Path) -> Result<()> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Single-use ownership of the disposable fixture, with no jobs or DB connection.
pub struct Restart {
    source: Arc<Source>,
    parallelism: usize,
    capacity: usize,
    max_bytes: u64,
}

impl Restart {
    /// Supply the complete set of currently authorized bindings. Omitted, stale
    /// and revoked bindings cannot recover a package.
    pub async fn reopen(self, current: &[Grant]) -> Result<Queue> {
        if current.len() > 128 {
            return Err(Failure::InvalidLimits);
        }
        let current = current.to_vec();
        tokio::task::spawn_blocking(move || self.reconcile(&current))
            .await
            .map_err(|_| Failure::Io)?
    }

    fn reconcile(self, current: &[Grant]) -> Result<Queue> {
        let root = &self.source.root.0;
        if digest(&root.join("synthetic.mp4"))? != self.source.digest {
            return Err(Failure::InvalidMedia);
        }
        let mut db = open(root)?;
        let tx = db.transaction()?;
        // The previous workers are stopped. A staging tree may outlive its
        // reservation if cleanup was interrupted; only sweep our exact names.
        for entry in fs::read_dir(root)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(stem) = name.to_str().and_then(|s| s.strip_suffix(".building")) else {
                continue;
            };
            if stem.len() == 32
                && i64::from_str_radix(stem, 16)
                    .is_ok_and(|id| id > 0 && format!("{id:032x}") == stem)
            {
                remove(&entry.path())?;
            }
        }
        let queue = Queue {
            source: self.source.clone(),
            online: Arc::new(AtomicBool::new(true)),
            workers: Arc::new(Semaphore::new(self.parallelism)),
            parallelism: self.parallelism,
            capacity: self.capacity,
            max_bytes: self.max_bytes,
            jobs: Mutex::default(),
        };
        let mut stmt = tx.prepare(
            "SELECT id, grant_id, revision, source, budget, seal FROM reservations LIMIT 129",
        )?;
        let mut rows = stmt.query([])?;
        let mut rejected = Vec::new();
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            let binding = (row.get::<_, u64>(1)?, row.get::<_, u64>(2)?);
            let source: [u8; 32] = row.get(3)?;
            let budget: u64 = row.get(4)?;
            let expected: Option<[u8; 32]> = row.get(5)?;
            if id <= 0 || rejected.len() + queue.jobs.lock().unwrap().len() >= 128 {
                return Err(Failure::InvalidMedia);
            }
            let path = root.join(format!("{id:032x}"));
            let grant = current.iter().find(|g| (g.id, g.revision) == binding);
            if let (Some(grant), Some(expected)) = (grant, expected) {
                if source == self.source.digest
                    && budget == self.max_bytes
                    && grant.active()
                    && seal(&path, budget, false) == Ok(expected)
                    && grant.active()
                {
                    queue
                        .jobs
                        .lock()
                        .unwrap()
                        .insert(binding, queue.inner(grant, id, State::Ready));
                    continue;
                }
            }
            // Includes a rename that reached disk before the SQL commit.
            remove(&path)?;
            rejected.push(id);
        }
        drop(rows);
        drop(stmt);
        for id in rejected {
            tx.execute("DELETE FROM reservations WHERE id=?", [id])?;
        }
        tx.commit()?;
        Ok(queue)
    }
}
