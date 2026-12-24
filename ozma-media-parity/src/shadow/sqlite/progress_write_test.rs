// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Compiled only in the Unix library test harness. No worker entry point.
mod dispatch;
mod recovery;
use super::authorization;
use crate::shadow::{
    authorize_delivery_offer, grant_allows_playback, placement_source_grant_is_active,
    ShadowAuthDescriptor, ShadowProjectedResponse as Response, ShadowViewerBinding,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, DirBuilder, OpenOptions},
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::PathBuf,
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Deserialize)]
struct Case {
    name: String,
    auth: Option<ShadowAuthDescriptor>,
    raw: String,
    now: String,
    status: u16,
    body: Value,
    rows: Value,
}

#[derive(Deserialize)]
struct Fixture {
    seed: String,
    cases: Vec<Case>,
}

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Scratch {
    fn open(&self) -> Connection {
        Connection::open_with_flags(
            self.0.join("native.sqlite"),
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .unwrap()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Post {
    offer_id: Option<String>,
    session_id: Option<String>,
    position_ms: i64,
    duration_ms: i64,
}

fn post(
    db: &mut Connection,
    auth: Option<&ShadowAuthDescriptor>,
    raw: &str,
    now: &str,
) -> Response {
    guarded_post(db, auth, raw, now, || true)
}

fn guarded_post(
    db: &mut Connection,
    auth: Option<&ShadowAuthDescriptor>,
    raw: &str,
    now: &str,
    current: impl FnOnce() -> bool,
) -> Response {
    let viewer = ShadowViewerBinding {
        principal_user_id: "fixture-user-1".into(),
        principal_scope: "viewer:fixture-user-1".into(),
    };
    let scope = &viewer.principal_scope;
    let Some(auth) = auth else {
        return Response::unauthenticated();
    };
    if !auth
        .scopes
        .iter()
        .any(|s| matches!(s.as_str(), "admin" | "write"))
    {
        let mut denied = Response::insufficient_scope();
        denied.body["detail"]["message"] = json!("Scope 'write' required");
        return denied;
    }
    if auth.auth_method != "jwt"
        || auth.principal_kind != "user"
        || auth.principal_id != viewer.principal_user_id
    {
        return Response::detail(
            403,
            "Media progress is not bound to this authenticated user",
        );
    }
    let invalid = || Response::detail(422, "Playback progress is invalid");
    let Ok(Value::Object(fields)) = serde_json::from_str(raw) else {
        return invalid();
    };
    // Presence matters: a second identity with a null value is still an extra key.
    if fields.len() != 3 {
        return invalid();
    }
    let Ok(body) = serde_json::from_value::<Post>(Value::Object(fields)) else {
        return invalid();
    };
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    let live = authorization::load(&tx, &viewer).unwrap();
    let clock = chrono::DateTime::parse_from_rfc3339(now)
        .unwrap()
        .timestamp_millis();
    let (id, grant_id, fingerprint) = match (body.offer_id, body.session_id) {
        (Some(id), None) if (1..=256).contains(&id.chars().count()) => {
            let Some((offer, grant)) = authorize_delivery_offer(&live, scope, &id, clock) else {
                return Response::detail(404, "Active media offer is unavailable");
            };
            (id, grant.grant_id.clone(), offer.offer_fingerprint.clone())
        }
        (None, Some(id))
            if id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) =>
        {
            let session = tx
                .query_row(
                    "SELECT offer_id,grant_id,offer_payload FROM media_hls_sessions
                 WHERE session_id=? AND principal_scope=? AND state='ready' AND expires_at>?",
                    params![id, scope, now],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?)),
                )
                .optional()
                .unwrap();
            let Some((offer, grant, payload)) = session else {
                return Response::detail(404, "Active HLS session is unavailable");
            };
            (offer, grant, format!("{:x}", Sha256::digest(payload)))
        }
        _ => return invalid(),
    };
    // MediaIndex.offer_grant_is_active checks the exact grant and original offer.
    // The five-minute evidence cutoff applies to direct selection, not HLS renewal.
    let active = live.delivery_offers.iter().find(|o| {
        o.offer_id == id
            && o.offer_fingerprint == fingerprint
            && placement_source_grant_is_active(&id)
            && live.catalog_items.iter().any(|item| {
                item.provider == o.provider
                    && item.provider_item_id == o.provider_item_id
                    && item.freshness == "fresh"
                    && item.source_revision == o.source_revision
            })
            && live
                .offer_grants
                .iter()
                .any(|g| g.grant_id == grant_id && grant_allows_playback(g, o, scope, clock))
    });
    let Some(offer) = active else {
        return Response::detail(403, "Playback grant is no longer active");
    };
    let duration = body.duration_ms;
    if !(1000..=86_400_000).contains(&duration) || !(0..=duration).contains(&body.position_ms) {
        return Response::detail(422, "Playback progress is outside supported bounds");
    }
    let watched = body.position_ms * 10 >= duration * 9;
    let position = if watched { duration } else { body.position_ms };
    tx.execute(
        "INSERT INTO media_playback_progress
        (principal_scope,work_id,edition_id,position_ms,duration_ms,watched,updated_at)
        VALUES (?,?,?,?,?,?,?) ON CONFLICT(principal_scope,work_id,edition_id) DO UPDATE SET
        position_ms=excluded.position_ms,duration_ms=excluded.duration_ms,
        watched=excluded.watched,updated_at=excluded.updated_at",
        params![
            scope,
            offer.work_id,
            offer.edition_id,
            position,
            duration,
            watched,
            now
        ],
    )
    .unwrap();
    recovery::before_commit(&tx);
    if !current() {
        return Response::detail(503, "storage unavailable");
    }
    if let Err(error) = tx.commit() {
        assert_eq!(
            error.sqlite_error().map(|e| e.extended_code),
            Some(rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY),
            "unexpected commit failure: {error}"
        );
        return Response::detail(500, "Playback progress commit failed");
    }
    recovery::after_commit(db);
    Response::ok(
        json!({"progress": {"principal_scope":scope,"work_id":offer.work_id,
        "edition_id":offer.edition_id,"position_ms":position,"duration_ms":duration,
        "watched":watched,"updated_at":now}}),
    )
}

fn capture_fixture() -> Fixture {
    let output = Command::new("python3")
        .args(["-B", "scripts/progress_write_fixture.py"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let fixture: Fixture = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(fixture.cases.len(), 35);
    fixture
}

fn scratch_path(pid: u32, nonce: u128) -> PathBuf {
    std::env::temp_dir().join(format!("ozma-post-{pid}-{nonce}"))
}

fn seeded(fixture: &Fixture) -> (Scratch, u128) {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = scratch_path(std::process::id(), nonce);
    DirBuilder::new().mode(0o700).create(&path).unwrap();
    let scratch = Scratch(path);
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(scratch.0.join("native.sqlite"))
        .unwrap()
        .write_all(&STANDARD.decode(&fixture.seed).unwrap())
        .unwrap();
    (scratch, nonce)
}

fn progress_rows(db: &Connection) -> Value {
    let rows: String = db
        .query_row(
            "SELECT json_group_array(json_array(principal_scope,work_id,edition_id,
         position_ms,duration_ms,watched,updated_at) ORDER BY principal_scope,work_id,edition_id)
         FROM media_playback_progress",
            [],
            |r| r.get(0),
        )
        .unwrap();
    serde_json::from_str(&rows).unwrap()
}

#[test]
fn native_progress_writes_match_controller_post_and_reopened_rows() {
    let fixture = capture_fixture();
    let (scratch, _) = seeded(&fixture);
    let mut names = std::collections::HashSet::new();
    for case in fixture.cases {
        assert!(names.insert(case.name.clone()), "duplicate progress case");
        let got = post(
            &mut scratch.open(),
            case.auth.as_ref(),
            &case.raw,
            &case.now,
        );
        assert_eq!(
            (got.status, got.body),
            (case.status, case.body),
            "{}",
            case.name
        );
        assert_eq!(progress_rows(&scratch.open()), case.rows, "{}", case.name);
    }
}
