#![recursion_limit = "512"]

use std::cmp::Ordering;
use std::path::Path;

use serde_json::{json, Map, Value};

const EXPECTED_TURNS: u64 = 100;
const EXPECTED_LINES: u64 = 1000;
const EXPECTED_MAX_PROMPT_TOKENS: u64 = 1_000_000;
const EXPECTED_MAX_OUTPUT_TOKENS: u64 = 32_000;
const EXPECTED_ARM_LIMIT_SECONDS: f64 = 720.0;
const EXPECTED_SETTLE_SECONDS: f64 = 0.02;
const TARGET_PEAK_PSS_REDUCTION_FRACTION: f64 = 0.25;
const MAX_ADDED_ELAPSED_FRACTION: f64 = 0.15;
const EXPECTED_CRITERIA_SHA256: &str =
    "44616ac13f6c9dfeb5c390645f1bffd7e2888ba922ca4d3324835761f8224cf1";
const EXPECTED_PLAN_SHA256: &str =
    "53f32ba954fcf96b7e68556e76814cde154516f5c835c399a3eb46fa235ca2f0";
const EXPECTED_LABEL: &str = "exploratory_post_screen_independent_of_primary_failed_selection";
const EXPECTED_CANDIDATE: &str = "hgp50_mss8";
const FIXED_SELECTED_OPTIONS: [&str; 2] = ["--heap-growing-percent=50", "--max-semi-space-size=8"];
const FORBIDDEN_NODE_OPTION_SUBSTRINGS: [&str; 5] = [
    "expose-gc",
    "gc-global",
    "stress-compaction",
    "full-gc",
    "gc-interval",
];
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
const REQUIRED_COMPLETION_CHECKS: [&str; 18] = [
    "accounting_separate",
    "all_markers",
    "child_inheritance",
    "clean_exit",
    "compaction_observed",
    "compaction_recorded",
    "completed",
    "counts_exact",
    "host_load_recorded",
    "loopback_only",
    "no_credentials",
    "no_forced_full_gc",
    "no_tool_grants",
    "prompt_markers",
    "response_markers",
    "token_ceiling_1m",
    "visible_markers",
    "workspace_clean",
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

struct RunSpec {
    key: &'static str,
    run_id: &'static str,
    arm: &'static str,
    pair_id: &'static str,
    role: &'static str,
    candidate: &'static str,
    order_position: u64,
    node_options: &'static [&'static str],
}

const RUN_SPECS: [RunSpec; 4] = [
    RunSpec {
        key: "pair1_default",
        run_id: "alternate_pair1_default",
        arm: "alternate_pair1_default",
        pair_id: "pair1",
        role: "default",
        candidate: "default",
        order_position: 1,
        node_options: &[],
    },
    RunSpec {
        key: "pair1_selected",
        run_id: "alternate_pair1_selected",
        arm: "alternate_pair1_selected",
        pair_id: "pair1",
        role: "selected",
        candidate: EXPECTED_CANDIDATE,
        order_position: 2,
        node_options: &FIXED_SELECTED_OPTIONS,
    },
    RunSpec {
        key: "pair2_selected",
        run_id: "alternate_pair2_selected",
        arm: "alternate_pair2_selected",
        pair_id: "pair2",
        role: "selected",
        candidate: EXPECTED_CANDIDATE,
        order_position: 1,
        node_options: &FIXED_SELECTED_OPTIONS,
    },
    RunSpec {
        key: "pair2_default",
        run_id: "alternate_pair2_default",
        arm: "alternate_pair2_default",
        pair_id: "pair2",
        role: "default",
        candidate: "default",
        order_position: 2,
        node_options: &[],
    },
];

#[derive(Default)]
struct Findings {
    errors: Vec<String>,
    unavailable: Vec<String>,
    observed_absence: Vec<String>,
}

impl Findings {
    fn new() -> Self {
        Self::default()
    }

    fn err(&mut self, code: impl Into<String>) {
        if self.errors.len() < 500 {
            self.errors.push(code.into());
        }
    }

    fn unavailable(&mut self, code: impl Into<String>) {
        if self.unavailable.len() < 300 {
            self.unavailable.push(code.into());
        }
    }

    fn absent(&mut self, code: impl Into<String>) {
        if self.observed_absence.len() < 300 {
            self.observed_absence.push(code.into());
        }
    }

    fn finish(self) -> (Vec<String>, Vec<String>, Vec<String>) {
        fn dedup(items: Vec<String>) -> Vec<String> {
            let mut seen = std::collections::BTreeSet::new();
            items
                .into_iter()
                .filter(|item| seen.insert(item.clone()))
                .collect()
        }
        (
            dedup(self.errors),
            dedup(self.unavailable),
            dedup(self.observed_absence),
        )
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

#[derive(Clone)]
struct RunData {
    key: &'static str,
    name: String,
    run_id: String,
    pair_id: String,
    role: String,
    candidate: String,
    order_position: Option<u64>,
    rows: Option<Vec<Row>>,
    elapsed_s: Option<f64>,
    reported_peak_pss: Option<u64>,
    recomputed_peak_pss: Option<u64>,
    reported_peak_rss: Option<u64>,
    recomputed_peak_rss: Option<u64>,
    reported_last_pss: Option<u64>,
    recomputed_last_pss: Option<u64>,
    drops: Vec<DropEvent>,
    counts_value: Option<Value>,
    evidence_value: Option<Value>,
    extra_turns_value: Option<Value>,
    compaction_value: Option<Value>,
    node_options: Option<Vec<String>>,
    expected_node_options: Vec<String>,
    forced_full_gc_flags: Option<Vec<String>>,
    no_forced_full_gc: Option<bool>,
    child_status: String,
    flags_status: String,
    child_verified: bool,
    flags_verified: bool,
    child_observed_absence: bool,
    child_unavailable: bool,
    flags_observed_absence: bool,
    flags_unavailable: bool,
    host_load: Value,
    host_load_status: String,
    close_clean: bool,
    exit_status: Option<u64>,
    turns_requested: Option<u64>,
    turns_completed: Option<u64>,
    markers_ok: bool,
    accounting_ok: bool,
    compaction_observed: bool,
    completion_checks_ok: bool,
}

fn safe_name(name: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("report.json");
    if base.is_empty()
        || SENSITIVE_PATTERNS
            .iter()
            .any(|pattern| base.contains(pattern))
    {
        "report.json".to_string()
    } else {
        base.to_string()
    }
}

fn scan_sensitive(raw: &str, ctx: &str, findings: &mut Findings) {
    if SENSITIVE_PATTERNS
        .iter()
        .any(|pattern| raw.contains(pattern))
    {
        findings.err(format!("{ctx}:sensitive_or_unsanitized_content"));
    }
}

fn field<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
    ctx: &str,
    findings: &mut Findings,
) -> Option<&'a Value> {
    match obj.get(key) {
        Some(value) => Some(value),
        None => {
            findings.err(format!("{ctx}:missing_{key}"));
            None
        }
    }
}

fn bool_field(
    obj: &Map<String, Value>,
    key: &str,
    ctx: &str,
    findings: &mut Findings,
) -> Option<bool> {
    let value = field(obj, key, ctx, findings)?;
    match value.as_bool() {
        Some(flag) => Some(flag),
        None => {
            findings.err(format!("{ctx}:{key}_not_bool"));
            None
        }
    }
}

fn u64_field(
    obj: &Map<String, Value>,
    key: &str,
    ctx: &str,
    findings: &mut Findings,
) -> Option<u64> {
    let value = field(obj, key, ctx, findings)?;
    match value.as_u64() {
        Some(number) => Some(number),
        None => {
            findings.err(format!("{ctx}:{key}_not_nonnegative_integer"));
            None
        }
    }
}

fn f64_field(
    obj: &Map<String, Value>,
    key: &str,
    ctx: &str,
    findings: &mut Findings,
) -> Option<f64> {
    let value = field(obj, key, ctx, findings)?;
    match value.as_f64() {
        Some(number) if number.is_finite() => Some(number),
        _ => {
            findings.err(format!("{ctx}:{key}_not_finite_number"));
            None
        }
    }
}

fn str_field(
    obj: &Map<String, Value>,
    key: &str,
    ctx: &str,
    findings: &mut Findings,
) -> Option<String> {
    let value = field(obj, key, ctx, findings)?;
    match value.as_str() {
        Some(text) => Some(text.to_string()),
        None => {
            findings.err(format!("{ctx}:{key}_not_string"));
            None
        }
    }
}

fn arr_field<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
    ctx: &str,
    findings: &mut Findings,
) -> Option<&'a Vec<Value>> {
    let value = field(obj, key, ctx, findings)?;
    match value.as_array() {
        Some(array) => Some(array),
        None => {
            findings.err(format!("{ctx}:{key}_not_array"));
            None
        }
    }
}

fn obj_field<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
    ctx: &str,
    findings: &mut Findings,
) -> Option<&'a Map<String, Value>> {
    let value = field(obj, key, ctx, findings)?;
    match value.as_object() {
        Some(map) => Some(map),
        None => {
            findings.err(format!("{ctx}:{key}_not_object"));
            None
        }
    }
}

fn string_array(
    obj: &Map<String, Value>,
    key: &str,
    ctx: &str,
    findings: &mut Findings,
) -> Option<Vec<String>> {
    let array = arr_field(obj, key, ctx, findings)?;
    let mut out = Vec::with_capacity(array.len());
    for (index, value) in array.iter().enumerate() {
        match value.as_str() {
            Some(text) => out.push(text.to_string()),
            None => findings.err(format!("{ctx}:{key}[{index}]_not_string")),
        }
    }
    Some(out)
}

fn optional_string_array(
    obj: &Map<String, Value>,
    key: &str,
    ctx: &str,
    findings: &mut Findings,
) -> Option<Vec<String>> {
    match obj.get(key) {
        None | Some(Value::Null) => {
            findings.unavailable(format!("{ctx}:{key}_unavailable"));
            None
        }
        Some(Value::Array(array)) => {
            let mut out = Vec::with_capacity(array.len());
            for (index, value) in array.iter().enumerate() {
                match value.as_str() {
                    Some(text) => out.push(text.to_string()),
                    None => findings.err(format!("{ctx}:{key}[{index}]_not_string")),
                }
            }
            Some(out)
        }
        Some(_) => {
            findings.err(format!("{ctx}:{key}_not_array"));
            None
        }
    }
}

fn optional_bool(
    obj: &Map<String, Value>,
    key: &str,
    ctx: &str,
    findings: &mut Findings,
) -> Option<bool> {
    match obj.get(key) {
        None | Some(Value::Null) => {
            findings.unavailable(format!("{ctx}:{key}_unavailable"));
            None
        }
        Some(value) => match value.as_bool() {
            Some(flag) => Some(flag),
            None => {
                findings.err(format!("{ctx}:{key}_not_bool"));
                None
            }
        },
    }
}

fn row_u64(
    fields: &[Value],
    idx: usize,
    name: &str,
    row_ctx: &str,
    findings: &mut Findings,
) -> Option<u64> {
    match fields.get(idx).and_then(Value::as_u64) {
        Some(number) => Some(number),
        None => {
            findings.err(format!("{row_ctx}:{name}_not_nonnegative_integer"));
            None
        }
    }
}

fn row_bool(
    fields: &[Value],
    idx: usize,
    name: &str,
    row_ctx: &str,
    findings: &mut Findings,
) -> Option<bool> {
    match fields.get(idx).and_then(Value::as_bool) {
        Some(flag) => Some(flag),
        None => {
            findings.err(format!("{row_ctx}:{name}_not_bool"));
            None
        }
    }
}

fn row_str(
    fields: &[Value],
    idx: usize,
    name: &str,
    row_ctx: &str,
    findings: &mut Findings,
) -> Option<String> {
    match fields.get(idx).and_then(Value::as_str) {
        Some(text) => Some(text.to_string()),
        None => {
            findings.err(format!("{row_ctx}:{name}_not_string"));
            None
        }
    }
}

fn parse_rows(value: &Value, ctx: &str, findings: &mut Findings) -> Option<Vec<Row>> {
    let array = match value.as_array() {
        Some(array) => array,
        None => {
            findings.err(format!("{ctx}:rows_not_array"));
            return None;
        }
    };
    if array.is_empty() {
        findings.err(format!("{ctx}:rows_empty"));
        return None;
    }
    let mut rows = Vec::with_capacity(array.len());
    for (index, item) in array.iter().enumerate() {
        let row_ctx = format!("{ctx}:row[{index}]");
        let fields = match item.as_array() {
            Some(fields) => fields,
            None => {
                findings.err(format!("{row_ctx}:not_array"));
                return None;
            }
        };
        if fields.len() != REQUIRED_ROW_FIELDS.len() {
            findings.err(format!("{row_ctx}:length_{}_expected_16", fields.len()));
            return None;
        }
        let turn = row_u64(fields, 0, "turn", &row_ctx, findings);
        let request_marker = row_str(fields, 1, "request_marker", &row_ctx, findings);
        let request_marker_in_body =
            row_bool(fields, 2, "request_marker_in_body", &row_ctx, findings);
        let new_requests = row_u64(fields, 3, "new_requests", &row_ctx, findings);
        let extra_requests = row_u64(fields, 4, "extra_requests_this_turn", &row_ctx, findings);
        let request_bytes = row_u64(fields, 5, "request_bytes", &row_ctx, findings);
        let response_marker = row_str(fields, 6, "response_marker", &row_ctx, findings);
        let response_bytes = row_u64(fields, 7, "response_bytes", &row_ctx, findings);
        let server_response_count = row_u64(fields, 8, "server_response_count", &row_ctx, findings);
        let visible_marker = row_str(fields, 9, "visible_marker", &row_ctx, findings);
        let visible_ok = row_bool(fields, 10, "visible_ok", &row_ctx, findings);
        let pss_kib = row_u64(fields, 11, "pss_kib", &row_ctx, findings);
        let pss_anon_kib = row_u64(fields, 12, "pss_anon_kib", &row_ctx, findings);
        let pss_file_kib = row_u64(fields, 13, "pss_file_kib", &row_ctx, findings);
        let rss_kib = row_u64(fields, 14, "rss_kib", &row_ctx, findings);
        let processes = row_u64(fields, 15, "processes", &row_ctx, findings);
        let values = [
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
        if values.iter().any(|present| !present) {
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

fn validate_rows(rows: &[Row], ctx: &str, findings: &mut Findings) -> bool {
    let mut ok = true;
    let mut cumulative = 0u64;
    for (index, row) in rows.iter().enumerate() {
        let row_ctx = format!("{ctx}:turn_{index}");
        let expected_request = format!("CTXMARK_{index:04}");
        let expected_response = format!("ENDREPLY{index:04}");
        let checks = [
            (row.turn == index as u64, "sequence_mismatch"),
            (
                row.request_marker == expected_request,
                "request_marker_mismatch",
            ),
            (row.request_marker_in_body, "request_marker_not_in_body"),
            (row.new_requests > 0, "no_new_request"),
            (
                row.new_requests > 0 && row.extra_requests == row.new_requests - 1,
                "extra_requests_mismatch",
            ),
            (row.request_bytes > 0, "request_bytes_zero"),
            (
                row.response_marker == expected_response,
                "response_marker_mismatch",
            ),
            (
                row.visible_marker == expected_response
                    && row.visible_marker == row.response_marker,
                "visible_marker_mismatch",
            ),
            (row.visible_ok, "visible_marker_not_ok"),
            (row.response_bytes > 0, "response_bytes_zero"),
            (
                row.pss_anon_kib.saturating_add(row.pss_file_kib) == row.pss_kib,
                "pss_components_mismatch",
            ),
            (row.rss_kib >= row.pss_kib, "rss_below_pss"),
            (row.processes > 0, "zero_processes"),
        ];
        for (condition, code) in checks {
            if !condition {
                ok = false;
                findings.err(format!("{row_ctx}:{code}"));
            }
        }
        cumulative = cumulative.saturating_add(row.new_requests);
        if row.server_response_count != cumulative {
            ok = false;
            findings.err(format!("{row_ctx}:server_response_count_sequence_mismatch"));
        }
    }
    ok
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
    findings: &mut Findings,
) -> Option<Vec<DropEvent>> {
    let mut out = Vec::with_capacity(array.len());
    for (index, item) in array.iter().enumerate() {
        let item_ctx = format!("{ctx}:drop[{index}]");
        let obj = match item.as_object() {
            Some(obj) => obj,
            None => {
                findings.err(format!("{item_ctx}:not_object"));
                return None;
            }
        };
        let turn = u64_field(obj, "turn", &item_ctx, findings);
        let from_turn = u64_field(obj, "from_turn", &item_ctx, findings);
        let from_bytes = u64_field(obj, "from_bytes", &item_ctx, findings);
        let to_bytes = u64_field(obj, "to_bytes", &item_ctx, findings);
        let drop_bytes = u64_field(obj, "drop_bytes", &item_ctx, findings);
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

struct InheritanceEvidence {
    node_options: Option<Vec<String>>,
    forced_full_gc_flags: Option<Vec<String>>,
    no_forced_full_gc: Option<bool>,
    child_status: String,
    flags_status: String,
    child_verified: bool,
    flags_verified: bool,
}

fn validate_inheritance_and_flags(
    value: &Value,
    expected: &RunSpec,
    ctx: &str,
    findings: &mut Findings,
) -> InheritanceEvidence {
    let Some(obj) = value.as_object() else {
        return InheritanceEvidence {
            node_options: None,
            forced_full_gc_flags: None,
            no_forced_full_gc: None,
            child_status: "invalid".to_string(),
            flags_status: "invalid".to_string(),
            child_verified: false,
            flags_verified: false,
        };
    };
    let expected_options: Vec<String> = expected
        .node_options
        .iter()
        .map(|item| item.to_string())
        .collect();

    // Fixed flags on the arm itself and its explicit forced-GC evidence.
    let flags_err_before = findings.errors.len();
    let flags_unavailable_before = findings.unavailable.len();
    let flags_absence_before = findings.observed_absence.len();
    let node_options = optional_string_array(obj, "node_options", ctx, findings);
    if let Some(options) = &node_options {
        for option in options {
            if FORBIDDEN_NODE_OPTION_SUBSTRINGS
                .iter()
                .any(|needle| option.contains(needle))
            {
                findings.err(format!("{ctx}:forbidden_full_gc_node_option"));
            }
        }
        if options != &expected_options {
            findings.err(format!("{ctx}:node_options_fixed_mismatch"));
            for option in &expected_options {
                if !options.contains(option) {
                    findings.absent(format!("{ctx}:node_options_missing_expected:{option}"));
                }
            }
        }
    }
    let forced_full_gc_flags = optional_string_array(obj, "forced_full_gc_flags", ctx, findings);
    if let Some(flags) = &forced_full_gc_flags {
        if !flags.is_empty() {
            findings.err(format!("{ctx}:forced_full_gc_flags_present"));
            findings.err(format!("{ctx}:no_forced_full_gc_violation"));
        }
    }
    let no_forced_full_gc = optional_bool(obj, "no_forced_full_gc", ctx, findings);
    if let Some(flag) = no_forced_full_gc {
        if !flag {
            findings.err(format!("{ctx}:no_forced_full_gc_false"));
        }
    }
    let flags_status = if findings.observed_absence.len() > flags_absence_before {
        "observed_absence"
    } else if findings.unavailable.len() > flags_unavailable_before {
        "unavailable"
    } else if findings.errors.len() > flags_err_before {
        "invalid"
    } else {
        "verified"
    }
    .to_string();
    let flags_verified = flags_status == "verified";
    let flags_observed = findings.observed_absence.len() > flags_absence_before;
    let flags_unavail = findings.unavailable.len() > flags_unavailable_before;

    // Child flag inheritance evidence.
    let child_err_before = findings.errors.len();
    let child_unavailable_before = findings.unavailable.len();
    let child_absence_before = findings.observed_absence.len();
    match obj.get("process_evidence") {
        None | Some(Value::Null) => {
            findings.unavailable(format!("{ctx}:process_evidence_unavailable"));
        }
        Some(Value::Object(process)) => {
            match process.get("expected_node_options") {
                None | Some(Value::Null) => {
                    findings.unavailable(format!("{ctx}:process_expected_options_unavailable"));
                }
                Some(Value::Array(array)) => {
                    let options: Vec<String> = array
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect();
                    if options.len() != array.len() {
                        findings.err(format!("{ctx}:process_expected_options_not_string_array"));
                    }
                    if options != expected_options {
                        findings.err(format!("{ctx}:process_expected_options_mismatch"));
                    }
                }
                Some(_) => findings.err(format!("{ctx}:process_expected_options_not_array")),
            }
            let seen_true = |key: &str, findings: &mut Findings| -> Option<bool> {
                match process.get(key) {
                    None | Some(Value::Null) => {
                        findings.unavailable(format!("{ctx}:process_{key}_unavailable"));
                        None
                    }
                    Some(Value::Bool(flag)) => {
                        if !*flag {
                            findings.absent(format!("{ctx}:process_{key}_false"));
                            findings.err(format!("{ctx}:process_{key}_false"));
                        }
                        Some(*flag)
                    }
                    Some(_) => {
                        findings.err(format!("{ctx}:process_{key}_not_bool"));
                        None
                    }
                }
            };
            let _ = seen_true("loader_seen", findings);
            let _ = seen_true("app_child_seen", findings);
            let _ = seen_true("loader_has_options", findings);
            let _ = seen_true("app_child_has_options", findings);

            let entries = match process.get("entries") {
                None | Some(Value::Null) => {
                    findings.unavailable(format!("{ctx}:process_entries_unavailable"));
                    None
                }
                Some(Value::Array(array)) => {
                    if array.is_empty() {
                        findings.absent(format!("{ctx}:process_entries_empty"));
                        findings.err(format!("{ctx}:process_entries_empty"));
                    }
                    Some(array)
                }
                Some(_) => {
                    findings.err(format!("{ctx}:process_entries_not_array"));
                    None
                }
            };
            if let Some(entries) = entries {
                let mut scripts = std::collections::BTreeSet::new();
                for (index, entry) in entries.iter().enumerate() {
                    let entry_ctx = format!("{ctx}:process_entry[{index}]");
                    let Some(entry_obj) = entry.as_object() else {
                        findings.err(format!("{entry_ctx}:not_object"));
                        continue;
                    };
                    let script = match entry_obj.get("script_basename").and_then(Value::as_str) {
                        Some(script) => script.to_string(),
                        None => {
                            findings
                                .unavailable(format!("{entry_ctx}:script_basename_unavailable"));
                            String::new()
                        }
                    };
                    if !script.is_empty() {
                        scripts.insert(script.clone());
                        if script != "npm-loader.js" && script != "index.js" {
                            findings.err(format!("{entry_ctx}:unexpected_script_basename"));
                        }
                    }
                    match entry_obj.get("exe_basename").and_then(Value::as_str) {
                        None => {
                            findings.unavailable(format!("{entry_ctx}:exe_basename_unavailable"))
                        }
                        Some("ozma-js") => {}
                        Some(_) => findings.err(format!("{entry_ctx}:unexpected_exe_basename")),
                    }
                    match entry_obj.get("all_expected_options_present") {
                        None | Some(Value::Null) => {
                            findings.unavailable(format!(
                                "{entry_ctx}:all_expected_options_unavailable"
                            ));
                        }
                        Some(Value::Bool(true)) => {}
                        Some(Value::Bool(false)) => {
                            findings
                                .absent(format!("{entry_ctx}:all_expected_options_present_false"));
                            findings.err(format!("{entry_ctx}:all_expected_options_present_false"));
                        }
                        Some(_) => {
                            findings.err(format!("{entry_ctx}:all_expected_options_not_bool"))
                        }
                    }
                    match entry_obj.get("node_options_present") {
                        None | Some(Value::Null) => {
                            findings.unavailable(format!(
                                "{entry_ctx}:node_options_present_unavailable"
                            ));
                        }
                        Some(Value::Array(array)) => {
                            let mut present = Vec::with_capacity(array.len());
                            for item in array {
                                match item.as_str() {
                                    Some(text) => present.push(text.to_string()),
                                    None => findings
                                        .err(format!("{entry_ctx}:present_option_not_string")),
                                }
                            }
                            for option in &present {
                                if FORBIDDEN_NODE_OPTION_SUBSTRINGS
                                    .iter()
                                    .any(|needle| option.contains(needle))
                                {
                                    findings.err(format!(
                                        "{entry_ctx}:forbidden_full_gc_option_present"
                                    ));
                                }
                            }
                            for option in &expected_options {
                                if !present.contains(option) {
                                    findings.absent(format!(
                                        "{entry_ctx}:missing_expected_option:{option}"
                                    ));
                                    findings.err(format!("{entry_ctx}:missing_expected_option"));
                                }
                            }
                            if present != expected_options {
                                findings.err(format!("{entry_ctx}:present_options_mismatch"));
                            }
                        }
                        Some(_) => {
                            findings.err(format!("{entry_ctx}:node_options_present_not_array"))
                        }
                    }
                }
                for required_script in ["npm-loader.js", "index.js"] {
                    if !scripts.contains(required_script) {
                        findings.absent(format!("{ctx}:process_entry_absent:{required_script}"));
                        findings.err(format!("{ctx}:process_entry_absent"));
                    }
                }
                match process.get("process_count") {
                    None | Some(Value::Null) => {
                        findings.unavailable(format!("{ctx}:process_count_unavailable"));
                    }
                    Some(value) => match value.as_u64() {
                        Some(count) => {
                            if count != entries.len() as u64 || count < 2 {
                                findings.err(format!("{ctx}:process_count_mismatch"));
                            }
                        }
                        None => {
                            findings.err(format!("{ctx}:process_count_not_nonnegative_integer"))
                        }
                    },
                }
            }
        }
        Some(_) => {
            findings.err(format!("{ctx}:process_evidence_not_object"));
        }
    }
    let child_status = if findings.observed_absence.len() > child_absence_before {
        "observed_absence"
    } else if findings.unavailable.len() > child_unavailable_before {
        "unavailable"
    } else if findings.errors.len() > child_err_before {
        "invalid"
    } else {
        "verified"
    }
    .to_string();
    let child_verified = child_status == "verified";
    let _ = (flags_observed, flags_unavail);
    InheritanceEvidence {
        node_options,
        forced_full_gc_flags,
        no_forced_full_gc,
        child_status,
        flags_status,
        child_verified,
        flags_verified,
    }
}

fn validate_run(
    value: &Value,
    expected: &RunSpec,
    input_name: &str,
    findings: &mut Findings,
) -> RunData {
    let ctx = expected.key;
    let mut data = RunData {
        key: expected.key,
        name: safe_name(input_name),
        run_id: String::new(),
        pair_id: String::new(),
        role: String::new(),
        candidate: String::new(),
        order_position: None,
        rows: None,
        elapsed_s: None,
        reported_peak_pss: None,
        recomputed_peak_pss: None,
        reported_peak_rss: None,
        recomputed_peak_rss: None,
        reported_last_pss: None,
        recomputed_last_pss: None,
        drops: Vec::new(),
        counts_value: None,
        evidence_value: None,
        extra_turns_value: None,
        compaction_value: None,
        node_options: None,
        expected_node_options: expected
            .node_options
            .iter()
            .map(|item| item.to_string())
            .collect(),
        forced_full_gc_flags: None,
        no_forced_full_gc: None,
        child_status: "unavailable".to_string(),
        flags_status: "unavailable".to_string(),
        child_verified: false,
        flags_verified: false,
        child_observed_absence: false,
        child_unavailable: false,
        flags_observed_absence: false,
        flags_unavailable: false,
        host_load: Value::Null,
        host_load_status: "unavailable".to_string(),
        close_clean: false,
        exit_status: None,
        turns_requested: None,
        turns_completed: None,
        markers_ok: false,
        accounting_ok: false,
        compaction_observed: false,
        completion_checks_ok: false,
    };
    let Some(obj) = value.as_object() else {
        findings.err(format!("{ctx}:root_not_object"));
        return data;
    };

    let compare_string = |obj: &Map<String, Value>,
                          key: &str,
                          expected_value: &str,
                          code: &str,
                          findings: &mut Findings|
     -> Option<String> {
        let value = str_field(obj, key, ctx, findings);
        if let Some(actual) = &value {
            if actual != expected_value {
                findings.err(code);
            }
        }
        value
    };
    data.run_id = compare_string(
        obj,
        "run_id",
        expected.run_id,
        &format!("{ctx}:run_id_mismatch"),
        findings,
    )
    .unwrap_or_default();
    let _ = compare_string(
        obj,
        "arm",
        expected.arm,
        &format!("{ctx}:arm_mismatch"),
        findings,
    );
    data.pair_id = compare_string(
        obj,
        "pair_id",
        expected.pair_id,
        &format!("{ctx}:pair_id_mismatch"),
        findings,
    )
    .unwrap_or_default();
    data.role = compare_string(
        obj,
        "role",
        expected.role,
        &format!("{ctx}:role_mismatch"),
        findings,
    )
    .unwrap_or_default();
    data.candidate = compare_string(
        obj,
        "candidate",
        expected.candidate,
        &format!("{ctx}:candidate_mismatch"),
        findings,
    )
    .unwrap_or_default();
    data.order_position = u64_field(obj, "order_position", ctx, findings);
    if let Some(position) = data.order_position {
        if position != expected.order_position {
            findings.err(format!("{ctx}:order_position_mismatch"));
        }
    }
    let _ = compare_string(
        obj,
        "phase",
        "final",
        &format!("{ctx}:phase_mismatch"),
        findings,
    );
    let _ = compare_string(
        obj,
        "label",
        EXPECTED_LABEL,
        &format!("{ctx}:label_mismatch"),
        findings,
    );
    let _ = compare_string(
        obj,
        "criteria_sha256",
        EXPECTED_CRITERIA_SHA256,
        &format!("{ctx}:criteria_sha256_mismatch"),
        findings,
    );
    let _ = compare_string(
        obj,
        "parent_criteria_sha256",
        EXPECTED_CRITERIA_SHA256,
        &format!("{ctx}:parent_criteria_sha256_mismatch"),
        findings,
    );
    let _ = compare_string(
        obj,
        "followup_plan_sha256",
        EXPECTED_PLAN_SHA256,
        &format!("{ctx}:followup_plan_sha256_mismatch"),
        findings,
    );
    let _ = compare_string(
        obj,
        "copilot_version",
        "1.0.63",
        &format!("{ctx}:copilot_version_mismatch"),
        findings,
    );
    let _ = compare_string(
        obj,
        "engine_runtime_version",
        "v24.22.1",
        &format!("{ctx}:engine_runtime_version_mismatch"),
        findings,
    );
    let _ = compare_string(
        obj,
        "host",
        "embedded ozma-js Node24",
        &format!("{ctx}:host_mismatch"),
        findings,
    );
    for (key, expected_flag, code) in [
        (
            "exploratory_post_screen",
            true,
            "exploratory_post_screen_mismatch",
        ),
        (
            "followup_independent",
            true,
            "followup_independent_mismatch",
        ),
        (
            "primary_result_preserved",
            true,
            "primary_result_preserved_mismatch",
        ),
    ] {
        if let Some(flag) = bool_field(obj, key, ctx, findings) {
            if flag != expected_flag {
                findings.err(format!("{ctx}:{code}"));
            }
        }
    }
    for (key, expected_value, code) in [
        (
            "max_prompt_tokens_env",
            EXPECTED_MAX_PROMPT_TOKENS,
            "max_prompt_tokens_env_mismatch",
        ),
        (
            "max_output_tokens_env",
            EXPECTED_MAX_OUTPUT_TOKENS,
            "max_output_tokens_env_mismatch",
        ),
        (
            "lines_per_response",
            EXPECTED_LINES,
            "lines_per_response_mismatch",
        ),
        (
            "turns_requested",
            EXPECTED_TURNS,
            "turns_requested_mismatch",
        ),
        (
            "turns_completed",
            EXPECTED_TURNS,
            "turns_completed_mismatch",
        ),
    ] {
        if let Some(number) = u64_field(obj, key, ctx, findings) {
            if number != expected_value {
                findings.err(format!("{ctx}:{code}"));
            }
        }
    }
    data.turns_requested = obj.get("turns_requested").and_then(Value::as_u64);
    data.turns_completed = obj.get("turns_completed").and_then(Value::as_u64);
    if let Some(settle) = f64_field(obj, "settle_s", ctx, findings) {
        if (settle - EXPECTED_SETTLE_SECONDS).abs() > 1e-9 {
            findings.err(format!("{ctx}:settle_s_mismatch"));
        }
    }
    if let Some(limit) = f64_field(obj, "arm_limit_seconds", ctx, findings) {
        if (limit - EXPECTED_ARM_LIMIT_SECONDS).abs() > 1e-9 {
            findings.err(format!("{ctx}:arm_limit_seconds_mismatch"));
        }
    }
    data.elapsed_s = f64_field(obj, "elapsed_s", ctx, findings);
    if data.elapsed_s.map(|value| value <= 0.0).unwrap_or(false) {
        findings.err(format!("{ctx}:elapsed_s_nonpositive"));
    }

    for (key, expected_value, code) in [
        ("completed", true, "not_completed"),
        ("timed_out", false, "timed_out"),
        ("partial_preserved", false, "partial_result_preserved"),
        (
            "all_visible_markers_seen",
            true,
            "not_all_visible_markers_seen",
        ),
        (
            "visible_marker_checks_ok",
            true,
            "visible_marker_checks_failed",
        ),
        (
            "request_markers_in_provider_bodies",
            true,
            "request_markers_in_provider_bodies_false",
        ),
        (
            "response_markers_in_server_responses",
            true,
            "response_markers_in_server_responses_false",
        ),
    ] {
        if let Some(flag) = bool_field(obj, key, ctx, findings) {
            if flag != expected_value {
                findings.err(format!("{ctx}:{code}"));
            }
        }
    }
    if let Some(failure) = field(obj, "failure", ctx, findings) {
        if !failure.is_null() {
            findings.err(format!("{ctx}:failure_present"));
        }
    }
    if let Some(pending) = field(obj, "pending_incomplete_request", ctx, findings) {
        if !pending.is_null() {
            findings.err(format!("{ctx}:pending_incomplete_request_present"));
        }
    }
    if let Some(count) = u64_field(obj, "observed_output_markers", ctx, findings) {
        if count != EXPECTED_TURNS {
            findings.err(format!("{ctx}:observed_output_markers_mismatch"));
        }
    }
    if let Some(count) = u64_field(obj, "visible_markers_checked", ctx, findings) {
        if count != EXPECTED_TURNS {
            findings.err(format!("{ctx}:visible_markers_checked_mismatch"));
        }
    }
    if let Some(array) = arr_field(obj, "missing_markers", ctx, findings) {
        if !array.is_empty() {
            findings.err(format!("{ctx}:missing_markers_present"));
            findings.absent(format!("{ctx}:missing_markers_observed"));
        }
    }
    if let Some(count) = u64_field(obj, "missing_marker_count", ctx, findings) {
        if count != 0 {
            findings.err(format!("{ctx}:missing_marker_count_nonzero"));
        }
    }
    if let Some(array) = arr_field(obj, "missing_markers_after_compaction", ctx, findings) {
        if !array.is_empty() {
            findings.err(format!("{ctx}:missing_markers_after_compaction_present"));
            findings.absent(format!("{ctx}:missing_markers_after_compaction_observed"));
        }
    }

    // Close / clean semantics.
    if let Some(close) = obj_field(obj, "close", ctx, findings) {
        for (key, expected_value, code) in [
            ("clean", true, "close_not_clean"),
            ("eof_seen", true, "close_eof_not_seen"),
        ] {
            if let Some(flag) = bool_field(close, key, ctx, findings) {
                if flag != expected_value {
                    findings.err(format!("{ctx}:{code}"));
                }
            }
        }
        if let Some(status) = u64_field(close, "exit_status", ctx, findings) {
            data.exit_status = Some(status);
            if status != 0 {
                findings.err(format!("{ctx}:exit_status_nonzero"));
            }
        }
        let method = str_field(close, "method", ctx, findings);
        if let Some(method) = &method {
            if method != "/exit" {
                findings.err(format!("{ctx}:close_method_not_exit"));
            }
        }
        match field(close, "signal", ctx, findings) {
            Some(value) if !value.is_null() => findings.err(format!("{ctx}:close_signal_present")),
            _ => {}
        }
        data.close_clean = close.get("clean").and_then(Value::as_bool) == Some(true)
            && close.get("eof_seen").and_then(Value::as_bool) == Some(true)
            && data.exit_status == Some(0)
            && method.as_deref() == Some("/exit")
            && close.get("signal").map(Value::is_null).unwrap_or(false);
    }

    // Contamination, namespace, workspace, tool grants.
    if let Some(grants) = arr_field(obj, "tool_grants", ctx, findings) {
        if !grants.is_empty() {
            findings.err(format!("{ctx}:tool_grants_present"));
        }
    }
    if let Some(credentials) = obj_field(obj, "credentials", ctx, findings) {
        for key in [
            "github_token_env",
            "provider_api_key_env",
            "provider_bearer_token_env",
        ] {
            if let Some(flag) = bool_field(credentials, key, ctx, findings) {
                if flag {
                    findings.err(format!("{ctx}:credential_contamination_{key}"));
                }
            }
        }
    }
    if let Some(network) = obj_field(obj, "network", ctx, findings) {
        for (key, expected_flag, code) in [
            ("ambient_env_forwarded", false, "ambient_env_forwarded"),
            (
                "credentials_in_child_env",
                false,
                "credentials_in_child_env",
            ),
            ("default_route_present", false, "default_route_present"),
        ] {
            if let Some(flag) = bool_field(network, key, ctx, findings) {
                if flag != expected_flag {
                    findings.err(format!("{ctx}:{code}"));
                }
            }
        }
        if let Some(value) = str_field(network, "external_connect", ctx, findings) {
            if value != "denied" {
                findings.err(format!("{ctx}:external_connect_not_denied"));
            }
        }
        if let Some(value) = str_field(network, "external_probe_errno", ctx, findings) {
            if value.is_empty() || value == "0" {
                findings.err(format!("{ctx}:external_probe_not_denied"));
            }
        }
        if let Some(interfaces) = string_array(network, "interfaces", ctx, findings) {
            if interfaces.len() != 1 || interfaces[0] != "lo" {
                findings.err(format!("{ctx}:namespace_interfaces_not_only_lo"));
            }
        }
        if let Some(value) = str_field(network, "loopback_connect", ctx, findings) {
            if value != "allowed" {
                findings.err(format!("{ctx}:loopback_connect_not_allowed"));
            }
        }
        if let Some(method) = str_field(network, "method", ctx, findings) {
            if !method.contains("unshare")
                || !method.contains("--net")
                || !method.contains("namespace")
            {
                findings.err(format!("{ctx}:namespace_method_mismatch"));
            }
        }
        if let Some(proxies) = str_field(network, "proxies", ctx, findings) {
            if !proxies.contains("loopback") || !proxies.contains("NO_PROXY") {
                findings.err(format!("{ctx}:proxy_policy_mismatch"));
            }
        }
    }
    if let Some(workspace) = obj_field(obj, "workspace", ctx, findings) {
        for (key, expected_flag, code) in [
            ("disposable_cleaned", true, "workspace_not_cleaned"),
            ("empty_at_start", true, "workspace_not_empty_at_start"),
            (
                "session_only_folder_confirmation",
                true,
                "session_only_trust_confirmation_missing",
            ),
            (
                "trusted_folder_persisted",
                false,
                "trusted_folder_persisted",
            ),
            ("workdir_unchanged", true, "workspace_modified"),
        ] {
            if let Some(flag) = bool_field(workspace, key, ctx, findings) {
                if flag != expected_flag {
                    findings.err(format!("{ctx}:{code}"));
                }
            }
        }
        let _ = u64_field(workspace, "home_files_created", ctx, findings);
    }
    if let Some(provider) = str_field(obj, "provider", ctx, findings) {
        if !provider.contains("loopback") || !provider.contains("BYOK") {
            findings.err(format!("{ctx}:provider_not_documented_loopback_byok"));
        }
    }
    if let Some(paths) = string_array(obj, "provider_request_paths", ctx, findings) {
        if paths.len() != 1 || paths[0] != "/v1/messages" {
            findings.err(format!("{ctx}:provider_request_paths_mismatch"));
        }
    }
    if let Some(provider_fields) = obj_field(obj, "provider_request_fields", ctx, findings) {
        if let Some(headers) = arr_field(provider_fields, "auth_headers", ctx, findings) {
            if !headers.is_empty() {
                findings.err(format!("{ctx}:provider_auth_headers_present"));
            }
        }
        if let Some(flag) = bool_field(provider_fields, "stream_requested", ctx, findings) {
            if !flag {
                findings.err(format!("{ctx}:provider_stream_not_requested"));
            }
        }
    }

    // Completion checks: ok/errors are structural; checks object is evidence.
    match obj.get("completion_checks") {
        None | Some(Value::Null) => {
            findings.unavailable(format!("{ctx}:completion_checks_unavailable"))
        }
        Some(Value::Object(checks)) => {
            let ok = checks.get("ok").and_then(Value::as_bool);
            match ok {
                Some(true) => data.completion_checks_ok = true,
                Some(false) => findings.err(format!("{ctx}:completion_checks_not_ok")),
                None => findings.unavailable(format!("{ctx}:completion_checks_ok_unavailable")),
            }
            match checks.get("errors") {
                None | Some(Value::Null) => {
                    findings.unavailable(format!("{ctx}:completion_checks_errors_unavailable"))
                }
                Some(Value::Array(errors)) => {
                    if !errors.is_empty() {
                        findings.err(format!("{ctx}:completion_checks_errors_present"));
                    }
                }
                Some(_) => findings.err(format!("{ctx}:completion_checks_errors_not_array")),
            }
            match checks.get("checks") {
                None | Some(Value::Null) => {
                    findings.unavailable(format!("{ctx}:completion_check_map_unavailable"))
                }
                Some(Value::Object(map)) => {
                    for key in REQUIRED_COMPLETION_CHECKS {
                        match map.get(key) {
                            None | Some(Value::Null) => findings
                                .unavailable(format!("{ctx}:completion_check_{key}_unavailable")),
                            Some(Value::Bool(true)) => {}
                            Some(Value::Bool(false)) => {
                                findings
                                    .absent(format!("{ctx}:completion_check_{key}_observed_false"));
                                findings.err(format!("{ctx}:completion_check_{key}_false"));
                            }
                            Some(_) => {
                                findings.err(format!("{ctx}:completion_check_{key}_not_bool"))
                            }
                        }
                    }
                }
                Some(_) => findings.err(format!("{ctx}:completion_checks_checks_not_object")),
            }
        }
        Some(_) => findings.err(format!("{ctx}:completion_checks_not_object")),
    }

    // Checkpoints: preserve existing shape and monotonic consistency.
    match obj.get("checkpoints") {
        None | Some(Value::Null) => findings.unavailable(format!("{ctx}:checkpoints_unavailable")),
        Some(Value::Array(checkpoints)) => {
            if checkpoints.is_empty() {
                findings.absent(format!("{ctx}:checkpoints_empty"));
                findings.unavailable(format!("{ctx}:checkpoints_unavailable"));
            }
        }
        Some(_) => findings.err(format!("{ctx}:checkpoints_not_array")),
    }

    // Host load recorded.
    match obj.get("host_load") {
        None | Some(Value::Null) => {
            data.host_load_status = "unavailable".to_string();
            findings.unavailable(format!("{ctx}:host_load_unavailable"));
        }
        Some(Value::Object(host_load)) => {
            let load_pair =
                |key: &str, findings: &mut Findings| -> Option<f64> {
                    let obj = match host_load.get(key) {
                        None | Some(Value::Null) => {
                            findings.unavailable(format!("{ctx}:host_load_{key}_unavailable"));
                            return None;
                        }
                        Some(Value::Object(obj)) => obj,
                        Some(_) => {
                            findings.err(format!("{ctx}:host_load_{key}_not_object"));
                            return None;
                        }
                    };
                    let load1 = match obj.get("load1") {
                        Some(value) => match value.as_f64() {
                            Some(number) if number.is_finite() && number >= 0.0 => Some(number),
                            _ => {
                                findings.err(format!("{ctx}:host_load_{key}_load1_invalid"));
                                None
                            }
                        },
                        None => {
                            findings
                                .unavailable(format!("{ctx}:host_load_{key}_load1_unavailable"));
                            None
                        }
                    };
                    match obj.get("load5") {
                        Some(value)
                            if value
                                .as_f64()
                                .map(|n| n.is_finite() && n >= 0.0)
                                .unwrap_or(false) => {}
                        Some(_) => findings.err(format!("{ctx}:host_load_{key}_load5_invalid")),
                        None => {
                            findings.unavailable(format!("{ctx}:host_load_{key}_load5_unavailable"))
                        }
                    }
                    match obj.get("load15") {
                        Some(value)
                            if value
                                .as_f64()
                                .map(|n| n.is_finite() && n >= 0.0)
                                .unwrap_or(false) => {}
                        Some(_) => findings.err(format!("{ctx}:host_load_{key}_load15_invalid")),
                        None => findings
                            .unavailable(format!("{ctx}:host_load_{key}_load15_unavailable")),
                    }
                    match obj.get("cpu_count") {
                        Some(value) if value.as_u64().map(|n| n > 0).unwrap_or(false) => {}
                        Some(_) => findings.err(format!("{ctx}:host_load_{key}_cpu_count_invalid")),
                        None => findings
                            .unavailable(format!("{ctx}:host_load_{key}_cpu_count_unavailable")),
                    }
                    match obj.get("runnable_over_total") {
                        Some(Value::String(text)) if !text.is_empty() => {}
                        Some(_) => findings.err(format!("{ctx}:host_load_{key}_runnable_invalid")),
                        None => findings
                            .unavailable(format!("{ctx}:host_load_{key}_runnable_unavailable")),
                    }
                    load1
                };
            let start_load = load_pair("start", findings);
            let end_load = load_pair("end", findings);
            let delta = match host_load.get("load1_delta") {
                Some(value) => match value.as_f64() {
                    Some(number) if number.is_finite() => Some(number),
                    _ => {
                        findings.err(format!("{ctx}:host_load_delta_invalid"));
                        None
                    }
                },
                None => {
                    findings.unavailable(format!("{ctx}:host_load_delta_unavailable"));
                    None
                }
            };
            if let (Some(start), Some(end), Some(delta)) = (start_load, end_load, delta) {
                if ((end - start) - delta).abs() > 0.011 {
                    findings.err(format!("{ctx}:host_load_delta_mismatch"));
                }
                data.host_load = json!({
                    "start_load1": start,
                    "end_load1": end,
                    "load1_delta": delta,
                    "delta_recomputed": round6(end - start),
                });
                data.host_load_status = "verified".to_string();
            } else if data.host_load_status != "unavailable" {
                data.host_load_status = "unavailable".to_string();
            }
        }
        Some(_) => {
            data.host_load_status = "invalid".to_string();
            findings.err(format!("{ctx}:host_load_not_object"));
        }
    }

    // Rows, row_fields, recomputed peaks.
    if let Some(row_fields) = string_array(obj, "row_fields", ctx, findings) {
        let matches = row_fields.len() == REQUIRED_ROW_FIELDS.len()
            && row_fields
                .iter()
                .zip(REQUIRED_ROW_FIELDS.iter())
                .all(|(left, right)| left == right);
        if !matches {
            findings.err(format!("{ctx}:row_fields_mismatch"));
        }
    }
    if let Some(rows_value) = field(obj, "rows", ctx, findings) {
        data.rows = parse_rows(rows_value, ctx, findings);
    }
    if let Some(rows) = &data.rows {
        if rows.len() as u64 != EXPECTED_TURNS {
            findings.err(format!("{ctx}:row_count_mismatch_expected_100"));
        }
        data.markers_ok = validate_rows(rows, ctx, findings);
        data.drops = recompute_drops(rows);
        let peak_pss = rows.iter().map(|row| row.pss_kib).max().unwrap_or(0);
        let peak_rss = rows.iter().map(|row| row.rss_kib).max().unwrap_or(0);
        let last_pss = rows.last().map(|row| row.pss_kib).unwrap_or(0);
        data.recomputed_peak_pss = Some(peak_pss);
        data.recomputed_peak_rss = Some(peak_rss);
        data.recomputed_last_pss = Some(last_pss);
        if let Some(reported) = u64_field(obj, "peak_pss_kib", ctx, findings) {
            data.reported_peak_pss = Some(reported);
            if reported != peak_pss {
                findings.err(format!("{ctx}:reported_peak_pss_mismatch_rows"));
            }
        }
        if let Some(reported) = u64_field(obj, "peak_rss_kib", ctx, findings) {
            data.reported_peak_rss = Some(reported);
            if reported != peak_rss {
                findings.err(format!("{ctx}:reported_peak_rss_mismatch_rows"));
            }
        }
        if let Some(reported) = u64_field(obj, "last_turn_pss_kib", ctx, findings) {
            data.reported_last_pss = Some(reported);
            if reported != last_pss {
                findings.err(format!("{ctx}:reported_last_turn_pss_mismatch_rows"));
            }
        }
    }

    // Row-derived request/response accounting.
    let mut rows_sum_new = None;
    let mut rows_sum_extra = None;
    let mut rows_matched = None;
    let mut rows_observed = None;
    let mut rows_completion_requests = None;
    if let Some(rows) = &data.rows {
        let mut sum_new = 0u64;
        let mut sum_extra = 0u64;
        let mut matched = 0u64;
        let mut observed = 0u64;
        let mut completion_requests = 0u64;
        for (index, row) in rows.iter().enumerate() {
            sum_new = sum_new.saturating_add(row.new_requests);
            sum_extra = sum_extra.saturating_add(row.extra_requests);
            let request_marker = format!("CTXMARK_{index:04}");
            let response_marker = format!("ENDREPLY{index:04}");
            if row.request_marker_in_body
                && row.request_marker == request_marker
                && row.response_marker == response_marker
                && row.visible_ok
            {
                matched += 1;
            }
            if row.visible_ok && row.visible_marker == response_marker {
                observed += 1;
            }
            if row.request_marker_in_body && row.request_marker == request_marker {
                completion_requests += 1;
            }
        }
        rows_sum_new = Some(sum_new);
        rows_sum_extra = Some(sum_extra);
        rows_matched = Some(matched);
        rows_observed = Some(observed);
        rows_completion_requests = Some(completion_requests);
    }

    let mut accounting_ok = true;
    if let Some(counts) = obj_field(obj, "counts_distinct", ctx, findings) {
        let expected_turn = u64_field(
            counts,
            "expected_turn_completion_request_count",
            ctx,
            findings,
        );
        let turn_requests = u64_field(counts, "turn_completion_request_count", ctx, findings);
        let provider_requests = u64_field(counts, "provider_request_count", ctx, findings);
        let expected_server = u64_field(counts, "expected_server_response_count", ctx, findings);
        let server_responses = u64_field(counts, "server_response_count", ctx, findings);
        let extra_requests = u64_field(counts, "extra_provider_request_count", ctx, findings);
        let without_output = u64_field(
            counts,
            "provider_requests_without_completed_output",
            ctx,
            findings,
        );
        let expected_completion =
            u64_field(counts, "expected_completion_response_count", ctx, findings);
        let matched_completion =
            u64_field(counts, "matched_completion_response_count", ctx, findings);
        let expected_output = u64_field(counts, "expected_output_marker_count", ctx, findings);
        let observed_output = u64_field(counts, "observed_output_marker_count", ctx, findings);
        let request_ok = bool_field(counts, "request_count_ok", ctx, findings);
        let response_ok = bool_field(counts, "response_count_ok", ctx, findings);
        let output_ok = bool_field(counts, "output_marker_count_ok", ctx, findings);
        for (actual, code) in [
            (
                expected_turn == Some(EXPECTED_TURNS),
                "expected_turn_completion_request_count_mismatch",
            ),
            (
                expected_server == Some(EXPECTED_TURNS),
                "expected_server_response_count_mismatch",
            ),
            (
                expected_completion == Some(EXPECTED_TURNS),
                "expected_completion_response_count_mismatch",
            ),
            (
                expected_output == Some(EXPECTED_TURNS),
                "expected_output_marker_count_mismatch",
            ),
            (
                observed_output == Some(EXPECTED_TURNS),
                "observed_output_marker_count_mismatch",
            ),
            (
                matched_completion == Some(EXPECTED_TURNS),
                "matched_completion_response_count_mismatch",
            ),
            (
                turn_requests == Some(EXPECTED_TURNS),
                "turn_completion_request_count_mismatch",
            ),
            (
                without_output == Some(0),
                "provider_requests_without_completed_output_nonzero",
            ),
        ] {
            if !actual {
                accounting_ok = false;
                findings.err(format!("{ctx}:{code}"));
            }
        }
        if let Some(row_new) = rows_sum_new {
            if provider_requests != Some(row_new) {
                accounting_ok = false;
                findings.err(format!("{ctx}:provider_request_count_mismatch_rows"));
            }
            if server_responses != Some(row_new) {
                accounting_ok = false;
                findings.err(format!("{ctx}:server_response_count_mismatch_rows"));
            }
        }
        if let Some(row_extra) = rows_sum_extra {
            if extra_requests != Some(row_extra) {
                accounting_ok = false;
                findings.err(format!("{ctx}:extra_provider_request_count_mismatch"));
            }
            if let (Some(turn_requests), Some(extra), Some(provider)) =
                (turn_requests, extra_requests, provider_requests)
            {
                if provider != turn_requests.saturating_add(extra) {
                    accounting_ok = false;
                    findings.err(format!("{ctx}:provider_request_count_inconsistent"));
                }
            }
        }
        if let Some(row_matched) = rows_matched {
            if matched_completion != Some(row_matched) {
                accounting_ok = false;
                findings.err(format!(
                    "{ctx}:matched_completion_response_count_mismatch_rows"
                ));
            }
        }
        if let Some(row_observed) = rows_observed {
            if observed_output != Some(row_observed) {
                accounting_ok = false;
                findings.err(format!("{ctx}:observed_output_marker_count_mismatch_rows"));
            }
        }
        if let Some(row_turn_requests) = rows_completion_requests {
            if turn_requests != Some(row_turn_requests) {
                accounting_ok = false;
                findings.err(format!("{ctx}:turn_completion_request_count_mismatch_rows"));
            }
        }
        if let (Some(expected_turn), Some(turn_requests), Some(extra), Some(provider)) = (
            expected_turn,
            turn_requests,
            extra_requests,
            provider_requests,
        ) {
            let expected_request_ok =
                turn_requests == expected_turn && provider == turn_requests.saturating_add(extra);
            if request_ok != Some(expected_request_ok) {
                accounting_ok = false;
                findings.err(format!("{ctx}:request_count_ok_flag_mismatch"));
            }
            if !expected_request_ok {
                accounting_ok = false;
                findings.err(format!("{ctx}:request_count_accounting_failed"));
            }
        }
        if let (
            Some(expected_completion),
            Some(matched_completion),
            Some(expected_server),
            Some(extra),
            Some(server_responses),
            Some(provider_requests),
        ) = (
            expected_completion,
            matched_completion,
            expected_server,
            extra_requests,
            server_responses,
            provider_requests,
        ) {
            let expected_response_ok = matched_completion == expected_completion
                && server_responses == expected_server.saturating_add(extra)
                && server_responses == provider_requests;
            if response_ok != Some(expected_response_ok) {
                accounting_ok = false;
                findings.err(format!("{ctx}:response_count_ok_flag_mismatch"));
            }
            if !expected_response_ok {
                accounting_ok = false;
                findings.err(format!("{ctx}:response_count_accounting_failed"));
            }
        }
        if let (Some(expected_output), Some(observed_output)) = (expected_output, observed_output) {
            let expected_output_ok = observed_output == expected_output;
            if output_ok != Some(expected_output_ok) {
                accounting_ok = false;
                findings.err(format!("{ctx}:output_marker_count_ok_flag_mismatch"));
            }
            if !expected_output_ok {
                accounting_ok = false;
                findings.err(format!("{ctx}:output_marker_count_accounting_failed"));
            }
        }
        data.counts_value = Some(Value::Object(counts.clone()));
    }
    data.accounting_ok = accounting_ok;

    if let Some(evidence) = obj_field(obj, "request_response_evidence", ctx, findings) {
        let extra = u64_field(evidence, "extra_provider_requests", ctx, findings);
        let provider = u64_field(evidence, "provider_requests", ctx, findings);
        let server = u64_field(evidence, "server_responses_generated", ctx, findings);
        let completion = u64_field(evidence, "turn_completion_requests", ctx, findings);
        let matched = u64_field(evidence, "matched_completion_responses", ctx, findings);
        let visible = u64_field(evidence, "visible_output_markers", ctx, findings);
        let last_request = u64_field(evidence, "last_request_bytes", ctx, findings);
        let last_response = u64_field(evidence, "last_response_bytes", ctx, findings);
        for (key, expected_flag, code) in [
            (
                "requests_have_current_prompt_marker",
                true,
                "evidence_prompt_marker_false",
            ),
            (
                "responses_have_current_end_marker",
                true,
                "evidence_response_marker_false",
            ),
        ] {
            if let Some(flag) = bool_field(evidence, key, ctx, findings) {
                if flag != expected_flag {
                    findings.err(format!("{ctx}:{code}"));
                }
            }
        }
        if let Some(row_extra) = rows_sum_extra {
            if extra != Some(row_extra) {
                findings.err(format!("{ctx}:evidence_extra_provider_requests_mismatch"));
            }
        }
        if let Some(row_new) = rows_sum_new {
            if provider != Some(row_new) {
                findings.err(format!("{ctx}:evidence_provider_requests_mismatch"));
            }
            if server != Some(row_new) {
                findings.err(format!("{ctx}:evidence_server_responses_mismatch"));
            }
        }
        if completion != Some(EXPECTED_TURNS) {
            findings.err(format!("{ctx}:evidence_turn_completion_requests_mismatch"));
        }
        if matched != Some(EXPECTED_TURNS) {
            findings.err(format!("{ctx}:evidence_matched_completions_mismatch"));
        }
        if visible != Some(EXPECTED_TURNS) {
            findings.err(format!("{ctx}:evidence_visible_output_markers_mismatch"));
        }
        if let Some(rows) = &data.rows {
            if let (Some(last_row), Some(last_request), Some(last_response)) =
                (rows.last(), last_request, last_response)
            {
                if last_request != last_row.request_bytes {
                    findings.err(format!("{ctx}:evidence_last_request_bytes_mismatch"));
                }
                if last_response != last_row.response_bytes {
                    findings.err(format!("{ctx}:evidence_last_response_bytes_mismatch"));
                }
            }
        }
        data.evidence_value = Some(Value::Object(evidence.clone()));
    }

    if let Some(entries) = arr_field(obj, "extra_provider_request_turns", ctx, findings) {
        let mut seen_turns = std::collections::BTreeSet::new();
        let mut expected_turns = std::collections::BTreeSet::new();
        if let Some(rows) = &data.rows {
            for (index, row) in rows.iter().enumerate() {
                if row.extra_requests > 0 {
                    expected_turns.insert(index as u64);
                }
            }
        }
        for (entry_index, entry) in entries.iter().enumerate() {
            let entry_ctx = format!("{ctx}:extra_turn[{entry_index}]");
            let Some(entry_obj) = entry.as_object() else {
                findings.err(format!("{entry_ctx}:not_object"));
                continue;
            };
            let turn = u64_field(entry_obj, "turn", &entry_ctx, findings);
            let extra_count = u64_field(entry_obj, "extra_count", &entry_ctx, findings);
            if let Some(turn) = turn {
                if !seen_turns.insert(turn) {
                    findings.err(format!("{entry_ctx}:duplicate_turn"));
                }
                if let Some(rows) = &data.rows {
                    match rows.get(turn as usize) {
                        Some(row) => {
                            if row.extra_requests == 0 {
                                findings.err(format!("{entry_ctx}:unexpected_extra_request_turn"));
                            }
                            if extra_count != Some(row.extra_requests) {
                                findings.err(format!("{entry_ctx}:extra_count_mismatch"));
                            }
                        }
                        None => findings.err(format!("{entry_ctx}:turn_out_of_range")),
                    }
                }
            }
            if let Some(requests) = arr_field(entry_obj, "requests", &entry_ctx, findings) {
                if extra_count
                    .map(|count| count as usize != requests.len())
                    .unwrap_or(false)
                {
                    findings.err(format!("{entry_ctx}:requests_length_mismatch"));
                }
                for (request_index, request) in requests.iter().enumerate() {
                    let request_ctx = format!("{entry_ctx}:request[{request_index}]");
                    let Some(request_obj) = request.as_object() else {
                        findings.err(format!("{request_ctx}:not_object"));
                        continue;
                    };
                    let request_turn = u64_field(request_obj, "last_turn", &request_ctx, findings);
                    if let (Some(turn), Some(request_turn)) = (turn, request_turn) {
                        if request_turn != turn {
                            findings.err(format!("{request_ctx}:last_turn_mismatch"));
                        }
                    }
                    if let (Some(turn), Some(marker)) = (
                        turn,
                        str_field(request_obj, "request_marker", &request_ctx, findings),
                    ) {
                        if marker != format!("CTXMARK_{turn:04}") {
                            findings.err(format!("{request_ctx}:request_marker_mismatch"));
                        }
                    }
                    if let (Some(turn), Some(marker)) = (
                        turn,
                        str_field(request_obj, "response_marker", &request_ctx, findings),
                    ) {
                        if marker != format!("ENDREPLY{turn:04}") {
                            findings.err(format!("{request_ctx}:response_marker_mismatch"));
                        }
                    }
                    if u64_field(request_obj, "request_bytes", &request_ctx, findings) == Some(0) {
                        findings.err(format!("{request_ctx}:request_bytes_zero"));
                    }
                    if u64_field(request_obj, "response_bytes", &request_ctx, findings) == Some(0) {
                        findings.err(format!("{request_ctx}:response_bytes_zero"));
                    }
                }
            }
        }
        if data.rows.is_some() && seen_turns != expected_turns {
            findings.err(format!(
                "{ctx}:extra_provider_request_turns_coverage_mismatch"
            ));
        }
        data.extra_turns_value = Some(Value::Array(entries.clone()));
    }

    if let Some(compaction) = obj_field(obj, "compaction", ctx, findings) {
        let detected_drop = bool_field(compaction, "detected_by_request_bytes_drop", ctx, findings);
        let detected_events = bool_field(compaction, "detected_events", ctx, findings);
        let events = u64_field(compaction, "events", ctx, findings);
        let first_bytes = u64_field(compaction, "first_request_bytes", ctx, findings);
        let last_bytes = u64_field(compaction, "last_request_bytes", ctx, findings);
        let max_drop = u64_field(compaction, "max_request_bytes_drop", ctx, findings);
        let max_prompt = u64_field(compaction, "max_prompt_tokens_env", ctx, findings);
        let observed = bool_field(compaction, "observed", ctx, findings);
        let monotonic = bool_field(
            compaction,
            "request_bytes_monotonic_non_decreasing",
            ctx,
            findings,
        );
        let _ = u64_field(compaction, "log_lines_total", ctx, findings);
        let _ = u64_field(compaction, "log_non_threshold_lines", ctx, findings);
        let _ = u64_field(compaction, "log_warning_lines", ctx, findings);
        let _ = u64_field(compaction, "session_event_lines_scanned", ctx, findings);
        if let Some(observed) = observed {
            data.compaction_observed = observed;
            if !observed {
                findings.err(format!("{ctx}:compaction_not_observed"));
            }
        }
        if let Some(rows) = &data.rows {
            if let (Some(first), Some(last)) = (rows.first(), rows.last()) {
                if first_bytes != Some(first.request_bytes) {
                    findings.err(format!("{ctx}:compaction_first_request_bytes_mismatch"));
                }
                if last_bytes != Some(last.request_bytes) {
                    findings.err(format!("{ctx}:compaction_last_request_bytes_mismatch"));
                }
            }
            let computed_max = data
                .drops
                .iter()
                .map(|drop| drop.drop_bytes)
                .max()
                .unwrap_or(0);
            if max_drop != Some(computed_max) {
                findings.err(format!("{ctx}:compaction_max_request_bytes_drop_mismatch"));
            }
            if detected_drop != Some(!data.drops.is_empty()) {
                findings.err(format!("{ctx}:compaction_detected_by_drop_flag_mismatch"));
            }
            if monotonic != Some(data.drops.is_empty()) {
                findings.err(format!("{ctx}:compaction_monotonic_flag_mismatch"));
            }
        }
        if let Some(array) = arr_field(compaction, "request_bytes_drop_events", ctx, findings) {
            if let Some(reported) = parse_reported_drops(array, ctx, findings) {
                if reported != data.drops {
                    findings.err(format!(
                        "{ctx}:compaction_request_bytes_drop_events_mismatch"
                    ));
                }
            }
        }
        let mut start_count: Option<u64> = None;
        let mut complete_count: Option<u64> = None;
        if let Some(event_counts) = obj_field(compaction, "event_counts", ctx, findings) {
            let mut sum = 0u64;
            let mut keys = Vec::new();
            for (key, value) in event_counts {
                match value.as_u64() {
                    Some(count) => {
                        if count == 0 {
                            findings.err(format!("{ctx}:compaction_event_count_zero"));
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
                    None => findings.err(format!("{ctx}:compaction_event_count_not_integer")),
                }
            }
            if events != Some(sum) {
                findings.err(format!("{ctx}:compaction_events_sum_mismatch"));
            }
            if let Some(event_types) = string_array(compaction, "event_types", ctx, findings) {
                if event_types.len() != keys.len()
                    || !event_types
                        .iter()
                        .all(|item| event_counts.contains_key(item))
                {
                    findings.err(format!("{ctx}:compaction_event_types_mismatch"));
                }
            }
            match (start_count, complete_count) {
                (Some(start), Some(complete)) if start > 0 && start == complete => {}
                _ => findings.err(format!("{ctx}:compaction_event_pair_incomplete")),
            }
        }
        if let (Some(top_prompt), Some(comp_prompt)) = (
            obj.get("max_prompt_tokens_env").and_then(Value::as_u64),
            max_prompt,
        ) {
            if top_prompt != comp_prompt {
                findings.err(format!("{ctx}:compaction_max_prompt_tokens_mismatch"));
            }
        }
        if let Some(complete) = complete_count {
            if let Some(row_extra) = rows_sum_extra {
                if complete != row_extra {
                    findings.err(format!("{ctx}:compaction_extra_request_count_mismatch"));
                }
            }
            if complete as usize != data.drops.len() {
                findings.err(format!("{ctx}:compaction_drop_count_mismatch"));
            }
        }
        if !data.drops.is_empty() && events == Some(0) {
            findings.err(format!("{ctx}:compaction_drop_without_events"));
        }
        if detected_events != events.map(|value| value > 0) {
            findings.err(format!("{ctx}:compaction_detected_events_flag_mismatch"));
        }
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
        data.compaction_value = Some(Value::Object(accounting));
    }

    // Child inheritance and fixed flags evidence.
    let inheritance = validate_inheritance_and_flags(value, expected, ctx, findings);
    data.node_options = inheritance.node_options;
    data.forced_full_gc_flags = inheritance.forced_full_gc_flags;
    data.no_forced_full_gc = inheritance.no_forced_full_gc;
    data.child_observed_absence = inheritance.child_status == "observed_absence";
    data.child_unavailable = inheritance.child_status == "unavailable";
    data.child_status = inheritance.child_status;
    data.flags_status = inheritance.flags_status;
    data.child_verified = inheritance.child_verified;
    data.flags_verified = inheritance.flags_verified;
    data.flags_observed_absence = data.flags_status == "observed_absence";
    data.flags_unavailable = data.flags_status == "unavailable";

    data
}

fn report_sequence(rows: &[Row], indices: &[usize]) -> Vec<Vec<Value>> {
    rows.iter()
        .map(|row| {
            let all = [
                Value::from(row.turn),
                Value::String(row.request_marker.clone()),
                Value::Bool(row.request_marker_in_body),
                Value::from(row.new_requests),
                Value::from(row.extra_requests),
                Value::from(row.request_bytes),
                Value::String(row.response_marker.clone()),
                Value::from(row.response_bytes),
                Value::from(row.server_response_count),
                Value::String(row.visible_marker.clone()),
                Value::Bool(row.visible_ok),
            ];
            indices.iter().map(|&idx| all[idx].clone()).collect()
        })
        .collect()
}

fn round6(value: f64) -> Option<f64> {
    if value.is_finite() {
        Some((value * 1_000_000.0).round() / 1_000_000.0)
    } else {
        None
    }
}

fn median(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|left, right| left.partial_cmp(right).unwrap_or(Ordering::Equal));
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        Some(sorted[mid])
    } else {
        Some((sorted[mid - 1] + sorted[mid]) / 2.0)
    }
}

fn json_opt(value: Option<f64>) -> Value {
    value.map(Value::from).unwrap_or(Value::Null)
}

fn pair_metrics(
    default_run: &RunData,
    selected_run: &RunData,
    pair_id: &str,
    expected_order: [&str; 2],
    findings: &mut Findings,
) -> Value {
    let default_peak = default_run.recomputed_peak_pss;
    let selected_peak = selected_run.recomputed_peak_pss;
    let default_elapsed = default_run.elapsed_s;
    let selected_elapsed = selected_run.elapsed_s;
    let (peak_ratio, memory_reduction) = match (default_peak, selected_peak) {
        (Some(d), Some(s)) if d > 0 => {
            let ratio = s as f64 / d as f64;
            (Some(ratio), Some(1.0 - ratio))
        }
        _ => {
            findings.unavailable(format!("{pair_id}:peak_pss_metrics_unavailable"));
            (None, None)
        }
    };
    let (elapsed_ratio, added_elapsed) = match (default_elapsed, selected_elapsed) {
        (Some(d), Some(s)) if d > 0.0 => {
            let ratio = s / d;
            (Some(ratio), Some(ratio - 1.0))
        }
        _ => {
            findings.unavailable(format!("{pair_id}:elapsed_metrics_unavailable"));
            (None, None)
        }
    };
    let memory_met = memory_reduction
        .map(|value| value >= TARGET_PEAK_PSS_REDUCTION_FRACTION)
        .unwrap_or(false);
    let latency_met = added_elapsed
        .map(|value| value <= MAX_ADDED_ELAPSED_FRACTION)
        .unwrap_or(false);
    let both_met = memory_met && latency_met;
    let observed_order: Vec<String> =
        match (default_run.order_position, selected_run.order_position) {
            (Some(d), Some(s)) if d < s => vec!["default".to_string(), "selected".to_string()],
            (Some(d), Some(s)) if s < d => vec!["selected".to_string(), "default".to_string()],
            _ => {
                findings.unavailable(format!("{pair_id}:order_position_unavailable"));
                Vec::new()
            }
        };
    let order_matches = observed_order
        == expected_order
            .iter()
            .map(|item| item.to_string())
            .collect::<Vec<_>>();
    if !observed_order.is_empty() && !order_matches {
        findings.err(format!("{pair_id}:fixed_abba_order_mismatch"));
    }
    let outcome = if both_met {
        "meets_both_targets"
    } else if memory_met {
        "meets_memory_target_misses_latency_cap"
    } else if latency_met {
        "meets_latency_cap_misses_memory_target"
    } else {
        "misses_both_targets"
    };
    json!({
        "pair_id": pair_id,
        "default_run_id": default_run.run_id,
        "selected_run_id": selected_run.run_id,
        "expected_order": expected_order,
        "observed_order": observed_order,
        "order_matches": order_matches,
        "default_peak_pss_kib": default_peak,
        "selected_peak_pss_kib": selected_peak,
        "peak_pss_ratio": json_opt(peak_ratio.and_then(round6)),
        "memory_reduction_fraction": json_opt(memory_reduction.and_then(round6)),
        "memory_target_met": memory_met,
        "default_elapsed_s": default_elapsed,
        "selected_elapsed_s": selected_elapsed,
        "elapsed_ratio": json_opt(elapsed_ratio.and_then(round6)),
        "added_elapsed_fraction": json_opt(added_elapsed.and_then(round6)),
        "latency_cap_met": latency_met,
        "both_targets_met": both_met,
        "outcome": outcome,
        "valid_runs": default_run.rows.is_some() && selected_run.rows.is_some(),
    })
}

fn validate_static_review_named(inputs: &[(String, String)]) -> Value {
    let mut findings = Findings::new();
    scan_sensitive_inputs(inputs, &mut findings);

    let mut identified: std::collections::BTreeMap<&'static str, (String, Value)> =
        std::collections::BTreeMap::new();
    if inputs.len() != 4 {
        findings.err("inputs:expected_four_reports");
    }
    for (name, text) in inputs {
        let safe = safe_name(name);
        let value = match serde_json::from_str::<Value>(text) {
            Ok(value) => value,
            Err(error) => {
                findings.err(format!(
                    "{}:invalid_json_line_{}_column_{}",
                    safe,
                    error.line(),
                    error.column()
                ));
                continue;
            }
        };
        let Some(obj) = value.as_object() else {
            findings.err(format!("{safe}:root_not_object"));
            continue;
        };
        let pair_id = obj
            .get("pair_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let role = obj
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let expected = RUN_SPECS
            .iter()
            .find(|spec| spec.pair_id == pair_id && spec.role == role)
            .map(|spec| (spec.key, spec.pair_id, spec.role));
        match expected {
            Some((key, expected_pair, expected_role)) => {
                if identified.insert(key, (name.clone(), value)).is_some() {
                    findings.err(format!(
                        "inputs:duplicate_pair_role_{expected_pair}_{expected_role}"
                    ));
                }
            }
            None => findings.err(format!("{safe}:unexpected_pair_id_or_role")),
        }
    }
    for spec in &RUN_SPECS {
        if !identified.contains_key(spec.key) {
            findings.err(format!("inputs:missing_required_run_{}", spec.key));
        }
    }

    let mut runs: std::collections::BTreeMap<&'static str, RunData> =
        std::collections::BTreeMap::new();
    for spec in &RUN_SPECS {
        if let Some((name, value)) = identified.get(spec.key) {
            let data = validate_run(value, spec, name, &mut findings);
            runs.insert(spec.key, data);
        }
    }

    // Cross-run same-turn marker/length/accounting equality.
    let mut markers_identical: Option<bool> = None;
    let mut accounting_identical: Option<bool> = None;
    let mut counts_identical: Option<bool> = None;
    let mut evidence_identical: Option<bool> = None;
    let mut compaction_identical: Option<bool> = None;
    let mut extra_turns_identical: Option<bool> = None;
    if runs.len() == 4 && runs.values().all(|run| run.rows.is_some()) {
        let marker_sequences: Vec<Vec<Vec<Value>>> = RUN_SPECS
            .iter()
            .map(|spec| {
                let rows = runs[spec.key].rows.as_ref().unwrap();
                report_sequence(rows, &[0, 1, 6, 9, 10])
            })
            .collect();
        let accounting_sequences: Vec<Vec<Vec<Value>>> = RUN_SPECS
            .iter()
            .map(|spec| {
                let rows = runs[spec.key].rows.as_ref().unwrap();
                report_sequence(rows, &[0, 3, 4, 5, 7, 8])
            })
            .collect();
        let markers_ok = marker_sequences
            .iter()
            .all(|sequence| sequence == &marker_sequences[0]);
        if !markers_ok {
            findings.err("cross_run:same_turn_markers_or_lengths_mismatch");
        }
        let accounting_ok = accounting_sequences
            .iter()
            .all(|sequence| sequence == &accounting_sequences[0]);
        if !accounting_ok {
            findings.err("cross_run:same_turn_request_response_accounting_mismatch");
        }
        markers_identical = Some(markers_ok);
        accounting_identical = Some(accounting_ok);

        let counts_ok = RUN_SPECS
            .iter()
            .all(|spec| runs[spec.key].counts_value == runs["pair1_default"].counts_value);
        if !counts_ok {
            findings.err("cross_run:counts_distinct_mismatch");
        }
        counts_identical = Some(counts_ok);
        let evidence_ok = RUN_SPECS
            .iter()
            .all(|spec| runs[spec.key].evidence_value == runs["pair1_default"].evidence_value);
        if !evidence_ok {
            findings.err("cross_run:request_response_evidence_mismatch");
        }
        evidence_identical = Some(evidence_ok);
        let compaction_ok = RUN_SPECS
            .iter()
            .all(|spec| runs[spec.key].compaction_value == runs["pair1_default"].compaction_value);
        if !compaction_ok {
            findings.err("cross_run:compaction_accounting_mismatch");
        }
        compaction_identical = Some(compaction_ok);
        let extra_ok = RUN_SPECS.iter().all(|spec| {
            runs[spec.key].extra_turns_value == runs["pair1_default"].extra_turns_value
        });
        if !extra_ok {
            findings.err("cross_run:extra_provider_request_turns_mismatch");
        }
        extra_turns_identical = Some(extra_ok);
    }

    // Pair outcomes and arm medians.
    let mut pair_outcomes = Vec::new();
    let mut pair1_peak_ratio = None;
    let mut pair2_peak_ratio = None;
    let mut pair1_elapsed_ratio = None;
    let mut pair2_elapsed_ratio = None;
    let mut pair1_memory = None;
    let mut pair2_memory = None;
    let mut pair1_added = None;
    let mut pair2_added = None;
    if let (Some(p1_default), Some(p1_selected), Some(p2_default), Some(p2_selected)) = (
        runs.get("pair1_default"),
        runs.get("pair1_selected"),
        runs.get("pair2_default"),
        runs.get("pair2_selected"),
    ) {
        let pair1 = pair_metrics(
            p1_default,
            p1_selected,
            "pair1",
            ["default", "selected"],
            &mut findings,
        );
        let pair2 = pair_metrics(
            p2_default,
            p2_selected,
            "pair2",
            ["selected", "default"],
            &mut findings,
        );
        pair1_peak_ratio = pair1.get("peak_pss_ratio").and_then(Value::as_f64);
        pair2_peak_ratio = pair2.get("peak_pss_ratio").and_then(Value::as_f64);
        pair1_elapsed_ratio = pair1.get("elapsed_ratio").and_then(Value::as_f64);
        pair2_elapsed_ratio = pair2.get("elapsed_ratio").and_then(Value::as_f64);
        pair1_memory = pair1
            .get("memory_reduction_fraction")
            .and_then(Value::as_f64);
        pair2_memory = pair2
            .get("memory_reduction_fraction")
            .and_then(Value::as_f64);
        pair1_added = pair1.get("added_elapsed_fraction").and_then(Value::as_f64);
        pair2_added = pair2.get("added_elapsed_fraction").and_then(Value::as_f64);
        pair_outcomes.push(pair1);
        pair_outcomes.push(pair2);
    }

    let mut individual_failures = Vec::new();
    let mut default_peaks = Vec::new();
    let mut selected_peaks = Vec::new();
    let mut default_elapsed = Vec::new();
    let mut selected_elapsed = Vec::new();
    let mut default_rss = Vec::new();
    let mut selected_rss = Vec::new();
    let mut default_last = Vec::new();
    let mut selected_last = Vec::new();
    for spec in &RUN_SPECS {
        if let Some(run) = runs.get(spec.key) {
            if run.role == "default" {
                if let Some(value) = run.recomputed_peak_pss {
                    default_peaks.push(value as f64);
                }
                if let Some(value) = run.elapsed_s {
                    default_elapsed.push(value);
                }
                if let Some(value) = run.recomputed_peak_rss {
                    default_rss.push(value as f64);
                }
                if let Some(value) = run.recomputed_last_pss {
                    default_last.push(value as f64);
                }
            } else {
                if let Some(value) = run.recomputed_peak_pss {
                    selected_peaks.push(value as f64);
                }
                if let Some(value) = run.elapsed_s {
                    selected_elapsed.push(value);
                }
                if let Some(value) = run.recomputed_peak_rss {
                    selected_rss.push(value as f64);
                }
                if let Some(value) = run.recomputed_last_pss {
                    selected_last.push(value as f64);
                }
            }
        }
    }
    if let Some(value) = pair_outcomes.first() {
        if value.get("latency_cap_met").and_then(Value::as_bool) == Some(false) {
            individual_failures.push("pair1:latency_cap_not_met");
        }
        if value.get("memory_target_met").and_then(Value::as_bool) == Some(false) {
            individual_failures.push("pair1:memory_target_not_met");
        }
    }
    if let Some(value) = pair_outcomes.get(1) {
        if value.get("latency_cap_met").and_then(Value::as_bool) == Some(false) {
            individual_failures.push("pair2:latency_cap_not_met");
        }
        if value.get("memory_target_met").and_then(Value::as_bool) == Some(false) {
            individual_failures.push("pair2:memory_target_not_met");
        }
    }

    let default_peak_median = median(&default_peaks);
    let selected_peak_median = median(&selected_peaks);
    let default_elapsed_median = median(&default_elapsed);
    let selected_elapsed_median = median(&selected_elapsed);
    let default_rss_median = median(&default_rss);
    let selected_rss_median = median(&selected_rss);
    let default_last_median = median(&default_last);
    let selected_last_median = median(&selected_last);
    let (median_peak_ratio, median_memory_reduction) =
        match (default_peak_median, selected_peak_median) {
            (Some(d), Some(s)) if d > 0.0 => (Some(s / d), Some(1.0 - s / d)),
            _ => {
                findings.unavailable("medians:peak_pss_ratio_unavailable");
                (None, None)
            }
        };
    let (median_elapsed_ratio, median_added_elapsed) =
        match (default_elapsed_median, selected_elapsed_median) {
            (Some(d), Some(s)) if d > 0.0 => (Some(s / d), Some(s / d - 1.0)),
            _ => {
                findings.unavailable("medians:elapsed_ratio_unavailable");
                (None, None)
            }
        };
    let memory_target_met = median_memory_reduction
        .map(|value| value >= TARGET_PEAK_PSS_REDUCTION_FRACTION)
        .unwrap_or(false);
    let latency_cap_met = median_added_elapsed
        .map(|value| value <= MAX_ADDED_ELAPSED_FRACTION)
        .unwrap_or(false);
    let median_targets_met = memory_target_met && latency_cap_met;
    let all_individual_pairs_meet_targets = !pair_outcomes.is_empty()
        && pair_outcomes
            .iter()
            .all(|pair| pair.get("both_targets_met").and_then(Value::as_bool) == Some(true));

    let paired_peak_median = median(
        &[pair1_peak_ratio, pair2_peak_ratio]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>(),
    );
    let paired_elapsed_median = median(
        &[pair1_elapsed_ratio, pair2_elapsed_ratio]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>(),
    );
    let paired_memory_median = median(
        &[pair1_memory, pair2_memory]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>(),
    );
    let paired_added_median = median(
        &[pair1_added, pair2_added]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>(),
    );

    let (errors, unavailable, observed_absence) = findings.finish();
    let valid = errors.is_empty();
    let data_complete = unavailable.is_empty();
    let correctness_gates_passed = valid;
    let passed = valid && data_complete && correctness_gates_passed && median_targets_met;
    let status = if !valid {
        "rejected"
    } else if !data_complete {
        "incomplete"
    } else if !median_targets_met {
        "fail"
    } else {
        "pass"
    };
    let mut reasons = Vec::new();
    if !valid {
        reasons.push("validation_rejected".to_string());
    }
    if valid && !data_complete {
        reasons.push("unavailable_evidence".to_string());
    }
    if !memory_target_met {
        reasons.push("median_peak_pss_reduction_below_target".to_string());
    }
    if !latency_cap_met {
        reasons.push("median_added_elapsed_above_cap".to_string());
    }
    if passed {
        reasons.push("median_targets_met_exploratory_alternate_followup".to_string());
        if !all_individual_pairs_meet_targets {
            reasons.push("individual_pair_target_exception_reported".to_string());
        }
    }

    let mut run_values = Vec::new();
    let mut inputs_map = Map::new();
    let mut child_evidence = Map::new();
    let mut flag_evidence = Map::new();
    for spec in &RUN_SPECS {
        let Some(run) = runs.get(spec.key) else {
            inputs_map.insert(spec.key.to_string(), Value::String("missing".to_string()));
            continue;
        };
        inputs_map.insert(spec.key.to_string(), Value::String(run.name.clone()));
        child_evidence.insert(
            spec.key.to_string(),
            json!({
                "status": run.child_status,
                "verified": run.child_verified,
                "observed_absence": run.child_observed_absence,
                "unavailable": run.child_unavailable,
            }),
        );
        flag_evidence.insert(
            spec.key.to_string(),
            json!({
                "status": run.flags_status,
                "verified": run.flags_verified,
                "observed_absence": run.flags_observed_absence,
                "unavailable": run.flags_unavailable,
                "node_options": run.node_options,
                "expected_node_options": run.expected_node_options,
                "forced_full_gc_flags": run.forced_full_gc_flags,
                "no_forced_full_gc": run.no_forced_full_gc,
            }),
        );
        run_values.push(json!({
            "key": run.key,
            "input": run.name,
            "run_id": run.run_id,
            "pair_id": run.pair_id,
            "role": run.role,
            "candidate": run.candidate,
            "order_position": run.order_position,
            "turns_requested": run.turns_requested,
            "turns_completed": run.turns_completed,
            "rows_count": run.rows.as_ref().map(Vec::len),
            "markers_ok": run.markers_ok,
            "accounting_ok": run.accounting_ok,
            "compaction_observed": run.compaction_observed,
            "completion_checks_ok": run.completion_checks_ok,
            "reported_peak_pss_kib": run.reported_peak_pss,
            "recomputed_peak_pss_kib": run.recomputed_peak_pss,
            "reported_peak_rss_kib": run.reported_peak_rss,
            "recomputed_peak_rss_kib": run.recomputed_peak_rss,
            "reported_last_turn_pss_kib": run.reported_last_pss,
            "recomputed_last_turn_pss_kib": run.recomputed_last_pss,
            "elapsed_s": run.elapsed_s,
            "close_clean": run.close_clean,
            "exit_status": run.exit_status,
            "fixed_flags": flag_evidence.get(spec.key),
            "child_inheritance_status": run.child_status,
            "fixed_flags_status": run.flags_status,
            "host_load": run.host_load,
            "host_load_status": run.host_load_status,
        }));
    }

    json!({
        "schema": "ozma.j12.static_review.v1",
        "mode": "static_review",
        "inputs": Value::Object(inputs_map),
        "valid": valid,
        "data_complete": data_complete,
        "validation_errors": errors,
        "unavailable_evidence": unavailable,
        "observed_absence": observed_absence,
        "decision": {
            "status": status,
            "passed": passed,
            "valid": valid,
            "data_complete": data_complete,
            "correctness_gates_passed": correctness_gates_passed,
            "median_targets_met": median_targets_met,
            "memory_target_met": memory_target_met,
            "latency_cap_met": latency_cap_met,
            "all_individual_pairs_meet_targets": all_individual_pairs_meet_targets,
            "individual_target_failures": individual_failures,
            "exploratory": true,
            "confirmed": false,
            "label": EXPECTED_LABEL,
            "thresholds": {
                "source": "internal/specs/ozma-js-residency-j12.md#4 and ../policy/criteria.json",
                "target_peak_pss_reduction_fraction": TARGET_PEAK_PSS_REDUCTION_FRACTION,
                "max_added_elapsed_fraction": MAX_ADDED_ELAPSED_FRACTION,
                "expected_turns": EXPECTED_TURNS,
                "expected_lines_per_response": EXPECTED_LINES,
                "expected_max_prompt_tokens_env": EXPECTED_MAX_PROMPT_TOKENS,
                "fixed_selected_node_options": FIXED_SELECTED_OPTIONS,
                "default_node_options": [],
                "require_child_inheritance": true,
                "require_no_forced_full_gc": true,
                "require_identical_markers_request_compaction_accounting": true,
                "require_clean_exit": true,
                "require_unavailable_evidence_to_block_pass": true,
            },
            "reasons": reasons,
        },
        "runs": run_values,
        "cross_run": {
            "same_turn_markers_and_lengths_identical": markers_identical,
            "same_turn_request_response_accounting_identical": accounting_identical,
            "counts_distinct_identical": counts_identical,
            "request_response_evidence_identical": evidence_identical,
            "compaction_accounting_identical": compaction_identical,
            "extra_provider_request_turns_identical": extra_turns_identical,
        },
        "pair_outcomes": pair_outcomes,
        "arm_medians": {
            "default": {
                "run_count": default_peaks.len(),
                "peak_pss_kib_median": default_peak_median,
                "peak_pss_kib_values": default_peaks,
                "elapsed_s_median": default_elapsed_median,
                "elapsed_s_values": default_elapsed,
                "peak_rss_kib_median": default_rss_median,
                "last_turn_pss_kib_median": default_last_median,
            },
            "selected": {
                "run_count": selected_peaks.len(),
                "peak_pss_kib_median": selected_peak_median,
                "peak_pss_kib_values": selected_peaks,
                "elapsed_s_median": selected_elapsed_median,
                "elapsed_s_values": selected_elapsed,
                "peak_rss_kib_median": selected_rss_median,
                "last_turn_pss_kib_median": selected_last_median,
            },
        },
        "median_comparison": {
            "median_peak_pss_ratio": json_opt(median_peak_ratio.and_then(round6)),
            "median_peak_pss_reduction_fraction": json_opt(median_memory_reduction.and_then(round6)),
            "median_elapsed_ratio": json_opt(median_elapsed_ratio.and_then(round6)),
            "median_added_elapsed_fraction": json_opt(median_added_elapsed.and_then(round6)),
            "memory_target_met": memory_target_met,
            "latency_cap_met": latency_cap_met,
            "median_targets_met": median_targets_met,
        },
        "paired_medians": {
            "paired_peak_pss_ratio_median": json_opt(paired_peak_median.and_then(round6)),
            "paired_memory_reduction_fraction_median": json_opt(paired_memory_median.and_then(round6)),
            "paired_elapsed_ratio_median": json_opt(paired_elapsed_median.and_then(round6)),
            "paired_added_elapsed_fraction_median": json_opt(paired_added_median.and_then(round6)),
        },
        "evidence": {
            "child_inheritance": Value::Object(child_evidence),
            "fixed_flags": Value::Object(flag_evidence),
        },
    })
}

fn scan_sensitive_inputs(inputs: &[(String, String)], findings: &mut Findings) {
    for (name, text) in inputs {
        let safe = safe_name(name);
        scan_sensitive(text, &safe, findings);
    }
}

pub fn validate_reports_named(inputs: &[(String, String)]) -> Value {
    validate_static_review_named(inputs)
}

pub fn validate_reports(report_texts: &[String]) -> Value {
    let inputs: Vec<(String, String)> = report_texts
        .iter()
        .enumerate()
        .map(|(index, text)| (format!("report_{index}.json"), text.clone()))
        .collect();
    validate_static_review_named(&inputs)
}
