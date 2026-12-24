// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use ozma_media_parity::abi::{check_abi_features, context_at_minor, ABI_1_5, ABI_1_6};
use ozma_media_parity::m0::{expected_stream_source_order, M0CredentialVector, M0WireFixture};
use ozma_media_parity::wire::{
    assert_no_credential_leak, encode_wire, legacy_direct_stream_status, log_view_value,
    strict_parse, validate_context, validate_request_context, CredentialLocation, CredentialRecord,
    DeclaredSource, HttpContextRecord, RouteCredentialDeclaration, RouteDeclaration, REDACTED,
};
use serde_json::{json, Value};

fn fixture_and_vector() -> (M0WireFixture, M0CredentialVector) {
    let fixture = M0WireFixture::load_authoritative().unwrap();
    let vector = fixture.credential_context.vectors[0].clone();
    (fixture, vector)
}

#[test]
fn mutated_context_order_duplicates_sources_kind_and_first_entry_are_rejected() {
    let (fixture, vector) = fixture_and_vector();
    let source_order = fixture.credential_context.source_order.clone();
    let route = vector.route(&source_order);
    let valid = vector.expected_context();
    assert_eq!(validate_context(&route, &valid, Some(6)).unwrap(), ());

    // Swap the first two entries: declaration order violated.
    let mut reordered = valid.clone();
    reordered.credentials.as_mut().unwrap().swap(0, 1);
    reordered.credential = reordered.credentials.as_ref().unwrap().first().cloned();
    let error = validate_context(&route, &reordered, Some(6)).unwrap_err();
    assert!(error.message.contains("not uniquely ordered"));

    // Duplicate credential source, same value: still invalid (SDK draft r9).
    let mut duplicate_same = valid.clone();
    let first = duplicate_same.credentials.as_ref().unwrap()[0].clone();
    duplicate_same
        .credentials
        .as_mut()
        .unwrap()
        .insert(1, first.clone());
    let error = validate_context(&route, &duplicate_same, Some(6)).unwrap_err();
    assert!(error.message.contains("not uniquely ordered"));

    // Duplicate credential source, different value: still invalid.
    let mut duplicate_diff = valid.clone();
    let mut second_value = first.clone();
    second_value.value = "<media-browser-token>".to_string();
    duplicate_diff
        .credentials
        .as_mut()
        .unwrap()
        .insert(1, second_value);
    assert!(validate_context(&route, &duplicate_diff, Some(6)).is_err());

    // Duplicate raw transport input is handled at the edge, not by accepting
    // a duplicate context source; ensure the context duplicate remains rejected.
    assert!(validate_context(&route, &duplicate_same, Some(6)).is_err());

    // Undeclared source.
    let mut undeclared = valid.clone();
    undeclared
        .credentials
        .as_mut()
        .unwrap()
        .push(CredentialRecord::new(
            "jellyfin_stream",
            CredentialLocation::Header,
            "x-unknown",
            "other",
        ));
    let error = validate_context(&route, &undeclared, Some(6)).unwrap_err();
    assert!(error.message.contains("undeclared source"));

    // Wrong declared kind.
    let mut wrong_kind = valid.clone();
    wrong_kind.credentials.as_mut().unwrap()[1].kind = "other".to_string();
    let error = validate_context(&route, &wrong_kind, Some(6)).unwrap_err();
    assert!(error.message.contains("undeclared source"));

    // Compatibility singular entry no longer equals the first list entry.
    let mut wrong_first = valid.clone();
    wrong_first.credential = wrong_first.credentials.as_ref().unwrap().get(1).cloned();
    let error = validate_context(&route, &wrong_first, Some(6)).unwrap_err();
    assert!(error.message.contains("not the first list entry"));

    let mut missing_first = valid.clone();
    missing_first.credential = None;
    let error = validate_context(&route, &missing_first, Some(6)).unwrap_err();
    assert!(error.message.contains("not the first list entry"));

    // Empty list and over-limit list.
    let mut empty_list = valid.clone();
    empty_list.credentials = Some(Vec::new());
    assert!(validate_context(&route, &empty_list, Some(6)).is_err());
    let mut over_limit = valid.clone();
    let items = over_limit.credentials.as_mut().unwrap();
    items.push(CredentialRecord::new(
        "jellyfin_stream",
        CredentialLocation::Query,
        "api_key",
        "<ticket>",
    ));
    items.push(CredentialRecord::new(
        "jellyfin_stream",
        CredentialLocation::Header,
        "x-emby-token",
        "<media-browser-token>",
    ));
    items.push(CredentialRecord::new(
        "jellyfin_stream",
        CredentialLocation::Header,
        "authorization",
        "MediaBrowser Token=\"<media-browser-token>\"",
    ));
    assert!(items.len() > 4);
    assert!(validate_context(&route, &over_limit, Some(6)).is_err());

    // Malformed record shape/value.
    let mut malformed = valid.clone();
    malformed.credentials.as_mut().unwrap()[0].value.clear();
    assert!(validate_context(&route, &malformed, Some(6)).is_err());
    let mut malformed_kind = valid.clone();
    malformed_kind.credentials.as_mut().unwrap()[0].kind = "Jellyfin_Stream".to_string();
    assert!(validate_context(&route, &malformed_kind, Some(6)).is_err());
}

#[test]
fn mutated_abi_gate_multi_source_singular_and_old_abi_are_rejected() {
    let (fixture, vector) = fixture_and_vector();
    let route = vector.route(&fixture.credential_context.source_order);
    let valid = vector.expected_context();

    // ABI 1.5 cannot carry the additive credentials list.
    let error = validate_context(&route, &valid, Some(5)).unwrap_err();
    assert!(error.message.contains("does not take credential lists"));
    assert!(validate_request_context(&route, &valid, ABI_1_5).is_err());
    assert!(check_abi_features(ABI_1_5, &valid).is_err());

    // ABI 1.5 context stripping removes the field entirely.
    let stripped = context_at_minor(&valid, ABI_1_5);
    assert!(stripped.credentials.is_none());
    assert_eq!(
        stripped.credential,
        valid.credentials.as_ref().unwrap().first().cloned()
    );
    let stripped_value = serde_json::to_value(&stripped).unwrap();
    assert!(stripped_value.get("credentials").is_none());
    assert!(validate_context(&route, &stripped, Some(5)).is_ok());

    // Multi-source route at ABI 1.6 with only singular credential is invalid.
    let singular_only = stripped.clone();
    let error = validate_context(&route, &singular_only, Some(6)).unwrap_err();
    assert!(error.message.contains("needs a credentials list"));

    // No credential at all remains valid on an auth:none credential route.
    let empty = HttpContextRecord::default();
    validate_context(&route, &empty, Some(6)).unwrap();
    validate_request_context(&route, &empty, ABI_1_6).unwrap();
}

#[test]
fn mutated_m0_vector_shape_status_and_forwarding_leak_are_rejected() {
    let (fixture, vector) = fixture_and_vector();
    let source_order = &fixture.credential_context.source_order;

    let mut reordered = vector.clone();
    reordered.ordered_context_credentials.swap(0, 1);
    let error = reordered.validate_shape(source_order).unwrap_err();
    assert!(error.contains("not uniquely in declared source order"));

    let mut duplicate = vector.clone();
    let first = duplicate.ordered_context_credentials[0].clone();
    duplicate.ordered_context_credentials.insert(1, first);
    let error = duplicate.validate_shape(source_order).unwrap_err();
    assert!(error.contains("not uniquely in declared source order"));

    let mut wrong_kind = vector.clone();
    wrong_kind.ordered_context_credentials[0].kind = "other".to_string();
    assert!(wrong_kind.validate_shape(source_order).is_err());

    let mut undeclared = vector.clone();
    undeclared
        .ordered_context_credentials
        .push(CredentialRecord::new(
            "jellyfin_stream",
            CredentialLocation::Header,
            "x-other",
            "value",
        ));
    assert!(undeclared.validate_shape(source_order).is_err());

    let mut wrong_log = vector.clone();
    wrong_log.expected_log_behavior = "credential-values-logged".to_string();
    assert!(wrong_log.validate_shape(source_order).is_err());

    let mut leaked_header = vector.clone();
    leaked_header.expected_forwarded_request.headers.insert(
        "Authorization".to_string(),
        Value::String("MediaBrowser Token=\"<media-browser-token>\"".to_string()),
    );
    assert!(leaked_header.validate_shape(source_order).is_err());

    let mut leaked_query = vector.clone();
    leaked_query.expected_forwarded_request.query.insert(
        "api_key".to_string(),
        Value::String("<invalid-ticket>".to_string()),
    );
    assert!(leaked_query.validate_shape(source_order).is_err());

    // The route-level leak checker catches every declared source regardless of case.
    let route = vector.route(source_order);
    assert!(assert_no_credential_leak(
        &route,
        &[("AUTHORIZATION".to_string(), "x".to_string())],
        "PlaySessionId=p"
    )
    .is_err());
    assert!(assert_no_credential_leak(
        &route,
        &[("range".to_string(), "bytes=0-1".to_string())],
        "PlaySessionId=p&api_key=x"
    )
    .is_err());

    // Changing the expected status does not weaken the modeled handler outcome.
    let expected = legacy_direct_stream_status(&vector.ordered_context_credentials);
    assert_eq!(expected, 206);
    assert_ne!(expected, 401);
    let mut wrong_status = vector.clone();
    wrong_status.expected_status = 401;
    assert_ne!(
        legacy_direct_stream_status(&wrong_status.ordered_context_credentials),
        wrong_status.expected_status
    );
}

#[test]
fn mutated_route_declarations_are_rejected_before_extraction() {
    let kinds = [
        RouteCredentialDeclaration {
            kind: "Jellyfin".to_string(),
            sources: vec![DeclaredSource::new(CredentialLocation::Query, "api_key")],
        },
        RouteCredentialDeclaration {
            kind: "jellyfin_stream".to_string(),
            sources: Vec::new(),
        },
        RouteCredentialDeclaration {
            kind: "jellyfin_stream".to_string(),
            sources: vec![
                DeclaredSource::new(CredentialLocation::Query, "api_key"),
                DeclaredSource::new(CredentialLocation::Query, "api_key"),
            ],
        },
        RouteCredentialDeclaration {
            kind: "jellyfin_stream".to_string(),
            sources: (0..5)
                .map(|index| DeclaredSource::new(CredentialLocation::Query, format!("q{index}")))
                .collect(),
        },
        RouteCredentialDeclaration {
            kind: "jellyfin_stream".to_string(),
            sources: vec![DeclaredSource {
                location: CredentialLocation::Query,
                name: "api_key".to_string(),
                scheme: Some(ozma_media_parity::wire::CredentialScheme::Bearer),
            }],
        },
    ];
    for declaration in kinds {
        let route = RouteDeclaration::new("bad-route", declaration);
        assert!(validate_context(&route, &HttpContextRecord::default(), Some(6)).is_err());
        assert!(ozma_media_parity::wire::edge_credentials(
            &route,
            &ozma_media_parity::wire::RawHttpRequest::new(vec![], "api_key=x")
        )
        .is_err());
    }
    // Source order from the real M0 fixture remains valid.
    let sources = expected_stream_source_order();
    assert_eq!(sources.len(), 3);
    assert!(RouteCredentialDeclaration {
        kind: "jellyfin_stream".to_string(),
        sources
    }
    .validate()
    .is_ok());
}

#[test]
fn mutated_p1_wire_expectations_and_redaction_are_observable() {
    let fixture = M0WireFixture::load_authoritative().unwrap();
    let key_order = fixture
        .vectors
        .iter()
        .find(|v| v.id == "json-object-key-order")
        .unwrap();
    let parsed = strict_parse(&key_order.wire_json).unwrap();
    let encoded = encode_wire(&parsed).unwrap();
    assert_eq!(encoded, key_order.expected_wire_json.clone().unwrap());
    // A canonicalized/sorted expectation must not match.
    assert_ne!(encoded, r#"{"marks":{"a":2,"z":1}}"#);

    let big_int = fixture
        .vectors
        .iter()
        .find(|v| v.id == "integer-beyond-u64")
        .unwrap();
    let parsed = strict_parse(&big_int.wire_json).unwrap();
    let encoded = encode_wire(&parsed).unwrap();
    assert_eq!(encoded, big_int.expected_wire_json.clone().unwrap());
    assert_ne!(encoded, r#"{"priority":1.1805916207174113e21}"#);
    assert_ne!(encoded, r#"{"priority":1180591620717411303424.0}"#);

    let nan = fixture
        .vectors
        .iter()
        .find(|v| v.id == "nan-rejected-on-wire")
        .unwrap();
    assert!(strict_parse(&nan.wire_json).is_err());
    // Mutating NaN to a valid number parses; the rejection is wire-specific.
    assert!(strict_parse(r#"{"priority":1}"#).is_ok());

    // Redaction mutation: a secret placed in the credential records is removed,
    // while non-credential fields stay intact and ordered.
    let frame = json!({
        "protocol_version": 1,
        "request_id": "r",
        "operation": "http",
        "payload": {
            "headers": [["range", "bytes=0-1"]],
            "context": {
                "credential": {"kind":"jellyfin_stream","in":"query","name":"api_key","value":"<secret-a>"},
                "credentials": [
                    {"kind":"jellyfin_stream","in":"query","name":"api_key","value":"<secret-a>"},
                    {"kind":"jellyfin_stream","in":"header","name":"authorization","value":"<secret-b>"}
                ]
            }
        }
    });
    let logged = log_view_value(&frame);
    let text = serde_json::to_string(&logged).unwrap();
    assert!(!text.contains("<secret-a>"));
    assert!(!text.contains("<secret-b>"));
    assert!(text.contains("bytes=0-1"));
    let items = logged["payload"]["context"]["credentials"]
        .as_array()
        .unwrap();
    assert_eq!(items[0]["name"], "api_key");
    assert_eq!(items[1]["name"], "authorization");
    assert!(items.iter().all(|item| item["value"] == REDACTED));
    // The unredacted frame still carries the sanitized test value for wire evidence.
    assert!(serde_json::to_string(&frame)
        .unwrap()
        .contains("<secret-a>"));
}
