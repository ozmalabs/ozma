// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Synthetic local owner registry with live index authorization.
pub(super) mod bindings;
mod recovery;
use super::*;
use crate::{
    playback::{
        parse_playback_event_request, parse_playback_open_request, PlaybackObservedState,
        PlaybackOpenResponse,
    },
    playback_writer::{Acquisition, Event, StoredLease, Writer as Registry},
};
use sha2::{Digest, Sha256};
use std::{
    io::{BufRead, BufReader},
    process::Stdio,
};

fn error(status: u16, message: &str) -> HttpResponse {
    HttpResponse::json(status, &json!({"detail":message}))
}

const AUTH_FAILURE: &str = "Media playback authorization is unavailable";
const REGISTRY_FAILURE: &str = "Playback owner session is unavailable";
type Denial = (u16, &'static str);

fn authorize(
    registry: &Registry,
    live: &crate::shadow::ShadowSnapshot,
    id: &str,
    stored: Option<&StoredLease>,
) -> Result<(Registry, String), Denial> {
    let scope = &live.viewer.principal_scope;
    let (offer, grant) = crate::shadow::authorize_delivery_offer(live, scope, id, live.now_ms)
        .ok_or((404, "Playback media offer is unavailable"))?;
    let mut bound = registry.clone().bind(offer, &grant.grant_id);
    if let Some(lease) = stored {
        if !bound
            .matches_stored(lease)
            .map_err(|_| (503, AUTH_FAILURE))?
        {
            return Err((409, "Playback session offer is stale"));
        }
    }
    if grant.grant_id.chars().count() > 256 {
        return Err((503, AUTH_FAILURE));
    }
    if stored.is_some_and(|s| s.grant != grant.grant_id) {
        return Err((409, "Playback session grant is stale"));
    }
    if !crate::shadow::offer_grant_is_active(
        live,
        scope,
        id,
        &grant.grant_id,
        &offer.offer_fingerprint,
        live.now_ms,
    ) {
        return Err((403, "Playback grant is no longer active"));
    }
    Ok((bound, grant.grant_id.clone()))
}

enum CommandBody {
    Open(crate::playback::PlaybackOpenRequest),
    Read(String),
    Record(Event),
}

pub(super) async fn dispatch(worker: &Writer, request: HttpRequest, cx: &Cx) -> HttpResponse {
    let read = request.path == READ && request.route == "media.playback.read";
    if !read {
        recovery::attempt(worker, &request.path);
    }
    let auth = authenticated(&request);
    if auth.auth_method != "jwt"
        || auth.principal_kind != "user"
        || !auth
            .scopes
            .iter()
            .any(|s| s == "admin" || s == if read { "read" } else { "write" })
    {
        return error(403, "Playback writer required");
    }
    let bytes = request.body.bytes().await.unwrap();
    let Ok(raw) = std::str::from_utf8(&bytes) else {
        return error(422, "Playback request body is invalid");
    };
    let unavailable = || error(503, REGISTRY_FAILURE);
    if worker.verified(cx).is_err() {
        return unavailable();
    }
    let user = auth.principal_id;
    let scope = match user.as_str() {
        "fixture-user-1"
            if worker.discovery_port.get().is_some() || ownership::enabled(&worker.root) =>
        {
            "viewer:fixture-user-1"
        }
        "alice" => "local",
        "bob" => "viewer:bob",
        _ => {
            return error(
                403,
                "Media playback is not bound to this authenticated user",
            )
        }
    };
    let command = match (request.route.as_str(), request.path.as_str()) {
        ("media.playback.read", READ) => {
            let Some(id) = request.query.strip_prefix("session_id=").filter(|id| {
                !id.is_empty()
                    && id.len() <= 256
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            }) else {
                return error(422, "session_id is required");
            };
            CommandBody::Read(id.into())
        }
        ("media.playback.open", OPEN) => {
            let body = match parse_playback_open_request(raw) {
                Ok(body) => body,
                Err(e) => return error(e.status_code(), &e.message),
            };
            if body
                .owner_id
                .trim()
                .to_ascii_lowercase()
                .starts_with("receiver:")
            {
                return error(422, "Receiver ownership is reserved for configured devices");
            }
            CommandBody::Open(body)
        }
        ("media.playback.event", EVENT) => {
            let body = match parse_playback_event_request(raw) {
                Ok(body) => body,
                Err(e) => return error(e.status_code(), &e.message),
            };
            CommandBody::Record(Event {
                principal_scope: scope.into(),
                principal_user_id: user.clone(),
                session_id: body.session_id,
                generation: body.generation as i64,
                sequence: body.sequence as i64,
                lease_token: body.lease_token,
                position_ms: body.position_ms as i64,
                event: json!(body.event).as_str().unwrap().into(),
            })
        }
        _ => return error(404, "Unknown route"),
    };
    let Some(registry) = worker.registry.get() else {
        return unavailable();
    };
    let Some(now) = fs::read_to_string(worker.root.join("playback-clock"))
        .ok()
        .and_then(|s| s.parse::<f64>().ok())
    else {
        return unavailable();
    };
    let open = |dir: &str| {
        rusqlite::Connection::open_with_flags(
            worker.root.join(dir).join("native.sqlite"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
    };
    let Ok(mut db) = open("registry") else {
        return unavailable();
    };
    if db.busy_timeout(Duration::ZERO).is_err() {
        return unavailable();
    }
    let id = match &command {
        CommandBody::Read(id) => Some(id),
        CommandBody::Record(e) => Some(&e.session_id),
        CommandBody::Open(_) => None,
    };
    let stored = if let Some(id) = id {
        match registry.lookup(&mut db, scope, &user, id, false, now) {
            Ok(Some(s)) => Some(s),
            Ok(None) => return error(404, "Playback session is unavailable"),
            Err(_) => return unavailable(),
        }
    } else {
        None
    };
    // Keep the index write reservation through reauthorization and registry commit.
    let auth_failure = || error(503, AUTH_FAILURE);
    let discovery = worker
        .discovery_port
        .get()
        .filter(|_| scope == "viewer:fixture-user-1");
    if discovery.is_some()
        && !worker
            .progress
            .get()
            .is_some_and(|index| index.check_files("index/native.sqlite").is_ok())
    {
        return auth_failure();
    }
    let Ok(mut index) = open("index") else {
        return auth_failure();
    };
    let Ok(tx) = index.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate) else {
        return auth_failure();
    };
    let viewer = crate::shadow::ShadowViewerBinding {
        principal_scope: scope.into(),
        principal_user_id: user.clone(),
    };
    let snapshot = if let Some(&port) = discovery {
        provider_sync::discovery::playback_time(&tx).and_then(|ms| {
            crate::shadow::sqlite::authorization::load_discovery(&tx, &viewer, port, ms)
        })
    } else {
        crate::shadow::sqlite::authorization::load(&tx, &viewer)
    };
    let Ok(live) = snapshot else {
        return auth_failure();
    };
    if worker.verified(cx).is_err() {
        return unavailable();
    }
    let result = if let CommandBody::Open(body) = command {
        let (bound, grant) = match authorize(registry, &live, &body.offer_id, None) {
            Ok(pair) => pair,
            Err((status, message)) => return error(status, message),
        };
        let acquisition = Acquisition {
            principal_scope: scope.into(),
            principal_user_id: user.clone(),
            owner_id: body.owner_id,
            encoder_id: body.encoder_id,
            destination_id: body.destination_id,
            offer_id: body.offer_id,
            grant_id: Some(grant),
        };
        let mut attempt = 0;
        loop {
            attempt += 1;
            if worker.verified(cx).is_err() {
                return unavailable();
            }
            let result = bound.acquire(&mut db, &acquisition, now);
            if !matches!(&result, Ok(v) if v["status"] == 409) {
                break result;
            }
            let active =
                match registry.lookup(&mut db, scope, &user, &acquisition.owner_id, true, now) {
                    Ok(active) => active,
                    Err(_) => return unavailable(),
                };
            if let Some(active) = active {
                match authorize(registry, &live, &active.offer, Some(&active)) {
                    Ok(_) => break result,
                    Err((503, message)) => return error(503, message),
                    Err(_) => {
                        let _ = registry.invalidate(&mut db, &active, None, now);
                    }
                }
            }
            if attempt == 3 {
                break result;
            }
        }
    } else {
        let lease = stored.as_ref().unwrap();
        let event = match &command {
            CommandBody::Record(e) => Some(e),
            _ => None,
        };
        let bound = match authorize(registry, &live, &lease.offer, Some(lease)) {
            Ok((bound, _)) => bound,
            Err((status, message)) => {
                if status != 503 {
                    let _ = registry.invalidate(&mut db, lease, event, now);
                }
                return error(status, message);
            }
        };
        if let Some(event) = event {
            bound.record(&mut db, event, now)
        } else {
            bound.observe(&mut db, &user, id.unwrap(), now)
        }
    };
    let Ok(mut value) = result else {
        return unavailable();
    };
    if let Some(status) = value["status"].as_u64() {
        return error(status as u16, value["message"].as_str().unwrap());
    }
    if !read {
        recovery::committed(worker, &request.path);
    }
    if request.path == EVENT {
        let observed: PlaybackObservedState = serde_json::from_value(value).unwrap();
        value = json!(observed.event_response());
    }
    HttpResponse::json(200, &value).header("cache-control", "no-store")
}

pub(super) struct Trace {
    root: PathBuf,
    steps: Vec<Value>,
    lease: Option<PlaybackOpenResponse>,
}

impl Trace {
    pub(super) fn python_readback(&self, generation: u64) {
        let script =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/playback_worker_readback.py");
        let mut child = std::process::Command::new("python3")
            .args(["-IB"])
            .arg(script)
            .arg(generation.to_string())
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .current_dir(&self.root)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        serde_json::to_writer(child.stdin.take().unwrap(), self.lease.as_ref().unwrap()).unwrap();
        assert!(child.wait().unwrap().success());
    }

    pub(super) fn seed(root: &Path) -> Self {
        let mut python = std::process::Command::new("python3")
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .args(["-B", "scripts/playback_write_fixture.py"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = python.stdin.take().unwrap();
        input.write_all(b"fixture\n").unwrap();
        let mut line = String::new();
        BufReader::new(python.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let mut fixture: Value = serde_json::from_str(&line).unwrap();
        let trace = &mut fixture["acquisitions"][0];
        fs::copy(
            trace["copy"].as_str().unwrap(),
            root.join("registry/native.sqlite"),
        )
        .unwrap();
        drop(input);
        assert!(python.wait().unwrap().success());
        Self {
            root: root.into(),
            steps: serde_json::from_value(trace["steps"].take()).unwrap(),
            lease: None,
        }
    }

    fn db(&self) -> rusqlite::Connection {
        ManuallyDrop::new(Scratch(self.root.join("registry"))).open()
    }

    fn at(&self, step: usize) -> &Value {
        let s = &self.steps[step];
        fs::write(self.root.join("playback-clock"), s["now"].to_string()).unwrap();
        s
    }

    fn open_body(&self) -> Value {
        let r = &self.steps[1]["request"];
        json!({"offer_id":r["offer_id"],"owner_id":r["owner_id"],"encoder_id":r["encoder_id"],"destination_id":r["destination_id"]})
    }

    fn event_body(&self, step: usize) -> Value {
        let r = &self.steps[step]["request"];
        let mut event = json!(self.lease.as_ref().unwrap());
        for field in ["sequence", "event", "position_ms"] {
            event[field] = r[field].clone();
        }
        event
    }

    fn check(&self, step: usize) {
        let lease = self.lease.as_ref().unwrap();
        let (state, digest): (String, Vec<u8>) = self.db().query_row(
            "SELECT json_array(principal_scope,principal_user_id,owner_id,encoder_id,destination_id,offer_id,grant_id,generation,state,last_sequence,position_ms,active,expired,invalidated,updated_at,expires_at),token_digest FROM playback_owner_sessions WHERE session_id=?",
            [&lease.session_id], |r| Ok((r.get(0)?,r.get(1)?))).unwrap();
        assert!(digest[..] == Sha256::digest(lease.lease_token.as_bytes())[..]);
        let row = self.steps[step]["persisted"]["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["generation"] == lease.generation)
            .unwrap();
        let fields = [
            "principal_scope",
            "principal_user_id",
            "owner_id",
            "encoder_id",
            "destination_id",
            "offer_id",
            "grant_id",
            "generation",
            "state",
            "last_sequence",
            "position_ms",
            "active",
            "expired",
            "invalidated",
            "updated_at",
            "expires_at",
        ];
        assert_eq!(
            serde_json::from_str::<Value>(&state).unwrap(),
            json!(fields.map(|f| &row[f]))
        );
    }

    pub(super) async fn acquire(&mut self, router: &Loopback, auth: &CoreAuth) {
        let alice = auth.issue("alice", &[Scope::Write]);
        let read = auth.issue("alice", &[Scope::Read]);
        let raw = self.open_body().to_string();
        self.at(1);
        assert_eq!(send_to(router, OPEN, None, &raw).await.0, 401);
        assert_eq!(send_to(router, OPEN, Some(&read), &raw).await.0, 403);
        let mut forged = self.open_body();
        forged["principal_user_id"] = json!("bob");
        assert_eq!(
            send_to(router, OPEN, Some(&alice), &forged.to_string())
                .await
                .0,
            422
        );
        let marker = self.root.join("registry/.ozma-lease-epoch");
        fs::write(&marker, "99").unwrap();
        assert_eq!(send_to(router, OPEN, Some(&alice), &raw).await.0, 503);
        fs::write(&marker, "1").unwrap();
        let boot: String = self
            .db()
            .query_row("SELECT boot_epoch FROM playback_owner_meta", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(
            boot,
            fs::read_to_string("/proc/sys/kernel/random/boot_id")
                .unwrap()
                .trim()
        );
        self.db()
            .execute(
                "UPDATE playback_owner_meta SET boot_epoch='00000000-0000-4000-8000-000000000001'",
                [],
            )
            .unwrap();
        assert_eq!(send_to(router, OPEN, Some(&alice), &raw).await.0, 503);
        self.db()
            .execute("UPDATE playback_owner_meta SET boot_epoch=?", [boot])
            .unwrap();
        let app_id: i64 = self
            .db()
            .query_row("PRAGMA application_id", [], |r| r.get(0))
            .unwrap();
        assert_eq!(app_id, 0x4f5a5057);
        self.db().pragma_update(None, "application_id", 0).unwrap();
        assert_eq!(send_to(router, OPEN, Some(&alice), &raw).await.0, 503);
        self.db()
            .pragma_update(None, "application_id", app_id)
            .unwrap();
        let (status, body) = send_to(router, OPEN, Some(&alice), &raw).await;
        assert_eq!(status, 200);
        let lease: PlaybackOpenResponse = serde_json::from_value(body).unwrap();
        crate::playback::validate_lease_token(&lease.lease_token).unwrap();
        assert_eq!(
            json!(lease.generation),
            self.steps[1]["result"]["generation"]
        );
        self.lease = Some(lease);
        self.check(1);
        let reader = auth.issue("alice", &[Scope::Read]);
        let path = format!(
            "{READ}?session_id={}",
            self.lease.as_ref().unwrap().session_id
        );
        let (status, opening) = send_to(router, &path, Some(&reader), "").await;
        assert_eq!(status, 200);
        assert_eq!(opening["state"], "opening");
        assert_eq!(opening["sequence"], 0);
        let playing = self.event_body(2);
        let index = ManuallyDrop::new(Scratch(self.root.join("index"))).open();
        let set_revocation = |date: Option<&str>| {
            assert_eq!(index.execute("UPDATE media_offer_grants SET revoked_at=? WHERE principal_scope='local' AND grant_id='grant'", [date]).unwrap(), 1);
        };
        set_revocation(Some("2020-01-01T00:00:00+00:00"));
        // A mismatched credential cannot invalidate the Python trace's lease.
        let mut forged = playing.clone();
        forged["lease_token"] = json!("incorrect");
        for (route, body) in [(OPEN, raw.clone()), (EVENT, forged.to_string())] {
            assert_eq!(
                send_to(router, route, Some(&alice), &body).await,
                (404, json!({"detail":"Playback media offer is unavailable"}))
            );
            self.check(1);
        }
        set_revocation(None);
        for (field, value) in [("grant_id", "replacement"), ("offer_binding", "{}")] {
            let db = self.db();
            let sql = format!("UPDATE playback_owner_sessions SET {field}=? WHERE generation=2");
            let original: String = db
                .query_row(
                    &format!("SELECT {field} FROM playback_owner_sessions WHERE generation=2"),
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            if field == "offer_binding" {
                let binding: Value = serde_json::from_str(&original).unwrap();
                assert_eq!(binding["binding"][1].as_array().unwrap().len(), 8);
            }
            db.execute(&sql, [value]).unwrap();
            assert_eq!(
                send_to(router, EVENT, Some(&alice), &forged.to_string())
                    .await
                    .0,
                if field == "offer_binding" { 503 } else { 409 }
            );
            db.execute(&sql, [original]).unwrap();
            self.check(1);
        }
        let s = self.at(2);
        let expected = &s["result"];
        assert_eq!(
            send_to(router, EVENT, Some(&alice), &playing.to_string()).await,
            (
                200,
                json!({"state":expected["state"],"sequence":expected["sequence"],"generation":expected["generation"]})
            )
        );
        self.check(2);
        let conflict = &self.at(3)["result"];
        assert_eq!(
            send_to(router, OPEN, Some(&alice), &raw).await,
            (409, json!({"detail":conflict["message"]}))
        );
    }

    pub(super) async fn resume(&mut self, router: &Loopback, auth: &CoreAuth) {
        let alice = auth.issue("alice", &[Scope::Write]);
        let bob = auth.issue("bob", &[Scope::Write]);
        self.check(2);
        let close = self.event_body(9);
        self.at(9);
        let mut wrong = close.clone();
        wrong["lease_token"] = json!("incorrect");
        let mut stale = close.clone();
        stale["generation"] = json!(1);
        for (token, body, status, message) in [
            (&bob, close.clone(), 404, "Playback session is unavailable"),
            (&alice, wrong, 403, "Playback lease is invalid"),
            (&alice, stale, 409, "Playback session generation is stale"),
            (
                &alice,
                self.event_body(2),
                409,
                "Playback event sequence is stale",
            ),
        ] {
            assert_eq!(
                send_to(router, EVENT, Some(token), &body.to_string()).await,
                (status, json!({"detail":message}))
            );
            self.check(2);
        }
        assert_eq!(
            send_to(router, EVENT, Some(&alice), &close.to_string()).await,
            (200, json!({"state":"closed","generation":2,"sequence":2}))
        );
        self.check(9);
        self.at(10);
        let (status, body) =
            send_to(router, OPEN, Some(&alice), &self.open_body().to_string()).await;
        assert_eq!(status, 200);
        let new: PlaybackOpenResponse = serde_json::from_value(body).unwrap();
        let old = self.lease.as_ref().unwrap();
        assert_eq!(new.generation, old.generation + 1);
        assert!(new.lease_token != old.lease_token && new.session_id != old.session_id);
        self.at(11);
        assert_eq!(
            send_to(
                router,
                EVENT,
                Some(&alice),
                &self.event_body(11).to_string()
            )
            .await,
            (
                409,
                json!({"detail":"Playback session is no longer active"})
            )
        );
        let mut command = self.event_body(2);
        command["session_id"] = json!(new.session_id);
        command["generation"] = json!(new.generation);
        assert_eq!(
            send_to(router, EVENT, Some(&alice), &command.to_string())
                .await
                .0,
            403
        );
        let untouched: bool = self
            .db()
            .query_row(
                "SELECT active=1 AND state='opening' AND last_sequence IS NULL
             FROM playback_owner_sessions WHERE session_id=? AND owner_id='second'",
                [&new.session_id],
                |r| r.get(0),
            )
            .unwrap();
        assert!(untouched);
        command["lease_token"] = json!(new.lease_token);
        assert_eq!(
            send_to(router, EVENT, Some(&alice), &command.to_string()).await,
            (
                200,
                json!({"state":"playing","generation":new.generation,"sequence":1})
            )
        );
        self.lease = Some(new);
    }
}
