// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Lose the reply between a successful registry commit and handler return.
use super::*;

const LOG: &str = "owner-attempts";
const FAULT: &str = "lose-owner-reply";

// Count even rejected retries. The registry requires the exact Python schema,
// so no trigger, extra table, session ID or credential is used for this log.
pub(super) fn attempt(worker: &Writer, path: &str) {
    let log = worker.root.join(LOG);
    if log.exists() {
        let marker = match path {
            OPEN => b'O',
            EVENT => b'E',
            _ => unreachable!(),
        };
        fs::OpenOptions::new()
            .append(true)
            .open(log)
            .unwrap()
            .write_all(&[marker])
            .unwrap();
    }
}

pub(super) fn committed(worker: &Writer, path: &str) {
    if fs::read_to_string(worker.root.join(FAULT)).as_deref().ok() == Some(path) {
        std::process::exit(LOST);
    }
}

impl Trace {
    fn attempts(&self, expected: &[u8]) {
        assert_eq!(fs::read(self.root.join(LOG)).unwrap(), expected);
    }

    async fn request(&self, worker: &Generation, path: &str, body: Value, expected: u16) -> Value {
        let jwt = worker.auth.issue("alice", &[Scope::Write]);
        let (status, reply) = send_to(&worker.router, path, Some(&jwt), &body.to_string()).await;
        assert_eq!(status, expected);
        if path != OPEN || status != 200 {
            assert!(!reply.to_string().contains("lease_token"));
        }
        reply
    }

    async fn lose(&self, mut worker: Generation, path: &str, body: Value) {
        let fault = self.root.join(FAULT);
        fs::write(&fault, path).unwrap();
        self.request(&worker, path, body, 504).await;
        worker.retire(true).await;
        fs::remove_file(fault).unwrap();
    }

    async fn open(&mut self, worker: &Generation, generation: u64) {
        let body = self.request(worker, OPEN, self.open_body(), 200).await;
        let lease: PlaybackOpenResponse = serde_json::from_value(body).unwrap();
        assert_eq!(lease.generation, generation);
        crate::playback::validate_lease_token(&lease.lease_token).unwrap();
        self.lease = Some(lease);
    }

    // Inspect the stopped/reopened registry without reconstructing a lost token.
    fn opening(&self) -> String {
        self.db()
            .query_row(
                "SELECT session_id FROM playback_owner_sessions WHERE owner_id='second'
             AND principal_scope='local' AND principal_user_id='alice' AND generation=2
             AND state='opening' AND active=1 AND last_sequence IS NULL
             AND created_at=202 AND expires_at=212 AND length(token_digest)=32
             AND (SELECT generation FROM playback_owner_meta)=2
             AND (SELECT count(*) FROM playback_owner_sessions WHERE owner_id='second')=1",
                [],
                |row| row.get(0),
            )
            .unwrap()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lost_acquisition_waits_for_expiry() {
    let (_scratch, mut trace) = workspace(&capture_fixture());
    fs::write(trace.root.join(LOG), []).unwrap();
    let first = Generation::start(&trace.root, 1).await;
    trace.at(1);
    trace.lose(first, OPEN, trace.open_body()).await;
    trace.attempts(b"O");
    let orphan = trace.opening();
    assert!(trace.lease.is_none());

    let mut next = Generation::start(&trace.root, 2).await;
    trace.attempts(b"O");
    assert_eq!(trace.opening(), orphan);
    let clock = trace.root.join("playback-clock");
    fs::write(&clock, "211.999").unwrap();
    let conflict = trace.request(&next, OPEN, trace.open_body(), 409).await;
    assert_eq!(
        conflict,
        json!({"detail":"Playback owner already has an active writer"})
    );
    assert_eq!(trace.opening(), orphan);
    fs::write(&clock, "212").unwrap();
    trace.open(&next, 3).await;
    let fenced: bool = trace
        .db()
        .query_row(
            "SELECT active=0 AND expired=1 AND invalidated=1 AND last_sequence IS NULL
         FROM playback_owner_sessions WHERE session_id=? AND generation=2",
            [&orphan],
            |r| r.get(0),
        )
        .unwrap();
    assert!(fenced);
    let mut stale = trace.event_body(2);
    stale["session_id"] = json!(orphan);
    stale["generation"] = json!(2);
    trace.request(&next, EVENT, stale, 403).await;
    let reply = trace.request(&next, EVENT, trace.event_body(2), 200).await;
    assert_eq!(
        reply,
        json!({"state":"playing","generation":3,"sequence":1})
    );
    next.retire(false).await;
    trace.attempts(b"OOOEE");
    trace.python_readback(2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lost_event_requires_readback_before_advancing() {
    let (_scratch, mut trace) = workspace(&capture_fixture());
    fs::write(trace.root.join(LOG), []).unwrap();
    let first = Generation::start(&trace.root, 1).await;
    trace.at(1);
    trace.open(&first, 2).await;
    trace.check(1);
    trace.at(2);
    trace.lose(first, EVENT, trace.event_body(2)).await;
    trace.attempts(b"OE");
    trace.check(2);
    trace.python_readback(1);

    let mut next = Generation::start(&trace.root, 2).await;
    trace.attempts(b"OE");
    trace.check(2);
    let lease = trace.lease.as_ref().unwrap();
    let path = format!("{READ}?session_id={}", lease.session_id);
    let reader = next.auth.issue("alice", &[Scope::Read]);
    let other = next.auth.issue("bob", &[Scope::Read]);
    assert_eq!(send_to(&next.router, &path, None, "").await.0, 401);
    assert_eq!(send_to(&next.router, &path, Some(&other), "").await.0, 404);
    assert_eq!(
        send_to(
            &next.router,
            &format!("{path}&session_id=other"),
            Some(&reader),
            ""
        )
        .await
        .0,
        422
    );
    let (status, state) = send_to(&next.router, &path, Some(&reader), "").await;
    assert_eq!(status, 200);
    assert_eq!(state["generation"], lease.generation);
    assert_eq!(state["state"], "playing");
    assert_eq!(state["active"], true);
    assert!(!state.to_string().contains(&lease.lease_token));
    assert!(state.get("token_digest").is_none());
    let observed = state["sequence"].as_u64().unwrap();
    let persisted: u64 = trace
        .db()
        .query_row(
            "SELECT last_sequence FROM playback_owner_sessions WHERE session_id=? AND generation=?
         AND principal_scope='local' AND principal_user_id='alice' AND active=1 AND state='playing'
         AND (SELECT generation FROM playback_owner_meta)=2",
            rusqlite::params![lease.session_id, lease.generation],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(observed, persisted);
    assert_eq!(observed, 1);
    // Explicit duplicate after reconciliation, distinguishable from a Host retry.
    let duplicate = trace.request(&next, EVENT, trace.event_body(2), 409).await;
    assert_eq!(
        duplicate,
        json!({"detail":"Playback event sequence is stale"})
    );
    trace.check(2);
    trace.at(9);
    let mut close = trace.event_body(9);
    close["sequence"] = json!(observed + 1);
    let reply = trace.request(&next, EVENT, close, 200).await;
    assert_eq!(reply, json!({"state":"closed","sequence":2,"generation":2}));
    trace.check(9);
    let stale = trace.event_body(11);
    trace.at(10);
    trace.open(&next, 3).await;
    let denial = trace.request(&next, EVENT, stale, 409).await;
    assert_eq!(
        denial,
        json!({"detail":"Playback session is no longer active"})
    );
    trace.request(&next, EVENT, trace.event_body(2), 200).await;
    next.retire(false).await;
    trace.attempts(b"OEEEOEE");
    trace.python_readback(2);
}
