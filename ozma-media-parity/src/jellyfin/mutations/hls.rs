//! Explicit stop, bounded expiry and recovery for marked synthetic HLS packages.
mod expiry;
use super::{check, digest, Error, FixtureWriter, Result};
use crate::shadow::{sqlite::handoff_binding_active, ShadowViewerBinding};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use std::{
    fs,
    io::{ErrorKind, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

pub struct HlsFixture {
    writer: FixtureWriter,
    index: Connection,
    root: PathBuf,
    before_unlink: Option<fn() -> !>,
}

impl HlsFixture {
    pub fn open(root: &Path, run: &str, viewer: &str) -> Result<Self> {
        let writer = FixtureWriter::open(root, run, viewer)?;
        let root = root.canonicalize().map_err(|_| Error::Invalid)?;
        let path = root.join("catalog.sqlite");
        Self::marked(writer, root, path)
    }

    /// Only the Unix test child runs in the disposable four-store workspace.
    #[cfg(test)]
    pub(crate) fn open_worker(run: &str, viewer: &str) -> Result<Self> {
        let root = std::env::current_dir().map_err(|_| Error::Invalid)?;
        for dir in ["", "compat", "index", "registry", "hls"] {
            private_dir(&root.join(dir))?;
        }
        let writer = FixtureWriter::open(&root.join("compat"), run, viewer)?;
        let path = root.join("index/native.sqlite");
        Self::marked(writer, root, path)
    }

    fn marked(writer: FixtureWriter, root: PathBuf, path: PathBuf) -> Result<Self> {
        let meta = path.symlink_metadata().map_err(|_| Error::Invalid)?;
        if !meta.is_file() || meta.nlink() != 1 || meta.mode() & 0o077 != 0 {
            return Err(Error::Unmarked);
        }
        let index = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        check(&index, &writer.run, &writer.viewer)?;
        Ok(Self {
            writer,
            index,
            root,
            before_unlink: None,
        })
    }

    /// Check the original grant, never silently rebind to its replacement.
    pub fn active_grant(&mut self, play: &str) -> Result<bool> {
        let tx = self.index.transaction()?;
        check(&tx, &self.writer.run, &self.writer.viewer)?;
        let viewer = ShadowViewerBinding {
            principal_user_id: self.writer.viewer.clone(),
            principal_scope: "viewer:edge".into(),
        };
        let binding: Option<(String, String, String)> = tx
            .query_row(
                "SELECT s.offer_id,s.source_revision,s.grant_id FROM media_hls_sessions s
             JOIN ozma_parity_packages p ON p.hls=s.session_id WHERE p.play=? AND p.retired=0
             AND s.principal_scope='viewer:edge' AND s.state='ready'",
                [play],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((offer, revision, grant)) = binding else {
            return Ok(false);
        };
        Ok(handoff_binding_active(
            &tx, &viewer, &offer, &revision, &grant,
        )?)
    }

    /// Stop is allowed after grant withdrawal. Only an explicit authenticated
    /// stop detaches the package; logout leaves it to normal expiry in Python.
    pub fn stop(&mut self, token: &str, play: &str, item: &str) -> Result<bool> {
        let Some(hash) = digest(token) else {
            return Ok(false);
        };
        let index = &self.index;
        let run = &self.writer.run;
        check(index, run, &self.writer.viewer)?;
        let root = &self.root;
        let changed = self.writer.write(|tx, viewer, now| {
            let id: Option<String> = tx
                .query_row(
                    "SELECT b.hls_session_id FROM compat_sessions s
                JOIN compat_session_hls b ON b.play_session_id=s.session_id
                JOIN compat_tokens t ON t.token_hash=s.token_hash AND t.user_id=s.user_id
                JOIN compat_item_ids i ON i.compat_id=s.item_id AND i.user_id=s.user_id
                WHERE s.session_id=? AND s.user_id=? AND s.token_hash=? AND s.item_id=?
                AND s.state!='stopped' AND t.revoked_at IS NULL AND t.expires_at>?
                AND s.offer_id='offer' AND s.grant_id='grant' AND i.principal_scope='viewer:edge'
                AND i.provider='jellyfin' AND i.provider_item_id='movie'",
                    params![play, viewer, hash, item, now],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(id) = id else { return Ok(false) };
            package(index, root, play, &id, false)?;
            tx.execute(
                "UPDATE compat_sessions SET state='stopped',updated_at=?1,stopped_at=?1
                        WHERE session_id=?2",
                params![now, play],
            )?;
            tx.execute(
                "DELETE FROM compat_session_hls WHERE play_session_id=?",
                [play],
            )?;
            tx.execute(
                "INSERT INTO ozma_parity_pending_hls(play,hls) VALUES(?,?)",
                [play, &id],
            )?;
            Ok(true)
        })?;
        if changed {
            self.recover()?;
        }
        Ok(changed)
    }

    /// Only for the test child: stop after the index commit, before unlink.
    #[doc(hidden)]
    pub fn before_unlink_for_test(&mut self, stop: fn() -> !) {
        self.before_unlink = Some(stop);
    }

    pub fn recover(&mut self) -> Result<usize> {
        let root = &self.root;
        let index = &mut self.index;
        let run = self.writer.run.clone();
        let barrier = self.before_unlink;
        self.writer.write(|tx, viewer, _| {
            let mut stmt = tx.prepare("SELECT p.play,p.hls FROM ozma_parity_pending_hls p
                JOIN compat_sessions s ON s.session_id=p.play WHERE s.user_id=? AND s.state='stopped'
                AND NOT EXISTS(SELECT 1 FROM compat_session_hls WHERE play_session_id=p.play OR hls_session_id=p.hls)")?;
            let pending = stmt.query_map([viewer], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for (play,id) in &pending {
                let db=index.transaction_with_behavior(TransactionBehavior::Immediate)?;
                check(&db,&run,viewer)?;
                let (_,_,retired)=package(&db,root,play,id,true)?;
                if !retired {
                    db.execute("DELETE FROM media_hls_sessions WHERE session_id=?",[id])?;
                    db.execute("UPDATE ozma_parity_packages SET retired=1 WHERE play=? AND hls=?",[play,id])?;
                }
                db.commit()?;
                if let Some(stop)=barrier {stop();}
                // Hold the index writer lock through removal so reuse cannot
                // turn a stale pending record into deletion of a new package.
                let db=index.transaction_with_behavior(TransactionBehavior::Immediate)?;
                check(&db,&run,viewer)?;
                let (_,identity,retired)=package(&db,root,play,id,true)?;
                if !retired {return Err(Error::Invalid);}
                remove(&db,root,identity,&run,id)?;
                db.commit()?;
                tx.execute("DELETE FROM ozma_parity_pending_hls WHERE play=? AND hls=?",[play,id])?;
            }
            Ok(pending.len())
        })
    }
}

fn package(
    db: &Connection,
    root: &Path,
    play: &str,
    id: &str,
    retry: bool,
) -> Result<(PathBuf, (u64, u64), bool)> {
    if id.len() != 32
        || !id
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    {
        return Err(Error::Invalid);
    }
    let path = root.join("hls").join(id);
    let (dev, ino, retired): (u64, u64, bool) = db.query_row(
        "SELECT dev,ino,retired FROM ozma_parity_packages WHERE play=? AND hls=?",
        [play, id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let name = path.to_str().ok_or(Error::Invalid)?;
    let valid: bool = if retired {
        retry && db.query_row("SELECT NOT EXISTS(SELECT 1 FROM media_hls_sessions WHERE session_id=? OR package_root=?)",[id,name],|r|r.get(0))?
    } else {
        db.query_row("SELECT EXISTS(SELECT 1 FROM media_hls_sessions WHERE session_id=?1 AND package_root=?2
            AND principal_scope='viewer:edge' AND offer_id='offer' AND grant_id='grant' AND state='ready')
            AND NOT EXISTS(SELECT 1 FROM media_hls_sessions WHERE package_root=?2 AND session_id!=?1)",[id,name],|r|r.get(0))?
    };
    if !valid {
        return Err(Error::Invalid);
    }
    Ok((path, (dev, ino), retired))
}

fn private_dir(path: &Path) -> Result<fs::File> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(path)
        .map_err(|_| Error::Invalid)?;
    if file.metadata().map_err(|_| Error::Invalid)?.mode() & 0o077 != 0 {
        return Err(Error::Invalid);
    }
    Ok(file)
}

#[cfg(target_os = "linux")]
fn anchored(file: &fs::File) -> PathBuf {
    use std::os::fd::AsRawFd;
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

#[cfg(not(target_os = "linux"))]
fn anchored(file: &fs::File) -> PathBuf {
    use std::os::fd::AsRawFd;
    PathBuf::from(format!("/dev/fd/{}", file.as_raw_fd()))
}

fn remove(db: &Connection, root: &Path, identity: (u64, u64), run: &str, id: &str) -> Result<()> {
    let invalid = |_| Error::Invalid;
    let root = private_dir(root)?;
    let base = private_dir(&anchored(&root).join("hls"))?;
    let path = anchored(&base).join(id);
    let meta = match path.symlink_metadata() {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err(Error::Invalid),
    };
    if !meta.is_dir() || meta.mode() & 0o077 != 0 || (meta.dev(), meta.ino()) != identity {
        return Err(Error::Invalid);
    }
    let package = private_dir(&path)?;
    let opened = package.metadata().map_err(invalid)?;
    if (opened.dev(), opened.ino()) != identity {
        return Err(Error::Invalid);
    }
    let manifest:Option<String>=db.query_row("SELECT manifest FROM ozma_parity_packages WHERE hls=? AND (manifest IS NULL OR length(manifest)<=4096)",[id],|r|r.get(0))?;
    if let Some(manifest) = manifest {
        expiry::remove_vod(&package, &manifest)?;
    } else {
        remove_stub(&package, run, id)?;
    }
    let current = path.symlink_metadata().map_err(invalid)?;
    if (current.dev(), current.ino()) != identity {
        return Err(Error::Invalid);
    }
    fs::remove_dir(path).map_err(invalid)
}

fn remove_stub(package: &fs::File, run: &str, id: &str) -> Result<()> {
    let invalid = |_| Error::Invalid;
    let master = anchored(package).join("master.m3u8");
    let mut entries = fs::read_dir(anchored(package)).map_err(invalid)?;
    if let Some(entry) = entries.next() {
        if entry.map_err(invalid)?.path() != master || entries.next().is_some() {
            return Err(Error::Invalid);
        }
        let expected = format!("#EXTM3U\n#synthetic:{run}:{id}\n");
        let meta = master.symlink_metadata().map_err(invalid)?;
        if !meta.is_file()
            || meta.nlink() != 1
            || meta.mode() & 0o077 != 0
            || meta.len() != expected.len() as u64
        {
            return Err(Error::Invalid);
        }
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&master)
            .map_err(invalid)?;
        let opened = file.metadata().map_err(invalid)?;
        if (meta.dev(), meta.ino()) != (opened.dev(), opened.ino()) {
            return Err(Error::Invalid);
        }
        let mut bytes = Vec::new();
        file.take(256).read_to_end(&mut bytes).map_err(invalid)?;
        if bytes != expected.as_bytes() {
            return Err(Error::Invalid);
        }
        fs::remove_file(&master).map_err(invalid)?;
    }
    Ok(())
}
