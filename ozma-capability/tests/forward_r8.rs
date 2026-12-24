// SPDX-License-Identifier: AGPL-3.0-only
//! Revision 8 (contract ABI 1.5) edge-forward vectors: forward.content_types
//! enforcement, nosniff, typed documents as application/json, and manifest
//! validation/ABI gating for content_types and objects. The fixture is a
//! sanitized vendored subset of the SDK revision 8 vectors with attribution.

mod common;

use std::path::Path;

use common::signed;
use ozma_capability::edge_rules::{
    edge_forward, forward_edge_headers, ForwardRendered, NodeAnswer, FORWARD_INSPECT_BYTES,
};
use ozma_capability::manifest::{abi15_manifest_features, validate_rules, ManifestDocument, Route};
use ozma_capability::routes::TemplateMatcher;
use serde_json::{json, Value};

const SOURCE_COMMIT: &str = "ac4f7cd7e59e2b2618de3bbd8f42f87f1bab5144";
const VECTOR_SHA256: &str = "bf99aa9e2f8850806089f8a15e8022b8519d1b718bf1469b30082a2163e86d77";
const MANIFEST_SHA256: &str = "f423ef9b595a025785bc3c0a6c20cda05248519f9ebf801a5fbf9a06c3fa48ac";
const PINNED_GITLINK: &str = "549db9beb5949d2d99e502ddca838de88d7c43fd";

fn fixture() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/sdk-capability-wire-revision8.json");
    let bytes = std::fs::read(&path)
        .unwrap_or_else(|e| panic!("read vendored fixture {}: {e}", path.display()));
    serde_json::from_slice(&bytes)
        .unwrap_or_else(|e| panic!("parse vendored fixture {}: {e}", path.display()))
}

fn answer(node: &Value) -> NodeAnswer {
    if node["unreachable"] == true {
        return NodeAnswer::Unreachable;
    }
    let headers: Vec<(String, String)> = serde_json::from_value(node["headers"].clone()).unwrap();
    let body = if let Some(j) = node.get("json") {
        Some(serde_json::to_vec(j).unwrap())
    } else {
        node.get("body").and_then(Value::as_str).map(|b| {
            let bytes = b.as_bytes();
            bytes[..bytes.len().min(FORWARD_INSPECT_BYTES + 1)].to_vec()
        })
    };
    NodeAnswer::Response {
        status: node["status"].as_u64().unwrap() as u16,
        headers,
        body,
    }
}

fn rendered(route: &Route, node: &NodeAnswer) -> Value {
    match edge_forward(route, node) {
        ForwardRendered::Node { status, headers } => json!([status, headers, "node"]),
        ForwardRendered::Edge { status, body } => {
            json!([status, forward_edge_headers(route), body])
        }
    }
}

#[test]
fn revision8_fixture_attribution_and_optional_env_parity() {
    let doc = fixture();
    let attr = &doc["attribution"];
    assert_eq!(attr["source_commit"], SOURCE_COMMIT);
    assert_eq!(attr["vector_sha256"], VECTOR_SHA256);
    assert_eq!(attr["manifest_sha256"], MANIFEST_SHA256);
    assert_eq!(attr["pinned_gitlink"], PINNED_GITLINK);
    assert_eq!(
        doc["revision_8"]["forward"]["cases"]
            .as_array()
            .unwrap()
            .len(),
        23
    );
    assert_eq!(
        doc["revision_8"]["typed_r6"]["cases"]
            .as_array()
            .unwrap()
            .len(),
        3
    );

    // Optional parity with an external SDK golden directory when present.
    if let Some(dir) = std::env::var_os("OZMA_CAPABILITY_VECTORS") {
        let path = std::path::PathBuf::from(dir).join("capability-wire-v1.json");
        if let Ok(bytes) = std::fs::read(&path) {
            if let Ok(external) = serde_json::from_slice::<Value>(&bytes) {
                if let Some(r8) = external.get("revision_8") {
                    assert_eq!(
                        r8["forward"], doc["revision_8"]["forward"],
                        "OZMA_CAPABILITY_VECTORS revision_8.forward parity"
                    );
                    assert_eq!(
                        r8["typed_r6"], doc["revision_8"]["typed_r6"],
                        "OZMA_CAPABILITY_VECTORS revision_8.typed_r6 parity"
                    );
                }
            }
        }
    }
}

#[test]
fn forward_content_types_and_typed_document_vectors() {
    let doc = fixture();
    let media_manifest = doc["manifests_r8"]["example.media"]["manifest"].clone();
    let media = signed(media_manifest).manifest;
    assert_eq!(
        abi15_manifest_features(&media),
        vec![
            "route hls forward content_types",
            "route logs forward content_types"
        ]
    );

    let mut ran = 0;
    for case in doc["revision_8"]["forward"]["cases"].as_array().unwrap() {
        let route = media.route(case["route"].as_str().unwrap()).unwrap();
        let got = rendered(route, &answer(&case["node"]));
        assert_eq!(got, case["expect"], "{}", case["name"]);
        ran += 1;
    }
    assert!(ran >= 20);

    // ABI 1.3 typed document routes (no content_types): a passed typed
    // document is application/json at every ABI, while a success keeps its
    // node type.
    let typed_routes: Vec<Route> = serde_json::from_value(doc["typed_routes"].clone()).unwrap();
    let mut typed_ran = 0;
    for case in doc["revision_8"]["typed_r6"]["cases"].as_array().unwrap() {
        let route = typed_routes
            .iter()
            .find(|r| r.id == case["route"].as_str().unwrap())
            .unwrap();
        let got = rendered(route, &answer(&case["node"]));
        assert_eq!(got, case["expect"], "{}", case["name"]);
        typed_ran += 1;
    }
    assert_eq!(typed_ran, 3);
}

fn document_manifest(
    m: Value,
) -> Result<ManifestDocument, ozma_capability::manifest::ManifestError> {
    ManifestDocument::from_value(json!({
        "schema": "org.ozma.controller-capability/1",
        "manifest": m,
        "signatures": [{"algorithm": "ed25519", "key_id": "k", "signature": "00"}]
    }))
}

fn accept(m: Value) -> ozma_capability::manifest::Manifest {
    let doc = document_manifest(m.clone())
        .unwrap_or_else(|e| panic!("schema rejected manifest: {e}\n{m}"));
    validate_rules(&doc.manifest, &TemplateMatcher)
        .unwrap_or_else(|e| panic!("rules rejected manifest: {e}"));
    doc.manifest
}

fn reject(m: Value, schema: bool, reason: &str) {
    let err = document_manifest(m)
        .and_then(|d| validate_rules(&d.manifest, &TemplateMatcher).map(|_| d))
        .unwrap_err();
    assert_eq!(
        err.is_schema(),
        schema,
        "expected schema={schema}, got {err}"
    );
    assert!(
        err.to_string().contains(reason),
        "error {err:?} does not contain {reason:?}"
    );
}

fn route_mut<'a>(m: &'a mut Value, id: &str) -> &'a mut Value {
    m["routes"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|r| r["id"] == id)
        .unwrap()
}

#[test]
fn forward_manifest_validation_and_abi_gating() {
    let doc = fixture();
    let base = doc["manifests_r8"]["example.media"]["manifest"].clone();
    accept(base.clone());

    // content_types requires ABI 1.5; without it the same routes are ABI 1.4.
    let mut old = base.clone();
    old["contract"]["minor"] = json!(4);
    reject(old.clone(), false, "uses ABI 1.5");
    for id in ["hls", "logs"] {
        route_mut(&mut old, id)["forward"]
            .as_object_mut()
            .unwrap()
            .remove("content_types");
    }
    accept(old);
    let mut no_headers = base.clone();
    route_mut(&mut no_headers, "hls")["forward"]
        .as_object_mut()
        .unwrap()
        .remove("headers");
    accept(no_headers);

    // content_types shape: 1..=16 unique lowercase media types, no params or wildcards.
    let mut m = base.clone();
    route_mut(&mut m, "hls")["forward"]["content_types"] = json!([]);
    reject(m, true, "content_types");
    let mut m = base.clone();
    route_mut(&mut m, "hls")["forward"]["content_types"] = json!([
        "video/x-t0",
        "video/x-t1",
        "video/x-t2",
        "video/x-t3",
        "video/x-t4",
        "video/x-t5",
        "video/x-t6",
        "video/x-t7",
        "video/x-t8",
        "video/x-t9",
        "video/x-t10",
        "video/x-t11",
        "video/x-t12",
        "video/x-t13",
        "video/x-t14",
        "video/x-t15"
    ]);
    accept(m);
    let mut m = base.clone();
    route_mut(&mut m, "hls")["forward"]["content_types"] = json!([
        "video/x-t0",
        "video/x-t1",
        "video/x-t2",
        "video/x-t3",
        "video/x-t4",
        "video/x-t5",
        "video/x-t6",
        "video/x-t7",
        "video/x-t8",
        "video/x-t9",
        "video/x-t10",
        "video/x-t11",
        "video/x-t12",
        "video/x-t13",
        "video/x-t14",
        "video/x-t15",
        "video/x-t16"
    ]);
    reject(m, true, "content_types");
    let mut m = base.clone();
    route_mut(&mut m, "hls")["forward"]["content_types"] = json!(["video/mp2t", "video/mp2t"]);
    reject(m, true, "content_types");
    for bad in [
        "text/plain; charset=utf-8",
        "Video/MP2T",
        "video/*",
        "video",
        "video/mp2t\n",
    ] {
        let mut m = base.clone();
        route_mut(&mut m, "hls")["forward"]["content_types"] = json!([bad]);
        reject(m, true, "content_types");
    }

    // headers.add may not set content-type or x-content-type-options beside content_types.
    let mut m = base.clone();
    route_mut(&mut m, "hls")["forward"]["headers"]["add"]["content-type"] = json!("video/mp2t");
    reject(m, false, "headers.add may not");
    let mut m = base.clone();
    route_mut(&mut m, "hls")["forward"]["headers"]["add"]["x-content-type-options"] =
        json!("nosniff");
    reject(m, false, "headers.add may not");
    let mut m = base.clone();
    route_mut(&mut m, "logs")["forward"]
        .as_object_mut()
        .unwrap()
        .remove("content_types");
    route_mut(&mut m, "logs")["forward"]["headers"] =
        json!({"add": {"x-content-type-options": "nosniff"}});
    accept(m);

    // objects (ABI 1.5): manifest shape, ABI gate and duplicate-type rule.
    let mut m = base.clone();
    m["objects"] = json!([{"type": "example-media.clip", "actions": ["read", "stop", "delete", "share"],
                            "description": "A clip one principal recorded"}]);
    accept(m.clone());
    let mut old_objects = m.clone();
    old_objects["contract"]["minor"] = json!(4);
    for id in ["hls", "logs"] {
        route_mut(&mut old_objects, id)["forward"]
            .as_object_mut()
            .unwrap()
            .remove("content_types");
    }
    reject(old_objects, false, "uses ABI 1.5 (objects)");
    let mut no_read = base.clone();
    no_read["objects"] = json!([{"type": "example-media.clip", "actions": ["stop", "share"]}]);
    reject(no_read, true, "read action");
    let mut empty = base.clone();
    empty["objects"] = json!([]);
    reject(empty, true, "objects");
    let mut repeated = base.clone();
    repeated["objects"] = json!([{"type": "example-media.clip", "actions": ["read", "read"]}]);
    reject(repeated, true, "unique");
    let mut many = base.clone();
    many["objects"] = json!([{"type": "example-media.clip", "actions": [
        "read","a0","a1","a2","a3","a4","a5","a6","a7","a8","a9","a10","a11","a12","a13","a14","a15"
    ]}]);
    reject(many, true, "16");
    let mut upper = base.clone();
    upper["objects"] = json!([{"type": "example-media.clip", "actions": ["read", "Stop"]}]);
    reject(upper, true, "action");
    let mut slash = base.clone();
    slash["objects"] = json!([{"type": "example-media/clip", "actions": ["read"]}]);
    reject(slash, true, "object type");
    let mut twice = base.clone();
    twice["objects"] = json!([
        {"type": "example-media.clip", "actions": ["read"]},
        {"type": "example-media.clip", "actions": ["read"]}
    ]);
    reject(twice, false, "is declared twice");
    let mut unknown = base.clone();
    unknown["objects"] =
        json!([{"type": "example-media.clip", "actions": ["read"], "owner_only": true}]);
    reject(unknown, true, "schema");
}

#[test]
fn typed_document_is_json_even_when_nodes_label_html() {
    // A direct check that pass_typed wins over node content-type at ABI 1.3.
    let doc = fixture();
    let typed_routes: Vec<Route> = serde_json::from_value(doc["typed_routes"].clone()).unwrap();
    let buses = typed_routes.iter().find(|r| r.id == "buses").unwrap();
    let node = NodeAnswer::Response {
        status: 409,
        headers: vec![
            ("content-type".into(), "text/html".into()),
            ("etag".into(), "\"e1\"".into()),
        ],
        body: Some(br#"{"ok":false,"code":"i2c.busy","error":"busy"}"#.to_vec()),
    };
    assert_eq!(
        rendered(buses, &node),
        json!([
            409,
            [
                ["content-type", "application/json"],
                ["etag", "\"e1\""],
                ["cache-control", "no-store"]
            ],
            "node"
        ])
    );
}
