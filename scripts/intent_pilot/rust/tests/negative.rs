use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use serde_json::{json, Value};

use intent_pilot::error::{err, Result};
use intent_pilot::model::{Event, EventsResponse, HistoryResponse, Row};
use intent_pilot::package::{
    validate_package, PackageGuards, RequestParams, SitePackage, PACKAGE_JSON,
};
use intent_pilot::state::{CacheLimits, Session, MAX_CACHE_BYTES};
use intent_pilot::transport::{
    parse_http_response, Fetcher, HttpFetcher, OfflineFetcher, RequestTarget, MAX_BODY_BYTES,
};
use intent_pilot::{run_cli, Mode};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn row(id: u64, revision: u64, channel: &str, suffix: &str) -> Value {
    let text = if suffix.is_empty() {
        format!("{channel}-{id}")
    } else {
        format!("{channel}-{id}-{suffix}")
    };
    json!({"id": id, "revision": revision, "author": "Ada", "text": text})
}

fn fixture_bodies() -> Value {
    json!([
        {
            "tenant": "demo", "channel": "a", "seq": 0,
            "rows": [row(3, 1, "a", ""), row(4, 1, "a", "")],
            "next": "older"
        },
        {
            "tenant": "demo", "channel": "a", "seq": 0,
            "rows": [row(1, 1, "a", ""), row(2, 1, "a", "")],
            "next": null
        },
        {
            "tenant": "demo", "channel": "a",
            "events": [
                {"seq": 1, "kind": "edit", "row": row(3, 2, "a", "edited")},
                {"seq": 2, "kind": "delete", "id": 4},
                {"seq": 3, "kind": "add", "row": row(5, 1, "a", "")}
            ]
        },
        {
            "tenant": "demo", "channel": "b", "seq": 0,
            "rows": [row(3, 1, "b", ""), row(4, 1, "b", "")],
            "next": "older"
        }
    ])
}

fn expected_snapshots() -> Value {
    let after = json!([
        {"id": 1, "revision": 1, "author": "Ada", "text": "a-1"},
        {"id": 2, "revision": 1, "author": "Ada", "text": "a-2"},
        {"id": 3, "revision": 2, "author": "Ada", "text": "a-3-edited"},
        {"id": 5, "revision": 1, "author": "Ada", "text": "a-5"}
    ]);
    json!([
        {"tenant": "demo", "channel": "a", "seq": 0,
         "rows": [row(3, 1, "a", ""), row(4, 1, "a", "")], "next": "older"},
        {"tenant": "demo", "channel": "a", "seq": 0,
         "rows": [row(1, 1, "a", ""), row(2, 1, "a", ""), row(3, 1, "a", ""), row(4, 1, "a", "")],
         "next": null},
        {"tenant": "demo", "channel": "a", "seq": 3, "rows": after, "next": null},
        {"tenant": "demo", "channel": "b", "seq": 0,
         "rows": [row(3, 1, "b", ""), row(4, 1, "b", "")], "next": "older"},
        {"tenant": "demo", "channel": "a", "seq": 3, "rows": after, "next": null}
    ])
}

fn temp_path() -> PathBuf {
    let id = TEMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!(
        "intent-pilot-test-{}-{id}.json",
        std::process::id()
    ))
}

fn run_offline(mode: Mode, bodies: &Value) -> Result<Vec<intent_pilot::model::Snapshot>> {
    let path = temp_path();
    fs::write(&path, serde_json::to_vec(bodies).unwrap()).unwrap();
    let args = vec![
        "--offline".to_owned(),
        path.to_string_lossy().into_owned(),
        "--mode".to_owned(),
        if mode == Mode::Package {
            "package"
        } else {
            "native"
        }
        .to_owned(),
    ];
    let result = run_cli(&args);
    let _ = fs::remove_file(&path);
    result
}

fn assert_rejected(label: &str, mode: Mode, bodies: &Value) {
    let result = run_offline(mode, bodies);
    assert!(
        result.is_err(),
        "{label}: expected rejection in {mode:?} mode"
    );
}

#[test]
fn offline_workflow_matches_oracle_in_both_modes() {
    let expected = expected_snapshots();
    for mode in [Mode::Native, Mode::Package] {
        let snapshots = run_offline(mode, &fixture_bodies()).unwrap();
        assert_eq!(snapshots.len(), 5);
        assert_eq!(
            serde_json::to_value(&snapshots).unwrap(),
            expected,
            "{mode:?}"
        );
    }
}

#[test]
fn offline_rejects_bad_tenant_gap_channel_revision_and_mutations() {
    for mode in [Mode::Native, Mode::Package] {
        let mut bodies = fixture_bodies();
        bodies[1]["tenant"] = json!("other");
        assert_rejected("tenant mismatch", mode, &bodies);

        let mut bodies = fixture_bodies();
        bodies[0]["channel"] = json!("b");
        assert_rejected("history channel mismatch", mode, &bodies);

        let mut bodies = fixture_bodies();
        bodies[3]["channel"] = json!("a");
        assert_rejected("switch channel mismatch", mode, &bodies);

        let mut bodies = fixture_bodies();
        bodies[2]["tenant"] = json!("other");
        assert_rejected("events tenant mismatch", mode, &bodies);

        let mut bodies = fixture_bodies();
        bodies[2]["events"][1]["seq"] = json!(8);
        assert_rejected("sequence gap", mode, &bodies);

        let mut bodies = fixture_bodies();
        bodies[2]["events"][1]["seq"] = json!(1);
        assert_rejected("duplicate sequence", mode, &bodies);

        let mut bodies = fixture_bodies();
        bodies[2]["events"][0]["row"]["revision"] = json!(3);
        assert_rejected("skipped edit revision", mode, &bodies);

        let mut bodies = fixture_bodies();
        bodies[2]["events"][0]["row"]["revision"] = json!(1);
        assert_rejected("stale edit revision", mode, &bodies);

        let mut bodies = fixture_bodies();
        bodies[2]["events"][0]["row"]["id"] = json!(99);
        assert_rejected("edit unknown row", mode, &bodies);

        let mut bodies = fixture_bodies();
        bodies[2]["events"][1]["id"] = json!(99);
        assert_rejected("delete unknown row", mode, &bodies);

        let mut bodies = fixture_bodies();
        bodies[2]["events"][2]["row"]["id"] = json!(3);
        assert_rejected("add duplicate row", mode, &bodies);

        let mut bodies = fixture_bodies();
        bodies[2]["events"][2]["row"]["revision"] = json!(2);
        assert_rejected("add non-initial revision", mode, &bodies);

        let mut bodies = fixture_bodies();
        bodies[2]["events"][2]["kind"] = json!("edit");
        bodies[2]["events"][2]
            .as_object_mut()
            .unwrap()
            .remove("row");
        assert_rejected("malformed event shape", mode, &bodies);

        let mut bodies = fixture_bodies();
        bodies[0]["next"] = json!("forged");
        assert_rejected("unknown cursor", mode, &bodies);

        let mut bodies = fixture_bodies();
        bodies[1]["next"] = json!("older");
        assert_rejected("duplicate cursor page", mode, &bodies);

        let mut bodies = fixture_bodies();
        bodies[1]["seq"] = json!(1);
        assert_rejected("history seq drift", mode, &bodies);

        let mut bodies = fixture_bodies();
        bodies[1]["rows"][0]["id"] = json!(3);
        assert_rejected("older duplicate row", mode, &bodies);

        let mut bodies = fixture_bodies();
        bodies[0]["rows"][0]["revision"] = json!(0);
        assert_rejected("zero revision", mode, &bodies);

        let mut bodies = fixture_bodies();
        bodies[0]["rows"][1]["id"] = json!(3);
        assert_rejected("duplicate page ids", mode, &bodies);
    }
}

#[test]
fn offline_rejects_malformed_shapes_and_sizes() {
    for mode in [Mode::Native, Mode::Package] {
        let mut bodies = fixture_bodies();
        bodies[0].as_object_mut().unwrap().remove("next");
        assert_rejected("missing next field", mode, &bodies);

        let mut bodies = fixture_bodies();
        bodies[0]["extra"] = json!(true);
        assert_rejected("unknown response field", mode, &bodies);

        let mut bodies = fixture_bodies();
        bodies[0]["rows"][0]["revision"] = json!(-1);
        assert_rejected("negative revision", mode, &bodies);

        let mut bodies = fixture_bodies();
        bodies[0]["rows"][0]["text"] = json!("x".repeat(5000));
        assert_rejected("oversized row text", mode, &bodies);

        let mut bodies = fixture_bodies();
        bodies[0]["rows"][0]["padding"] = json!("x".repeat(MAX_BODY_BYTES + 10));
        assert_rejected("oversized offline body", mode, &bodies);

        let mut bodies = fixture_bodies();
        bodies[0]["rows"][0]["author"] = json!("");
        assert_rejected("empty author", mode, &bodies);

        let mut bodies = fixture_bodies();
        bodies[2]["events"] = json!({"seq": 1});
        assert_rejected("events not an array", mode, &bodies);

        let mut bodies = fixture_bodies();
        bodies[0]["rows"] = json!("not rows");
        assert_rejected("rows not an array", mode, &bodies);

        let mut bodies = fixture_bodies();
        bodies[0]["tenant"] = json!(7);
        assert_rejected("tenant not a string", mode, &bodies);
    }
}

#[test]
fn offline_file_requires_exactly_four_object_bodies() {
    for mode in [Mode::Native, Mode::Package] {
        let mut bodies = fixture_bodies();
        bodies.as_array_mut().unwrap().pop();
        assert_rejected("three bodies", mode, &bodies);

        let mut bodies = fixture_bodies();
        bodies.as_array_mut().unwrap().push(json!({}));
        assert_rejected("five bodies", mode, &bodies);

        let mut bodies = fixture_bodies();
        bodies[0] = json!(["not", "an", "object"]);
        assert_rejected("non-object body", mode, &bodies);

        let mut bodies = fixture_bodies();
        bodies[0] = json!(null);
        assert_rejected("null body", mode, &bodies);

        assert_rejected("not an array", mode, &json!({"body": {}}));
    }
    let path = temp_path();
    fs::write(&path, b"{not json").unwrap();
    let result = run_cli(&[
        "--offline".to_owned(),
        path.to_string_lossy().into_owned(),
        "--mode".to_owned(),
        "native".to_owned(),
    ]);
    let _ = fs::remove_file(&path);
    assert!(result.is_err());
}

#[test]
fn cli_rejects_bad_arguments() {
    assert!(run_cli(&[]).is_err());
    assert!(run_cli(&["--port".into(), "1".into()]).is_err());
    assert!(run_cli(&[
        "--port".into(),
        "0".into(),
        "--mode".into(),
        "native".into()
    ])
    .is_err());
    assert!(run_cli(&[
        "--port".into(),
        "70000".into(),
        "--mode".into(),
        "native".into()
    ])
    .is_err());
    assert!(run_cli(&["--mode".into(), "other".into(), "--port".into(), "1".into()]).is_err());
    assert!(run_cli(&[
        "--mode".into(),
        "native".into(),
        "--port".into(),
        "1".into(),
        "--offline".into(),
        "/tmp/x".into()
    ])
    .is_err());
    assert!(run_cli(&[
        "--mode".into(),
        "native".into(),
        "--unknown".into(),
        "x".into()
    ])
    .is_err());
    assert!(run_cli(&[
        "--port".into(),
        "1".into(),
        "--mode".into(),
        "native".into(),
        "--mode".into(),
        "native".into()
    ])
    .is_err());
}

#[test]
fn http_response_rejects_redirects_errors_and_oversize() {
    let body = br#"{"ok":true}"#;
    let valid = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        std::str::from_utf8(body).unwrap()
    );
    assert_eq!(parse_http_response(valid.as_bytes(), 1024).unwrap(), body);

    for status in [301, 302, 307, 308, 400, 401, 403, 404, 429, 500, 204] {
        let response = format!(
            "HTTP/1.1 {status} Status\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            std::str::from_utf8(body).unwrap()
        );
        let error = parse_http_response(response.as_bytes(), 1024).unwrap_err();
        assert!(error.0.contains("rejected"), "{status}: {error}");
    }

    let oversized_header = "HTTP/1.1 200 OK\r\nContent-Length: 2048\r\n\r\n";
    let error = parse_http_response(oversized_header.as_bytes(), 1024).unwrap_err();
    assert!(error.0.contains("size limit"));

    let truncated = "HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{}";
    assert!(parse_http_response(truncated.as_bytes(), 1024).is_err());

    let unsupported = "HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip\r\n\r\n{}";
    assert!(parse_http_response(unsupported.as_bytes(), 1024).is_err());

    let bad_status = "HTTP/1.1 ok\r\n\r\n{}";
    assert!(parse_http_response(bad_status.as_bytes(), 1024).is_err());

    let no_terminator = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n";
    assert!(parse_http_response(no_terminator.as_bytes(), 1024).is_err());

    let no_length = "HTTP/1.1 200 OK\r\n\r\n{}";
    assert_eq!(
        parse_http_response(no_length.as_bytes(), 1024).unwrap(),
        b"{}"
    );

    let chunked = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n\r\n";
    assert_eq!(
        parse_http_response(chunked.as_bytes(), 1024).unwrap(),
        b"{}"
    );
    let huge_chunk = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n900\r\n";
    assert!(parse_http_response(huge_chunk.as_bytes(), 1024).is_err());
}

#[test]
fn http_fetcher_rejects_redirect_without_following_or_retrying() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let count = Arc::new(AtomicUsize::new(0));
    let stop_thread = stop.clone();
    let count_thread = count.clone();
    let handle = thread::spawn(move || {
        while !stop_thread.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    count_thread.fetch_add(1, Ordering::SeqCst);
                    let mut buffer = [0u8; 1024];
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                    let _ = stream.read(&mut buffer);
                    let body = br#"{"tenant":"demo"}"#;
                    let response = format!(
                        "HTTP/1.1 302 Found\r\nLocation: /elsewhere\r\nContent-Length: {}\r\n\r\n{}",
                        body.len(),
                        std::str::from_utf8(body).unwrap()
                    );
                    let _ = stream.write_all(response.as_bytes());
                    let _ = stream.flush();
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    let args = vec![
        "--port".to_owned(),
        port.to_string(),
        "--mode".to_owned(),
        "native".to_owned(),
    ];
    let result = run_cli(&args);
    thread::sleep(Duration::from_millis(30));
    stop.store(true, Ordering::SeqCst);
    handle.join().unwrap();
    assert!(result.is_err());
    assert_eq!(
        count.load(Ordering::SeqCst),
        1,
        "redirect must not be followed or retried"
    );
}

#[test]
fn http_fetcher_reads_valid_response_once() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let body = fixture_bodies()[0].to_string();
    let body_thread = body.clone();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = [0u8; 2048];
        let read = stream.read(&mut request).unwrap();
        let request = String::from_utf8_lossy(&request[..read]).into_owned();
        assert!(request.starts_with("GET /history?channel=a HTTP/1.1\r\n"));
        assert!(request.contains("Host: 127.0.0.1:"));
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body_thread.len(),
            body_thread
        );
        stream.write_all(response.as_bytes()).unwrap();
    });
    let mut fetcher = HttpFetcher::new(port, MAX_BODY_BYTES).unwrap();
    let value = fetcher
        .fetch(&RequestTarget::new("/history", vec![("channel", "a")]))
        .unwrap();
    assert_eq!(value, fixture_bodies()[0]);
    handle.join().unwrap();
}

#[test]
fn session_enforces_bounded_rows_bytes_and_channel_cache() {
    // Row limit: the older page would take the channel past three rows.
    let mut session = Session::with_limits(CacheLimits {
        max_channels: 8,
        max_rows: 3,
        max_cache_bytes: MAX_CACHE_BYTES,
    })
    .unwrap();
    let history: HistoryResponse = serde_json::from_value(fixture_bodies()[0].clone()).unwrap();
    session.open_history("a", None, history).unwrap();
    let older: HistoryResponse = serde_json::from_value(fixture_bodies()[1].clone()).unwrap();
    assert!(session.open_history("a", Some("older"), older).is_err());
    assert_eq!(session.current_seq("a").unwrap(), 0);

    // Byte limit: a channel larger than the bounded cache is rejected.
    let mut tiny = Session::with_limits(CacheLimits {
        max_channels: 8,
        max_rows: 128,
        max_cache_bytes: 64,
    })
    .unwrap();
    let history: HistoryResponse = serde_json::from_value(fixture_bodies()[0].clone()).unwrap();
    assert!(tiny.open_history("a", None, history).is_err());

    // Channel limit: opening b evicts the least-recently-used channel a.
    let mut one = Session::with_limits(CacheLimits {
        max_channels: 1,
        max_rows: 128,
        max_cache_bytes: MAX_CACHE_BYTES,
    })
    .unwrap();
    let history: HistoryResponse = serde_json::from_value(fixture_bodies()[0].clone()).unwrap();
    one.open_history("a", None, history).unwrap();
    let second: HistoryResponse = serde_json::from_value(fixture_bodies()[3].clone()).unwrap();
    one.open_history("b", None, second).unwrap();
    assert_eq!(one.cached_channels(), 1);
    assert!(one.cached("a").is_none());
    assert!(one.cached("b").is_some());
}

#[test]
fn session_rejects_missing_channel_cursor_and_event_targets() {
    let mut session = Session::default();
    let older: HistoryResponse = serde_json::from_value(fixture_bodies()[1].clone()).unwrap();
    assert!(session.open_history("a", Some("older"), older).is_err());

    let events: EventsResponse = serde_json::from_value(fixture_bodies()[2].clone()).unwrap();
    assert!(session.apply_events("a", 0, events).is_err());

    let history: HistoryResponse = serde_json::from_value(fixture_bodies()[0].clone()).unwrap();
    session.open_history("a", None, history).unwrap();
    let events: EventsResponse = serde_json::from_value(fixture_bodies()[2].clone()).unwrap();
    assert!(session.apply_events("a", 1, events).is_err());

    let delete_unknown: EventsResponse = EventsResponse {
        tenant: "demo".into(),
        channel: "a".into(),
        events: vec![Event::Delete { seq: 1, id: 99 }],
    };
    assert!(session.apply_events("a", 0, delete_unknown).is_err());

    let bad_row = Row {
        id: 9,
        revision: 1,
        author: "Ada".into(),
        text: "x".repeat(5000),
    };
    let oversize_add: EventsResponse = EventsResponse {
        tenant: "demo".into(),
        channel: "a".into(),
        events: vec![Event::Add {
            seq: 1,
            row: bad_row,
        }],
    };
    assert!(session.apply_events("a", 0, oversize_add).is_err());
    assert_eq!(session.current_seq("a").unwrap(), 0);
}

#[test]
fn offline_fetcher_enforces_body_budget() {
    let path = temp_path();
    let mut bodies = fixture_bodies();
    bodies[0]["rows"][0]["padding"] = json!("x".repeat(200));
    fs::write(&path, serde_json::to_vec(&bodies).unwrap()).unwrap();
    assert!(OfflineFetcher::load(&path, 128).is_err());
    let _ = fs::remove_file(&path);
}

fn package_value() -> Value {
    serde_json::from_str(PACKAGE_JSON).unwrap()
}

fn validate_value(value: Value) -> Result<SitePackage> {
    let package: SitePackage =
        serde_json::from_value(value).map_err(|error| err(error.to_string()))?;
    validate_package(&package)?;
    Ok(package)
}

#[test]
fn package_validation_rejects_undeclared_or_unsafe_changes() {
    let package = validate_value(package_value()).unwrap();
    assert_eq!(package.operations.len(), 3);
    assert_eq!(
        package
            .target(
                "events.poll",
                RequestParams {
                    channel: "a",
                    cursor: None,
                    after: Some(0)
                }
            )
            .unwrap()
            .request_uri(),
        "/events?channel=a&after=0"
    );
    assert!(package
        .target(
            "history.open",
            RequestParams {
                channel: "c",
                cursor: None,
                after: None
            }
        )
        .is_err());
    assert!(package
        .target(
            "history.older",
            RequestParams {
                channel: "a",
                cursor: None,
                after: None
            }
        )
        .is_err());

    let mut value = package_value();
    value["operations"][0]["method"] = json!("POST");
    assert!(validate_value(value).is_err());

    let mut value = package_value();
    value["identity"]["origin"] = json!("http://example.com");
    assert!(validate_value(value).is_err());

    let mut value = package_value();
    value["identity"]["origin"] = json!("http://localhost");
    assert!(validate_value(value).is_err());

    let mut value = package_value();
    value["guards"]["allowed_hosts"] = json!(["10.0.0.1"]);
    assert!(validate_value(value).is_err());

    let mut value = package_value();
    value["guards"]["max_response_bytes"] = json!(MAX_BODY_BYTES + 1);
    assert!(validate_value(value).is_err());

    let mut value = package_value();
    value["operations"].as_array_mut().unwrap().pop();
    assert!(validate_value(value).is_err());

    let mut value = package_value();
    value["operations"][0]["id"] = json!("history.undeclared");
    assert!(validate_value(value).is_err());

    let mut value = package_value();
    value["operations"][1]["id"] = json!("history.open");
    assert!(validate_value(value).is_err());

    let mut value = package_value();
    value["operations"][0]["path"] = json!("http://127.0.0.1/history");
    assert!(validate_value(value).is_err());

    let mut value = package_value();
    value["operations"][1]["query"][1]["const"] = json!("newer");
    assert!(validate_value(value).is_err());

    let mut value = package_value();
    value["operations"][0]["response"]["shape"] = json!("events");
    assert!(validate_value(value).is_err());

    let mut value = package_value();
    value["operations"][0]["response"]["row_fields"] = json!(["id", "author"]);
    assert!(validate_value(value).is_err());

    let mut value = package_value();
    value["operations"][2]["response"]["event_kinds"] = json!(["edit"]);
    assert!(validate_value(value).is_err());

    let mut value = package_value();
    value["operations"][0]["read_only"] = json!(false);
    assert!(validate_value(value).is_err());

    let mut value = package_value();
    value["operations"][0]["extra"] = json!(true);
    assert!(validate_value(value).is_err());

    let mut value = package_value();
    value["unexpected"] = json!(true);
    assert!(validate_value(value).is_err());

    let mut value = package_value();
    value["schema_version"] = json!(2);
    assert!(validate_value(value).is_err());

    let mut value = package_value();
    value["requirements"]["semantics"] = json!("write");
    assert!(validate_value(value).is_err());
}

#[test]
fn package_response_shape_check_rejects_mismatches() {
    let package = validate_value(package_value()).unwrap();
    let bodies = fixture_bodies();
    package.check_response("history.open", &bodies[0]).unwrap();
    package.check_response("events.poll", &bodies[2]).unwrap();

    let mut missing = bodies[0].clone();
    missing.as_object_mut().unwrap().remove("rows");
    assert!(package.check_response("history.open", &missing).is_err());

    let mut extra_field = bodies[0].clone();
    extra_field["extra"] = json!(1);
    assert!(package
        .check_response("history.open", &extra_field)
        .is_err());

    let mut extra_row_field = bodies[0].clone();
    extra_row_field["rows"][0]["extra"] = json!(1);
    assert!(package
        .check_response("history.open", &extra_row_field)
        .is_err());

    let mut bad_kind = bodies[2].clone();
    bad_kind["events"][0]["kind"] = json!("react");
    assert!(package.check_response("events.poll", &bad_kind).is_err());

    assert!(package.check_response("history.open", &json!([])).is_err());
    assert!(package.check_response("missing.op", &bodies[0]).is_err());
}

#[test]
fn package_guard_struct_is_exposed_and_bounded() {
    let package = validate_value(package_value()).unwrap();
    let PackageGuards {
        max_channels,
        max_rows_per_channel,
        cache_bytes,
        ..
    } = package.guards;
    assert_eq!(max_channels, 8);
    assert_eq!(max_rows_per_channel, 128);
    assert_eq!(cache_bytes, MAX_CACHE_BYTES);
}
