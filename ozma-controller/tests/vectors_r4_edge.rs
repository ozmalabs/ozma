// SPDX-License-Identifier: AGPL-3.0-only
//! The revision 4 (ABI 1.1) edge vectors that the controller edge answers:
//! CORS preflights and CORS on ordinary responses (`capability-wire-v1.json`
//! `revision_4.edge`, sdk-a44 by default or `$OZMA_CAPABILITY_VECTORS`).
//! The rest of revision 4 runs in `ozma-capability/tests/vectors_r4.rs`.

use std::path::PathBuf;

use axum::http::{HeaderMap, HeaderName, HeaderValue};
use ozma_capability::manifest::ManifestDocument;
use ozma_capability::routes::{methods_at, TemplateMatcher};
use ozma_controller::cors::CorsPolicy;
use serde_json::{json, Value};

fn golden(name: &str) -> Option<Value> {
    let dir = std::env::var_os("OZMA_CAPABILITY_VECTORS")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../sdk-a44/conformance/golden"));
    match std::fs::read(dir.join(name)) {
        Ok(b) => Some(serde_json::from_slice(&b).unwrap()),
        Err(e) => {
            eprintln!("SKIP: vectors not found in {} ({e})", dir.display());
            None
        }
    }
}

fn headers(v: &Value) -> HeaderMap {
    let mut h = HeaderMap::new();
    for p in v.as_array().unwrap() {
        h.append(
            HeaderName::try_from(p[0].as_str().unwrap()).unwrap(),
            HeaderValue::from_str(p[1].as_str().unwrap()).unwrap(),
        );
    }
    h
}

fn sorted(h: &HeaderMap) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = h.iter().map(|(n, x)| (n.as_str().to_string(), x.to_str().unwrap().to_string())).collect();
    v.sort();
    v
}

fn sorted_json(v: &Value) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> =
        v.as_array().unwrap().iter().map(|p| (p[0].as_str().unwrap().to_lowercase(), p[1].as_str().unwrap().to_string())).collect();
    out.sort();
    out
}

#[test]
fn cors_preflight_and_responses() {
    let (Some(w), Some(m)) = (golden("capability-wire-v1.json"), golden("controller-capability-v1.json")) else { return };
    let e = &w["revision_4"]["edge"];
    let cors = &e["cors"];
    let policy = CorsPolicy {
        allow_origins: serde_json::from_value(cors["origins"].clone()).unwrap(),
        allow_credentials: cors["credentials"] == true,
        max_age: cors["max_age"].as_u64().unwrap(),
        ..CorsPolicy::default()
    };
    let docs: Vec<ManifestDocument> = ["audio", "media", "example.terminal"]
        .iter()
        .map(|id| ManifestDocument::from_value(m["manifests"][*id].clone()).unwrap())
        .chain(std::iter::once(ManifestDocument::from_value(m["manifests_r4"]["example.edge"].clone()).unwrap()))
        .collect();
    for case in e["preflight"].as_array().unwrap() {
        let path = case["path"].as_str().unwrap();
        let routes = docs.iter().flat_map(|d| d.manifest.routes.iter().map(|r| r.shape()));
        let (status, got) = match methods_at(&TemplateMatcher, routes, path) {
            None => (404, Vec::new()),
            Some(methods) => {
                let r = policy.preflight(&headers(&case["headers"]), &methods);
                (r.status().as_u16(), sorted(r.headers()))
            }
        };
        assert_eq!(json!(status), case["expect"][0], "{case}");
        assert_eq!(got, sorted_json(&case["expect"][1]), "{case}");
    }
    for case in e["cors_responses"].as_array().unwrap() {
        let mut r = axum::response::Response::new(axum::body::Body::empty());
        *r.headers_mut() = headers(&case["response"]);
        policy.apply(&headers(&case["request"]), &mut r);
        assert_eq!(sorted(r.headers()), sorted_json(&case["expect"]), "{case}");
    }
}
