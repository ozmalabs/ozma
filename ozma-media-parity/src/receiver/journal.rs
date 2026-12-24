// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! A single authenticated high-water mark per synthetic lease. Older request
//! numbers are permanently fenced, so the whole command history is unnecessary.

use super::{Command, Error, Observation, Recovery};
use hmac::{Hmac, Mac};
use rusqlite::{params, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::{fs::OpenOptions, os::unix::fs::OpenOptionsExt, path::Path, time::Duration};

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Action {
    Open,
    Pause,
    Resume,
    Seek(u64),
    Stop,
}

impl From<Command<'_>> for Action {
    fn from(command: Command<'_>) -> Self {
        match command {
            Command::Open { .. } => Self::Open,
            Command::Pause => Self::Pause,
            Command::Resume => Self::Resume,
            Command::Seek(s) => Self::Seek(s),
            Command::Stop => Self::Stop,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) enum Phase {
    New,
    Pending(Option<i64>), // player identity for stop confirmation
    Rejected,
    Observed(Observation), // readback saved before Writer::record
    Confirmed(Observation),
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Head {
    pub id: u64,
    pub action: Option<Action>,
    pub phase: Phase,
    pub sequence: i64,
    pub position_ms: i64,
    pub state: String,
}

pub(super) struct Journal {
    db: Connection,
    key: Hmac<Sha256>,
}

impl Journal {
    pub fn open(registry: &Connection, recovery: &Recovery, create: bool) -> Result<Self, Error> {
        let path = registry
            .path()
            .filter(|s| !s.is_empty())
            .ok_or(Error::Unavailable)?;
        let path = Path::new(path)
            .with_file_name(format!("receiver-{}.sqlite", recovery.handle.session_id));
        if create {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
                .map_err(|_| Error::Unavailable)?;
        }
        let db = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(|_| Error::Unavailable)?;
        // Only one executor may dispatch or reconcile this lease at a time.
        // The exclusive lock belongs to the disposable journal, never the registry.
        db.busy_timeout(Duration::ZERO)
            .map_err(|_| Error::Unavailable)?;
        db.execute_batch(
            "PRAGMA trusted_schema=OFF; PRAGMA locking_mode=EXCLUSIVE;
            PRAGMA synchronous=FULL; BEGIN EXCLUSIVE; COMMIT;",
        )
        .map_err(|_| Error::Unavailable)?;
        let mut key = Hmac::<Sha256>::new_from_slice(recovery.token.as_bytes())
            .map_err(|_| Error::Unavailable)?;
        key.update(b"ozma-receiver-v1\0");
        key.update(recovery.handle.session_id.as_bytes());
        key.update(&recovery.handle.generation.to_be_bytes());
        let journal = Self { db, key };
        if create {
            journal
                .db
                .execute_batch(
                    "PRAGMA application_id=0x4f5a524a;
                CREATE TABLE command_head(singleton INTEGER PRIMARY KEY CHECK(singleton=1),
                    body BLOB NOT NULL, tag BLOB NOT NULL) STRICT;",
                )
                .map_err(|_| Error::Unavailable)?;
            let head = Head {
                id: 0,
                action: None,
                phase: Phase::New,
                sequence: 0,
                position_ms: 0,
                state: "opening".into(),
            };
            let (body, tag) = journal.encode(&head)?;
            journal
                .db
                .execute("INSERT INTO command_head VALUES(1,?,?)", params![body, tag])
                .map_err(|_| Error::Unavailable)?;
        }
        let ok = journal
            .db
            .query_row("PRAGMA integrity_check(1)", [], |r| r.get::<_, String>(0))
            .map_err(|_| Error::Unavailable)?;
        if ok != "ok" {
            return Err(Error::Unavailable);
        }
        Ok(journal)
    }

    fn encode(&self, head: &Head) -> Result<(Vec<u8>, Vec<u8>), Error> {
        let body = serde_json::to_vec(head).map_err(|_| Error::Unavailable)?;
        let mut mac = self.key.clone();
        mac.update(&body);
        Ok((body, mac.finalize().into_bytes().to_vec()))
    }

    pub fn load(&self) -> Result<Head, Error> {
        let (body,tag) = self.db.query_row("SELECT body,tag FROM main.command_head
            WHERE singleton=1 AND length(body) BETWEEN 1 AND 4096 AND length(tag)=32
            AND (SELECT count(*) FROM main.command_head)=1
            AND (SELECT application_id FROM pragma_application_id)=0x4f5a524a
            AND (SELECT count(*) FROM main.sqlite_master)=1
            AND EXISTS(SELECT 1 FROM main.sqlite_master WHERE type='table' AND name='command_head')",
            [], |r| Ok((r.get::<_,Vec<u8>>(0)?,r.get::<_,Vec<u8>>(1)?))).map_err(|_| Error::Unavailable)?;
        let mut mac = self.key.clone();
        mac.update(&body);
        mac.verify_slice(&tag).map_err(|_| Error::Unavailable)?;
        serde_json::from_slice(&body).map_err(|_| Error::Unavailable)
    }

    pub fn save(&self, head: &Head) -> Result<(), Error> {
        let (body, tag) = self.encode(head)?;
        let changed = self
            .db
            .execute(
                "UPDATE main.command_head SET body=?,tag=? WHERE singleton=1",
                params![body, tag],
            )
            .map_err(|_| Error::Unavailable)?;
        if changed != 1 {
            return Err(Error::Unavailable);
        }
        Ok(())
    }
}
