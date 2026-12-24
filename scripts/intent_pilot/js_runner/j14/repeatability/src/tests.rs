use super::*;

const ARCHIVE: &str = "../../j13/capture/results";

#[test]
fn archived_runs_and_synthetic_defaults() {
    let runs: Vec<_> = ARMS
        .iter()
        .map(|&arm| {
            let source = match arm {
                "D1" => "A1",
                "D2" => "A2",
                _ => arm,
            };
            let mut c =
                load(Path::new(ARCHIVE), source).unwrap_or_else(|why| panic!("{arm}: {why}"));
            c.arm = arm.to_owned();
            c
        })
        .collect();
    let out = analyze(&runs);
    let pairs = out["default_pairs"].as_array().unwrap();
    assert_eq!(pairs.len(), 6);
    assert_eq!(pairs[0]["differing_turns"], json!([601]));
    assert_eq!(pairs[0]["full_reconvergence"][0]["turn"], 602);
    assert_eq!(pairs[1]["exact_records_equal"], true);
    assert_eq!(out["descriptive_control_pair"]["left"], "B1");
}

#[test]
fn default_identity_flags_and_duplicate_turn() {
    let mut r: Value =
        serde_json::from_slice(&fs::read(Path::new(ARCHIVE).join("A1/report.json")).unwrap())
            .unwrap();
    r["arm"] = json!("D1");
    r["j14_arm"] = json!("D1");
    r["j14_policy"] = json!("default");
    assert!(valid_report("D1", &mut r.clone()));
    for (path, value) in [
        ("/j14_arm", json!("D2")),
        ("/j14_policy", json!("fixed")),
        ("/node_options", json!(["unknown"])),
        ("/observer_checks/all_ok", json!(false)),
        ("/missing_markers", json!(["ENDREPLY0000"])),
        ("/missing_markers_after_compaction", json!(["ENDREPLY0601"])),
        ("/missing_markers", Value::Null),
        ("/missing_markers_after_compaction", json!({})),
        ("/provider_request_timeline/62/timestamp_utc", json!("bad")),
        (
            "/provider_request_timeline/62/response_finished_utc",
            json!("2026-02-29T00:00:00.000Z"),
        ),
        (
            "/provider_request_timeline/62/response_finished_utc",
            r["provider_request_timeline"][61]["timestamp_utc"].clone(),
        ),
        (
            "/provider_request_timeline/62/timestamp_utc",
            r["provider_request_timeline"][60]["timestamp_utc"].clone(),
        ),
        (
            "/rows/62/10",
            r["provider_request_timeline"][62]["timestamp_utc"].clone(),
        ),
        ("/provider_request_timeline/62/response_bytes", json!(1)),
        ("/rows/2/14", json!(2)),
    ] {
        let mut broken = r.clone();
        *broken.pointer_mut(path).unwrap() = value;
        assert!(!valid_report("D1", &mut broken), "{path}");
    }
}

#[test]
fn context_objects_and_canonical_digest() {
    let mut c = load(Path::new(ARCHIVE), "A2").unwrap();
    c.arm = "D2".into();
    c.requests.truncate(1);
    let original = serde_json::to_value(c).unwrap();
    let hash = digest(&original);
    let (_, parsed) = parse_context(&serde_json::to_vec_pretty(&original).unwrap()).unwrap();
    assert_eq!(digest(&parsed), hash);
    for path in [
        "",
        "/requests/0",
        "/requests/0/content_type_counts",
        "/requests/0/messages/0",
        "/requests/0/messages/0/content_types",
    ] {
        let mut broken = original.clone();
        let obj = broken.pointer_mut(path).unwrap();
        *obj = Value::Array(obj.as_object().unwrap().values().cloned().collect());
        assert!(serde_json::from_value::<Context>(broken.clone()).is_ok());
        assert!(
            matches!(
                parse_context(&serde_json::to_vec(&broken).unwrap()),
                Err("context schema")
            ),
            "{path}"
        );
    }
    let mut changed = original.clone();
    let chars = &mut changed["requests"][0]["messages"][0]["content_chars"];
    *chars = json!(chars.as_u64().unwrap() + 1);
    let (_, parsed) = parse_context(&serde_json::to_vec(&changed).unwrap()).unwrap();
    assert_ne!(digest(&parsed), hash);
    for value in [json!(1.0), json!("1"), json!(true)] {
        changed["schema"] = value;
        assert!(parse_context(&serde_json::to_vec(&changed).unwrap()).is_err());
    }
    let duplicate = serde_json::to_string(&original).unwrap().replacen(
        "\"schema\":1",
        "\"schema\":0,\"schema\":1",
        1,
    );
    assert!(parse_context(duplicate.as_bytes()).is_err());
}

#[test]
fn utc_millisecond_format_and_calendar() {
    assert!(valid_timestamp("2000-02-29T23:59:59.999Z"));
    for invalid in [
        "1900-02-29T00:00:00.000Z",
        "2026-04-31T00:00:00.000Z",
        "2026-01-01T24:00:00.000Z",
        "2026-01-01T00:60:00.000Z",
        "2026-01-01T00:00:60.000Z",
        "2026-01-01T00:00:00Z",
        "2026-01-01T00:00:00.000X",
    ] {
        assert!(!valid_timestamp(invalid), "{invalid}");
    }
}

#[test]
fn context_checks_and_independent_reconvergence() {
    let mut c = load(Path::new(ARCHIVE), "A1").unwrap();
    c.requests.truncate(66);
    let q = &c.requests[64];
    let t = json!({"request_bytes":q.request_bytes,"last_turn":q.turn});
    assert!(q.valid(64, &t));
    for (path, v) in [
        ("/index", json!(65)),
        ("/request_bytes", json!(1)),
        ("/input_tokens", json!(0)),
        ("/ok", json!(false)),
        ("/ambiguous", json!([])),
        ("/messages/0/role_marker_conflict", json!(false)),
        ("/messages/0/prompt_ids/0", json!(650)),
        ("/messages/0/quoted_reply_ids", json!([])),
        ("/message_count", json!(0)),
    ] {
        let mut broken = serde_json::to_value(q).unwrap();
        *broken.pointer_mut(path).unwrap() = v;
        assert!(
            !serde_json::from_value::<Request>(broken)
                .unwrap()
                .valid(64, &t),
            "{path}"
        );
    }
    let mut d = c.clone();
    d.requests[63].messages[0].content_chars += 1;
    let diff = compare(&c, &d);
    assert_eq!(diff["projection_equal"], true);
    assert_eq!(diff["full_reconvergence"][0]["index"], 64);
    d.requests[64].messages[0].prompt_ids.swap(0, 1);
    d.requests[64].messages[0].reply_ids.push(62);
    let diff = compare(&c, &d);
    let change = &diff["differing_requests"][1];
    assert_eq!(change["prompt"]["shared_sequence_equal"], false);
    assert_eq!(change["reply"]["repeated"][0]["id"], 62);
    assert_eq!(diff["projection_reconvergence"][0]["index"], 65);
}
