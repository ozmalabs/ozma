// SPDX-License-Identifier: AGPL-3.0-only
//! Contract ABI 1.6 (revision 9) vectors. The vendored fixture is a
//! sanitized subset of the SDK revision 9 `credential_context` section with
//! commit/hash attribution, so this test runs with the pinned older SDK
//! gitlink and without `OZMA_CAPABILITY_VECTORS`. When the environment
//! variable points at a newer vector directory, the revision 9 section is
//! also compared with the vendored copy.

use std::path::{Path, PathBuf};

use common::{minimal, signed};
use ozma_capability::context::{log_view, HttpContext, REDACTED};
use ozma_capability::edge_rules::edge_credentials;
use ozma_capability::manifest::Route;
use ozma_capability::protocol::{check_context_at, check_core_request, CapabilityFrameError};
use ozma_capability::scopes::ScopeRule;
use ozma_capability::wire::{self, Operation};
use serde_json::{json, Value};

mod common;

const SOURCE_COMMIT: &str = "1a6d8b17a5648444d4183239435e6ebd10055fe8";
const VECTOR_SHA256: &str = "bf99aa9e2f8850806089f8a15e8022b8519d1b718bf1469b30082a2163e86d77";
const SPEC_SHA256: &str = "f7870041cf6d5fb09bd0ee3ad62663f35ef10ded4f6b2673741876589f4c3566";
const PINNED_GITLINK: &str = "549db9beb5949d2d99e502ddca838de88d7c43fd";

fn fixture_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sdk-capability-wire-revision9.json")
}

fn fixture() -> Value {
    let path = fixture_path();
    let bytes = std::fs::read(&path)
        .unwrap_or_else(|e| panic!("read vendored fixture {}: {e}", path.display()));
    serde_json::from_slice(&bytes)
        .unwrap_or_else(|e| panic!("parse vendored fixture {}: {e}", path.display()))
}

fn env_revision9() -> Option<Value> {
    let dir = std::env::var_os("OZMA_CAPABILITY_VECTORS")?;
    let path = PathBuf::from(dir).join("capability-wire-v1.json");
    let bytes = std::fs::read(&path).ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    value.get("revision_9")?.get("credential_context").cloned()
}

#[test]
fn vendored_fixture_attribution_and_optional_env_parity() {
    let doc = fixture();
    let attr = &doc["attribution"];
    assert_eq!(attr["source_commit"], SOURCE_COMMIT);
    assert_eq!(attr["vector_sha256"], VECTOR_SHA256);
    assert_eq!(attr["spec_sha256"], SPEC_SHA256);
    assert_eq!(attr["pinned_gitlink"], PINNED_GITLINK);
    assert_eq!(attr["vector_section"], "revision_9.credential_context");
    assert_eq!(
        doc["revision_9"]["credential_context"]["route"]["id"],
        "jellyfin-stream"
    );

    // Optional parity: an environment pointing at the newer SDK vectors
    // must agree with the vendored sanitized subset. An older checkout
    // without revision_9 is not an error: the vendored fixture still ran.
    if let Some(env_section) = env_revision9() {
        assert_eq!(
            env_section, doc["revision_9"]["credential_context"],
            "OZMA_CAPABILITY_VECTORS revision_9 parity"
        );
    }
}

fn inbound_label(
    manifest: &ozma_capability::manifest::Manifest,
    route_id: &str,
    path: &str,
    context: Value,
    minor: u32,
) -> String {
    let payload = json!({
        "route": route_id,
        "method": "GET",
        "path": path,
        "query": "",
        "headers": [],
        "timeout_ms": 30000,
        "context": context
    });
    let env = json!({"protocol_version": 1, "request_id": "http-r9", "operation": "http", "payload": payload});
    match check_core_request(
        env.to_string().as_bytes(),
        manifest,
        &ozma_capability::Rules::default(),
        minor,
    ) {
        Ok(_) => "ok".into(),
        Err(CapabilityFrameError::Refuse(_, f)) => {
            ozma_capability::fault::fault_name(f.fault).into()
        }
        Err(CapabilityFrameError::Close(m)) => panic!("closed: {m}"),
        Err(CapabilityFrameError::NotARequest) => panic!("not a request"),
    }
}

#[test]
fn credential_context_r9() {
    let doc = fixture();
    let spec = &doc["revision_9"]["credential_context"];
    let mut route_json = spec["route"].clone();
    route_json["kind"] = json!("http");
    let route: Route = serde_json::from_value(route_json.clone()).unwrap();
    let mut m = minimal("jellyfin");
    m["contract"] = json!({"major": 1, "minor": 6});
    m["routes"] = json!([route_json.clone()]);
    let manifest = signed(m).manifest;

    let mut ran = 0;
    for case in spec["cases"].as_array().unwrap() {
        let headers: Vec<(String, String)> =
            serde_json::from_value(case["headers"].clone()).unwrap();
        let (creds, out_headers, out_query) =
            edge_credentials(&route, &headers, case["query"].as_str().unwrap());
        assert_eq!(json!(creds), case["expect_credentials"], "{}", case["name"]);
        assert_eq!(
            json!(out_headers),
            case["expect_headers"],
            "{}",
            case["name"]
        );
        assert_eq!(
            out_query,
            case["expect_query"].as_str().unwrap(),
            "{}",
            case["name"]
        );
        // The ABI 1.2 compatibility view stays the first entry.
        let (first, h2, q2) = ozma_capability::edge_rules::edge_credential(
            &route,
            &headers,
            case["query"].as_str().unwrap(),
        );
        assert_eq!(
            json!(first),
            case["expect_credentials"]
                .as_array()
                .unwrap()
                .first()
                .cloned()
                .unwrap_or(Value::Null)
        );
        assert_eq!(json!(h2), case["expect_headers"]);
        assert_eq!(q2, case["expect_query"].as_str().unwrap());
        ran += 1;
    }
    assert!(ran >= 5);

    let valid: HttpContext = serde_json::from_value(spec["valid_context"].clone()).unwrap();
    assert!(valid.well_formed());
    assert!(check_context_at(&route, &valid, ScopeRule::Hierarchy, Some(6)).is_ok());
    let singular: HttpContext =
        serde_json::from_value(json!({"credential": spec["valid_context"]["credential"]})).unwrap();
    assert!(check_context_at(&route, &singular, ScopeRule::Hierarchy, Some(5)).is_ok());
    assert!(check_context_at(&route, &singular, ScopeRule::Hierarchy, Some(6)).is_err());

    // Draft clarification: the reference revision 9 suite explicitly accepts
    // a singular-only context on ABI 1.6 when the route declares exactly one
    // source (single-source routes keep their existing credential behavior,
    // while the core sends a one-entry credentials array on 1.6).
    let path = "/Videos/00000000-0000-4000-8000-000000000001/stream";
    let first_source = spec["route"]["credential"]["sources"][0].clone();
    let mut single_route_json = route_json.clone();
    single_route_json["credential"]["sources"] = json!([first_source]);
    let single_route: Route = serde_json::from_value(single_route_json.clone()).unwrap();
    let mut single_manifest_value = minimal("jellyfin-single");
    single_manifest_value["contract"] = json!({"major": 1, "minor": 6});
    single_manifest_value["routes"] = json!([single_route_json]);
    let single_manifest = signed(single_manifest_value).manifest;
    let single_value = json!({"credential": spec["valid_context"]["credential"]});
    let single_context: HttpContext = serde_json::from_value(single_value.clone()).unwrap();
    assert!(single_context.well_formed());
    assert!(
        check_context_at(
            &single_route,
            &single_context,
            ScopeRule::Hierarchy,
            Some(6)
        )
        .is_ok(),
        "draft reference permits singular-only context for a single-source route on ABI 1.6"
    );
    assert_eq!(
        inbound_label(
            &single_manifest,
            "jellyfin-stream",
            path,
            single_value.clone(),
            6
        ),
        "ok"
    );
    let entry = spec["valid_context"]["credential"].clone();
    assert_eq!(
        inbound_label(
            &single_manifest,
            "jellyfin-stream",
            path,
            json!({"credential": entry, "credentials": [entry]}),
            6
        ),
        "ok"
    );
    assert_eq!(
        inbound_label(
            &single_manifest,
            "jellyfin-stream",
            path,
            json!({"credentials": [entry]}),
            6
        ),
        "invalid_request",
        "a credentials list must still match the singular first alias"
    );

    assert_eq!(
        inbound_label(
            &manifest,
            "jellyfin-stream",
            path,
            spec["valid_context"].clone(),
            6
        ),
        "ok"
    );
    assert_eq!(
        inbound_label(
            &manifest,
            "jellyfin-stream",
            path,
            spec["valid_context"].clone(),
            5
        ),
        "invalid_request"
    );
    assert_eq!(
        inbound_label(
            &manifest,
            "jellyfin-stream",
            path,
            json!({"credential": spec["valid_context"]["credential"]}),
            5
        ),
        "ok"
    );
    assert_eq!(
        inbound_label(
            &manifest,
            "jellyfin-stream",
            path,
            json!({"credential": spec["valid_context"]["credential"]}),
            6
        ),
        "invalid_request",
        "a multi-source route needs the full credentials list on ABI 1.6"
    );
    for case in spec["invalid_contexts"].as_array().unwrap() {
        assert_eq!(
            inbound_label(
                &manifest,
                "jellyfin-stream",
                path,
                case["context"].clone(),
                6
            ),
            "invalid_request",
            "{}",
            case["name"]
        );
    }

    let log = &spec["log"];
    let frame: Value = serde_json::from_str(log["text"].as_str().unwrap()).unwrap();
    let view = log_view(&frame);
    assert_eq!(view["payload"]["context"]["credential"]["value"], REDACTED);
    for c in view["payload"]["context"]["credentials"]
        .as_array()
        .unwrap()
    {
        assert_eq!(c["value"], REDACTED);
    }
    let shown = view.to_string();
    for secret in log["secrets"].as_array().unwrap() {
        let secret = secret.as_str().unwrap();
        assert!(!shown.contains(secret), "{secret} leaked in {shown}");
    }
    let env = wire::parse_request(
        &json!(1),
        "http-r9".into(),
        Operation::Http,
        frame["payload"].clone(),
    )
    .unwrap();
    let wire::Request::Http(p) = &env.request else {
        panic!()
    };
    for secret in log["secrets"].as_array().unwrap() {
        let secret = secret.as_str().unwrap();
        assert!(!format!("{:?}", p.context).contains(secret));
    }

    assert_eq!(spec["abi"]["with_credentials"], 6);
    assert_eq!(spec["abi"]["without_credentials"], 5);
    let request = wire::Request::Http(wire::HttpPayload {
        route: "jellyfin-stream".into(),
        method: ozma_capability::manifest::Method::Get,
        path: path.into(),
        query: Some(String::new()),
        headers: Vec::new(),
        body_b64: None,
        streamed: None,
        timeout_ms: 30_000,
        context: valid,
    });
    wire::check_abi(&request, 6).unwrap();
    assert_eq!(
        wire::check_abi(&request, 5).unwrap_err().fault,
        ozma_capability::Fault::InvalidRequest
    );
}
