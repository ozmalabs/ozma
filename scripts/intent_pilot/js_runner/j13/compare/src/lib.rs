//! Offline comparison of J13 context observations for A1, B1, B2 and A2.
//!
//! Each arm directory contains a J12-confirmation-shape `report.json` and a
//! `context.json` whose ordered request observations are cross-checked against
//! the report timeline. All six unordered pairs (including the two
//! within-policy pairs) are compared descriptively. No causal claim is made.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde_json::{json, Map, Value};

pub const ARMS: [&str; 4] = ["A1", "B1", "B2", "A2"];
pub const PAIRS: [(&str, &str); 6] = [
    ("A1", "B1"),
    ("A1", "B2"),
    ("A1", "A2"),
    ("B1", "B2"),
    ("B1", "A2"),
    ("B2", "A2"),
];
pub const EXPECTED_TURNS: usize = 650;
pub const EXPECTED_TIMELINE_REQUESTS: usize = 651;
pub const DEFAULT_ARM: &str = "default";
pub const FIXED_ARM: &str = "hgp50_mss8";
pub const FIXED_NODE_OPTIONS: [&str; 2] = ["--heap-growing-percent=50", "--max-semi-space-size=8"];
pub const TIMELINE_ROW_FIELDS: [&str; 22] = [
    "turn",
    "sample_timestamp_utc",
    "turn_elapsed_s",
    "elapsed_s",
    "request_marker",
    "request_marker_in_body",
    "new_requests",
    "aux_requests_this_turn",
    "extra_requests_this_turn",
    "request_bytes",
    "request_timestamp_utc",
    "response_marker",
    "response_bytes",
    "response_timestamp_utc",
    "server_response_count",
    "visible_marker",
    "visible_ok",
    "pss_kib",
    "pss_anon_kib",
    "pss_file_kib",
    "rss_kib",
    "processes",
];

#[derive(Clone, Debug, PartialEq, Eq)]
struct Message {
    role: String,
    prompt_ids: Vec<u64>,
    reply_ids: Vec<u64>,
}

#[derive(Clone, Debug)]
struct RequestContext {
    index: usize,
    turn: u64,
    request_bytes: u64,
    input_tokens: u64,
    messages: Vec<Message>,
}

#[derive(Clone, Debug)]
struct TimelineItem {
    turn: u64,
    request_marker: String,
    request_bytes: u64,
    response_bytes: u64,
}

#[derive(Clone, Debug)]
struct ReportSummary {
    timeline: Vec<TimelineItem>,
    extra_request_index: usize,
    extra_request_turn: u64,
    extra_request_bytes: u64,
    row_count: usize,
}

#[derive(Clone, Debug)]
struct ArmResult {
    name: &'static str,
    report_valid: bool,
    context_valid: bool,
    report_errors: Vec<String>,
    context_errors: Vec<String>,
    errors: Vec<String>,
    report: Option<ReportSummary>,
    requests: Option<Vec<RequestContext>>,
    token_formula_ok: bool,
}

macro_rules! check_u64 {
    ($errors:expr, $path:expr, $actual:expr, $expected:expr $(,)?) => {{
        let actual = $actual;
        expect_u64_value($errors, $path, actual, $expected);
    }};
}
macro_rules! check_bool {
    ($errors:expr, $path:expr, $actual:expr, $expected:expr $(,)?) => {{
        let actual = $actual;
        expect_bool_value($errors, $path, actual, $expected);
    }};
}
macro_rules! check_str {
    ($errors:expr, $path:expr, $actual:expr, $expected:expr $(,)?) => {{
        let actual = $actual;
        expect_str_value($errors, $path, actual, $expected);
    }};
}

fn push_error(errors: &mut Vec<String>, message: impl Into<String>) {
    errors.push(message.into());
}

fn field<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
    path: &str,
    errors: &mut Vec<String>,
) -> Option<&'a Value> {
    match obj.get(key) {
        Some(value) => Some(value),
        None => {
            push_error(errors, format!("{path}.{key}: missing"));
            None
        }
    }
}

fn req_str<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
    path: &str,
    errors: &mut Vec<String>,
) -> Option<&'a str> {
    let value = field(obj, key, path, errors)?;
    match value.as_str() {
        Some(text) => Some(text),
        None => {
            push_error(errors, format!("{path}.{key}: expected string"));
            None
        }
    }
}

fn req_u64(
    obj: &Map<String, Value>,
    key: &str,
    path: &str,
    errors: &mut Vec<String>,
) -> Option<u64> {
    let value = field(obj, key, path, errors)?;
    match value.as_u64() {
        Some(number) => Some(number),
        None => {
            push_error(
                errors,
                format!("{path}.{key}: expected nonnegative integer"),
            );
            None
        }
    }
}

fn req_f64(
    obj: &Map<String, Value>,
    key: &str,
    path: &str,
    errors: &mut Vec<String>,
) -> Option<f64> {
    let value = field(obj, key, path, errors)?;
    match value.as_f64() {
        Some(number) if number.is_finite() => Some(number),
        _ => {
            push_error(errors, format!("{path}.{key}: expected finite number"));
            None
        }
    }
}

fn req_bool(
    obj: &Map<String, Value>,
    key: &str,
    path: &str,
    errors: &mut Vec<String>,
) -> Option<bool> {
    let value = field(obj, key, path, errors)?;
    match value.as_bool() {
        Some(flag) => Some(flag),
        None => {
            push_error(errors, format!("{path}.{key}: expected boolean"));
            None
        }
    }
}

fn req_obj<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
    path: &str,
    errors: &mut Vec<String>,
) -> Option<&'a Map<String, Value>> {
    let value = field(obj, key, path, errors)?;
    match value.as_object() {
        Some(map) => Some(map),
        None => {
            push_error(errors, format!("{path}.{key}: expected object"));
            None
        }
    }
}

fn req_arr<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
    path: &str,
    errors: &mut Vec<String>,
) -> Option<&'a Vec<Value>> {
    let value = field(obj, key, path, errors)?;
    match value.as_array() {
        Some(array) => Some(array),
        None => {
            push_error(errors, format!("{path}.{key}: expected array"));
            None
        }
    }
}

fn val_u64(value: &Value, path: &str, errors: &mut Vec<String>) -> Option<u64> {
    match value.as_u64() {
        Some(number) => Some(number),
        None => {
            push_error(errors, format!("{path}: expected nonnegative integer"));
            None
        }
    }
}

fn val_f64(value: &Value, path: &str, errors: &mut Vec<String>) -> Option<f64> {
    match value.as_f64() {
        Some(number) if number.is_finite() => Some(number),
        _ => {
            push_error(errors, format!("{path}: expected finite number"));
            None
        }
    }
}

fn val_bool(value: &Value, path: &str, errors: &mut Vec<String>) -> Option<bool> {
    match value.as_bool() {
        Some(flag) => Some(flag),
        None => {
            push_error(errors, format!("{path}: expected boolean"));
            None
        }
    }
}

fn val_str<'a>(value: &'a Value, path: &str, errors: &mut Vec<String>) -> Option<&'a str> {
    match value.as_str() {
        Some(text) => Some(text),
        None => {
            push_error(errors, format!("{path}: expected string"));
            None
        }
    }
}

fn val_timestamp<'a>(value: &'a Value, path: &str, errors: &mut Vec<String>) -> Option<&'a str> {
    let text = val_str(value, path, errors)?;
    if text.is_empty() {
        push_error(errors, format!("{path}: expected nonempty timestamp"));
        None
    } else {
        Some(text)
    }
}

fn expect_u64_value(errors: &mut Vec<String>, path: &str, actual: Option<u64>, expected: u64) {
    if let Some(got) = actual {
        if got != expected {
            push_error(errors, format!("{path}: expected {expected}, got {got}"));
        }
    }
}

fn expect_bool_value(errors: &mut Vec<String>, path: &str, actual: Option<bool>, expected: bool) {
    if let Some(got) = actual {
        if got != expected {
            push_error(errors, format!("{path}: expected {expected}, got {got}"));
        }
    }
}

fn expect_str_value(errors: &mut Vec<String>, path: &str, actual: Option<&str>, expected: &str) {
    if let Some(got) = actual {
        if got != expected {
            push_error(errors, format!("{path}: expected {expected:?}"));
        }
    }
}

fn expect_null(obj: &Map<String, Value>, key: &str, path: &str, errors: &mut Vec<String>) {
    match field(obj, key, path, errors) {
        Some(Value::Null) => {}
        Some(_) => push_error(errors, format!("{path}.{key}: expected null")),
        None => {}
    }
}

/// Returns schema errors for a J12-confirmation-shape report, or an empty list
/// when the report has the complete 650-turn plus compaction evidence needed by
/// the context comparison. The existing J12 confirmation reports are used as
/// read-only schema controls in the tests.
pub fn report_schema_errors(value: &Value) -> Vec<String> {
    match validate_report(value, None) {
        Ok(_) => Vec::new(),
        Err(errors) => errors,
    }
}

fn validate_report(
    value: &Value,
    directory_arm: Option<&str>,
) -> Result<ReportSummary, Vec<String>> {
    let mut errors = Vec::new();
    let Some(root) = value.as_object() else {
        return Err(vec!["report: expected JSON object".to_string()]);
    };

    let mut report_arm = req_str(root, "arm", "report", &mut errors);
    // Capture reports name the run in `arm`; J12 fixtures name the policy.
    if ["j13_arm", "j13_policy", "j13_arm_order"]
        .iter()
        .any(|key| root.contains_key(*key))
    {
        let label = req_str(root, "j13_arm", "report", &mut errors);
        if label != report_arm || directory_arm.is_some_and(|d| label != Some(d)) {
            push_error(&mut errors, "report.j13_arm: inconsistent run identity");
        }
        if root.get("j13_arm_order") != Some(&json!(["A1", "B1", "B2", "A2"])) {
            push_error(&mut errors, "report.j13_arm_order: unexpected sequence");
        }
        report_arm = match (label, req_str(root, "j13_policy", "report", &mut errors)) {
            (Some("A1" | "A2"), Some("default")) => Some(DEFAULT_ARM),
            (Some("B1" | "B2"), Some("fixed")) => Some(FIXED_ARM),
            _ => {
                push_error(&mut errors, "report.j13_policy: inconsistent policy");
                None
            }
        };
    }
    let node_options: Option<Vec<String>> =
        match req_arr(root, "node_options", "report", &mut errors) {
            Some(options) => {
                let mut parsed = Vec::new();
                let mut ok = true;
                for (index, item) in options.iter().enumerate() {
                    match item.as_str() {
                        Some(text) => parsed.push(text.to_string()),
                        None => {
                            ok = false;
                            push_error(
                                &mut errors,
                                format!("report.node_options[{index}]: expected string"),
                            );
                        }
                    }
                }
                if ok {
                    Some(parsed)
                } else {
                    None
                }
            }
            None => None,
        };
    if let Some(arm) = report_arm {
        match arm {
            DEFAULT_ARM => {
                if let Some(options) = &node_options {
                    if !options.is_empty() {
                        push_error(
                            &mut errors,
                            "report.node_options: expected [] for report.arm default",
                        );
                    }
                }
            }
            FIXED_ARM => {
                let expected: Vec<String> = FIXED_NODE_OPTIONS
                    .iter()
                    .map(|option| option.to_string())
                    .collect();
                if let Some(options) = &node_options {
                    if options != &expected {
                        push_error(
                            &mut errors,
                            "report.node_options: expected [\"--heap-growing-percent=50\", \"--max-semi-space-size=8\"] for report.arm hgp50_mss8",
                        );
                    }
                }
            }
            _ => push_error(
                &mut errors,
                "report.arm: expected default or hgp50_mss8 (J12 confirmation arms)",
            ),
        }
    }
    if let Some(directory_arm) = directory_arm {
        let (expected_arm, expected_options): (&str, Vec<String>) =
            if directory_arm.starts_with('B') {
                (
                    FIXED_ARM,
                    FIXED_NODE_OPTIONS
                        .iter()
                        .map(|option| option.to_string())
                        .collect(),
                )
            } else {
                (DEFAULT_ARM, Vec::new())
            };
        if let Some(arm) = report_arm {
            if arm != expected_arm {
                push_error(
                    &mut errors,
                    format!(
                        "report.arm: expected {expected_arm} for directory policy {directory_arm}"
                    ),
                );
            }
        }
        if let Some(options) = &node_options {
            if options != &expected_options {
                push_error(
                    &mut errors,
                    format!(
                        "report.node_options: does not match directory policy {directory_arm} ({expected_arm})"
                    ),
                );
            }
        }
    }

    check_bool!(
        &mut errors,
        "report.completed",
        req_bool(root, "completed", "report", &mut errors),
        true,
    );
    check_u64!(
        &mut errors,
        "report.turns_requested",
        req_u64(root, "turns_requested", "report", &mut errors),
        EXPECTED_TURNS as u64,
    );
    check_u64!(
        &mut errors,
        "report.turns_completed",
        req_u64(root, "turns_completed", "report", &mut errors),
        EXPECTED_TURNS as u64,
    );
    check_bool!(
        &mut errors,
        "report.timed_out",
        req_bool(root, "timed_out", "report", &mut errors),
        false,
    );
    check_bool!(
        &mut errors,
        "report.partial_preserved",
        req_bool(root, "partial_preserved", "report", &mut errors),
        false,
    );
    expect_null(root, "failure", "report", &mut errors);
    expect_null(root, "failure_detail", "report", &mut errors);
    expect_null(root, "pending_incomplete_request", "report", &mut errors);

    if let Some(close) = req_obj(root, "close", "report", &mut errors) {
        check_str!(
            &mut errors,
            "report.close.method",
            req_str(close, "method", "report.close", &mut errors),
            "/exit",
        );
        check_bool!(
            &mut errors,
            "report.close.clean",
            req_bool(close, "clean", "report.close", &mut errors),
            true,
        );
        check_bool!(
            &mut errors,
            "report.close.eof_seen",
            req_bool(close, "eof_seen", "report.close", &mut errors),
            true,
        );
        check_u64!(
            &mut errors,
            "report.close.exit_status",
            req_u64(close, "exit_status", "report.close", &mut errors),
            0,
        );
        expect_null(close, "signal", "report.close", &mut errors);
    }
    if let Some(completion) = req_obj(root, "completion_checks", "report", &mut errors) {
        check_bool!(
            &mut errors,
            "report.completion_checks.ok",
            req_bool(completion, "ok", "report.completion_checks", &mut errors),
            true,
        );
        if let Some(list) = req_arr(
            completion,
            "errors",
            "report.completion_checks",
            &mut errors,
        ) {
            if !list.is_empty() {
                push_error(
                    &mut errors,
                    "report.completion_checks.errors: expected empty",
                );
            }
        }
    }

    let mut row_fields_ok = true;
    if let Some(fields) = req_arr(root, "row_fields", "report", &mut errors) {
        if fields.len() != TIMELINE_ROW_FIELDS.len() {
            row_fields_ok = false;
        } else {
            for (index, expected) in TIMELINE_ROW_FIELDS.iter().enumerate() {
                if fields[index].as_str() != Some(*expected) {
                    row_fields_ok = false;
                }
            }
        }
        if !row_fields_ok {
            push_error(
                &mut errors,
                "report.row_fields: expected J12 confirmation 22-field row schema",
            );
        }
    }

    let mut row_req_bytes: Vec<Option<u64>> = vec![None; EXPECTED_TURNS];
    let mut row_extra_count: Vec<Option<u64>> = vec![None; EXPECTED_TURNS];
    let mut row_new_requests: Vec<Option<u64>> = vec![None; EXPECTED_TURNS];
    let mut row_response_bytes: Vec<Option<u64>> = vec![None; EXPECTED_TURNS];
    let mut row_server_count: Vec<Option<u64>> = vec![None; EXPECTED_TURNS];
    if let Some(rows) = req_arr(root, "rows", "report", &mut errors) {
        if rows.len() != EXPECTED_TURNS {
            push_error(
                &mut errors,
                format!("report.rows: expected {EXPECTED_TURNS} rows"),
            );
        }
        for (index, row_value) in rows.iter().enumerate().take(EXPECTED_TURNS) {
            let path = format!("report.rows[{index}]");
            let Some(row) = row_value.as_array() else {
                push_error(&mut errors, format!("{path}: expected array"));
                continue;
            };
            if row.len() != TIMELINE_ROW_FIELDS.len() {
                push_error(
                    &mut errors,
                    format!("{path}: expected {} fields", TIMELINE_ROW_FIELDS.len()),
                );
                continue;
            }
            let turn = val_u64(&row[0], &format!("{path}[0]"), &mut errors);
            if let Some(turn) = turn {
                if turn != index as u64 {
                    push_error(
                        &mut errors,
                        format!("{path}[0]: expected turn {index}, got {turn}"),
                    );
                }
            }
            let _ = val_timestamp(&row[1], &format!("{path}[1]"), &mut errors);
            let _ = val_f64(&row[2], &format!("{path}[2]"), &mut errors);
            let _ = val_f64(&row[3], &format!("{path}[3]"), &mut errors);
            let request_marker = val_str(&row[4], &format!("{path}[4]"), &mut errors);
            let expected_request = format!("CTXMARK_{index:04}");
            if request_marker != Some(expected_request.as_str()) {
                push_error(
                    &mut errors,
                    format!("{path}[4]: expected {expected_request}"),
                );
            }
            let req_in_body = val_bool(&row[5], &format!("{path}[5]"), &mut errors);
            check_bool!(&mut errors, &format!("{path}[5]"), req_in_body, true,);
            let new_requests = val_u64(&row[6], &format!("{path}[6]"), &mut errors);
            row_new_requests[index] = new_requests;
            let _ = val_u64(&row[7], &format!("{path}[7]"), &mut errors);
            let extra_count = val_u64(&row[8], &format!("{path}[8]"), &mut errors);
            row_extra_count[index] = extra_count;
            let request_bytes = val_u64(&row[9], &format!("{path}[9]"), &mut errors);
            if request_bytes == Some(0) {
                push_error(&mut errors, format!("{path}[9]: expected positive"));
            }
            row_req_bytes[index] = request_bytes;
            let _ = val_timestamp(&row[10], &format!("{path}[10]"), &mut errors);
            let response_marker = val_str(&row[11], &format!("{path}[11]"), &mut errors);
            let response_bytes = val_u64(&row[12], &format!("{path}[12]"), &mut errors);
            if response_bytes == Some(0) {
                push_error(&mut errors, format!("{path}[12]: expected positive"));
            }
            row_response_bytes[index] = response_bytes;
            let _ = val_timestamp(&row[13], &format!("{path}[13]"), &mut errors);
            let server_count = val_u64(&row[14], &format!("{path}[14]"), &mut errors);
            row_server_count[index] = server_count;
            let visible_marker = val_str(&row[15], &format!("{path}[15]"), &mut errors);
            let visible_ok = val_bool(&row[16], &format!("{path}[16]"), &mut errors);
            let expected_end = format!("ENDREPLY{index:04}");
            if response_marker != Some(expected_end.as_str()) {
                push_error(&mut errors, format!("{path}[11]: expected {expected_end}"));
            }
            if visible_marker != Some(expected_end.as_str()) {
                push_error(&mut errors, format!("{path}[15]: expected {expected_end}"));
            }
            check_bool!(&mut errors, &format!("{path}[16]"), visible_ok, true);
            for (column, value) in row.iter().enumerate().skip(17) {
                let _ = val_u64(value, &format!("{path}[{column}]"), &mut errors);
            }
        }
    }

    let mut timeline_items: Vec<TimelineItem> = Vec::new();
    let mut timeline_parsed = true;
    if let Some(timeline) = req_arr(root, "provider_request_timeline", "report", &mut errors) {
        if timeline.len() != EXPECTED_TIMELINE_REQUESTS {
            timeline_parsed = false;
            push_error(
                &mut errors,
                format!(
                    "report.provider_request_timeline: expected {EXPECTED_TIMELINE_REQUESTS} requests (650 completions plus 1 compaction)"
                ),
            );
        }
        for (index, item_value) in timeline.iter().enumerate() {
            let path = format!("report.provider_request_timeline[{index}]");
            let Some(item) = item_value.as_object() else {
                timeline_parsed = false;
                push_error(&mut errors, format!("{path}: expected object"));
                continue;
            };
            let request_index = req_u64(item, "request_index", &path, &mut errors);
            check_u64!(
                &mut errors,
                &format!("{path}.request_index"),
                request_index,
                index as u64 + 1,
            );
            check_str!(
                &mut errors,
                &format!("{path}.kind"),
                req_str(item, "kind", &path, &mut errors),
                "messages",
            );
            check_str!(
                &mut errors,
                &format!("{path}.path"),
                req_str(item, "path", &path, &mut errors),
                "/v1/messages",
            );
            let turn = req_u64(item, "last_turn", &path, &mut errors);
            if let Some(turn) = turn {
                if turn >= EXPECTED_TURNS as u64 {
                    push_error(
                        &mut errors,
                        format!("{path}.last_turn: expected 0..{}", EXPECTED_TURNS - 1),
                    );
                }
            }
            let request_bytes = req_u64(item, "request_bytes", &path, &mut errors);
            if request_bytes == Some(0) {
                push_error(
                    &mut errors,
                    format!("{path}.request_bytes: expected positive"),
                );
            }
            let response_bytes = req_u64(item, "response_bytes", &path, &mut errors);
            if response_bytes == Some(0) {
                push_error(
                    &mut errors,
                    format!("{path}.response_bytes: expected positive"),
                );
            }
            let request_marker = req_str(item, "request_marker", &path, &mut errors);
            let response_marker = req_str(item, "response_marker", &path, &mut errors);
            if let Some(turn) = turn {
                let expected_request = format!("CTXMARK_{turn:04}");
                let expected_end = format!("ENDREPLY{turn:04}");
                if request_marker != Some(expected_request.as_str()) {
                    push_error(
                        &mut errors,
                        format!("{path}.request_marker: expected {expected_request}"),
                    );
                }
                if response_marker != Some(expected_end.as_str()) {
                    push_error(
                        &mut errors,
                        format!("{path}.response_marker: expected {expected_end}"),
                    );
                }
            }
            let request_marker_text = request_marker.unwrap_or_default().to_string();
            check_bool!(
                &mut errors,
                &format!("{path}.response_generated"),
                req_bool(item, "response_generated", &path, &mut errors),
                true,
            );
            check_bool!(
                &mut errors,
                &format!("{path}.response_delivered"),
                req_bool(item, "response_delivered", &path, &mut errors),
                true,
            );
            expect_null(item, "error", &path, &mut errors);
            let _ = val_timestamp(
                field(item, "timestamp_utc", &path, &mut errors).unwrap_or(&Value::Null),
                &format!("{path}.timestamp_utc"),
                &mut errors,
            );
            let _ = val_timestamp(
                field(item, "response_finished_utc", &path, &mut errors).unwrap_or(&Value::Null),
                &format!("{path}.response_finished_utc"),
                &mut errors,
            );
            if let Some(duration) = req_f64(item, "response_duration_s", &path, &mut errors) {
                if duration < 0.0 {
                    push_error(
                        &mut errors,
                        format!("{path}.response_duration_s: expected nonnegative"),
                    );
                }
            }
            let Some(turn) = turn else {
                timeline_parsed = false;
                continue;
            };
            let (Some(request_bytes), Some(response_bytes)) = (request_bytes, response_bytes)
            else {
                timeline_parsed = false;
                continue;
            };
            timeline_items.push(TimelineItem {
                turn,
                request_marker: request_marker_text,
                request_bytes,
                response_bytes,
            });
        }
    } else {
        timeline_parsed = false;
    }

    let mut extra_request_index = None;
    let mut extra_request_turn = None;
    let mut extra_request_bytes = None;
    if timeline_parsed && timeline_items.len() == EXPECTED_TIMELINE_REQUESTS {
        let mut by_turn: BTreeMap<u64, Vec<usize>> = BTreeMap::new();
        for (index, item) in timeline_items.iter().enumerate() {
            by_turn.entry(item.turn).or_default().push(index);
        }
        let mut extra_entries = Vec::new();
        for turn in 0..EXPECTED_TURNS as u64 {
            match by_turn.get(&turn) {
                None => push_error(
                    &mut errors,
                    format!("report.provider_request_timeline: missing completion turn {turn}"),
                ),
                Some(list) => {
                    if list.len() > 2 {
                        push_error(
                            &mut errors,
                            format!(
                                "report.provider_request_timeline: turn {turn} has more than one extra request"
                            ),
                        );
                    }
                    if list.len() > 1 {
                        extra_entries.push((turn, list[0]));
                    }
                }
            }
        }
        if by_turn.len() != EXPECTED_TURNS {
            push_error(
                &mut errors,
                "report.provider_request_timeline: expected turns 0..649 exactly",
            );
        }
        if extra_entries.len() != 1 {
            push_error(
                &mut errors,
                format!(
                    "report.provider_request_timeline: expected exactly one extra compaction request, got {}",
                    extra_entries.len()
                ),
            );
        } else {
            let (turn, index) = extra_entries[0];
            let bytes = timeline_items[index].request_bytes;
            extra_request_index = Some(index);
            extra_request_turn = Some(turn);
            extra_request_bytes = Some(bytes);

            if let Some(extra_count) = row_extra_count[turn as usize] {
                check_u64!(
                    &mut errors,
                    &format!("report.rows[{turn}][8] extra_requests_this_turn"),
                    Some(extra_count),
                    1,
                );
            }
            if let Some(new_requests) = row_new_requests[turn as usize] {
                check_u64!(
                    &mut errors,
                    &format!("report.rows[{turn}][6] new_requests"),
                    Some(new_requests),
                    2,
                );
            }
        }

        for turn in 0..EXPECTED_TURNS {
            if let Some(list) = by_turn.get(&(turn as u64)) {
                let completion_index = *list.last().unwrap_or(&turn);
                if let Some(completion) = timeline_items.get(completion_index) {
                    if let Some(Some(bytes)) = row_req_bytes.get(turn) {
                        if *bytes != completion.request_bytes {
                            push_error(
                                &mut errors,
                                format!(
                                    "report.rows[{turn}] request_bytes does not match timeline completion"
                                ),
                            );
                        }
                    }
                    if let Some(Some(bytes)) = row_response_bytes.get(turn) {
                        if *bytes != completion.response_bytes {
                            push_error(
                                &mut errors,
                                format!(
                                    "report.rows[{turn}] response_bytes does not match timeline completion"
                                ),
                            );
                        }
                    }
                    let extra_count = (list.len().saturating_sub(1)) as u64;
                    if let Some(Some(count)) = row_extra_count.get(turn) {
                        if *count != extra_count {
                            push_error(
                                &mut errors,
                                format!(
                                    "report.rows[{turn}] extra_requests_this_turn does not match timeline"
                                ),
                            );
                        }
                    }
                    if let Some(Some(count)) = row_new_requests.get(turn) {
                        if *count != 1 + extra_count {
                            push_error(
                                &mut errors,
                                format!("report.rows[{turn}] new_requests does not match timeline"),
                            );
                        }
                    }
                }
            }
        }
        let mut cumulative = 0u64;
        for (turn, list) in &by_turn {
            if *turn >= EXPECTED_TURNS as u64 || list.is_empty() {
                continue;
            }
            let extra_count = (list.len().saturating_sub(1)) as u64;
            cumulative += 1 + extra_count;
            if let Some(Some(count)) = row_server_count.get(*turn as usize) {
                if *count != cumulative {
                    push_error(
                        &mut errors,
                        format!(
                            "report.rows[{turn}] server_response_count does not match timeline"
                        ),
                    );
                }
            }
        }
    }

    check_u64!(
        &mut errors,
        "report.extra_provider_request_count",
        req_u64(root, "extra_provider_request_count", "report", &mut errors),
        1,
    );
    check_u64!(
        &mut errors,
        "report.compaction_extra_request_count",
        req_u64(
            root,
            "compaction_extra_request_count",
            "report",
            &mut errors,
        ),
        1,
    );
    check_u64!(
        &mut errors,
        "report.unaccounted_extra_provider_request_count",
        req_u64(
            root,
            "unaccounted_extra_provider_request_count",
            "report",
            &mut errors,
        ),
        0,
    );
    if let Some(compaction) = req_obj(root, "compaction", "report", &mut errors) {
        check_u64!(
            &mut errors,
            "report.compaction.compaction_extra_requests",
            req_u64(
                compaction,
                "compaction_extra_requests",
                "report.compaction",
                &mut errors,
            ),
            1,
        );
        check_u64!(
            &mut errors,
            "report.compaction.unaccounted_extra_requests",
            req_u64(
                compaction,
                "unaccounted_extra_requests",
                "report.compaction",
                &mut errors,
            ),
            0,
        );
        if let Some(event_counts) =
            req_obj(compaction, "event_counts", "report.compaction", &mut errors)
        {
            if event_counts.is_empty() {
                push_error(
                    &mut errors,
                    "report.compaction.event_counts: expected nonempty object",
                );
            }
            for (key, value) in event_counts {
                if value.as_u64().is_none() {
                    push_error(
                        &mut errors,
                        format!(
                            "report.compaction.event_counts.{key}: expected nonnegative integer"
                        ),
                    );
                }
            }
        }
    }
    if let (Some(extra_turn), Some(extra_index)) = (extra_request_turn, extra_request_index) {
        if let Some(turns) = req_arr(root, "extra_provider_request_turns", "report", &mut errors) {
            let mut found = false;
            for item in turns {
                if let Some(entry) = item.as_object() {
                    if entry.get("turn").and_then(Value::as_u64) == Some(extra_turn)
                        && entry.get("extra_count").and_then(Value::as_u64) == Some(1)
                    {
                        if let Some(requests) = entry.get("requests").and_then(Value::as_array) {
                            if let Some(request) = requests.first().and_then(Value::as_object) {
                                if request.get("request_index").and_then(Value::as_u64)
                                    == Some(extra_index as u64 + 1)
                                    && request.get("last_turn").and_then(Value::as_u64)
                                        == Some(extra_turn)
                                {
                                    found = true;
                                }
                            }
                        }
                    }
                }
            }
            if !found {
                push_error(
                    &mut errors,
                    "report.extra_provider_request_turns: does not match timeline extra compaction request",
                );
            }
        }
    }

    if errors.is_empty() {
        let (Some(extra_request_index), Some(extra_request_turn), Some(extra_request_bytes)) =
            (extra_request_index, extra_request_turn, extra_request_bytes)
        else {
            push_error(
                &mut errors,
                "report.provider_request_timeline: extra compaction request unavailable",
            );
            return Err(errors);
        };
        Ok(ReportSummary {
            timeline: timeline_items,
            extra_request_index,
            extra_request_turn,
            extra_request_bytes,
            row_count: EXPECTED_TURNS,
        })
    } else {
        // Keep the errors deterministic and bounded if a malformed report
        // produces one per row or entry.
        if errors.len() > 80 {
            errors.truncate(79);
            push_error(&mut errors, "report: additional schema errors omitted");
        }
        Err(errors)
    }
}

fn validate_context(
    value: &Value,
    arm: &str,
    report: Option<&ReportSummary>,
) -> Result<(Vec<RequestContext>, bool), Vec<String>> {
    let mut errors = Vec::new();
    let Some(root) = value.as_object() else {
        return Err(vec!["context: expected JSON object".to_string()]);
    };
    check_u64!(
        &mut errors,
        "context.schema",
        req_u64(root, "schema", "context", &mut errors),
        1,
    );
    let context_arm = req_str(root, "arm", "context", &mut errors);
    if context_arm != Some(arm) {
        push_error(
            &mut errors,
            format!("context.arm: expected directory arm {arm}"),
        );
    }
    let Some(requests_value) = req_arr(root, "requests", "context", &mut errors) else {
        return Err(errors);
    };
    let report_available = report.is_some();
    if report_available && requests_value.len() != EXPECTED_TIMELINE_REQUESTS {
        push_error(
            &mut errors,
            format!(
                "context.requests: expected {EXPECTED_TIMELINE_REQUESTS} requests, got {}",
                requests_value.len()
            ),
        );
    }
    if requests_value.len() != EXPECTED_TIMELINE_REQUESTS {
        push_error(
            &mut errors,
            format!(
                "context.requests: expected complete 650 turns plus 1 compaction = {EXPECTED_TIMELINE_REQUESTS} requests"
            ),
        );
    }
    if let Some(report) = report {
        if requests_value.len() != report.timeline.len() {
            push_error(
                &mut errors,
                "context.requests: length does not match report.provider_request_timeline",
            );
        }
    } else {
        push_error(
            &mut errors,
            "context: report timeline unavailable for length/order cross-check",
        );
    }

    let mut requests = Vec::new();
    let mut token_formula_ok = true;
    let mut total_marker_ids = 0usize;
    for (position, request_value) in requests_value.iter().enumerate() {
        let path = format!("context.requests[{position}]");
        let Some(request) = request_value.as_object() else {
            push_error(&mut errors, format!("{path}: expected object"));
            continue;
        };
        let index = req_u64(request, "index", &path, &mut errors);
        check_u64!(
            &mut errors,
            &format!("{path}.index"),
            index,
            position as u64,
        );
        let turn = req_u64(request, "turn", &path, &mut errors);
        if let Some(turn) = turn {
            if turn >= EXPECTED_TURNS as u64 {
                push_error(
                    &mut errors,
                    format!("{path}.turn: expected 0..{}", EXPECTED_TURNS - 1),
                );
            }
            if let Some(report) = report {
                if let Some(timeline_item) = report.timeline.get(position) {
                    if timeline_item.turn != turn {
                        push_error(
                            &mut errors,
                            format!("{path}.turn: does not match report timeline last_turn"),
                        );
                    }
                }
            }
        }
        let request_bytes = req_u64(request, "request_bytes", &path, &mut errors);
        if request_bytes == Some(0) {
            push_error(
                &mut errors,
                format!("{path}.request_bytes: expected positive"),
            );
        }
        if let (Some(bytes), Some(report)) = (request_bytes, report) {
            if let Some(timeline_item) = report.timeline.get(position) {
                if timeline_item.request_bytes != bytes {
                    push_error(
                        &mut errors,
                        format!("{path}.request_bytes: does not match report timeline"),
                    );
                }
            }
        }
        let input_tokens = req_u64(request, "input_tokens", &path, &mut errors);
        if let (Some(bytes), Some(tokens)) = (request_bytes, input_tokens) {
            let expected_tokens = (bytes / 4).max(1);
            if tokens != expected_tokens {
                token_formula_ok = false;
                push_error(
                    &mut errors,
                    format!(
                        "{path}.input_tokens: expected max(1, request_bytes // 4) = {expected_tokens}, got {tokens}"
                    ),
                );
            }
        } else {
            token_formula_ok = false;
        }
        let ok = req_bool(request, "ok", &path, &mut errors);
        if ok == Some(false) {
            push_error(
                &mut errors,
                format!("{path}.ok: false; missing or ambiguous observation evidence"),
            );
        }
        let messages = match req_arr(request, "messages", &path, &mut errors) {
            Some(messages) => messages,
            None => {
                continue;
            }
        };
        if messages.is_empty() {
            push_error(
                &mut errors,
                format!("{path}.messages: expected nonempty message array"),
            );
        }
        let is_extra_compaction = report
            .map(|report| report.extra_request_index == position)
            .unwrap_or(false);
        let records_current_prompt = report
            .and_then(|report| report.timeline.get(position))
            .zip(turn)
            .map(|(item, turn)| item.request_marker == format!("CTXMARK_{turn:04}"))
            .unwrap_or(false);
        let mut parsed_messages = Vec::new();
        for (message_index, message_value) in messages.iter().enumerate() {
            let message_path = format!("{path}.messages[{message_index}]");
            let Some(message) = message_value.as_object() else {
                push_error(&mut errors, format!("{message_path}: expected object"));
                continue;
            };
            let role = req_str(message, "role", &message_path, &mut errors);
            if let Some(role) = role {
                if !matches!(role, "user" | "assistant" | "other") {
                    push_error(
                        &mut errors,
                        format!("{message_path}.role: expected user, assistant or other"),
                    );
                }
            }
            let prompt_ids =
                parse_id_array(message, "prompt_ids", &message_path, turn, &mut errors);
            let reply_ids = parse_id_array(message, "reply_ids", &message_path, turn, &mut errors);
            if let (Some(role), Some(prompt_ids), Some(reply_ids)) = (role, prompt_ids, reply_ids) {
                total_marker_ids += prompt_ids.len() + reply_ids.len();
                parsed_messages.push(Message {
                    role: role.to_string(),
                    prompt_ids,
                    reply_ids,
                });
            }
        }
        if let Some(turn) = turn {
            let has_current_prompt = parsed_messages
                .iter()
                .any(|message| message.prompt_ids.contains(&turn));
            if !is_extra_compaction && records_current_prompt && !has_current_prompt {
                push_error(
                    &mut errors,
                    format!("{path}.messages: current prompt ID {turn} missing on ordinary call"),
                );
            }
        }
        if let (Some(turn), Some(request_bytes), Some(input_tokens)) =
            (turn, request_bytes, input_tokens)
        {
            requests.push(RequestContext {
                index: position,
                turn,
                request_bytes,
                input_tokens,
                messages: parsed_messages,
            });
        }
    }
    if total_marker_ids == 0 {
        errors.insert(
            0,
            "context.requests: entirely markerless timeline (no prompt_ids or reply_ids observed)"
                .to_string(),
        );
    }

    if !errors.is_empty() {
        if errors.len() > 80 {
            errors.truncate(79);
            push_error(&mut errors, "context: additional schema errors omitted");
        }
        return Err(errors);
    }
    Ok((requests, token_formula_ok))
}

fn parse_id_array(
    message: &Map<String, Value>,
    key: &str,
    path: &str,
    request_turn: Option<u64>,
    errors: &mut Vec<String>,
) -> Option<Vec<u64>> {
    let array = req_arr(message, key, path, errors)?;
    let mut ids = Vec::with_capacity(array.len());
    for (index, value) in array.iter().enumerate() {
        let item_path = format!("{path}.{key}[{index}]");
        match value.as_u64() {
            Some(id) => {
                if id >= EXPECTED_TURNS as u64 {
                    push_error(
                        errors,
                        format!(
                            "{item_path}: marker id {id} outside 0..{}",
                            EXPECTED_TURNS - 1
                        ),
                    );
                } else if let Some(turn) = request_turn {
                    if id > turn {
                        push_error(
                            errors,
                            format!("{item_path}: marker id {id} exceeds request turn {turn}"),
                        );
                    }
                }
                ids.push(id);
            }
            None => push_error(
                errors,
                format!("{item_path}: expected nonnegative integer marker id"),
            ),
        }
    }
    if ids.len() == array.len() {
        Some(ids)
    } else {
        None
    }
}

fn read_arm(root: &Path, arm: &'static str) -> ArmResult {
    let arm_dir = root.join(arm);
    let report_path = arm_dir.join("report.json");
    let context_path = arm_dir.join("context.json");
    let mut report_errors = Vec::new();
    let mut context_errors = Vec::new();

    let report_value = match fs::read_to_string(&report_path) {
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(value) => Some(value),
            Err(_) => {
                push_error(&mut report_errors, "report.json: invalid JSON");
                None
            }
        },
        Err(_) => {
            push_error(&mut report_errors, "report.json: missing or unreadable");
            None
        }
    };
    let report_result = match report_value.as_ref() {
        Some(value) => validate_report(value, Some(arm)),
        None => Err(Vec::new()),
    };
    let report_valid = report_result.is_ok();
    let report = match report_result {
        Ok(summary) => Some(summary),
        Err(errors) => {
            if !errors.is_empty() {
                report_errors.extend(errors);
            }
            None
        }
    };

    let context_value = match fs::read_to_string(&context_path) {
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(value) => Some(value),
            Err(_) => {
                push_error(&mut context_errors, "context.json: invalid JSON");
                None
            }
        },
        Err(_) => {
            push_error(&mut context_errors, "context.json: missing or unreadable");
            None
        }
    };
    let context_result = match context_value.as_ref() {
        Some(value) => validate_context(value, arm, report.as_ref()),
        None => Err(Vec::new()),
    };
    let (requests, token_formula_ok) = match context_result {
        Ok((requests, token_formula_ok)) => (Some(requests), token_formula_ok),
        Err(errors) => {
            if !errors.is_empty() {
                context_errors.extend(errors);
            }
            (None, false)
        }
    };
    let context_valid = requests.is_some();
    let mut errors = BTreeSet::new();
    for error in report_errors.iter().chain(context_errors.iter()) {
        errors.insert(error.clone());
    }
    let mut errors: Vec<String> = errors.into_iter().collect();
    if !report_valid && !errors.iter().any(|e| e.starts_with("report")) {
        errors.insert(0, "report: invalid evidence".to_string());
    }

    ArmResult {
        name: arm,
        report_valid,
        context_valid,
        report_errors,
        context_errors,
        errors,
        report,
        requests,
        token_formula_ok,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DropEvent {
    index: usize,
    from_index: usize,
    turn: u64,
    from_turn: u64,
    from_bytes: u64,
    to_bytes: u64,
    drop_bytes: u64,
}

impl DropEvent {
    fn to_json(&self) -> Value {
        json!({
            "index": self.index,
            "from_index": self.from_index,
            "turn": self.turn,
            "from_turn": self.from_turn,
            "from_bytes": self.from_bytes,
            "to_bytes": self.to_bytes,
            "drop_bytes": self.drop_bytes,
        })
    }
}

fn compute_drops(requests: &[RequestContext]) -> Vec<DropEvent> {
    let mut drops = Vec::new();
    for index in 1..requests.len() {
        let current = &requests[index];
        let previous = &requests[index - 1];
        if current.request_bytes < previous.request_bytes {
            drops.push(DropEvent {
                index,
                from_index: index - 1,
                turn: current.turn,
                from_turn: previous.turn,
                from_bytes: previous.request_bytes,
                to_bytes: current.request_bytes,
                drop_bytes: previous.request_bytes - current.request_bytes,
            });
        }
    }
    drops
}

fn arm_summary_json(result: &ArmResult) -> Value {
    let policy = result.name.chars().next().map(|c| c.to_string());
    let errors: Vec<Value> = result
        .errors
        .iter()
        .map(|error| Value::String(error.clone()))
        .collect();
    let mut output = Map::new();
    output.insert("label".to_string(), json!(result.name));
    output.insert("policy_group".to_string(), json!(policy));
    output.insert(
        "status".to_string(),
        json!(if result.errors.is_empty() {
            "valid"
        } else {
            "invalid"
        }),
    );
    output.insert(
        "evidence_valid".to_string(),
        json!(result.errors.is_empty()),
    );
    output.insert("report_valid".to_string(), json!(result.report_valid));
    output.insert("context_valid".to_string(), json!(result.context_valid));
    output.insert("errors".to_string(), Value::Array(errors));
    output.insert("report_errors".to_string(), json!(result.report_errors));
    output.insert("context_errors".to_string(), json!(result.context_errors));

    if let Some(report) = &result.report {
        output.insert(
            "timeline_request_count".to_string(),
            json!(report.timeline.len()),
        );
        output.insert("row_count".to_string(), json!(report.row_count));
        output.insert(
            "complete_650_plus_compaction".to_string(),
            json!(
                report.timeline.len() == EXPECTED_TIMELINE_REQUESTS
                    && report.row_count == EXPECTED_TURNS
            ),
        );
        output.insert(
            "extra_compaction_request".to_string(),
            json!({
                "index": report.extra_request_index,
                "turn": report.extra_request_turn,
                "request_bytes": report.extra_request_bytes,
            }),
        );
    } else {
        output.insert("timeline_request_count".to_string(), Value::Null);
        output.insert("row_count".to_string(), Value::Null);
        output.insert("complete_650_plus_compaction".to_string(), Value::Null);
        output.insert("extra_compaction_request".to_string(), Value::Null);
    }

    if let Some(requests) = &result.requests {
        let first = requests.first().map(|r| r.request_bytes);
        let last = requests.last().map(|r| r.request_bytes);
        let min = requests.iter().map(|r| r.request_bytes).min();
        let max = requests.iter().map(|r| r.request_bytes).max();
        let total: u64 = requests.iter().map(|r| r.request_bytes).sum();
        let drops = compute_drops(requests);
        let mut roles = BTreeMap::new();
        let mut messages_total = 0usize;
        let mut prompt_occurrences = 0usize;
        let mut reply_occurrences = 0usize;
        for request in requests {
            for message in &request.messages {
                *roles.entry(message.role.clone()).or_insert(0usize) += 1;
                messages_total += 1;
                prompt_occurrences += message.prompt_ids.len();
                reply_occurrences += message.reply_ids.len();
            }
        }
        output.insert("request_count".to_string(), json!(requests.len()));
        output.insert(
            "token_formula_ok".to_string(),
            json!(result.token_formula_ok),
        );
        output.insert("request_bytes_first".to_string(), json!(first));
        output.insert("request_bytes_last".to_string(), json!(last));
        output.insert("request_bytes_min".to_string(), json!(min));
        output.insert("request_bytes_max".to_string(), json!(max));
        output.insert("request_bytes_total".to_string(), json!(total));
        output.insert(
            "request_bytes_drops".to_string(),
            Value::Array(drops.iter().map(DropEvent::to_json).collect()),
        );
        output.insert("drop_count".to_string(), json!(drops.len()));
        output.insert("messages_total".to_string(), json!(messages_total));
        output.insert("role_counts".to_string(), json!(roles));
        output.insert(
            "prompt_id_occurrences".to_string(),
            json!(prompt_occurrences),
        );
        output.insert("reply_id_occurrences".to_string(), json!(reply_occurrences));
    } else {
        output.insert("request_count".to_string(), Value::Null);
        output.insert("token_formula_ok".to_string(), Value::Null);
        output.insert("request_bytes_first".to_string(), Value::Null);
        output.insert("request_bytes_last".to_string(), Value::Null);
        output.insert("request_bytes_min".to_string(), Value::Null);
        output.insert("request_bytes_max".to_string(), Value::Null);
        output.insert("request_bytes_total".to_string(), Value::Null);
        output.insert("request_bytes_drops".to_string(), Value::Null);
        output.insert("drop_count".to_string(), Value::Null);
        output.insert("messages_total".to_string(), Value::Null);
        output.insert("role_counts".to_string(), Value::Null);
        output.insert("prompt_id_occurrences".to_string(), Value::Null);
        output.insert("reply_id_occurrences".to_string(), Value::Null);
    }
    Value::Object(output)
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum MarkerKind {
    Prompt,
    Reply,
}

impl MarkerKind {
    fn as_str(&self) -> &'static str {
        match self {
            MarkerKind::Prompt => "prompt",
            MarkerKind::Reply => "reply",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct MarkerKey {
    kind: MarkerKind,
    id: u64,
}

impl MarkerKey {
    fn to_json(&self) -> Value {
        json!({"kind": self.kind.as_str(), "id": self.id})
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct MarkerToken {
    kind: MarkerKind,
    id: u64,
}

impl MarkerToken {
    fn to_json(&self) -> Value {
        json!({"kind": self.kind.as_str(), "id": self.id})
    }
}

fn marker_counts(messages: &[Message]) -> BTreeMap<MarkerKey, usize> {
    let mut counts = BTreeMap::new();
    for message in messages {
        for id in &message.prompt_ids {
            *counts
                .entry(MarkerKey {
                    kind: MarkerKind::Prompt,
                    id: *id,
                })
                .or_insert(0usize) += 1;
        }
        for id in &message.reply_ids {
            *counts
                .entry(MarkerKey {
                    kind: MarkerKind::Reply,
                    id: *id,
                })
                .or_insert(0usize) += 1;
        }
    }
    counts
}

fn marker_tokens(messages: &[Message]) -> Vec<MarkerToken> {
    let mut tokens = Vec::new();
    for message in messages {
        for id in &message.prompt_ids {
            tokens.push(MarkerToken {
                kind: MarkerKind::Prompt,
                id: *id,
            });
        }
        for id in &message.reply_ids {
            tokens.push(MarkerToken {
                kind: MarkerKind::Reply,
                id: *id,
            });
        }
    }
    tokens
}

fn message_signature(message: &Message) -> String {
    format!(
        "{}|{:?}|{:?}",
        message.role, message.prompt_ids, message.reply_ids
    )
}

fn message_multiset(messages: &[Message]) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for message in messages {
        *counts.entry(message_signature(message)).or_insert(0usize) += 1;
    }
    counts
}

fn message_to_json(message: &Message) -> Value {
    json!({
        "role": message.role,
        "prompt_ids": message.prompt_ids,
        "reply_ids": message.reply_ids,
    })
}

#[derive(Clone, Debug)]
struct IdCount {
    key: MarkerKey,
    left_count: usize,
    right_count: usize,
}

impl IdCount {
    fn to_json(&self) -> Value {
        json!({
            "kind": self.key.kind.as_str(),
            "id": self.key.id,
            "left_count": self.left_count,
            "right_count": self.right_count,
        })
    }
}

#[derive(Clone, Debug)]
struct RequestMessageDiff {
    equal: bool,
    left_len: usize,
    right_len: usize,
    roles_equal: bool,
    first_role_difference: Option<Value>,
    marker_membership_equal: bool,
    marker_order_equal: bool,
    message_multiset_equal: bool,
    order_only: bool,
    marker_order_only: bool,
    first_message_difference: Option<Value>,
    first_token_difference: Option<Value>,
    only_in_left: Vec<IdCount>,
    only_in_right: Vec<IdCount>,
    count_differences: Vec<IdCount>,
    ambiguous_repeated_ids: Vec<MarkerKey>,
    ambiguous: bool,
}

impl RequestMessageDiff {
    fn to_json(&self) -> Value {
        json!({
            "equal": self.equal,
            "left_message_count": self.left_len,
            "right_message_count": self.right_len,
            "roles_equal": self.roles_equal,
            "first_role_difference": self.first_role_difference,
            "marker_membership_equal": self.marker_membership_equal,
            "marker_order_equal": self.marker_order_equal,
            "message_multiset_equal": self.message_multiset_equal,
            "order_only": self.order_only,
            "marker_order_only": self.marker_order_only,
            "first_message_difference": self.first_message_difference,
            "first_token_difference": self.first_token_difference,
            "only_in_left": self.only_in_left.iter().map(IdCount::to_json).collect::<Vec<_>>(),
            "only_in_right": self.only_in_right.iter().map(IdCount::to_json).collect::<Vec<_>>(),
            "count_differences": self.count_differences.iter().map(IdCount::to_json).collect::<Vec<_>>(),
            "ambiguous_repeated_ids": self.ambiguous_repeated_ids.iter().map(MarkerKey::to_json).collect::<Vec<_>>(),
            "ambiguous": self.ambiguous,
        })
    }
}

fn compare_messages(left: &[Message], right: &[Message]) -> RequestMessageDiff {
    let equal = left == right;
    let left_roles: Vec<&str> = left.iter().map(|m| m.role.as_str()).collect();
    let right_roles: Vec<&str> = right.iter().map(|m| m.role.as_str()).collect();
    let roles_equal = left_roles == right_roles;
    let mut first_role_difference = None;
    if !roles_equal {
        let min_len = left.len().min(right.len());
        for position in 0..min_len {
            if left[position].role != right[position].role {
                first_role_difference = Some(json!({
                    "message_position": position,
                    "left_role": left[position].role,
                    "right_role": right[position].role,
                }));
                break;
            }
        }
        if first_role_difference.is_none() {
            first_role_difference = Some(json!({
                "message_position": min_len,
                "left_role": left.get(min_len).map(|m| m.role.clone()),
                "right_role": right.get(min_len).map(|m| m.role.clone()),
            }));
        }
    }

    let mut first_message_difference = None;
    if !equal {
        let min_len = left.len().min(right.len());
        for position in 0..min_len {
            if left[position] != right[position] {
                first_message_difference = Some(json!({
                    "message_position": position,
                    "left": message_to_json(&left[position]),
                    "right": message_to_json(&right[position]),
                }));
                break;
            }
        }
        if first_message_difference.is_none() {
            first_message_difference = Some(json!({
                "message_position": min_len,
                "left": left.get(min_len).map(message_to_json),
                "right": right.get(min_len).map(message_to_json),
            }));
        }
    }

    let left_counts = marker_counts(left);
    let right_counts = marker_counts(right);
    let all_keys: BTreeSet<MarkerKey> = left_counts
        .keys()
        .chain(right_counts.keys())
        .cloned()
        .collect();
    let mut only_in_left = Vec::new();
    let mut only_in_right = Vec::new();
    let mut count_differences = Vec::new();
    let mut ambiguous_repeated = BTreeSet::new();
    for key in all_keys {
        let left_count = left_counts.get(&key).copied().unwrap_or(0);
        let right_count = right_counts.get(&key).copied().unwrap_or(0);
        if left_count == right_count {
            continue;
        }
        if left_count > 0 && right_count == 0 {
            only_in_left.push(IdCount {
                key,
                left_count,
                right_count,
            });
        } else if left_count == 0 && right_count > 0 {
            only_in_right.push(IdCount {
                key,
                left_count,
                right_count,
            });
        } else {
            if left_count > 1 || right_count > 1 {
                ambiguous_repeated.insert(key.clone());
            }
            count_differences.push(IdCount {
                key,
                left_count,
                right_count,
            });
        }
    }
    let marker_membership_equal =
        only_in_left.is_empty() && only_in_right.is_empty() && count_differences.is_empty();

    let left_tokens = marker_tokens(left);
    let right_tokens = marker_tokens(right);
    let marker_order_equal = left_tokens == right_tokens;
    let mut first_token_difference = None;
    if !marker_order_equal {
        let min_len = left_tokens.len().min(right_tokens.len());
        for position in 0..min_len {
            if left_tokens[position] != right_tokens[position] {
                first_token_difference = Some(json!({
                    "token_position": position,
                    "left": left_tokens[position].to_json(),
                    "right": right_tokens[position].to_json(),
                }));
                break;
            }
        }
        if first_token_difference.is_none() {
            first_token_difference = Some(json!({
                "token_position": min_len,
                "left": left_tokens.get(min_len).map(MarkerToken::to_json),
                "right": right_tokens.get(min_len).map(MarkerToken::to_json),
            }));
        }
        let repeated_exists = left_counts
            .values()
            .chain(right_counts.values())
            .any(|count| *count > 1);
        if repeated_exists {
            for (key, count) in left_counts.iter().chain(right_counts.iter()) {
                if *count > 1 {
                    ambiguous_repeated.insert(key.clone());
                }
            }
        }
    }
    let ambiguous_repeated_ids: Vec<MarkerKey> = ambiguous_repeated.into_iter().collect();
    let ambiguous = !ambiguous_repeated_ids.is_empty();

    let message_multiset_equal = message_multiset(left) == message_multiset(right);
    let marker_order_only = !marker_order_equal && marker_membership_equal && roles_equal;
    let order_only = !equal && (message_multiset_equal || marker_order_only);

    RequestMessageDiff {
        equal,
        left_len: left.len(),
        right_len: right.len(),
        roles_equal,
        first_role_difference,
        marker_membership_equal,
        marker_order_equal,
        message_multiset_equal,
        order_only,
        marker_order_only,
        first_message_difference,
        first_token_difference,
        only_in_left,
        only_in_right,
        count_differences,
        ambiguous_repeated_ids,
        ambiguous,
    }
}

#[derive(Default, Clone)]
struct IdAggregate {
    left_counts: BTreeSet<usize>,
    right_counts: BTreeSet<usize>,
    first_request_index: usize,
    first_turn: u64,
    request_count: usize,
}

impl IdAggregate {
    fn to_json(&self, key: &MarkerKey) -> Value {
        json!({
            "kind": key.kind.as_str(),
            "id": key.id,
            "left_counts_seen": self.left_counts.iter().copied().collect::<Vec<_>>(),
            "right_counts_seen": self.right_counts.iter().copied().collect::<Vec<_>>(),
            "first_request_index": self.first_request_index,
            "first_turn": self.first_turn,
            "requests_with_difference": self.request_count,
        })
    }
}

#[derive(Default)]
struct PairMessageAggregate {
    differing_requests: usize,
    first_index: Option<usize>,
    first_turn: Option<u64>,
    first_detail: Option<Value>,
    only_in_left: BTreeMap<MarkerKey, IdAggregate>,
    only_in_right: BTreeMap<MarkerKey, IdAggregate>,
    count_differences: BTreeMap<MarkerKey, IdAggregate>,
    ambiguous_repeated: BTreeMap<MarkerKey, IdAggregate>,
    role_difference_requests: usize,
    first_role_difference: Option<Value>,
    order_difference_requests: usize,
    message_order_only_requests: usize,
    marker_order_only_requests: usize,
    first_order_difference: Option<Value>,
    message_count_difference_requests: usize,
    first_message_count_difference: Option<Value>,
}

fn update_id_aggregate(
    map: &mut BTreeMap<MarkerKey, IdAggregate>,
    key: MarkerKey,
    left_count: usize,
    right_count: usize,
    request_index: usize,
    turn: u64,
) {
    let entry = map.entry(key).or_insert_with(|| IdAggregate {
        first_request_index: request_index,
        first_turn: turn,
        ..Default::default()
    });
    entry.left_counts.insert(left_count);
    entry.right_counts.insert(right_count);
    entry.request_count += 1;
}

fn record_message_diff(
    agg: &mut PairMessageAggregate,
    request_index: usize,
    turn: u64,
    left: &RequestContext,
    right: &RequestContext,
    diff: &RequestMessageDiff,
) {
    if diff.equal {
        return;
    }
    agg.differing_requests += 1;
    if agg.first_detail.is_none() {
        agg.first_index = Some(request_index);
        agg.first_turn = Some(turn);
        agg.first_detail = Some(json!({
            "request_index": request_index,
            "turn": turn,
            "left_request_bytes": left.request_bytes,
            "right_request_bytes": right.request_bytes,
            "request_bytes_delta": right.request_bytes as i64 - left.request_bytes as i64,
            "message_diff": diff.to_json(),
        }));
    }
    for item in &diff.only_in_left {
        update_id_aggregate(
            &mut agg.only_in_left,
            item.key.clone(),
            item.left_count,
            item.right_count,
            request_index,
            turn,
        );
    }
    for item in &diff.only_in_right {
        update_id_aggregate(
            &mut agg.only_in_right,
            item.key.clone(),
            item.left_count,
            item.right_count,
            request_index,
            turn,
        );
    }
    for item in &diff.count_differences {
        update_id_aggregate(
            &mut agg.count_differences,
            item.key.clone(),
            item.left_count,
            item.right_count,
            request_index,
            turn,
        );
    }
    for key in &diff.ambiguous_repeated_ids {
        let left_count = marker_counts(&left.messages).get(key).copied().unwrap_or(0);
        let right_count = marker_counts(&right.messages)
            .get(key)
            .copied()
            .unwrap_or(0);
        update_id_aggregate(
            &mut agg.ambiguous_repeated,
            key.clone(),
            left_count,
            right_count,
            request_index,
            turn,
        );
    }
    if !diff.roles_equal {
        agg.role_difference_requests += 1;
        if agg.first_role_difference.is_none() {
            agg.first_role_difference = Some(json!({
                "request_index": request_index,
                "turn": turn,
                "detail": diff.first_role_difference,
            }));
        }
    }
    if diff.order_only || diff.marker_order_only {
        agg.order_difference_requests += 1;
        if diff.order_only {
            agg.message_order_only_requests += 1;
        }
        if diff.marker_order_only {
            agg.marker_order_only_requests += 1;
        }
        if agg.first_order_difference.is_none() {
            agg.first_order_difference = Some(json!({
                "request_index": request_index,
                "turn": turn,
                "message_order_only": diff.order_only,
                "marker_order_only": diff.marker_order_only,
                "first_message_difference": diff.first_message_difference,
                "first_token_difference": diff.first_token_difference,
            }));
        }
    }
    if diff.left_len != diff.right_len {
        agg.message_count_difference_requests += 1;
        if agg.first_message_count_difference.is_none() {
            agg.first_message_count_difference = Some(json!({
                "request_index": request_index,
                "turn": turn,
                "left_message_count": diff.left_len,
                "right_message_count": diff.right_len,
            }));
        }
    }
}

fn id_map_to_json(map: &BTreeMap<MarkerKey, IdAggregate>) -> Value {
    Value::Array(map.iter().map(|(key, value)| value.to_json(key)).collect())
}

fn request_length_delta_object(left: &RequestContext, right: &RequestContext) -> Value {
    json!({
        "index": left.index,
        "turn": left.turn,
        "right_turn": right.turn,
        "left_request_bytes": left.request_bytes,
        "right_request_bytes": right.request_bytes,
        "delta": right.request_bytes as i64 - left.request_bytes as i64,
        "left_input_tokens": left.input_tokens,
        "right_input_tokens": right.input_tokens,
        "input_tokens_delta": right.input_tokens as i64 - left.input_tokens as i64,
    })
}

fn analyze_pair(left_arm: &ArmResult, right_arm: &ArmResult) -> Value {
    let left_name = left_arm.name;
    let right_name = right_arm.name;
    let pair_label = format!("{left_name}-{right_name}");
    let left_policy = left_name.chars().next().map(|c| c.to_string());
    let right_policy = right_name.chars().next().map(|c| c.to_string());
    let policy_relation = if left_policy == right_policy {
        "within_policy"
    } else {
        "across_policy"
    };
    let (Some(left_requests), Some(right_requests)) = (&left_arm.requests, &right_arm.requests)
    else {
        return json!({
            "pair": pair_label,
            "left": left_name,
            "right": right_name,
            "left_policy": left_policy,
            "right_policy": right_policy,
            "policy_relation": policy_relation,
            "status": "invalid",
            "evidence_valid": false,
            "errors": {
                "left": left_arm.errors,
                "right": right_arm.errors,
            },
            "identical": Value::Null,
            "first_divergence": Value::Null,
            "divergence_ranges": Value::Null,
            "reconvergence": Value::Null,
            "causal_claim": false,
        });
    };
    if left_requests.len() != right_requests.len() {
        return json!({
            "pair": pair_label,
            "left": left_name,
            "right": right_name,
            "left_policy": left_policy,
            "right_policy": right_policy,
            "policy_relation": policy_relation,
            "status": "invalid",
            "evidence_valid": false,
            "errors": ["request stream lengths differ"],
            "identical": Value::Null,
            "first_divergence": Value::Null,
            "divergence_ranges": Value::Null,
            "reconvergence": Value::Null,
            "causal_claim": false,
        });
    }

    let count = left_requests.len();
    let mut equal_flags = Vec::with_capacity(count);
    let mut messages_equal_flags = Vec::with_capacity(count);
    let mut bytes_equal_flags = Vec::with_capacity(count);
    let mut message_agg = PairMessageAggregate::default();

    let mut first_divergence: Option<Value> = None;
    let mut first_length_divergence: Option<Value> = None;
    let mut first_marker_divergence: Option<Value> = None;
    let mut first_marker_index: Option<usize> = None;
    let mut first_length_index: Option<usize> = None;
    let mut first_any_index: Option<usize> = None;

    let mut bytes_equal_count = 0usize;
    let mut bytes_differing_count = 0usize;
    let mut input_tokens_equal_count = 0usize;
    let mut input_tokens_differing_count = 0usize;
    let mut delta_min: Option<i64> = None;
    let mut delta_max: Option<i64> = None;
    let mut max_abs_delta: i64 = 0;
    let mut first_byte_differing: Option<(usize, u64)> = None;
    let mut last_byte_differing: Option<(usize, u64)> = None;

    struct RangeBuilder {
        start_index: usize,
        end_index: usize,
        start_turn: u64,
        end_turn: u64,
        left_start: u64,
        right_start: u64,
        left_end: u64,
        right_end: u64,
        delta_min: i64,
        delta_max: i64,
        max_abs_delta: i64,
        reasons: BTreeMap<&'static str, usize>,
        messages_differ_count: usize,
        role_difference_count: usize,
        marker_id_difference_count: usize,
        order_difference_count: usize,
    }
    let mut ranges: Vec<RangeBuilder> = Vec::new();

    for index in 0..count {
        let left = &left_requests[index];
        let right = &right_requests[index];
        let turn_equal = left.turn == right.turn;
        let bytes_equal = left.request_bytes == right.request_bytes;
        let tokens_equal = left.input_tokens == right.input_tokens;
        let message_diff = compare_messages(&left.messages, &right.messages);
        let state_equal = turn_equal && bytes_equal && tokens_equal && message_diff.equal;
        equal_flags.push(state_equal);
        messages_equal_flags.push(message_diff.equal);
        bytes_equal_flags.push(bytes_equal);

        if bytes_equal {
            bytes_equal_count += 1;
        } else {
            bytes_differing_count += 1;
            let delta = right.request_bytes as i64 - left.request_bytes as i64;
            delta_min = Some(delta_min.map_or(delta, |v| v.min(delta)));
            delta_max = Some(delta_max.map_or(delta, |v| v.max(delta)));
            max_abs_delta = max_abs_delta.max(delta.abs());
            if first_byte_differing.is_none() {
                first_byte_differing = Some((index, left.turn));
            }
            last_byte_differing = Some((index, left.turn));
            if first_length_index.is_none() {
                first_length_index = Some(index);
            }
            if first_length_divergence.is_none() {
                let mut detail = request_length_delta_object(left, right);
                if let Some(obj) = detail.as_object_mut() {
                    obj.insert("turn_equal".to_string(), json!(turn_equal));
                    obj.insert("messages_equal".to_string(), json!(message_diff.equal));
                }
                first_length_divergence = Some(detail);
            }
        }
        if tokens_equal {
            input_tokens_equal_count += 1;
        } else {
            input_tokens_differing_count += 1;
            if first_length_index.is_none() {
                first_length_index = Some(index);
            }
            if first_length_divergence.is_none() {
                let mut detail = request_length_delta_object(left, right);
                if let Some(obj) = detail.as_object_mut() {
                    obj.insert("turn_equal".to_string(), json!(turn_equal));
                    obj.insert("messages_equal".to_string(), json!(message_diff.equal));
                }
                first_length_divergence = Some(detail);
            }
        }
        if !message_diff.equal {
            if first_marker_index.is_none() {
                first_marker_index = Some(index);
            }
            if first_marker_divergence.is_none() {
                first_marker_divergence = Some(json!({
                    "request_index": index,
                    "turn": left.turn,
                    "right_turn": right.turn,
                    "message_diff": message_diff.to_json(),
                }));
            }
            record_message_diff(
                &mut message_agg,
                index,
                left.turn,
                left,
                right,
                &message_diff,
            );
        }

        if !state_equal {
            if first_any_index.is_none() {
                first_any_index = Some(index);
            }
            if first_divergence.is_none() {
                let mut reasons = Vec::new();
                if !turn_equal {
                    reasons.push("turn");
                }
                if !bytes_equal {
                    reasons.push("request_bytes");
                }
                if !tokens_equal {
                    reasons.push("input_tokens");
                }
                if !message_diff.equal {
                    reasons.push("messages");
                    if !message_diff.roles_equal {
                        reasons.push("roles");
                    }
                    if !message_diff.marker_membership_equal {
                        reasons.push("marker_ids");
                    }
                    if !message_diff.marker_order_equal {
                        reasons.push("marker_order");
                    }
                    if message_diff.order_only {
                        reasons.push("order_only");
                    }
                    if message_diff.ambiguous {
                        reasons.push("ambiguous_repeated_ids");
                    }
                }
                first_divergence = Some(json!({
                    "request_index": index,
                    "turn": left.turn,
                    "right_turn": right.turn,
                    "reasons": reasons,
                    "turn_equal": turn_equal,
                    "request_bytes_equal": bytes_equal,
                    "input_tokens_equal": tokens_equal,
                    "messages_equal": message_diff.equal,
                    "left_request_bytes": left.request_bytes,
                    "right_request_bytes": right.request_bytes,
                    "request_bytes_delta": right.request_bytes as i64 - left.request_bytes as i64,
                    "left_input_tokens": left.input_tokens,
                    "right_input_tokens": right.input_tokens,
                    "message_diff": if message_diff.equal {
                        Value::Null
                    } else {
                        message_diff.to_json()
                    },
                }));
            }

            let delta = right.request_bytes as i64 - left.request_bytes as i64;
            let extend = ranges
                .last()
                .map(|range| range.end_index + 1 == index)
                .unwrap_or(false);
            if extend {
                let range = ranges.last_mut().unwrap();
                range.end_index = index;
                range.end_turn = left.turn;
                range.left_end = left.request_bytes;
                range.right_end = right.request_bytes;
                range.delta_min = range.delta_min.min(delta);
                range.delta_max = range.delta_max.max(delta);
                range.max_abs_delta = range.max_abs_delta.max(delta.abs());
                if !turn_equal {
                    *range.reasons.entry("turn").or_insert(0) += 1;
                }
                if !bytes_equal {
                    *range.reasons.entry("request_bytes").or_insert(0) += 1;
                }
                if !tokens_equal {
                    *range.reasons.entry("input_tokens").or_insert(0) += 1;
                }
                if !message_diff.equal {
                    *range.reasons.entry("messages").or_insert(0) += 1;
                    range.messages_differ_count += 1;
                    if !message_diff.roles_equal {
                        *range.reasons.entry("roles").or_insert(0) += 1;
                        range.role_difference_count += 1;
                    }
                    if !message_diff.marker_membership_equal {
                        *range.reasons.entry("marker_ids").or_insert(0) += 1;
                        range.marker_id_difference_count += 1;
                    }
                    if !message_diff.marker_order_equal || message_diff.order_only {
                        *range.reasons.entry("order").or_insert(0) += 1;
                        range.order_difference_count += 1;
                    }
                }
            } else {
                let mut reasons = BTreeMap::new();
                if !turn_equal {
                    reasons.insert("turn", 1usize);
                }
                if !bytes_equal {
                    reasons.insert("request_bytes", 1usize);
                }
                if !tokens_equal {
                    reasons.insert("input_tokens", 1usize);
                }
                let mut messages_differ_count = 0;
                let mut role_difference_count = 0;
                let mut marker_id_difference_count = 0;
                let mut order_difference_count = 0;
                if !message_diff.equal {
                    reasons.insert("messages", 1usize);
                    messages_differ_count = 1;
                    if !message_diff.roles_equal {
                        reasons.insert("roles", 1usize);
                        role_difference_count = 1;
                    }
                    if !message_diff.marker_membership_equal {
                        reasons.insert("marker_ids", 1usize);
                        marker_id_difference_count = 1;
                    }
                    if !message_diff.marker_order_equal || message_diff.order_only {
                        reasons.insert("order", 1usize);
                        order_difference_count = 1;
                    }
                }
                ranges.push(RangeBuilder {
                    start_index: index,
                    end_index: index,
                    start_turn: left.turn,
                    end_turn: left.turn,
                    left_start: left.request_bytes,
                    right_start: right.request_bytes,
                    left_end: left.request_bytes,
                    right_end: right.request_bytes,
                    delta_min: delta,
                    delta_max: delta,
                    max_abs_delta: delta.abs(),
                    reasons,
                    messages_differ_count,
                    role_difference_count,
                    marker_id_difference_count,
                    order_difference_count,
                });
            }
        }
    }

    let ranges_json: Vec<Value> = ranges
        .iter()
        .map(|range| {
            let next_index = range.end_index + 1;
            let reconverged_next = next_index < count && equal_flags[next_index];
            json!({
                "start_index": range.start_index,
                "end_index": range.end_index,
                "start_turn": range.start_turn,
                "end_turn": range.end_turn,
                "request_count": range.end_index - range.start_index + 1,
                "reasons": range.reasons,
                "messages_differing_requests": range.messages_differ_count,
                "role_difference_requests": range.role_difference_count,
                "marker_id_difference_requests": range.marker_id_difference_count,
                "order_difference_requests": range.order_difference_count,
                "request_bytes": {
                    "left_start": range.left_start,
                    "right_start": range.right_start,
                    "left_end": range.left_end,
                    "right_end": range.right_end,
                    "delta_min": range.delta_min,
                    "delta_max": range.delta_max,
                    "max_abs_delta": range.max_abs_delta,
                },
                "reconverged_at_next_index": if reconverged_next { json!(next_index) } else { Value::Null },
                "reconverged_at_next_turn": if reconverged_next { json!(left_requests[next_index].turn) } else { Value::Null },
            })
        })
        .collect();

    let first_full_reconvergence = first_any_index.and_then(|first| {
        (first + 1..count)
            .find(|index| equal_flags[*index])
            .map(|index| json!({"request_index": index, "turn": left_requests[index].turn}))
    });
    let first_message_reconvergence = first_marker_index.and_then(|first| {
        (first + 1..count)
            .find(|index| messages_equal_flags[*index])
            .map(|index| json!({"request_index": index, "turn": left_requests[index].turn}))
    });
    let first_length_reconvergence = first_length_index.and_then(|first| {
        (first + 1..count)
            .find(|index| bytes_equal_flags[*index])
            .map(|index| json!({"request_index": index, "turn": left_requests[index].turn}))
    });
    let last_divergence = (0..count)
        .rev()
        .find(|index| !equal_flags[*index])
        .map(|index| json!({"request_index": index, "turn": left_requests[index].turn}));
    let final_equal = equal_flags.last().copied().unwrap_or(true);
    let final_messages_equal = messages_equal_flags.last().copied().unwrap_or(true);
    let final_bytes_equal = bytes_equal_flags.last().copied().unwrap_or(true);

    // Drop timing comparison using context/report request-byte series.
    let left_drops = compute_drops(left_requests);
    let right_drops = compute_drops(right_requests);
    let mut ordinal_comparisons = Vec::new();
    let mut timing_shifted = Vec::new();
    let mut size_or_baseline_differences = Vec::new();
    let mut first_drop_difference: Option<Value> = None;
    let max_drop_count = left_drops.len().max(right_drops.len());
    for ordinal in 0..max_drop_count {
        let left_event = left_drops.get(ordinal);
        let right_event = right_drops.get(ordinal);
        let (kind, equal) = match (left_event, right_event) {
            (Some(left), Some(right)) => {
                if left == right {
                    ("equal", true)
                } else if left.drop_bytes == right.drop_bytes
                    && (left.index != right.index || left.turn != right.turn)
                {
                    ("timing_shift", false)
                } else if left.drop_bytes == right.drop_bytes {
                    ("same_timing_changed_baseline_bytes", false)
                } else {
                    ("size_change", false)
                }
            }
            (Some(_), None) => ("only_in_left", false),
            (None, Some(_)) => ("only_in_right", false),
            (None, None) => ("equal", true),
        };
        let comparison = json!({
            "ordinal": ordinal,
            "kind": kind,
            "equal": equal,
            "drop_bytes_equal": match (left_event, right_event) {
                (Some(left), Some(right)) => left.drop_bytes == right.drop_bytes,
                _ => false,
            },
            "timing_equal": match (left_event, right_event) {
                (Some(left), Some(right)) => left.index == right.index && left.turn == right.turn && left.from_turn == right.from_turn,
                _ => false,
            },
            "baseline_bytes_equal": match (left_event, right_event) {
                (Some(left), Some(right)) => left.from_bytes == right.from_bytes && left.to_bytes == right.to_bytes,
                _ => false,
            },
            "left": left_event.map(DropEvent::to_json),
            "right": right_event.map(DropEvent::to_json),
        });
        ordinal_comparisons.push(comparison);
        if !equal {
            if first_drop_difference.is_none() {
                first_drop_difference = Some(json!({
                    "ordinal": ordinal,
                    "kind": kind,
                    "left": left_event.map(DropEvent::to_json),
                    "right": right_event.map(DropEvent::to_json),
                }));
            }
            if kind == "timing_shift" {
                if let (Some(left), Some(right)) = (left_event, right_event) {
                    timing_shifted.push(json!({
                        "ordinal": ordinal,
                        "drop_bytes": left.drop_bytes,
                        "left": left.to_json(),
                        "right": right.to_json(),
                        "right_minus_left_index": right.index as i64 - left.index as i64,
                        "right_minus_left_turn": right.turn as i64 - left.turn as i64,
                        "baseline_bytes_equal": left.from_bytes == right.from_bytes && left.to_bytes == right.to_bytes,
                    }));
                }
            } else {
                size_or_baseline_differences.push(json!({
                    "ordinal": ordinal,
                    "kind": kind,
                    "left": left_event.map(DropEvent::to_json),
                    "right": right_event.map(DropEvent::to_json),
                }));
            }
        }
    }
    let drop_timing = json!({
        "left_drop_count": left_drops.len(),
        "right_drop_count": right_drops.len(),
        "drop_counts_equal": left_drops.len() == right_drops.len(),
        "drop_events_equal": left_drops == right_drops,
        "first_difference": first_drop_difference,
        "ordinal_comparisons": ordinal_comparisons,
        "timing_shifted_drops": timing_shifted,
        "size_or_baseline_differences": size_or_baseline_differences,
        "left_drop_turns": left_drops.iter().map(|d| d.turn).collect::<Vec<_>>(),
        "right_drop_turns": right_drops.iter().map(|d| d.turn).collect::<Vec<_>>(),
        "left_drop_indices": left_drops.iter().map(|d| d.index).collect::<Vec<_>>(),
        "right_drop_indices": right_drops.iter().map(|d| d.index).collect::<Vec<_>>(),
        "left_drop_bytes": left_drops.iter().map(|d| d.drop_bytes).collect::<Vec<_>>(),
        "right_drop_bytes": right_drops.iter().map(|d| d.drop_bytes).collect::<Vec<_>>(),
    });

    let messages_json = json!({
        "identical": message_agg.differing_requests == 0,
        "differing_request_count": message_agg.differing_requests,
        "first_differing_request_index": message_agg.first_index,
        "first_differing_turn": message_agg.first_turn,
        "first_request_diff": message_agg.first_detail,
        "aggregate": {
            "only_in_left": id_map_to_json(&message_agg.only_in_left),
            "only_in_right": id_map_to_json(&message_agg.only_in_right),
            "count_differences": id_map_to_json(&message_agg.count_differences),
            "ambiguous_repeated": id_map_to_json(&message_agg.ambiguous_repeated),
            "role_difference_requests": message_agg.role_difference_requests,
            "first_role_difference": message_agg.first_role_difference,
            "order_difference_requests": message_agg.order_difference_requests,
            "message_order_only_requests": message_agg.message_order_only_requests,
            "marker_order_only_requests": message_agg.marker_order_only_requests,
            "first_order_difference": message_agg.first_order_difference,
            "message_count_difference_requests": message_agg.message_count_difference_requests,
            "first_message_count_difference": message_agg.first_message_count_difference,
            "ambiguity_definition": "absence is a marker kind/id with count zero on one side; count differences where either side repeats an id, and order differences with repeated ids, are reported as ambiguous",
        },
        "order_primary_note": "ordered message sequence (role, prompt_ids, reply_ids) is compared first; order-only differences are distinguished from absent ids and role changes",
    });

    let identical = first_any_index.is_none();
    json!({
        "pair": pair_label,
        "left": left_name,
        "right": right_name,
        "left_policy": left_policy,
        "right_policy": right_policy,
        "policy_relation": policy_relation,
        "status": "valid",
        "evidence_valid": true,
        "errors": [],
        "identical": identical,
        "first_divergence": first_divergence,
        "first_length_divergence": first_length_divergence,
        "first_marker_divergence": first_marker_divergence,
        "divergence_ranges": ranges_json,
        "reconvergence": {
            "first_full_reconvergence": first_full_reconvergence,
            "first_message_reconvergence": first_message_reconvergence,
            "first_length_reconvergence": first_length_reconvergence,
            "last_divergence": last_divergence,
            "final_requests_equal": final_equal,
            "final_messages_equal": final_messages_equal,
            "final_request_bytes_equal": final_bytes_equal,
            "reconverged_after_first_divergence": first_any_index
                .map(|_| first_full_reconvergence.is_some())
                .unwrap_or(true),
        },
        "request_lengths": {
            "total_requests": count,
            "equal_request_count": bytes_equal_count,
            "differing_request_count": bytes_differing_count,
            "request_bytes_identical": bytes_differing_count == 0,
            "input_tokens_equal_count": input_tokens_equal_count,
            "input_tokens_differing_count": input_tokens_differing_count,
            "input_tokens_identical": input_tokens_differing_count == 0,
            "delta_min": delta_min,
            "delta_max": delta_max,
            "max_abs_delta": max_abs_delta,
            "first_differing": first_byte_differing.map(|(index, turn)| json!({"request_index": index, "turn": turn})),
            "last_differing": last_byte_differing.map(|(index, turn)| json!({"request_index": index, "turn": turn})),
        },
        "messages": messages_json,
        "drop_timing": drop_timing,
        "causal_claim": false,
        "causal_claims": false,
        "note": "Descriptive comparison only; divergences, drops and reconvergence do not establish causation.",
    })
}

/// Analyze the expected `A1`, `B1`, `B2`, `A2` directories under `root`.
pub fn analyze_directory(root: &Path) -> Value {
    let mut results: BTreeMap<&'static str, ArmResult> = BTreeMap::new();
    for arm in ARMS {
        results.insert(arm, read_arm(root, arm));
    }

    let mut arms_json = Map::new();
    for arm in ARMS {
        if let Some(result) = results.get(arm) {
            arms_json.insert(arm.to_string(), arm_summary_json(result));
        }
    }
    let comparisons: Vec<Value> = PAIRS
        .iter()
        .map(|(left, right)| {
            let left_result = results.get(left).expect("known arm");
            let right_result = results.get(right).expect("known arm");
            analyze_pair(left_result, right_result)
        })
        .collect();

    let invalid_arms: Vec<Value> = ARMS
        .iter()
        .filter_map(|arm| {
            results.get(arm).and_then(|result| {
                if result.errors.is_empty() {
                    None
                } else {
                    Some(json!({"arm": arm, "errors": result.errors}))
                }
            })
        })
        .collect();
    let evidence_valid = invalid_arms.is_empty();
    let within_policy: Vec<Value> = PAIRS
        .iter()
        .filter(|(left, right)| left.chars().next() == right.chars().next())
        .map(|(left, right)| json!(format!("{left}-{right}")))
        .collect();
    let across_policy: Vec<Value> = PAIRS
        .iter()
        .filter(|(left, right)| left.chars().next() != right.chars().next())
        .map(|(left, right)| json!(format!("{left}-{right}")))
        .collect();
    let all_pairs: Vec<Value> = PAIRS
        .iter()
        .map(|(left, right)| json!(format!("{left}-{right}")))
        .collect();

    let mut document = json!({
        "schema": "ozma.j13.context-compare.v1",
        "tool": "ozma-j13-compare",
        "mode": "offline_context_divergence_comparison",
        "status": if evidence_valid { "valid" } else { "invalid" },
        "evidence_valid": evidence_valid,
        "no_causal_claims": true,
        "causal_claims": false,
        "claims_note": "Descriptive comparison of observed context only; no causal attribution is made. Within-policy variation can demonstrate non-repeatability; absence of variation cannot prove policy causation. No retrospective gate changes.",
        "arms_order": ARMS,
        "pairs_order": all_pairs,
        "within_policy_pairs": within_policy,
        "across_policy_pairs": across_policy,
        "token_formula": "input_tokens == max(1, request_bytes // 4)",
        "expected_turns": EXPECTED_TURNS,
        "expected_requests_per_arm": EXPECTED_TIMELINE_REQUESTS,
        "expected_extra_compaction_requests": 1,
        "strict_j12_audit_note": "Run the unchanged strict J12 timeline CLI separately on the matched report pairs; this tool only cross-checks report schema/timeline and compares context observations.",
        "evidence_errors": invalid_arms,
        "arms": Value::Object(arms_json),
        "comparisons": comparisons,
        "limits": [
            "Context observation records only numeric marker ids, roles, order, request sizes and fixture token counts; no request bodies, headers, user text, credentials or private paths are read into the output.",
            "Absence is a marker kind/id present on one side with count zero on the other; repeated-id count and order differences are labeled ambiguous.",
            "Order is primary: ordered message sequences and ordered marker id arrays (with repeats) are compared before aggregate membership summaries.",
            "Drop timing comes from consecutive request-byte drops in the ordered context/report timeline; the extra compaction request is included as a request entry.",
            "Divergence and reconvergence summaries are descriptive; no causal claim, retrospective gate change or performance conclusion is made."
        ],
        "winner": Value::Null,
        "wins_claimed": false,
    });
    sanitize_value(&mut document);
    document
}

pub fn sanitize_text(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut output = String::with_capacity(input.len());
    let mut index = 0usize;
    let path_prefixes = [
        "/tmp/",
        "/home/",
        "/applications/",
        "/root/",
        "/var/",
        "/etc/",
        "/usr/",
        "/opt/",
        "/proc/",
        "/dev/",
    ];
    while index < bytes.len() {
        let mut matched_path = None;
        for prefix in path_prefixes {
            if input[index..].starts_with(prefix) {
                matched_path = Some(prefix.len());
                break;
            }
        }
        if let Some(prefix_len) = matched_path {
            output.push_str("<path>");
            index += prefix_len;
            while index < bytes.len() {
                let ch = input[index..].chars().next().unwrap();
                if ch.is_whitespace()
                    || matches!(ch, '"' | '\'' | ']' | '}' | ')' | ',' | ';' | ':')
                {
                    break;
                }
                index += ch.len_utf8();
            }
            continue;
        }
        let remaining = &input[index..];
        if remaining.len() >= 6 && remaining.as_bytes()[..6].eq_ignore_ascii_case(b"bearer") {
            let after = &remaining[6..];
            if after.starts_with(char::is_whitespace) {
                output.push_str("<redacted>");
                index += 6;
                while index < bytes.len() {
                    let ch = input[index..].chars().next().unwrap();
                    if !ch.is_whitespace() {
                        break;
                    }
                    index += ch.len_utf8();
                }
                while index < bytes.len() {
                    let ch = input[index..].chars().next().unwrap();
                    if ch.is_whitespace() || matches!(ch, '"' | '\'' | ']' | '}' | ')' | ',' | ';')
                    {
                        break;
                    }
                    index += ch.len_utf8();
                }
                continue;
            }
        }
        if bytes[index] == b'=' {
            let name_start = output
                .rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .map(|pos| pos + 1)
                .unwrap_or(0);
            let name = &output[name_start..];
            let upper = name.to_ascii_uppercase();
            if !name.is_empty()
                && (upper == "HOME"
                    || upper.contains("TOKEN")
                    || upper.contains("KEY")
                    || upper.contains("SECRET")
                    || upper.contains("PASSWORD"))
            {
                output.truncate(name_start);
                output.push_str("<redacted>");
                index += 1;
                while index < bytes.len() {
                    let ch = input[index..].chars().next().unwrap();
                    if ch.is_whitespace() || matches!(ch, '"' | '\'' | ']' | '}' | ')' | ',' | ';')
                    {
                        break;
                    }
                    index += ch.len_utf8();
                }
                continue;
            }
        }
        let ch = input[index..].chars().next().unwrap();
        output.push(ch);
        index += ch.len_utf8();
    }
    output
}

pub fn sanitize_value(value: &mut Value) {
    match value {
        Value::String(text) => {
            *text = sanitize_text(text);
        }
        Value::Array(items) => {
            for item in items {
                sanitize_value(item);
            }
        }
        Value::Object(map) => {
            let old = std::mem::take(map);
            for (key, mut item) in old {
                sanitize_value(&mut item);
                let clean_key = sanitize_text(&key);
                map.insert(clean_key, item);
            }
        }
        _ => {}
    }
}
