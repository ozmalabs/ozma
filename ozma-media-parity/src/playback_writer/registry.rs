//! Validation for the exact v1 Python fixture schema and string-valued bindings.
use rusqlite::{Connection, Error, Result, Transaction, TransactionBehavior};
use serde_json::Value;
use std::collections::HashSet;

// Compare definitions, not just object names: a same-named nonunique or
// differently filtered index would silently remove a writer fence.
const SCHEMA: [&str; 5] = [
    "CREATE TABLE playback_owner_meta (
        singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
        schema_version INTEGER NOT NULL, generation INTEGER NOT NULL, boot_epoch TEXT NOT NULL
    )",
    "CREATE TABLE playback_owner_sessions (
        session_id TEXT PRIMARY KEY, generation INTEGER NOT NULL, token_digest BLOB NOT NULL,
        principal_scope TEXT NOT NULL, principal_user_id TEXT NOT NULL, owner_id TEXT NOT NULL,
        encoder_id TEXT NOT NULL, destination_id TEXT NOT NULL, offer_id TEXT NOT NULL,
        grant_id TEXT, offer_binding TEXT NOT NULL, state TEXT NOT NULL, last_sequence INTEGER,
        position_ms INTEGER NOT NULL, active INTEGER NOT NULL, expired INTEGER NOT NULL,
        invalidated INTEGER NOT NULL, boot_epoch TEXT NOT NULL, created_at REAL NOT NULL,
        updated_at REAL NOT NULL, expires_at REAL NOT NULL
    )",
    "CREATE UNIQUE INDEX playback_owner_sessions_generation_idx ON playback_owner_sessions(generation)",
    "CREATE UNIQUE INDEX playback_owner_sessions_active_owner_idx ON playback_owner_sessions(
        principal_scope, principal_user_id, owner_id
    ) WHERE active = 1",
    "CREATE INDEX playback_owner_sessions_inactive_idx ON playback_owner_sessions(
        active, updated_at, created_at, session_id
    )",
];

fn require(ok: bool) -> Result<()> {
    ok.then_some(()).ok_or(Error::InvalidQuery)
}

fn uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

fn binding(text: &str, offer: &str) -> Result<()> {
    require(text.len() <= 1024 * 1024)?;
    let root: Value = serde_json::from_str(text).map_err(|_| Error::InvalidQuery)?;
    fn tuple(v: &Value) -> Result<&Vec<Value>> {
        require(v.as_array().is_some_and(|a| a.len() == 2) && v[0] == "tuple")?;
        v[1].as_array().ok_or(Error::InvalidQuery)
    }
    fn string(v: &Value) -> Result<&str> {
        require(v.as_array().is_some_and(|a| a.len() == 2) && v[0] == "str")?;
        v[1].as_str().ok_or(Error::InvalidQuery)
    }
    require(root.as_object().is_some_and(|o| o.len() == 2) && root["version"] == 1)?;
    let mut keys = HashSet::new();
    for pair in tuple(&root["binding"])? {
        let fields = tuple(pair)?;
        require(fields.len() == 2)?;
        let key = string(&fields[0])?;
        let value = string(&fields[1])?;
        require(!key.is_empty() && keys.insert(key) && (key != "offer_id" || value == offer))?;
    }
    require(keys.contains("offer_id"))
}

pub(super) fn validate(tx: &Transaction<'_>, pinned_session: Option<&str>) -> Result<String> {
    require(tx.query_row("PRAGMA main.application_id", [], |r| r.get::<_, i64>(0))? == 0x4f5a5057)?;
    require(
        !tx.query_row("SELECT EXISTS(SELECT 1 FROM temp.sqlite_schema)", [], |r| {
            r.get::<_, bool>(0)
        })?,
    )?;
    let mut schema = tx.prepare("SELECT sql FROM main.sqlite_schema WHERE sql IS NOT NULL")?;
    let mut seen = HashSet::new();
    for definition in schema.query_map([], |r| r.get::<_, String>(0))? {
        let definition = definition?;
        let index = SCHEMA
            .iter()
            .position(|expected| {
                expected
                    .split_whitespace()
                    .eq(definition.split_whitespace())
            })
            .ok_or(Error::InvalidQuery)?;
        require(seen.insert(index))?;
    }
    require(seen.len() == SCHEMA.len())?;
    let (generation, epoch) = tx.query_row(
        "SELECT generation, boot_epoch FROM playback_owner_meta
        WHERE singleton=1 AND schema_version=1 AND (SELECT count(*) FROM playback_owner_meta)=1",
        [],
        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
    )?;
    require(generation >= 0 && uuid(&epoch))?;
    let mut stmt = tx.prepare("SELECT * FROM playback_owner_sessions")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let text = |name: &str| row.get::<_, String>(name);
        let int = |name: &str| row.get::<_, i64>(name);
        for name in [
            "session_id",
            "principal_scope",
            "principal_user_id",
            "owner_id",
            "encoder_id",
            "destination_id",
            "offer_id",
        ] {
            let value = text(name)?;
            require(
                !value.is_empty()
                    && value.chars().count() <= 256
                    && !value.chars().any(char::is_control),
            )?;
        }
        if let Some(grant) = row.get::<_, Option<String>>("grant_id")? {
            require(!grant.is_empty() && grant.chars().count() <= 256)?;
        }
        require(
            uuid(&text("boot_epoch")?)
                && (1..=generation).contains(&int("generation")?)
                && row.get::<_, Vec<u8>>("token_digest")?.len() == 32
                && (0..(1_i64 << 53)).contains(&int("position_ms")?)
                && row
                    .get::<_, Option<i64>>("last_sequence")?
                    .is_none_or(|s| s > 0),
        )?;
        for name in ["created_at", "updated_at", "expires_at"] {
            require(row.get::<_, f64>(name)?.is_finite())?;
        }
        for name in ["active", "expired", "invalidated"] {
            require(matches!(int(name)?, 0 | 1))?;
        }
        let terminal = match text("state")?.as_str() {
            "opening" | "playing" | "paused" => false,
            "closed" | "ended" | "failed" | "lost" => true,
            _ => return Err(Error::InvalidQuery),
        };
        require(
            int("active")? == 0 || (!terminal && int("expired")? == 0 && int("invalidated")? == 0),
        )?;
        // Bound record checks exact encoded equality after authentication and
        // reports a changed binding as a conflict, as required by the handoff.
        if pinned_session != Some(text("session_id")?.as_str()) {
            binding(&text("offer_binding")?, &text("offer_id")?)?;
        }
    }
    Ok(epoch)
}

pub(super) fn reopen(db: &mut Connection, epoch: &str) -> Result<()> {
    require(uuid(epoch))?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let previous = validate(&tx, None)?;
    if previous == epoch {
        tx.execute(
            "UPDATE playback_owner_sessions SET active=0, expired=1 WHERE boot_epoch!=?",
            [epoch],
        )?;
    } else {
        tx.execute("UPDATE playback_owner_sessions SET active=0, expired=1", [])?;
        require(
            tx.execute(
                "UPDATE playback_owner_meta SET boot_epoch=? WHERE singleton=1 AND boot_epoch=?",
                [epoch, &previous],
            )? == 1,
        )?;
    }
    tx.commit()
}
