// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Synthetic local owner registry with live index authorization.
mod recovery;
use super::*;
use crate::{
    playback::{
        parse_playback_event_request, parse_playback_open_request, PlaybackObservedState,
        PlaybackOpenResponse,
    },
    playback_writer::{Acquisition, Event},
};
use sha2::{Digest, Sha256};
use std::{
    io::{BufRead, BufReader},
    process::Stdio,
};

fn error(status: u16, message: &str) -> HttpResponse {
    HttpResponse::json(status, &json!({"detail":message}))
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
    let unavailable = || error(503, "Playback owner session is unavailable");
    if worker.verified(cx).is_err() {
        return unavailable();
    }
    // Serialize grant changes against this registry operation. The fixture
    // has one local viewer and one pinned offer revision for every session.
    let mut index = ManuallyDrop::new(Scratch(worker.root.join("index"))).open();
    let Ok(tx) = index.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate) else {
        return unavailable();
    };
    let viewer = crate::shadow::ShadowViewerBinding {
        principal_scope: "local".into(),
        principal_user_id: "alice".into(),
    };
    if auth.principal_id != viewer.principal_user_id {
        return error(404, "Playback session is unavailable");
    }
    let Ok(snapshot) = crate::shadow::sqlite::authorization::load(&tx, &viewer) else {
        return unavailable();
    };
    let Some((offer, grant)) = crate::shadow::authorize_delivery_offer(
        &snapshot,
        &viewer.principal_scope,
        "offer",
        snapshot.now_ms,
    ) else {
        return error(404, "Active media offer is unavailable");
    };
    let db = ManuallyDrop::new(Scratch(worker.root.join("registry")));
    let Some(registry) = worker.registry.get() else {
        return unavailable();
    };
    let registry = registry.clone().bind(offer, &grant.grant_id);
    let now = fs::read_to_string(worker.root.join("playback-clock"))
        .unwrap()
        .parse()
        .unwrap();
    let result = match (request.route.as_str(), request.path.as_str()) {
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
            registry.observe(&mut db.open(), &auth.principal_id, id, now)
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
            // The synthetic fixture supplies exactly one local offer/grant binding.
            if body.offer_id != "offer" {
                return error(404, "Active media offer is unavailable");
            }
            registry.acquire(
                &mut db.open(),
                &Acquisition {
                    principal_scope: "local".into(),
                    principal_user_id: auth.principal_id,
                    owner_id: body.owner_id,
                    encoder_id: body.encoder_id,
                    destination_id: body.destination_id,
                    offer_id: body.offer_id,
                    grant_id: Some(grant.grant_id.clone()),
                },
                now,
            )
        }
        ("media.playback.event", EVENT) => {
            let body = match parse_playback_event_request(raw) {
                Ok(body) => body,
                Err(e) => return error(e.status_code(), &e.message),
            };
            registry.record(
                &mut db.open(),
                &Event {
                    principal_scope: "local".into(),
                    principal_user_id: auth.principal_id,
                    session_id: body.session_id,
                    generation: body.generation as i64,
                    sequence: body.sequence as i64,
                    lease_token: body.lease_token,
                    position_ms: body.position_ms as i64,
                    event: json!(body.event).as_str().unwrap().into(),
                },
                now,
            )
        }
        _ => return error(404, "Unknown route"),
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
        assert_eq!(send_to(router, &path, Some(&reader), "").await.0, 404);
        for (route, body) in [(OPEN, raw.clone()), (EVENT, playing.to_string())] {
            assert_eq!(
                send_to(router, route, Some(&alice), &body).await,
                (404, json!({"detail":"Active media offer is unavailable"}))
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
                send_to(router, EVENT, Some(&alice), &playing.to_string())
                    .await
                    .0,
                409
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
