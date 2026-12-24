// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Test-only writer for a fresh Python registry backup, on one Linux boot.
#![cfg(target_os = "linux")]

use hmac::digest::CtOutput;
use rusqlite::{
    params, types::ValueRef, Connection, OpenFlags, OptionalExtension, TransactionBehavior,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

#[derive(Deserialize)]
struct Fixture {
    copy: PathBuf,
    steps: Vec<Step>,
}

#[derive(Deserialize)]
struct Step {
    now: f64,
    request: Event,
    result: Value,
    persisted: Value,
}

#[derive(Deserialize)]
struct Event {
    session_id: String,
    principal_scope: String,
    principal_user_id: String,
    lease_token: String,
    generation: i64,
    #[serde(default)] // Invalidation carries neither sequence nor position.
    sequence: i64,
    #[serde(default)]
    position_ms: i64,
    event: String,
}

fn rejection(status: u16, message: &str) -> Value {
    json!({"status": status, "message": message})
}

fn record(db: &mut Connection, e: &Event, now: f64) -> rusqlite::Result<Value> {
    // Dropping the transaction on rejection rolls back the sweep as well.
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute(
        "UPDATE playback_owner_sessions SET expired=1, active=0
         WHERE expired=0 AND (expires_at <= ? OR boot_epoch !=
             (SELECT boot_epoch FROM playback_owner_meta WHERE singleton=1))",
        [now],
    )?;
    let token_hash = Sha256::digest(e.lease_token.as_bytes());
    if e.event == "invalidate" {
        // The fully fenced invalidate_session form returns false on mismatch,
        // committing the expiry sweep in either case.
        let changed = tx.execute(
            "UPDATE playback_owner_sessions SET active=0, invalidated=1
             WHERE session_id=? AND principal_scope=? AND principal_user_id=?
               AND generation=? AND token_digest=?",
            params![
                e.session_id,
                e.principal_scope,
                e.principal_user_id,
                e.generation,
                &token_hash[..]
            ],
        )?;
        tx.commit()?;
        return Ok(json!(changed == 1));
    }
    let lease = tx
        .query_row(
            "SELECT token_digest, generation, expired, active, last_sequence, state,
                    position_ms, expires_at
         FROM playback_owner_sessions
         WHERE session_id=? AND principal_scope=? AND principal_user_id=?",
            params![e.session_id, e.principal_scope, e.principal_user_id],
            |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, bool>(2)?,
                    row.get::<_, bool>(3)?,
                    row.get::<_, Option<i64>>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, i64>(6)?,
                    row.get::<_, f64>(7)?,
                ))
            },
        )
        .optional()?;
    let Some((digest, generation, expired, active, previous, state, position, deadline)) = lease
    else {
        return Ok(rejection(404, "Playback session is unavailable"));
    };
    let supplied = CtOutput::<Sha256>::new(token_hash);
    let stored: [u8; 32] = digest
        .as_slice()
        .try_into()
        .expect("fixture SHA-256 length");
    if supplied != CtOutput::<Sha256>::new(stored.into()) {
        return Ok(rejection(403, "Playback lease is invalid"));
    }
    if e.generation != generation {
        return Ok(rejection(409, "Playback session generation is stale"));
    }
    if expired {
        return Ok(rejection(409, "Playback lease has expired"));
    }
    if !active {
        return Ok(rejection(409, "Playback session is no longer active"));
    }
    if previous.is_some_and(|seq| e.sequence <= seq) {
        return Ok(rejection(409, "Playback event sequence is stale"));
    }
    let (next, position, deadline, active) = match e.event.as_str() {
        "heartbeat" => (state.as_str(), position, now + 10.0, true),
        "seeked" => (state.as_str(), e.position_ms, deadline, true),
        "playing" | "paused" => (e.event.as_str(), e.position_ms, deadline, true),
        "closed" | "failed" | "ended" => (e.event.as_str(), e.position_ms, deadline, false),
        _ => panic!("unsupported fixture event"),
    };
    let changed = tx.execute(
        "UPDATE playback_owner_sessions
         SET state=?, last_sequence=?, position_ms=?, updated_at=?, active=?, expires_at=?
         WHERE session_id=? AND principal_scope=? AND principal_user_id=?
           AND generation=? AND token_digest=? AND last_sequence IS ?
           AND active=1 AND expired=0 AND invalidated=0",
        params![
            next,
            e.sequence,
            position,
            now,
            active,
            deadline,
            e.session_id,
            e.principal_scope,
            e.principal_user_id,
            generation,
            digest,
            previous
        ],
    )?;
    if changed != 1 {
        return Ok(rejection(409, "Playback session is no longer active"));
    }
    let observed = tx.query_row(
        "SELECT offer_id, owner_id, encoder_id, destination_id FROM playback_owner_sessions
         WHERE session_id=?",
        [&e.session_id],
        |row| {
            Ok(json!({
                "session_id": e.session_id, "offer_id": row.get::<_, String>(0)?,
                "owner_id": row.get::<_, String>(1)?, "encoder_id": row.get::<_, String>(2)?,
                "destination_id": row.get::<_, String>(3)?, "generation": generation,
                "sequence": e.sequence, "position_ms": position, "state": next,
                "active": active, "expired": false,
            }))
        },
    )?;
    tx.commit()?;
    Ok(observed)
}

fn snapshot(db: &Connection) -> rusqlite::Result<Value> {
    let rows = |sql: &str| -> rusqlite::Result<Vec<Value>> {
        let mut stmt = db.prepare(sql)?;
        let mapped = stmt.query_map([], |row| {
            let mut object = json!({});
            for (i, name) in row.as_ref().column_names().iter().enumerate() {
                object[*name] = match row.get_ref(i)? {
                    ValueRef::Null => Value::Null,
                    ValueRef::Integer(n) => json!(n),
                    ValueRef::Real(n) => json!(n),
                    ValueRef::Text(s) => json!(std::str::from_utf8(s).unwrap()),
                    ValueRef::Blob(b) => {
                        json!(b.iter().map(|x| format!("{x:02x}")).collect::<String>())
                    }
                };
            }
            Ok(object)
        })?;
        mapped.collect()
    };
    let meta = rows("SELECT * FROM playback_owner_meta")?;
    assert_eq!(meta.len(), 1);
    Ok(
        json!({"meta": meta[0], "sessions": rows("SELECT * FROM playback_owner_sessions ORDER BY generation")?}),
    )
}

#[test]
fn playback_write() -> Result<(), Box<dyn std::error::Error>> {
    let mut child = Command::new("python3")
        .args(["-I", "-B", "scripts/playback_write_fixture.py"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    child.stdin.as_mut().unwrap().write_all(b"fixture\n")?;
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line)?;
    let fixture: Fixture = serde_json::from_str(&line)?;
    assert_eq!(fixture.steps.len(), 36);
    let deadline = |db: &Connection, event: &Event| -> rusqlite::Result<f64> {
        db.query_row(
            "SELECT expires_at FROM playback_owner_sessions WHERE session_id=?",
            [&event.session_id],
            |row| row.get(0),
        )
    };
    let mut renewals = 0;
    for (i, step) in fixture.steps.iter().enumerate() {
        let mut db = Connection::open_with_flags(&fixture.copy, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        let heartbeat = step.request.event == "heartbeat";
        let before = heartbeat
            .then(|| deadline(&db, &step.request))
            .transpose()?;
        let result = record(&mut db, &step.request, step.now)?;
        drop(db);
        let reopened =
            Connection::open_with_flags(&fixture.copy, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        assert_eq!(result, step.result, "result at step {i}");
        if let Some(old) = before {
            let expected = if result.get("status").is_some() {
                old
            } else {
                renewals += 1;
                assert_eq!(result["position_ms"], 350);
                assert_eq!(result["state"], "playing");
                step.now + 10.0
            };
            assert_eq!(
                deadline(&reopened, &step.request)?,
                expected,
                "heartbeat deadline at step {i}"
            );
        }
        // Never dump stored token digests in assertion output.
        assert!(
            snapshot(&reopened)? == step.persisted,
            "persisted state at step {i}"
        );
    }
    assert_eq!(renewals, 1);
    assert!(child.wait()?.success()); // wait closes stdin, releasing the temp directory
    assert!(!fixture.copy.exists());
    Ok(())
}
