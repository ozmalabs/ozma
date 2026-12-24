mod support;

use serde_json::Value;
use std::time::Duration;
use support::{FixtureBridge, ViewSession, Xvfb};

fn ids(reply: &Value) -> Vec<u64> {
    reply["snapshot"]["rows"]
        .as_array()
        .expect("rows array")
        .iter()
        .map(|row| row["id"].as_u64().expect("row id"))
        .collect()
}

fn texts(reply: &Value) -> Vec<String> {
    reply["snapshot"]["rows"]
        .as_array()
        .expect("rows array")
        .iter()
        .map(|row| row["text"].as_str().expect("row text").to_owned())
        .collect()
}

fn run_ledger(mode: &str) {
    let display = Xvfb::start();
    let mut fixture = FixtureBridge::start();
    let port = fixture.port();
    let mut view = ViewSession::start(&display, mode, port);

    // No startup read and no stdout greeting.
    view.expect_no_line(Duration::from_millis(200));
    assert!(fixture.requests().is_empty(), "startup must not request");

    // Open A latest.
    let reply = view.act("a");
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["snapshot"]["tenant"], "demo");
    assert_eq!(reply["snapshot"]["channel"], "a");
    assert_eq!(reply["snapshot"]["seq"], 0);
    assert_eq!(ids(&reply), vec![3, 4]);
    assert_eq!(texts(&reply), vec!["a-3", "a-4"]);
    assert_eq!(reply["snapshot"]["next"], "older");
    assert_eq!(reply["focus"], "body");
    assert_eq!(reply["anchor"], 3);
    assert_eq!(reply["handoff"], false);
    assert!(reply["error"].is_null());

    // Older page, anchored to row 3.
    let reply = view.act("older");
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(ids(&reply), vec![1, 2, 3, 4]);
    assert_eq!(reply["snapshot"]["next"], Value::Null);
    assert_eq!(reply["anchor"], 3);
    assert_eq!(reply["focus"], "body");
    assert_eq!(reply["handoff"], false);

    // Apply edit/delete/add atomically; anchor and selection source survive.
    let reply = view.act("events");
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["snapshot"]["seq"], 3);
    assert_eq!(ids(&reply), vec![1, 2, 3, 5]);
    assert_eq!(reply["snapshot"]["rows"][2]["revision"], 2);
    assert_eq!(texts(&reply), vec!["a-1", "a-2", "a-3-edited", "a-5"]);
    assert_eq!(reply["anchor"], 3);
    assert_eq!(reply["focus"], "body");

    // Switch to B (not cached yet).
    let reply = view.act("b");
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["snapshot"]["channel"], "b");
    assert_eq!(ids(&reply), vec![3, 4]);
    assert_eq!(texts(&reply), vec!["b-3", "b-4"]);
    assert_eq!(reply["anchor"], 3);
    assert_eq!(reply["focus"], "body");

    let expected_requests = vec![
        "/history?channel=a".to_string(),
        "/history?channel=a&cursor=older".to_string(),
        "/events?channel=a&after=0".to_string(),
        "/history?channel=b".to_string(),
    ];
    assert_eq!(fixture.requests(), expected_requests, "mode {mode}");

    // Return to A: cached like the browser, no request.
    let reply = view.act("a");
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["snapshot"]["channel"], "a");
    assert_eq!(reply["snapshot"]["seq"], 3);
    assert_eq!(ids(&reply), vec![1, 2, 3, 5]);
    assert_eq!(texts(&reply), vec!["a-1", "a-2", "a-3-edited", "a-5"]);
    assert_eq!(reply["anchor"], 3);
    assert_eq!(reply["focus"], "Channel a");
    assert_eq!(fixture.requests(), expected_requests, "cached return");

    // Older is exhausted: rejected without a request.
    let reply = view.act("older");
    assert_eq!(reply["ok"], false, "{reply}");
    assert!(reply["snapshot"].is_null());
    assert!(reply["error"].as_str().unwrap().contains("no older"));
    assert_eq!(fixture.requests(), expected_requests);

    // Handoff makes no requests and hides cached content.
    let reply = view.act("handoff");
    assert_eq!(reply["ok"], true, "{reply}");
    assert!(reply["snapshot"].is_null());
    assert!(reply["anchor"].is_null());
    assert_eq!(reply["handoff"], true);
    assert_eq!(reply["focus"], "Restore native view");
    assert_eq!(
        fixture.requests(),
        expected_requests,
        "handoff must not request"
    );

    // Actions while handed off are refused without a request.
    let reply = view.act("a");
    assert_eq!(reply["ok"], false, "{reply}");
    assert!(reply["snapshot"].is_null());
    assert_eq!(reply["handoff"], true);
    assert!(reply["error"].as_str().unwrap().contains("handed off"));
    assert_eq!(fixture.requests(), expected_requests);

    // Restore revalidates with a fresh snapshot for the previous channel.
    let reply = view.act("restore");
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["snapshot"]["channel"], "a");
    assert_eq!(reply["snapshot"]["seq"], 0);
    assert_eq!(ids(&reply), vec![3, 4]);
    assert_eq!(reply["anchor"], 3);
    assert_eq!(reply["focus"], "body");
    assert_eq!(reply["handoff"], false);
    let mut after_restore = expected_requests.clone();
    after_restore.push("/history?channel=a".into());
    assert_eq!(fixture.requests(), after_restore, "restore revalidates");

    // Disable clears state and hands off without a request.
    let reply = view.act("disable");
    assert_eq!(reply["ok"], true, "{reply}");
    assert!(reply["snapshot"].is_null());
    assert!(reply["anchor"].is_null());
    assert_eq!(reply["handoff"], true);
    assert_eq!(reply["focus"], "Restore native view");
    assert_eq!(fixture.requests(), after_restore);

    let reply = view.act("a");
    assert_eq!(reply["ok"], false, "{reply}");
    assert!(reply["snapshot"].is_null());
    assert_eq!(reply["handoff"], true);
    assert!(reply["error"].as_str().unwrap().contains("disabled"));
    assert_eq!(fixture.requests(), after_restore);

    // Restore after disable is an empty native shell; the next a reads fresh.
    let reply = view.act("restore");
    assert_eq!(reply["ok"], true, "{reply}");
    assert!(reply["snapshot"].is_null());
    assert!(reply["anchor"].is_null());
    assert_eq!(reply["handoff"], false);
    assert_eq!(reply["focus"], "Channel a");
    assert_eq!(fixture.requests(), after_restore);

    let reply = view.act("a");
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(ids(&reply), vec![3, 4]);
    assert_eq!(reply["anchor"], 3);
    let mut after_disable = after_restore.clone();
    after_disable.push("/history?channel=a".into());
    assert_eq!(fixture.requests(), after_disable);

    // Invalid action line gets one error reply and changes nothing.
    view.send_raw("{\"action\":\"bogus\"}\n");
    let reply = view.recv_default();
    assert_eq!(reply["ok"], false);
    assert_eq!(reply["snapshot"]["channel"], "a");
    assert!(reply["error"].as_str().unwrap().contains("unknown action"));
    assert_eq!(fixture.requests(), after_disable);

    // Quit replies once and exits cleanly.
    let reply = view.act("quit");
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["snapshot"]["channel"], "a");
    assert_eq!(reply["anchor"], 3);
    assert_eq!(reply["handoff"], false);
    view.wait_success();
    view.expect_no_line(Duration::from_millis(100));
}

#[test]
fn live_fixture_native_mode_ledger() {
    run_ledger("native");
}

#[test]
fn live_fixture_package_mode_ledger() {
    run_ledger("package");
}

#[test]
fn live_fixture_bad_arguments_fail_without_stdout() {
    let output = std::process::Command::new(support::binary())
        .args(["--mode", "other", "--port", "1"])
        .output()
        .expect("run w6-view with bad mode");
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(!output.stderr.is_empty());

    let output = std::process::Command::new(support::binary())
        .args(["--mode", "native"])
        .env_remove("DISPLAY")
        .output()
        .expect("run w6-view missing port");
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
}

#[test]
fn missing_display_fails_cleanly_without_stdout() {
    let output = std::process::Command::new(support::binary())
        .args(["--mode", "native", "--port", "1"])
        .env_remove("DISPLAY")
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run w6-view without display");
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(!output.stderr.is_empty());
}

#[test]
fn stdin_eof_exits_without_greeting_or_reply() {
    let display = Xvfb::start();
    let mut view = ViewSession::start(&display, "native", 1);
    view.expect_no_line(Duration::from_millis(150));
    view.close_stdin();
    let status = view.wait_success();
    assert!(status.success());
    view.expect_no_line(Duration::from_millis(100));
}
