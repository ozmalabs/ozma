#![recursion_limit = "512"]

use std::cmp::Ordering;
use std::path::Path;

use serde_json::{json, Map, Value};

pub const MIN_PEAK_PSS_REDUCTION_PCT: f64 = 25.0;
pub const MAX_ELAPSED_OVERHEAD_PCT: f64 = 15.0;
pub const SPEC_SOURCE: &str = "internal/specs/ozma-js-residency-j12.md#4";

const REQUIRED_ROW_FIELDS: [&str; 16] = [
    "turn",
    "request_marker",
    "request_marker_in_body",
    "new_requests",
    "extra_requests_this_turn",
    "request_bytes",
    "response_marker",
    "response_bytes",
    "server_response_count",
    "visible_marker",
    "visible_ok",
    "pss_kib",
    "pss_anon_kib",
    "pss_file_kib",
    "rss_kib",
    "processes",
];

const SENSITIVE_PATTERNS: [&str; 10] = [
    "/tmp/",
    "/home/",
    "/applications/",
    "/root/",
    "Bearer ",
    "bearer ",
    "HOME=",
    "GITHUB_TOKEN=",
    "GH_TOKEN=",
    "COPILOT_PROVIDER_API_KEY=",
];

#[derive(Default, Clone)]
struct Checker {
    errors: Vec<String>,
    missing: Vec<String>,
}

impl Checker {
    fn new() -> Self {
        Self::default()
    }

    fn err(&mut self, code: impl Into<String>) {
        if self.errors.len() < 400 {
            self.errors.push(code.into());
        }
    }

    fn miss(&mut self, code: impl Into<String>) {
        if self.missing.len() < 200 {
            self.missing.push(code.into());
        }
    }

    fn finish(self) -> (Vec<String>, Vec<String>) {
        let mut errors = self.errors;
        let mut seen = std::collections::BTreeSet::new();
        errors.retain(|item| seen.insert(item.clone()));
        let mut missing = self.missing;
        let mut seen_missing = std::collections::BTreeSet::new();
        missing.retain(|item| seen_missing.insert(item.clone()));
        (errors, missing)
    }
}

#[derive(Clone, Debug)]
struct Row {
    turn: u64,
    request_marker: String,
    request_marker_in_body: bool,
    new_requests: u64,
    extra_requests: u64,
    request_bytes: u64,
    response_marker: String,
    response_bytes: u64,
    server_response_count: u64,
    visible_marker: String,
    visible_ok: bool,
    pss_kib: u64,
    pss_anon_kib: u64,
    pss_file_kib: u64,
    rss_kib: u64,
    processes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DropEvent {
    turn: u64,
    from_turn: u64,
    from_bytes: u64,
    to_bytes: u64,
    drop_bytes: u64,
}

#[derive(Clone, Debug)]
struct Baseline {
    processes: u64,
    pss_anon_kib: u64,
    pss_file_kib: u64,
    pss_kib: u64,
    rss_kib: u64,
}

#[derive(Default)]
struct ArmData {
    rows: Option<Vec<Row>>,
    n: Option<u64>,
    elapsed_s: Option<f64>,
    lines_per_response: Option<u64>,
    max_prompt_tokens_env: Option<u64>,
    max_output_tokens_env: Option<u64>,
    model: Option<String>,
    arm_limit_seconds: Option<f64>,
    settle_s: Option<f64>,
    reported_peak_pss: Option<u64>,
    reported_peak_rss: Option<u64>,
    reported_last_pss: Option<u64>,
    baseline: Option<Baseline>,
    counts_value: Option<Value>,
    evidence_value: Option<Value>,
    extra_turns_value: Option<Value>,
    compaction_accounting_value: Option<Value>,
    drops: Vec<DropEvent>,
}

fn scan_sensitive(raw: &str, ctx: &str, checker: &mut Checker) {
    if SENSITIVE_PATTERNS
        .iter()
        .any(|pattern| raw.contains(pattern))
    {
        checker.err(format!("{ctx}:sensitive_or_unsanitized_content"));
    }
}

fn field<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
    ctx: &str,
    checker: &mut Checker,
) -> Option<&'a Value> {
    match obj.get(key) {
        Some(value) => Some(value),
        None => {
            checker.err(format!("{ctx}:missing_{key}"));
            None
        }
    }
}

fn bool_field(
    obj: &Map<String, Value>,
    key: &str,
    ctx: &str,
    checker: &mut Checker,
) -> Option<bool> {
    let value = field(obj, key, ctx, checker)?;
    match value.as_bool() {
        Some(flag) => Some(flag),
        None => {
            checker.err(format!("{ctx}:{key}_not_bool"));
            None
        }
    }
}

fn u64_field(obj: &Map<String, Value>, key: &str, ctx: &str, checker: &mut Checker) -> Option<u64> {
    let value = field(obj, key, ctx, checker)?;
    match value.as_u64() {
        Some(number) => Some(number),
        None => {
            checker.err(format!("{ctx}:{key}_not_nonnegative_integer"));
            None
        }
    }
}

fn f64_field(obj: &Map<String, Value>, key: &str, ctx: &str, checker: &mut Checker) -> Option<f64> {
    let value = field(obj, key, ctx, checker)?;
    match value.as_f64() {
        Some(number) if number.is_finite() => Some(number),
        _ => {
            checker.err(format!("{ctx}:{key}_not_finite_number"));
            None
        }
    }
}

fn str_field(
    obj: &Map<String, Value>,
    key: &str,
    ctx: &str,
    checker: &mut Checker,
) -> Option<String> {
    let value = field(obj, key, ctx, checker)?;
    match value.as_str() {
        Some(text) => Some(text.to_string()),
        None => {
            checker.err(format!("{ctx}:{key}_not_string"));
            None
        }
    }
}

fn arr_field<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
    ctx: &str,
    checker: &mut Checker,
) -> Option<&'a Vec<Value>> {
    let value = field(obj, key, ctx, checker)?;
    match value.as_array() {
        Some(array) => Some(array),
        None => {
            checker.err(format!("{ctx}:{key}_not_array"));
            None
        }
    }
}

fn obj_field<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
    ctx: &str,
    checker: &mut Checker,
) -> Option<&'a Map<String, Value>> {
    let value = field(obj, key, ctx, checker)?;
    match value.as_object() {
        Some(map) => Some(map),
        None => {
            checker.err(format!("{ctx}:{key}_not_object"));
            None
        }
    }
}

fn required_string_array(
    obj: &Map<String, Value>,
    key: &str,
    ctx: &str,
    checker: &mut Checker,
) -> Option<Vec<String>> {
    let array = arr_field(obj, key, ctx, checker)?;
    let mut out = Vec::with_capacity(array.len());
    for (index, value) in array.iter().enumerate() {
        match value.as_str() {
            Some(text) => out.push(text.to_string()),
            None => checker.err(format!("{ctx}:{key}[{index}]_not_string")),
        }
    }
    Some(out)
}

fn u64_at(
    array: &[Value],
    index: usize,
    ctx: &str,
    field_name: &str,
    checker: &mut Checker,
) -> Option<u64> {
    match array.get(index).and_then(Value::as_u64) {
        Some(number) => Some(number),
        None => {
            checker.err(format!(
                "{ctx}:row_field_{field_name}_not_nonnegative_integer"
            ));
            None
        }
    }
}

fn bool_at(
    array: &[Value],
    index: usize,
    ctx: &str,
    field_name: &str,
    checker: &mut Checker,
) -> Option<bool> {
    match array.get(index).and_then(Value::as_bool) {
        Some(flag) => Some(flag),
        None => {
            checker.err(format!("{ctx}:row_field_{field_name}_not_bool"));
            None
        }
    }
}

fn str_at(
    array: &[Value],
    index: usize,
    ctx: &str,
    field_name: &str,
    checker: &mut Checker,
) -> Option<String> {
    match array.get(index).and_then(Value::as_str) {
        Some(text) => Some(text.to_string()),
        None => {
            checker.err(format!("{ctx}:row_field_{field_name}_not_string"));
            None
        }
    }
}

fn parse_rows(value: &Value, ctx: &str, checker: &mut Checker) -> Option<Vec<Row>> {
    let array = match value.as_array() {
        Some(array) => array,
        None => {
            checker.err(format!("{ctx}:rows_not_array"));
            return None;
        }
    };
    if array.is_empty() {
        checker.err(format!("{ctx}:rows_empty"));
        return None;
    }
    let mut rows = Vec::with_capacity(array.len());
    for (index, item) in array.iter().enumerate() {
        let row_ctx = format!("{ctx}:row[{index}]");
        let fields = match item.as_array() {
            Some(fields) => fields,
            None => {
                checker.err(format!("{row_ctx}:not_array"));
                return None;
            }
        };
        if fields.len() != REQUIRED_ROW_FIELDS.len() {
            checker.err(format!("{row_ctx}:length_{}_expected_16", fields.len()));
            return None;
        }
        let turn = u64_at(fields, 0, &row_ctx, "turn", checker);
        let request_marker = str_at(fields, 1, &row_ctx, "request_marker", checker);
        let request_marker_in_body =
            bool_at(fields, 2, &row_ctx, "request_marker_in_body", checker);
        let new_requests = u64_at(fields, 3, &row_ctx, "new_requests", checker);
        let extra_requests = u64_at(fields, 4, &row_ctx, "extra_requests_this_turn", checker);
        let request_bytes = u64_at(fields, 5, &row_ctx, "request_bytes", checker);
        let response_marker = str_at(fields, 6, &row_ctx, "response_marker", checker);
        let response_bytes = u64_at(fields, 7, &row_ctx, "response_bytes", checker);
        let server_response_count = u64_at(fields, 8, &row_ctx, "server_response_count", checker);
        let visible_marker = str_at(fields, 9, &row_ctx, "visible_marker", checker);
        let visible_ok = bool_at(fields, 10, &row_ctx, "visible_ok", checker);
        let pss_kib = u64_at(fields, 11, &row_ctx, "pss_kib", checker);
        let pss_anon_kib = u64_at(fields, 12, &row_ctx, "pss_anon_kib", checker);
        let pss_file_kib = u64_at(fields, 13, &row_ctx, "pss_file_kib", checker);
        let rss_kib = u64_at(fields, 14, &row_ctx, "rss_kib", checker);
        let processes = u64_at(fields, 15, &row_ctx, "processes", checker);
        let required = [
            turn.is_some(),
            request_marker.is_some(),
            request_marker_in_body.is_some(),
            new_requests.is_some(),
            extra_requests.is_some(),
            request_bytes.is_some(),
            response_marker.is_some(),
            response_bytes.is_some(),
            server_response_count.is_some(),
            visible_marker.is_some(),
            visible_ok.is_some(),
            pss_kib.is_some(),
            pss_anon_kib.is_some(),
            pss_file_kib.is_some(),
            rss_kib.is_some(),
            processes.is_some(),
        ];
        if required.iter().any(|present| !present) {
            return None;
        }
        rows.push(Row {
            turn: turn.unwrap_or(0),
            request_marker: request_marker.unwrap_or_default(),
            request_marker_in_body: request_marker_in_body.unwrap_or(false),
            new_requests: new_requests.unwrap_or(0),
            extra_requests: extra_requests.unwrap_or(0),
            request_bytes: request_bytes.unwrap_or(0),
            response_marker: response_marker.unwrap_or_default(),
            response_bytes: response_bytes.unwrap_or(0),
            server_response_count: server_response_count.unwrap_or(0),
            visible_marker: visible_marker.unwrap_or_default(),
            visible_ok: visible_ok.unwrap_or(false),
            pss_kib: pss_kib.unwrap_or(0),
            pss_anon_kib: pss_anon_kib.unwrap_or(0),
            pss_file_kib: pss_file_kib.unwrap_or(0),
            rss_kib: rss_kib.unwrap_or(0),
            processes: processes.unwrap_or(0),
        });
    }
    Some(rows)
}

fn validate_rows(rows: &[Row], ctx: &str, checker: &mut Checker) {
    let mut cumulative_requests: u64 = 0;
    for (index, row) in rows.iter().enumerate() {
        let expected_request = format!("CTXMARK_{index:04}");
        let expected_response = format!("ENDREPLY{index:04}");
        let row_ctx = format!("{ctx}:turn_{index}");
        if row.turn != index as u64 {
            checker.err(format!("{row_ctx}:sequence_mismatch"));
        }
        if row.request_marker != expected_request {
            checker.err(format!("{row_ctx}:request_marker_mismatch"));
        }
        if !row.request_marker_in_body {
            checker.err(format!("{row_ctx}:request_marker_not_in_body"));
        }
        if row.new_requests == 0 {
            checker.err(format!("{row_ctx}:no_new_request"));
        } else if row.extra_requests != row.new_requests - 1 {
            checker.err(format!("{row_ctx}:extra_requests_mismatch"));
        }
        if row.request_bytes == 0 {
            checker.err(format!("{row_ctx}:request_bytes_zero"));
        }
        if row.response_marker != expected_response {
            checker.err(format!("{row_ctx}:response_marker_mismatch"));
        }
        if row.visible_marker != expected_response || row.visible_marker != row.response_marker {
            checker.err(format!("{row_ctx}:visible_marker_mismatch"));
        }
        if !row.visible_ok {
            checker.err(format!("{row_ctx}:visible_marker_not_ok"));
        }
        if row.response_bytes == 0 {
            checker.err(format!("{row_ctx}:response_bytes_zero"));
        }
        cumulative_requests = cumulative_requests.saturating_add(row.new_requests);
        if row.server_response_count != cumulative_requests {
            checker.err(format!("{row_ctx}:server_response_count_sequence_mismatch"));
        }
        if row.pss_anon_kib.saturating_add(row.pss_file_kib) != row.pss_kib {
            checker.err(format!("{row_ctx}:pss_anon_plus_file_mismatch"));
        }
        if row.rss_kib < row.pss_kib {
            checker.err(format!("{row_ctx}:rss_below_pss"));
        }
        if row.processes == 0 {
            checker.err(format!("{row_ctx}:zero_processes"));
        }
    }
}

fn recompute_drops(rows: &[Row]) -> Vec<DropEvent> {
    let mut drops = Vec::new();
    for index in 1..rows.len() {
        let previous = &rows[index - 1];
        let current = &rows[index];
        if current.request_bytes < previous.request_bytes {
            drops.push(DropEvent {
                turn: index as u64,
                from_turn: (index - 1) as u64,
                from_bytes: previous.request_bytes,
                to_bytes: current.request_bytes,
                drop_bytes: previous.request_bytes - current.request_bytes,
            });
        }
    }
    drops
}

fn parse_reported_drops(
    array: &[Value],
    ctx: &str,
    checker: &mut Checker,
) -> Option<Vec<DropEvent>> {
    let mut out = Vec::with_capacity(array.len());
    for (index, item) in array.iter().enumerate() {
        let item_ctx = format!("{ctx}:event[{index}]");
        let obj = match item.as_object() {
            Some(obj) => obj,
            None => {
                checker.err(format!("{item_ctx}:not_object"));
                return None;
            }
        };
        let turn = u64_field(obj, "turn", &item_ctx, checker);
        let from_turn = u64_field(obj, "from_turn", &item_ctx, checker);
        let from_bytes = u64_field(obj, "from_bytes", &item_ctx, checker);
        let to_bytes = u64_field(obj, "to_bytes", &item_ctx, checker);
        let drop_bytes = u64_field(obj, "drop_bytes", &item_ctx, checker);
        if let (Some(turn), Some(from_turn), Some(from_bytes), Some(to_bytes), Some(drop_bytes)) =
            (turn, from_turn, from_bytes, to_bytes, drop_bytes)
        {
            out.push(DropEvent {
                turn,
                from_turn,
                from_bytes,
                to_bytes,
                drop_bytes,
            });
        } else {
            return None;
        }
    }
    Some(out)
}

fn check_bool_eq(actual: Option<bool>, expected: bool, code: &str, checker: &mut Checker) {
    if let Some(flag) = actual {
        if flag != expected {
            checker.err(code);
        }
    }
}

fn validate_arm(
    root: &Value,
    expected_arm: &str,
    expected_node_options: &[&str],
    checker: &mut Checker,
) -> ArmData {
    let ctx = expected_arm;
    let mut data = ArmData::default();
    let obj = match root.as_object() {
        Some(obj) => obj,
        None => {
            checker.err(format!("{ctx}:root_not_object"));
            return data;
        }
    };

    if let Some(arm) = str_field(obj, "arm", ctx, checker) {
        if arm != expected_arm {
            checker.err(format!("{ctx}:arm_mismatch"));
        }
    }
    if let Some(version) = str_field(obj, "copilot_version", ctx, checker) {
        if version != "1.0.63" {
            checker.err(format!("{ctx}:copilot_version_mismatch"));
        }
    }
    if let Some(version) = str_field(obj, "engine_runtime_version", ctx, checker) {
        if version != "v24.22.1" {
            checker.err(format!("{ctx}:engine_runtime_version_mismatch"));
        }
    }
    if let Some(entry) = str_field(obj, "entry", ctx, checker) {
        if !entry.contains("npm-loader.js") {
            checker.err(format!("{ctx}:entry_not_npm_loader"));
        }
    }
    if let Some(host) = str_field(obj, "host", ctx, checker) {
        if !(host.contains("Node24") || host.contains("Node 24")) {
            checker.err(format!("{ctx}:host_not_node24"));
        }
    }
    data.model = str_field(obj, "model", ctx, checker);
    if data
        .model
        .as_ref()
        .map(|m| m.trim().is_empty())
        .unwrap_or(false)
    {
        checker.err(format!("{ctx}:model_empty"));
    }
    if let Some(options) = required_string_array(obj, "node_options", ctx, checker) {
        let matches = options.len() == expected_node_options.len()
            && options
                .iter()
                .zip(expected_node_options.iter())
                .all(|(left, right)| left == right);
        if !matches {
            checker.err(format!("{ctx}:unexpected_node_options"));
        }
    }
    data.max_prompt_tokens_env = u64_field(obj, "max_prompt_tokens_env", ctx, checker);
    if let Some(value) = data.max_prompt_tokens_env {
        if value != 1_000_000 {
            checker.err(format!("{ctx}:max_prompt_tokens_env_not_1000000"));
        }
    }
    data.max_output_tokens_env = u64_field(obj, "max_output_tokens_env", ctx, checker);
    if data.max_output_tokens_env == Some(0) {
        checker.err(format!("{ctx}:max_output_tokens_env_zero"));
    }
    data.lines_per_response = u64_field(obj, "lines_per_response", ctx, checker);
    if data.lines_per_response == Some(0) {
        checker.err(format!("{ctx}:lines_per_response_zero"));
    }
    data.settle_s = f64_field(obj, "settle_s", ctx, checker);
    if data.settle_s.map(|s| s < 0.0).unwrap_or(false) {
        checker.err(format!("{ctx}:settle_s_negative"));
    }
    data.arm_limit_seconds = f64_field(obj, "arm_limit_seconds", ctx, checker);
    if data.arm_limit_seconds.map(|s| s <= 0.0).unwrap_or(false) {
        checker.err(format!("{ctx}:arm_limit_seconds_nonpositive"));
    }
    data.elapsed_s = f64_field(obj, "elapsed_s", ctx, checker);
    if data.elapsed_s.map(|s| s <= 0.0).unwrap_or(false) {
        checker.err(format!("{ctx}:elapsed_s_nonpositive"));
    }
    if let Some(provider) = str_field(obj, "provider", ctx, checker) {
        if !provider.contains("loopback") || !provider.contains("BYOK") {
            checker.err(format!("{ctx}:provider_not_documented_loopback_byok"));
        }
    }
    if let Some(paths) = required_string_array(obj, "provider_request_paths", ctx, checker) {
        if paths.len() != 1 || paths[0] != "/v1/messages" {
            checker.err(format!("{ctx}:provider_request_paths_mismatch"));
        }
    }
    if let Some(fields) = obj_field(obj, "provider_request_fields", ctx, checker) {
        if let Some(headers) = arr_field(fields, "auth_headers", ctx, checker) {
            if !headers.is_empty() {
                checker.err(format!("{ctx}:provider_auth_headers_present"));
            }
        }
        check_bool_eq(
            bool_field(fields, "stream_requested", ctx, checker),
            true,
            &format!("{ctx}:provider_stream_not_requested"),
            checker,
        );
    }
    check_bool_eq(
        bool_field(obj, "request_markers_in_provider_bodies", ctx, checker),
        true,
        &format!("{ctx}:request_markers_in_provider_bodies_false"),
        checker,
    );
    check_bool_eq(
        bool_field(obj, "response_markers_in_server_responses", ctx, checker),
        true,
        &format!("{ctx}:response_markers_in_server_responses_false"),
        checker,
    );
    if let Some(checks) = obj_field(obj, "completion_checks", ctx, checker) {
        check_bool_eq(
            bool_field(checks, "ok", ctx, checker),
            true,
            &format!("{ctx}:completion_checks_not_ok"),
            checker,
        );
        if let Some(errors) = arr_field(checks, "errors", ctx, checker) {
            if !errors.is_empty() {
                checker.err(format!("{ctx}:completion_checks_errors_present"));
            }
        }
    }
    match field(obj, "pending_incomplete_request", ctx, checker) {
        Some(value) if !value.is_null() => {
            checker.err(format!("{ctx}:pending_incomplete_request_present"));
        }
        _ => {}
    }
    check_bool_eq(
        bool_field(obj, "partial_preserved", ctx, checker),
        false,
        &format!("{ctx}:partial_result_preserved"),
        checker,
    );
    check_bool_eq(
        bool_field(obj, "completed", ctx, checker),
        true,
        &format!("{ctx}:not_completed"),
        checker,
    );
    check_bool_eq(
        bool_field(obj, "timed_out", ctx, checker),
        false,
        &format!("{ctx}:timed_out"),
        checker,
    );
    match field(obj, "failure", ctx, checker) {
        Some(value) if !value.is_null() => {
            checker.err(format!("{ctx}:failure_present"));
        }
        _ => {}
    }

    let turns_requested = u64_field(obj, "turns_requested", ctx, checker);
    if turns_requested == Some(0) {
        checker.err(format!("{ctx}:turns_requested_zero"));
    }
    data.n = turns_requested;
    if let Some(completed) = u64_field(obj, "turns_completed", ctx, checker) {
        if turns_requested
            .map(|requested| requested != completed)
            .unwrap_or(false)
        {
            checker.err(format!("{ctx}:turns_completed_mismatch"));
        }
    }

    if let Some(row_fields) = required_string_array(obj, "row_fields", ctx, checker) {
        let matches = row_fields.len() == REQUIRED_ROW_FIELDS.len()
            && row_fields
                .iter()
                .zip(REQUIRED_ROW_FIELDS.iter())
                .all(|(left, right)| left == right);
        if !matches {
            checker.err(format!("{ctx}:row_fields_mismatch"));
        }
    }
    if let Some(rows_value) = field(obj, "rows", ctx, checker) {
        data.rows = parse_rows(rows_value, ctx, checker);
    }
    if let Some(rows) = &data.rows {
        if let Some(requested) = turns_requested {
            if rows.len() as u64 != requested {
                checker.err(format!("{ctx}:row_count_mismatch_expected_turns"));
            }
        }
        validate_rows(rows, ctx, checker);
        data.drops = recompute_drops(rows);
    }

    if let Some(value) = u64_field(obj, "observed_output_markers", ctx, checker) {
        if turns_requested.map(|n| value != n).unwrap_or(false) {
            checker.err(format!("{ctx}:observed_output_markers_mismatch"));
        }
    }
    if let Some(value) = u64_field(obj, "visible_markers_checked", ctx, checker) {
        if turns_requested.map(|n| value != n).unwrap_or(false) {
            checker.err(format!("{ctx}:visible_markers_checked_mismatch"));
        }
    }
    check_bool_eq(
        bool_field(obj, "all_visible_markers_seen", ctx, checker),
        true,
        &format!("{ctx}:not_all_visible_markers_seen"),
        checker,
    );
    check_bool_eq(
        bool_field(obj, "visible_marker_checks_ok", ctx, checker),
        true,
        &format!("{ctx}:visible_marker_checks_failed"),
        checker,
    );
    if let Some(markers) = arr_field(obj, "missing_markers", ctx, checker) {
        if !markers.is_empty() {
            checker.err(format!("{ctx}:missing_markers_present"));
        }
    }
    if let Some(count) = u64_field(obj, "missing_marker_count", ctx, checker) {
        if count != 0 {
            checker.err(format!("{ctx}:missing_marker_count_nonzero"));
        }
    }
    if let Some(markers) = arr_field(obj, "missing_markers_after_compaction", ctx, checker) {
        if !markers.is_empty() {
            checker.err(format!("{ctx}:missing_markers_after_compaction_present"));
        }
    }

    if let Some(close) = obj_field(obj, "close", ctx, checker) {
        check_bool_eq(
            bool_field(close, "clean", ctx, checker),
            true,
            &format!("{ctx}:close_not_clean"),
            checker,
        );
        check_bool_eq(
            bool_field(close, "eof_seen", ctx, checker),
            true,
            &format!("{ctx}:close_eof_not_seen"),
            checker,
        );
        if let Some(status) = u64_field(close, "exit_status", ctx, checker) {
            if status != 0 {
                checker.err(format!("{ctx}:exit_status_nonzero"));
            }
        }
        if let Some(method) = str_field(close, "method", ctx, checker) {
            if method != "/exit" {
                checker.err(format!("{ctx}:close_method_not_exit"));
            }
        }
        match field(close, "signal", ctx, checker) {
            Some(value) if !value.is_null() => {
                checker.err(format!("{ctx}:close_signal_present"));
            }
            _ => {}
        }
    }

    if let Some(grants) = arr_field(obj, "tool_grants", ctx, checker) {
        if !grants.is_empty() {
            checker.err(format!("{ctx}:unexpected_tool_grants"));
        }
    }

    if let Some(credentials) = obj_field(obj, "credentials", ctx, checker) {
        for key in [
            "github_token_env",
            "provider_api_key_env",
            "provider_bearer_token_env",
        ] {
            check_bool_eq(
                bool_field(credentials, key, ctx, checker),
                false,
                &format!("{ctx}:credential_contamination_{key}"),
                checker,
            );
        }
    }

    if let Some(network) = obj_field(obj, "network", ctx, checker) {
        check_bool_eq(
            bool_field(network, "ambient_env_forwarded", ctx, checker),
            false,
            &format!("{ctx}:ambient_env_forwarded"),
            checker,
        );
        check_bool_eq(
            bool_field(network, "credentials_in_child_env", ctx, checker),
            false,
            &format!("{ctx}:credentials_in_child_env"),
            checker,
        );
        check_bool_eq(
            bool_field(network, "default_route_present", ctx, checker),
            false,
            &format!("{ctx}:default_route_present"),
            checker,
        );
        if let Some(value) = str_field(network, "external_connect", ctx, checker) {
            if value != "denied" {
                checker.err(format!("{ctx}:external_connect_not_denied"));
            }
        }
        if let Some(value) = str_field(network, "external_probe_errno", ctx, checker) {
            if value.is_empty() || value == "0" {
                checker.err(format!("{ctx}:external_probe_not_denied"));
            }
        }
        if let Some(interfaces) = required_string_array(network, "interfaces", ctx, checker) {
            if interfaces.len() != 1 || interfaces[0] != "lo" {
                checker.err(format!("{ctx}:namespace_interfaces_not_only_lo"));
            }
        }
        if let Some(value) = str_field(network, "loopback_connect", ctx, checker) {
            if value != "allowed" {
                checker.err(format!("{ctx}:loopback_connect_not_allowed"));
            }
        }
        if let Some(method) = str_field(network, "method", ctx, checker) {
            if !method.contains("unshare")
                || !method.contains("--net")
                || !method.contains("namespace")
            {
                checker.err(format!("{ctx}:namespace_method_mismatch"));
            }
        }
        if let Some(proxies) = str_field(network, "proxies", ctx, checker) {
            if !proxies.contains("loopback") || !proxies.contains("NO_PROXY") {
                checker.err(format!("{ctx}:proxy_policy_mismatch"));
            }
        }
    }

    if let Some(workspace) = obj_field(obj, "workspace", ctx, checker) {
        check_bool_eq(
            bool_field(workspace, "disposable_cleaned", ctx, checker),
            true,
            &format!("{ctx}:workspace_not_cleaned"),
            checker,
        );
        check_bool_eq(
            bool_field(workspace, "empty_at_start", ctx, checker),
            true,
            &format!("{ctx}:workspace_not_empty_at_start"),
            checker,
        );
        check_bool_eq(
            bool_field(workspace, "session_only_folder_confirmation", ctx, checker),
            true,
            &format!("{ctx}:session_only_trust_confirmation_missing"),
            checker,
        );
        check_bool_eq(
            bool_field(workspace, "trusted_folder_persisted", ctx, checker),
            false,
            &format!("{ctx}:trusted_folder_persisted"),
            checker,
        );
        check_bool_eq(
            bool_field(workspace, "workdir_unchanged", ctx, checker),
            true,
            &format!("{ctx}:workspace_modified"),
            checker,
        );
        let _ = u64_field(workspace, "home_files_created", ctx, checker);
    }

    // Baseline is required evidence for completeness, but validated only if present.
    match obj.get("baseline_memory") {
        None => checker.miss(format!("{ctx}:baseline_memory_missing")),
        Some(value) => match value.as_object() {
            None => checker.err(format!("{ctx}:baseline_memory_not_object")),
            Some(baseline) => {
                let processes = u64_field(baseline, "processes", ctx, checker);
                let pss_anon_kib = u64_field(baseline, "pss_anon_kib", ctx, checker);
                let pss_file_kib = u64_field(baseline, "pss_file_kib", ctx, checker);
                let pss_kib = u64_field(baseline, "pss_kib", ctx, checker);
                let rss_kib = u64_field(baseline, "rss_kib", ctx, checker);
                if processes == Some(0) {
                    checker.err(format!("{ctx}:baseline_zero_processes"));
                }
                if let (Some(anon), Some(file), Some(pss)) = (pss_anon_kib, pss_file_kib, pss_kib) {
                    if anon.saturating_add(file) != pss {
                        checker.err(format!("{ctx}:baseline_pss_components_mismatch"));
                    }
                }
                if let (Some(pss), Some(rss)) = (pss_kib, rss_kib) {
                    if rss < pss {
                        checker.err(format!("{ctx}:baseline_rss_below_pss"));
                    }
                }
                if let (Some(processes), Some(anon), Some(file), Some(pss), Some(rss)) =
                    (processes, pss_anon_kib, pss_file_kib, pss_kib, rss_kib)
                {
                    data.baseline = Some(Baseline {
                        processes,
                        pss_anon_kib: anon,
                        pss_file_kib: file,
                        pss_kib: pss,
                        rss_kib: rss,
                    });
                }
            }
        },
    }

    // counts_distinct
    let mut extra_from_rows = None;
    let mut new_requests_from_rows = None;
    let mut matched_from_rows = None;
    let mut observed_from_rows = None;
    let mut turn_requests_from_rows = None;
    if let Some(rows) = &data.rows {
        let mut sum_new: u64 = 0;
        let mut sum_extra: u64 = 0;
        let mut matched: u64 = 0;
        let mut observed: u64 = 0;
        let mut completion_requests: u64 = 0;
        for (index, row) in rows.iter().enumerate() {
            sum_new = sum_new.saturating_add(row.new_requests);
            sum_extra = sum_extra.saturating_add(row.extra_requests);
            let expected_request = format!("CTXMARK_{index:04}");
            let expected_response = format!("ENDREPLY{index:04}");
            if row.request_marker_in_body
                && row.request_marker == expected_request
                && row.response_marker == expected_response
                && row.visible_ok
            {
                matched += 1;
            }
            if row.visible_ok && row.visible_marker == expected_response {
                observed += 1;
            }
            if row.request_marker_in_body && row.request_marker == expected_request {
                completion_requests += 1;
            }
        }
        new_requests_from_rows = Some(sum_new);
        extra_from_rows = Some(sum_extra);
        matched_from_rows = Some(matched);
        observed_from_rows = Some(observed);
        turn_requests_from_rows = Some(completion_requests);
    }

    if let Some(counts) = obj_field(obj, "counts_distinct", ctx, checker) {
        let n = turns_requested;
        let expected_turn = u64_field(
            counts,
            "expected_turn_completion_request_count",
            ctx,
            checker,
        );
        let turn_requests = u64_field(counts, "turn_completion_request_count", ctx, checker);
        let provider_requests = u64_field(counts, "provider_request_count", ctx, checker);
        let expected_server = u64_field(counts, "expected_server_response_count", ctx, checker);
        let server_responses = u64_field(counts, "server_response_count", ctx, checker);
        let extra_requests = u64_field(counts, "extra_provider_request_count", ctx, checker);
        let without_output = u64_field(
            counts,
            "provider_requests_without_completed_output",
            ctx,
            checker,
        );
        let expected_completion =
            u64_field(counts, "expected_completion_response_count", ctx, checker);
        let matched_completion =
            u64_field(counts, "matched_completion_response_count", ctx, checker);
        let expected_output = u64_field(counts, "expected_output_marker_count", ctx, checker);
        let observed_output = u64_field(counts, "observed_output_marker_count", ctx, checker);
        let request_ok = bool_field(counts, "request_count_ok", ctx, checker);
        let response_ok = bool_field(counts, "response_count_ok", ctx, checker);
        let output_ok = bool_field(counts, "output_marker_count_ok", ctx, checker);

        if let Some(n) = n {
            if expected_turn != Some(n) {
                checker.err(format!(
                    "{ctx}:expected_turn_completion_request_count_mismatch"
                ));
            }
            if expected_server != Some(n) {
                checker.err(format!("{ctx}:expected_server_response_count_mismatch"));
            }
            if expected_completion != Some(n) {
                checker.err(format!("{ctx}:expected_completion_response_count_mismatch"));
            }
            if expected_output != Some(n) {
                checker.err(format!("{ctx}:expected_output_marker_count_mismatch"));
            }
            if observed_output != Some(n) {
                checker.err(format!("{ctx}:observed_output_marker_count_mismatch"));
            }
            if matched_completion != Some(n) {
                checker.err(format!("{ctx}:matched_completion_response_count_mismatch"));
            }
            if turn_requests != Some(n) {
                checker.err(format!("{ctx}:turn_completion_request_count_mismatch"));
            }
        }
        if let Some(row_extra) = extra_from_rows {
            if extra_requests != Some(row_extra) {
                checker.err(format!("{ctx}:extra_provider_request_count_mismatch"));
            }
            if let (Some(turn_requests), Some(extra), Some(provider)) =
                (turn_requests, extra_requests, provider_requests)
            {
                if provider != turn_requests.saturating_add(extra) {
                    checker.err(format!("{ctx}:provider_request_count_inconsistent"));
                }
            }
            if let Some(provider) = provider_requests {
                if provider < row_extra {
                    checker.err(format!("{ctx}:provider_request_count_below_extra"));
                }
            }
        }
        if let Some(row_new) = new_requests_from_rows {
            if provider_requests != Some(row_new) {
                checker.err(format!("{ctx}:provider_request_count_mismatch_rows"));
            }
            if server_responses != Some(row_new) {
                checker.err(format!("{ctx}:server_response_count_mismatch_rows"));
            }
        }
        if let Some(row_matched) = matched_from_rows {
            if matched_completion != Some(row_matched) {
                checker.err(format!(
                    "{ctx}:matched_completion_response_count_mismatch_rows"
                ));
            }
        }
        if let Some(row_observed) = observed_from_rows {
            if observed_output != Some(row_observed) {
                checker.err(format!("{ctx}:observed_output_marker_count_mismatch_rows"));
            }
        }
        if let Some(row_turn_requests) = turn_requests_from_rows {
            if turn_requests != Some(row_turn_requests) {
                checker.err(format!("{ctx}:turn_completion_request_count_mismatch_rows"));
            }
        }
        if without_output != Some(0) {
            checker.err(format!(
                "{ctx}:provider_requests_without_completed_output_nonzero"
            ));
        }
        if let (Some(expected_turn), Some(turn_requests), Some(extra), Some(provider)) = (
            expected_turn,
            turn_requests,
            extra_requests,
            provider_requests,
        ) {
            let expected_request_ok =
                turn_requests == expected_turn && provider == turn_requests.saturating_add(extra);
            check_bool_eq(
                request_ok,
                expected_request_ok,
                &format!("{ctx}:request_count_ok_flag_mismatch"),
                checker,
            );
            if !expected_request_ok {
                checker.err(format!("{ctx}:request_count_accounting_failed"));
            }
        }
        if let (
            Some(expected_completion),
            Some(matched),
            Some(expected_server),
            Some(extra),
            Some(server),
            Some(provider),
        ) = (
            expected_completion,
            matched_completion,
            expected_server,
            extra_requests,
            server_responses,
            provider_requests,
        ) {
            let expected_response_ok = matched == expected_completion
                && server == expected_server.saturating_add(extra)
                && server == provider;
            check_bool_eq(
                response_ok,
                expected_response_ok,
                &format!("{ctx}:response_count_ok_flag_mismatch"),
                checker,
            );
            if !expected_response_ok {
                checker.err(format!("{ctx}:response_count_accounting_failed"));
            }
        }
        if let (Some(expected_output), Some(observed)) = (expected_output, observed_output) {
            let expected_output_ok = observed == expected_output;
            check_bool_eq(
                output_ok,
                expected_output_ok,
                &format!("{ctx}:output_marker_count_ok_flag_mismatch"),
                checker,
            );
            if !expected_output_ok {
                checker.err(format!("{ctx}:output_marker_count_accounting_failed"));
            }
        }
        data.counts_value = Some(Value::Object(counts.clone()));
    }

    // request_response_evidence
    if let Some(evidence) = obj_field(obj, "request_response_evidence", ctx, checker) {
        let extra = u64_field(evidence, "extra_provider_requests", ctx, checker);
        let provider = u64_field(evidence, "provider_requests", ctx, checker);
        let server = u64_field(evidence, "server_responses_generated", ctx, checker);
        let completion = u64_field(evidence, "turn_completion_requests", ctx, checker);
        let matched = u64_field(evidence, "matched_completion_responses", ctx, checker);
        let visible = u64_field(evidence, "visible_output_markers", ctx, checker);
        let last_request = u64_field(evidence, "last_request_bytes", ctx, checker);
        let last_response = u64_field(evidence, "last_response_bytes", ctx, checker);
        check_bool_eq(
            bool_field(
                evidence,
                "requests_have_current_prompt_marker",
                ctx,
                checker,
            ),
            true,
            &format!("{ctx}:evidence_prompt_marker_false"),
            checker,
        );
        check_bool_eq(
            bool_field(evidence, "responses_have_current_end_marker", ctx, checker),
            true,
            &format!("{ctx}:evidence_response_marker_false"),
            checker,
        );
        if let Some(row_extra) = extra_from_rows {
            if extra != Some(row_extra) {
                checker.err(format!("{ctx}:evidence_extra_provider_requests_mismatch"));
            }
        }
        if let Some(row_new) = new_requests_from_rows {
            if provider != Some(row_new) {
                checker.err(format!("{ctx}:evidence_provider_requests_mismatch"));
            }
            if server != Some(row_new) {
                checker.err(format!("{ctx}:evidence_server_responses_mismatch"));
            }
        }
        if let (Some(n), Some(completion), Some(matched), Some(visible)) =
            (turns_requested, completion, matched, visible)
        {
            if completion != n {
                checker.err(format!("{ctx}:evidence_turn_completion_requests_mismatch"));
            }
            if matched != n {
                checker.err(format!("{ctx}:evidence_matched_completions_mismatch"));
            }
            if visible != n {
                checker.err(format!("{ctx}:evidence_visible_output_markers_mismatch"));
            }
        }
        if let Some(rows) = &data.rows {
            if let (Some(last_row), Some(last_request), Some(last_response)) =
                (rows.last(), last_request, last_response)
            {
                if last_request != last_row.request_bytes {
                    checker.err(format!("{ctx}:evidence_last_request_bytes_mismatch"));
                }
                if last_response != last_row.response_bytes {
                    checker.err(format!("{ctx}:evidence_last_response_bytes_mismatch"));
                }
            }
        }
        data.evidence_value = Some(Value::Object(evidence.clone()));
    }

    // extra_provider_request_turns
    if let Some(entries) = arr_field(obj, "extra_provider_request_turns", ctx, checker) {
        let mut seen_turns = std::collections::BTreeSet::new();
        let mut expected_turns = std::collections::BTreeSet::new();
        let mut rows_available = false;
        if let Some(rows) = &data.rows {
            rows_available = true;
            for (index, row) in rows.iter().enumerate() {
                if row.extra_requests > 0 {
                    expected_turns.insert(index as u64);
                }
            }
        }
        for (entry_index, entry) in entries.iter().enumerate() {
            let entry_ctx = format!("{ctx}:extra_turn[{entry_index}]");
            let entry_obj = match entry.as_object() {
                Some(obj) => obj,
                None => {
                    checker.err(format!("{entry_ctx}:not_object"));
                    continue;
                }
            };
            let turn = u64_field(entry_obj, "turn", &entry_ctx, checker);
            let extra_count = u64_field(entry_obj, "extra_count", &entry_ctx, checker);
            if let Some(turn) = turn {
                if !seen_turns.insert(turn) {
                    checker.err(format!("{entry_ctx}:duplicate_turn"));
                }
                if rows_available {
                    match data.rows.as_ref().and_then(|rows| rows.get(turn as usize)) {
                        Some(row) => {
                            if row.extra_requests == 0 {
                                checker.err(format!("{entry_ctx}:unexpected_extra_request_turn"));
                            }
                            if extra_count != Some(row.extra_requests) {
                                checker.err(format!("{entry_ctx}:extra_count_mismatch"));
                            }
                            if extra_count != Some(row.new_requests.saturating_sub(1)) {
                                checker
                                    .err(format!("{entry_ctx}:extra_count_new_requests_mismatch"));
                            }
                        }
                        None => checker.err(format!("{entry_ctx}:turn_out_of_range")),
                    }
                }
            }
            if let Some(requests) = arr_field(entry_obj, "requests", &entry_ctx, checker) {
                if extra_count
                    .map(|count| count as usize != requests.len())
                    .unwrap_or(false)
                {
                    checker.err(format!("{entry_ctx}:requests_length_mismatch"));
                }
                for (request_index, request) in requests.iter().enumerate() {
                    let request_ctx = format!("{entry_ctx}:request[{request_index}]");
                    let request_obj = match request.as_object() {
                        Some(obj) => obj,
                        None => {
                            checker.err(format!("{request_ctx}:not_object"));
                            continue;
                        }
                    };
                    let request_turn = u64_field(request_obj, "last_turn", &request_ctx, checker);
                    if let (Some(turn), Some(request_turn)) = (turn, request_turn) {
                        if request_turn != turn {
                            checker.err(format!("{request_ctx}:last_turn_mismatch"));
                        }
                    }
                    if let (Some(turn), Some(marker)) = (
                        turn,
                        str_field(request_obj, "request_marker", &request_ctx, checker),
                    ) {
                        if marker != format!("CTXMARK_{turn:04}") {
                            checker.err(format!("{request_ctx}:request_marker_mismatch"));
                        }
                    }
                    if let (Some(turn), Some(marker)) = (
                        turn,
                        str_field(request_obj, "response_marker", &request_ctx, checker),
                    ) {
                        if marker != format!("ENDREPLY{turn:04}") {
                            checker.err(format!("{request_ctx}:response_marker_mismatch"));
                        }
                    }
                    if u64_field(request_obj, "request_bytes", &request_ctx, checker) == Some(0) {
                        checker.err(format!("{request_ctx}:request_bytes_zero"));
                    }
                    if u64_field(request_obj, "response_bytes", &request_ctx, checker) == Some(0) {
                        checker.err(format!("{request_ctx}:response_bytes_zero"));
                    }
                }
            }
        }
        if rows_available && seen_turns != expected_turns {
            checker.err(format!(
                "{ctx}:extra_provider_request_turns_coverage_mismatch"
            ));
        }
        data.extra_turns_value = Some(Value::Array(entries.clone()));
    }

    // compaction accounting
    if let Some(compaction) = obj_field(obj, "compaction", ctx, checker) {
        let detected_drop = bool_field(compaction, "detected_by_request_bytes_drop", ctx, checker);
        let detected_events = bool_field(compaction, "detected_events", ctx, checker);
        let events = u64_field(compaction, "events", ctx, checker);
        let first_bytes = u64_field(compaction, "first_request_bytes", ctx, checker);
        let last_bytes = u64_field(compaction, "last_request_bytes", ctx, checker);
        let max_drop = u64_field(compaction, "max_request_bytes_drop", ctx, checker);
        let max_prompt = u64_field(compaction, "max_prompt_tokens_env", ctx, checker);
        let observed = bool_field(compaction, "observed", ctx, checker);
        let monotonic = bool_field(
            compaction,
            "request_bytes_monotonic_non_decreasing",
            ctx,
            checker,
        );
        let log_lines_total = u64_field(compaction, "log_lines_total", ctx, checker);
        let log_non_threshold = u64_field(compaction, "log_non_threshold_lines", ctx, checker);
        let log_warning = u64_field(compaction, "log_warning_lines", ctx, checker);
        let event_lines = u64_field(compaction, "session_event_lines_scanned", ctx, checker);
        let _ = (log_lines_total, log_non_threshold, event_lines);

        if let Some(rows) = &data.rows {
            if let (Some(first), Some(last)) = (rows.first(), rows.last()) {
                if first_bytes != Some(first.request_bytes) {
                    checker.err(format!("{ctx}:compaction_first_request_bytes_mismatch"));
                }
                if last_bytes != Some(last.request_bytes) {
                    checker.err(format!("{ctx}:compaction_last_request_bytes_mismatch"));
                }
            }
            let computed_max_drop = data
                .drops
                .iter()
                .map(|drop| drop.drop_bytes)
                .max()
                .unwrap_or(0);
            if max_drop != Some(computed_max_drop) {
                checker.err(format!("{ctx}:compaction_max_request_bytes_drop_mismatch"));
            }
            check_bool_eq(
                detected_drop,
                !data.drops.is_empty(),
                &format!("{ctx}:compaction_detected_by_drop_flag_mismatch"),
                checker,
            );
            check_bool_eq(
                monotonic,
                data.drops.is_empty(),
                &format!("{ctx}:compaction_monotonic_flag_mismatch"),
                checker,
            );
        }

        if let Some(array) = arr_field(compaction, "request_bytes_drop_events", ctx, checker) {
            if let Some(reported) = parse_reported_drops(array, ctx, checker) {
                if let Some(rows) = &data.rows {
                    let _ = rows;
                    if reported != data.drops {
                        checker.err(format!(
                            "{ctx}:compaction_request_bytes_drop_events_mismatch"
                        ));
                    }
                }
            }
        }

        let mut start_count: Option<u64> = None;
        let mut complete_count: Option<u64> = None;
        if let Some(event_counts) = obj_field(compaction, "event_counts", ctx, checker) {
            let mut sum: u64 = 0;
            let mut counts_valid = true;
            let mut keys = Vec::new();
            for (key, value) in event_counts {
                match value.as_u64() {
                    Some(count) => {
                        if count == 0 {
                            checker.err(format!("{ctx}:compaction_event_count_zero"));
                        }
                        sum = sum.saturating_add(count);
                        keys.push(key.clone());
                        if key == "session.compaction_start" {
                            start_count = Some(count);
                        }
                        if key == "session.compaction_complete" {
                            complete_count = Some(count);
                        }
                    }
                    None => {
                        counts_valid = false;
                        checker.err(format!("{ctx}:compaction_event_count_not_integer"));
                    }
                }
            }
            if counts_valid && events != Some(sum) {
                checker.err(format!("{ctx}:compaction_events_sum_mismatch"));
            }
            if let Some(event_types) =
                required_string_array(compaction, "event_types", ctx, checker)
            {
                if event_types.len() != keys.len()
                    || !event_types
                        .iter()
                        .all(|item| event_counts.contains_key(item))
                {
                    checker.err(format!("{ctx}:compaction_event_types_mismatch"));
                }
            }
            if let Some(events) = events {
                if events > 0 {
                    match (start_count, complete_count) {
                        (Some(start), Some(complete))
                            if start > 0 && complete > 0 && start == complete => {}
                        _ => checker.err(format!("{ctx}:compaction_event_pair_incomplete")),
                    }
                } else if !event_counts.is_empty() {
                    checker.err(format!("{ctx}:compaction_event_counts_without_events"));
                }
            }
            check_bool_eq(
                detected_events,
                events.map(|value| value > 0).unwrap_or(false),
                &format!("{ctx}:compaction_detected_events_flag_mismatch"),
                checker,
            );
            if let Some(complete) = complete_count {
                if let Some(row_extra) = extra_from_rows {
                    if complete != row_extra {
                        checker.err(format!("{ctx}:compaction_extra_request_count_mismatch"));
                    }
                }
                if complete as usize != data.drops.len() {
                    checker.err(format!("{ctx}:compaction_drop_count_mismatch"));
                }
            } else if let Some(row_extra) = extra_from_rows {
                if row_extra != 0 {
                    checker.err(format!("{ctx}:compaction_missing_for_extra_requests"));
                }
            }
            if !data.drops.is_empty() && events == Some(0) {
                checker.err(format!("{ctx}:compaction_drop_without_events"));
            }
        }
        if let Some(top_prompt) = data.max_prompt_tokens_env {
            if max_prompt.map(|value| value != top_prompt).unwrap_or(false) {
                checker.err(format!("{ctx}:compaction_max_prompt_tokens_mismatch"));
            }
        }
        let observed_expected = events.map(|value| value > 0).unwrap_or(false)
            || log_warning.map(|value| value > 0).unwrap_or(false)
            || !data.drops.is_empty();
        check_bool_eq(
            observed,
            observed_expected,
            &format!("{ctx}:compaction_observed_flag_mismatch"),
            checker,
        );
        let mut accounting = Map::new();
        for key in [
            "detected_by_request_bytes_drop",
            "detected_events",
            "event_counts",
            "event_types",
            "events",
            "first_request_bytes",
            "last_request_bytes",
            "max_prompt_tokens_env",
            "max_request_bytes_drop",
            "observed",
            "request_bytes_drop_events",
            "request_bytes_monotonic_non_decreasing",
        ] {
            if let Some(value) = compaction.get(key) {
                accounting.insert(key.to_string(), value.clone());
            }
        }
        data.compaction_accounting_value = Some(Value::Object(accounting));
    }

    // Independently recomputed peaks / last turn, compared with reported values.
    if let Some(rows) = &data.rows {
        let peak_pss = rows.iter().map(|row| row.pss_kib).max().unwrap_or(0);
        let peak_rss = rows.iter().map(|row| row.rss_kib).max().unwrap_or(0);
        match obj.get("peak_pss_kib") {
            None => checker.miss(format!("{ctx}:reported_peak_pss_kib_missing")),
            Some(value) => match value.as_u64() {
                Some(reported) => {
                    if reported != peak_pss {
                        checker.err(format!("{ctx}:reported_peak_pss_kib_mismatch_rows"));
                    }
                    data.reported_peak_pss = Some(reported);
                }
                None => checker.err(format!("{ctx}:peak_pss_kib_not_nonnegative_integer")),
            },
        }
        match obj.get("peak_rss_kib") {
            None => checker.miss(format!("{ctx}:reported_peak_rss_kib_missing")),
            Some(value) => match value.as_u64() {
                Some(reported) => {
                    if reported != peak_rss {
                        checker.err(format!("{ctx}:reported_peak_rss_kib_mismatch_rows"));
                    }
                    data.reported_peak_rss = Some(reported);
                }
                None => checker.err(format!("{ctx}:peak_rss_kib_not_nonnegative_integer")),
            },
        }
        match obj.get("last_turn_pss_kib") {
            None => checker.miss(format!("{ctx}:reported_last_turn_pss_kib_missing")),
            Some(value) => match value.as_u64() {
                Some(reported) => {
                    if Some(reported) != rows.last().map(|row| row.pss_kib) {
                        checker.err(format!("{ctx}:reported_last_turn_pss_kib_mismatch_rows"));
                    }
                    data.reported_last_pss = Some(reported);
                }
                None => checker.err(format!("{ctx}:last_turn_pss_kib_not_nonnegative_integer")),
            },
        }
    }

    // Checkpoints: optional for analytics, but absence is flagged as missing data.
    match obj.get("checkpoints") {
        None => checker.miss(format!("{ctx}:checkpoints_missing")),
        Some(value) => match value.as_array() {
            None => checker.err(format!("{ctx}:checkpoints_not_array")),
            Some(checkpoints) => {
                if checkpoints.is_empty() {
                    checker.miss(format!("{ctx}:checkpoints_empty"));
                } else if let Some(rows) = &data.rows {
                    let mut previous_turn: Option<u64> = None;
                    let mut previous_elapsed: Option<f64> = None;
                    for (index, checkpoint) in checkpoints.iter().enumerate() {
                        let checkpoint_ctx = format!("{ctx}:checkpoint[{index}]");
                        let checkpoint_obj = match checkpoint.as_object() {
                            Some(obj) => obj,
                            None => {
                                checker.err(format!("{checkpoint_ctx}:not_object"));
                                continue;
                            }
                        };
                        let turn = u64_field(checkpoint_obj, "turn", &checkpoint_ctx, checker);
                        let turns_completed =
                            u64_field(checkpoint_obj, "turns_completed", &checkpoint_ctx, checker);
                        let request_total =
                            u64_field(checkpoint_obj, "request_total", &checkpoint_ctx, checker);
                        let response_total =
                            u64_field(checkpoint_obj, "response_total", &checkpoint_ctx, checker);
                        let elapsed =
                            f64_field(checkpoint_obj, "elapsed_s", &checkpoint_ctx, checker);
                        let pss = u64_field(checkpoint_obj, "pss_kib", &checkpoint_ctx, checker);
                        let rss = u64_field(checkpoint_obj, "rss_kib", &checkpoint_ctx, checker);
                        let processes =
                            u64_field(checkpoint_obj, "processes", &checkpoint_ctx, checker);
                        let last_request = u64_field(
                            checkpoint_obj,
                            "last_request_bytes",
                            &checkpoint_ctx,
                            checker,
                        );
                        if let Some(turn) = turn {
                            if let Some(previous) = previous_turn {
                                if turn <= previous {
                                    checker.err(format!("{checkpoint_ctx}:turn_not_increasing"));
                                }
                            }
                            previous_turn = Some(turn);
                            match rows.get(turn as usize) {
                                Some(row) => {
                                    if turns_completed != Some(turn + 1) {
                                        checker.err(format!(
                                            "{checkpoint_ctx}:turns_completed_mismatch"
                                        ));
                                    }
                                    if pss != Some(row.pss_kib) {
                                        checker.err(format!("{checkpoint_ctx}:pss_mismatch"));
                                    }
                                    if rss != Some(row.rss_kib) {
                                        checker.err(format!("{checkpoint_ctx}:rss_mismatch"));
                                    }
                                    if processes != Some(row.processes) {
                                        checker.err(format!("{checkpoint_ctx}:processes_mismatch"));
                                    }
                                    if last_request != Some(row.request_bytes) {
                                        checker.err(format!(
                                            "{checkpoint_ctx}:last_request_bytes_mismatch"
                                        ));
                                    }
                                    let cumulative: u64 = rows[..=turn as usize]
                                        .iter()
                                        .map(|item| item.new_requests)
                                        .fold(0u64, u64::saturating_add);
                                    if request_total != Some(cumulative) {
                                        checker.err(format!(
                                            "{checkpoint_ctx}:request_total_mismatch"
                                        ));
                                    }
                                    if response_total != Some(cumulative) {
                                        checker.err(format!(
                                            "{checkpoint_ctx}:response_total_mismatch"
                                        ));
                                    }
                                }
                                None => checker.err(format!("{checkpoint_ctx}:turn_out_of_range")),
                            }
                        }
                        if let Some(elapsed) = elapsed {
                            if let Some(previous) = previous_elapsed {
                                if elapsed < previous {
                                    checker.err(format!("{checkpoint_ctx}:elapsed_not_monotonic"));
                                }
                            }
                            previous_elapsed = Some(elapsed);
                        }
                    }
                    if let Some(last) = checkpoints.last().and_then(Value::as_object) {
                        if let Some(last_turn) = last.get("turn").and_then(Value::as_u64) {
                            if last_turn + 1 != rows.len() as u64 {
                                checker.err(format!("{ctx}:final_checkpoint_not_last_turn"));
                            }
                        }
                        if let (Some(checkpoint_elapsed), Some(total_elapsed)) = (
                            last.get("elapsed_s").and_then(Value::as_f64),
                            data.elapsed_s,
                        ) {
                            if checkpoint_elapsed > total_elapsed + 1e-6 {
                                checker.err(format!("{ctx}:checkpoint_elapsed_exceeds_total"));
                            }
                        }
                    }
                }
            }
        },
    }

    data
}

fn validate_pair(default_arm: &ArmData, optimize_arm: &ArmData, checker: &mut Checker) {
    let compare_u64 = |left: Option<u64>, right: Option<u64>, code: &str, checker: &mut Checker| {
        if let (Some(left), Some(right)) = (left, right) {
            if left != right {
                checker.err(code);
            }
        }
    };
    let compare_f64 = |left: Option<f64>, right: Option<f64>, code: &str, checker: &mut Checker| {
        if let (Some(left), Some(right)) = (left, right) {
            if (left - right).abs() > 1e-9 {
                checker.err(code);
            }
        }
    };
    compare_u64(
        default_arm.n,
        optimize_arm.n,
        "pair:turns_requested_mismatch",
        checker,
    );
    compare_u64(
        default_arm.lines_per_response,
        optimize_arm.lines_per_response,
        "pair:lines_per_response_mismatch",
        checker,
    );
    compare_u64(
        default_arm.max_prompt_tokens_env,
        optimize_arm.max_prompt_tokens_env,
        "pair:max_prompt_tokens_env_mismatch",
        checker,
    );
    compare_u64(
        default_arm.max_output_tokens_env,
        optimize_arm.max_output_tokens_env,
        "pair:max_output_tokens_env_mismatch",
        checker,
    );
    compare_f64(
        default_arm.arm_limit_seconds,
        optimize_arm.arm_limit_seconds,
        "pair:arm_limit_seconds_mismatch",
        checker,
    );
    compare_f64(
        default_arm.settle_s,
        optimize_arm.settle_s,
        "pair:settle_s_mismatch",
        checker,
    );
    if default_arm.model.is_some()
        && optimize_arm.model.is_some()
        && default_arm.model != optimize_arm.model
    {
        checker.err("pair:model_mismatch");
    }
    if let (Some(left), Some(right)) = (&default_arm.rows, &optimize_arm.rows) {
        if left.len() != right.len() {
            checker.err("pair:row_count_mismatch");
        } else {
            for index in 0..left.len() {
                let d = &left[index];
                let o = &right[index];
                let row_ctx = format!("pair:turn_{index}");
                if d.turn != o.turn {
                    checker.err(format!("{row_ctx}:turn_mismatch"));
                }
                if d.request_marker != o.request_marker {
                    checker.err(format!("{row_ctx}:request_marker_mismatch"));
                }
                if d.response_marker != o.response_marker || d.visible_marker != o.visible_marker {
                    checker.err(format!("{row_ctx}:response_or_visible_marker_mismatch"));
                }
                if d.request_marker_in_body != o.request_marker_in_body
                    || !d.request_marker_in_body
                    || !o.request_marker_in_body
                {
                    checker.err(format!("{row_ctx}:request_marker_in_body_mismatch"));
                }
                if d.visible_ok != o.visible_ok || !d.visible_ok || !o.visible_ok {
                    checker.err(format!("{row_ctx}:visible_ok_mismatch"));
                }
                if d.new_requests != o.new_requests
                    || d.extra_requests != o.extra_requests
                    || d.request_bytes != o.request_bytes
                    || d.response_bytes != o.response_bytes
                    || d.server_response_count != o.server_response_count
                {
                    checker.err(format!("{row_ctx}:request_response_accounting_mismatch"));
                }
            }
        }
    }
    if let (Some(left), Some(right)) = (&default_arm.counts_value, &optimize_arm.counts_value) {
        if left != right {
            checker.err("pair:counts_distinct_mismatch");
        }
    }
    if let (Some(left), Some(right)) = (&default_arm.evidence_value, &optimize_arm.evidence_value) {
        if left != right {
            checker.err("pair:request_response_evidence_mismatch");
        }
    }
    if let (Some(left), Some(right)) = (
        &default_arm.extra_turns_value,
        &optimize_arm.extra_turns_value,
    ) {
        if left != right {
            checker.err("pair:extra_provider_request_turns_mismatch");
        }
    }
    if let (Some(left), Some(right)) = (
        &default_arm.compaction_accounting_value,
        &optimize_arm.compaction_accounting_value,
    ) {
        if left != right {
            checker.err("pair:compaction_accounting_mismatch");
        }
    }
}

fn round4(value: f64) -> Option<f64> {
    if value.is_finite() {
        Some((value * 10_000.0).round() / 10_000.0)
    } else {
        None
    }
}

fn round6(value: f64) -> Option<f64> {
    if value.is_finite() {
        Some((value * 1_000_000.0).round() / 1_000_000.0)
    } else {
        None
    }
}

fn ratio_value(numerator: f64, denominator: f64) -> Option<f64> {
    if denominator > 0.0 {
        round6(numerator / denominator)
    } else {
        None
    }
}

fn pct_value(numerator: f64, denominator: f64) -> Option<f64> {
    if denominator > 0.0 {
        round4(numerator / denominator * 100.0)
    } else {
        None
    }
}

fn json_number_option(value: Option<f64>) -> Value {
    value.map(Value::from).unwrap_or(Value::Null)
}

fn json_u64_option(value: Option<u64>) -> Value {
    value.map(Value::from).unwrap_or(Value::Null)
}

fn median(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted: Vec<f64> = values.to_vec();
    sorted.sort_by(|left, right| left.partial_cmp(right).unwrap_or(Ordering::Equal));
    let middle = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        Some(sorted[middle])
    } else {
        Some((sorted[middle - 1] + sorted[middle]) / 2.0)
    }
}

fn ratio_stats(values: &[f64]) -> Value {
    if values.is_empty() {
        return Value::Null;
    }
    let min = values.iter().cloned().fold(f64::INFINITY, f64::min);
    let max = values.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    let mean = values.iter().sum::<f64>() / values.len() as f64;
    json!({
        "count": values.len(),
        "min": round6(min),
        "median": median(values).and_then(round6),
        "mean": round6(mean),
        "max": round6(max),
    })
}

fn peak_metrics(rows: &[Row]) -> Value {
    let mut peak_pss = 0u64;
    let mut peak_pss_turn = 0usize;
    let mut peak_rss = 0u64;
    let mut peak_rss_turn = 0usize;
    let mut peak_anon = 0u64;
    let mut peak_anon_turn = 0usize;
    let mut peak_file = 0u64;
    let mut peak_file_turn = 0usize;
    for (index, row) in rows.iter().enumerate() {
        if row.pss_kib > peak_pss {
            peak_pss = row.pss_kib;
            peak_pss_turn = index;
        }
        if row.rss_kib > peak_rss {
            peak_rss = row.rss_kib;
            peak_rss_turn = index;
        }
        if row.pss_anon_kib > peak_anon {
            peak_anon = row.pss_anon_kib;
            peak_anon_turn = index;
        }
        if row.pss_file_kib > peak_file {
            peak_file = row.pss_file_kib;
            peak_file_turn = index;
        }
    }
    json!({
        "pss_kib": peak_pss,
        "pss_turn": peak_pss_turn,
        "rss_kib": peak_rss,
        "rss_turn": peak_rss_turn,
        "pss_anon_kib": peak_anon,
        "pss_anon_turn": peak_anon_turn,
        "pss_file_kib": peak_file,
        "pss_file_turn": peak_file_turn,
    })
}

fn min_max_last(values: &[(usize, u64)]) -> Value {
    if values.is_empty() {
        return Value::Null;
    }
    let first = values[0];
    let last = *values.last().unwrap();
    let mut min = values[0];
    let mut max = values[0];
    for &(turn, value) in values {
        if value < min.1 {
            min = (turn, value);
        }
        if value > max.1 {
            max = (turn, value);
        }
    }
    json!({
        "first_turn": first.0,
        "first": first.1,
        "min_turn": min.0,
        "min": min.1,
        "max_turn": max.0,
        "max": max.1,
        "last_turn": last.0,
        "last": last.1,
    })
}

fn max_with_turn(values: &[(usize, u64)]) -> Option<(usize, u64)> {
    values
        .iter()
        .cloned()
        .max_by(|left, right| left.1.cmp(&right.1).then(left.0.cmp(&right.0)))
}

fn compaction_retention_for_arm(
    ctx: &str,
    rows: &[Row],
    drops: &[DropEvent],
    checker: &mut Checker,
) -> Value {
    if drops.is_empty() {
        checker.miss(format!(
            "{ctx}:compaction_not_observed_retention_unavailable"
        ));
        return Value::Null;
    }
    let mut compactions = Vec::new();
    for (index, drop) in drops.iter().enumerate() {
        let pre_end = drop.from_turn as usize;
        let post_start = drop.turn as usize;
        if pre_end >= rows.len() || post_start >= rows.len() {
            checker.err(format!("{ctx}:compaction_retention_turn_out_of_range"));
            continue;
        }
        let post_end = drops
            .get(index + 1)
            .map(|next| next.from_turn as usize)
            .unwrap_or(rows.len().saturating_sub(1))
            .min(rows.len().saturating_sub(1))
            .max(post_start);
        let pre_rows = &rows[..=pre_end];
        let pre_pss: Vec<(usize, u64)> = pre_rows
            .iter()
            .enumerate()
            .map(|(turn, row)| (turn, row.pss_kib))
            .collect();
        let pre_anon: Vec<(usize, u64)> = pre_rows
            .iter()
            .enumerate()
            .map(|(turn, row)| (turn, row.pss_anon_kib))
            .collect();
        let pre_rss: Vec<(usize, u64)> = pre_rows
            .iter()
            .enumerate()
            .map(|(turn, row)| (turn, row.rss_kib))
            .collect();
        let post_pss: Vec<(usize, u64)> = rows[post_start..=post_end]
            .iter()
            .enumerate()
            .map(|(offset, row)| (post_start + offset, row.pss_kib))
            .collect();
        let post_anon: Vec<(usize, u64)> = rows[post_start..=post_end]
            .iter()
            .enumerate()
            .map(|(offset, row)| (post_start + offset, row.pss_anon_kib))
            .collect();
        let post_rss: Vec<(usize, u64)> = rows[post_start..=post_end]
            .iter()
            .enumerate()
            .map(|(offset, row)| (post_start + offset, row.rss_kib))
            .collect();

        let pre_last_pss = pre_pss.last().map(|item| item.1).unwrap_or(0);
        let pre_peak_pss = max_with_turn(&pre_pss).map(|item| item.1).unwrap_or(0);
        let pre_last_anon = pre_anon.last().map(|item| item.1).unwrap_or(0);
        let pre_peak_anon = max_with_turn(&pre_anon).map(|item| item.1).unwrap_or(0);
        let pre_last_rss = pre_rss.last().map(|item| item.1).unwrap_or(0);
        let pre_peak_rss = max_with_turn(&pre_rss).map(|item| item.1).unwrap_or(0);

        let post = |values: &[(usize, u64)]| -> Value { min_max_last(values) };
        let post_pss_min = post_pss.iter().cloned().min_by_key(|item| item.1);
        let post_pss_max = post_pss.iter().cloned().max_by_key(|item| item.1);
        let post_anon_min = post_anon.iter().cloned().min_by_key(|item| item.1);
        let post_anon_max = post_anon.iter().cloned().max_by_key(|item| item.1);
        let post_rss_min = post_rss.iter().cloned().min_by_key(|item| item.1);
        let post_rss_max = post_rss.iter().cloned().max_by_key(|item| item.1);
        let post_pss_first = post_pss.first().map(|item| item.1).unwrap_or(0);
        let post_pss_last = post_pss.last().map(|item| item.1).unwrap_or(0);
        let post_anon_first = post_anon.first().map(|item| item.1).unwrap_or(0);
        let post_anon_last = post_anon.last().map(|item| item.1).unwrap_or(0);
        let post_rss_first = post_rss.first().map(|item| item.1).unwrap_or(0);
        let post_rss_last = post_rss.last().map(|item| item.1).unwrap_or(0);
        let post_pss_min_value = post_pss_min.map(|item| item.1).unwrap_or(0);
        let post_anon_min_value = post_anon_min.map(|item| item.1).unwrap_or(0);
        let post_rss_min_value = post_rss_min.map(|item| item.1).unwrap_or(0);
        compactions.push(json!({
            "from_turn": drop.from_turn,
            "drop_turn": drop.turn,
            "window_end_turn": post_end,
            "drop_bytes": drop.drop_bytes,
            "pre": {
                "last_turn": pre_end,
                "last_pss_kib": pre_last_pss,
                "peak_pss_kib": pre_peak_pss,
                "last_pss_anon_kib": pre_last_anon,
                "peak_pss_anon_kib": pre_peak_anon,
                "last_rss_kib": pre_last_rss,
                "peak_rss_kib": pre_peak_rss,
            },
            "post": {
                "pss_kib": {
                    "first": post_pss_first,
                    "min": post_pss_min_value,
                    "max": post_pss_max.map(|item| item.1).unwrap_or(0),
                    "last": post_pss_last,
                    "min_turn": post_pss_min.map(|item| item.0).map(Value::from).unwrap_or(Value::Null),
                    "max_turn": post_pss_max.map(|item| item.0).map(Value::from).unwrap_or(Value::Null),
                },
                "pss_anon_kib": {
                    "first": post_anon_first,
                    "min": post_anon_min_value,
                    "max": post_anon_max.map(|item| item.1).unwrap_or(0),
                    "last": post_anon_last,
                    "min_turn": post_anon_min.map(|item| item.0).map(Value::from).unwrap_or(Value::Null),
                    "max_turn": post_anon_max.map(|item| item.0).map(Value::from).unwrap_or(Value::Null),
                },
                "rss_kib": {
                    "first": post_rss_first,
                    "min": post_rss_min_value,
                    "max": post_rss_max.map(|item| item.1).unwrap_or(0),
                    "last": post_rss_last,
                    "min_turn": post_rss_min.map(|item| item.0).map(Value::from).unwrap_or(Value::Null),
                    "max_turn": post_rss_max.map(|item| item.0).map(Value::from).unwrap_or(Value::Null),
                },
            },
            "retention_pct": {
                "pss_first_over_pre_last": json_number_option(pct_value(post_pss_first as f64, pre_last_pss as f64)),
                "pss_min_over_pre_peak": json_number_option(pct_value(post_pss_min_value as f64, pre_peak_pss as f64)),
                "pss_last_over_pre_last": json_number_option(pct_value(post_pss_last as f64, pre_last_pss as f64)),
                "pss_anon_first_over_pre_last": json_number_option(pct_value(post_anon_first as f64, pre_last_anon as f64)),
                "pss_anon_min_over_pre_peak": json_number_option(pct_value(post_anon_min_value as f64, pre_peak_anon as f64)),
                "pss_anon_last_over_pre_last": json_number_option(pct_value(post_anon_last as f64, pre_last_anon as f64)),
                "rss_first_over_pre_last": json_number_option(pct_value(post_rss_first as f64, pre_last_rss as f64)),
                "rss_min_over_pre_peak": json_number_option(pct_value(post_rss_min_value as f64, pre_peak_rss as f64)),
                "rss_last_over_pre_last": json_number_option(pct_value(post_rss_last as f64, pre_last_rss as f64)),
            },
            "post_pss": post(&post_pss),
        }));
    }
    json!({
        "compaction_count": drops.len(),
        "compactions": compactions,
    })
}

fn first_compaction_post_metrics(arm: &ArmData) -> Option<(u64, u64, u64)> {
    let rows = arm.rows.as_ref()?;
    let drop = arm.drops.first()?;
    let post_start = drop.turn as usize;
    if post_start >= rows.len() {
        return None;
    }
    let post = &rows[post_start..];
    let min_pss_anon = post.iter().map(|row| row.pss_anon_kib).min().unwrap_or(0);
    let min_pss = post.iter().map(|row| row.pss_kib).min().unwrap_or(0);
    let max_pss_anon = post.iter().map(|row| row.pss_anon_kib).max().unwrap_or(0);
    Some((min_pss_anon, min_pss, max_pss_anon))
}

const GOV_RESEARCH: &str =
    "J12 governor: native Rust hysteresis adaptive V8 memory saver vs default";
const GOV_ENGINE_SHA256: &str = "39fc8a2de280e91d00d836e330ab744b9b95f5ecbeac6464a69b75676b46ca8f";
const GOV_PRELOAD_SHA256: &str = "82207726b9c4b04da2c00054dd215a298682a82ff0fc3baf8d90c325398f9258";
const GOV_WRAPPER_SHA256: &str = "b54434a03d548d76a93471c02fd1c790d7c57db960b7ca94b4d2e6b1aa280aa9";
const GOV_ADDON_SHA256: &str = "1acf7195d58e431e554c9fe095b9aad9848688c244fb8c9a7fe91052c511d6c9";
const GOV_TURNS: u64 = 100;
const GOV_LINES: u64 = 1000;
const GOV_MAX_PROMPT_TOKENS: u64 = 1_000_000;
const GOV_HIGH_BYTES: u64 = 560 * 1024 * 1024;
const GOV_LOW_BYTES: u64 = 460 * 1024 * 1024;
const GOV_MAX_DUTY_MS: u64 = 4_000;
const GOV_COOLDOWN_MS: u64 = 15_000;
const GOV_INTERVAL_MS: u64 = 250;

const GOV_DIRECT_SNAPSHOT_KEYS: [&str; 20] = [
    "completed",
    "timed_out",
    "failure",
    "turns_requested",
    "turns_completed",
    "lines_per_response",
    "max_prompt_tokens_env",
    "elapsed_s",
    "peak_pss_kib",
    "peak_rss_kib",
    "last_turn_pss_kib",
    "baseline_memory",
    "close",
    "observed_output_markers",
    "missing_markers",
    "counts_distinct",
    "request_response_evidence",
    "workspace",
    "completion_checks",
    "partial_preserved",
];

const GOV_COMPACTION_SNAPSHOT_KEYS: [&str; 6] = [
    "observed",
    "events",
    "event_counts",
    "request_bytes_drop_events",
    "first_request_bytes",
    "last_request_bytes",
];

const GOV_GATE_KEYS: [&str; 10] = [
    "visible_marker_rows_equal",
    "request_response_rows_equal",
    "compaction_observed_equal",
    "both_clean_exit",
    "both_completed",
    "peak_pss_reduction_at_least_25pct",
    "elapsed_increase_at_most_15pct",
    "adaptive_child_coverage",
    "child_high_triggers_positive",
    "all_stats_numeric",
];

struct GovernorAuditRequest<'a> {
    summary_text: &'a str,
    summary_name: &'a str,
    runtime_dir: Option<&'a Path>,
}

#[derive(Clone)]
struct RuntimeRecord {
    raw: Map<String, Value>,
    pid: u64,
    ppid: u64,
    main_thread: u64,
    worker_thread: u64,
    addon_loaded: u64,
    init_status: u64,
    unsupported_engine: u64,
    load_error: u64,
    init_error: u64,
    sample_errors: u64,
    timer_unref: u64,
    samples: u64,
    high_triggers: u64,
    low_restores: u64,
    duty_restores: u64,
    cooldown_blocks: u64,
    cooldown_expirations: u64,
    manual_restores: u64,
    exit_restores: u64,
    apply_on_ok: u64,
    apply_off_ok: u64,
    apply_failures: u64,
    active_ms_total: u64,
    max_active_ms: u64,
    cooldown_ms_total: u64,
    peak_pressure_bytes: u64,
    peak_heap_used_bytes: u64,
    peak_heap_total_bytes: u64,
    peak_external_bytes: u64,
    peak_anon_bytes: u64,
    last_pressure_bytes: u64,
    last_heap_used_bytes: u64,
    last_heap_total_bytes: u64,
    last_external_bytes: u64,
    last_anon_bytes: u64,
    state: u64,
    mode: u64,
    enabled: u64,
    high_bytes: u64,
    low_bytes: u64,
    max_duty_ms: u64,
    cooldown_ms: u64,
    interval_ms: u64,
}

fn runtime_record_from_object(
    raw: &Map<String, Value>,
    ctx: &str,
    checker: &mut Checker,
) -> Option<RuntimeRecord> {
    macro_rules! field {
        ($name:literal) => {
            u64_field(raw, $name, ctx, checker)
        };
    }
    let pid = field!("pid");
    let ppid = field!("ppid");
    let main_thread = field!("main_thread");
    let worker_thread = field!("worker_thread");
    let addon_loaded = field!("addon_loaded");
    let init_status = field!("init_status");
    let unsupported_engine = field!("unsupported_engine");
    let load_error = field!("load_error");
    let init_error = field!("init_error");
    let sample_errors = field!("sample_errors");
    let timer_unref = field!("timer_unref");
    let samples = field!("samples");
    let high_triggers = field!("high_triggers");
    let low_restores = field!("low_restores");
    let duty_restores = field!("duty_restores");
    let cooldown_blocks = field!("cooldown_blocks");
    let cooldown_expirations = field!("cooldown_expirations");
    let manual_restores = field!("manual_restores");
    let exit_restores = field!("exit_restores");
    let apply_on_ok = field!("apply_on_ok");
    let apply_off_ok = field!("apply_off_ok");
    let apply_failures = field!("apply_failures");
    let active_ms_total = field!("active_ms_total");
    let max_active_ms = field!("max_active_ms");
    let cooldown_ms_total = field!("cooldown_ms_total");
    let peak_pressure_bytes = field!("peak_pressure_bytes");
    let peak_heap_used_bytes = field!("peak_heap_used_bytes");
    let peak_heap_total_bytes = field!("peak_heap_total_bytes");
    let peak_external_bytes = field!("peak_external_bytes");
    let peak_anon_bytes = field!("peak_anon_bytes");
    let last_pressure_bytes = field!("last_pressure_bytes");
    let last_heap_used_bytes = field!("last_heap_used_bytes");
    let last_heap_total_bytes = field!("last_heap_total_bytes");
    let last_external_bytes = field!("last_external_bytes");
    let last_anon_bytes = field!("last_anon_bytes");
    let state = field!("state");
    let mode = field!("mode");
    let enabled = field!("enabled");
    let high_bytes = field!("high_bytes");
    let low_bytes = field!("low_bytes");
    let max_duty_ms = field!("max_duty_ms");
    let cooldown_ms = field!("cooldown_ms");
    let interval_ms = field!("interval_ms");

    let values = [
        pid,
        ppid,
        main_thread,
        worker_thread,
        addon_loaded,
        init_status,
        unsupported_engine,
        load_error,
        init_error,
        sample_errors,
        timer_unref,
        samples,
        high_triggers,
        low_restores,
        duty_restores,
        cooldown_blocks,
        cooldown_expirations,
        manual_restores,
        exit_restores,
        apply_on_ok,
        apply_off_ok,
        apply_failures,
        active_ms_total,
        max_active_ms,
        cooldown_ms_total,
        peak_pressure_bytes,
        peak_heap_used_bytes,
        peak_heap_total_bytes,
        peak_external_bytes,
        peak_anon_bytes,
        last_pressure_bytes,
        last_heap_used_bytes,
        last_heap_total_bytes,
        last_external_bytes,
        last_anon_bytes,
        state,
        mode,
        enabled,
        high_bytes,
        low_bytes,
        max_duty_ms,
        cooldown_ms,
        interval_ms,
    ];
    if values.iter().any(|value| value.is_none()) {
        return None;
    }
    Some(RuntimeRecord {
        raw: raw.clone(),
        pid: pid.unwrap_or(0),
        ppid: ppid.unwrap_or(0),
        main_thread: main_thread.unwrap_or(0),
        worker_thread: worker_thread.unwrap_or(0),
        addon_loaded: addon_loaded.unwrap_or(0),
        init_status: init_status.unwrap_or(0),
        unsupported_engine: unsupported_engine.unwrap_or(0),
        load_error: load_error.unwrap_or(0),
        init_error: init_error.unwrap_or(0),
        sample_errors: sample_errors.unwrap_or(0),
        timer_unref: timer_unref.unwrap_or(0),
        samples: samples.unwrap_or(0),
        high_triggers: high_triggers.unwrap_or(0),
        low_restores: low_restores.unwrap_or(0),
        duty_restores: duty_restores.unwrap_or(0),
        cooldown_blocks: cooldown_blocks.unwrap_or(0),
        cooldown_expirations: cooldown_expirations.unwrap_or(0),
        manual_restores: manual_restores.unwrap_or(0),
        exit_restores: exit_restores.unwrap_or(0),
        apply_on_ok: apply_on_ok.unwrap_or(0),
        apply_off_ok: apply_off_ok.unwrap_or(0),
        apply_failures: apply_failures.unwrap_or(0),
        active_ms_total: active_ms_total.unwrap_or(0),
        max_active_ms: max_active_ms.unwrap_or(0),
        cooldown_ms_total: cooldown_ms_total.unwrap_or(0),
        peak_pressure_bytes: peak_pressure_bytes.unwrap_or(0),
        peak_heap_used_bytes: peak_heap_used_bytes.unwrap_or(0),
        peak_heap_total_bytes: peak_heap_total_bytes.unwrap_or(0),
        peak_external_bytes: peak_external_bytes.unwrap_or(0),
        peak_anon_bytes: peak_anon_bytes.unwrap_or(0),
        last_pressure_bytes: last_pressure_bytes.unwrap_or(0),
        last_heap_used_bytes: last_heap_used_bytes.unwrap_or(0),
        last_heap_total_bytes: last_heap_total_bytes.unwrap_or(0),
        last_external_bytes: last_external_bytes.unwrap_or(0),
        last_anon_bytes: last_anon_bytes.unwrap_or(0),
        state: state.unwrap_or(0),
        mode: mode.unwrap_or(0),
        enabled: enabled.unwrap_or(0),
        high_bytes: high_bytes.unwrap_or(0),
        low_bytes: low_bytes.unwrap_or(0),
        max_duty_ms: max_duty_ms.unwrap_or(0),
        cooldown_ms: cooldown_ms.unwrap_or(0),
        interval_ms: interval_ms.unwrap_or(0),
    })
}

fn require(checker: &mut Checker, condition: bool, code: impl Into<String>) -> bool {
    if !condition {
        checker.err(code);
    }
    condition
}

fn runtime_record_value(record: &RuntimeRecord, role: &str) -> Value {
    json!({
        "role": role,
        "pid": record.pid,
        "ppid": record.ppid,
        "main_thread": record.main_thread,
        "worker_thread": record.worker_thread,
        "addon_loaded": record.addon_loaded,
        "init_status": record.init_status,
        "unsupported_engine": record.unsupported_engine,
        "load_error": record.load_error,
        "init_error": record.init_error,
        "sample_errors": record.sample_errors,
        "timer_unref": record.timer_unref,
        "samples": record.samples,
        "high_triggers": record.high_triggers,
        "low_restores": record.low_restores,
        "duty_restores": record.duty_restores,
        "cooldown_blocks": record.cooldown_blocks,
        "cooldown_expirations": record.cooldown_expirations,
        "manual_restores": record.manual_restores,
        "exit_restores": record.exit_restores,
        "apply_on_ok": record.apply_on_ok,
        "apply_off_ok": record.apply_off_ok,
        "apply_failures": record.apply_failures,
        "active_ms_total": record.active_ms_total,
        "max_active_ms": record.max_active_ms,
        "cooldown_ms_total": record.cooldown_ms_total,
        "peak_pressure_bytes": record.peak_pressure_bytes,
        "peak_heap_used_bytes": record.peak_heap_used_bytes,
        "peak_heap_total_bytes": record.peak_heap_total_bytes,
        "peak_external_bytes": record.peak_external_bytes,
        "peak_anon_bytes": record.peak_anon_bytes,
        "last_pressure_bytes": record.last_pressure_bytes,
        "last_heap_used_bytes": record.last_heap_used_bytes,
        "last_heap_total_bytes": record.last_heap_total_bytes,
        "last_external_bytes": record.last_external_bytes,
        "last_anon_bytes": record.last_anon_bytes,
        "state": record.state,
        "mode": record.mode,
        "enabled": record.enabled,
        "high_bytes": record.high_bytes,
        "low_bytes": record.low_bytes,
        "max_duty_ms": record.max_duty_ms,
        "cooldown_ms": record.cooldown_ms,
        "interval_ms": record.interval_ms,
    })
}

struct RuntimeValidation {
    records: Vec<RuntimeRecord>,
    parent: Option<RuntimeRecord>,
    child: Option<RuntimeRecord>,
    coverage: Value,
    all_numeric: bool,
    files_checked: bool,
    files_match: Option<bool>,
    no_errors: bool,
    exits_inactive: bool,
    child_triggers_positive: bool,
    frozen_ok: bool,
}

fn sort_records_by_tree(values: &mut [Value]) {
    values.sort_by_key(|value| {
        let obj = value.as_object();
        let ppid = obj
            .and_then(|map| map.get("ppid"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let pid = obj
            .and_then(|map| map.get("pid"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        (ppid, pid)
    });
}

fn validate_runtime_stats(
    summary: &Map<String, Value>,
    runtime_dir: Option<&Path>,
    checker: &mut Checker,
) -> RuntimeValidation {
    let mut records = Vec::new();
    let mut all_numeric = true;
    if let Some(array) = arr_field(
        summary,
        "runtime_stats_adaptive_processes",
        "governor",
        checker,
    ) {
        if array.is_empty() {
            checker.err("governor:runtime_stats_empty");
        }
        for (index, item) in array.iter().enumerate() {
            let ctx = format!("governor:runtime[{index}]");
            let obj = match item.as_object() {
                Some(obj) => obj,
                None => {
                    checker.err(format!("{ctx}:not_object"));
                    all_numeric = false;
                    continue;
                }
            };
            let numeric = obj.values().all(Value::is_number);
            if !numeric {
                all_numeric = false;
                checker.err(format!("{ctx}:non_numeric_value"));
            }
            let Some(record) = runtime_record_from_object(obj, &ctx, checker) else {
                continue;
            };
            if record.pid == 0 || record.ppid == 0 || record.pid == record.ppid {
                checker.err(format!("{ctx}:invalid_pid_relationship"));
            }
            require(
                checker,
                record.main_thread == 1 && record.worker_thread == 0,
                format!("{ctx}:not_main_thread_record"),
            );
            require(
                checker,
                record.addon_loaded == 1
                    && record.init_status == 1
                    && record.unsupported_engine == 0
                    && record.load_error == 0
                    && record.init_error == 0
                    && record.sample_errors == 0
                    && record.apply_failures == 0
                    && record.timer_unref == 1,
                format!("{ctx}:governor_errors_or_addon_not_loaded"),
            );
            require(
                checker,
                record.manual_restores == 0,
                format!("{ctx}:manual_restore_present"),
            );
            require(
                checker,
                record.mode == 0 && record.enabled == 0 && record.state == 0,
                format!("{ctx}:did_not_exit_inactive"),
            );
            require(checker, record.samples > 0, format!("{ctx}:no_samples"));
            require(
                checker,
                record.high_bytes == GOV_HIGH_BYTES
                    && record.low_bytes == GOV_LOW_BYTES
                    && record.max_duty_ms == GOV_MAX_DUTY_MS
                    && record.cooldown_ms == GOV_COOLDOWN_MS
                    && record.interval_ms == GOV_INTERVAL_MS,
                format!("{ctx}:frozen_settings_mismatch"),
            );
            let restores = record
                .low_restores
                .saturating_add(record.duty_restores)
                .saturating_add(record.manual_restores)
                .saturating_add(record.exit_restores);
            require(
                checker,
                record.apply_on_ok == record.high_triggers
                    && record.high_triggers == restores
                    && record.apply_off_ok == restores,
                format!("{ctx}:trigger_restore_accounting_mismatch"),
            );
            require(
                checker,
                record.active_ms_total >= record.max_active_ms,
                format!("{ctx}:active_ms_inconsistent"),
            );
            require(
                checker,
                record.peak_pressure_bytes >= record.peak_anon_bytes
                    && record.peak_pressure_bytes >= record.peak_heap_used_bytes
                    && record.peak_pressure_bytes >= record.peak_external_bytes
                    && record.peak_pressure_bytes >= record.last_pressure_bytes
                    && record.peak_heap_used_bytes >= record.last_heap_used_bytes
                    && record.peak_heap_total_bytes >= record.last_heap_total_bytes
                    && record.peak_external_bytes >= record.last_external_bytes
                    && record.peak_anon_bytes >= record.last_anon_bytes,
                format!("{ctx}:peak_last_bytes_inconsistent"),
            );
            let expected_last_pressure = record
                .last_heap_used_bytes
                .saturating_add(record.last_external_bytes)
                .max(record.last_anon_bytes);
            require(
                checker,
                record.last_pressure_bytes == expected_last_pressure,
                format!("{ctx}:last_pressure_formula_mismatch"),
            );
            records.push(record);
        }
    }

    // Build the process tree and child coverage independently of the summary.
    let mut unique_pids = std::collections::BTreeMap::new();
    for (index, record) in records.iter().enumerate() {
        if unique_pids.insert(record.pid, index).is_some() {
            checker.err("governor:runtime_duplicate_pid");
        }
    }
    require(
        checker,
        records.len() == 2,
        "governor:runtime_process_count_not_two",
    );
    let mut parent_index: Option<usize> = None;
    let mut child_index: Option<usize> = None;
    for (index, record) in records.iter().enumerate() {
        if !unique_pids.contains_key(&record.ppid) {
            if parent_index.is_some() {
                checker.err("governor:runtime_multiple_parent_roots");
            }
            parent_index = Some(index);
        }
    }
    if let Some(parent_idx) = parent_index {
        for (index, record) in records.iter().enumerate() {
            if index != parent_idx && record.ppid == records[parent_idx].pid {
                if child_index.is_some() {
                    checker.err("governor:runtime_multiple_children");
                }
                child_index = Some(index);
            }
        }
    }
    if parent_index.is_none() || child_index.is_none() || records.len() != 2 {
        checker.err("governor:runtime_process_tree_invalid");
    }
    let parent = parent_index.and_then(|index| records.get(index).cloned());
    let child = child_index.and_then(|index| records.get(index).cloned());

    // Recompute run_pair.py's coverage algorithm from records.
    let mut pairs: Vec<(&RuntimeRecord, &RuntimeRecord)> = Vec::new();
    for child_record in &records {
        if let Some(parent_idx) = unique_pids.get(&child_record.ppid) {
            let parent_record = &records[*parent_idx];
            if parent_record.pid != child_record.pid {
                pairs.push((parent_record, child_record));
            }
        }
    }
    let parent_child_pairs = pairs.len() as u64;
    let chosen = pairs
        .into_iter()
        .max_by_key(|(_, child_record)| (child_record.samples, child_record.pid));
    let coverage = match chosen {
        Some((parent_record, child_record)) => json!({
            "all_values_numeric": if all_numeric { 1 } else { 0 },
            "child_addon_loaded": child_record.addon_loaded,
            "child_coverage": 1,
            "child_duty_restores": child_record.duty_restores,
            "child_enabled_at_exit": child_record.enabled,
            "child_exit_restores": child_record.exit_restores,
            "child_high_triggers": child_record.high_triggers,
            "child_low_restores": child_record.low_restores,
            "child_mode_at_exit": child_record.mode,
            "child_ppid_matches_parent": if child_record.ppid == parent_record.pid { 1 } else { 0 },
            "child_samples": child_record.samples,
            "parent_child_pairs": parent_child_pairs,
            "parent_high_triggers": parent_record.high_triggers,
            "parent_samples": parent_record.samples,
            "processes_with_stats": records.len(),
        }),
        None => json!({
            "all_values_numeric": if all_numeric { 1 } else { 0 },
            "child_addon_loaded": 0,
            "child_coverage": 0,
            "child_duty_restores": 0,
            "child_enabled_at_exit": 0,
            "child_exit_restores": 0,
            "child_high_triggers": 0,
            "child_low_restores": 0,
            "child_mode_at_exit": 0,
            "child_ppid_matches_parent": 0,
            "child_samples": 0,
            "parent_child_pairs": 0,
            "parent_high_triggers": 0,
            "parent_samples": 0,
            "processes_with_stats": records.len(),
        }),
    };

    // Compare every recomputed coverage field against the summary claim.
    if let Some(claimed) = obj_field(summary, "child_coverage", "governor", checker) {
        let recomputed = coverage.as_object();
        let mut keys: Vec<String> = claimed.keys().cloned().collect();
        keys.sort();
        for key in keys {
            let left = claimed.get(&key);
            let right = recomputed.and_then(|map| map.get(&key));
            if left.is_none() || right.is_none() || left != right {
                checker.err(format!("governor:child_coverage_mismatch_{key}"));
            }
        }
        for key in [
            "all_values_numeric",
            "child_addon_loaded",
            "child_coverage",
            "child_duty_restores",
            "child_enabled_at_exit",
            "child_exit_restores",
            "child_high_triggers",
            "child_low_restores",
            "child_mode_at_exit",
            "child_ppid_matches_parent",
            "child_samples",
            "parent_child_pairs",
            "parent_high_triggers",
            "parent_samples",
            "processes_with_stats",
        ] {
            if claimed.get(key).is_none() {
                checker.err(format!("governor:child_coverage_missing_{key}"));
            }
        }
    }

    let child_triggers_positive = child
        .as_ref()
        .map(|record| record.high_triggers > 0 && record.apply_on_ok > 0)
        .unwrap_or(false);
    require(
        checker,
        child_triggers_positive,
        "governor:child_triggers_not_positive",
    );
    let child_loaded = child
        .as_ref()
        .map(|record| {
            record.addon_loaded == 1
                && record.init_status == 1
                && record.samples > 0
                && record.mode == 0
                && record.enabled == 0
                && record.state == 0
        })
        .unwrap_or(false);
    require(
        checker,
        child_loaded,
        "governor:child_not_active_observed_or_inactive_exit",
    );

    let no_errors = !records.is_empty()
        && records.iter().all(|record| {
            record.addon_loaded == 1
                && record.init_status == 1
                && record.unsupported_engine == 0
                && record.load_error == 0
                && record.init_error == 0
                && record.sample_errors == 0
                && record.apply_failures == 0
                && record.timer_unref == 1
                && record.apply_on_ok == record.high_triggers
                && record.high_triggers
                    == record
                        .low_restores
                        .saturating_add(record.duty_restores)
                        .saturating_add(record.manual_restores)
                        .saturating_add(record.exit_restores)
                && record.apply_off_ok
                    == record
                        .low_restores
                        .saturating_add(record.duty_restores)
                        .saturating_add(record.manual_restores)
                        .saturating_add(record.exit_restores)
        });
    let exits_inactive = !records.is_empty()
        && records
            .iter()
            .all(|record| record.mode == 0 && record.enabled == 0 && record.state == 0);
    let frozen_ok = !records.is_empty()
        && records.iter().all(|record| {
            record.high_bytes == GOV_HIGH_BYTES
                && record.low_bytes == GOV_LOW_BYTES
                && record.max_duty_ms == GOV_MAX_DUTY_MS
                && record.cooldown_ms == GOV_COOLDOWN_MS
                && record.interval_ms == GOV_INTERVAL_MS
        });

    // When the sibling adaptive_runtime directory exists, ensure the embedded
    // counters are the current files rather than stale or forged records.
    let mut files_checked = false;
    let mut files_match: Option<bool> = None;
    if let Some(directory) = runtime_dir {
        if directory.is_dir() {
            files_checked = true;
            let mut paths = Vec::new();
            match std::fs::read_dir(directory) {
                Ok(entries) => {
                    for entry in entries.flatten() {
                        let path = entry.path();
                        let name = path
                            .file_name()
                            .and_then(|name| name.to_str())
                            .unwrap_or_default();
                        if name.starts_with("governor-") && name.ends_with(".json") {
                            paths.push(path);
                        }
                    }
                }
                Err(_) => {
                    checker.err("governor:runtime_stats_dir_unreadable");
                }
            }
            paths.sort();
            let mut file_values = Vec::new();
            for path in &paths {
                match std::fs::read_to_string(path) {
                    Ok(text) => match serde_json::from_str::<Value>(&text) {
                        Ok(value) if value.is_object() => file_values.push(value),
                        _ => checker.err("governor:runtime_stats_file_invalid_json"),
                    },
                    Err(_) => checker.err("governor:runtime_stats_file_unreadable"),
                }
            }
            if paths.is_empty() {
                checker.err("governor:runtime_stats_files_missing");
                files_match = Some(false);
            } else {
                let mut embedded: Vec<Value> = records
                    .iter()
                    .map(|record| Value::Object(record.raw.clone()))
                    .collect();
                sort_records_by_tree(&mut embedded);
                sort_records_by_tree(&mut file_values);
                if embedded == file_values {
                    files_match = Some(true);
                } else {
                    files_match = Some(false);
                    checker.err("governor:runtime_stats_files_mismatch");
                }
            }
        }
    }

    RuntimeValidation {
        records,
        parent,
        child,
        coverage,
        all_numeric,
        files_checked,
        files_match,
        no_errors,
        exits_inactive,
        child_triggers_positive,
        frozen_ok,
    }
}

fn report_sequence(report: &Value, indices: &[usize]) -> Option<Vec<Vec<Value>>> {
    let rows = report.get("rows")?.as_array()?;
    let mut sequence = Vec::with_capacity(rows.len());
    for row in rows {
        let fields = row.as_array()?;
        let mut selected = Vec::with_capacity(indices.len());
        for &index in indices {
            selected.push(fields.get(index)?.clone());
        }
        sequence.push(selected);
    }
    Some(sequence)
}

fn report_bool(report: &Value, key: &str) -> Option<bool> {
    report.get(key)?.as_bool()
}

fn report_nested_bool(report: &Value, outer: &str, inner: &str) -> Option<bool> {
    report.get(outer)?.get(inner)?.as_bool()
}

fn report_u64(report: &Value, key: &str) -> Option<u64> {
    report.get(key)?.as_u64()
}

fn report_f64(report: &Value, key: &str) -> Option<f64> {
    report.get(key)?.as_f64()
}

fn round3(value: f64) -> Option<f64> {
    if value.is_finite() {
        Some((value * 1000.0).round() / 1000.0)
    } else {
        None
    }
}

fn signed_delta_u64(adaptive: u64, default: u64) -> i64 {
    (adaptive as i128 - default as i128).clamp(i64::MIN as i128, i64::MAX as i128) as i64
}

fn compare_snapshot_to_report(
    summary_arm: &Value,
    report: &Value,
    label: &str,
    checker: &mut Checker,
) -> bool {
    let summary_obj = match summary_arm.as_object() {
        Some(obj) => obj,
        None => {
            checker.err(format!("governor:{label}_summary_not_object"));
            return false;
        }
    };
    let report_obj = match report.as_object() {
        Some(obj) => obj,
        None => {
            checker.err(format!("governor:{label}_report_not_object"));
            return false;
        }
    };
    let mut ok = true;
    for key in GOV_DIRECT_SNAPSHOT_KEYS {
        let summary_value = summary_obj.get(key);
        let report_value = report_obj.get(key);
        if summary_value.is_none() || report_value.is_none() || summary_value != report_value {
            ok = false;
            checker.err(format!("governor:{label}_summary_mismatch_{key}"));
        }
    }
    match (
        summary_obj.get("compaction").and_then(Value::as_object),
        report_obj.get("compaction").and_then(Value::as_object),
    ) {
        (Some(summary_compaction), Some(report_compaction)) => {
            for key in GOV_COMPACTION_SNAPSHOT_KEYS {
                let summary_value = summary_compaction.get(key);
                let report_value = report_compaction.get(key);
                if summary_value.is_none()
                    || report_value.is_none()
                    || summary_value != report_value
                {
                    ok = false;
                    checker.err(format!(
                        "governor:{label}_summary_compaction_mismatch_{key}"
                    ));
                }
            }
        }
        _ => {
            ok = false;
            checker.err(format!("governor:{label}_summary_compaction_missing"));
        }
    }
    match summary_obj.get("pty_engine24_exit_code") {
        Some(value) if value.as_u64() == Some(0) => {}
        _ => {
            ok = false;
            checker.err(format!("governor:{label}_pty_exit_code_not_zero"));
        }
    }
    if let Some(value) = report_obj.get("_pty_engine24_exit_code") {
        if value.as_u64() != Some(0) {
            ok = false;
            checker.err(format!("governor:{label}_report_pty_exit_code_not_zero"));
        }
    }
    ok
}

struct GovernorValidation {
    section: Value,
    gate_passed: bool,
}

fn validate_governor(
    summary_value: &Value,
    default_report: &Value,
    adaptive_report: &Value,
    peak_pss_reduction_pct: Option<f64>,
    latency_overhead_pct: Option<f64>,
    runtime_dir: Option<&Path>,
    checker: &mut Checker,
) -> GovernorValidation {
    let summary = match summary_value.as_object() {
        Some(obj) => obj,
        None => {
            checker.err("governor:summary_not_object");
            return GovernorValidation {
                section: Value::Null,
                gate_passed: false,
            };
        }
    };

    let mut identity_ok = true;
    let research_matches =
        str_field(summary, "research", "governor", checker).as_deref() == Some(GOV_RESEARCH);
    if !require(checker, research_matches, "governor:research_mismatch") {
        identity_ok = false;
    }
    let read_only_flag = u64_field(
        summary,
        "session_newer_pty_engine24_read_only",
        "governor",
        checker,
    ) == Some(1);
    if !require(
        checker,
        read_only_flag,
        "governor:session_newer_read_only_flag_mismatch",
    ) {
        identity_ok = false;
    }
    if let Some(order) = required_string_array(summary, "sequential_order", "governor", checker) {
        let order_matches = order == vec!["default".to_string(), "adaptive".to_string()];
        if !require(checker, order_matches, "governor:sequential_order_mismatch") {
            identity_ok = false;
        }
    } else {
        identity_ok = false;
    }
    let turns_match = u64_field(summary, "turns_requested", "governor", checker) == Some(GOV_TURNS);
    if !require(
        checker,
        turns_match,
        "governor:turns_requested_frozen_mismatch",
    ) {
        identity_ok = false;
    }
    let lines_match =
        u64_field(summary, "lines_per_response", "governor", checker) == Some(GOV_LINES);
    if !require(
        checker,
        lines_match,
        "governor:lines_per_response_frozen_mismatch",
    ) {
        identity_ok = false;
    }
    let prompt_match = u64_field(summary, "max_prompt_tokens_env", "governor", checker)
        == Some(GOV_MAX_PROMPT_TOKENS);
    if !require(
        checker,
        prompt_match,
        "governor:max_prompt_tokens_frozen_mismatch",
    ) {
        identity_ok = false;
    }
    let engine_version_match = str_field(summary, "engine_runtime_version", "governor", checker)
        .as_deref()
        == Some("v24.22.1");
    if !require(
        checker,
        engine_version_match,
        "governor:engine_runtime_version_mismatch",
    ) {
        identity_ok = false;
    }
    for (field_name, expected, code) in [
        (
            "engine_real_sha256",
            GOV_ENGINE_SHA256,
            "governor:engine_real_sha256_mismatch",
        ),
        (
            "preload_sha256",
            GOV_PRELOAD_SHA256,
            "governor:preload_sha256_mismatch",
        ),
        (
            "wrapper_sha256",
            GOV_WRAPPER_SHA256,
            "governor:wrapper_sha256_mismatch",
        ),
        (
            "addon_sha256",
            GOV_ADDON_SHA256,
            "governor:addon_sha256_mismatch",
        ),
    ] {
        let matches =
            str_field(summary, field_name, "governor", checker).as_deref() == Some(expected);
        if !require(checker, matches, code) {
            identity_ok = false;
        }
    }

    let default_snapshot_ok = match summary.get("default") {
        Some(value) => compare_snapshot_to_report(value, default_report, "default", checker),
        None => {
            checker.err("governor:missing_default_snapshot");
            false
        }
    };
    let adaptive_snapshot_ok = match summary.get("adaptive") {
        Some(value) => compare_snapshot_to_report(value, adaptive_report, "adaptive", checker),
        None => {
            checker.err("governor:missing_adaptive_snapshot");
            false
        }
    };

    // Recompute summary comparison exactly as run_pair.py does (3-decimal rounding).
    let d_peak = report_u64(default_report, "peak_pss_kib");
    let a_peak = report_u64(adaptive_report, "peak_pss_kib");
    let d_rss = report_u64(default_report, "peak_rss_kib");
    let a_rss = report_u64(adaptive_report, "peak_rss_kib");
    let d_last = report_u64(default_report, "last_turn_pss_kib");
    let a_last = report_u64(adaptive_report, "last_turn_pss_kib");
    let d_elapsed = report_f64(default_report, "elapsed_s");
    let a_elapsed = report_f64(adaptive_report, "elapsed_s");
    let mut comparison_ok = true;
    let mut comparison = Map::new();
    if let (Some(d_peak), Some(a_peak)) = (d_peak, a_peak) {
        comparison.insert(
            "peak_pss_kib_delta".to_string(),
            json!(signed_delta_u64(a_peak, d_peak)),
        );
        comparison.insert(
            "peak_pss_percent_change".to_string(),
            json_number_option(round3(if d_peak > 0 {
                (a_peak as i128 - d_peak as i128) as f64 / d_peak as f64 * 100.0
            } else {
                0.0
            })),
        );
    } else {
        comparison_ok = false;
        checker.err("governor:comparison_missing_peak_pss");
    }
    if let (Some(d_rss), Some(a_rss)) = (d_rss, a_rss) {
        comparison.insert(
            "peak_rss_kib_delta".to_string(),
            json!(signed_delta_u64(a_rss, d_rss)),
        );
    } else {
        comparison_ok = false;
        checker.err("governor:comparison_missing_peak_rss");
    }
    if let (Some(d_last), Some(a_last)) = (d_last, a_last) {
        comparison.insert(
            "last_turn_pss_kib_delta".to_string(),
            json!(signed_delta_u64(a_last, d_last)),
        );
    } else {
        comparison_ok = false;
        checker.err("governor:comparison_missing_last_turn_pss");
    }
    if let (Some(d_elapsed), Some(a_elapsed)) = (d_elapsed, a_elapsed) {
        comparison.insert(
            "elapsed_s_delta".to_string(),
            json_number_option(round3(a_elapsed - d_elapsed)),
        );
        comparison.insert(
            "elapsed_percent_change".to_string(),
            json_number_option(round3(if d_elapsed > 0.0 {
                (a_elapsed - d_elapsed) / d_elapsed * 100.0
            } else {
                0.0
            })),
        );
    } else {
        comparison_ok = false;
        checker.err("governor:comparison_missing_elapsed");
    }
    if let Some(claimed) = obj_field(summary, "comparison", "governor", checker) {
        for (key, expected) in &comparison {
            let claimed_value = claimed.get(key).and_then(Value::as_f64);
            let expected_value = expected.as_f64();
            let matches = match (claimed_value, expected_value) {
                (Some(left), Some(right)) => (left - right).abs() <= 1e-9,
                _ => false,
            };
            if !require(
                checker,
                matches,
                format!("governor:summary_comparison_mismatch_{key}"),
            ) {
                comparison_ok = false;
            }
        }
    } else {
        comparison_ok = false;
    }

    let runtime = validate_runtime_stats(summary, runtime_dir, checker);

    let marker_equal = match (
        report_sequence(default_report, &[0, 1, 6, 9, 10]),
        report_sequence(adaptive_report, &[0, 1, 6, 9, 10]),
    ) {
        (Some(left), Some(right)) => left == right,
        _ => false,
    };
    let request_equal = match (
        report_sequence(default_report, &[0, 3, 4, 5, 7, 8]),
        report_sequence(adaptive_report, &[0, 3, 4, 5, 7, 8]),
    ) {
        (Some(left), Some(right)) => left == right,
        _ => false,
    };
    let compaction_equal = default_report.get("compaction").is_some()
        && default_report.get("compaction") == adaptive_report.get("compaction");
    let both_clean_exit = report_nested_bool(default_report, "close", "clean") == Some(true)
        && report_nested_bool(adaptive_report, "close", "clean") == Some(true);
    let both_completed = report_bool(default_report, "completed") == Some(true)
        && report_bool(adaptive_report, "completed") == Some(true);
    let peak_gate = peak_pss_reduction_pct
        .map(|value| value >= MIN_PEAK_PSS_REDUCTION_PCT)
        .unwrap_or(false);
    let elapsed_gate = latency_overhead_pct
        .map(|value| value <= MAX_ELAPSED_OVERHEAD_PCT)
        .unwrap_or(false);
    let child_coverage_gate = runtime
        .coverage
        .get("child_coverage")
        .and_then(Value::as_u64)
        == Some(1);
    let child_trigger_gate = runtime
        .coverage
        .get("child_high_triggers")
        .and_then(Value::as_u64)
        .map(|value| value > 0)
        .unwrap_or(false);
    let all_stats_numeric = runtime.all_numeric;

    let recomputed_gate_values: [(&str, bool); 10] = [
        ("visible_marker_rows_equal", marker_equal),
        ("request_response_rows_equal", request_equal),
        ("compaction_observed_equal", compaction_equal),
        ("both_clean_exit", both_clean_exit),
        ("both_completed", both_completed),
        ("peak_pss_reduction_at_least_25pct", peak_gate),
        ("elapsed_increase_at_most_15pct", elapsed_gate),
        ("adaptive_child_coverage", child_coverage_gate),
        ("child_high_triggers_positive", child_trigger_gate),
        ("all_stats_numeric", all_stats_numeric),
    ];
    let mut gates_map = Map::new();
    for (key, value) in recomputed_gate_values {
        gates_map.insert(key.to_string(), Value::Bool(value));
    }
    let recomputed_all_gates = recomputed_gate_values.iter().all(|(_, value)| *value);
    let mut gates_match = true;
    if let Some(claimed) = obj_field(summary, "gates", "governor", checker) {
        let expected_keys: std::collections::BTreeSet<&str> =
            GOV_GATE_KEYS.iter().copied().collect();
        let claimed_keys: std::collections::BTreeSet<&str> =
            claimed.keys().map(String::as_str).collect();
        if claimed_keys != expected_keys {
            gates_match = false;
            checker.err("governor:summary_gate_keys_mismatch");
        }
        for (key, value) in recomputed_gate_values {
            let expected = if value { 1u64 } else { 0u64 };
            let claimed_value = claimed.get(key).and_then(Value::as_u64);
            if !require(
                checker,
                claimed_value == Some(expected),
                format!("governor:summary_gate_mismatch_{key}"),
            ) {
                gates_match = false;
            }
        }
    } else {
        gates_match = false;
    }
    let summary_all_gates = bool_field(summary, "all_gates_passed", "governor", checker);
    let summary_gates_consistent = summary_all_gates == Some(recomputed_all_gates);
    if !require(
        checker,
        summary_gates_consistent,
        "governor:summary_all_gates_passed_mismatch",
    ) {
        // error already recorded
    }

    let runtime_files_ok = runtime.files_match.unwrap_or(true);
    let snapshots_ok = default_snapshot_ok && adaptive_snapshot_ok;
    let gate_passed = identity_ok
        && snapshots_ok
        && comparison_ok
        && gates_match
        && summary_gates_consistent
        && recomputed_all_gates
        && runtime.child_triggers_positive
        && runtime.no_errors
        && runtime.exits_inactive
        && runtime.frozen_ok
        && runtime_files_ok
        && runtime.all_numeric;

    let mut process_values = Vec::new();
    for record in &runtime.records {
        let role = if runtime
            .parent
            .as_ref()
            .map(|parent| parent.pid == record.pid)
            .unwrap_or(false)
        {
            "loader_parent"
        } else if runtime
            .child
            .as_ref()
            .map(|child| child.pid == record.pid)
            .unwrap_or(false)
        {
            "active_app_child"
        } else {
            "unclassified"
        };
        process_values.push(runtime_record_value(record, role));
    }

    let section = json!({
        "summary_input": "governor_summary.json",
        "identity": {
            "expected_research": GOV_RESEARCH,
            "expected_engine_runtime_version": "v24.22.1",
            "expected_engine_real_sha256": GOV_ENGINE_SHA256,
            "expected_preload_sha256": GOV_PRELOAD_SHA256,
            "expected_wrapper_sha256": GOV_WRAPPER_SHA256,
            "expected_addon_sha256": GOV_ADDON_SHA256,
            "expected_turns_requested": GOV_TURNS,
            "expected_lines_per_response": GOV_LINES,
            "expected_max_prompt_tokens_env": GOV_MAX_PROMPT_TOKENS,
            "expected_sequential_order": ["default", "adaptive"],
            "matches_expected": identity_ok,
        },
        "frozen_settings": {
            "high_bytes": GOV_HIGH_BYTES,
            "low_bytes": GOV_LOW_BYTES,
            "max_duty_ms": GOV_MAX_DUTY_MS,
            "cooldown_ms": GOV_COOLDOWN_MS,
            "interval_ms": GOV_INTERVAL_MS,
            "matches_expected": runtime.frozen_ok,
        },
        "summary_snapshot_matches_reports": snapshots_ok,
        "summary_comparison": {
            "recomputed": Value::Object(comparison),
            "matches_summary": comparison_ok,
        },
        "runtime_stats": {
            "processes": process_values,
            "coverage_recomputed": runtime.coverage,
            "all_values_numeric": runtime.all_numeric,
            "runtime_files_checked": runtime.files_checked,
            "runtime_files_match": runtime.files_match.map(Value::Bool).unwrap_or(Value::Null),
            "child_triggers_positive": runtime.child_triggers_positive,
            "no_errors": runtime.no_errors,
            "exits_inactive": runtime.exits_inactive,
        },
        "gates": Value::Object(gates_map),
        "gates_match_summary": gates_match,
        "all_gates_passed": recomputed_all_gates,
        "summary_all_gates_passed": summary_all_gates.map(Value::Bool).unwrap_or(Value::Null),
        "summary_gates_consistent": summary_gates_consistent,
        "governor_gate_passed": gate_passed,
        "full_gate_passed": gate_passed,
    });

    GovernorValidation {
        section,
        gate_passed,
    }
}

fn audit_internal(
    default_text: &str,
    optimize_text: &str,
    default_name: &str,
    optimize_name: &str,
    governor: Option<GovernorAuditRequest<'_>>,
) -> Value {
    let governor_mode = governor.is_some();
    let mut checker = Checker::new();
    scan_sensitive(default_text, "loader_default", &mut checker);
    scan_sensitive(optimize_text, "loader_optimize", &mut checker);
    if let Some(request) = &governor {
        scan_sensitive(request.summary_text, "governor_summary", &mut checker);
    }

    let default_value = match serde_json::from_str::<Value>(default_text) {
        Ok(value) => Some(value),
        Err(error) => {
            checker.err(format!(
                "loader_default:invalid_json_line_{}_column_{}",
                error.line(),
                error.column()
            ));
            None
        }
    };
    let optimize_value = match serde_json::from_str::<Value>(optimize_text) {
        Ok(value) => Some(value),
        Err(error) => {
            checker.err(format!(
                "loader_optimize:invalid_json_line_{}_column_{}",
                error.line(),
                error.column()
            ));
            None
        }
    };
    let summary_value = match &governor {
        Some(request) => match serde_json::from_str::<Value>(request.summary_text) {
            Ok(value) => Some(value),
            Err(error) => {
                checker.err(format!(
                    "governor:invalid_json_line_{}_column_{}",
                    error.line(),
                    error.column()
                ));
                None
            }
        },
        None => None,
    };

    let default_arm = match &default_value {
        Some(value) => validate_arm(value, "loader_default", &[], &mut checker),
        None => ArmData::default(),
    };
    let second_expected_arm = if governor_mode {
        "loader_default"
    } else {
        "loader_optimize"
    };
    let second_expected_options: &[&str] = if governor_mode {
        &[]
    } else {
        &["--optimize-for-size"]
    };
    let optimize_arm = match &optimize_value {
        Some(value) => validate_arm(
            value,
            second_expected_arm,
            second_expected_options,
            &mut checker,
        ),
        None => ArmData::default(),
    };

    if default_value.is_some() && optimize_value.is_some() {
        validate_pair(&default_arm, &optimize_arm, &mut checker);
    }

    let default_peak = default_arm.rows.as_ref().map(|rows| peak_metrics(rows));
    let optimize_peak = optimize_arm.rows.as_ref().map(|rows| peak_metrics(rows));

    let default_peak_pss = default_peak
        .as_ref()
        .and_then(|value| value.get("pss_kib"))
        .and_then(Value::as_u64);
    let default_peak_rss = default_peak
        .as_ref()
        .and_then(|value| value.get("rss_kib"))
        .and_then(Value::as_u64);
    let default_peak_anon = default_peak
        .as_ref()
        .and_then(|value| value.get("pss_anon_kib"))
        .and_then(Value::as_u64);
    let optimize_peak_pss = optimize_peak
        .as_ref()
        .and_then(|value| value.get("pss_kib"))
        .and_then(Value::as_u64);
    let optimize_peak_rss = optimize_peak
        .as_ref()
        .and_then(|value| value.get("rss_kib"))
        .and_then(Value::as_u64);
    let optimize_peak_anon = optimize_peak
        .as_ref()
        .and_then(|value| value.get("pss_anon_kib"))
        .and_then(Value::as_u64);

    let peak_pss_reduction_pct = match (default_peak_pss, optimize_peak_pss) {
        (Some(default), Some(optimize)) => {
            pct_value(default.saturating_sub(optimize) as f64, default as f64)
        }
        _ => None,
    };
    if default_peak_pss.is_none() || optimize_peak_pss.is_none() {
        checker.miss("recomputed_peaks_unavailable");
    }

    // Paired same-turn ratios.
    let mut paired_rows = Vec::new();
    let mut ratio_series: std::collections::BTreeMap<&str, Vec<f64>> =
        std::collections::BTreeMap::new();
    let mut paired_lengths_matched = false;
    if let (Some(default_rows), Some(optimize_rows)) = (&default_arm.rows, &optimize_arm.rows) {
        if default_rows.len() == optimize_rows.len() {
            paired_lengths_matched = true;
            for index in 0..default_rows.len() {
                let d = &default_rows[index];
                let o = &optimize_rows[index];
                let pss_ratio = ratio_value(o.pss_kib as f64, d.pss_kib as f64);
                let anon_ratio = ratio_value(o.pss_anon_kib as f64, d.pss_anon_kib as f64);
                let file_ratio = ratio_value(o.pss_file_kib as f64, d.pss_file_kib as f64);
                let rss_ratio = ratio_value(o.rss_kib as f64, d.rss_kib as f64);
                let request_ratio = ratio_value(o.request_bytes as f64, d.request_bytes as f64);
                let response_ratio = ratio_value(o.response_bytes as f64, d.response_bytes as f64);
                for (name, ratio) in [
                    ("pss_kib", pss_ratio),
                    ("pss_anon_kib", anon_ratio),
                    ("pss_file_kib", file_ratio),
                    ("rss_kib", rss_ratio),
                    ("request_bytes", request_ratio),
                    ("response_bytes", response_ratio),
                ] {
                    if let Some(value) = ratio {
                        ratio_series.entry(name).or_default().push(value);
                    } else {
                        checker.miss(format!("ratio_undefined_turn_{index}_{name}"));
                    }
                }
                paired_rows.push(json!({
                    "turn": index,
                    "pss_kib": {
                        "default": d.pss_kib,
                        "optimize": o.pss_kib,
                        "ratio_optimize_over_default": json_number_option(pss_ratio),
                        "delta_kib": o.pss_kib as i64 - d.pss_kib as i64,
                    },
                    "pss_anon_kib": {
                        "default": d.pss_anon_kib,
                        "optimize": o.pss_anon_kib,
                        "ratio_optimize_over_default": json_number_option(anon_ratio),
                        "delta_kib": o.pss_anon_kib as i64 - d.pss_anon_kib as i64,
                    },
                    "pss_file_kib": {
                        "default": d.pss_file_kib,
                        "optimize": o.pss_file_kib,
                        "ratio_optimize_over_default": json_number_option(file_ratio),
                        "delta_kib": o.pss_file_kib as i64 - d.pss_file_kib as i64,
                    },
                    "rss_kib": {
                        "default": d.rss_kib,
                        "optimize": o.rss_kib,
                        "ratio_optimize_over_default": json_number_option(rss_ratio),
                        "delta_kib": o.rss_kib as i64 - d.rss_kib as i64,
                    },
                    "request_bytes": {
                        "default": d.request_bytes,
                        "optimize": o.request_bytes,
                        "ratio_optimize_over_default": json_number_option(request_ratio),
                    },
                    "response_bytes": {
                        "default": d.response_bytes,
                        "optimize": o.response_bytes,
                        "ratio_optimize_over_default": json_number_option(response_ratio),
                    },
                }));
            }
        }
    }
    let mut paired_summary = Map::new();
    for key in [
        "pss_kib",
        "pss_anon_kib",
        "pss_file_kib",
        "rss_kib",
        "request_bytes",
        "response_bytes",
    ] {
        let values = ratio_series.get(key).cloned().unwrap_or_default();
        paired_summary.insert(key.to_string(), ratio_stats(&values));
    }

    // Latency overhead.
    let mut latency_overhead_pct: Option<f64> = None;
    let mut latency_ratio: Option<f64> = None;
    let mut latency_delta_s: Option<f64> = None;
    if let (Some(default_elapsed), Some(optimize_elapsed)) =
        (default_arm.elapsed_s, optimize_arm.elapsed_s)
    {
        if default_elapsed > 0.0 {
            let delta = optimize_elapsed - default_elapsed;
            latency_delta_s = round6(delta);
            latency_overhead_pct = pct_value(delta, default_elapsed);
            latency_ratio = ratio_value(optimize_elapsed, default_elapsed);
        } else {
            checker.miss("latency_overhead_unavailable");
        }
    } else {
        checker.miss("latency_overhead_unavailable");
    }

    // Compaction retention per arm and paired post-compaction view.
    let default_retention = if let Some(rows) = &default_arm.rows {
        compaction_retention_for_arm("loader_default", rows, &default_arm.drops, &mut checker)
    } else {
        checker.miss("loader_default:compaction_retention_unavailable");
        Value::Null
    };
    let optimize_retention = if let Some(rows) = &optimize_arm.rows {
        compaction_retention_for_arm("loader_optimize", rows, &optimize_arm.drops, &mut checker)
    } else {
        checker.miss("loader_optimize:compaction_retention_unavailable");
        Value::Null
    };

    let default_post = first_compaction_post_metrics(&default_arm);
    let optimize_post = first_compaction_post_metrics(&optimize_arm);
    let paired_after_compaction = match (default_post, optimize_post) {
        (Some((d_anon, d_pss, d_anon_max)), Some((o_anon, o_pss, o_anon_max))) => json!({
            "basis": "first_compaction_post_window",
            "default_post_min_pss_kib": d_pss,
            "default_post_min_pss_anon_kib": d_anon,
            "default_post_max_pss_anon_kib": d_anon_max,
            "optimize_post_min_pss_kib": o_pss,
            "optimize_post_min_pss_anon_kib": o_anon,
            "optimize_post_max_pss_anon_kib": o_anon_max,
            "post_min_pss_ratio_optimize_over_default": json_number_option(ratio_value(o_pss as f64, d_pss as f64)),
            "post_min_pss_anon_ratio_optimize_over_default": json_number_option(ratio_value(o_anon as f64, d_anon as f64)),
            "post_min_pss_reduction_pct": json_number_option(pct_value(d_pss.saturating_sub(o_pss) as f64, d_pss as f64)),
            "post_min_pss_anon_reduction_pct": json_number_option(pct_value(d_anon.saturating_sub(o_anon) as f64, d_anon as f64)),
        }),
        _ => Value::Null,
    };

    let peaks = json!({
        "default": {
            "reported": {
                "pss_kib": json_u64_option(default_arm.reported_peak_pss),
                "rss_kib": json_u64_option(default_arm.reported_peak_rss),
                "last_turn_pss_kib": json_u64_option(default_arm.reported_last_pss),
            },
            "recomputed_from_rows": default_peak,
        },
        "optimize": {
            "reported": {
                "pss_kib": json_u64_option(optimize_arm.reported_peak_pss),
                "rss_kib": json_u64_option(optimize_arm.reported_peak_rss),
                "last_turn_pss_kib": json_u64_option(optimize_arm.reported_last_pss),
            },
            "recomputed_from_rows": optimize_peak,
        },
        "optimize_minus_default": {
            "peak_pss_kib": match (default_peak_pss, optimize_peak_pss) {
                (Some(d), Some(o)) => json!(o as i64 - d as i64),
                _ => Value::Null,
            },
            "peak_pss_pct_change": json_number_option(
                match (default_peak_pss, optimize_peak_pss) {
                    (Some(d), Some(o)) => pct_value(o as i64 as f64 - d as f64, d as f64),
                    _ => None,
                }
            ),
            "peak_pss_reduction_pct": json_number_option(peak_pss_reduction_pct),
            "peak_rss_kib": match (default_peak_rss, optimize_peak_rss) {
                (Some(d), Some(o)) => json!(o as i64 - d as i64),
                _ => Value::Null,
            },
            "peak_rss_pct_change": json_number_option(
                match (default_peak_rss, optimize_peak_rss) {
                    (Some(d), Some(o)) => pct_value(o as i64 as f64 - d as f64, d as f64),
                    _ => None,
                }
            ),
            "peak_pss_anon_kib": match (default_peak_anon, optimize_peak_anon) {
                (Some(d), Some(o)) => json!(o as i64 - d as i64),
                _ => Value::Null,
            },
            "peak_pss_anon_pct_change": json_number_option(
                match (default_peak_anon, optimize_peak_anon) {
                    (Some(d), Some(o)) => pct_value(o as i64 as f64 - d as f64, d as f64),
                    _ => None,
                }
            ),
            "peak_pss_anon_reduction_pct": json_number_option(
                match (default_peak_anon, optimize_peak_anon) {
                    (Some(d), Some(o)) => pct_value(d.saturating_sub(o) as f64, d as f64),
                    _ => None,
                }
            ),
        },
        "basis": "independently recomputed max of per-turn row samples; reported values are checked against rows",
    });

    let pss_target_met = peak_pss_reduction_pct.map(|value| value >= MIN_PEAK_PSS_REDUCTION_PCT);
    let latency_target_met = latency_overhead_pct.map(|value| value <= MAX_ELAPSED_OVERHEAD_PCT);

    let mut governor_section = Value::Null;
    let mut governor_gate_passed: Option<bool> = None;
    if let Some(request) = &governor {
        if let (Some(summary), Some(default_report), Some(adaptive_report)) =
            (&summary_value, &default_value, &optimize_value)
        {
            let validation = validate_governor(
                summary,
                default_report,
                adaptive_report,
                peak_pss_reduction_pct,
                latency_overhead_pct,
                request.runtime_dir,
                &mut checker,
            );
            governor_section = validation.section;
            governor_gate_passed = Some(validation.gate_passed);
            if let Some(obj) = governor_section.as_object_mut() {
                obj.insert(
                    "summary_input".to_string(),
                    Value::String(request.summary_name.to_string()),
                );
            }
        } else {
            governor_gate_passed = Some(false);
            if summary_value.is_none()
                && !checker
                    .errors
                    .iter()
                    .any(|error| error.starts_with("governor:invalid_json"))
            {
                checker.err("governor:summary_missing");
            }
        }
    }

    let (errors, missing) = checker.finish();
    let valid = errors.is_empty();
    let data_complete = missing.is_empty();
    let correctness_gates_passed = valid;
    let diagnostic_target_met = correctness_gates_passed
        && pss_target_met == Some(true)
        && latency_target_met == Some(true);
    let governor_ok = !governor_mode || governor_gate_passed == Some(true);
    let passed = valid && data_complete && diagnostic_target_met && governor_ok;
    let status = if !valid {
        "rejected"
    } else if !data_complete {
        "incomplete"
    } else if passed {
        "pass"
    } else {
        "fail"
    };
    let mut reasons = Vec::new();
    if !valid {
        reasons.push("validation_rejected".to_string());
    }
    if valid && !data_complete {
        reasons.push("incomplete_evidence".to_string());
    }
    if pss_target_met != Some(true) {
        reasons.push(
            if pss_target_met.is_none() {
                "peak_pss_reduction_unavailable"
            } else {
                "peak_pss_reduction_below_threshold"
            }
            .to_string(),
        );
    }
    if latency_target_met != Some(true) {
        reasons.push(
            if latency_target_met.is_none() {
                "elapsed_overhead_unavailable"
            } else {
                "elapsed_overhead_above_threshold"
            }
            .to_string(),
        );
    }
    if governor_mode && governor_gate_passed != Some(true) {
        reasons.push("governor_gate_not_met".to_string());
    }
    if passed {
        if governor_mode {
            reasons.push("governor_full_gate_passed_single_pair_exploratory".to_string());
        } else {
            reasons.push("diagnostic_target_met_single_pair_exploratory".to_string());
        }
    }

    let workload_turns = if default_arm.n.is_some() && default_arm.n == optimize_arm.n {
        json_u64_option(default_arm.n)
    } else {
        Value::Null
    };
    let mode = if governor_mode { "governor" } else { "control" };
    let summary_input = governor
        .as_ref()
        .map(|request| Value::String(request.summary_name.to_string()))
        .unwrap_or(Value::Null);

    json!({
        "schema": "ozma.j12.report_audit.v1",
        "mode": mode,
        "inputs": {
            "default": default_name,
            "optimize": optimize_name,
            "governor_summary": summary_input,
        },
        "governor": governor_section,
        "valid": valid,
        "data_complete": data_complete,
        "validation_errors": errors,
        "missing_data": missing,
        "decision": {
            "status": status,
            "passed": passed,
            "valid": valid,
            "data_complete": data_complete,
            "correctness_gates_passed": correctness_gates_passed,
            "diagnostic_target_met": diagnostic_target_met,
            "governor_gate_passed": governor_gate_passed.map(Value::Bool).unwrap_or(Value::Null),
            "exploratory": true,
            "confirmed": false,
            "single_pair": true,
            "workload_turns": workload_turns,
            "spec_100_turn_workload": workload_turns == json!(100),
            "thresholds": {
                "source": SPEC_SOURCE,
                "min_peak_pss_reduction_pct": MIN_PEAK_PSS_REDUCTION_PCT,
                "max_added_elapsed_time_pct": MAX_ELAPSED_OVERHEAD_PCT,
                "require_identical_visible_markers": true,
                "require_identical_request_compaction_accounting": true,
                "require_clean_exit": true,
                "require_independent_peak_recomputation": true,
                "one_pair_is_exploratory": true,
            },
            "performance_gates": {
                "peak_pss_reduction_met": pss_target_met.map(Value::Bool).unwrap_or(Value::Null),
                "elapsed_overhead_met": latency_target_met.map(Value::Bool).unwrap_or(Value::Null),
                "peak_pss_reduction_pct": json_number_option(peak_pss_reduction_pct),
                "elapsed_overhead_pct": json_number_option(latency_overhead_pct),
            },
            "reasons": reasons,
        },
        "metrics": {
            "paired_same_turn_ratios": {
                "basis": "optimize / default, same turn index",
                "lengths_matched": paired_lengths_matched,
                "rows": paired_rows,
                "summary": Value::Object(paired_summary),
            },
            "latency": {
                "default_elapsed_s": default_arm.elapsed_s.map(Value::from).unwrap_or(Value::Null),
                "optimize_elapsed_s": optimize_arm.elapsed_s.map(Value::from).unwrap_or(Value::Null),
                "optimize_minus_default_s": json_number_option(latency_delta_s),
                "ratio_optimize_over_default": json_number_option(latency_ratio),
                "added_elapsed_pct": json_number_option(latency_overhead_pct),
                "max_added_elapsed_pct": MAX_ELAPSED_OVERHEAD_PCT,
            },
            "peaks_kib": peaks,
            "baseline_memory": {
                "default": default_arm.baseline.as_ref().map(|b| json!({
                    "processes": b.processes,
                    "pss_kib": b.pss_kib,
                    "pss_anon_kib": b.pss_anon_kib,
                    "pss_file_kib": b.pss_file_kib,
                    "rss_kib": b.rss_kib,
                })).unwrap_or(Value::Null),
                "optimize": optimize_arm.baseline.as_ref().map(|b| json!({
                    "processes": b.processes,
                    "pss_kib": b.pss_kib,
                    "pss_anon_kib": b.pss_anon_kib,
                    "pss_file_kib": b.pss_file_kib,
                    "rss_kib": b.rss_kib,
                })).unwrap_or(Value::Null),
            },
            "compaction_retention": {
                "basis": "rows-derived request-byte drop; pre=start..from_turn, post=drop_turn..next_compaction_or_end; retention=post/pre",
                "default": default_retention,
                "optimize": optimize_retention,
                "paired_after_compaction": paired_after_compaction,
            },
        },
    })
}

pub fn audit_reports(default_text: &str, optimize_text: &str) -> Value {
    audit_reports_named(
        default_text,
        optimize_text,
        "engine24_loader_default.json",
        "engine24_loader_optimize.json",
    )
}

pub fn audit_reports_named(
    default_text: &str,
    optimize_text: &str,
    default_name: &str,
    optimize_name: &str,
) -> Value {
    audit_internal(
        default_text,
        optimize_text,
        default_name,
        optimize_name,
        None,
    )
}

pub fn audit_governor_reports(
    default_text: &str,
    adaptive_text: &str,
    summary_text: &str,
) -> Value {
    audit_governor_reports_named(
        default_text,
        adaptive_text,
        summary_text,
        "governor_default.json",
        "governor_adaptive.json",
        "governor_summary.json",
    )
}

pub fn audit_governor_reports_named(
    default_text: &str,
    adaptive_text: &str,
    summary_text: &str,
    default_name: &str,
    adaptive_name: &str,
    summary_name: &str,
) -> Value {
    audit_governor_reports_with_runtime_dir(
        default_text,
        adaptive_text,
        summary_text,
        default_name,
        adaptive_name,
        summary_name,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn audit_governor_reports_with_runtime_dir(
    default_text: &str,
    adaptive_text: &str,
    summary_text: &str,
    default_name: &str,
    adaptive_name: &str,
    summary_name: &str,
    runtime_dir: Option<&Path>,
) -> Value {
    audit_internal(
        default_text,
        adaptive_text,
        default_name,
        adaptive_name,
        Some(GovernorAuditRequest {
            summary_text,
            summary_name,
            runtime_dir,
        }),
    )
}
