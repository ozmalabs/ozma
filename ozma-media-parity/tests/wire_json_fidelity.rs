// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use ozma_media_parity::m0::M0WireFixture;
use ozma_media_parity::wire::{
    encode_wire, log_view_value, parse_strict, strict_parse, CredentialLocation, CredentialRecord,
    HttpContextRecord, REDACTED,
};
use serde_json::json;

#[test]
fn m0_p1_wire_vectors_preserve_order_exact_integers_and_reject_nan() {
    let fixture = M0WireFixture::load_authoritative().expect("authoritative M0 fixture loads");
    assert_eq!(fixture.schema, "org.ozma.media.rust-wire-parity/1");
    let ids: Vec<&str> = fixture.vectors.iter().map(|v| v.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "json-object-key-order",
            "integer-beyond-u64",
            "nan-rejected-on-wire"
        ]
    );

    for vector in &fixture.vectors {
        match vector.id.as_str() {
            "json-object-key-order" => {
                assert!(vector
                    .serde_json_features
                    .contains(&"preserve_order".to_string()));
                let value = strict_parse(&vector.wire_json).expect("valid strict JSON");
                let marks = value["marks"].as_object().expect("marks object");
                let keys: Vec<&str> = marks.keys().map(String::as_str).collect();
                assert_eq!(keys, vec!["z", "a"], "nested object order is observable");
                let encoded = encode_wire(&value).unwrap();
                assert_eq!(encoded, vector.expected_wire_json.clone().unwrap());
                assert_eq!(encoded, r#"{"marks":{"z":1,"a":2}}"#);
            }
            "integer-beyond-u64" => {
                assert!(vector
                    .serde_json_features
                    .contains(&"arbitrary_precision".to_string()));
                let value = strict_parse(&vector.wire_json).expect("valid strict JSON");
                let number = value["priority"].to_string();
                assert_eq!(number, "1180591620717411303424");
                assert!(!number.contains('e') && !number.contains('E'));
                assert!(!number.contains('.'));
                let encoded = encode_wire(&value).unwrap();
                assert_eq!(encoded, vector.expected_wire_json.clone().unwrap());
                assert_eq!(encoded, r#"{"priority":1180591620717411303424}"#);
                // A one-off adjacent integer must also stay exact, not rounded.
                let adjacent = strict_parse(r#"{"priority":1180591620717411303425}"#).unwrap();
                assert_eq!(
                    encode_wire(&adjacent).unwrap(),
                    r#"{"priority":1180591620717411303425}"#
                );
            }
            "nan-rejected-on-wire" => {
                assert_eq!(
                    vector.expected.as_deref(),
                    Some("reject-before-handler-with-protocol-error")
                );
                assert_eq!(vector.serde_json_features, Vec::<String>::new());
                assert!(strict_parse(&vector.wire_json).is_err());
                assert!(strict_parse(r#"{"priority":Infinity}"#).is_err());
                assert!(strict_parse(r#"{"priority":-Infinity}"#).is_err());
            }
            other => panic!("unexpected P1 vector id {other}"),
        }
    }
}

#[test]
fn strict_parse_rejects_duplicate_keys_trailing_data_and_oversized_numbers() {
    assert!(strict_parse(r#"{"a":1,"a":2}"#).is_err());
    assert!(strict_parse(r#"{"marks":{"z":1,"z":2}}"#).is_err());
    assert!(strict_parse(r#"{"marks":{"z":1,"a":2}} trailing"#).is_err());
    assert!(strict_parse(r#"{"n":1} {"n":2}"#).is_err());
    assert!(strict_parse("").is_err());
    let huge = format!("{{\"n\":1{}}}", "0".repeat(1100));
    assert!(strict_parse(&huge)
        .unwrap_err()
        .contains("number token exceeds"));
}

#[test]
fn typed_wire_records_keep_shape_and_redact_values_in_debug_and_logs() {
    let record: CredentialRecord = parse_strict(
        r#"{"kind":"jellyfin_stream","in":"header","name":"x-emby-token","value":"<secret-token>"}"#,
    )
    .unwrap();
    assert_eq!(record.location, CredentialLocation::Header);
    assert_eq!(record.kind, "jellyfin_stream");
    assert!(record.well_formed());
    let serialized = serde_json::to_string(&record).unwrap();
    assert!(
        serialized.contains("<secret-token>"),
        "wire evidence keeps the value"
    );
    let debug = format!("{record:?}");
    assert!(!debug.contains("<secret-token>"));
    assert!(debug.contains(REDACTED));
    assert_eq!(record.redacted().value, REDACTED);

    assert!(parse_strict::<CredentialRecord>(
        r#"{"kind":"jellyfin_stream","in":"header","name":"x-emby-token","value":"x","extra":1}"#
    )
    .is_err());
    assert!(parse_strict::<CredentialRecord>(
        r#"{"kind":"jellyfin_stream","in":"cookie","name":"x-emby-token","value":"x"}"#
    )
    .is_err());
    assert!(parse_strict::<CredentialRecord>(
        r#"{"kind":"jellyfin_stream","in":"header","name":"x-emby-token"}"#
    )
    .is_err());
    assert!(
        !CredentialRecord::new("jellyfin_stream", CredentialLocation::Header, "x", "")
            .well_formed()
    );

    let context = HttpContextRecord {
        credential: Some(record.clone()),
        credentials: Some(vec![
            record.clone(),
            CredentialRecord::new(
                "jellyfin_stream",
                CredentialLocation::Query,
                "api_key",
                "<other>",
            ),
        ]),
    };
    let frame = json!({
        "protocol_version": 1,
        "request_id": "req-1",
        "operation": "http",
        "payload": {"context": context}
    });
    let logged = log_view_value(&frame);
    let logged_text = serde_json::to_string(&logged).unwrap();
    assert!(!logged_text.contains("<secret-token>"));
    assert!(!logged_text.contains("<other>"));
    assert_eq!(
        logged["payload"]["context"]["credential"]["value"],
        REDACTED
    );
    for item in logged["payload"]["context"]["credentials"]
        .as_array()
        .unwrap()
    {
        assert_eq!(item["value"], REDACTED);
    }
    let context_round: HttpContextRecord =
        serde_json::from_value(frame["payload"]["context"].clone()).unwrap();
    assert_eq!(context_round.redacted(), context.redacted());
}
