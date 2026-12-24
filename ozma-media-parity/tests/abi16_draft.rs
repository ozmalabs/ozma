// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use ozma_media_parity::abi::{
    abi16_features, check_abi_features, context_at_minor, supports_ordered_credentials, Abi,
    ABI_1_5, ABI_1_6,
};
use ozma_media_parity::m0::M0WireFixture;
use ozma_media_parity::sdk::{
    load_capability_schema, load_excerpts, load_prose_excerpt, load_wire_schema, Revision9Fixture,
    SDK_CAPABILITY_SCHEMA_SHA256, SDK_EXCERPTS_SCHEMA, SDK_PROSE_SHA256, SDK_REPOSITORY,
    SDK_SOURCE_COMMIT, SDK_VECTOR_SHA256, SDK_WIRE_SCHEMA_SHA256,
};
use ozma_media_parity::wire::{
    edge_credentials, log_view_value, strict_parse, validate_context, validate_request_context,
    CredentialRecord, HttpContextRecord, RawHttpRequest, REDACTED,
};
use serde_json::{json, Value};

fn find_object_with_sources(value: &Value) -> Option<&Value> {
    match value {
        Value::Object(map) => {
            if map
                .get("properties")
                .and_then(Value::as_object)
                .is_some_and(|properties| properties.contains_key("sources"))
            {
                return Some(value);
            }
            map.values().find_map(find_object_with_sources)
        }
        Value::Array(items) => items.iter().find_map(find_object_with_sources),
        _ => None,
    }
}

#[test]
fn revision9_draft_edge_cases_and_abi_gate_match() {
    let fixture = Revision9Fixture::load().expect("vendored revision 9 fixture loads");
    assert_eq!(fixture.attribution.repository, SDK_REPOSITORY);
    assert_eq!(fixture.attribution.source_commit, SDK_SOURCE_COMMIT);
    assert_eq!(fixture.attribution.vector_sha256, SDK_VECTOR_SHA256);
    assert_eq!(fixture.attribution.spec_sha256, SDK_PROSE_SHA256);
    assert!(fixture.comment.contains("revision 9"));
    assert!(fixture.comment.contains("revision_9.credential_context"));
    assert!(fixture.comment.contains("ABI 1.6"));

    let context = &fixture.credential_context;
    assert_eq!(context.abi.with_credentials, 6);
    assert_eq!(context.abi.without_credentials, 5);
    assert_eq!(context.abi.with_credentials, 6);
    assert_eq!(context.abi.without_credentials, 5);
    assert!(supports_ordered_credentials(Abi::new(
        1,
        context.abi.with_credentials
    )));
    assert!(!supports_ordered_credentials(Abi::new(
        1,
        context.abi.without_credentials
    )));
    assert_eq!(
        abi16_features(&context.valid_context),
        vec!["http context credentials"]
    );
    assert!(abi16_features(&HttpContextRecord::default()).is_empty());
    assert!(check_abi_features(ABI_1_5, &context.valid_context).is_err());
    assert!(check_abi_features(ABI_1_6, &context.valid_context).is_ok());

    let route = context.route.clone();
    assert_eq!(route.id, "jellyfin-stream");
    assert_eq!(route.auth.as_deref(), Some("none"));
    let kinds: Vec<&str> = context
        .route
        .credential
        .as_ref()
        .unwrap()
        .sources
        .iter()
        .map(|source| source.name.as_str())
        .collect();
    assert_eq!(kinds, vec!["api_key", "x-emby-token", "authorization"]);

    for case in &context.cases {
        let raw = RawHttpRequest::new(case.headers.clone(), case.query.clone());
        let edge =
            edge_credentials(&route, &raw).unwrap_or_else(|error| panic!("{}: {error}", case.name));
        assert_eq!(edge.credentials, case.expect_credentials, "{}", case.name);
        assert_eq!(
            edge.forwarded_headers, case.expect_headers,
            "{} forwarded headers",
            case.name
        );
        assert_eq!(edge.forwarded_query, case.expect_query, "{}", case.name);
        let expected_context = if case.expect_credentials.is_empty() {
            HttpContextRecord::default()
        } else {
            HttpContextRecord {
                credential: case.expect_credentials.first().cloned(),
                credentials: Some(case.expect_credentials.clone()),
            }
        };
        assert_eq!(edge.context, expected_context, "{}", case.name);
        validate_context(&route, &edge.context, Some(6)).unwrap();
    }

    validate_context(&route, &context.valid_context, Some(6)).unwrap();
    let error = validate_context(&route, &context.valid_context, Some(5)).unwrap_err();
    assert_eq!(error.fault.as_str(), "invalid_request");
    assert!(validate_request_context(&route, &context.valid_context, ABI_1_6).is_ok());
    assert!(validate_request_context(&route, &context.valid_context, ABI_1_5).is_err());
}

#[test]
fn revision9_invalid_contexts_reject_before_handler_with_expected_fault() {
    let fixture = Revision9Fixture::load().unwrap();
    let context = &fixture.credential_context;
    let route = context.route.clone();
    assert_eq!(context.invalid_contexts.len(), 6);
    for invalid in &context.invalid_contexts {
        let error = validate_context(&route, &invalid.context, Some(6))
            .expect_err(&format!("{} should be rejected", invalid.name));
        assert_eq!(error.fault.as_str(), invalid.expect, "{}", invalid.name);
        assert_eq!(invalid.expect, "invalid_request");
    }
    let messages: Vec<String> = context
        .invalid_contexts
        .iter()
        .map(|invalid| {
            validate_context(&route, &invalid.context, Some(6))
                .unwrap_err()
                .message
        })
        .collect();
    let duplicate = context
        .invalid_contexts
        .iter()
        .find(|case| case.name.contains("no source occurs twice"))
        .expect("duplicate-source negative vector is present");
    assert!(duplicate
        .context
        .credentials
        .as_ref()
        .unwrap()
        .iter()
        .map(|item| (item.location, item.name.as_str()))
        .collect::<Vec<_>>()
        .windows(2)
        .any(|pair| pair[0] == pair[1]));
    assert!(messages
        .iter()
        .any(|message| message.contains("not uniquely ordered")));
}

#[test]
fn revision9_log_redaction_omits_every_singular_and_plural_secret() {
    let fixture = Revision9Fixture::load().unwrap();
    let context = &fixture.credential_context;
    let log = &context.log;
    assert_eq!(log.secrets.len(), 3);
    let frame = strict_parse(&log.text).expect("log fixture is strict JSON");
    for secret in &log.secrets {
        assert!(
            log.text.contains(secret),
            "fixture sanity: secret present before redaction"
        );
    }
    let logged = log_view_value(&frame);
    let logged_text = serde_json::to_string(&logged).unwrap();
    for secret in &log.secrets {
        assert!(!logged_text.contains(secret));
    }
    assert_eq!(
        logged["payload"]["context"]["credential"]["value"],
        REDACTED
    );
    let credentials = logged["payload"]["context"]["credentials"]
        .as_array()
        .unwrap();
    assert_eq!(credentials.len(), 3);
    for item in credentials {
        assert_eq!(item["value"], REDACTED);
        assert!(item.get("kind").is_some());
        assert!(item.get("in").is_some());
        assert!(item.get("name").is_some());
    }
    let original_context: HttpContextRecord =
        serde_json::from_value(frame["payload"]["context"].clone()).unwrap();
    let redacted_context = original_context.redacted();
    assert_eq!(
        serde_json::to_value(&redacted_context).unwrap(),
        logged["payload"]["context"]
    );
    let debug = format!("{original_context:?}");
    for secret in &log.secrets {
        assert!(!debug.contains(secret));
    }
    // Normalize order preservation: the redacted entries keep the original order.
    let original_items = original_context.credentials.as_ref().unwrap();
    let redacted_items = redacted_context.credentials.as_ref().unwrap();
    for (original, redacted) in original_items.iter().zip(redacted_items.iter()) {
        assert_eq!(original.kind, redacted.kind);
        assert_eq!(original.location, redacted.location);
        assert_eq!(original.name, redacted.name);
        assert_eq!(redacted.value, REDACTED);
    }
    // Context at ABI 1.5 strips the additive list and keeps only the first entry.
    let at_15 = context_at_minor(&original_context, ABI_1_5);
    assert_eq!(at_15.credentials, None);
    assert_eq!(at_15.credential, original_context.credential.clone());
    let at_15_json = serde_json::to_value(&at_15).unwrap();
    assert!(at_15_json.get("credentials").is_none());
    let at_16 = context_at_minor(&original_context, ABI_1_6);
    assert_eq!(at_16, original_context);
}

#[test]
fn required_abi16_draft_excerpts_and_prose_match_checked_contract() {
    let excerpts = load_excerpts().unwrap();
    assert_eq!(excerpts.schema, SDK_EXCERPTS_SCHEMA);
    assert_eq!(excerpts.provenance.repository, SDK_REPOSITORY);
    assert_eq!(excerpts.provenance.source_commit, SDK_SOURCE_COMMIT);
    assert_eq!(excerpts.provenance.vector_sha256, SDK_VECTOR_SHA256);
    assert_eq!(
        excerpts.provenance.wire_schema_sha256,
        SDK_WIRE_SCHEMA_SHA256
    );
    assert_eq!(
        excerpts.provenance.capability_schema_sha256,
        SDK_CAPABILITY_SCHEMA_SHA256
    );
    assert_eq!(excerpts.provenance.prose_sha256, SDK_PROSE_SHA256);
    let wire_schema = load_wire_schema().unwrap();
    let credential = &wire_schema["$defs"]["credential"];
    assert_eq!(credential["additionalProperties"], false);
    let required: Vec<&str> = credential["required"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(required, vec!["kind", "in", "name", "value"]);
    assert_eq!(
        credential["properties"]["in"]["enum"],
        json!(["header", "query"])
    );
    assert_eq!(credential["properties"]["value"]["minLength"], json!(1));
    assert_eq!(credential["properties"]["value"]["maxLength"], json!(4096));
    let credentials = &wire_schema["$defs"]["httpContext"]["properties"]["credentials"];
    assert_eq!(credentials["type"], "array");
    assert_eq!(credentials["minItems"], 1);
    assert_eq!(credentials["maxItems"], 4);
    assert_eq!(credentials["items"]["$ref"], "#/$defs/credential");
    assert!(credentials["description"]
        .as_str()
        .unwrap()
        .contains("ABI 1.6"));
    let http_description = wire_schema["$defs"]["httpContext"]["description"]
        .as_str()
        .unwrap();
    assert!(http_description.contains("On ABI 1.6, credentials also contains"));

    let capability_schema = load_capability_schema().unwrap();
    let declaration = find_object_with_sources(&capability_schema)
        .expect("credential declaration exists in capability schema");
    let required: Vec<&str> = declaration["required"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(required, vec!["kind", "sources"]);
    let sources = &declaration["properties"]["sources"];
    assert_eq!(sources["minItems"], 1);
    assert_eq!(sources["maxItems"], 4);
    assert_eq!(sources["items"]["properties"]["scheme"]["const"], "bearer");

    let prose = load_prose_excerpt().unwrap();
    assert!(prose.contains("Revision 9"));
    assert!(prose.contains("`http.context.credentials`"));
    assert!(prose.contains("ABI 1.0–1.5 connections never carry the"));
    assert!(prose.contains("contains no duplicate source"));
    assert!(prose.contains("The array has one to four entries"));
    assert!(prose.contains("remains equal to the first array entry"));
    assert!(prose.contains("redact every value"));
}

#[test]
fn m0_ordered_vectors_are_compatible_with_revision9_draft_route() {
    let m0 = M0WireFixture::load_authoritative().unwrap();
    let sdk = Revision9Fixture::load().unwrap();
    let m0_sources = &m0.credential_context.source_order;
    let sdk_sources = &sdk
        .credential_context
        .route
        .credential
        .as_ref()
        .unwrap()
        .sources;
    assert_eq!(
        m0_sources.len(),
        sdk_sources.len(),
        "same declared source count"
    );
    for (left, right) in m0_sources.iter().zip(sdk_sources.iter()) {
        assert_eq!(left.location, right.location);
        assert_eq!(left.name, right.name);
        assert!(right.scheme.is_none());
    }
    let sdk_route = sdk.credential_context.route.clone();
    for vector in &m0.credential_context.vectors {
        let context: HttpContextRecord = vector.expected_context();
        validate_request_context(&sdk_route, &context, ABI_1_6).unwrap_or_else(|error| {
            panic!("{} should fit ABI 1.6 draft route: {error}", vector.id)
        });
        assert!(validate_request_context(&sdk_route, &context, ABI_1_5).is_err());
        assert_eq!(
            context.credentials.as_ref().unwrap()[0].kind,
            sdk_route.credential.as_ref().unwrap().kind
        );
    }
    // Explicitly check that every M0 credential record is well formed under
    // the wire schema's constraints (no duplicate source entries).
    for vector in &m0.credential_context.vectors {
        for record in &vector.ordered_context_credentials {
            assert!(record.well_formed(), "{} malformed record", vector.id);
        }
        let mut seen = std::collections::HashSet::new();
        for record in &vector.ordered_context_credentials {
            assert!(seen.insert((record.location, record.name.clone())));
        }
    }
    let _ = CredentialRecord::new(
        "jellyfin_stream",
        ozma_media_parity::wire::CredentialLocation::Query,
        "api_key",
        "<ticket>",
    );
}
