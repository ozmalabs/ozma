//! Post-authentication compatibility writes. Only the synthetic Python peer
//! creates the marker and supplies its random run ID and authenticated viewer.
use super::digest;
mod hls;
pub use hls::HlsFixture;
mod sessions;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use rusqlite::{params, Connection, OpenFlags, Transaction, TransactionBehavior};
pub use sessions::{NewSession, SessionEvent};
use std::{
    fs,
    io::Read,
    os::unix::fs::MetadataExt,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Debug)]
pub enum Error {
    Unmarked,
    Invalid,
    Limit,
    Storage(rusqlite::Error),
    Entropy,
}
impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Self::Storage(e)
    }
}
type Result<T> = std::result::Result<T, Error>;

fn secret() -> Result<String> {
    let mut bytes = [0u8; 32];
    fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|_| Error::Entropy)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

pub struct FixtureWriter {
    db: Connection,
    run: String,
    viewer: String,
    boundary: Option<(bool, fn() -> !)>,
}

fn check(db: &Connection, run: &str, viewer: &str) -> Result<()> {
    let marked: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.ozma_parity_authenticated_fixture WHERE run_id=? AND viewer=?)",
        [run, viewer], |row| row.get(0),
    ).map_err(|_| Error::Unmarked)?;
    if marked {
        Ok(())
    } else {
        Err(Error::Unmarked)
    }
}

impl FixtureWriter {
    pub fn open(root: &Path, run: &str, viewer: &str) -> Result<Self> {
        let path = root.join("compat.sqlite");
        let dir = root.symlink_metadata().map_err(|_| Error::Unmarked)?;
        let file = path.symlink_metadata().map_err(|_| Error::Unmarked)?;
        if !dir.is_dir()
            || dir.mode() & 0o077 != 0
            || !file.is_file()
            || file.mode() & 0o077 != 0
            || file.nlink() != 1
            || run.len() != 64
            || !run.bytes().all(|b| b.is_ascii_hexdigit())
            || viewer.trim().is_empty()
        {
            return Err(Error::Unmarked);
        }
        let flags = OpenFlags::SQLITE_OPEN_NOFOLLOW;
        let probe = Connection::open_with_flags(&path, flags | OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        check(&probe, run, viewer)?;
        let db = Connection::open_with_flags(path, flags | OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        check(&db, run, viewer)?;
        db.pragma_update(None, "foreign_keys", true)?;
        Ok(Self {
            db,
            run: run.into(),
            viewer: viewer.into(),
            boundary: None,
        })
    }

    /// Only the disposable SIGKILL child installs this non-returning barrier.
    /// No global state, environment lookup or access to the mutation result.
    #[doc(hidden)]
    pub fn at_commit_for_test(&mut self, after: bool, stop: fn() -> !) {
        self.boundary = Some((after, stop));
    }

    fn write<T>(&mut self, f: impl FnOnce(&Transaction<'_>, &str, i64) -> Result<T>) -> Result<T> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        check(&tx, &self.run, &self.viewer)?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| Error::Invalid)?
            .as_secs() as i64;
        let result = f(&tx, &self.viewer, now)?;
        if let Some((false, stop)) = self.boundary {
            stop();
        }
        tx.commit()?;
        if let Some((true, stop)) = self.boundary {
            stop();
        }
        Ok(result)
    }

    pub fn issue_login(&mut self, ttl: i64) -> Result<String> {
        if !(60..=30 * 86400).contains(&ttl) {
            return Err(Error::Invalid);
        }
        let token = secret()?;
        self.write(|tx, viewer, now| {
            tx.execute("DELETE FROM compat_stream_tickets WHERE expires_at<=?1 OR token_hash IN
                (SELECT token_hash FROM compat_tokens WHERE expires_at<=?1 OR revoked_at IS NOT NULL)",[now])?;
            tx.execute("DELETE FROM compat_tokens WHERE expires_at<=? OR revoked_at IS NOT NULL",[now])?;
            let count: i64 = tx.query_row("SELECT count(*) FROM compat_tokens WHERE user_id=?", [viewer], |r| r.get(0))?;
            if count >= 64 {
                return Err(Error::Limit);
            }
            tx.execute("INSERT INTO compat_tokens(token_hash,user_id,expires_at) VALUES(?,?,?)",
                params![digest(&token), viewer, now + ttl])?;
            Ok(token)
        })
    }

    pub fn issue_ticket(
        &mut self,
        token: &str,
        item: &str,
        offer: &str,
        grant: &str,
        ttl: i64,
    ) -> Result<String> {
        self.issue_with(token, item, offer, grant, ttl, |_, _, _, _, ticket| {
            Ok(ticket)
        })
    }

    /// Publish a ticket and its playback session in one SQLite transaction.
    pub fn playback_info(
        &mut self,
        token: &str,
        spec: NewSession<'_>,
        ttl: i64,
    ) -> Result<(String, String)> {
        self.issue_with(
            token,
            spec.item,
            spec.offer,
            spec.grant,
            ttl,
            |tx, viewer, hash, now, ticket| {
                let session = Self::insert_session(tx, viewer, hash, now, spec)?;
                Ok((ticket, session))
            },
        )
    }

    fn issue_with<T>(
        &mut self,
        token: &str,
        item: &str,
        offer: &str,
        grant: &str,
        ttl: i64,
        finish: impl FnOnce(&Transaction<'_>, &str, &str, i64, String) -> Result<T>,
    ) -> Result<T> {
        if !(60..=14400).contains(&ttl)
            || [token, item, offer, grant]
                .iter()
                .any(|s| s.trim().is_empty())
        {
            return Err(Error::Invalid);
        }
        let hash = digest(token).ok_or(Error::Invalid)?;
        let ticket = secret()?;
        self.write(|tx, viewer, now| {
            let active: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM compat_tokens
                WHERE token_hash=? AND user_id=? AND expires_at>? AND revoked_at IS NULL)",
                params![hash, viewer, now], |r| r.get(0))?;
            if !active {
                return Err(Error::Invalid);
            }
            tx.execute("DELETE FROM compat_stream_tickets WHERE expires_at<=? OR revoked_at IS NOT NULL",[now])?;
            let limit: bool = tx.query_row("SELECT count(*)>=4096 OR count(*) FILTER(WHERE user_id=?)>=256
                FROM compat_stream_tickets", [viewer], |r| r.get(0))?;
            if limit {
                return Err(Error::Limit);
            }
            tx.execute("INSERT INTO compat_stream_tickets(ticket_hash,token_hash,user_id,item_id,offer_id,grant_id,expires_at)
                VALUES(?,?,?,?,?,?,?)", params![digest(&ticket), hash, viewer, item, offer, grant, now + ttl])?;
            finish(tx, viewer, &hash, now, ticket)
        })
    }

    pub fn revoke_ticket(&mut self, ticket: &str) -> Result<bool> {
        let Some(hash) = digest(ticket) else {
            return Ok(false);
        };
        self.write(|tx, viewer, now| {
            let changed = tx.execute(
                "UPDATE compat_stream_tickets SET revoked_at=?
                WHERE ticket_hash=? AND user_id=? AND revoked_at IS NULL",
                params![now, hash, viewer],
            )?;
            Ok(changed == 1)
        })
    }

    pub fn revoke_login(&mut self, token: &str) -> Result<bool> {
        let Some(hash) = digest(token) else {
            return Ok(false);
        };
        self.write(|tx, viewer, now| {
            let changed = tx.execute("UPDATE compat_tokens SET revoked_at=?
                WHERE token_hash=? AND user_id=? AND revoked_at IS NULL", params![now, hash, viewer])?;
            tx.execute("DELETE FROM compat_stream_tickets WHERE token_hash=? AND user_id=?",params![hash,viewer])?;
            if changed == 1 {
                tx.execute("UPDATE compat_sessions SET state='stopped',stopped_at=?1,updated_at=?1 WHERE token_hash=?2 AND user_id=?3 AND state!='stopped'",params![now,hash,viewer])?;
            }
            Ok(changed == 1)
        })
    }
}
