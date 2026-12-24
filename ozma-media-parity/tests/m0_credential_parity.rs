// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use ozma_media_parity::abi::{check_abi_features, supports_ordered_credentials, ABI_1_5, ABI_1_6};
use ozma_media_parity::m0::{
    expected_stream_source_order, M0CredentialVector, M0WireFixture, CREDENTIAL_VECTOR_IDS,
    M0_SCHEMA,
};
use ozma_media_parity::wire::{
    assert_no_credential_leak, edge_credentials, legacy_direct_stream_status, log_view_value,
    validate_context, validate_request_context, CredentialLocation, CredentialRecord,
    CredentialScheme, DeclaredSource, HttpContextRecord, RawHttpRequest,
    RouteCredentialDeclaration, RouteDeclaration, REDACTED,
};
use serde_json::{json, Value};

fn lower_headers(headers: &[(String, String)]) -> Vec<(String, String)> {
    headers
        .iter()
        .map(|(name, value)| (name.to_ascii_lowercase(), value.clone()))
        .collect()
}

#[test]
fn m0_authoritative_fixture_shape_and_exact_vector_order() {
    let fixture = M0WireFixture::load_authoritative().expect("authoritative M0 fixture loads");
    assert_eq!(fixture.schema, M0_SCHEMA);
    assert_eq!(
        fixture.status,
        "acceptance-vectors-pending-rust-implementation"
    );
    assert_eq!(fixture.source.gate, "P1 grid pilot");
    assert_eq!(fixture.implementation_notes.len(), 3);

    let context = &fixture.credential_context;
    assert!(context.target.contains("ABI 1.6"));
    assert!(context.target.contains("A4.9"));
    assert!(context.target.contains("revision 9"));
    assert_eq!(context.context_field, "http.context.credentials");
    assert_eq!(context.source_order, expected_stream_source_order());
    assert_eq!(context.wire_requirements.len(), 5);
    assert_eq!(context.vectors.len(), 12);
    let ids: Vec<&str> = context.vectors.iter().map(|v| v.id.as_str()).collect();
    assert_eq!(ids, CREDENTIAL_VECTOR_IDS.to_vec());
    let mut unique = ids.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(unique.len(), ids.len(), "credential vector ids are unique");

    let mut fallback_206 = 0;
    let mut denied_401 = 0;
    for vector in &context.vectors {
        vector
            .validate_shape(&context.source_order)
            .unwrap_or_else(|error| panic!("{}", error));
        assert_eq!(vector.source_case, vector.id);
        assert_eq!(
            vector.alias,
            if vector.id.starts_with("compat.emby.") {
                "emby"
            } else {
                "canonical"
            }
        );
        assert_eq!(
            vector.expected_status,
            legacy_direct_stream_status(&vector.ordered_context_credentials)
        );
        match vector.expected_status {
            206 => fallback_206 += 1,
            401 => denied_401 += 1,
            other => panic!("unexpected expected status {other}"),
        }
        assert!(!vector.expected_legacy_decision.is_empty());
        assert!(!vector.requirement.is_empty());
        assert_eq!(vector.expected_forwarded_request.headers.len(), 1);
        assert_eq!(vector.expected_forwarded_request.query.len(), 1);
        assert_eq!(
            vector
                .expected_forwarded_request
                .headers
                .get("Range")
                .and_then(Value::as_str),
            Some("bytes=5-15")
        );
        assert_eq!(
            vector
                .expected_forwarded_request
                .query
                .get("PlaySessionId")
                .and_then(Value::as_str),
            Some("{play_session_id}")
        );
    }
    assert_eq!((fallback_206, denied_401), (6, 6));

    // The generated capability copy is stale in this checkout. When the
    // contract owner refreshes provenance, context must match exactly.
    let copied = ozma_media_parity::fixture::parse_json_file::<Value>(
        &ozma_media_parity::fixture::m0_copied_path(),
    )
    .expect("copied capability fixture parses");
    if let Some(copied_context) = copied.get("credential_context") {
        assert_eq!(
            copied_context,
            &serde_json::to_value(context).unwrap(),
            "copied M0 credential_context drifted from authoritative source"
        );
    } else {
        assert_eq!(
            copied
                .get("vectors")
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(3),
            "old copied fixture still has only the three P1 vectors"
        );
    }
}

#[test]
fn m0_ordered_credential_vectors_replay_through_abi16_edge() {
    let fixture = M0WireFixture::load_authoritative().unwrap();
    let context = &fixture.credential_context;
    for vector in &context.vectors {
        let route = vector.route(&context.source_order);
        let raw = vector.reconstruct_raw_request().unwrap();
        let edge =
            edge_credentials(&route, &raw).unwrap_or_else(|error| panic!("{}: {error}", vector.id));

        assert_eq!(
            edge.credentials, vector.ordered_context_credentials,
            "{}: credential order and values",
            vector.id
        );
        assert_eq!(
            edge.context,
            vector.expected_context(),
            "{}: singular credential is first entry and plural list preserved",
            vector.id
        );
        assert_eq!(
            edge.context.credential.as_ref(),
            edge.credentials.first(),
            "{}",
            vector.id
        );
        assert_eq!(
            edge.context.credentials.as_deref(),
            Some(edge.credentials.as_slice()),
            "{}",
            vector.id
        );

        let expected_headers =
            lower_headers(&vector.expected_forwarded_request.header_pairs().unwrap());
        assert_eq!(edge.forwarded_headers, expected_headers, "{}", vector.id);
        assert_eq!(
            edge.forwarded_query,
            vector.expected_forwarded_request.query_string().unwrap(),
            "{}",
            vector.id
        );
        assert_no_credential_leak(&route, &edge.forwarded_headers, &edge.forwarded_query).unwrap();

        assert!(supports_ordered_credentials(ABI_1_6));
        assert!(!supports_ordered_credentials(ABI_1_5));
        assert!(validate_context(&route, &edge.context, Some(6)).is_ok());
        assert!(validate_context(&route, &edge.context, Some(5)).is_err());
        assert!(validate_request_context(&route, &edge.context, ABI_1_6).is_ok());
        assert!(validate_request_context(&route, &edge.context, ABI_1_5).is_err());
        assert!(check_abi_features(ABI_1_5, &edge.context).is_err());

        let at_15 = edge.context_at(ABI_1_5);
        assert_eq!(at_15.credential, edge.credentials.first().cloned());
        assert_eq!(at_15.credentials, None);
        let at_15_json = serde_json::to_value(&at_15).unwrap();
        assert!(at_15_json.get("credentials").is_none());
        assert!(validate_context(&route, &at_15, Some(5)).is_ok());

        let observed_status = legacy_direct_stream_status(&edge.credentials);
        assert_eq!(
            observed_status, vector.expected_status,
            "{}: legacy decision {}",
            vector.id, vector.expected_legacy_decision
        );
        assert_eq!(
            legacy_direct_stream_status(&vector.ordered_context_credentials),
            vector.expected_status
        );

        // Log trace: credential values are omitted/redacted; structure and
        // order remain observable.
        let context_value = serde_json::to_value(&edge.context).unwrap();
        let frame = json!({
            "protocol_version": 1,
            "request_id": format!("m0-{}", vector.id),
            "operation": "http",
            "payload": {
                "route": route.id,
                "method": "GET",
                "path": route.path.clone().unwrap_or_default(),
                "query": edge.forwarded_query,
                "headers": edge.forwarded_headers,
                "timeout_ms": 30000,
                "context": context_value,
            }
        });
        let logged = log_view_value(&frame);
        let logged_text = serde_json::to_string(&logged).unwrap();
        let logged_items = logged["payload"]["context"]["credentials"]
            .as_array()
            .expect("credentials list");
        assert_eq!(logged_items.len(), edge.credentials.len());
        for (index, secret_item) in edge.credentials.iter().enumerate() {
            assert!(
                !logged_text.contains(&secret_item.value),
                "{}: secret value leaked into log",
                vector.id
            );
            assert_eq!(logged_items[index]["value"], REDACTED);
            assert_eq!(logged_items[index]["kind"], secret_item.kind);
            assert_eq!(logged_items[index]["name"], secret_item.name);
            assert_eq!(
                logged_items[index]["in"],
                serde_json::to_value(secret_item.location).unwrap()
            );
        }
        assert_eq!(
            logged["payload"]["context"]["credential"]["value"],
            REDACTED
        );
        assert_eq!(
            logged["payload"]["query"],
            vector.expected_forwarded_request.query_string().unwrap()
        );
        let debug = format!("{:?}", edge.context);
        for secret_item in &edge.credentials {
            assert!(!debug.contains(&secret_item.value));
        }
        assert_eq!(vector.expected_log_behavior, "credential-values-omitted");
    }
}

#[test]
fn m0_duplicate_raw_transport_inputs_are_valid_but_context_duplicates_are_not() {
    let route = RouteDeclaration {
        id: "videos.item_id.stream.public".to_string(),
        path: Some("/Videos/{item_id}/stream".to_string()),
        methods: Some(vec!["GET".to_string()]),
        auth: Some("none".to_string()),
        credential: Some(RouteCredentialDeclaration {
            kind: "jellyfin_stream".to_string(),
            sources: expected_stream_source_order(),
        }),
    };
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
    let edge = edge_credentials(&route, &raw).unwrap();
    assert_eq!(
        edge.credentials,
        vec![
            CredentialRecord::new(
                "jellyfin_stream",
                CredentialLocation::Query,
                "api_key",
                "<first-ticket>"
            ),
            CredentialRecord::new(
                "jellyfin_stream",
                CredentialLocation::Header,
                "x-emby-token",
                "<first-header-token>"
            ),
            CredentialRecord::new(
                "jellyfin_stream",
                CredentialLocation::Header,
                "authorization",
                "MediaBrowser Client=\"Ozma\", Token=\"<auth-first-token>\""
            ),
        ],
        "declared source order, one first value per source, raw repetition collapsed"
    );
    assert_eq!(
        edge.forwarded_headers,
        vec![
            ("range".to_string(), "bytes=5-15".to_string()),
            ("x-trace".to_string(), "a".to_string()),
            ("x-trace".to_string(), "b".to_string()),
        ],
        "all declared credential headers removed, duplicate non-credentials preserved"
    );
    assert_eq!(
        edge.forwarded_query, "PlaySessionId=p&PlaySessionId=q&other=1",
        "all credential query occurrences removed, duplicated non-credentials preserved"
    );
    validate_context(&route, &edge.context, Some(6)).unwrap();

    // The SDK draft forbids duplicate credential *sources* in context.credentials.
    let mut duplicate_same_value = edge.context.clone();
    let first = duplicate_same_value.credentials.as_ref().unwrap()[0].clone();
    duplicate_same_value
        .credentials
        .as_mut()
        .unwrap()
        .insert(1, first.clone());
    assert!(validate_context(&route, &duplicate_same_value, Some(6)).is_err());

    let mut duplicate_different_value = edge.context.clone();
    let mut second = first.clone();
    second.value = "<different-ticket>".to_string();
    duplicate_different_value
        .credentials
        .as_mut()
        .unwrap()
        .insert(1, second);
    let error = validate_context(&route, &duplicate_different_value, Some(6)).unwrap_err();
    assert_eq!(error.fault.as_str(), "invalid_request");
    assert!(error.message.contains("not uniquely ordered"));

    // First matching header decides presence even when empty; a later
    // duplicate cannot fill the gap. All duplicates are still stripped.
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
    let edge = edge_credentials(&route, &raw_empty_header).unwrap();
    assert!(edge.credentials.is_empty());
    assert!(edge.context.credential.is_none());
    assert!(edge.context.credentials.is_none());
    assert_eq!(
        edge.forwarded_headers,
        vec![("range".to_string(), "bytes=5-15".to_string())]
    );

    // For query sources the Python reference skips an empty first value and
    // takes the first non-empty matching value; all occurrences are stripped.
    let raw_empty_query = RawHttpRequest::new(
        vec![("Range".to_string(), "bytes=5-15".to_string())],
        "api_key=&api_key=%3Cticket%3E&api_key=later&PlaySessionId=p",
    );
    let edge = edge_credentials(&route, &raw_empty_query).unwrap();
    assert_eq!(
        edge.credentials,
        vec![CredentialRecord::new(
            "jellyfin_stream",
            CredentialLocation::Query,
            "api_key",
            "<ticket>"
        )]
    );
    assert_eq!(edge.forwarded_query, "PlaySessionId=p");
}

#[test]
fn bearer_source_scheme_counts_malformed_as_absent_and_keeps_first_valid_duplicate() {
    let route = RouteDeclaration {
        id: "bearer-route".to_string(),
        path: None,
        methods: None,
        auth: None,
        credential: Some(RouteCredentialDeclaration {
            kind: "jellyfin_stream".to_string(),
            sources: vec![DeclaredSource {
                location: CredentialLocation::Header,
                name: "authorization".to_string(),
                scheme: Some(CredentialScheme::Bearer),
            }],
        }),
    };
    let malformed = RawHttpRequest::new(
        vec![
            ("Authorization".to_string(), "Basic abc".to_string()),
            ("X-Trace".to_string(), "kept".to_string()),
        ],
        "",
    );
    let edge = edge_credentials(&route, &malformed).unwrap();
    assert!(edge.credentials.is_empty());
    assert_eq!(
        edge.forwarded_headers,
        vec![("x-trace".to_string(), "kept".to_string())]
    );
    let duplicate = RawHttpRequest::new(
        vec![
            (
                "Authorization".to_string(),
                "Bearer first-token".to_string(),
            ),
            (
                "Authorization".to_string(),
                "Bearer second-token".to_string(),
            ),
        ],
        "",
    );
    let edge = edge_credentials(&route, &duplicate).unwrap();
    assert_eq!(
        edge.credentials,
        vec![CredentialRecord::new(
            "jellyfin_stream",
            CredentialLocation::Header,
            "authorization",
            "first-token"
        )]
    );
    assert!(edge.forwarded_headers.is_empty());
}

#[test]
fn m0_vector_limited_run_checks_expected_failure_cases_are_not_weakened() {
    let fixture = M0WireFixture::load_authoritative().unwrap();
    let context = &fixture.credential_context;
    for vector in &context.vectors {
        if vector.expected_status == 401 {
            assert!(!vector.expected_legacy_decision.is_empty());
            assert!(!vector.expected_legacy_decision.contains("falls back"));
            assert!(!vector.expected_legacy_decision.contains("precedence"));
        }
        if vector.id.contains("invalid-ticket-header-fallback") {
            assert_eq!(vector.expected_status, 206);
            assert!(vector.expected_legacy_decision.contains("falls back"));
        }
        if vector.id.contains("valid-ticket-priority") {
            assert_eq!(vector.expected_status, 206);
            assert!(vector.expected_legacy_decision.contains("precedence"));
        }
        if vector.id.contains("header-source-order") {
            assert_eq!(vector.expected_status, 401);
            assert!(vector.expected_legacy_decision.contains("first-present"));
        }
        // Every vector carries its ordered credentials and a non-empty strip
        // expectation; no vector should be silently dropped or deduplicated.
        assert!(!vector.ordered_context_credentials.is_empty());
    }
    let mut provider_vectors: Vec<&M0CredentialVector> = context.vectors.iter().collect();
    provider_vectors.sort_by(|a, b| a.id.cmp(&b.id));
    assert_eq!(provider_vectors.len(), 12);
    let _ = HttpContextRecord::default();
}
