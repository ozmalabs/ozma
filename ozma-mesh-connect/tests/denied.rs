// SPDX-License-Identifier: AGPL-3.0-only
//! `fixtures/denied.json`: every write route with a read principal (legacy
//! 403), the node-credential routes with a user principal (legacy 401
//! `mesh_node_token_required`) and every authenticated route without
//! credentials (legacy 401). Same status as legacy, the edge's body for the
//! host's refusals, no event, nothing sent to Connect or a peer, no state
//! change.

mod support;

use std::time::Duration;

use serde_json::Value;
use support::*;

#[tokio::test]
async fn denied_cases_match_legacy_statuses_without_effect() {
    let h = Harness::new().await;
    let mut events = h.subscribe_all();
    let doc = fixture("denied.json");
    let before_peers = h.get("/api/v1/peers", Some("read")).await.text();
    let mut n = 0;
    for case in doc["cases"].as_array().unwrap() {
        let req = &case["request"];
        let body = req.get("body").and_then(Value::as_str).map(|b| b.as_bytes().to_vec());
        let headers = req.get("headers").and_then(Value::as_array).cloned().unwrap_or_default().iter().map(|x| (x[0].as_str().unwrap().to_string(), x[1].as_str().unwrap().to_string())).collect();
        let who_ = case["principal"].as_str();
        let a = h.request(req["method"].as_str().unwrap(), req["path"].as_str().unwrap(), "", headers, body, who(who_)).await;
        let want = case["legacy_response"]["status"].as_u64().unwrap() as u16;
        assert_eq!(a.status, want, "{}: {}", case["id"], a.text());
        if case["id"].as_str().unwrap().starts_with("user-principal-") {
            assert_eq!(a.json(), serde_json::json!({"detail": "unauthenticated"}), "{}", case["id"]);
        }
        n += 1;
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(events.try_recv().is_err(), "a refused request published an event");
    assert!(h.connect.take().is_empty(), "a refused request reached Connect");
    assert!(h.peer.take().is_empty());
    assert!(h.dataplane.commands.lock().unwrap().is_empty());
    assert_eq!(h.get("/api/v1/peers", Some("read")).await.text(), before_peers);
    assert_eq!(h.get("/api/v1/tunnels", Some("read")).await.json()["tunnels"], serde_json::json!([]));
    assert_eq!(n, doc["cases"].as_array().unwrap().len());
}
