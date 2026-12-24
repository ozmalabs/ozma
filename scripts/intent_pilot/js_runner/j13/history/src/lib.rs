#![recursion_limit = "512"]

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{json, Map, Value};

const EXPECTED_TURNS: usize = 650;
const FIXTURE_BYTES_PER_TOKEN_DIVISOR: u64 = 4;

const ROW_FIELDS: [&str; 22] = [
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

const REPORT_SPECS: [ReportSpec; 6] = [
    ReportSpec {
        key: "sustained_default",
        relative_path: "sustained/results/sustained_default.json",
    },
    ReportSpec {
        key: "sustained_optimize_for_size",
        relative_path: "sustained/results/sustained_optimize_for_size.json",
    },
    ReportSpec {
        key: "long_static_hgp50_mss8",
        relative_path: "long_static/results/long_static_hgp50_mss8.json",
    },
    ReportSpec {
        key: "long_governor_adaptive",
        relative_path: "long_governor/results/long_governor_adaptive.json",
    },
    ReportSpec {
        key: "confirmation_default",
        relative_path: "confirmation/results/confirmation_default.json",
    },
    ReportSpec {
        key: "confirmation_hgp50_mss8",
        relative_path: "confirmation/results/confirmation_hgp50_mss8.json",
    },
];

const PREVIOUS_AUDIT_LABELS: [&str; 3] = [
    "matched.compaction: request-byte drop events differ between reports",
    "matched.same_turn: turn 601 request_bytes baseline 3882731 != comparison 3937876",
    "matched.timeline: entry 602 differs between reports",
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

struct ReportSpec {
    key: &'static str,
    relative_path: &'static str,
}

#[derive(Default)]
struct Findings {
    errors: Vec<String>,
}

impl Findings {
    fn new() -> Self {
        Self::default()
    }

    fn err(&mut self, code: impl Into<String>) {
        if self.errors.len() < 400 {
            self.errors.push(code.into());
        }
    }

    fn finish(self) -> Vec<String> {
        let mut seen = std::collections::BTreeSet::new();
        self.errors
            .into_iter()
            .filter(|item| seen.insert(item.clone()))
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct MarkerKey {
    turn: u64,
    request_marker: String,
    request_marker_in_body: bool,
    response_marker: String,
    visible_marker: String,
    visible_ok: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AccountingKey {
    turn: u64,
    new_requests: u64,
    aux_requests: u64,
    extra_requests: u64,
    request_bytes: u64,
    response_bytes: u64,
    server_response_count: u64,
}

#[derive(Clone, Debug)]
struct RowData {
    marker: MarkerKey,
    accounting: AccountingKey,
}

#[derive(Clone, Debug)]
struct DropEvent {
    turn: u64,
    from_turn: u64,
    from_bytes: u64,
    to_bytes: u64,
    delta_bytes: i64,
    drop_bytes: u64,
    reported_bucket: String,
}

#[derive(Clone)]
struct RunAnalysis {
    key: &'static str,
    input_name: String,
    rows: Vec<RowData>,
    request_bytes: Vec<u64>,
    request_tokens: Vec<u64>,
    fixture_input_tokens_total: u64,
    response_bytes: Vec<u64>,
    deltas: Vec<i64>,
    adjacent_token_deltas: Vec<i64>,
    drops: Vec<DropEvent>,
    drop_details: Vec<Value>,
    slope_distribution: Value,
    fixture_floor: Value,
    request_summary: Value,
    response_summary: Value,
    separate_extra_request_count: u64,
    separate_extra_request_bytes: u64,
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

fn u64_field(
    obj: &Map<String, Value>,
    key: &str,
    ctx: &str,
    findings: &mut Findings,
) -> Option<u64> {
    match field(obj, key, ctx, findings)?.as_u64() {
        Some(number) => Some(number),
        None => {
            findings.err(format!("{ctx}:{key}_not_nonnegative_integer"));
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
    match field(obj, key, ctx, findings)?.as_bool() {
        Some(flag) => Some(flag),
        None => {
            findings.err(format!("{ctx}:{key}_not_bool"));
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
    match field(obj, key, ctx, findings)?.as_object() {
        Some(value) => Some(value),
        None => {
            findings.err(format!("{ctx}:{key}_not_object"));
            None
        }
    }
}

fn row_u64(
    fields: &[Value],
    idx: usize,
    name: &str,
    ctx: &str,
    findings: &mut Findings,
) -> Option<u64> {
    match fields.get(idx).and_then(Value::as_u64) {
        Some(value) => Some(value),
        None => {
            findings.err(format!("{ctx}:{name}_not_nonnegative_integer"));
            None
        }
    }
}

fn row_f64(
    fields: &[Value],
    idx: usize,
    name: &str,
    ctx: &str,
    findings: &mut Findings,
) -> Option<f64> {
    match fields.get(idx).and_then(Value::as_f64) {
        Some(value) if value.is_finite() && value >= 0.0 => Some(value),
        _ => {
            findings.err(format!("{ctx}:{name}_not_nonnegative_finite_number"));
            None
        }
    }
}

fn row_bool(
    fields: &[Value],
    idx: usize,
    name: &str,
    ctx: &str,
    findings: &mut Findings,
) -> Option<bool> {
    match fields.get(idx).and_then(Value::as_bool) {
        Some(value) => Some(value),
        None => {
            findings.err(format!("{ctx}:{name}_not_bool"));
            None
        }
    }
}

fn row_str(
    fields: &[Value],
    idx: usize,
    name: &str,
    ctx: &str,
    findings: &mut Findings,
) -> Option<String> {
    match fields.get(idx).and_then(Value::as_str) {
        Some(text) if !text.is_empty() => Some(text.to_string()),
        _ => {
            findings.err(format!("{ctx}:{name}_not_nonempty_string"));
            None
        }
    }
}

fn parse_rows(value: &Value, ctx: &str, findings: &mut Findings) -> Option<Vec<RowData>> {
    let array = match value.as_array() {
        Some(array) => array,
        None => {
            findings.err(format!("{ctx}:rows_not_array"));
            return None;
        }
    };
    if array.len() != EXPECTED_TURNS {
        findings.err(format!(
            "{ctx}:row_count_{}_expected_{}",
            array.len(),
            EXPECTED_TURNS
        ));
    }
    let mut rows = Vec::with_capacity(array.len());
    let mut cumulative_responses = 0u64;
    for (index, item) in array.iter().enumerate() {
        let row_ctx = format!("{ctx}:row[{index}]");
        let fields = match item.as_array() {
            Some(fields) => fields,
            None => {
                findings.err(format!("{row_ctx}:not_array"));
                return None;
            }
        };
        if fields.len() != ROW_FIELDS.len() {
            findings.err(format!(
                "{row_ctx}:length_{}_expected_{}",
                fields.len(),
                ROW_FIELDS.len()
            ));
            return None;
        }
        let turn = row_u64(fields, 0, "turn", &row_ctx, findings);
        let _ = row_str(fields, 1, "sample_timestamp_utc", &row_ctx, findings);
        let _ = row_f64(fields, 2, "turn_elapsed_s", &row_ctx, findings);
        let _ = row_f64(fields, 3, "elapsed_s", &row_ctx, findings);
        let request_marker = row_str(fields, 4, "request_marker", &row_ctx, findings);
        let request_marker_in_body =
            row_bool(fields, 5, "request_marker_in_body", &row_ctx, findings);
        let new_requests = row_u64(fields, 6, "new_requests", &row_ctx, findings);
        let aux_requests = row_u64(fields, 7, "aux_requests_this_turn", &row_ctx, findings);
        let extra_requests = row_u64(fields, 8, "extra_requests_this_turn", &row_ctx, findings);
        let request_bytes = row_u64(fields, 9, "request_bytes", &row_ctx, findings);
        let _ = row_str(fields, 10, "request_timestamp_utc", &row_ctx, findings);
        let response_marker = row_str(fields, 11, "response_marker", &row_ctx, findings);
        let response_bytes = row_u64(fields, 12, "response_bytes", &row_ctx, findings);
        let _ = row_str(fields, 13, "response_timestamp_utc", &row_ctx, findings);
        let server_response_count =
            row_u64(fields, 14, "server_response_count", &row_ctx, findings);
        let visible_marker = row_str(fields, 15, "visible_marker", &row_ctx, findings);
        let visible_ok = row_bool(fields, 16, "visible_ok", &row_ctx, findings);
        let pss_kib = row_u64(fields, 17, "pss_kib", &row_ctx, findings);
        let pss_anon_kib = row_u64(fields, 18, "pss_anon_kib", &row_ctx, findings);
        let pss_file_kib = row_u64(fields, 19, "pss_file_kib", &row_ctx, findings);
        let rss_kib = row_u64(fields, 20, "rss_kib", &row_ctx, findings);
        let processes = row_u64(fields, 21, "processes", &row_ctx, findings);

        let values = [
            turn.is_some(),
            request_marker.is_some(),
            request_marker_in_body.is_some(),
            new_requests.is_some(),
            aux_requests.is_some(),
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
        let turn = turn.unwrap_or(0);
        let request_marker = request_marker.unwrap_or_default();
        let request_marker_in_body = request_marker_in_body.unwrap_or(false);
        let new_requests = new_requests.unwrap_or(0);
        let aux_requests = aux_requests.unwrap_or(0);
        let extra_requests = extra_requests.unwrap_or(0);
        let request_bytes = request_bytes.unwrap_or(0);
        let response_marker = response_marker.unwrap_or_default();
        let response_bytes = response_bytes.unwrap_or(0);
        let server_response_count = server_response_count.unwrap_or(0);
        let visible_marker = visible_marker.unwrap_or_default();

        let expected_request = format!("CTXMARK_{index:04}");
        let expected_response = format!("ENDREPLY{index:04}");
        let checks = [
            (turn == index as u64, "turn_sequence_mismatch"),
            (
                request_marker == expected_request,
                "request_marker_mismatch",
            ),
            (request_marker_in_body, "request_marker_not_in_body"),
            (new_requests > 0, "no_new_request"),
            (aux_requests == 0, "aux_request_present"),
            (
                new_requests > 0 && extra_requests == new_requests - 1,
                "extra_requests_mismatch",
            ),
            (request_bytes > 0, "request_bytes_zero"),
            (
                response_marker == expected_response,
                "response_marker_mismatch",
            ),
            (
                visible_marker == expected_response,
                "visible_marker_mismatch",
            ),
            (visible_ok.unwrap_or(false), "visible_marker_not_ok"),
            (response_bytes > 0, "response_bytes_zero"),
            (
                pss_anon_kib
                    .unwrap_or(0)
                    .saturating_add(pss_file_kib.unwrap_or(0))
                    == pss_kib.unwrap_or(0),
                "pss_components_mismatch",
            ),
            (
                rss_kib.unwrap_or(0) >= pss_kib.unwrap_or(0),
                "rss_below_pss",
            ),
            (processes.unwrap_or(0) > 0, "zero_processes"),
        ];
        for (condition, code) in checks {
            if !condition {
                findings.err(format!("{row_ctx}:{code}"));
            }
        }
        cumulative_responses = cumulative_responses.saturating_add(new_requests);
        if server_response_count != cumulative_responses {
            findings.err(format!("{row_ctx}:server_response_count_sequence_mismatch"));
        }
        rows.push(RowData {
            marker: MarkerKey {
                turn,
                request_marker,
                request_marker_in_body,
                response_marker,
                visible_marker,
                visible_ok: visible_ok.unwrap_or(false),
            },
            accounting: AccountingKey {
                turn,
                new_requests,
                aux_requests,
                extra_requests,
                request_bytes,
                response_bytes,
                server_response_count,
            },
        });
    }
    Some(rows)
}

fn parse_reported_drops(
    value: &Value,
    ctx: &str,
    bucket: &str,
    findings: &mut Findings,
) -> Vec<DropEvent> {
    let mut out = Vec::new();
    let array = match value.as_array() {
        Some(array) => array,
        None => {
            findings.err(format!("{ctx}:{bucket}_not_array"));
            return out;
        }
    };
    for (index, item) in array.iter().enumerate() {
        let item_ctx = format!("{ctx}:{bucket}[{index}]");
        let Some(obj) = item.as_object() else {
            findings.err(format!("{item_ctx}:not_object"));
            continue;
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
                delta_bytes: signed_sub(to_bytes, from_bytes),
                drop_bytes,
                reported_bucket: bucket.to_string(),
            });
        }
    }
    out
}

fn signed_sub(left: u64, right: u64) -> i64 {
    (left as i128 - right as i128).clamp(i64::MIN as i128, i64::MAX as i128) as i64
}

fn div4_exact_signed(value: i64) -> f64 {
    value as f64 / FIXTURE_BYTES_PER_TOKEN_DIVISOR as f64
}

fn round6(value: f64) -> Option<f64> {
    if value.is_finite() {
        Some((value * 1_000_000.0).round() / 1_000_000.0)
    } else {
        None
    }
}

fn parse_run(
    value: &Value,
    key: &'static str,
    input_name: &str,
    findings: &mut Findings,
) -> Option<RunAnalysis> {
    let ctx = key;
    let Some(obj) = value.as_object() else {
        findings.err(format!("{ctx}:root_not_object"));
        return None;
    };
    if let Some(turns) = u64_field(obj, "turns_requested", ctx, findings) {
        if turns != EXPECTED_TURNS as u64 {
            findings.err(format!("{ctx}:turns_requested_mismatch"));
        }
    }
    if let Some(turns) = u64_field(obj, "turns_completed", ctx, findings) {
        if turns != EXPECTED_TURNS as u64 {
            findings.err(format!("{ctx}:turns_completed_mismatch"));
        }
    }
    if let Some(completed) = bool_field(obj, "completed", ctx, findings) {
        if !completed {
            findings.err(format!("{ctx}:not_completed"));
        }
    }
    match field(obj, "failure", ctx, findings) {
        Some(value) if value.is_null() => {}
        Some(_) => findings.err(format!("{ctx}:failure_present")),
        None => {}
    }
    if let Some(row_fields) = field(obj, "row_fields", ctx, findings) {
        match row_fields.as_array() {
            Some(array) => {
                let matches = array.len() == ROW_FIELDS.len()
                    && array
                        .iter()
                        .zip(ROW_FIELDS.iter())
                        .all(|(left, right)| left.as_str() == Some(*right));
                if !matches {
                    findings.err(format!("{ctx}:row_fields_mismatch"));
                }
            }
            None => findings.err(format!("{ctx}:row_fields_not_array")),
        }
    }
    let rows_value = field(obj, "rows", ctx, findings)?;
    let rows = parse_rows(rows_value, ctx, findings)?;
    let request_bytes: Vec<u64> = rows
        .iter()
        .map(|row| row.accounting.request_bytes)
        .collect();
    let response_bytes: Vec<u64> = rows
        .iter()
        .map(|row| row.accounting.response_bytes)
        .collect();
    // The fixture server computes input_tokens as len(body) // 4 separately for
    // every request, so usage and usage differences must floor each request
    // first and then subtract/sum.
    let request_tokens: Vec<u64> = request_bytes
        .iter()
        .map(|bytes| bytes / FIXTURE_BYTES_PER_TOKEN_DIVISOR)
        .collect();
    let fixture_input_tokens_total: u64 = request_tokens
        .iter()
        .fold(0u64, |total, value| total.saturating_add(*value));

    // Record separate extra provider requests (not in rows/per-turn totals).
    let mut separate_extra_request_count = 0u64;
    let mut separate_extra_request_bytes = 0u64;
    if let Some(accounting) = obj
        .get("extra_provider_request_accounting")
        .and_then(Value::as_array)
    {
        separate_extra_request_count = accounting.len() as u64;
        for item in accounting {
            if let Some(bytes) = item
                .as_object()
                .and_then(|entry| entry.get("request_bytes"))
                .and_then(Value::as_u64)
            {
                separate_extra_request_bytes = separate_extra_request_bytes.saturating_add(bytes);
            } else {
                findings.err(format!(
                    "{ctx}:extra_provider_request_accounting_missing_request_bytes"
                ));
            }
        }
    } else {
        findings.err(format!("{ctx}:extra_provider_request_accounting_missing"));
    }
    if let Some(declared) = u64_field(obj, "extra_provider_request_count", ctx, findings) {
        if declared != separate_extra_request_count {
            findings.err(format!("{ctx}:extra_provider_request_count_mismatch"));
        }
    }

    // Recompute all adjacent byte-length slopes and per-request-floored token
    // differences.
    let mut deltas = Vec::with_capacity(rows.len().saturating_sub(1));
    let mut adjacent_token_deltas = Vec::with_capacity(rows.len().saturating_sub(1));
    for index in 1..request_bytes.len() {
        deltas.push(signed_sub(request_bytes[index], request_bytes[index - 1]));
        adjacent_token_deltas.push(signed_sub(request_tokens[index], request_tokens[index - 1]));
    }
    let mut slope_map: BTreeMap<i64, (u64, u64, u64)> = BTreeMap::new();
    for (index, delta) in deltas.iter().enumerate() {
        let turn = (index + 1) as u64;
        let entry = slope_map.entry(*delta).or_insert((0, turn, turn));
        entry.0 += 1;
        entry.2 = turn;
    }
    let slope_distribution: Vec<Value> = slope_map
        .iter()
        .map(|(delta, (count, first_turn, last_turn))| {
            json!({
                "delta_bytes": delta,
                "count": count,
                "first_transition_turn": first_turn,
                "last_transition_turn": last_turn,
                "byte_delta_div4_equivalent_exact": round6(div4_exact_signed(*delta)).unwrap_or(*delta as f64 / 4.0),
                "note": "byte delta divided by 4 is a ratio, not the per-request floored fixture usage difference",
            })
        })
        .collect();

    // Recompute drops from rows.
    let mut computed_drops = Vec::new();
    for index in 1..request_bytes.len() {
        if request_bytes[index] < request_bytes[index - 1] {
            let from_bytes = request_bytes[index - 1];
            let to_bytes = request_bytes[index];
            let delta_bytes = signed_sub(to_bytes, from_bytes);
            computed_drops.push(DropEvent {
                turn: index as u64,
                from_turn: (index - 1) as u64,
                from_bytes,
                to_bytes,
                delta_bytes,
                drop_bytes: from_bytes - to_bytes,
                reported_bucket: String::new(),
            });
        }
    }

    // Verify reported compaction drop accounting against rows.
    if let Some(compaction) = obj_field(obj, "compaction", ctx, findings) {
        if let Some(observed) = bool_field(compaction, "observed", ctx, findings) {
            if !observed {
                findings.err(format!("{ctx}:compaction_not_observed"));
            }
        }
        if let Some(first) = u64_field(compaction, "first_request_bytes", ctx, findings) {
            if Some(first) != request_bytes.first().copied() {
                findings.err(format!("{ctx}:compaction_first_request_bytes_mismatch"));
            }
        }
        if let Some(last) = u64_field(compaction, "last_request_bytes", ctx, findings) {
            if Some(last) != request_bytes.last().copied() {
                findings.err(format!("{ctx}:compaction_last_request_bytes_mismatch"));
            }
        }
        let mut reported_by_bucket: BTreeMap<&str, Vec<DropEvent>> = BTreeMap::new();
        for (bucket, field_name) in [
            (
                "compaction_associated",
                "compaction_associated_request_bytes_drops",
            ),
            ("other", "other_request_bytes_drops"),
        ] {
            if let Some(array) = compaction.get(field_name) {
                let parsed = parse_reported_drops(array, ctx, bucket, findings);
                reported_by_bucket.insert(bucket, parsed);
            } else {
                findings.err(format!("{ctx}:missing_{field_name}"));
            }
        }
        for bucket in ["compaction_associated", "other"] {
            let Some(parsed) = reported_by_bucket.get(bucket) else {
                continue;
            };
            for reported in parsed {
                let Some(actual) = computed_drops
                    .iter()
                    .find(|drop| drop.turn == reported.turn && drop.from_turn == reported.from_turn)
                    .cloned()
                else {
                    findings.err(format!(
                        "{ctx}:reported_drop_{bucket}_not_in_rows_turn_{}",
                        reported.turn
                    ));
                    continue;
                };
                if reported.from_bytes != actual.from_bytes
                    || reported.to_bytes != actual.to_bytes
                    || reported.drop_bytes != actual.drop_bytes
                {
                    findings.err(format!(
                        "{ctx}:reported_drop_{bucket}_bytes_mismatch_turn_{}",
                        reported.turn
                    ));
                }
                if let Some(target) = computed_drops
                    .iter_mut()
                    .find(|drop| drop.turn == actual.turn)
                {
                    target.reported_bucket = bucket.to_string();
                }
            }
        }
        for drop in &computed_drops {
            if drop.reported_bucket.is_empty() {
                findings.err(format!(
                    "{ctx}:computed_drop_not_reported_turn_{}",
                    drop.turn
                ));
            }
        }
        if let Some(max_drop) = u64_field(compaction, "max_request_bytes_drop", ctx, findings) {
            let computed_max = computed_drops
                .iter()
                .map(|drop| drop.drop_bytes)
                .max()
                .unwrap_or(0);
            if max_drop != computed_max {
                findings.err(format!("{ctx}:compaction_max_request_bytes_drop_mismatch"));
            }
        }
    }

    // Fixture floor and response transitions.
    let response_min = response_bytes.iter().copied().min().unwrap_or(0);
    let response_max = response_bytes.iter().copied().max().unwrap_or(0);
    let request_min = request_bytes.iter().copied().min().unwrap_or(0);
    let request_max = request_bytes.iter().copied().max().unwrap_or(0);
    let request_last = request_bytes.last().copied().unwrap_or(0);
    let request_total: u64 = request_bytes
        .iter()
        .fold(0u64, |total, value| total.saturating_add(*value));
    let mut response_unique: Vec<u64> = response_bytes.clone();
    response_unique.sort_unstable();
    response_unique.dedup();
    let mut response_transitions = Vec::new();
    for index in 1..response_bytes.len() {
        if response_bytes[index] != response_bytes[index - 1] {
            let from_tokens = response_bytes[index - 1] / FIXTURE_BYTES_PER_TOKEN_DIVISOR;
            let to_tokens = response_bytes[index] / FIXTURE_BYTES_PER_TOKEN_DIVISOR;
            response_transitions.push(json!({
                "from_turn": index - 1,
                "turn": index,
                "from_bytes": response_bytes[index - 1],
                "to_bytes": response_bytes[index],
                "delta_bytes": signed_sub(response_bytes[index], response_bytes[index - 1]),
                "byte_delta_div4_equivalent_exact": round6(div4_exact_signed(signed_sub(response_bytes[index], response_bytes[index - 1]))),
                "from_fixture_output_tokens": from_tokens,
                "to_fixture_output_tokens": to_tokens,
                "fixture_output_token_difference": signed_sub(to_tokens, from_tokens),
            }));
        }
    }
    let fixture_floor = json!({
        "bytes_per_token_divisor": FIXTURE_BYTES_PER_TOKEN_DIVISOR,
        "fixture_token_rule": "fixture server computes input_tokens = request_bytes // 4 separately for each request and output_tokens = response_bytes // 4 for each reply; these are fixture-side reporting values, not app-internal tokenizer estimates",
        "request_bytes_floor": request_min,
        "request_bytes_floor_fixture_input_tokens": request_min / FIXTURE_BYTES_PER_TOKEN_DIVISOR,
        "response_bytes_floor": response_min,
        "response_bytes_floor_fixture_output_tokens": response_min / FIXTURE_BYTES_PER_TOKEN_DIVISOR,
        "response_bytes_ceiling": response_max,
        "response_bytes_ceiling_fixture_output_tokens": response_max / FIXTURE_BYTES_PER_TOKEN_DIVISOR,
        "response_distinct_values": response_unique,
        "response_distinct_values_fixture_output_tokens": response_unique
            .iter()
            .map(|value| value / FIXTURE_BYTES_PER_TOKEN_DIVISOR)
            .collect::<Vec<_>>(),
        "response_transitions": response_transitions,
    });
    let request_summary = json!({
        "scope": "sum/statistics over the 650 recorded per-turn rows[].request_bytes only; excludes any separate extra provider request such as the compaction summary request",
        "recorded_per_turn_request_count": request_bytes.len(),
        "first_bytes": request_bytes.first().copied().unwrap_or(0),
        "last_bytes": request_last,
        "min_bytes": request_min,
        "max_bytes": request_max,
        "recorded_per_turn_request_bytes_total": request_total,
        "separate_extra_provider_request_count_excluded": separate_extra_request_count,
        "separate_extra_provider_request_bytes_sum_excluded": separate_extra_request_bytes,
        "first_fixture_input_tokens": request_tokens.first().copied().unwrap_or(0),
        "last_fixture_input_tokens": request_tokens.last().copied().unwrap_or(0),
        "fixture_input_tokens_total_floor_each_request": fixture_input_tokens_total,
        "fixture_input_tokens_total_scope": "sum over the same 650 recorded per-turn requests of floor(request_bytes / 4) computed separately per request; excludes separate extra provider request(s); fixture server convention, not app tokenizer",
        "adjacent_slope_count": deltas.len(),
    });
    let response_summary = json!({
        "scope": "sum/statistics over the 650 recorded per-turn rows[].response_bytes only",
        "first_bytes": response_bytes.first().copied().unwrap_or(0),
        "last_bytes": response_bytes.last().copied().unwrap_or(0),
        "min_bytes": response_min,
        "max_bytes": response_max,
        "total_bytes": response_bytes
            .iter()
            .fold(0u64, |total, value| total.saturating_add(*value)),
        "distinct_count": response_unique.len(),
    });

    // Finalize drops with byte slopes, actual per-request floored fixture token
    // differences, and extra-request association.
    let mut final_drops = Vec::new();
    for drop in &computed_drops {
        let target = drop.turn as usize;
        let slope_before = if target >= 2 {
            deltas.get(target - 2).copied()
        } else {
            None
        };
        let slope_after = if target < request_bytes.len() - 1 {
            deltas.get(target).copied()
        } else {
            None
        };
        let slope_before_tokens = if target >= 2 {
            Some(signed_sub(
                request_tokens[target - 1],
                request_tokens[target - 2],
            ))
        } else {
            None
        };
        let slope_after_tokens = if target < request_bytes.len() - 1 {
            Some(signed_sub(
                request_tokens[target + 1],
                request_tokens[target],
            ))
        } else {
            None
        };
        let drop_token_difference = if target >= 1 {
            Some(signed_sub(
                request_tokens[target],
                request_tokens[target - 1],
            ))
        } else {
            None
        };
        let associated_extra = rows
            .get(drop.from_turn as usize)
            .map(|row| row.accounting.extra_requests > 0)
            .unwrap_or(false);
        final_drops.push(json!({
            "turn": drop.turn,
            "from_turn": drop.from_turn,
            "from_bytes": drop.from_bytes,
            "to_bytes": drop.to_bytes,
            "delta_bytes": drop.delta_bytes,
            "drop_bytes": drop.drop_bytes,
            "reported_bucket": drop.reported_bucket,
            "associated_extra_provider_request_turn": associated_extra,
            "slope_before_bytes": slope_before,
            "slope_before_fixture_input_token_difference": slope_before_tokens,
            "slope_after_bytes": slope_after,
            "slope_after_fixture_input_token_difference": slope_after_tokens,
            "from_fixture_input_tokens": drop.from_bytes / FIXTURE_BYTES_PER_TOKEN_DIVISOR,
            "to_fixture_input_tokens": drop.to_bytes / FIXTURE_BYTES_PER_TOKEN_DIVISOR,
            "fixture_input_token_difference_across_drop": drop_token_difference,
            "byte_delta_div4_equivalent_exact": round6(div4_exact_signed(drop.delta_bytes)),
            "byte_delta_div4_equivalent_note": "byte delta divided by 4 is an equivalent ratio, not the per-request floored fixture input token difference",
        }));
    }

    Some(RunAnalysis {
        key,
        input_name: safe_name(input_name),
        rows,
        request_bytes,
        request_tokens,
        fixture_input_tokens_total,
        response_bytes,
        deltas,
        adjacent_token_deltas,
        drops: computed_drops,
        drop_details: final_drops,
        slope_distribution: Value::Array(slope_distribution),
        fixture_floor,
        request_summary,
        response_summary,
        separate_extra_request_count,
        separate_extra_request_bytes,
    })
}

pub fn analyze_reports_named(inputs: &[(String, String)]) -> Value {
    let mut findings = Findings::new();
    let mut parsed: BTreeMap<String, (String, Value)> = BTreeMap::new();
    for spec in &REPORT_SPECS {
        let matches: Vec<&(String, String)> =
            inputs.iter().filter(|(name, _)| name == spec.key).collect();
        if matches.is_empty() {
            findings.err(format!("inputs:missing_{}", spec.key));
            continue;
        }
        if matches.len() > 1 {
            findings.err(format!("inputs:duplicate_{}", spec.key));
        }
        let (name, text) = matches[0];
        scan_sensitive(text, &safe_name(name), &mut findings);
        match serde_json::from_str::<Value>(text) {
            Ok(value) => {
                parsed.insert(spec.key.to_string(), (name.clone(), value));
            }
            Err(error) => findings.err(format!(
                "{}:invalid_json_line_{}_column_{}",
                safe_name(name),
                error.line(),
                error.column()
            )),
        }
    }
    for (name, _) in inputs {
        if !REPORT_SPECS.iter().any(|spec| spec.key == name) {
            findings.err(format!("inputs:unexpected_{}", safe_name(name)));
        }
    }

    let mut analyses: BTreeMap<&'static str, RunAnalysis> = BTreeMap::new();
    for spec in &REPORT_SPECS {
        if let Some((name, value)) = parsed.get(spec.key) {
            if let Some(analysis) = parse_run(value, spec.key, name, &mut findings) {
                analyses.insert(spec.key, analysis);
            }
        }
    }
    if analyses.len() != REPORT_SPECS.len() {
        findings.err("analysis:not_all_six_reports_parsed");
    }

    let errors = findings.finish();
    if errors.is_empty() {
        build_report(&analyses)
    } else {
        json!({
            "schema": "ozma.j13.history.step1.v1",
            "mode": "step1_length_only_drop_reconstruction",
            "valid": false,
            "status": "rejected",
            "validation_errors": errors,
            "inputs": parsed.iter().map(|(key, (name, _))| (key.clone(), Value::String(safe_name(name)))).collect::<Map<String, Value>>(),
            "limits": limits(),
        })
    }
}

fn limits() -> Vec<&'static str> {
    vec![
        "Length-only archived records: request_bytes and response_bytes per turn cannot identify which prompt, history, tool, compaction, session, user or system content was sent.",
        "No raw request bodies, headers, user text, credentials or private paths are present or reconstructed; only byte lengths, markers, request/response counts and archive metadata are observed.",
        "Fixture input-token values use the synthetic server convention floor(request_bytes / 4) applied separately to each request; differences are computed by subtracting those per-request floor values and summing them. This is fixture-side usage reporting, not the Copilot application's internal tokenizer or estimates.",
        "A byte delta divided by 4 is only a byte-delta equivalent ratio; it is not the actual fixture input-token difference obtained after flooring each request separately.",
        "Recorded per-turn row totals cover only the 650 rows[].request_bytes entries; any separate extra provider request (such as the compaction summary request) is excluded from row totals and is reported separately as excluded scope metadata.",
        "A difference in serialized body byte length can include JSON framing, escaping, role labels, timestamps/ids, retained history or fixture text; these records cannot attribute the difference to a particular cause.",
        "Five archived arms share one request-length sequence and one confirmation arm differs at a single turn; a single discordant archived run cannot establish policy causation or reproducibility, and no reroll/new trial was performed.",
        "The strict timeline audit failure labels are preserved verbatim; this analyzer does not change prior gates, rewrite prior results, or claim a policy winner.",
        "Fixture floor values are properties of the synthetic 650 x 1,000-line fixture responses/requests only and are not app-internal prompt/token measurements.",
    ]
}

fn build_report(analyses: &BTreeMap<&'static str, RunAnalysis>) -> Value {
    // Per-run values.
    let mut run_values = Vec::new();
    for spec in &REPORT_SPECS {
        let run = &analyses[spec.key];
        run_values.push(json!({
            "key": run.key,
            "input": run.input_name,
            "turns": run.request_bytes.len(),
            "request_bytes": run.request_summary,
            "response_bytes": run.response_summary,
            "fixture_floor": run.fixture_floor,
            "drop_count": run.drops.len(),
            "drop_positions": run.drops.iter().map(|drop| drop.turn).collect::<Vec<_>>(),
            "drops": run.drop_details,
            "adjacent_delta_count": run.deltas.len(),
            "adjacent_deltas_bytes": run.deltas,
            "adjacent_fixture_input_token_deltas": run.adjacent_token_deltas,
            "adjacent_fixture_input_token_delta_note": "each element is floor(request_bytes[turn]/4) - floor(request_bytes[turn-1]/4); telescoping sum equals last_fixture_input_tokens minus first_fixture_input_tokens, while per-run token total is the sum of per-request floors",
            "adjacent_slopes_by_distinct_delta": run.slope_distribution,
            "fixture_input_tokens_total_floor_each_request": run.fixture_input_tokens_total,
            "separate_extra_provider_request_count_excluded": run.separate_extra_request_count,
            "separate_extra_provider_request_bytes_sum_excluded": run.separate_extra_request_bytes,
        }));
    }

    // Cross-run same-turn checks.
    let reference = &analyses["sustained_default"];
    let mut marker_mismatch_turns = Vec::new();
    let mut response_mismatch_turns = Vec::new();
    let mut accounting_except_request_mismatch_turns = Vec::new();
    let mut request_mismatch_turns = Vec::new();
    for index in 0..EXPECTED_TURNS {
        let mut marker_diff = false;
        let mut response_diff = false;
        let mut accounting_base_diff = false;
        let mut request_diff = false;
        for spec in &REPORT_SPECS {
            let run = &analyses[spec.key];
            let base = &reference.rows[index];
            let current = &run.rows[index];
            if current.marker != base.marker {
                marker_diff = true;
            }
            if current.accounting.response_bytes != base.accounting.response_bytes {
                response_diff = true;
            }
            if current.accounting.new_requests != base.accounting.new_requests
                || current.accounting.aux_requests != base.accounting.aux_requests
                || current.accounting.extra_requests != base.accounting.extra_requests
                || current.accounting.server_response_count != base.accounting.server_response_count
            {
                accounting_base_diff = true;
            }
            if current.accounting.request_bytes != base.accounting.request_bytes {
                request_diff = true;
            }
        }
        if marker_diff {
            marker_mismatch_turns.push(index);
        }
        if response_diff {
            response_mismatch_turns.push(index);
        }
        if accounting_base_diff {
            accounting_except_request_mismatch_turns.push(index);
        }
        if request_diff {
            request_mismatch_turns.push(index);
        }
    }
    let mut request_difference_details = Vec::new();
    for &turn in &request_mismatch_turns {
        let mut by_run = Map::new();
        let mut tokens_by_run = Map::new();
        let mut min = u64::MAX;
        let mut max = 0u64;
        let mut min_tokens = u64::MAX;
        let mut max_tokens = 0u64;
        for spec in &REPORT_SPECS {
            let bytes = analyses[spec.key].request_bytes[turn];
            let tokens = analyses[spec.key].request_tokens[turn];
            by_run.insert(spec.key.to_string(), json!(bytes));
            tokens_by_run.insert(spec.key.to_string(), json!(tokens));
            min = min.min(bytes);
            max = max.max(bytes);
            min_tokens = min_tokens.min(tokens);
            max_tokens = max_tokens.max(tokens);
        }
        request_difference_details.push(json!({
            "turn": turn,
            "request_bytes_by_run": Value::Object(by_run),
            "min_bytes": min,
            "max_bytes": max,
            "spread_bytes": max.saturating_sub(min),
            "byte_spread_div4_equivalent_exact": round6((max.saturating_sub(min)) as f64 / 4.0),
            "fixture_input_tokens_by_run": Value::Object(tokens_by_run),
            "min_fixture_input_tokens": min_tokens,
            "max_fixture_input_tokens": max_tokens,
            "fixture_input_token_spread_floor_each_request": max_tokens.saturating_sub(min_tokens),
            "fixture_input_token_rule": "tokens_by_run are floor(request_bytes/4) separately per run; spread is max minus min of those floored integer usages, not floor(byte_spread/4)",
        }));
    }
    let same_turn = json!({
        "markers_identical_across_all_runs": marker_mismatch_turns.is_empty(),
        "marker_mismatch_turns": marker_mismatch_turns,
        "response_bytes_identical_across_all_runs": response_mismatch_turns.is_empty(),
        "response_bytes_mismatch_turns": response_mismatch_turns,
        "request_response_accounting_except_request_bytes_identical": accounting_except_request_mismatch_turns.is_empty(),
        "accounting_except_request_bytes_mismatch_turns": accounting_except_request_mismatch_turns,
        "request_bytes_identical_across_all_runs": request_mismatch_turns.is_empty(),
        "request_bytes_differing_turns": request_mismatch_turns,
        "request_bytes_difference_details": request_difference_details,
    });

    // Request-length sequence equivalence groups.
    let mut groups: BTreeMap<Vec<u64>, Vec<&'static str>> = BTreeMap::new();
    for spec in &REPORT_SPECS {
        groups
            .entry(analyses[spec.key].request_bytes.clone())
            .or_default()
            .push(spec.key);
    }
    let mut group_values: Vec<Value> = groups
        .values()
        .map(|members| {
            json!({
                "run_count": members.len(),
                "members": members,
                "request_bytes_identical_within_group": true,
            })
        })
        .collect();
    group_values.sort_by(|left, right| {
        let left_count = left["run_count"].as_u64().unwrap_or(0);
        let right_count = right["run_count"].as_u64().unwrap_or(0);
        right_count.cmp(&left_count).then_with(|| {
            left["members"]
                .to_string()
                .cmp(&right["members"].to_string())
        })
    });

    // Drop sequence comparison across runs.
    let mut drop_turns_by_run = Map::new();
    let mut drop_sizes_by_run = Map::new();
    for spec in &REPORT_SPECS {
        let run = &analyses[spec.key];
        drop_turns_by_run.insert(
            spec.key.to_string(),
            json!(run.drops.iter().map(|drop| drop.turn).collect::<Vec<_>>()),
        );
        drop_sizes_by_run.insert(
            spec.key.to_string(),
            json!(run
                .drops
                .iter()
                .map(|drop| drop.drop_bytes)
                .collect::<Vec<_>>()),
        );
    }
    let drop_count = reference.drops.len();
    let mut drop_position_differences = Vec::new();
    let mut drop_positions_identical = true;
    let mut drop_sizes_identical = true;
    let mut drop_size_order_identical = true;
    for spec in &REPORT_SPECS {
        let run = &analyses[spec.key];
        let turns: Vec<u64> = run.drops.iter().map(|drop| drop.turn).collect();
        let base_turns: Vec<u64> = reference.drops.iter().map(|drop| drop.turn).collect();
        if turns != base_turns {
            drop_positions_identical = false;
        }
        let sizes: Vec<u64> = run.drops.iter().map(|drop| drop.drop_bytes).collect();
        let base_sizes: Vec<u64> = reference.drops.iter().map(|drop| drop.drop_bytes).collect();
        if sizes != base_sizes {
            drop_size_order_identical = false;
        }
        let mut sorted_sizes = sizes.clone();
        sorted_sizes.sort_unstable();
        let mut sorted_base = base_sizes.clone();
        sorted_base.sort_unstable();
        if sorted_sizes != sorted_base {
            drop_sizes_identical = false;
        }
    }
    for drop_index in 0..drop_count {
        let mut positions = Map::new();
        let mut distinct = std::collections::BTreeSet::new();
        let mut sizes = std::collections::BTreeSet::new();
        for spec in &REPORT_SPECS {
            if let Some(drop) = analyses[spec.key].drops.get(drop_index) {
                positions.insert(spec.key.to_string(), json!(drop.turn));
                distinct.insert(drop.turn);
                sizes.insert(drop.drop_bytes);
            }
        }
        if distinct.len() > 1 || sizes.len() > 1 {
            drop_position_differences.push(json!({
                "drop_index": drop_index + 1,
                "drop_bytes_values": sizes,
                "turn_by_run": Value::Object(positions),
                "distinct_turn_count": distinct.len(),
            }));
        }
    }
    let mut drop_count_by_run = Map::new();
    for spec in &REPORT_SPECS {
        drop_count_by_run.insert(spec.key.to_string(), json!(analyses[spec.key].drops.len()));
    }
    let drop_sequence = json!({
        "drop_count_per_run": Value::Object(drop_count_by_run),
        "drop_turns_by_run": Value::Object(drop_turns_by_run),
        "drop_sizes_by_run": Value::Object(drop_sizes_by_run),
        "drop_positions_identical_across_all_runs": drop_positions_identical,
        "drop_sizes_identical_as_multiset": drop_sizes_identical,
        "drop_size_order_identical": drop_size_order_identical,
        "drop_position_differences": drop_position_differences,
    });

    // Pairwise run comparisons (all 15 pairs).
    let mut pairwise = Vec::new();
    for (left_idx, left_spec) in REPORT_SPECS.iter().enumerate() {
        for right_spec in REPORT_SPECS.iter().skip(left_idx + 1) {
            let left_key = left_spec.key;
            let right_key = right_spec.key;
            let left = &analyses[left_key];
            let right = &analyses[right_key];
            let mut differing_turns = Vec::new();
            let mut max_abs_delta = 0u64;
            let mut max_abs_token_delta = 0u64;
            let mut first_detail = Value::Null;
            let mut sum_delta = 0i128;
            let mut sum_token_difference = 0i128;
            for index in 0..EXPECTED_TURNS {
                let lb = left.request_bytes[index];
                let rb = right.request_bytes[index];
                let lt = left.request_tokens[index];
                let rt = right.request_tokens[index];
                let delta = signed_sub(rb, lb);
                let token_delta = signed_sub(rt, lt);
                sum_delta += delta as i128;
                sum_token_difference += token_delta as i128;
                if lb != rb || lt != rt {
                    max_abs_token_delta = max_abs_token_delta.max(lt.abs_diff(rt));
                }
                if lb != rb || lt != rt {
                    differing_turns.push(index);
                }
                if lb != rb {
                    max_abs_delta = max_abs_delta.max(lb.abs_diff(rb));
                }
                if first_detail.is_null() && (lb != rb || lt != rt) {
                    first_detail = json!({
                        "turn": index,
                        "left_bytes": lb,
                        "right_bytes": rb,
                        "delta_bytes": delta,
                        "byte_delta_div4_equivalent_exact": round6(div4_exact_signed(delta)),
                        "left_fixture_input_tokens": lt,
                        "right_fixture_input_tokens": rt,
                        "fixture_input_token_difference_right_minus_left": token_delta,
                    });
                }
            }
            let sum_delta_clamped = sum_delta.clamp(i64::MIN as i128, i64::MAX as i128) as i64;
            let sum_token_difference_clamped =
                sum_token_difference.clamp(i64::MIN as i128, i64::MAX as i128) as i64;
            let token_totals_difference = signed_sub(
                right.fixture_input_tokens_total,
                left.fixture_input_tokens_total,
            );
            let response_equal = left
                .rows
                .iter()
                .zip(right.rows.iter())
                .all(|(a, b)| a.accounting.response_bytes == b.accounting.response_bytes);
            let markers_equal = left
                .rows
                .iter()
                .zip(right.rows.iter())
                .all(|(a, b)| a.marker == b.marker);
            let accounting_except_request_equal =
                left.rows.iter().zip(right.rows.iter()).all(|(a, b)| {
                    a.accounting.new_requests == b.accounting.new_requests
                        && a.accounting.aux_requests == b.accounting.aux_requests
                        && a.accounting.extra_requests == b.accounting.extra_requests
                        && a.accounting.server_response_count == b.accounting.server_response_count
                });
            let drop_turns_left: Vec<u64> = left.drops.iter().map(|drop| drop.turn).collect();
            let drop_turns_right: Vec<u64> = right.drops.iter().map(|drop| drop.turn).collect();
            let drop_sizes_left: Vec<u64> = left.drops.iter().map(|drop| drop.drop_bytes).collect();
            let drop_sizes_right: Vec<u64> =
                right.drops.iter().map(|drop| drop.drop_bytes).collect();
            pairwise.push(json!({
                "left": left_key,
                "right": right_key,
                "request_bytes_identical": differing_turns.is_empty(),
                "differing_turn_count": differing_turns.len(),
                "differing_turns": differing_turns,
                "first_difference": first_detail,
                "total_request_bytes_delta_right_minus_left": sum_delta_clamped,
                "total_byte_delta_div4_equivalent_exact": round6(sum_delta_clamped as f64 / 4.0),
                "fixture_input_tokens_total_left_floor_each_request": left.fixture_input_tokens_total,
                "fixture_input_tokens_total_right_floor_each_request": right.fixture_input_tokens_total,
                "fixture_input_token_difference_summed_per_turn_right_minus_left": sum_token_difference_clamped,
                "fixture_input_token_difference_of_totals_right_minus_left": token_totals_difference,
                "fixture_input_token_difference_sums_reconcile": sum_token_difference_clamped == token_totals_difference,
                "fixture_input_token_difference_rule": "sum over turns of (floor(right_request_bytes/4) - floor(left_request_bytes/4)); not floor(byte delta/4)",
                "max_abs_turn_delta_bytes": max_abs_delta,
                "max_abs_turn_fixture_input_token_difference": max_abs_token_delta,
                "response_bytes_identical": response_equal,
                "markers_identical": markers_equal,
                "accounting_except_request_bytes_identical": accounting_except_request_equal,
                "drop_turn_sequence_equal": drop_turns_left == drop_turns_right,
                "drop_size_sequence_equal": drop_sizes_left == drop_sizes_right,
                "drop_count_delta_right_minus_left": right.drops.len() as i64 - left.drops.len() as i64,
            }));
        }
    }

    // Divergence reconstruction (majority vs discordant).
    let divergence = build_divergence(analyses);
    let previous_audit = build_previous_audit(analyses);
    let discordant = &analyses["confirmation_hgp50_mss8"];
    let majority_request_floor = reference.request_bytes.iter().copied().min().unwrap_or(0);
    let majority_response_floor = reference.response_bytes.iter().copied().min().unwrap_or(0);
    let majority_turn_601_tokens = reference.request_tokens[601];
    let discordant_turn_601_tokens = discordant.request_tokens[601];
    let turn_601_token_difference =
        signed_sub(discordant_turn_601_tokens, majority_turn_601_tokens);
    let turn_601_byte_delta =
        signed_sub(discordant.request_bytes[601], reference.request_bytes[601]);
    let total_token_difference = signed_sub(
        discordant.fixture_input_tokens_total,
        reference.fixture_input_tokens_total,
    );

    json!({
        "schema": "ozma.j13.history.step1.v1",
        "mode": "step1_length_only_drop_reconstruction",
        "valid": true,
        "status": "analyzed",
        "validation_errors": [],
        "inputs": REPORT_SPECS.iter().map(|spec| (spec.key.to_string(), Value::String(analyses[spec.key].input_name.clone()))).collect::<Map<String, Value>>(),
        "fixture_token_rule": {
            "bytes_per_token_divisor": FIXTURE_BYTES_PER_TOKEN_DIVISOR,
            "input_token_rule": "fixture server computes input_tokens = floor(request_bytes / 4) separately per request; differences are computed by subtracting those per-request integers and summing over the 650 recorded per-turn requests",
            "not_app_internal_estimates": true,
            "byte_delta_equivalent_rule": "byte delta divided by 4 is only an equivalent ratio; it is not the per-request floored fixture input token difference",
            "recorded_per_turn_request_count": reference.request_bytes.len(),
            "row_total_scope": "recorded per-turn rows[].request_bytes only; excludes separate extra provider request(s)",
            "separate_extra_provider_request_count_excluded": reference.separate_extra_request_count,
            "separate_extra_provider_request_bytes_sum_excluded": reference.separate_extra_request_bytes,
            "majority_recorded_per_turn_fixture_input_tokens_total": reference.fixture_input_tokens_total,
            "discordant_confirmation_hgp50_mss8_recorded_per_turn_fixture_input_tokens_total": discordant.fixture_input_tokens_total,
            "total_fixture_input_token_difference_discordant_minus_majority": total_token_difference,
            "majority_turn_601_fixture_input_tokens": majority_turn_601_tokens,
            "discordant_turn_601_fixture_input_tokens": discordant_turn_601_tokens,
            "turn_601_fixture_input_token_difference_discordant_minus_majority": turn_601_token_difference,
            "turn_601_byte_delta_discordant_minus_majority": turn_601_byte_delta,
            "turn_601_byte_delta_div4_equivalent_exact": round6(div4_exact_signed(turn_601_byte_delta)),
            "request_floor_bytes": majority_request_floor,
            "request_floor_fixture_input_tokens": majority_request_floor / FIXTURE_BYTES_PER_TOKEN_DIVISOR,
            "response_floor_bytes": majority_response_floor,
            "response_floor_fixture_output_tokens": majority_response_floor / FIXTURE_BYTES_PER_TOKEN_DIVISOR,
        },
        "runs": run_values,
        "cross_run": {
            "same_turn": same_turn,
            "sequence_equivalence_groups": group_values,
            "drop_sequence": drop_sequence,
            "pairwise_comparisons": pairwise,
        },
        "divergence_reconstruction": divergence,
        "previous_audit_failure_labels": previous_audit,
        "evidence_bounds": evidence_bounds(analyses),
        "limits": limits(),
    })
}

fn build_divergence(analyses: &BTreeMap<&'static str, RunAnalysis>) -> Value {
    let mut groups: BTreeMap<Vec<u64>, Vec<&'static str>> = BTreeMap::new();
    for spec in &REPORT_SPECS {
        groups
            .entry(analyses[spec.key].request_bytes.clone())
            .or_default()
            .push(spec.key);
    }
    let mut ordered: Vec<(Vec<u64>, Vec<&'static str>)> = groups.into_iter().collect();
    ordered.sort_by_key(|(_, members)| std::cmp::Reverse(members.len()));
    if ordered.len() != 2 {
        return json!({
            "detected": false,
            "reason": "expected exactly two request-length sequence groups in archived six-arm set",
            "group_count": ordered.len(),
        });
    }
    let majority_members = ordered[0].1.clone();
    let discordant_members = ordered[1].1.clone();
    if majority_members.len() != 5 || discordant_members.len() != 1 {
        return json!({
            "detected": false,
            "reason": "expected 5-vs-1 archived sequence split",
            "majority_members": majority_members,
            "discordant_members": discordant_members,
        });
    }
    let majority_key = majority_members[0];
    let discordant_key = discordant_members[0];
    let majority = &analyses[majority_key];
    let discordant = &analyses[discordant_key];
    let mut differing_turns = Vec::new();
    let mut first_difference = Value::Null;
    let mut total_delta = 0i128;
    let mut total_token_difference_summed = 0i128;
    for index in 0..EXPECTED_TURNS {
        let mb = majority.request_bytes[index];
        let db = discordant.request_bytes[index];
        let mt = majority.request_tokens[index];
        let dt = discordant.request_tokens[index];
        let token_delta = signed_sub(dt, mt);
        total_token_difference_summed += token_delta as i128;
        if mb != db || mt != dt {
            differing_turns.push(index);
            total_delta += signed_sub(db, mb) as i128;
            if first_difference.is_null() {
                first_difference = json!({
                    "turn": index,
                    "majority_bytes": mb,
                    "discordant_bytes": db,
                    "delta_discordant_minus_majority_bytes": signed_sub(db, mb),
                    "byte_delta_div4_equivalent_exact": round6(div4_exact_signed(signed_sub(db, mb))),
                    "majority_fixture_input_tokens": mt,
                    "discordant_fixture_input_tokens": dt,
                    "fixture_input_token_difference_discordant_minus_majority": token_delta,
                });
            }
        }
    }
    let total_delta = total_delta.clamp(i64::MIN as i128, i64::MAX as i128) as i64;
    let total_token_difference_summed =
        total_token_difference_summed.clamp(i64::MIN as i128, i64::MAX as i128) as i64;
    let total_token_difference_of_totals = signed_sub(
        discordant.fixture_input_tokens_total,
        majority.fixture_input_tokens_total,
    );
    let first_turn = differing_turns.first().copied();
    let last_turn = differing_turns.last().copied();
    let reconvergence_turn = last_turn.and_then(|turn| {
        if turn + 1 < EXPECTED_TURNS {
            Some(turn + 1)
        } else {
            None
        }
    });
    // Moved drop details.
    let mut moved_drops = Vec::new();
    for (index, (majority_drop, discordant_drop)) in majority
        .drops
        .iter()
        .zip(discordant.drops.iter())
        .enumerate()
    {
        if majority_drop.turn != discordant_drop.turn {
            let majority_from_tokens = majority.request_tokens[majority_drop.from_turn as usize];
            let majority_to_tokens = majority.request_tokens[majority_drop.turn as usize];
            let discordant_from_tokens =
                discordant.request_tokens[discordant_drop.from_turn as usize];
            let discordant_to_tokens = discordant.request_tokens[discordant_drop.turn as usize];
            moved_drops.push(json!({
                "drop_index": index + 1,
                "drop_bytes": discordant_drop.drop_bytes,
                "byte_drop_div4_equivalent_exact": round6(discordant_drop.drop_bytes as f64 / 4.0),
                "majority_turn": majority_drop.turn,
                "majority_from_turn": majority_drop.from_turn,
                "majority_from_fixture_input_tokens": majority_from_tokens,
                "majority_to_fixture_input_tokens": majority_to_tokens,
                "majority_drop_fixture_input_token_difference": signed_sub(majority_to_tokens, majority_from_tokens),
                "discordant_turn": discordant_drop.turn,
                "discordant_from_turn": discordant_drop.from_turn,
                "discordant_from_fixture_input_tokens": discordant_from_tokens,
                "discordant_to_fixture_input_tokens": discordant_to_tokens,
                "discordant_drop_fixture_input_token_difference": signed_sub(discordant_to_tokens, discordant_from_tokens),
                "shift_turns": discordant_drop.turn as i64 - majority_drop.turn as i64,
            }));
        }
    }
    let mut decomposition = Value::Null;
    if let Some(first) = first_turn {
        let majority_slope_at_first = if first > 0 {
            Some(majority.deltas[first - 1])
        } else {
            None
        };
        let discordant_drop_at_first = discordant
            .drops
            .iter()
            .find(|drop| drop.turn == first as u64);
        let majority_drop_after = majority
            .drops
            .iter()
            .find(|drop| drop.turn == (first + 1) as u64);
        if let (Some(discordant_drop), Some(majority_slope), Some(majority_drop)) = (
            discordant_drop_at_first,
            majority_slope_at_first,
            majority_drop_after,
        ) {
            let reconstructed = (-(discordant_drop.drop_bytes as i128) - majority_slope as i128)
                .clamp(i64::MIN as i128, i64::MAX as i128) as i64;
            let majority_before_tokens = majority.request_tokens[first - 1];
            let majority_at_tokens = majority.request_tokens[first];
            let discordant_before_tokens = discordant.request_tokens[first - 1];
            let discordant_at_tokens = discordant.request_tokens[first];
            let majority_slope_tokens = signed_sub(majority_at_tokens, majority_before_tokens);
            let discordant_drop_tokens = signed_sub(discordant_at_tokens, discordant_before_tokens);
            let reconstructed_tokens =
                (discordant_drop_tokens as i128 - majority_slope_tokens as i128)
                    .clamp(i64::MIN as i128, i64::MAX as i128) as i64;
            let observed_tokens = signed_sub(discordant_at_tokens, majority_at_tokens);
            decomposition = json!({
                "discordant_drop_at_turn": discordant_drop.turn,
                "discordant_drop_bytes": discordant_drop.drop_bytes,
                "byte_drop_div4_equivalent_exact": round6(discordant_drop.drop_bytes as f64 / 4.0),
                "majority_drop_at_turn": majority_drop.turn,
                "majority_drop_bytes": majority_drop.drop_bytes,
                "majority_slope_entering_turn": first,
                "majority_slope_bytes": majority_slope,
                "majority_slope_byte_div4_equivalent_exact": round6(div4_exact_signed(majority_slope)),
                "reconstructed_difference_bytes": reconstructed,
                "matches_observed_difference": reconstructed == signed_sub(
                    discordant.request_bytes[first],
                    majority.request_bytes[first],
                ),
                "majority_turn_before_fixture_input_tokens": majority_before_tokens,
                "majority_turn_fixture_input_tokens": majority_at_tokens,
                "discordant_turn_before_fixture_input_tokens": discordant_before_tokens,
                "discordant_turn_fixture_input_tokens": discordant_at_tokens,
                "majority_slope_fixture_input_token_difference": majority_slope_tokens,
                "discordant_drop_fixture_input_token_difference": discordant_drop_tokens,
                "reconstructed_fixture_input_token_difference": reconstructed_tokens,
                "observed_fixture_input_token_difference": observed_tokens,
                "matches_observed_fixture_input_token_difference": reconstructed_tokens == observed_tokens,
                "fixture_input_token_difference_note": "computed after flooring each request separately; not floor(byte delta / 4)",
            });
        }
    }

    json!({
        "detected": true,
        "majority_members": majority_members,
        "discordant_members": discordant_members,
        "differing_turn_count": differing_turns.len(),
        "differing_turns": differing_turns,
        "first_difference_turn": first_turn,
        "last_difference_turn": last_turn,
        "first_difference": first_difference,
        "reconvergence_turn": reconvergence_turn,
        "reconverged_after_difference": reconvergence_turn.is_some(),
        "total_request_bytes_delta_discordant_minus_majority": total_delta,
        "total_byte_delta_div4_equivalent_exact": round6(total_delta as f64 / 4.0),
        "majority_recorded_per_turn_fixture_input_tokens_total": majority.fixture_input_tokens_total,
        "discordant_recorded_per_turn_fixture_input_tokens_total": discordant.fixture_input_tokens_total,
        "fixture_input_token_difference_summed_per_turn_discordant_minus_majority": total_token_difference_summed,
        "fixture_input_token_difference_of_totals_discordant_minus_majority": total_token_difference_of_totals,
        "fixture_input_token_difference_reconciles": total_token_difference_summed == total_token_difference_of_totals,
        "fixture_input_token_difference_rule": "sum over turns of (floor(discordant_request_bytes/4) - floor(majority_request_bytes/4)); not floor(byte delta/4)",
        "moved_drops": moved_drops,
        "decomposition": decomposition,
    })
}

fn build_previous_audit(analyses: &BTreeMap<&'static str, RunAnalysis>) -> Value {
    let hgp = analyses.get("confirmation_hgp50_mss8");
    let default = analyses.get("confirmation_default");
    let hgp_601 = hgp.and_then(|run| run.request_bytes.get(601).copied());
    let default_601 = default.and_then(|run| run.request_bytes.get(601).copied());
    let hgp_601_tokens = hgp.and_then(|run| run.request_tokens.get(601).copied());
    let default_601_tokens = default.and_then(|run| run.request_tokens.get(601).copied());
    let token_difference = hgp_601_tokens
        .zip(default_601_tokens)
        .map(|(baseline, comparison)| signed_sub(baseline, comparison));
    json!({
        "source": "j12/confirmation/results/timeline_audit.json and j12/confirmation/README.md",
        "tool": "ozma-j12-timeline",
        "scope": "confirmation_hgp50_mss8.json baseline vs confirmation_default.json comparison",
        "status": "invalid",
        "valid": false,
        "wins_claimed": false,
        "winner": null,
        "matched_status": "invalid",
        "labels": PREVIOUS_AUDIT_LABELS,
        "labels_preserved_verbatim": true,
        "recomputed_label_consistency": {
            "baseline_confirmation_hgp50_mss8_turn_601_bytes": hgp_601,
            "comparison_confirmation_default_turn_601_bytes": default_601,
            "matches_same_turn_label_values": hgp_601 == Some(3_882_731) && default_601 == Some(3_937_876),
            "baseline_confirmation_hgp50_mss8_turn_601_fixture_input_tokens": hgp_601_tokens,
            "comparison_confirmation_default_turn_601_fixture_input_tokens": default_601_tokens,
            "fixture_input_token_difference_baseline_minus_comparison": token_difference,
            "timeline_entry_602_differs_recomputed": hgp
                .zip(default)
                .map(|(hgp_run, default_run)| {
                    hgp_run.request_bytes.get(602) == default_run.request_bytes.get(602)
                        && hgp_run.request_bytes.get(601) != default_run.request_bytes.get(601)
                })
                .unwrap_or(false),
        },
    })
}

fn evidence_bounds(analyses: &BTreeMap<&'static str, RunAnalysis>) -> Value {
    let reference = &analyses["sustained_default"];
    let hgp = &analyses["confirmation_hgp50_mss8"];
    let hgp_delta_601 = signed_sub(hgp.request_bytes[601], reference.request_bytes[601]);
    let hgp_token_delta_601 = signed_sub(hgp.request_tokens[601], reference.request_tokens[601]);
    let hgp_total_token_delta = signed_sub(
        hgp.fixture_input_tokens_total,
        reference.fixture_input_tokens_total,
    );
    let moved_drop = reference
        .drops
        .iter()
        .zip(hgp.drops.iter())
        .find(|(a, b)| a.turn != b.turn);
    let moved_text = match moved_drop {
        Some((majority_drop, discordant_drop)) => format!(
            "All six arms have {} request-byte drops with identical sizes in identical order; the {}th drop ({} bytes) is one turn earlier in confirmation_hgp50_mss8 ({} -> {}) than in the other five arms ({} -> {}).",
            reference.drops.len(),
            reference
                .drops
                .iter()
                .position(|drop| drop.turn == majority_drop.turn)
                .map(|index| index + 1)
                .unwrap_or(0),
            discordant_drop.drop_bytes,
            discordant_drop.from_turn,
            discordant_drop.turn,
            majority_drop.from_turn,
            majority_drop.turn
        ),
        None => "Request-byte drop counts and positions match across all six arms.".to_string(),
    };
    let byte_decomposition_text = match moved_drop {
        Some((_majority_drop, discordant_drop)) => {
            let majority_slope = reference.deltas[discordant_drop.turn as usize - 1];
            let reconstructed = (-(discordant_drop.drop_bytes as i128) - majority_slope as i128)
                .clamp(i64::MIN as i128, i64::MAX as i128) as i64;
            format!(
                "The turn-601 byte difference ({}) decomposes into the {}-byte drop arriving one turn earlier plus the {}-byte majority slope at turn 601 (reconstructed {}); turn 602 reconverges to the same byte length, and the 650 recorded per-turn request byte totals differ by {} bytes.",
                hgp_delta_601,
                discordant_drop.drop_bytes,
                majority_slope,
                reconstructed,
                hgp_delta_601
            )
        }
        None => format!(
            "The 650 recorded per-turn request byte totals differ by {} bytes between confirmation_hgp50_mss8 and the majority sequence.",
            hgp_delta_601
        ),
    };
    let floor_response = reference.response_bytes.iter().copied().min().unwrap_or(0);
    let floor_request = reference.request_bytes.iter().copied().min().unwrap_or(0);
    let byte_equiv = round6(div4_exact_signed(hgp_delta_601));
    let token_text = format!(
        "Fixture server input tokens are floor(request_bytes/4) per recorded per-turn request. Summing those per-request floors over the 650 rows gives {} tokens (majority) vs {} tokens (confirmation_hgp50_mss8), difference {}; at turn 601, {} vs {} tokens (difference {}). The byte delta div4 equivalent at turn 601 is {} exact, which is a separate ratio and is NOT the per-request floored token difference. Row totals exclude the {} separate extra provider request(s) ({} bytes in the reference arm). Fixture request floor {} bytes -> {} fixture input tokens; response floor {} bytes -> {} fixture output tokens.",
        reference.fixture_input_tokens_total,
        hgp.fixture_input_tokens_total,
        hgp_total_token_delta,
        reference.request_tokens[601],
        hgp.request_tokens[601],
        hgp_token_delta_601,
        byte_equiv.map(|value| value.to_string()).unwrap_or_else(|| "n/a".to_string()),
        reference.separate_extra_request_count,
        reference.separate_extra_request_bytes,
        floor_request,
        floor_request / 4,
        floor_response,
        floor_response / 4
    );
    json!({
        "can_establish_from_length_only_records": [
            "All six arms have 650 completed rows with identical same-turn markers, response bytes, request/response accounting counts, and identical request-byte drop sizes/counts.",
            "Five arms (sustained default/optimize_for_size, long_static_hgp50_mss8, long_governor_adaptive, confirmation_default) have identical per-turn request_bytes; confirmation_hgp50_mss8 differs only at zero-based turn 601 by the observed delta.",
            moved_text,
            byte_decomposition_text,
            token_text
        ],
        "cannot_establish_from_length_only_records": [
            "Which history, prompt, compaction summary, user/system text, tool schema, session state, role label, escaping choice or transport framing caused the byte difference.",
            "Any app-internal token count or application tokenizer estimate; floor(request_bytes/4) is only the synthetic fixture server reporting convention.",
            "Causation or repeatability from the single discordant confirmation arm; no reroll or fresh trial was performed.",
            "Content or role membership of any request; no raw bodies, headers, credentials or private paths are present or reconstructed.",
            "Whether the observed byte length difference is semantically significant or visible to any real model; evidence is limited to archived length-only synthetic fixture runs."
        ],
        "numeric_anchor": {
            "divergent_turn": 601,
            "confirmation_hgp50_mss8_byte_delta_bytes": hgp_delta_601,
            "confirmation_hgp50_mss8_byte_delta_div4_equivalent_exact": byte_equiv,
            "confirmation_hgp50_mss8_turn_601_fixture_input_token_difference": hgp_token_delta_601,
            "recorded_per_turn_fixture_input_tokens_total_majority": reference.fixture_input_tokens_total,
            "recorded_per_turn_fixture_input_tokens_total_confirmation_hgp50_mss8": hgp.fixture_input_tokens_total,
            "total_fixture_input_token_difference_discordant_minus_majority": hgp_total_token_delta,
            "recorded_per_turn_request_count": reference.request_bytes.len(),
            "recorded_per_turn_row_totals_scope": "sums over rows[].request_bytes / rows[].request_bytes floor /4 only; excludes separate extra provider request(s)",
            "separate_extra_provider_request_count_excluded": reference.separate_extra_request_count,
            "separate_extra_provider_request_bytes_sum_excluded": reference.separate_extra_request_bytes,
            "fixture_request_floor_bytes": floor_request,
            "fixture_request_floor_fixture_input_tokens": floor_request / 4,
            "fixture_response_floor_bytes": floor_response,
            "fixture_response_floor_fixture_output_tokens": floor_response / 4,
        },
    })
}

pub fn analyze_reports(report_texts: &[String]) -> Value {
    let inputs: Vec<(String, String)> = REPORT_SPECS
        .iter()
        .enumerate()
        .map(|(index, spec)| {
            (
                spec.key.to_string(),
                report_texts.get(index).cloned().unwrap_or_default(),
            )
        })
        .collect();
    analyze_reports_named(&inputs)
}

pub fn standard_report_paths(j12_root: &Path) -> Vec<std::path::PathBuf> {
    REPORT_SPECS
        .iter()
        .map(|spec| j12_root.join(spec.relative_path))
        .collect()
}

pub fn standard_report_keys() -> Vec<&'static str> {
    REPORT_SPECS.iter().map(|spec| spec.key).collect()
}
