// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Reauthorize the persisted session independently of the requested owner.
use super::*;

pub(in super::super) async fn call(
    worker: &Generation,
    user: &str,
    path: &str,
    body: &Value,
    status: u16,
) -> Value {
    let read = path.starts_with(&format!("{READ}?"));
    let token = worker
        .auth
        .issue(user, &[if read { Scope::Read } else { Scope::Write }]);
    let raw = if read {
        String::new()
    } else {
        body.to_string()
    };
    let (actual, value) = send_to(&worker.router, path, Some(&token), &raw).await;
    assert_eq!(actual, status, "{user} {path}");
    if path != OPEN || status != 200 {
        assert!(!value.to_string().contains("lease_token"));
    }
    value
}

pub(in super::super) fn open(offer: &str, owner: &str) -> Value {
    json!({"offer_id":offer,"owner_id":owner,"encoder_id":"enc","destination_id":"dest"})
}

pub(in super::super) fn event(lease: &Value) -> Value {
    let mut command = lease.clone();
    command["sequence"] = json!(1);
    command["event"] = json!("playing");
    command["position_ms"] = json!(321);
    command
}

pub(in super::super) fn read(lease: &Value) -> String {
    format!(
        "{READ}?session_id={}",
        lease["session_id"].as_str().unwrap()
    )
}

pub(in super::super) fn check(trace: &Trace, lease: &Value, grant: &str, active: bool, seq: i64) {
    let actual:(String,bool,bool,i64)=trace.db().query_row("SELECT grant_id,active,invalidated,coalesce(last_sequence,0) FROM playback_owner_sessions WHERE session_id=? AND generation=?",
        rusqlite::params![lease["session_id"].as_str(),lease["generation"].as_i64()],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).unwrap();
    assert_eq!(actual, (grant.into(), active, !active, seq));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn persisted_offers_isolate_viewers_and_invalidate_exact_leases() {
    let (_scratch, trace) = workspace(&capture_fixture());
    trace.at(1);
    let mut first = Generation::start(&trace.root, 1).await;
    let alternate = open("alternate", "shared");
    let primary = open("offer", "shared");
    call(&first, "bob", OPEN, &alternate, 404).await;
    let a = call(&first, "alice", OPEN, &alternate, 200).await;
    let b = call(&first, "bob", OPEN, &primary, 200).await;
    let c = call(&first, "alice", OPEN, &open("offer", "independent"), 200).await;
    check(&trace, &a, "a-first", true, 0);
    check(&trace, &b, "bob-grant", true, 0);
    call(&first, "alice", OPEN, &primary, 409).await;
    first.retire(false).await;
    let mut worker = Generation::start(&trace.root, 2).await;
    call(&worker, "alice", EVENT, &event(&a), 200).await;
    assert_eq!(
        call(&worker, "alice", &read(&a), &Value::Null, 200).await["offer_id"],
        "alternate"
    );
    let index = ManuallyDrop::new(Scratch(trace.root.join("index"))).open();
    let revoke = |grant: &str, at: Option<&str>| {
        assert_eq!(index.execute("UPDATE media_offer_grants SET revoked_at=? WHERE principal_scope='local' AND grant_id=?",rusqlite::params![at,grant]).unwrap(),1)
    };
    let past = Some("2020-01-01T00:00:00+00:00");
    revoke("a-first", past);
    call(&worker, "bob", &read(&a), &Value::Null, 404).await;
    call(&worker, "bob", EVENT, &event(&a), 404).await;
    for (key, value) in [
        ("generation", json!(1)),
        ("lease_token", b["lease_token"].clone()),
    ] {
        let mut wrong = event(&a);
        wrong[key] = value;
        assert_eq!(
            call(&worker, "alice", EVENT, &wrong, 409).await["detail"],
            "Playback session grant is stale"
        );
        check(&trace, &a, "a-first", true, 1);
    }
    assert_eq!(
        call(&worker, "alice", EVENT, &event(&a), 409).await["detail"],
        "Playback session grant is stale"
    );
    check(&trace, &a, "a-first", false, 1);
    let fresh = call(&worker, "alice", OPEN, &alternate, 200).await;
    check(&trace, &fresh, "z-backup", true, 0);
    revoke("grant", past);
    assert_eq!(
        call(&worker, "alice", &read(&c), &Value::Null, 404).await["detail"],
        "Playback media offer is unavailable"
    );
    check(&trace, &c, "grant", false, 0);
    revoke("grant", None);
    call(&worker, "alice", &read(&c), &Value::Null, 409).await;
    call(&worker, "bob", EVENT, &event(&b), 200).await;
    check(&trace, &b, "bob-grant", true, 1);
    // Both catalog and verified evidence advance: the offer is live, but the
    // old eight-field binding cannot silently follow the new revision.
    index.execute_batch("BEGIN IMMEDIATE;
        UPDATE provider_media_items SET source_revision='r2' WHERE principal_scope='local' AND provider_item_id='projector';
        UPDATE media_delivery_offers SET payload=json_set(payload,'$.source_revision','r2','$.verified_readiness_evidence.source_revision','r2') WHERE principal_scope='local' AND offer_id='alternate'; COMMIT;").unwrap();
    assert_eq!(
        call(&worker, "alice", &read(&fresh), &Value::Null, 409).await["detail"],
        "Playback session offer is stale"
    );
    check(&trace, &fresh, "z-backup", false, 0);
    // Keep the newest inactive row out of the capacity-four eviction tie.
    fs::write(trace.root.join("playback-clock"), "203").unwrap();
    let renewed = call(&worker, "alice", OPEN, &alternate, 200).await;
    revoke("a-first", None);
    // The requested offer is different from the conflicting owner's binding.
    let replacement = call(&worker, "alice", OPEN, &primary, 200).await;
    check(&trace, &renewed, "z-backup", false, 0);
    check(&trace, &replacement, "grant", true, 0);
    check(&trace, &b, "bob-grant", true, 1);
    worker.retire(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn transient_authorization_and_failed_registry_commits_preserve_owner() {
    let (_scratch, trace) = workspace(&capture_fixture());
    trace.at(1);
    let db = trace.db();
    db.pragma_update(None, "journal_mode", "DELETE").unwrap();
    let mut worker = Generation::start(&trace.root, 1).await;
    let primary = open("offer", "rollback");
    let other = open("alternate", "rollback");
    let lease = call(&worker, "alice", OPEN, &primary, 200).await;
    let path = read(&lease);
    let command = event(&lease);
    let index = ManuallyDrop::new(Scratch(trace.root.join("index"))).open();
    let original:String=index.query_row("SELECT permissions FROM media_offer_grants WHERE principal_scope='local' AND grant_id='grant'",[],|r|r.get(0)).unwrap();
    let permission = |value: &str| {
        assert_eq!(index.execute("UPDATE media_offer_grants SET permissions=? WHERE principal_scope='local' AND grant_id='grant'",[value]).unwrap(),1)
    };
    permission("not json");
    for (route, body) in [
        (path.as_str(), &Value::Null),
        (EVENT, &command),
        (OPEN, &other),
    ] {
        assert_eq!(
            call(&worker, "alice", route, body, 503).await["detail"],
            AUTH_FAILURE
        );
        check(&trace, &lease, "grant", true, 0);
    }
    call(&worker, "bob", &path, &Value::Null, 404).await;
    permission(&original);
    // A well-formed tuple with missing fields cannot prove a stale binding.
    let saved: String = db
        .query_row(
            "SELECT offer_binding FROM playback_owner_sessions WHERE generation=2",
            [],
            |r| r.get(0),
        )
        .unwrap();
    db.execute("UPDATE playback_owner_sessions SET offer_binding=json_remove(offer_binding,'$.binding[1][7]') WHERE generation=2",[]).unwrap();
    for (route, body) in [
        (path.as_str(), &Value::Null),
        (EVENT, &command),
        (OPEN, &other),
    ] {
        assert_eq!(
            call(&worker, "alice", route, body, 503).await["detail"],
            AUTH_FAILURE
        );
        check(&trace, &lease, "grant", true, 0);
    }
    db.execute(
        "UPDATE playback_owner_sessions SET offer_binding=? WHERE generation=2",
        [saved],
    )
    .unwrap();
    // A rollback-journal reader allows BEGIN IMMEDIATE but blocks COMMIT.
    db.execute_batch("BEGIN; SELECT * FROM playback_owner_meta")
        .unwrap();
    call(&worker, "alice", EVENT, &command, 503).await;
    call(&worker, "alice", OPEN, &open("alternate", "new"), 503).await;
    permission(r#"["catalog.read"]"#);
    for (route, body) in [(path.as_str(), &Value::Null), (EVENT, &command)] {
        assert_eq!(
            call(&worker, "alice", route, body, 404).await["detail"],
            "Playback media offer is unavailable"
        );
    }
    call(&worker, "alice", OPEN, &other, 409).await;
    db.execute_batch("ROLLBACK").unwrap();
    check(&trace, &lease, "grant", true, 0);
    assert_eq!(
        db.query_row("SELECT generation FROM playback_owner_meta", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        2
    );
    permission(&original);
    call(&worker, "alice", OPEN, &other, 409).await;
    call(&worker, "alice", EVENT, &command, 200).await;
    check(&trace, &lease, "grant", true, 1);
    permission(r#"["catalog.read"]"#);
    call(&worker, "alice", EVENT, &command, 404).await;
    check(&trace, &lease, "grant", false, 1);
    worker.retire(false).await;
}
