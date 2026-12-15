// SPDX-License-Identifier: AGPL-3.0-only
//! The grid fixtures (`ozma-controller/capabilities/grid/fixtures/http.json`,
//! captured from the Python controller) replayed against the Rust handlers
//! in isolation: same Grid name, empty leased storage, no health loop, as
//! `capture.py` ran them. Values listed as volatile are compared by type.

use std::sync::{Arc, Mutex};

use ozma_capability::manifest::Method;
use ozma_grid::capability::{handle, route, Routed};
use ozma_grid::model::Grid;
use ozma_grid::store::Store;
use ozma_grid::LeaseMarker;
use serde_json::Value;

fn fixtures() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../ozma-controller/capabilities/grid/fixtures")
}

fn scrub(v: &mut Value, pointers: &[String]) {
    for p in pointers {
        if let Some(x) = v.pointer_mut(p) {
            assert!(x.is_number(), "volatile {p} is {x}");
            *x = Value::from(0);
        }
    }
}

fn grid(dir: &std::path::Path) -> Arc<Mutex<Grid>> {
    LeaseMarker {
        capability: "grid".into(),
        resource: "state".into(),
        holder: "rust".into(),
        epoch: 1,
    }
    .write(dir)
    .unwrap();
    let store = Store::open(dir, "rust").unwrap();
    Arc::new(Mutex::new(Grid::open("Fixture Grid".into(), 7381, store)))
}

fn run(g: &Arc<Mutex<Grid>>, req: &Value) -> (u16, Option<Value>, Option<String>) {
    let method = Method::parse(req["method"].as_str().unwrap()).unwrap();
    let path = req["path"].as_str().unwrap();
    let query: String = req
        .get("query")
        .and_then(Value::as_object)
        .map(|q| {
            form_urlencoded::Serializer::new(String::new())
                .extend_pairs(q.iter().map(|(k, v)| (k.as_str(), v.as_str().unwrap())))
                .finish()
        })
        .unwrap_or_default();
    let body: Vec<u8> = match (req.get("json"), req.get("body")) {
        (Some(j), _) => serde_json::to_vec(j).unwrap(),
        (None, Some(Value::String(s))) => s.as_bytes().to_vec(),
        _ => Vec::new(),
    };
    let content_type = req
        .get("headers")
        .and_then(Value::as_array)
        .and_then(|h| h.iter().find(|p| p[0] == "content-type"))
        .map(|p| p[1].as_str().unwrap().to_string());
    let Routed::Op(op) = route(method, path) else {
        panic!("no route for {method:?} {path}")
    };
    let resp = match handle(g, op, &query, content_type.as_deref(), &body) {
        Ok(r) => r,
        Err(_) => ozma_grid::capability::internal_error(),
    };
    let bytes = match resp.body {
        ozma_capability::ResponseBody::Full(b) => b,
        other => panic!("unexpected body {other:?}"),
    };
    let ct = resp.headers.iter().find(|(n, _)| n == "content-type").map(|(_, v)| v.clone());
    if ct.as_deref() == Some("application/json") {
        (resp.status, Some(serde_json::from_slice(&bytes).unwrap()), None)
    } else {
        (resp.status, None, Some(String::from_utf8(bytes.to_vec()).unwrap()))
    }
}

#[test]
fn http_fixtures_replay_in_isolation() {
    let path = fixtures().join("http.json");
    let doc: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let g = grid(dir.path());
    let mut n = 0;
    for step in doc["steps"].as_array().unwrap() {
        let id = step["id"].as_str().unwrap();
        let (status, json, text) = run(&g, &step["request"]);
        let want = &step["response"];
        assert_eq!(status as u64, want["status"].as_u64().unwrap(), "{id} status");
        let volatile: Vec<String> = step
            .get("volatile")
            .and_then(Value::as_array)
            .map(|v| v.iter().map(|p| p.as_str().unwrap().to_string()).collect())
            .unwrap_or_default();
        match (json, text) {
            (Some(mut j), _) => {
                scrub(&mut j, &volatile);
                assert_eq!(&j, &want["json"], "{id} body");
            }
            (None, Some(t)) => assert_eq!(t, want["text"].as_str().unwrap(), "{id} text"),
            _ => unreachable!(),
        }
        n += 1;
    }
    assert_eq!(n, 42);
    // The state file is the legacy format and reloads to the same state.
    let before = g.lock().unwrap().show_state();
    let reloaded = grid(dir.path());
    assert_eq!(reloaded.lock().unwrap().show_state(), before);
}

#[test]
fn reads_state_python_wrote() {
    // grid_state.json as GridService._save writes it (json.dumps indent=2), keys out of order.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("grid_state.json"),
        r#"{
  "desks": {
    "z": {"id": "z", "name": "Z", "host": "192.0.2.1", "port": 7380, "marks": [], "failover_group": "g", "priority": 1, "online": true, "last_seen": 12.5},
    "a": {"id": "a", "name": "A", "host": "192.0.2.2", "port": 7380, "marks": [], "failover_group": "g", "priority": 9, "online": false, "last_seen": 13.5}
  },
  "claims": {"m": {"mark_id": "m", "desk_id": "z", "claimed_at": 1.0, "shared": false}},
  "feeds": {}
}"#,
    )
    .unwrap();
    let g = grid(dir.path());
    let state = serde_json::to_value(g.lock().unwrap().show_state()).unwrap();
    let ids: Vec<&str> = state["desks"].as_array().unwrap().iter().map(|d| d["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["z", "a"]);
    assert_eq!(state["claims"][0]["desk_id"], "z");
}
