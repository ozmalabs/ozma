// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Route the real sanitized M0 and revision-9 vectors through the production
//! `ozma-capability` Rust edge and context validator. These tests import the
//! sibling crate directly; they do not duplicate its implementation.

use ozma_capability::context::{log_view, Credential, HttpContext};
use ozma_capability::edge_rules::{edge_credential, edge_credentials};
use ozma_capability::fault::fault_name;
use ozma_capability::manifest::{CredentialIn, Route};
use ozma_capability::protocol::check_context_at;
use ozma_capability::scopes::ScopeRule;
use ozma_capability::{Fault, FaultError};
use ozma_media_parity::m0::M0WireFixture;
use ozma_media_parity::sdk::Revision9Fixture;
use ozma_media_parity::wire::{
    assert_no_credential_leak, edge_credentials as model_edge_credentials,
    legacy_direct_stream_status, log_view_value, validate_context, CredentialLocation,
    CredentialRecord, HttpContextRecord, RawHttpRequest, RouteDeclaration,
};
use serde_json::{json, Value};

fn lower_headers(headers: &[(String, String)]) -> Vec<(String, String)> {
    headers
        .iter()
        .map(|(name, value)| (name.to_ascii_lowercase(), value.clone()))
        .collect()
}

fn production_route(declaration: &RouteDeclaration) -> Route {
    let mut value = serde_json::to_value(declaration).expect("route declaration serializes");
    value["kind"] = json!("http");
    serde_json::from_value(value).expect("route declaration is accepted by ozma-capability")
}

fn production_credential(record: &CredentialRecord) -> Credential {
    Credential {
        kind: record.kind.clone(),
        in_: match record.location {
            CredentialLocation::Header => CredentialIn::Header,
            CredentialLocation::Query => CredentialIn::Query,
        },
        name: record.name.clone(),
        value: record.value.clone(),
    }
}

fn production_context(records: &[CredentialRecord]) -> HttpContext {
    if records.is_empty() {
        HttpContext::anonymous()
    } else {
        HttpContext {
            credential: records.first().map(production_credential),
            credentials: Some(records.iter().map(production_credential).collect()),
            ..HttpContext::default()
        }
    }
}

fn assert_invalid_request(result: Result<(), FaultError>, context: &str) {
    let error = result.expect_err(context);
    assert_eq!(fault_name(error.fault), "invalid_request", "{context}");
    assert_eq!(error.fault, Fault::InvalidRequest, "{context}");
}

fn assert_m0_route_through_production(
    source_order: &[ozma_media_parity::wire::DeclaredSource],
    vector: &ozma_media_parity::m0::M0CredentialVector,
) {
    let declaration = vector.route(source_order);
    let route = production_route(&declaration);
    let raw = vector.reconstruct_raw_request().unwrap();

    let (production_creds, production_headers, production_query) =
        edge_credentials(&route, &raw.headers, &raw.query);
    let production_json = serde_json::to_value(&production_creds).unwrap();
    let expected_json = serde_json::to_value(&vector.ordered_context_credentials).unwrap();
    let production_records: Vec<CredentialRecord> =
        serde_json::from_value(production_json.clone()).unwrap();
    assert_eq!(
        production_json, expected_json,
        "{}: production edge credentials",
        vector.id
    );
    assert_eq!(
        serde_json::to_string(&production_creds).unwrap(),
        serde_json::to_string(&vector.ordered_context_credentials).unwrap(),
        "{}: production credential field order and values",
        vector.id
    );
    let expected_headers =
        lower_headers(&vector.expected_forwarded_request.header_pairs().unwrap());
    assert_eq!(
        production_headers, expected_headers,
        "{}: production edge forwarded headers",
        vector.id
    );
    assert_eq!(
        production_query,
        vector.expected_forwarded_request.query_string().unwrap(),
        "{}: production edge forwarded query",
        vector.id
    );
    assert_no_credential_leak(&declaration, &production_headers, &production_query).unwrap();
    // ABI 1.2 compatibility view is exactly the first production credential.
    let (first, compatibility_headers, compatibility_query) =
        edge_credential(&route, &raw.headers, &raw.query);
    assert_eq!(
        first
            .as_ref()
            .map(|item| serde_json::to_value(item).unwrap()),
        expected_json
            .as_array()
            .and_then(|items| items.first().cloned()),
        "{}: compatibility credential",
        vector.id
    );
    assert_eq!(compatibility_headers, production_headers);
    assert_eq!(compatibility_query, production_query);

    // The independent contract model must agree with the production edge.
    let model = model_edge_credentials(&declaration, &raw).unwrap();
    assert_eq!(
        model.credentials, vector.ordered_context_credentials,
        "{}: independent model",
        vector.id
    );
    assert_eq!(model.forwarded_headers, production_headers);
    assert_eq!(model.forwarded_query, production_query);

    let context = production_context(&production_records);
    assert!(
        context.well_formed(),
        "{}: production context shape",
        vector.id
    );
    check_context_at(&route, &context, ScopeRule::Hierarchy, Some(6))
        .unwrap_or_else(|error| panic!("{}: ABI 1.6 check_context_at: {error:?}", vector.id));
    assert_invalid_request(
        check_context_at(&route, &context, ScopeRule::Hierarchy, Some(5)),
        &format!("{}: ABI 1.5 check_context_at", vector.id),
    );
    assert_eq!(context.clone().for_minor(5).credentials, None);
    assert_eq!(
        context.clone().for_minor(5).credential,
        context.credential.clone()
    );
    check_context_at(
        &route,
        &context.clone().for_minor(5),
        ScopeRule::Hierarchy,
        Some(5),
    )
    .unwrap_or_else(|error| panic!("{}: ABI 1.5 stripped context: {error:?}", vector.id));
    assert_invalid_request(
        check_context_at(
            &route,
            &context.clone().for_minor(5),
            ScopeRule::Hierarchy,
            Some(6),
        ),
        &format!("{}: ABI 1.6 multi-source singular-only", vector.id),
    );

    // Production validator and independent validator agree on the valid context.
    let model_context: HttpContextRecord = vector.expected_context();
    assert_eq!(
        serde_json::to_value(&context).unwrap(),
        serde_json::to_value(&model_context).unwrap(),
        "{}: production context JSON vs independent context",
        vector.id
    );
    validate_context(&declaration, &model_context, Some(6)).unwrap();

    // The legacy direct-stream decision modeled from production credentials
    // preserves the exact sanitized M0 expected outcome.
    assert_eq!(
        legacy_direct_stream_status(&production_records),
        vector.expected_status,
        "{}: expected legacy decision {}",
        vector.id,
        vector.expected_legacy_decision
    );

    // Production log_view redacts the same singular/plural values as the
    // independent model and keeps field metadata/order observable.
    let frame = json!({
        "protocol_version": 1,
        "request_id": format!("prod-m0-{}", vector.id),
        "operation": "http",
        "payload": {
            "route": route.id,
            "method": "GET",
            "path": route.path,
            "query": production_query,
            "headers": production_headers,
            "timeout_ms": 30000,
            "context": serde_json::to_value(&context).unwrap(),
        }
    });
    let production_log = log_view(&frame);
    let model_log = log_view_value(&frame);
    assert_eq!(
        production_log, model_log,
        "{}: production log_view vs independent redaction",
        vector.id
    );
    let serialized_log = production_log.to_string();
    for item in &vector.ordered_context_credentials {
        assert!(
            !serialized_log.contains(&item.value),
            "{}: production log leaked a credential value",
            vector.id
        );
    }
    assert!(production_log["payload"]["context"]
        .get("credentials")
        .and_then(Value::as_array)
        .is_some_and(|items| items.len() == vector.ordered_context_credentials.len()));
}

#[test]
fn m0_ordered_credential_vectors_route_through_production_edge() {
    let fixture = M0WireFixture::load_authoritative().unwrap();
    assert_eq!(fixture.credential_context.vectors.len(), 12);
    for vector in &fixture.credential_context.vectors {
        assert_m0_route_through_production(&fixture.credential_context.source_order, vector);
    }
}

#[test]
fn revision9_draft_vectors_route_through_production_edge_and_validator() {
    let fixture = Revision9Fixture::load().expect("vendored SDK revision 9 fixture loads");
    let context = &fixture.credential_context;
    assert_eq!(context.abi.with_credentials, 6);
    assert_eq!(context.abi.without_credentials, 5);
    let declaration = context.route.clone();
    let route = production_route(&declaration);
    assert_eq!(route.id, "jellyfin-stream");

    for case in &context.cases {
        let (production_creds, production_headers, production_query) =
            edge_credentials(&route, &case.headers, &case.query);
        assert_eq!(
            serde_json::to_value(&production_creds).unwrap(),
            serde_json::to_value(&case.expect_credentials).unwrap(),
            "{}: production edge credentials",
            case.name
        );
        assert_eq!(
            production_headers, case.expect_headers,
            "{}: production forwarded headers",
            case.name
        );
        assert_eq!(
            production_query, case.expect_query,
            "{}: production forwarded query",
            case.name
        );
        let (first, compatibility_headers, compatibility_query) =
            edge_credential(&route, &case.headers, &case.query);
        assert_eq!(
            first
                .as_ref()
                .map(|item| serde_json::to_value(item).unwrap()),
            case.expect_credentials
                .first()
                .map(|item| serde_json::to_value(item).unwrap()),
            "{}: compatibility credential",
            case.name
        );
        assert_eq!(compatibility_headers, case.expect_headers);
        assert_eq!(compatibility_query, case.expect_query);

        let raw = RawHttpRequest::new(case.headers.clone(), case.query.clone());
        let model = model_edge_credentials(&declaration, &raw).unwrap();
        assert_eq!(model.credentials, case.expect_credentials, "{}", case.name);
        assert_eq!(model.forwarded_headers, production_headers);
        assert_eq!(model.forwarded_query, production_query);

        let production_ctx = production_context(&case.expect_credentials);
        assert!(production_ctx.well_formed(), "{}", case.name);
        check_context_at(&route, &production_ctx, ScopeRule::Hierarchy, Some(6))
            .unwrap_or_else(|error| panic!("{}: ABI 1.6: {error:?}", case.name));
        assert_eq!(production_ctx.clone().for_minor(5).credentials, None);
        let model_ctx = if case.expect_credentials.is_empty() {
            HttpContextRecord::default()
        } else {
            HttpContextRecord {
                credential: case.expect_credentials.first().cloned(),
                credentials: Some(case.expect_credentials.clone()),
            }
        };
        validate_context(&declaration, &model_ctx, Some(6)).unwrap();
        if case.expect_credentials.is_empty() {
            // No source is present, so both credential fields are omitted and
            // the same empty context is valid on older ABIs too.
            assert!(production_ctx.credential.is_none());
            assert!(production_ctx.credentials.is_none());
            check_context_at(&route, &production_ctx, ScopeRule::Hierarchy, Some(5))
                .unwrap_or_else(|error| {
                    panic!("{}: empty context at ABI 1.5: {error:?}", case.name)
                });
            validate_context(&declaration, &model_ctx, Some(5)).unwrap();
        } else {
            assert_invalid_request(
                check_context_at(&route, &production_ctx, ScopeRule::Hierarchy, Some(5)),
                &format!("{}: ABI 1.5", case.name),
            );
            assert!(validate_context(&declaration, &model_ctx, Some(5)).is_err());
        }
    }

    let valid_context: HttpContext =
        serde_json::from_value(serde_json::to_value(&context.valid_context).unwrap()).unwrap();
    assert!(valid_context.well_formed());
    check_context_at(&route, &valid_context, ScopeRule::Hierarchy, Some(6))
        .expect("production ABI 1.6 accepts valid_context");
    assert_invalid_request(
        check_context_at(&route, &valid_context, ScopeRule::Hierarchy, Some(5)),
        "valid_context on ABI 1.5",
    );

    for invalid in &context.invalid_contexts {
        let production_ctx: HttpContext =
            serde_json::from_value(serde_json::to_value(&invalid.context).unwrap())
                .unwrap_or_else(|error| panic!("{}: deserialize: {error}", invalid.name));
        let result = check_context_at(&route, &production_ctx, ScopeRule::Hierarchy, Some(6));
        let error = result.expect_err(&format!(
            "{}: production check_context_at accepted invalid context",
            invalid.name
        ));
        assert_eq!(
            fault_name(error.fault),
            invalid.expect,
            "{}: production fault",
            invalid.name
        );
        // The independent validator rejects the same context at ABI 1.6;
        // its message may differ, but the contract outcome is identical.
        assert!(validate_context(&declaration, &invalid.context, Some(6)).is_err());
    }
}

#[test]
fn production_edge_preserves_raw_transport_repetition_but_rejects_context_duplicates() {
    let fixture = M0WireFixture::load_authoritative().unwrap();
    let template = &fixture.credential_context.vectors[0];
    let declaration = template.route(&fixture.credential_context.source_order);
    let route = production_route(&declaration);

    let raw = RawHttpRequest::new(
        vec![
            (
                "Authorization".to_string(),
                "MediaBrowser Client=\"Ozma\", Token=\"<auth-first-token>\"".to_string(),
            ),
            ("X-Emby-Token".to_string(), "<first-header-token>".to_string()),
            ("X-Emby-Token".to_string(), "<second-header-token>".to_string()),
            ("Range".to_string(), "bytes=5-15".to_string()),
            ("X-Trace".to_string(), "a".to_string()),
            ("X-Trace".to_string(), "b".to_string()),
        ],
        "api_key=%3Cfirst-ticket%3E&api_key=%3Csecond-ticket%3E&PlaySessionId=p&PlaySessionId=q&other=1",
    );
    let (production_creds, production_headers, production_query) =
        edge_credentials(&route, &raw.headers, &raw.query);
    assert_eq!(
        serde_json::to_value(&production_creds).unwrap(),
        json!([
            {"kind":"jellyfin_stream","in":"query","name":"api_key","value":"<first-ticket>"},
            {"kind":"jellyfin_stream","in":"header","name":"x-emby-token","value":"<first-header-token>"},
            {"kind":"jellyfin_stream","in":"header","name":"authorization","value":"MediaBrowser Client=\"Ozma\", Token=\"<auth-first-token>\""}
        ]),
        "first matching header / first query value wins per source"
    );
    assert_eq!(
        production_headers,
        vec![
            ("range".to_string(), "bytes=5-15".to_string()),
            ("x-trace".to_string(), "a".to_string()),
            ("x-trace".to_string(), "b".to_string()),
        ],
        "declared credential headers stripped, duplicate non-credential headers preserved"
    );
    assert_eq!(
        production_query, "PlaySessionId=p&PlaySessionId=q&other=1",
        "declared credential queries stripped, duplicate non-credential query preserved"
    );
    let production_records: Vec<CredentialRecord> =
        serde_json::from_value(serde_json::to_value(&production_creds).unwrap()).unwrap();
    let context = production_context(&production_records);
    check_context_at(&route, &context, ScopeRule::Hierarchy, Some(6))
        .expect("production edge output has unique ordered context credentials");

    // The SDK draft forbids duplicate credential sources in context.credentials.
    let mut duplicate_same = context.clone();
    let first = duplicate_same.credentials.as_ref().unwrap()[0].clone();
    duplicate_same
        .credentials
        .as_mut()
        .unwrap()
        .insert(1, first);
    assert_invalid_request(
        check_context_at(&route, &duplicate_same, ScopeRule::Hierarchy, Some(6)),
        "duplicate same-value credential source",
    );
    let mut duplicate_different = context.clone();
    let mut second = duplicate_different.credentials.as_ref().unwrap()[0].clone();
    second.value = "<different-ticket>".to_string();
    duplicate_different
        .credentials
        .as_mut()
        .unwrap()
        .insert(1, second);
    assert_invalid_request(
        check_context_at(&route, &duplicate_different, ScopeRule::Hierarchy, Some(6)),
        "duplicate different-value credential source",
    );

    // Empty first header decides presence and later duplicates cannot fill it.
    let raw_empty_header = RawHttpRequest::new(
        vec![
            ("X-Emby-Token".to_string(), "".to_string()),
            (
                "X-Emby-Token".to_string(),
                "<media-browser-token>".to_string(),
            ),
            ("Range".to_string(), "bytes=5-15".to_string()),
        ],
        "PlaySessionId=p",
    );
    let (creds, headers, query) =
        edge_credentials(&route, &raw_empty_header.headers, &raw_empty_header.query);
    assert!(creds.is_empty());
    assert_eq!(
        headers,
        vec![("range".to_string(), "bytes=5-15".to_string())]
    );
    assert_eq!(query, "PlaySessionId=p");

    // Empty first query value is skipped in favor of the first non-empty duplicate.
    let raw_empty_query = RawHttpRequest::new(
        vec![("Range".to_string(), "bytes=5-15".to_string())],
        "api_key=&api_key=%3Cticket%3E&api_key=later&PlaySessionId=p",
    );
    let (creds, headers, query) =
        edge_credentials(&route, &raw_empty_query.headers, &raw_empty_query.query);
    assert_eq!(
        serde_json::to_value(&creds).unwrap(),
        json!([{"kind":"jellyfin_stream","in":"query","name":"api_key","value":"<ticket>"}])
    );
    assert_eq!(query, "PlaySessionId=p");
    assert_eq!(
        headers,
        vec![("range".to_string(), "bytes=5-15".to_string())]
    );

    // Production and independent edge agree on malformed bearer handling.
    let mut bearer_decl = declaration.clone();
    bearer_decl.credential = Some(
        serde_json::from_value(json!({
            "kind": "jellyfin_stream",
            "sources": [{"in": "header", "name": "authorization", "scheme": "bearer"}]
        }))
        .unwrap(),
    );
    let bearer_route = production_route(&bearer_decl);
    let malformed = RawHttpRequest::new(
        vec![
            ("Authorization".to_string(), "Basic abc".to_string()),
            ("X-Trace".to_string(), "kept".to_string()),
        ],
        "",
    );
    let (creds, headers, query) =
        edge_credentials(&bearer_route, &malformed.headers, &malformed.query);
    assert!(creds.is_empty());
    assert_eq!(headers, vec![("x-trace".to_string(), "kept".to_string())]);
    assert_eq!(query, "");
    let model = model_edge_credentials(&bearer_decl, &malformed).unwrap();
    assert!(model.credentials.is_empty());
    assert_eq!(model.forwarded_headers, headers);
    assert_eq!(model.forwarded_query, query);
}

#[test]
fn production_redaction_and_abi_gate_match_revision9_log_fixture() {
    let fixture = Revision9Fixture::load().unwrap();
    let context = &fixture.credential_context;
    let frame: Value = serde_json::from_str(&context.log.text).expect("SDK log frame");
    let production_log = log_view(&frame);
    let model_log = log_view_value(&frame);
    assert_eq!(production_log, model_log);
    let text = production_log.to_string();
    for secret in &context.log.secrets {
        assert!(
            !text.contains(secret),
            "production log_view leaked {secret}"
        );
    }
    let declaration = context.route.clone();
    let route = production_route(&declaration);
    let parsed: HttpContext = serde_json::from_value(frame["payload"]["context"].clone()).unwrap();
    check_context_at(&route, &parsed, ScopeRule::Hierarchy, Some(6))
        .expect("SDK valid context accepted at ABI 1.6");
    assert_invalid_request(
        check_context_at(&route, &parsed, ScopeRule::Hierarchy, Some(5)),
        "SDK valid context at ABI 1.5",
    );
    assert!(parsed.clone().for_minor(5).credentials.is_none());
    let _ = declaration;
}
