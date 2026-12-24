//! Offline, independent validation and comparison of J12 sustained 650-turn
//! reports (the `../sustained/results/sustained_default.json` shape).
//!
//! The validator never trusts the report's derived values. It reparses rows,
//! timeline records, checkpoints and compaction accounting, recomputes peaks,
//! segments, latency percentiles, the sampled PSS integral and post-200-turn
//! growth, and reports every missing check or mismatch rather than passing
//! silently. It is descriptive only: no policy win is claimed.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Map, Value};

pub const EXPECTED_TURNS: usize = 650;
pub const EXPECTED_LINES: u64 = 1000;
pub const EXPECTED_MAX_PROMPT_TOKENS: u64 = 1_000_000;
pub const EXPECTED_MAX_OUTPUT_TOKENS: u64 = 32_000;
pub const EXPECTED_LINES_PER_SEGMENT: usize = 100;

pub const EXPECTED_ENGINE_VERSION: &str = "v24.22.1";
pub const EXPECTED_COPILOT_VERSION: &str = "1.0.63";
pub const EXPECTED_ENGINE_SHA256: &str =
    "39fc8a2de280e91d00d836e330ab744b9b95f5ecbeac6464a69b75676b46ca8f";
pub const EXPECTED_LOADER_SHA256: &str =
    "75608f8c286d520a1bec7296bcfbf3e19bc65a65d4ee75744ef0fc28325e479b";
pub const EXPECTED_INDEX_SHA256: &str =
    "b2904b2bf518a96c1bd2222b1419fbee0214820534db430c8dac48849baa934d";
pub const EXPECTED_APP_SHA256: &str =
    "4e546b0f9bd7fefaf70613fa6ab6fa970bef0690694a0e6d7a80791b8a0abc03";
pub const EXPECTED_PACKAGE_TREE_SHA256: &str =
    "067ea5edc3979a266acf42298ea95308a5cb38a4c5df073807c6b5d2a29657f9";
pub const EXPECTED_PACKAGE_FILE_COUNT: u64 = 316;
pub const EXPECTED_PTY_ENGINE24_SHA256: &str =
    "c9b70483504628ee3d18fd9e0c583ed8f54f6376962e14957756920c70d2f7d8";
pub const EXPECTED_ENTRY: &str = "original npm-loader.js (falls back to official index.js)";
pub const EXPECTED_HOST: &str = "embedded ozma-js Node24";
pub const EXPECTED_PROVIDER: &str = "documented BYOK anthropic loopback";
pub const EXPECTED_MODEL: &str = "claude-sonnet-4.6";
pub const EXPECTED_EXTRA_COMPACTION_REQUESTS: u64 = 1;
pub const EXPECTED_TRUNCATION_EVENTS: u64 = 513;
pub const EXPECTED_COMPACTION_START_EVENTS: u64 = 1;
pub const EXPECTED_COMPACTION_COMPLETE_EVENTS: u64 = 1;
pub const EXPECTED_COMPACTION_SESSION_EVENTS: u64 = 2;
pub const EXPECTED_ALL_SESSION_EVENTS: u64 = 515;
pub const MEMORY_GROWTH_ANCHOR_TURN: usize = 200;

pub const ROW_FIELDS: [&str; 22] = [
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

pub fn percentile_r7(values: &[f64], q: f64) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    if sorted.len() == 1 {
        return Some(sorted[0]);
    }
    let pos = (sorted.len() - 1) as f64 * q.clamp(0.0, 1.0);
    let lo = pos.floor() as usize;
    let hi = pos.ceil() as usize;
    if lo == hi {
        Some(sorted[lo])
    } else {
        let frac = pos - lo as f64;
        Some(sorted[lo] * (1.0 - frac) + sorted[hi] * frac)
    }
}

fn round_n(value: f64, digits: i32) -> f64 {
    let scale = 10f64.powi(digits);
    (value * scale).round() / scale
}

macro_rules! check_u64 {
    ($g:expr, $label:expr, $actual:expr, $expected:expr $(,)?) => {{
        let actual = $actual;
        check_u64_value($g, $label, actual, $expected);
    }};
}
#[allow(unused_macros)]
macro_rules! check_f64 {
    ($g:expr, $label:expr, $actual:expr, $expected:expr, $tolerance:expr $(,)?) => {{
        let actual = $actual;
        check_f64_value($g, $label, actual, $expected, $tolerance);
    }};
}
macro_rules! check_bool {
    ($g:expr, $label:expr, $actual:expr, $expected:expr $(,)?) => {{
        let actual = $actual;
        check_bool_value($g, $label, actual, $expected);
    }};
}
macro_rules! check_str {
    ($g:expr, $label:expr, $actual:expr, $expected:expr $(,)?) => {{
        let actual = $actual;
        check_str_value($g, $label, actual, $expected);
    }};
}
#[allow(unused_macros)]
macro_rules! check_str_array {
    ($g:expr, $label:expr, $actual:expr, $expected:expr $(,)?) => {{
        let actual = $actual;
        check_str_array_value($g, $label, actual, $expected);
    }};
}

fn kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) if n.is_i64() || n.is_u64() => "integer",
        Value::Number(_) => "float",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn short_value(v: &Value) -> String {
    let text = serde_json::to_string(v).unwrap_or_else(|_| "<unserializable>".to_string());
    if text.chars().count() > 180 {
        let clipped: String = text.chars().take(180).collect();
        format!("{clipped}...")
    } else {
        text
    }
}

fn short_str(s: &str) -> String {
    if s.chars().count() > 120 {
        let clipped: String = s.chars().take(120).collect();
        format!("{clipped:?}...")
    } else {
        format!("{s:?}")
    }
}

#[derive(Default)]
struct Group {
    missing: BTreeSet<String>,
    mismatches: BTreeSet<String>,
    details: Map<String, Value>,
}

impl Group {
    fn new() -> Self {
        Self::default()
    }

    fn miss(&mut self, message: impl Into<String>) {
        self.missing.insert(message.into());
    }

    fn bad(&mut self, message: impl Into<String>) {
        self.mismatches.insert(message.into());
    }

    fn set(&mut self, key: &str, value: Value) {
        self.details.insert(key.to_string(), value);
    }

    fn ok(&self) -> bool {
        self.missing.is_empty() && self.mismatches.is_empty()
    }

    fn to_json(&self) -> Value {
        let mut out = Map::new();
        out.insert("ok".to_string(), json!(self.ok()));
        out.insert(
            "missing".to_string(),
            json!(self.missing.iter().cloned().collect::<Vec<_>>()),
        );
        out.insert(
            "mismatches".to_string(),
            json!(self.mismatches.iter().cloned().collect::<Vec<_>>()),
        );
        for (key, value) in &self.details {
            out.insert(key.clone(), value.clone());
        }
        Value::Object(out)
    }
}

fn field<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
    path: &str,
    g: &mut Group,
) -> Option<&'a Value> {
    match obj.get(key) {
        Some(value) => Some(value),
        None => {
            g.miss(format!("{path}.{key}: missing"));
            None
        }
    }
}

fn str_field<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
    path: &str,
    g: &mut Group,
) -> Option<&'a str> {
    let value = field(obj, key, path, g)?;
    match value.as_str() {
        Some(text) => Some(text),
        None => {
            g.bad(format!(
                "{path}.{key}: expected string, got {}",
                kind(value)
            ));
            None
        }
    }
}

fn u64_field(obj: &Map<String, Value>, key: &str, path: &str, g: &mut Group) -> Option<u64> {
    let value = field(obj, key, path, g)?;
    match value.as_u64() {
        Some(number) => Some(number),
        None => {
            g.bad(format!(
                "{path}.{key}: expected nonnegative integer, got {}",
                kind(value)
            ));
            None
        }
    }
}

fn f64_field(obj: &Map<String, Value>, key: &str, path: &str, g: &mut Group) -> Option<f64> {
    let value = field(obj, key, path, g)?;
    match value.as_f64() {
        Some(number) if number.is_finite() => Some(number),
        Some(_) => {
            g.bad(format!("{path}.{key}: expected finite number"));
            None
        }
        None => {
            g.bad(format!(
                "{path}.{key}: expected number, got {}",
                kind(value)
            ));
            None
        }
    }
}

fn bool_field(obj: &Map<String, Value>, key: &str, path: &str, g: &mut Group) -> Option<bool> {
    let value = field(obj, key, path, g)?;
    match value.as_bool() {
        Some(flag) => Some(flag),
        None => {
            g.bad(format!(
                "{path}.{key}: expected boolean, got {}",
                kind(value)
            ));
            None
        }
    }
}

fn arr_field<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
    path: &str,
    g: &mut Group,
) -> Option<&'a Vec<Value>> {
    let value = field(obj, key, path, g)?;
    match value.as_array() {
        Some(array) => Some(array),
        None => {
            g.bad(format!("{path}.{key}: expected array, got {}", kind(value)));
            None
        }
    }
}

fn obj_field<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
    path: &str,
    g: &mut Group,
) -> Option<&'a Map<String, Value>> {
    let value = field(obj, key, path, g)?;
    match value.as_object() {
        Some(map) => Some(map),
        None => {
            g.bad(format!(
                "{path}.{key}: expected object, got {}",
                kind(value)
            ));
            None
        }
    }
}

fn val_u64(v: &Value, label: &str, g: &mut Group) -> Option<u64> {
    match v.as_u64() {
        Some(number) => Some(number),
        None => {
            g.bad(format!(
                "{label}: expected nonnegative integer, got {}",
                kind(v)
            ));
            None
        }
    }
}

fn val_f64(v: &Value, label: &str, g: &mut Group) -> Option<f64> {
    match v.as_f64() {
        Some(number) if number.is_finite() => Some(number),
        Some(_) => {
            g.bad(format!("{label}: expected finite number"));
            None
        }
        None => {
            g.bad(format!("{label}: expected number, got {}", kind(v)));
            None
        }
    }
}

fn val_bool(v: &Value, label: &str, g: &mut Group) -> Option<bool> {
    match v.as_bool() {
        Some(flag) => Some(flag),
        None => {
            g.bad(format!("{label}: expected boolean, got {}", kind(v)));
            None
        }
    }
}

fn val_str<'a>(v: &'a Value, label: &str, g: &mut Group) -> Option<&'a str> {
    match v.as_str() {
        Some(text) => Some(text),
        None => {
            g.bad(format!("{label}: expected string, got {}", kind(v)));
            None
        }
    }
}

fn val_timestamp(v: &Value, label: &str, g: &mut Group) -> Option<(String, i64)> {
    let text = val_str(v, label, g)?;
    match parse_utc_ms(text) {
        Some(ms) => Some((text.to_string(), ms)),
        None => {
            g.bad(format!(
                "{label}: invalid UTC timestamp {}",
                short_str(text)
            ));
            None
        }
    }
}

fn check_u64_value(g: &mut Group, label: &str, actual: Option<u64>, expected: u64) {
    if let Some(got) = actual {
        if got != expected {
            g.bad(format!("{label}: expected {expected}, got {got}"));
        }
    }
}

#[allow(dead_code)]
fn check_f64_value(g: &mut Group, label: &str, actual: Option<f64>, expected: f64, tolerance: f64) {
    if let Some(got) = actual {
        if (got - expected).abs() > tolerance {
            g.bad(format!("{label}: expected {expected}, got {got}"));
        }
    }
}

fn check_bool_value(g: &mut Group, label: &str, actual: Option<bool>, expected: bool) {
    if let Some(got) = actual {
        if got != expected {
            g.bad(format!("{label}: expected {expected}, got {got}"));
        }
    }
}

fn check_str_value(g: &mut Group, label: &str, actual: Option<&str>, expected: &str) {
    if let Some(got) = actual {
        if got != expected {
            g.bad(format!(
                "{label}: expected {}, got {}",
                short_str(expected),
                short_str(got)
            ));
        }
    }
}

#[allow(dead_code)]
fn check_str_array_value(
    g: &mut Group,
    label: &str,
    actual: Option<&Vec<Value>>,
    expected: &[&str],
) {
    let Some(array) = actual else {
        return;
    };
    let mut got = Vec::new();
    let mut type_ok = true;
    for item in array {
        match item.as_str() {
            Some(text) => got.push(text.to_string()),
            None => {
                g.bad(format!(
                    "{label}: expected string array, got element {}",
                    kind(item)
                ));
                type_ok = false;
                break;
            }
        }
    }
    if type_ok {
        let expected_vec: Vec<String> = expected.iter().map(|s| s.to_string()).collect();
        if got != expected_vec {
            g.bad(format!(
                "{label}: expected {}, got {}",
                json!(expected_vec),
                json!(got)
            ));
        }
    }
}

fn compare_array_exact(g: &mut Group, label: &str, actual: Option<&Value>, expected: &Value) {
    let Some(actual) = actual else {
        return;
    };
    let Some(actual_array) = actual.as_array() else {
        g.bad(format!("{label}: expected array, got {}", kind(actual)));
        return;
    };
    let Some(expected_array) = expected.as_array() else {
        return;
    };
    if actual_array.len() != expected_array.len() {
        g.bad(format!(
            "{label}: expected {} entries, got {}",
            expected_array.len(),
            actual_array.len()
        ));
        return;
    }
    for (index, (want, got)) in expected_array.iter().zip(actual_array.iter()).enumerate() {
        if want != got {
            g.bad(format!(
                "{label}[{index}]: expected {}, got {}",
                short_value(want),
                short_value(got)
            ));
            break;
        }
    }
}

fn parse_utc_ms(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    if bytes.len() < 20 {
        return None;
    }
    if bytes[4] != b'-' || bytes[7] != b'-' || bytes[13] != b':' || bytes[16] != b':' {
        return None;
    }
    if bytes[10] != b'T' && bytes[10] != b't' && bytes[10] != b' ' {
        return None;
    }
    let year: i64 = std::str::from_utf8(&bytes[0..4]).ok()?.parse().ok()?;
    let month: u32 = std::str::from_utf8(&bytes[5..7]).ok()?.parse().ok()?;
    let day: u32 = std::str::from_utf8(&bytes[8..10]).ok()?.parse().ok()?;
    let hour: u32 = std::str::from_utf8(&bytes[11..13]).ok()?.parse().ok()?;
    let minute: u32 = std::str::from_utf8(&bytes[14..16]).ok()?.parse().ok()?;
    let second: u32 = std::str::from_utf8(&bytes[17..19]).ok()?.parse().ok()?;
    if !(1..=12).contains(&month)
        || day == 0
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let mut millis: i64 = 0;
    let mut index = 19usize;
    if index < bytes.len() && bytes[index] == b'.' {
        index += 1;
        let start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        let frac = &bytes[start..index];
        if frac.is_empty() || frac.len() > 9 {
            return None;
        }
        let mut padded = [b'0'; 3];
        for (slot, digit) in padded.iter_mut().zip(frac.iter()) {
            *slot = *digit;
        }
        millis = std::str::from_utf8(&padded).ok()?.parse().ok()?;
        // If more than three fractional digits were present, require the
        // sub-millisecond remainder to be digits only (already checked).
    }
    if index >= bytes.len() || bytes[index] != b'Z' || index + 1 != bytes.len() {
        return None;
    }
    let days = days_from_civil(year, month, day);
    Some(
        days * 86_400_000
            + hour as i64 * 3_600_000
            + minute as i64 * 60_000
            + second as i64 * 1_000
            + millis,
    )
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[derive(Clone)]
struct Row {
    turn: u64,
    sample_ts_ms: i64,
    sample_ts: String,
    turn_elapsed_s: f64,
    elapsed_s: f64,
    request_marker: String,
    request_marker_in_body: bool,
    new_requests: u64,
    aux_requests_this_turn: u64,
    extra_requests_this_turn: u64,
    request_bytes: u64,
    request_ts_ms: i64,
    request_ts: String,
    response_marker: String,
    response_bytes: u64,
    response_ts_ms: i64,
    response_ts: String,
    server_response_count: u64,
    visible_marker: String,
    visible_ok: bool,
    pss_kib: u64,
    pss_anon_kib: u64,
    pss_file_kib: u64,
    rss_kib: u64,
    processes: u64,
}

fn parse_rows(root: &Map<String, Value>, g: &mut Group) -> Option<Vec<Row>> {
    if let Some(value) = field(root, "row_fields", "report", g) {
        match value.as_array() {
            Some(array) => {
                let mut got = Vec::new();
                let mut ok = true;
                for item in array {
                    match item.as_str() {
                        Some(text) => got.push(text.to_string()),
                        None => ok = false,
                    }
                }
                let expected: Vec<String> = ROW_FIELDS.iter().map(|s| s.to_string()).collect();
                if !ok || got != expected {
                    g.bad(format!(
                        "report.row_fields: expected {}, got {}",
                        json!(expected),
                        short_value(value)
                    ));
                }
            }
            None => g.bad(format!(
                "report.row_fields: expected array, got {}",
                kind(value)
            )),
        }
    }

    let rows_value = field(root, "rows", "report", g)?;
    let rows_array = match rows_value.as_array() {
        Some(array) => array,
        None => {
            g.bad(format!(
                "report.rows: expected array, got {}",
                kind(rows_value)
            ));
            return None;
        }
    };
    if rows_array.len() != EXPECTED_TURNS {
        g.bad(format!(
            "report.rows: expected {EXPECTED_TURNS} rows, got {}",
            rows_array.len()
        ));
    }

    let mut rows = Vec::new();
    let mut types_ok = true;
    for (index, row_value) in rows_array.iter().enumerate() {
        let path = format!("report.rows[{index}]");
        let Some(values) = row_value.as_array() else {
            g.bad(format!("{path}: expected array, got {}", kind(row_value)));
            types_ok = false;
            continue;
        };
        if values.len() != ROW_FIELDS.len() {
            g.bad(format!(
                "{path}: expected {} fields, got {}",
                ROW_FIELDS.len(),
                values.len()
            ));
            types_ok = false;
            continue;
        }
        let turn = val_u64(&values[0], &format!("{path}[0] turn"), g);
        let sample = val_timestamp(&values[1], &format!("{path}[1] sample_timestamp_utc"), g);
        let turn_elapsed_s = val_f64(&values[2], &format!("{path}[2] turn_elapsed_s"), g);
        let elapsed_s = val_f64(&values[3], &format!("{path}[3] elapsed_s"), g);
        let request_marker =
            val_str(&values[4], &format!("{path}[4] request_marker"), g).map(str::to_string);
        let request_marker_in_body =
            val_bool(&values[5], &format!("{path}[5] request_marker_in_body"), g);
        let new_requests = val_u64(&values[6], &format!("{path}[6] new_requests"), g);
        let aux_requests_this_turn =
            val_u64(&values[7], &format!("{path}[7] aux_requests_this_turn"), g);
        let extra_requests_this_turn = val_u64(
            &values[8],
            &format!("{path}[8] extra_requests_this_turn"),
            g,
        );
        let request_bytes = val_u64(&values[9], &format!("{path}[9] request_bytes"), g);
        let request_ts =
            val_timestamp(&values[10], &format!("{path}[10] request_timestamp_utc"), g);
        let response_marker =
            val_str(&values[11], &format!("{path}[11] response_marker"), g).map(str::to_string);
        let response_bytes = val_u64(&values[12], &format!("{path}[12] response_bytes"), g);
        let response_ts = val_timestamp(
            &values[13],
            &format!("{path}[13] response_timestamp_utc"),
            g,
        );
        let server_response_count =
            val_u64(&values[14], &format!("{path}[14] server_response_count"), g);
        let visible_marker =
            val_str(&values[15], &format!("{path}[15] visible_marker"), g).map(str::to_string);
        let visible_ok = val_bool(&values[16], &format!("{path}[16] visible_ok"), g);
        let pss_kib = val_u64(&values[17], &format!("{path}[17] pss_kib"), g);
        let pss_anon_kib = val_u64(&values[18], &format!("{path}[18] pss_anon_kib"), g);
        let pss_file_kib = val_u64(&values[19], &format!("{path}[19] pss_file_kib"), g);
        let rss_kib = val_u64(&values[20], &format!("{path}[20] rss_kib"), g);
        let processes = val_u64(&values[21], &format!("{path}[21] processes"), g);

        let complete = turn.is_some()
            && sample.is_some()
            && turn_elapsed_s.is_some()
            && elapsed_s.is_some()
            && request_marker.is_some()
            && request_marker_in_body.is_some()
            && new_requests.is_some()
            && aux_requests_this_turn.is_some()
            && extra_requests_this_turn.is_some()
            && request_bytes.is_some()
            && request_ts.is_some()
            && response_marker.is_some()
            && response_bytes.is_some()
            && response_ts.is_some()
            && server_response_count.is_some()
            && visible_marker.is_some()
            && visible_ok.is_some()
            && pss_kib.is_some()
            && pss_anon_kib.is_some()
            && pss_file_kib.is_some()
            && rss_kib.is_some()
            && processes.is_some();
        if !complete {
            types_ok = false;
            continue;
        }
        let (sample_ts, sample_ts_ms) = sample.unwrap();
        let (request_ts, request_ts_ms) = request_ts.unwrap();
        let (response_ts, response_ts_ms) = response_ts.unwrap();
        rows.push(Row {
            turn: turn.unwrap(),
            sample_ts_ms,
            sample_ts,
            turn_elapsed_s: turn_elapsed_s.unwrap(),
            elapsed_s: elapsed_s.unwrap(),
            request_marker: request_marker.unwrap(),
            request_marker_in_body: request_marker_in_body.unwrap(),
            new_requests: new_requests.unwrap(),
            aux_requests_this_turn: aux_requests_this_turn.unwrap(),
            extra_requests_this_turn: extra_requests_this_turn.unwrap(),
            request_bytes: request_bytes.unwrap(),
            request_ts_ms,
            request_ts,
            response_marker: response_marker.unwrap(),
            response_bytes: response_bytes.unwrap(),
            response_ts_ms,
            response_ts,
            server_response_count: server_response_count.unwrap(),
            visible_marker: visible_marker.unwrap(),
            visible_ok: visible_ok.unwrap(),
            pss_kib: pss_kib.unwrap(),
            pss_anon_kib: pss_anon_kib.unwrap(),
            pss_file_kib: pss_file_kib.unwrap(),
            rss_kib: rss_kib.unwrap(),
            processes: processes.unwrap(),
        });
    }

    if !types_ok || rows.len() != EXPECTED_TURNS {
        return None;
    }

    let mut prev_sample_ms = 0i64;
    let mut prev_elapsed = 0.0f64;
    for (index, row) in rows.iter().enumerate() {
        let path = format!("report.rows[{index}]");
        if row.turn != index as u64 {
            g.bad(format!(
                "{path}[0] turn: expected {index}, got {}",
                row.turn
            ));
        }
        if !row.turn_elapsed_s.is_finite() || row.turn_elapsed_s <= 0.0 {
            g.bad(format!(
                "{path}[2] turn_elapsed_s: expected positive, got {}",
                row.turn_elapsed_s
            ));
        }
        if !row.elapsed_s.is_finite() || row.elapsed_s <= 0.0 {
            g.bad(format!(
                "{path}[3] elapsed_s: expected positive, got {}",
                row.elapsed_s
            ));
        }
        if row.turn_elapsed_s > row.elapsed_s + 0.001 {
            g.bad(format!(
                "{path}[2] turn_elapsed_s {} exceeds cumulative elapsed_s {}",
                row.turn_elapsed_s, row.elapsed_s
            ));
        }
        if index > 0 {
            let inter_sample_s = (row.sample_ts_ms - prev_sample_ms) as f64 / 1000.0;
            if row.turn_elapsed_s > inter_sample_s + 0.02 {
                g.bad(format!(
                    "{path}[2] turn_elapsed_s {} exceeds interval since previous sample {:.3}s",
                    row.turn_elapsed_s, inter_sample_s
                ));
            }
            if row.sample_ts_ms <= prev_sample_ms {
                g.bad(format!(
                    "{path}[1] sample_timestamp_utc: expected strictly increasing"
                ));
            }
            if row.elapsed_s <= prev_elapsed {
                g.bad(format!(
                    "{path}[3] elapsed_s: expected strictly increasing, got {} after {}",
                    row.elapsed_s, prev_elapsed
                ));
            }
            let ts_delta = (row.sample_ts_ms - prev_sample_ms) as f64 / 1000.0;
            let elapsed_delta = row.elapsed_s - prev_elapsed;
            if (ts_delta - elapsed_delta).abs() > 0.02 {
                g.bad(format!(
                    "{path}[3] elapsed_s: inconsistent with sample timestamps (delta {:.3}s vs {:.3}s)",
                    elapsed_delta, ts_delta
                ));
            }
        }
        if row.request_ts_ms > row.response_ts_ms {
            g.bad(format!(
                "{path}: request_timestamp_utc is after response_timestamp_utc"
            ));
        }
        if row.response_ts_ms > row.sample_ts_ms {
            g.bad(format!(
                "{path}: response_timestamp_utc is after sample_timestamp_utc"
            ));
        }
        if row.request_bytes == 0 {
            g.bad(format!("{path}[9] request_bytes: expected positive"));
        }
        if row.response_bytes == 0 {
            g.bad(format!("{path}[12] response_bytes: expected positive"));
        }
        if row.pss_kib == 0 || row.rss_kib == 0 || row.processes == 0 {
            g.bad(format!(
                "{path}: expected positive sampled PSS, RSS and process count"
            ));
        }
        if row.pss_kib != row.pss_anon_kib.saturating_add(row.pss_file_kib) {
            g.bad(format!(
                "{path}: pss_kib {} != pss_anon_kib {} + pss_file_kib {}",
                row.pss_kib, row.pss_anon_kib, row.pss_file_kib
            ));
        }
        if row.rss_kib < row.pss_kib {
            g.bad(format!(
                "{path}: rss_kib {} < pss_kib {}",
                row.rss_kib, row.pss_kib
            ));
        }
        if row.aux_requests_this_turn != 0 {
            g.bad(format!(
                "{path}[7] aux_requests_this_turn: expected 0 in sustained messages-only shape, got {}",
                row.aux_requests_this_turn
            ));
        }
        prev_sample_ms = row.sample_ts_ms;
        prev_elapsed = row.elapsed_s;
    }

    g.set("row_count", json!(rows.len()));
    g.set("first_sample_elapsed_s", json!(rows[0].elapsed_s));
    g.set(
        "last_sample_elapsed_s",
        json!(rows[rows.len() - 1].elapsed_s),
    );
    Some(rows)
}

#[allow(dead_code)]
struct MarkerSummary {
    observed: Option<usize>,
    missing: Vec<String>,
    request_markers_ok: Option<bool>,
    response_markers_ok: Option<bool>,
    visible_ok: Option<bool>,
}

fn validate_markers(
    root: &Map<String, Value>,
    rows: Option<&[Row]>,
    g: &mut Group,
) -> MarkerSummary {
    let mut observed = None;
    let mut missing_markers = Vec::new();
    let mut all_request = None;
    let mut all_response = None;
    let mut all_visible = None;

    if let Some(rows) = rows {
        let mut observed_count = 0usize;
        let mut request_ok = true;
        let mut response_ok = true;
        let mut visible_ok_all = true;
        for (index, row) in rows.iter().enumerate() {
            let expected_request = format!("CTXMARK_{index:04}");
            let expected_end = format!("ENDREPLY{index:04}");
            if row.request_marker != expected_request {
                request_ok = false;
                g.bad(format!(
                    "markers: row {index} request_marker expected {:?}, got {}",
                    expected_request,
                    short_str(&row.request_marker)
                ));
            }
            if row.response_marker != expected_end {
                response_ok = false;
                g.bad(format!(
                    "markers: row {index} response_marker expected {:?}, got {}",
                    expected_end,
                    short_str(&row.response_marker)
                ));
            }
            if row.visible_marker != expected_end {
                visible_ok_all = false;
                g.bad(format!(
                    "markers: row {index} visible_marker expected {:?}, got {}",
                    expected_end,
                    short_str(&row.visible_marker)
                ));
            }
            if !row.request_marker_in_body {
                request_ok = false;
                g.bad(format!(
                    "markers: row {index} request_marker_in_body expected true, got false"
                ));
            }
            if !row.visible_ok {
                visible_ok_all = false;
                g.bad(format!(
                    "markers: row {index} visible_ok expected true, got false"
                ));
            }
            if row.visible_ok && row.visible_marker == expected_end {
                observed_count += 1;
            } else {
                missing_markers.push(expected_end);
            }
        }
        observed = Some(observed_count);
        all_request = Some(request_ok);
        all_response = Some(response_ok);
        all_visible = Some(visible_ok_all);
        g.set("observed_visible_markers", json!(observed_count));
        g.set("expected_visible_markers", json!(EXPECTED_TURNS));
        g.set("missing_markers_recomputed", json!(missing_markers));
        g.set("all_request_markers_ok", json!(request_ok));
        g.set("all_response_markers_ok", json!(response_ok));
        g.set("all_visible_markers_ok", json!(visible_ok_all));
    } else {
        g.miss("markers: rows unavailable to verify marker truth and counts");
        g.set("observed_visible_markers", Value::Null);
        g.set("expected_visible_markers", json!(EXPECTED_TURNS));
    }

    let observed_field = u64_field(root, "observed_output_markers", "report", g);
    if let Some(count) = observed {
        check_u64!(
            g,
            "report.observed_output_markers",
            observed_field,
            count as u64,
        );
        check_bool!(
            g,
            "report.all_visible_markers_seen",
            bool_field(root, "all_visible_markers_seen", "report", g),
            count == EXPECTED_TURNS && missing_markers.is_empty(),
        );
    }
    let checked_field = u64_field(root, "visible_markers_checked", "report", g);
    if let Some(rows) = rows {
        check_u64!(
            g,
            "report.visible_markers_checked",
            checked_field,
            rows.len() as u64,
        );
    }
    check_bool!(
        g,
        "report.request_markers_in_provider_bodies",
        bool_field(root, "request_markers_in_provider_bodies", "report", g),
        true,
    );
    check_bool!(
        g,
        "report.response_markers_in_server_responses",
        bool_field(root, "response_markers_in_server_responses", "report", g),
        true,
    );
    check_bool!(
        g,
        "report.visible_marker_checks_ok",
        bool_field(root, "visible_marker_checks_ok", "report", g),
        true,
    );
    let missing_field = u64_field(root, "missing_marker_count", "report", g);
    check_u64!(g, "report.missing_marker_count", missing_field, 0);
    let missing_list = arr_field(root, "missing_markers", "report", g);
    if let Some(list) = missing_list {
        if !list.is_empty() {
            g.bad(format!(
                "report.missing_markers: expected empty, got {}",
                short_value(&Value::Array(list.clone()))
            ));
        }
    }
    let after_compaction = arr_field(root, "missing_markers_after_compaction", "report", g);
    if let Some(list) = after_compaction {
        if !list.is_empty() {
            g.bad(format!(
                "report.missing_markers_after_compaction: expected empty, got {}",
                short_value(&Value::Array(list.clone()))
            ));
        }
    }
    if let Some(all_request) = all_request {
        check_bool!(g, "derived request marker truth", Some(all_request), true,);
    }
    if let Some(all_response) = all_response {
        check_bool!(g, "derived response marker truth", Some(all_response), true);
    }
    if let Some(all_visible) = all_visible {
        check_bool!(g, "derived visible marker truth", Some(all_visible), true);
    }

    MarkerSummary {
        observed,
        missing: missing_markers,
        request_markers_ok: all_request,
        response_markers_ok: all_response,
        visible_ok: all_visible,
    }
}

#[derive(Clone)]
struct TimelineEntry {
    request_index: u64,
    ts_ms: i64,
    timestamp_utc: String,
    kind: String,
    path: String,
    request_marker: String,
    last_turn: u64,
    request_bytes: u64,
    response_marker: String,
    response_bytes: u64,
    response_generated: bool,
    response_delivered: bool,
    response_finished_ms: i64,
    response_finished_utc: String,
    response_duration_s: f64,
    error_null: bool,
}

#[derive(Clone)]
struct ExtraInfo {
    turn: u64,
    entry: TimelineEntry,
}

#[allow(dead_code)]
struct TimelineData {
    entries: Vec<TimelineEntry>,
    extras: Vec<ExtraInfo>,
    messages_count: u64,
    count_tokens_count: u64,
    other_count: u64,
    delivered_count: u64,
    generated_count: u64,
    completion_count: u64,
    matched_completion_count: u64,
    undelivered_request_indices: Vec<u64>,
    missing_completion_turns: Vec<u64>,
}

fn parse_timeline(
    root: &Map<String, Value>,
    rows: Option<&[Row]>,
    g: &mut Group,
) -> Option<TimelineData> {
    let value = field(root, "provider_request_timeline", "report", g)?;
    let array = match value.as_array() {
        Some(array) => array,
        None => {
            g.bad(format!(
                "report.provider_request_timeline: expected array, got {}",
                kind(value)
            ));
            return None;
        }
    };

    let mut entries = Vec::new();
    let mut types_ok = true;
    for (index, item) in array.iter().enumerate() {
        let path = format!("report.provider_request_timeline[{index}]");
        let Some(obj) = item.as_object() else {
            g.bad(format!("{path}: expected object, got {}", kind(item)));
            types_ok = false;
            continue;
        };
        let request_index = u64_field(obj, "request_index", &path, g);
        let timestamp = str_field(obj, "timestamp_utc", &path, g).map(str::to_string);
        let ts_ms = timestamp.as_deref().and_then(|s| {
            parse_utc_ms(s).or_else(|| {
                g.bad(format!("{path}.timestamp_utc: invalid UTC timestamp"));
                None
            })
        });
        let kind_value = str_field(obj, "kind", &path, g).map(str::to_string);
        let entry_path = str_field(obj, "path", &path, g).map(str::to_string);
        let request_marker = str_field(obj, "request_marker", &path, g).map(str::to_string);
        let last_turn = u64_field(obj, "last_turn", &path, g);
        let request_bytes = u64_field(obj, "request_bytes", &path, g);
        let response_marker = str_field(obj, "response_marker", &path, g).map(str::to_string);
        let response_bytes = u64_field(obj, "response_bytes", &path, g);
        let response_generated = bool_field(obj, "response_generated", &path, g);
        let response_delivered = bool_field(obj, "response_delivered", &path, g);
        let response_finished =
            str_field(obj, "response_finished_utc", &path, g).map(str::to_string);
        let response_finished_ms = response_finished.as_deref().and_then(|s| {
            parse_utc_ms(s).or_else(|| {
                g.bad(format!(
                    "{path}.response_finished_utc: invalid UTC timestamp"
                ));
                None
            })
        });
        let response_duration_s = f64_field(obj, "response_duration_s", &path, g);
        let error_null = match obj.get("error") {
            None => {
                g.miss(format!("{path}.error: missing"));
                false
            }
            Some(Value::Null) => true,
            Some(other) => {
                g.bad(format!(
                    "{path}.error: expected null, got {}",
                    short_value(other)
                ));
                false
            }
        };
        let complete = request_index.is_some()
            && timestamp.is_some()
            && ts_ms.is_some()
            && kind_value.is_some()
            && entry_path.is_some()
            && request_marker.is_some()
            && last_turn.is_some()
            && request_bytes.is_some()
            && response_marker.is_some()
            && response_bytes.is_some()
            && response_generated.is_some()
            && response_delivered.is_some()
            && response_finished.is_some()
            && response_finished_ms.is_some()
            && response_duration_s.is_some();
        if !complete {
            types_ok = false;
            continue;
        }
        entries.push(TimelineEntry {
            request_index: request_index.unwrap(),
            ts_ms: ts_ms.unwrap(),
            timestamp_utc: timestamp.unwrap(),
            kind: kind_value.unwrap(),
            path: entry_path.unwrap(),
            request_marker: request_marker.unwrap(),
            last_turn: last_turn.unwrap(),
            request_bytes: request_bytes.unwrap(),
            response_marker: response_marker.unwrap(),
            response_bytes: response_bytes.unwrap(),
            response_generated: response_generated.unwrap(),
            response_delivered: response_delivered.unwrap(),
            response_finished_ms: response_finished_ms.unwrap(),
            response_finished_utc: response_finished.unwrap(),
            response_duration_s: response_duration_s.unwrap(),
            error_null,
        });
    }

    if !types_ok || entries.len() != array.len() {
        return None;
    }

    let mut messages_count = 0u64;
    let mut count_tokens_count = 0u64;
    let mut other_count = 0u64;
    let mut delivered_count = 0u64;
    let mut generated_count = 0u64;
    let mut undelivered = Vec::new();
    let mut prev_last_turn: Option<u64> = None;

    for (index, entry) in entries.iter().enumerate() {
        let path = format!("report.provider_request_timeline[{index}]");
        if entry.request_index != index as u64 + 1 {
            g.bad(format!(
                "{path}.request_index: expected {}, got {}",
                index + 1,
                entry.request_index
            ));
        }
        match entry.kind.as_str() {
            "messages" => messages_count += 1,
            "count_tokens" => count_tokens_count += 1,
            "other" => other_count += 1,
            _ => {
                other_count += 1;
                g.bad(format!(
                    "{path}.kind: unexpected {}",
                    short_str(&entry.kind)
                ));
            }
        }
        if entry.kind != "messages" {
            g.bad(format!(
                "{path}.kind: expected \"messages\" in sustained 650-turn shape, got {}",
                short_str(&entry.kind)
            ));
        } else {
            if entry.path != "/v1/messages" {
                g.bad(format!(
                    "{path}.path: expected \"/v1/messages\", got {}",
                    short_str(&entry.path)
                ));
            }
            if entry.last_turn >= EXPECTED_TURNS as u64 {
                g.bad(format!(
                    "{path}.last_turn: expected 0..{}, got {}",
                    EXPECTED_TURNS - 1,
                    entry.last_turn
                ));
            }
            if let Some(prev) = prev_last_turn {
                if entry.last_turn < prev {
                    g.bad(format!(
                        "{path}.last_turn: timeline goes backwards from {prev} to {}",
                        entry.last_turn
                    ));
                }
            }
            prev_last_turn = Some(entry.last_turn);
            let expected_request = format!("CTXMARK_{:04}", entry.last_turn);
            let expected_end = format!("ENDREPLY{:04}", entry.last_turn);
            if entry.request_marker != expected_request {
                g.bad(format!(
                    "{path}.request_marker: expected {:?}, got {}",
                    expected_request,
                    short_str(&entry.request_marker)
                ));
            }
            if entry.response_marker != expected_end {
                g.bad(format!(
                    "{path}.response_marker: expected {:?}, got {}",
                    expected_end,
                    short_str(&entry.response_marker)
                ));
            }
        }
        if entry.request_bytes == 0 {
            g.bad(format!("{path}.request_bytes: expected positive"));
        }
        if entry.response_bytes == 0 {
            g.bad(format!("{path}.response_bytes: expected positive"));
        }
        if !entry.response_generated {
            g.bad(format!(
                "{path}.response_generated: expected true, got false"
            ));
        } else {
            generated_count += 1;
        }
        if !entry.response_delivered {
            g.bad(format!(
                "{path}.response_delivered: expected true, got false (request_index {})",
                entry.request_index
            ));
            undelivered.push(entry.request_index);
        } else {
            delivered_count += 1;
        }
        if !entry.error_null {
            // The field parser already recorded the mismatch; keep a stable
            // delivery diagnostic as well.
            if let Some(obj) = array[index].as_object() {
                if obj.get("error").is_some() && !matches!(obj.get("error"), Some(Value::Null)) {
                    g.bad(format!(
                        "{path}.error: expected null for a delivered response"
                    ));
                }
            }
        }
        if entry.response_finished_ms < entry.ts_ms {
            g.bad(format!(
                "{path}: response_finished_utc is before timestamp_utc"
            ));
        }
        if entry.response_duration_s < 0.0 {
            g.bad(format!(
                "{path}.response_duration_s: expected nonnegative, got {}",
                entry.response_duration_s
            ));
        }
        let wall_s = (entry.response_finished_ms - entry.ts_ms) as f64 / 1000.0;
        if (wall_s - entry.response_duration_s).abs() > 0.05 {
            g.bad(format!(
                "{path}: response_duration_s {} disagrees with timestamps ({:.3}s)",
                entry.response_duration_s, wall_s
            ));
        }
    }

    let mut by_turn: BTreeMap<u64, Vec<&TimelineEntry>> = BTreeMap::new();
    for entry in &entries {
        if entry.kind == "messages" {
            by_turn.entry(entry.last_turn).or_default().push(entry);
        }
    }

    let mut extras = Vec::new();
    let mut completions: Vec<TimelineEntry> = Vec::new();
    let mut missing_completion_turns = Vec::new();
    for turn in 0..EXPECTED_TURNS as u64 {
        match by_turn.get(&turn) {
            None => {
                missing_completion_turns.push(turn);
                g.bad(format!(
                    "timeline_delivery: missing provider request/completion for turn {turn}"
                ));
            }
            Some(list) => {
                let completion = list[list.len() - 1];
                completions.push((*completion).clone());
                for extra in &list[..list.len() - 1] {
                    extras.push(ExtraInfo {
                        turn,
                        entry: (*extra).clone(),
                    });
                }
            }
        }
    }
    for (turn, list) in &by_turn {
        if *turn >= EXPECTED_TURNS as u64 && !list.is_empty() {
            // Already recorded by the per-entry last_turn check.
        }
    }
    if !missing_completion_turns.is_empty() {
        g.set("missing_completion_turns", json!(missing_completion_turns));
    }

    let mut matched_completion_count = 0u64;
    if let Some(rows) = rows {
        let mut cumulative_responses = 0u64;
        for (turn, row) in rows.iter().enumerate().take(EXPECTED_TURNS) {
            let Some(list) = by_turn.get(&(turn as u64)) else {
                continue;
            };
            let completion = list[list.len() - 1];
            let extra_count = (list.len() - 1) as u64;
            cumulative_responses += 1 + extra_count;
            if row.extra_requests_this_turn != extra_count {
                g.bad(format!(
                    "timeline_delivery: row {turn} extra_requests_this_turn expected {extra_count}, got {}",
                    row.extra_requests_this_turn
                ));
            }
            if row.new_requests != 1 + extra_count {
                g.bad(format!(
                    "timeline_delivery: row {turn} new_requests expected {}, got {}",
                    1 + extra_count,
                    row.new_requests
                ));
            }
            if row.server_response_count != cumulative_responses {
                g.bad(format!(
                    "timeline_delivery: row {turn} server_response_count expected {cumulative_responses}, got {}",
                    row.server_response_count
                ));
            }
            let mut matches = true;
            if row.request_bytes != completion.request_bytes {
                matches = false;
                g.bad(format!(
                    "timeline_delivery: turn {turn} request_bytes row {} != timeline {}",
                    row.request_bytes, completion.request_bytes
                ));
            }
            if row.response_bytes != completion.response_bytes {
                matches = false;
                g.bad(format!(
                    "timeline_delivery: turn {turn} response_bytes row {} != timeline {}",
                    row.response_bytes, completion.response_bytes
                ));
            }
            if row.request_marker != completion.request_marker {
                matches = false;
                g.bad(format!(
                    "timeline_delivery: turn {turn} request_marker row {} != timeline {}",
                    short_str(&row.request_marker),
                    short_str(&completion.request_marker)
                ));
            }
            if row.response_marker != completion.response_marker {
                matches = false;
                g.bad(format!(
                    "timeline_delivery: turn {turn} response_marker row {} != timeline {}",
                    short_str(&row.response_marker),
                    short_str(&completion.response_marker)
                ));
            }
            if row.request_ts_ms != completion.ts_ms {
                matches = false;
                g.bad(format!(
                    "timeline_delivery: turn {turn} request_timestamp_utc row {} != timeline {}",
                    row.request_ts, completion.timestamp_utc
                ));
            }
            if row.response_ts_ms != completion.response_finished_ms {
                matches = false;
                g.bad(format!(
                    "timeline_delivery: turn {turn} response_timestamp_utc row {} != timeline {}",
                    row.response_ts, completion.response_finished_utc
                ));
            }
            if matches && completion.response_delivered && completion.response_generated {
                matched_completion_count += 1;
            }
        }
    } else {
        g.miss(
            "timeline_delivery: rows unavailable to cross-check timeline completions against rows",
        );
    }

    let entry_count = entries.len();
    g.set("entry_count", json!(entry_count));
    g.set("messages_count", json!(messages_count));
    g.set("count_tokens_count", json!(count_tokens_count));
    g.set("other_count", json!(other_count));
    g.set("delivered_count", json!(delivered_count));
    g.set("generated_count", json!(generated_count));
    g.set(
        "all_entries_delivered",
        json!(delivered_count == entry_count as u64),
    );
    g.set("completion_requests", json!(completions.len()));
    g.set("extra_requests", json!(extras.len()));
    g.set("undelivered_request_indices", json!(undelivered));
    if let Some(rows) = rows {
        g.set("matched_completion_rows", json!(matched_completion_count));
        let _ = rows;
    }

    Some(TimelineData {
        entries,
        extras,
        messages_count,
        count_tokens_count,
        other_count,
        delivered_count,
        generated_count,
        completion_count: completions.len() as u64,
        matched_completion_count,
        undelivered_request_indices: undelivered,
        missing_completion_turns,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DropInfo {
    turn: u64,
    from_turn: u64,
    from_bytes: u64,
    to_bytes: u64,
    drop_bytes: u64,
}

impl DropInfo {
    fn to_value(&self) -> Value {
        json!({
            "turn": self.turn,
            "from_turn": self.from_turn,
            "from_bytes": self.from_bytes,
            "to_bytes": self.to_bytes,
            "drop_bytes": self.drop_bytes,
        })
    }
}

fn compute_drops(rows: &[Row]) -> Vec<DropInfo> {
    let mut drops = Vec::new();
    for index in 1..rows.len() {
        let prev = &rows[index - 1];
        let current = &rows[index];
        if current.request_bytes < prev.request_bytes {
            drops.push(DropInfo {
                turn: current.turn,
                from_turn: prev.turn,
                from_bytes: prev.request_bytes,
                to_bytes: current.request_bytes,
                drop_bytes: prev.request_bytes - current.request_bytes,
            });
        }
    }
    drops
}

struct ClassifiedExtra {
    extra: ExtraInfo,
    drop_at_turn: bool,
    drop_after_turn: bool,
    compaction_associated: bool,
}

fn classify_extras(
    extras: &[ExtraInfo],
    rows: &[Row],
    compaction_observed: bool,
) -> Vec<ClassifiedExtra> {
    let by_turn: BTreeMap<u64, u64> = rows
        .iter()
        .map(|row| (row.turn, row.request_bytes))
        .collect();
    let last_turn = by_turn.keys().next_back().copied();
    let mut classified = Vec::new();
    for extra in extras {
        let turn = extra.turn;
        let current = by_turn.get(&turn).copied();
        let previous = turn.checked_sub(1).and_then(|t| by_turn.get(&t).copied());
        let following = by_turn.get(&(turn + 1)).copied();
        let drop_at_turn = match (current, previous) {
            (Some(cur), Some(prev)) => cur < prev,
            _ => false,
        };
        let drop_after_turn = match (current, following) {
            (Some(cur), Some(next)) => next < cur,
            _ => false,
        };
        let final_turn_compaction =
            compaction_observed && last_turn.is_some() && Some(turn) == last_turn;
        let compaction_associated = drop_at_turn || drop_after_turn || final_turn_compaction;
        classified.push(ClassifiedExtra {
            extra: extra.clone(),
            drop_at_turn,
            drop_after_turn,
            compaction_associated,
        });
    }
    classified
}

fn expected_extra_turn_groups(extras: &[ExtraInfo], rows: &[Row]) -> Value {
    let mut grouped: BTreeMap<u64, Vec<&TimelineEntry>> = BTreeMap::new();
    for extra in extras {
        grouped.entry(extra.turn).or_default().push(&extra.entry);
    }
    let mut groups = Vec::new();
    for (turn, list) in grouped {
        let requests: Vec<Value> = list
            .iter()
            .map(|entry| {
                json!({
                    "request_index": entry.request_index,
                    "timestamp_utc": entry.timestamp_utc,
                    "path": entry.path,
                    "kind": entry.kind,
                    "request_marker": entry.request_marker,
                    "last_turn": entry.last_turn,
                    "request_bytes": entry.request_bytes,
                    "response_marker": entry.response_marker,
                    "response_bytes": entry.response_bytes,
                    "response_delivered": entry.response_delivered,
                    "error": Value::Null,
                })
            })
            .collect();
        let sample_timestamp = rows
            .get(turn as usize)
            .map(|row| Value::String(row.sample_ts.clone()))
            .unwrap_or(Value::Null);
        groups.push(json!({
            "turn": turn,
            "extra_count": list.len(),
            "timestamp_utc": sample_timestamp,
            "requests": requests,
        }));
    }
    Value::Array(groups)
}

fn expected_extra_accounting(classified: &[ClassifiedExtra]) -> Value {
    let entries: Vec<Value> = classified
        .iter()
        .map(|item| {
            let entry = &item.extra.entry;
            json!({
                "turn": item.extra.turn,
                "request_index": entry.request_index,
                "timestamp_utc": entry.timestamp_utc,
                "request_marker": entry.request_marker,
                "last_turn": entry.last_turn,
                "request_bytes": entry.request_bytes,
                "response_marker": entry.response_marker,
                "response_bytes": entry.response_bytes,
                "response_delivered": entry.response_delivered,
                "drop_at_turn": item.drop_at_turn,
                "drop_after_turn": item.drop_after_turn,
                "compaction_associated": item.compaction_associated,
            })
        })
        .collect();
    Value::Array(entries)
}

struct CompactionSummary {
    event_counts: Option<BTreeMap<String, u64>>,
    drops: Option<Vec<DropInfo>>,
    extra_count: Option<u64>,
    associated_extra_count: Option<u64>,
    unaccounted_extra_count: Option<u64>,
}

fn validate_compaction(
    root: &Map<String, Value>,
    rows: Option<&[Row]>,
    timeline: Option<&TimelineData>,
    g: &mut Group,
) -> CompactionSummary {
    let mut summary = CompactionSummary {
        event_counts: None,
        drops: rows.map(compute_drops),
        extra_count: None,
        associated_extra_count: None,
        unaccounted_extra_count: None,
    };

    let Some(compaction) = obj_field(root, "compaction", "report", g) else {
        g.miss("compaction_and_truncations: report.compaction unavailable");
        return summary;
    };
    let path = "report.compaction";

    if let Some(ec_value) = field(compaction, "event_counts", path, g) {
        match ec_value.as_object() {
            Some(ec_obj) => {
                let mut counts = BTreeMap::new();
                let mut counts_ok = true;
                for (key, value) in ec_obj {
                    match value.as_u64() {
                        Some(number) => {
                            counts.insert(key.clone(), number);
                        }
                        None => {
                            g.bad(format!(
                                "{path}.event_counts.{key}: expected nonnegative integer, got {}",
                                kind(value)
                            ));
                            counts_ok = false;
                        }
                    }
                }
                if counts_ok {
                    let start = counts.get("session.compaction_start").copied();
                    let complete = counts.get("session.compaction_complete").copied();
                    let truncation = counts.get("session.truncation").copied();
                    match start {
                        Some(1) => {}
                        Some(other) => g.bad(format!(
                            "{path}.event_counts.session.compaction_start: expected {EXPECTED_COMPACTION_START_EVENTS}, got {other}"
                        )),
                        None => g.miss(format!(
                            "{path}.event_counts.session.compaction_start: missing"
                        )),
                    }
                    match complete {
                        Some(1) => {}
                        Some(other) => g.bad(format!(
                            "{path}.event_counts.session.compaction_complete: expected {EXPECTED_COMPACTION_COMPLETE_EVENTS}, got {other}"
                        )),
                        None => g.miss(format!(
                            "{path}.event_counts.session.compaction_complete: missing"
                        )),
                    }
                    match truncation {
                        Some(513) => {}
                        Some(other) => g.bad(format!(
                            "{path}.event_counts.session.truncation: expected {EXPECTED_TRUNCATION_EVENTS}, got {other}"
                        )),
                        None => g.miss(format!(
                            "{path}.event_counts.session.truncation: missing"
                        )),
                    }
                    let compaction_total: u64 = counts
                        .iter()
                        .filter(|(key, _)| key.to_lowercase().contains("compaction"))
                        .map(|(_, value)| *value)
                        .sum();
                    let truncation_total: u64 = counts
                        .iter()
                        .filter(|(key, _)| key.to_lowercase().contains("truncat"))
                        .map(|(_, value)| *value)
                        .sum();
                    let other_total: u64 = counts
                        .iter()
                        .filter(|(key, _)| {
                            let low = key.to_lowercase();
                            !low.contains("compaction") && !low.contains("truncat")
                        })
                        .map(|(_, value)| *value)
                        .sum();
                    let all_total = compaction_total + truncation_total + other_total;
                    g.set("recomputed_event_counts", json!(counts));
                    g.set(
                        "recomputed_compaction_session_events",
                        json!(compaction_total),
                    );
                    g.set("recomputed_truncation_events", json!(truncation_total));
                    g.set("recomputed_all_session_events", json!(all_total));

                    check_u64!(
                        g,
                        &format!("{path}.events"),
                        u64_field(compaction, "events", path, g),
                        compaction_total,
                    );
                    check_u64!(
                        g,
                        &format!("{path}.compaction_event_count"),
                        u64_field(compaction, "compaction_event_count", path, g),
                        compaction_total,
                    );
                    check_u64!(
                        g,
                        &format!("{path}.compaction_start_count"),
                        u64_field(compaction, "compaction_start_count", path, g),
                        EXPECTED_COMPACTION_START_EVENTS,
                    );
                    check_u64!(
                        g,
                        &format!("{path}.compaction_complete_count"),
                        u64_field(compaction, "compaction_complete_count", path, g),
                        EXPECTED_COMPACTION_COMPLETE_EVENTS,
                    );
                    check_u64!(
                        g,
                        &format!("{path}.compaction_start_complete_event_count"),
                        u64_field(compaction, "compaction_start_complete_event_count", path, g,),
                        EXPECTED_COMPACTION_SESSION_EVENTS,
                    );
                    check_u64!(
                        g,
                        &format!("{path}.truncation_event_count"),
                        u64_field(compaction, "truncation_event_count", path, g),
                        EXPECTED_TRUNCATION_EVENTS,
                    );
                    check_u64!(
                        g,
                        &format!("{path}.other_event_count"),
                        u64_field(compaction, "other_event_count", path, g),
                        other_total,
                    );
                    check_u64!(
                        g,
                        &format!("{path}.all_event_count"),
                        u64_field(compaction, "all_event_count", path, g),
                        all_total,
                    );
                    // Migrated reports may retain this duplicate of all_event_count.
                    if compaction.contains_key("legacy_lumped_event_count") {
                        check_u64!(
                            g,
                            &format!("{path}.legacy_lumped_event_count"),
                            u64_field(compaction, "legacy_lumped_event_count", path, g),
                            all_total,
                        );
                    }
                    if let Some(event_types) = arr_field(compaction, "event_types", path, g) {
                        let mut types = Vec::new();
                        let mut types_ok = true;
                        for item in event_types {
                            match item.as_str() {
                                Some(text) => types.push(text.to_string()),
                                None => {
                                    g.bad(format!(
                                        "{path}.event_types: expected strings, got element {}",
                                        kind(item)
                                    ));
                                    types_ok = false;
                                }
                            }
                        }
                        if types_ok {
                            let expected_types: Vec<String> = counts.keys().cloned().collect();
                            let mut got_sorted = types.clone();
                            got_sorted.sort();
                            if got_sorted != types
                                || types.len() != types.iter().collect::<BTreeSet<_>>().len()
                            {
                                g.bad(format!(
                                    "{path}.event_types: expected sorted unique keys {}, got {}",
                                    json!(expected_types),
                                    json!(types)
                                ));
                            } else if types != expected_types {
                                g.bad(format!(
                                    "{path}.event_types: expected {}, got {}",
                                    json!(expected_types),
                                    json!(types)
                                ));
                            }
                        }
                    }
                    summary.event_counts = Some(counts);
                }
            }
            None => g.bad(format!(
                "{path}.event_counts: expected object, got {}",
                kind(ec_value)
            )),
        }
    }

    check_bool!(
        g,
        &format!("{path}.detected_events"),
        bool_field(compaction, "detected_events", path, g),
        true,
    );
    check_bool!(
        g,
        &format!("{path}.detected_by_request_bytes_drop"),
        bool_field(compaction, "detected_by_request_bytes_drop", path, g),
        summary
            .drops
            .as_ref()
            .map(|drops| !drops.is_empty())
            .unwrap_or(true),
    );
    check_bool!(
        g,
        &format!("{path}.observed"),
        bool_field(compaction, "observed", path, g),
        true,
    );
    check_u64!(
        g,
        &format!("{path}.max_prompt_tokens_env"),
        u64_field(compaction, "max_prompt_tokens_env", path, g),
        EXPECTED_MAX_PROMPT_TOKENS,
    );
    if let Some(lines) = u64_field(compaction, "log_lines_total", path, g) {
        if lines == 0 {
            g.bad(format!("{path}.log_lines_total: expected positive, got 0"));
        }
    }
    if let Some(non_threshold) = u64_field(compaction, "log_non_threshold_lines", path, g) {
        if let Some(lines) = compaction.get("log_lines_total").and_then(Value::as_u64) {
            if non_threshold > lines {
                g.bad(format!(
                    "{path}.log_non_threshold_lines: {non_threshold} exceeds log_lines_total {lines}"
                ));
            }
        }
    }
    if let Some(warnings) = u64_field(compaction, "log_warning_lines", path, g) {
        if let Some(non_threshold) = compaction
            .get("log_non_threshold_lines")
            .and_then(Value::as_u64)
        {
            if warnings > non_threshold {
                g.bad(format!(
                    "{path}.log_warning_lines: {warnings} exceeds log_non_threshold_lines {non_threshold}"
                ));
            }
        }
    }
    if let Some(scanned) = u64_field(compaction, "session_event_lines_scanned", path, g) {
        if scanned == 0 {
            g.bad(format!(
                "{path}.session_event_lines_scanned: expected positive, got 0"
            ));
        }
    }

    if let Some(rows) = rows {
        let drops = summary.drops.clone().unwrap_or_default();
        let expected_drop_values: Vec<Value> = drops.iter().map(DropInfo::to_value).collect();
        let expected_drop_array = Value::Array(expected_drop_values);
        let actual_drops = compaction.get("request_bytes_drop_events");
        if actual_drops.is_none() {
            g.miss(format!("{path}.request_bytes_drop_events: missing"));
        }
        compare_array_exact(
            g,
            &format!("{path}.request_bytes_drop_events"),
            actual_drops,
            &expected_drop_array,
        );

        if let Some(timeline) = timeline {
            let extra_turns: BTreeSet<u64> =
                timeline.extras.iter().map(|extra| extra.turn).collect();
            let associated_drops: Vec<Value> = drops
                .iter()
                .filter(|drop| {
                    extra_turns.contains(&drop.from_turn) || extra_turns.contains(&drop.turn)
                })
                .map(|drop| {
                    let mut value = drop.to_value();
                    if let Some(obj) = value.as_object_mut() {
                        obj.insert(
                            "associated_with_extra_request_turn".to_string(),
                            json!(true),
                        );
                    }
                    value
                })
                .collect();
            let other_drops: Vec<Value> = drops
                .iter()
                .filter(|drop| {
                    !(extra_turns.contains(&drop.from_turn) || extra_turns.contains(&drop.turn))
                })
                .map(|drop| {
                    let mut value = drop.to_value();
                    if let Some(obj) = value.as_object_mut() {
                        obj.insert(
                            "associated_with_extra_request_turn".to_string(),
                            json!(false),
                        );
                    }
                    value
                })
                .collect();
            if compaction
                .get("compaction_associated_request_bytes_drops")
                .is_none()
            {
                g.miss(format!(
                    "{path}.compaction_associated_request_bytes_drops: missing"
                ));
            }
            compare_array_exact(
                g,
                &format!("{path}.compaction_associated_request_bytes_drops"),
                compaction.get("compaction_associated_request_bytes_drops"),
                &Value::Array(associated_drops),
            );
            if compaction.get("other_request_bytes_drops").is_none() {
                g.miss(format!("{path}.other_request_bytes_drops: missing"));
            }
            compare_array_exact(
                g,
                &format!("{path}.other_request_bytes_drops"),
                compaction.get("other_request_bytes_drops"),
                &Value::Array(other_drops),
            );
            check_u64!(
                g,
                &format!("{path}.other_request_bytes_drop_count"),
                u64_field(compaction, "other_request_bytes_drop_count", path, g),
                drops.len() as u64
                    - drops
                        .iter()
                        .filter(|drop| {
                            extra_turns.contains(&drop.from_turn)
                                || extra_turns.contains(&drop.turn)
                        })
                        .count() as u64,
            );
        } else {
            g.miss(format!(
                "{path}.compaction_associated_request_bytes_drops: provider_request_timeline unavailable"
            ));
        }
        check_u64!(
            g,
            &format!("{path}.first_request_bytes"),
            u64_field(compaction, "first_request_bytes", path, g),
            rows[0].request_bytes,
        );
        check_u64!(
            g,
            &format!("{path}.last_request_bytes"),
            u64_field(compaction, "last_request_bytes", path, g),
            rows[rows.len() - 1].request_bytes,
        );
        let max_drop = drops.iter().map(|d| d.drop_bytes).max().unwrap_or(0);
        check_u64!(
            g,
            &format!("{path}.max_request_bytes_drop"),
            u64_field(compaction, "max_request_bytes_drop", path, g),
            max_drop,
        );
        check_bool!(
            g,
            &format!("{path}.request_bytes_monotonic_non_decreasing"),
            bool_field(
                compaction,
                "request_bytes_monotonic_non_decreasing",
                path,
                g
            ),
            drops.is_empty(),
        );
        g.set("request_byte_drop_count", json!(drops.len()));
        g.set(
            "recomputed_request_bytes_drops",
            Value::Array(drops.iter().map(DropInfo::to_value).collect()),
        );
    } else {
        g.miss(
            "compaction_and_truncations: rows unavailable to recompute request_bytes_drop_events",
        );
    }

    if let Some(timeline) = timeline {
        let extra_count = timeline.extras.len() as u64;
        summary.extra_count = Some(extra_count);
        g.set("recomputed_extra_provider_requests", json!(extra_count));
        g.set(
            "recomputed_extra_request_indices",
            json!(timeline
                .extras
                .iter()
                .map(|extra| extra.entry.request_index)
                .collect::<Vec<_>>()),
        );
        check_u64!(
            g,
            "report.extra_provider_request_count",
            u64_field(root, "extra_provider_request_count", "report", g),
            extra_count,
        );
        if extra_count != EXPECTED_EXTRA_COMPACTION_REQUESTS {
            g.bad(format!(
                "recomputed_extra_provider_requests: expected {EXPECTED_EXTRA_COMPACTION_REQUESTS}, got {extra_count}"
            ));
        }
        if let Some(rows) = rows {
            let compaction_observed = summary
                .drops
                .as_ref()
                .map(|drops| !drops.is_empty())
                .unwrap_or(false);
            let classified = classify_extras(&timeline.extras, rows, compaction_observed);
            let associated = classified
                .iter()
                .filter(|item| item.compaction_associated)
                .count() as u64;
            let unaccounted = classified.len() as u64 - associated;
            summary.associated_extra_count = Some(associated);
            summary.unaccounted_extra_count = Some(unaccounted);
            g.set("recomputed_associated_extra_requests", json!(associated));
            g.set("recomputed_unaccounted_extra_requests", json!(unaccounted));
            check_u64!(
                g,
                "report.compaction_extra_request_count",
                u64_field(root, "compaction_extra_request_count", "report", g),
                associated,
            );
            check_u64!(
                g,
                "report.unaccounted_extra_provider_request_count",
                u64_field(
                    root,
                    "unaccounted_extra_provider_request_count",
                    "report",
                    g
                ),
                unaccounted,
            );
            check_u64!(
                g,
                &format!("{path}.compaction_extra_requests"),
                u64_field(compaction, "compaction_extra_requests", path, g),
                associated,
            );
            check_u64!(
                g,
                &format!("{path}.unaccounted_extra_requests"),
                u64_field(compaction, "unaccounted_extra_requests", path, g),
                unaccounted,
            );
            let expected_turns = expected_extra_turn_groups(&timeline.extras, rows);
            if root.get("extra_provider_request_turns").is_none() {
                g.miss("report.extra_provider_request_turns: missing");
            }
            compare_array_exact(
                g,
                "report.extra_provider_request_turns",
                root.get("extra_provider_request_turns"),
                &expected_turns,
            );
            let expected_accounting = expected_extra_accounting(&classified);
            if root.get("extra_provider_request_accounting").is_none() {
                g.miss("report.extra_provider_request_accounting: missing");
            }
            compare_array_exact(
                g,
                "report.extra_provider_request_accounting",
                root.get("extra_provider_request_accounting"),
                &expected_accounting,
            );
        } else {
            g.miss(
                "compaction_and_truncations: rows unavailable to classify extra requests against byte drops",
            );
        }
    } else {
        g.miss(
            "compaction_and_truncations: provider_request_timeline unavailable for extra-request accounting",
        );
    }

    summary
}

struct CountSummary {
    messages_requests: Option<u64>,
    total_http_requests: Option<u64>,
    generated: Option<u64>,
    delivered: Option<u64>,
    extra_requests: Option<u64>,
    completion_requests: Option<u64>,
}

fn validate_counts(
    root: &Map<String, Value>,
    rows: Option<&[Row]>,
    timeline: Option<&TimelineData>,
    markers: &MarkerSummary,
    g: &mut Group,
) -> CountSummary {
    let mut summary = CountSummary {
        messages_requests: None,
        total_http_requests: None,
        generated: None,
        delivered: None,
        extra_requests: None,
        completion_requests: None,
    };

    let counts = match obj_field(root, "counts_distinct", "report", g) {
        Some(obj) => obj,
        None => {
            g.miss("counts_and_accounting: report.counts_distinct unavailable");
            return summary;
        }
    };
    let path = "report.counts_distinct";

    match (rows, timeline) {
        (Some(rows), Some(timeline)) => {
            let extra_count = timeline.extras.len() as u64;
            let messages_requests = timeline.messages_count;
            let total_http = timeline.entries.len() as u64;
            let generated = timeline.generated_count;
            let delivered = timeline.delivered_count;
            let completion_count = rows.len() as u64;
            let matched = timeline.matched_completion_count;
            let observed_markers = markers.observed.unwrap_or(0) as u64;
            let missing_markers_len = markers.missing.len() as u64;
            let all_rows_valid = rows.iter().all(|row| {
                row.request_marker_in_body
                    && row.visible_ok
                    && row.new_requests == 1 + row.extra_requests_this_turn
                    && row.extra_requests_this_turn
                        == timeline
                            .extras
                            .iter()
                            .filter(|extra| extra.turn == row.turn)
                            .count() as u64
            });
            let request_count_ok = all_rows_valid
                && rows.len() == EXPECTED_TURNS
                && messages_requests == rows.len() as u64 + extra_count
                && timeline.missing_completion_turns.is_empty();
            let response_count_ok = timeline.entries.iter().all(|entry| {
                entry.response_generated
                    && entry.response_delivered
                    && entry.error_null
                    && entry.kind == "messages"
            }) && messages_requests == generated
                && generated == delivered
                && matched == rows.len() as u64
                && timeline.missing_completion_turns.is_empty();
            let output_marker_count_ok =
                observed_markers == EXPECTED_TURNS as u64 && missing_markers_len == 0;
            let auxiliary_count = timeline.count_tokens_count;
            let other_count = timeline.other_count;
            let provider_requests_without_output =
                messages_requests.saturating_sub(extra_count + matched);
            let drops_for_classification = compute_drops(rows);
            let classified_for_counts =
                classify_extras(&timeline.extras, rows, !drops_for_classification.is_empty());
            let associated_extra_count = classified_for_counts
                .iter()
                .filter(|item| item.compaction_associated)
                .count() as u64;
            let unaccounted_extra_count =
                classified_for_counts.len() as u64 - associated_extra_count;

            summary.messages_requests = Some(messages_requests);
            summary.total_http_requests = Some(total_http);
            summary.generated = Some(generated);
            summary.delivered = Some(delivered);
            summary.extra_requests = Some(extra_count);
            summary.completion_requests = Some(completion_count);

            check_u64!(
                g,
                &format!("{path}.expected_turn_completion_request_count"),
                u64_field(counts, "expected_turn_completion_request_count", path, g),
                EXPECTED_TURNS as u64,
            );
            check_u64!(
                g,
                &format!("{path}.turn_completion_request_count"),
                u64_field(counts, "turn_completion_request_count", path, g),
                completion_count,
            );
            check_u64!(
                g,
                &format!("{path}.matched_completion_response_count"),
                u64_field(counts, "matched_completion_response_count", path, g),
                matched,
            );
            check_u64!(
                g,
                &format!("{path}.provider_request_count"),
                u64_field(counts, "provider_request_count", path, g),
                messages_requests,
            );
            check_u64!(
                g,
                &format!("{path}.server_response_count"),
                u64_field(counts, "server_response_count", path, g),
                delivered,
            );
            check_u64!(
                g,
                &format!("{path}.server_response_generated_count"),
                u64_field(counts, "server_response_generated_count", path, g),
                generated,
            );
            check_u64!(
                g,
                &format!("{path}.total_http_provider_request_count"),
                u64_field(counts, "total_http_provider_request_count", path, g),
                total_http,
            );
            check_u64!(
                g,
                &format!("{path}.total_http_response_delivered_count"),
                u64_field(counts, "total_http_response_delivered_count", path, g),
                delivered,
            );
            check_u64!(
                g,
                &format!("{path}.auxiliary_count_tokens_request_count"),
                u64_field(counts, "auxiliary_count_tokens_request_count", path, g,),
                auxiliary_count,
            );
            check_u64!(
                g,
                &format!("{path}.other_request_count"),
                u64_field(counts, "other_request_count", path, g),
                other_count,
            );
            check_u64!(
                g,
                &format!("{path}.extra_provider_request_count"),
                u64_field(counts, "extra_provider_request_count", path, g),
                extra_count,
            );
            check_u64!(
                g,
                &format!("{path}.compaction_extra_request_count"),
                u64_field(counts, "compaction_extra_request_count", path, g),
                associated_extra_count,
            );
            check_u64!(
                g,
                &format!("{path}.unaccounted_extra_provider_request_count"),
                u64_field(counts, "unaccounted_extra_provider_request_count", path, g,),
                unaccounted_extra_count,
            );
            check_u64!(
                g,
                &format!("{path}.provider_requests_without_completed_output"),
                u64_field(
                    counts,
                    "provider_requests_without_completed_output",
                    path,
                    g,
                ),
                provider_requests_without_output,
            );
            check_u64!(
                g,
                &format!("{path}.expected_server_response_count"),
                u64_field(counts, "expected_server_response_count", path, g),
                EXPECTED_TURNS as u64,
            );
            check_u64!(
                g,
                &format!("{path}.expected_completion_response_count"),
                u64_field(counts, "expected_completion_response_count", path, g),
                EXPECTED_TURNS as u64,
            );
            check_u64!(
                g,
                &format!("{path}.expected_output_marker_count"),
                u64_field(counts, "expected_output_marker_count", path, g),
                EXPECTED_TURNS as u64,
            );
            check_u64!(
                g,
                &format!("{path}.observed_output_marker_count"),
                u64_field(counts, "observed_output_marker_count", path, g),
                observed_markers,
            );
            check_bool!(
                g,
                &format!("{path}.request_count_ok"),
                bool_field(counts, "request_count_ok", path, g),
                request_count_ok,
            );
            if !request_count_ok {
                g.bad("derived counts_distinct.request_count_ok is false");
            }
            check_bool!(
                g,
                &format!("{path}.response_count_ok"),
                bool_field(counts, "response_count_ok", path, g),
                response_count_ok,
            );
            if !response_count_ok {
                g.bad("derived counts_distinct.response_count_ok is false");
            }
            check_bool!(
                g,
                &format!("{path}.output_marker_count_ok"),
                bool_field(counts, "output_marker_count_ok", path, g),
                output_marker_count_ok,
            );
            if !output_marker_count_ok {
                g.bad("derived counts_distinct.output_marker_count_ok is false");
            }
            check_bool!(
                g,
                &format!("{path}.auxiliary_requests_separate_from_messages"),
                bool_field(counts, "auxiliary_requests_separate_from_messages", path, g,),
                true,
            );

            // request_response_evidence
            if let Some(evidence) = obj_field(root, "request_response_evidence", "report", g) {
                let epath = "report.request_response_evidence";
                check_u64!(
                    g,
                    &format!("{epath}.provider_requests"),
                    u64_field(evidence, "provider_requests", epath, g),
                    messages_requests,
                );
                check_u64!(
                    g,
                    &format!("{epath}.server_responses_generated"),
                    u64_field(evidence, "server_responses_generated", epath, g),
                    generated,
                );
                check_u64!(
                    g,
                    &format!("{epath}.server_responses_delivered"),
                    u64_field(evidence, "server_responses_delivered", epath, g),
                    delivered,
                );
                check_u64!(
                    g,
                    &format!("{epath}.turn_completion_requests"),
                    u64_field(evidence, "turn_completion_requests", epath, g),
                    completion_count,
                );
                check_u64!(
                    g,
                    &format!("{epath}.matched_completion_responses"),
                    u64_field(evidence, "matched_completion_responses", epath, g),
                    matched,
                );
                check_u64!(
                    g,
                    &format!("{epath}.extra_provider_requests"),
                    u64_field(evidence, "extra_provider_requests", epath, g),
                    extra_count,
                );
                check_u64!(
                    g,
                    &format!("{epath}.auxiliary_count_tokens_requests"),
                    u64_field(evidence, "auxiliary_count_tokens_requests", epath, g),
                    auxiliary_count,
                );
                check_u64!(
                    g,
                    &format!("{epath}.visible_output_markers"),
                    u64_field(evidence, "visible_output_markers", epath, g),
                    observed_markers,
                );
                check_bool!(
                    g,
                    &format!("{epath}.requests_have_current_prompt_marker"),
                    bool_field(evidence, "requests_have_current_prompt_marker", epath, g),
                    rows.iter().all(|row| row.request_marker_in_body),
                );
                check_bool!(
                    g,
                    &format!("{epath}.responses_have_current_end_marker"),
                    bool_field(evidence, "responses_have_current_end_marker", epath, g,),
                    response_count_ok,
                );
                check_u64!(
                    g,
                    &format!("{epath}.last_request_bytes"),
                    u64_field(evidence, "last_request_bytes", epath, g),
                    rows[rows.len() - 1].request_bytes,
                );
                check_u64!(
                    g,
                    &format!("{epath}.last_response_bytes"),
                    u64_field(evidence, "last_response_bytes", epath, g),
                    rows[rows.len() - 1].response_bytes,
                );
            }

            if let Some(paths_value) = field(root, "provider_request_paths", "report", g) {
                match paths_value.as_array() {
                    Some(array) => {
                        let mut paths: Vec<String> = array
                            .iter()
                            .filter_map(|item| item.as_str().map(str::to_string))
                            .collect();
                        paths.sort();
                        let mut expected_paths: Vec<String> =
                            timeline.entries.iter().map(|e| e.path.clone()).collect();
                        expected_paths.sort();
                        expected_paths.dedup();
                        if paths != expected_paths {
                            g.bad(format!(
                                "report.provider_request_paths: expected {}, got {}",
                                json!(expected_paths),
                                short_value(paths_value)
                            ));
                        }
                    }
                    None => g.bad(format!(
                        "report.provider_request_paths: expected array, got {}",
                        kind(paths_value)
                    )),
                }
            }
            if let Some(fields) = obj_field(root, "provider_request_fields", "report", g) {
                let fpath = "report.provider_request_fields";
                check_bool!(
                    g,
                    &format!("{fpath}.stream_requested"),
                    bool_field(fields, "stream_requested", fpath, g),
                    true,
                );
                if let Some(headers) = arr_field(fields, "auth_headers", fpath, g) {
                    if !headers.is_empty() {
                        g.bad(format!(
                            "{fpath}.auth_headers: expected empty, got {}",
                            short_value(&Value::Array(headers.clone()))
                        ));
                    }
                }
            }

            let report_extra = u64_field(root, "extra_provider_request_count", "report", g);
            check_u64!(
                g,
                "report.extra_provider_request_count",
                report_extra,
                extra_count,
            );
            g.set("recomputed_provider_requests", json!(messages_requests));
            g.set("recomputed_total_http_requests", json!(total_http));
            g.set("recomputed_extra_requests", json!(extra_count));
        }
        _ => {
            g.miss(
                "counts_and_accounting: rows and provider_request_timeline unavailable for derived counts",
            );
            // Still check a few internal count invariants that do not need rows.
            let provider_count = u64_field(counts, "provider_request_count", path, g);
            let extra_count = u64_field(counts, "extra_provider_request_count", path, g);
            let completion_count = u64_field(counts, "turn_completion_request_count", path, g);
            if let (Some(provider), Some(extra), Some(completion)) =
                (provider_count, extra_count, completion_count)
            {
                if provider != completion + extra {
                    g.bad(format!(
                        "{path}: provider_request_count {provider} != turn_completion_request_count {completion} + extra_provider_request_count {extra}"
                    ));
                }
            }
        }
    }
    summary
}

struct MemorySummary {
    baseline_pss_kib: Option<u64>,
    baseline_rss_kib: Option<u64>,
    peak_pss_kib: Option<u64>,
    peak_pss_anon_kib: Option<u64>,
    peak_pss_file_kib: Option<u64>,
    peak_rss_kib: Option<u64>,
    last_turn_pss_kib: Option<u64>,
}

fn validate_process_breakdown(
    array: &[Value],
    label: &str,
    expected_count: Option<u64>,
    require_totals: Option<(u64, u64, u64, u64)>,
    g: &mut Group,
) {
    if let Some(count) = expected_count {
        if array.len() as u64 != count {
            g.bad(format!(
                "{label}: expected {count} processes, got {}",
                array.len()
            ));
        }
    }
    let mut root_seen = false;
    let mut pids = BTreeSet::new();
    let mut sum_pss = 0u64;
    let mut sum_anon = 0u64;
    let mut sum_file = 0u64;
    let mut sum_rss = 0u64;
    for (index, item) in array.iter().enumerate() {
        let path = format!("{label}[{index}]");
        let Some(obj) = item.as_object() else {
            g.bad(format!("{path}: expected object, got {}", kind(item)));
            continue;
        };
        let pid = u64_field(obj, "pid", &path, g);
        if let Some(pid) = pid {
            if !pids.insert(pid) {
                g.bad(format!("{path}.pid: duplicate pid {pid}"));
            }
        }
        let relation = str_field(obj, "relation", &path, g);
        if let Some(rel) = relation {
            if rel == "root" {
                root_seen = true;
            } else if rel != "descendant" {
                g.bad(format!(
                    "{path}.relation: expected root or descendant, got {}",
                    short_str(rel)
                ));
            }
        }
        let exe = str_field(obj, "exe_basename", &path, g);
        if let Some(name) = exe {
            if name.is_empty() {
                g.bad(format!("{path}.exe_basename: expected nonempty"));
            }
        }
        let pss = u64_field(obj, "pss_kib", &path, g);
        let anon = u64_field(obj, "pss_anon_kib", &path, g);
        let file = u64_field(obj, "pss_file_kib", &path, g);
        let rss = u64_field(obj, "rss_kib", &path, g);
        if let (Some(pss), Some(anon), Some(file), Some(rss)) = (pss, anon, file, rss) {
            if pss != anon.saturating_add(file) {
                g.bad(format!(
                    "{path}: pss_kib {pss} != pss_anon_kib {anon} + pss_file_kib {file}"
                ));
            }
            if rss < pss {
                g.bad(format!("{path}: rss_kib {rss} < pss_kib {pss}"));
            }
            sum_pss += pss;
            sum_anon += anon;
            sum_file += file;
            sum_rss += rss;
        }
    }
    if !root_seen && expected_count.unwrap_or(0) > 0 {
        g.bad(format!("{label}: no root process entry"));
    }
    if let Some((pss, anon, file, rss)) = require_totals {
        if sum_pss != pss {
            g.bad(format!(
                "{label}: summed pss_kib {sum_pss} != reported {pss}"
            ));
        }
        if sum_anon != anon {
            g.bad(format!(
                "{label}: summed pss_anon_kib {sum_anon} != reported {anon}"
            ));
        }
        if sum_file != file {
            g.bad(format!(
                "{label}: summed pss_file_kib {sum_file} != reported {file}"
            ));
        }
        if sum_rss != rss {
            g.bad(format!(
                "{label}: summed rss_kib {sum_rss} != reported {rss}"
            ));
        }
    }
}

fn validate_memory(
    root: &Map<String, Value>,
    rows: Option<&[Row]>,
    timeline: Option<&TimelineData>,
    g: &mut Group,
) -> MemorySummary {
    let mut summary = MemorySummary {
        baseline_pss_kib: None,
        baseline_rss_kib: None,
        peak_pss_kib: None,
        peak_pss_anon_kib: None,
        peak_pss_file_kib: None,
        peak_rss_kib: None,
        last_turn_pss_kib: None,
    };

    if let Some(baseline) = obj_field(root, "baseline_memory", "report", g) {
        let bpath = "report.baseline_memory";
        let pss = u64_field(baseline, "pss_kib", bpath, g);
        let anon = u64_field(baseline, "pss_anon_kib", bpath, g);
        let file = u64_field(baseline, "pss_file_kib", bpath, g);
        let rss = u64_field(baseline, "rss_kib", bpath, g);
        let processes = u64_field(baseline, "processes", bpath, g);
        if let (Some(pss), Some(anon), Some(file)) = (pss, anon, file) {
            if pss != anon.saturating_add(file) {
                g.bad(format!(
                    "{bpath}: pss_kib {pss} != pss_anon_kib {anon} + pss_file_kib {file}"
                ));
            }
        }
        if let (Some(pss), Some(rss)) = (pss, rss) {
            if rss < pss {
                g.bad(format!("{bpath}: rss_kib {rss} < pss_kib {pss}"));
            }
        }
        if let Some(processes) = processes {
            if processes == 0 {
                g.bad(format!("{bpath}.processes: expected positive"));
            }
        }
        summary.baseline_pss_kib = pss;
        summary.baseline_rss_kib = rss;
        if let Some(breakdown) = arr_field(root, "baseline_process_breakdown", "report", g) {
            validate_process_breakdown(
                breakdown,
                "report.baseline_process_breakdown",
                processes,
                match (pss, anon, file, rss) {
                    (Some(pss), Some(anon), Some(file), Some(rss)) => Some((pss, anon, file, rss)),
                    _ => None,
                },
                g,
            );
        }
    }

    if let Some(rows) = rows {
        if let Some(row) = rows.iter().max_by_key(|row| row.pss_kib) {
            summary.peak_pss_kib = Some(row.pss_kib);
        }
        if let Some(row) = rows.iter().max_by_key(|row| row.pss_anon_kib) {
            summary.peak_pss_anon_kib = Some(row.pss_anon_kib);
        }
        if let Some(row) = rows.iter().max_by_key(|row| row.pss_file_kib) {
            summary.peak_pss_file_kib = Some(row.pss_file_kib);
        }
        if let Some(row) = rows.iter().max_by_key(|row| row.rss_kib) {
            summary.peak_rss_kib = Some(row.rss_kib);
        }
        summary.last_turn_pss_kib = Some(rows[rows.len() - 1].pss_kib);
        let reported_peak_pss = u64_field(root, "peak_pss_kib", "report", g);
        let reported_peak_rss = u64_field(root, "peak_rss_kib", "report", g);
        let reported_last_pss = u64_field(root, "last_turn_pss_kib", "report", g);
        check_u64!(
            g,
            "report.peak_pss_kib (recomputed from rows)",
            reported_peak_pss,
            summary.peak_pss_kib.unwrap_or(0),
        );
        check_u64!(
            g,
            "report.peak_rss_kib (recomputed from rows)",
            reported_peak_rss,
            summary.peak_rss_kib.unwrap_or(0),
        );
        check_u64!(
            g,
            "report.last_turn_pss_kib (recomputed from rows)",
            reported_last_pss,
            summary.last_turn_pss_kib.unwrap_or(0),
        );
        g.set("reported_peak_pss_kib", json!(reported_peak_pss));
        g.set("recomputed_peak_pss_kib", json!(summary.peak_pss_kib));
        g.set("reported_peak_rss_kib", json!(reported_peak_rss));
        g.set("recomputed_peak_rss_kib", json!(summary.peak_rss_kib));
        g.set(
            "recomputed_peak_pss_anon_kib",
            json!(summary.peak_pss_anon_kib),
        );
        g.set(
            "recomputed_peak_pss_file_kib",
            json!(summary.peak_pss_file_kib),
        );
        g.set("reported_last_turn_pss_kib", json!(reported_last_pss));
        g.set(
            "recomputed_last_turn_pss_kib",
            json!(summary.last_turn_pss_kib),
        );
        if let (Some(pss), Some(rss)) = (summary.peak_pss_kib, summary.peak_rss_kib) {
            if pss == 0 || rss == 0 {
                g.bad("recomputed sampled peaks: expected positive PSS and RSS");
            }
        }
    } else {
        g.miss("memory_samples: rows unavailable to recompute sampled peak PSS/RSS");
        // Still ensure required reported peak fields exist so absent checks are
        // not hidden.
        let _ = u64_field(root, "peak_pss_kib", "report", g);
        let _ = u64_field(root, "peak_rss_kib", "report", g);
        let _ = u64_field(root, "last_turn_pss_kib", "report", g);
    }

    if let Some(checkpoints) = arr_field(root, "checkpoints", "report", g) {
        if checkpoints.len() != 65 {
            g.bad(format!(
                "report.checkpoints: expected 65 checkpoints, got {}",
                checkpoints.len()
            ));
        }
        for (index, checkpoint) in checkpoints.iter().enumerate() {
            let path = format!("report.checkpoints[{index}]");
            let Some(cp) = checkpoint.as_object() else {
                g.bad(format!("{path}: expected object, got {}", kind(checkpoint)));
                continue;
            };
            let turn = u64_field(cp, "turn", &path, g);
            let turns_completed = u64_field(cp, "turns_completed", &path, g);
            let timestamp = str_field(cp, "timestamp_utc", &path, g).map(str::to_string);
            let cp_ts_ms = timestamp.as_deref().and_then(|s| {
                parse_utc_ms(s).or_else(|| {
                    g.bad(format!("{path}.timestamp_utc: invalid UTC timestamp"));
                    None
                })
            });
            let elapsed = f64_field(cp, "elapsed_s", &path, g);
            let request_total = u64_field(cp, "request_total", &path, g);
            let response_total = u64_field(cp, "response_total", &path, g);
            let total_http = u64_field(cp, "total_http_provider_requests", &path, g);
            let count_tokens = u64_field(cp, "count_tokens_requests", &path, g);
            let other_requests = u64_field(cp, "other_requests", &path, g);
            let extra_total = u64_field(cp, "extra_requests_total", &path, g);
            let fixture_count = u64_field(cp, "fixture_issue_count", &path, g);
            let pss = u64_field(cp, "pss_kib", &path, g);
            let anon = u64_field(cp, "pss_anon_kib", &path, g);
            let file = u64_field(cp, "pss_file_kib", &path, g);
            let rss = u64_field(cp, "rss_kib", &path, g);
            let processes = u64_field(cp, "processes", &path, g);
            let last_request_bytes = u64_field(cp, "last_request_bytes", &path, g);
            let last_marker = str_field(cp, "last_marker", &path, g);

            if let Some(turn) = turn {
                if turn != index as u64 * 10 + 9 {
                    g.bad(format!(
                        "{path}.turn: expected {}, got {turn}",
                        index * 10 + 9
                    ));
                }
                check_u64!(
                    g,
                    &format!("{path}.turns_completed"),
                    turns_completed,
                    turn + 1,
                );
                if let Some(rows) = rows {
                    if let Some(row) = rows.get(turn as usize) {
                        if let Some(ts) = &timestamp {
                            if ts != &row.sample_ts {
                                g.bad(format!(
                                    "{path}.timestamp_utc: expected row timestamp {}, got {}",
                                    short_str(&row.sample_ts),
                                    short_str(ts)
                                ));
                            }
                        }
                        if let Some(elapsed) = elapsed {
                            if (elapsed - row.elapsed_s).abs() > 0.001 {
                                g.bad(format!(
                                    "{path}.elapsed_s: expected {}, got {elapsed}",
                                    row.elapsed_s
                                ));
                            }
                        }
                        check_u64!(g, &format!("{path}.pss_kib"), pss, row.pss_kib);
                        check_u64!(g, &format!("{path}.pss_anon_kib"), anon, row.pss_anon_kib);
                        check_u64!(g, &format!("{path}.pss_file_kib"), file, row.pss_file_kib);
                        check_u64!(g, &format!("{path}.rss_kib"), rss, row.rss_kib);
                        check_u64!(g, &format!("{path}.processes"), processes, row.processes);
                        check_u64!(
                            g,
                            &format!("{path}.last_request_bytes"),
                            last_request_bytes,
                            row.request_bytes,
                        );
                        let expected_marker = format!("ENDREPLY{turn:04}");
                        check_str!(
                            g,
                            &format!("{path}.last_marker"),
                            last_marker,
                            &expected_marker,
                        );
                    }
                }
                if let Some(timeline) = timeline {
                    let prefix: Vec<&TimelineEntry> = timeline
                        .entries
                        .iter()
                        .filter(|entry| entry.last_turn <= turn)
                        .collect();
                    let messages_prefix = prefix
                        .iter()
                        .filter(|entry| entry.kind == "messages")
                        .count() as u64;
                    let generated_prefix = prefix
                        .iter()
                        .filter(|entry| entry.kind == "messages" && entry.response_generated)
                        .count() as u64;
                    let generated_delivered_prefix = prefix
                        .iter()
                        .filter(|entry| {
                            entry.kind == "messages"
                                && entry.response_generated
                                && entry.response_delivered
                        })
                        .count() as u64;
                    let _ = generated_delivered_prefix;
                    let count_tokens_prefix = prefix
                        .iter()
                        .filter(|entry| entry.kind == "count_tokens")
                        .count() as u64;
                    let other_prefix =
                        prefix.iter().filter(|entry| entry.kind == "other").count() as u64;
                    let extra_prefix = timeline
                        .extras
                        .iter()
                        .filter(|extra| extra.turn <= turn)
                        .count() as u64;
                    check_u64!(
                        g,
                        &format!("{path}.request_total"),
                        request_total,
                        messages_prefix,
                    );
                    check_u64!(
                        g,
                        &format!("{path}.response_total"),
                        response_total,
                        generated_prefix,
                    );
                    check_u64!(
                        g,
                        &format!("{path}.total_http_provider_requests"),
                        total_http,
                        prefix.len() as u64,
                    );
                    check_u64!(
                        g,
                        &format!("{path}.count_tokens_requests"),
                        count_tokens,
                        count_tokens_prefix,
                    );
                    check_u64!(
                        g,
                        &format!("{path}.other_requests"),
                        other_requests,
                        other_prefix,
                    );
                    check_u64!(
                        g,
                        &format!("{path}.extra_requests_total"),
                        extra_total,
                        extra_prefix,
                    );
                }
            }
            check_u64!(g, &format!("{path}.fixture_issue_count"), fixture_count, 0);
            if let (Some(pss), Some(anon), Some(file)) = (pss, anon, file) {
                if pss != anon.saturating_add(file) {
                    g.bad(format!(
                        "{path}: pss_kib {pss} != pss_anon_kib {anon} + pss_file_kib {file}"
                    ));
                }
            }
            if let (Some(pss), Some(rss)) = (pss, rss) {
                if rss < pss {
                    g.bad(format!("{path}: rss_kib {rss} < pss_kib {pss}"));
                }
            }
            if let Some(breakdown) = arr_field(cp, "process_breakdown", &path, g) {
                validate_process_breakdown(
                    breakdown,
                    &format!("{path}.process_breakdown"),
                    processes,
                    None,
                    g,
                );
            }
            let _ = cp_ts_ms;
        }
        if timeline.is_none() && !checkpoints.is_empty() {
            g.miss(
                "report.checkpoints: provider_request_timeline unavailable for checkpoint count cross-checks",
            );
        }
        if let Some(max_cp_pss) = checkpoints
            .iter()
            .filter_map(|cp| cp.get("pss_kib").and_then(Value::as_u64))
            .max()
        {
            g.set("checkpoint_peak_pss_kib", json!(max_cp_pss));
        }
        g.set("checkpoint_count", json!(checkpoints.len()));
    }

    summary
}

#[derive(Clone)]
struct SegmentMetric {
    from_turn: usize,
    to_turn: usize,
    turns: usize,
    wall_s: f64,
    sum_turn_elapsed_s: f64,
    p50_turn_latency_s: f64,
    p95_turn_latency_s: f64,
    peak_pss_kib: u64,
}

impl SegmentMetric {
    fn to_json(&self) -> Value {
        json!({
            "from_turn": self.from_turn,
            "to_turn": self.to_turn,
            "turns": self.turns,
            "wall_s": self.wall_s,
            "sum_turn_elapsed_s": self.sum_turn_elapsed_s,
            "p50_turn_latency_s": self.p50_turn_latency_s,
            "p95_turn_latency_s": self.p95_turn_latency_s,
            "peak_pss_kib": self.peak_pss_kib,
        })
    }
}

fn compute_segments(rows: &[Row]) -> Vec<SegmentMetric> {
    let mut segments = Vec::new();
    let mut start = 0usize;
    while start < rows.len() {
        let end = (start + EXPECTED_LINES_PER_SEGMENT).min(rows.len()) - 1;
        let prev_elapsed = if start == 0 {
            0.0
        } else {
            rows[start - 1].elapsed_s
        };
        let wall_s = rows[end].elapsed_s - prev_elapsed;
        let latencies: Vec<f64> = rows[start..=end]
            .iter()
            .map(|row| row.turn_elapsed_s)
            .collect();
        let sum_turn: f64 = latencies.iter().sum();
        let p50 = percentile_r7(&latencies, 0.50).unwrap_or(0.0);
        let p95 = percentile_r7(&latencies, 0.95).unwrap_or(0.0);
        let peak_pss = rows[start..=end]
            .iter()
            .map(|row| row.pss_kib)
            .max()
            .unwrap_or(0);
        segments.push(SegmentMetric {
            from_turn: start,
            to_turn: end,
            turns: end - start + 1,
            wall_s: round_n(wall_s, 3),
            sum_turn_elapsed_s: round_n(sum_turn, 6),
            p50_turn_latency_s: round_n(p50, 6),
            p95_turn_latency_s: round_n(p95, 6),
            peak_pss_kib: peak_pss,
        });
        start = end + 1;
    }
    segments
}

fn validate_segments(rows: Option<&[Row]>, g: &mut Group) -> Option<Vec<SegmentMetric>> {
    let rows = match rows {
        Some(rows) => rows,
        None => {
            g.miss("per_100_turn_segments: rows unavailable to compute segments");
            return None;
        }
    };
    let segments = compute_segments(rows);
    g.set("percentile_method", json!("linear_interpolation_r7"));
    g.set("latency_field", json!("rows[][turn_elapsed_s]"));
    g.set(
        "wall_time_basis",
        json!("rows[][elapsed_s] boundary difference; first segment starts from 0"),
    );
    g.set("segment_size_turns", json!(EXPECTED_LINES_PER_SEGMENT));
    g.set(
        "segments",
        Value::Array(segments.iter().map(SegmentMetric::to_json).collect()),
    );
    for segment in &segments {
        if segment.wall_s <= 0.0 {
            g.bad(format!(
                "segment {}-{} wall_s: expected positive, got {}",
                segment.from_turn, segment.to_turn, segment.wall_s
            ));
        }
    }
    Some(segments)
}

struct IntegralMetric {
    integral_kib_s: f64,
    duration_s: f64,
    mean_pss_kib: f64,
    first_elapsed_s: f64,
    last_elapsed_s: f64,
    first_pss_kib: u64,
    last_pss_kib: u64,
    intervals: usize,
}

fn compute_integral(rows: &[Row]) -> Option<IntegralMetric> {
    if rows.len() < 2 {
        return None;
    }
    let mut integral = 0.0f64;
    for index in 1..rows.len() {
        let dt = rows[index].elapsed_s - rows[index - 1].elapsed_s;
        if !dt.is_finite() || dt <= 0.0 {
            return None;
        }
        let avg_pss = (rows[index].pss_kib as f64 + rows[index - 1].pss_kib as f64) / 2.0;
        integral += avg_pss * dt;
    }
    let duration = rows[rows.len() - 1].elapsed_s - rows[0].elapsed_s;
    if !duration.is_finite() || duration <= 0.0 {
        return None;
    }
    Some(IntegralMetric {
        integral_kib_s: round_n(integral, 3),
        duration_s: round_n(duration, 3),
        mean_pss_kib: round_n(integral / duration, 3),
        first_elapsed_s: rows[0].elapsed_s,
        last_elapsed_s: rows[rows.len() - 1].elapsed_s,
        first_pss_kib: rows[0].pss_kib,
        last_pss_kib: rows[rows.len() - 1].pss_kib,
        intervals: rows.len() - 1,
    })
}

fn validate_integral(rows: Option<&[Row]>, g: &mut Group) -> Option<IntegralMetric> {
    let Some(rows) = rows else {
        g.miss("pss_sampled_integral: rows unavailable to compute sampled PSS integral");
        return None;
    };
    let Some(metric) = compute_integral(rows) else {
        g.bad("pss_sampled_integral: rows have non-increasing elapsed timestamps or fewer than 2 samples");
        return None;
    };
    g.set(
        "method",
        json!("trapezoid over rows[][pss_kib] using rows[][elapsed_s]"),
    );
    g.set("start", json!("first completed sample"));
    g.set("end", json!("last completed sample"));
    g.set("start_turn", json!(rows[0].turn));
    g.set("end_turn", json!(rows[rows.len() - 1].turn));
    g.set("first_sample_elapsed_s", json!(metric.first_elapsed_s));
    g.set("last_sample_elapsed_s", json!(metric.last_elapsed_s));
    g.set("duration_s", json!(metric.duration_s));
    g.set("interval_count", json!(metric.intervals));
    g.set("first_pss_kib", json!(metric.first_pss_kib));
    g.set("last_pss_kib", json!(metric.last_pss_kib));
    g.set("pss_sampled_integral_kib_s", json!(metric.integral_kib_s));
    g.set("mean_pss_kib", json!(metric.mean_pss_kib));
    Some(metric)
}

#[derive(Clone)]
struct GrowthMetric {
    from_turn: u64,
    to_turn: u64,
    anchor_pss_kib: u64,
    last_pss_kib: u64,
    pss_growth_kib: i64,
    pss_growth_percent: f64,
    pss_anon_growth_kib: i64,
    rss_growth_kib: i64,
    peak_pss_after_turn_200_kib: u64,
    peak_pss_growth_kib: i64,
    elapsed_after_turn_200_s: f64,
}

impl GrowthMetric {
    fn to_json(&self) -> Value {
        json!({
            "from_turn": self.from_turn,
            "to_turn": self.to_turn,
            "from_turns_completed_marker": self.from_turn + 1,
            "anchor_pss_kib": self.anchor_pss_kib,
            "last_pss_kib": self.last_pss_kib,
            "pss_growth_kib": self.pss_growth_kib,
            "pss_growth_percent": self.pss_growth_percent,
            "pss_anon_growth_kib": self.pss_anon_growth_kib,
            "rss_growth_kib": self.rss_growth_kib,
            "peak_pss_after_turn_200_kib": self.peak_pss_after_turn_200_kib,
            "peak_pss_growth_kib": self.peak_pss_growth_kib,
            "elapsed_after_turn_200_s": self.elapsed_after_turn_200_s,
        })
    }
}

fn compute_growth(rows: &[Row]) -> Option<GrowthMetric> {
    let anchor = rows.get(MEMORY_GROWTH_ANCHOR_TURN)?;
    let last = rows.last()?;
    let peak_after = rows
        .iter()
        .skip(MEMORY_GROWTH_ANCHOR_TURN)
        .map(|row| row.pss_kib)
        .max()?;
    let pss_growth = last.pss_kib as i64 - anchor.pss_kib as i64;
    let pss_growth_percent = if anchor.pss_kib > 0 {
        round_n(pss_growth as f64 / anchor.pss_kib as f64 * 100.0, 3)
    } else {
        0.0
    };
    Some(GrowthMetric {
        from_turn: anchor.turn,
        to_turn: last.turn,
        anchor_pss_kib: anchor.pss_kib,
        last_pss_kib: last.pss_kib,
        pss_growth_kib: pss_growth,
        pss_growth_percent,
        pss_anon_growth_kib: last.pss_anon_kib as i64 - anchor.pss_anon_kib as i64,
        rss_growth_kib: last.rss_kib as i64 - anchor.rss_kib as i64,
        peak_pss_after_turn_200_kib: peak_after,
        peak_pss_growth_kib: peak_after as i64 - anchor.pss_kib as i64,
        elapsed_after_turn_200_s: round_n(last.elapsed_s - anchor.elapsed_s, 3),
    })
}

fn validate_growth(rows: Option<&[Row]>, g: &mut Group) -> Option<GrowthMetric> {
    let Some(rows) = rows else {
        g.miss("memory_growth_after_turn_200: rows unavailable to compute growth");
        return None;
    };
    if rows.len() <= MEMORY_GROWTH_ANCHOR_TURN {
        g.miss("memory_growth_after_turn_200: row for turn 200 unavailable");
        return None;
    }
    let Some(metric) = compute_growth(rows) else {
        g.miss("memory_growth_after_turn_200: anchor or final row unavailable");
        return None;
    };
    if rows[MEMORY_GROWTH_ANCHOR_TURN].turn != MEMORY_GROWTH_ANCHOR_TURN as u64 {
        g.bad(format!(
            "memory_growth_after_turn_200: row at index 200 has turn {}",
            rows[MEMORY_GROWTH_ANCHOR_TURN].turn
        ));
    }
    for (key, value) in metric.to_json().as_object().unwrap() {
        g.set(key, value.clone());
    }
    g.set("anchor_row_index", json!(MEMORY_GROWTH_ANCHOR_TURN));
    g.set(
        "definition",
        json!("last completed sample PSS minus sampled PSS at 0-based turn 200; anchor row is turns_completed 201"),
    );
    Some(metric)
}

fn validate_source_identity(root: &Map<String, Value>, g: &mut Group) {
    check_str!(
        g,
        "report.host",
        str_field(root, "host", "report", g),
        EXPECTED_HOST,
    );
    check_str!(
        g,
        "report.entry",
        str_field(root, "entry", "report", g),
        EXPECTED_ENTRY,
    );
    check_str!(
        g,
        "report.engine_runtime_version",
        str_field(root, "engine_runtime_version", "report", g),
        EXPECTED_ENGINE_VERSION,
    );
    check_str!(
        g,
        "report.copilot_version",
        str_field(root, "copilot_version", "report", g),
        EXPECTED_COPILOT_VERSION,
    );

    if let Some(pins) = obj_field(root, "pins", "report", g) {
        if let Some(engine) = obj_field(pins, "engine", "report.pins", g) {
            check_str!(
                g,
                "report.pins.engine.runtime_version",
                str_field(engine, "runtime_version", "report.pins.engine", g),
                EXPECTED_ENGINE_VERSION,
            );
            check_str!(
                g,
                "report.pins.engine.sha256",
                str_field(engine, "sha256", "report.pins.engine", g),
                EXPECTED_ENGINE_SHA256,
            );
            check_str!(
                g,
                "report.pins.engine.entry",
                str_field(engine, "entry", "report.pins.engine", g),
                EXPECTED_ENTRY,
            );
        }
        if let Some(package) = obj_field(pins, "package", "report.pins", g) {
            let path = "report.pins.package";
            check_str!(
                g,
                &format!("{path}.name"),
                str_field(package, "name", path, g),
                "@github/copilot",
            );
            check_str!(
                g,
                &format!("{path}.version"),
                str_field(package, "version", path, g),
                EXPECTED_COPILOT_VERSION,
            );
            check_str!(
                g,
                &format!("{path}.loader_sha256"),
                str_field(package, "loader_sha256", path, g),
                EXPECTED_LOADER_SHA256,
            );
            check_str!(
                g,
                &format!("{path}.index_sha256"),
                str_field(package, "index_sha256", path, g),
                EXPECTED_INDEX_SHA256,
            );
            check_str!(
                g,
                &format!("{path}.app_sha256"),
                str_field(package, "app_sha256", path, g),
                EXPECTED_APP_SHA256,
            );
            check_str!(
                g,
                &format!("{path}.tree_sha256_before"),
                str_field(package, "tree_sha256_before", path, g),
                EXPECTED_PACKAGE_TREE_SHA256,
            );
            check_u64!(
                g,
                &format!("{path}.file_count_before"),
                u64_field(package, "file_count_before", path, g),
                EXPECTED_PACKAGE_FILE_COUNT,
            );
        }
        if let Some(pty) = obj_field(pins, "pty_engine24", "report.pins", g) {
            let path = "report.pins.pty_engine24";
            check_str!(
                g,
                &format!("{path}.expected_sha256"),
                str_field(pty, "expected_sha256", path, g),
                EXPECTED_PTY_ENGINE24_SHA256,
            );
            check_str!(
                g,
                &format!("{path}.sha256_before"),
                str_field(pty, "sha256_before", path, g),
                EXPECTED_PTY_ENGINE24_SHA256,
            );
            check_str!(
                g,
                &format!("{path}.relative_path"),
                str_field(pty, "relative_path", path, g),
                "../../session/newer/pty_engine24.py",
            );
        }
    }

    if let Some(after) = obj_field(root, "integrity_after", "report", g) {
        let path = "report.integrity_after";
        check_bool!(
            g,
            &format!("{path}.package_unchanged"),
            bool_field(after, "package_unchanged", path, g),
            true,
        );
        check_bool!(
            g,
            &format!("{path}.pty_engine24_unchanged"),
            bool_field(after, "pty_engine24_unchanged", path, g),
            true,
        );
        check_str!(
            g,
            &format!("{path}.engine_sha256_after"),
            str_field(after, "engine_sha256_after", path, g),
            EXPECTED_ENGINE_SHA256,
        );
        check_str!(
            g,
            &format!("{path}.package_tree_sha256_after"),
            str_field(after, "package_tree_sha256_after", path, g),
            EXPECTED_PACKAGE_TREE_SHA256,
        );
        check_u64!(
            g,
            &format!("{path}.package_file_count_after"),
            u64_field(after, "package_file_count_after", path, g),
            EXPECTED_PACKAGE_FILE_COUNT,
        );
        check_str!(
            g,
            &format!("{path}.pty_engine24_sha256_after"),
            str_field(after, "pty_engine24_sha256_after", path, g),
            EXPECTED_PTY_ENGINE24_SHA256,
        );
    }

    g.set(
        "expected_identity",
        json!({
            "engine_runtime_version": EXPECTED_ENGINE_VERSION,
            "copilot_version": EXPECTED_COPILOT_VERSION,
            "engine_sha256": EXPECTED_ENGINE_SHA256,
            "loader_sha256": EXPECTED_LOADER_SHA256,
            "index_sha256": EXPECTED_INDEX_SHA256,
            "app_sha256": EXPECTED_APP_SHA256,
            "package_tree_sha256": EXPECTED_PACKAGE_TREE_SHA256,
            "package_file_count": EXPECTED_PACKAGE_FILE_COUNT,
            "pty_engine24_sha256": EXPECTED_PTY_ENGINE24_SHA256,
            "entry": EXPECTED_ENTRY,
        }),
    );
}

struct WorkloadSummary {
    arm: Option<String>,
    node_options: Option<Vec<String>>,
    turns_requested: Option<u64>,
    lines_per_response: Option<u64>,
    max_prompt_tokens_env: Option<u64>,
    max_output_tokens_env: Option<u64>,
    model: Option<String>,
    provider: Option<String>,
    host: Option<String>,
    settle_s: Option<f64>,
    arm_limit_seconds: Option<f64>,
    row_fields: Option<Vec<String>>,
}

fn validate_workload(
    root: &Map<String, Value>,
    rows: Option<&[Row]>,
    g: &mut Group,
) -> WorkloadSummary {
    let mut summary = WorkloadSummary {
        arm: None,
        node_options: None,
        turns_requested: None,
        lines_per_response: None,
        max_prompt_tokens_env: None,
        max_output_tokens_env: None,
        model: None,
        provider: None,
        host: None,
        settle_s: None,
        arm_limit_seconds: None,
        row_fields: None,
    };
    let arm = str_field(root, "arm", "report", g);
    if let Some(arm) = arm {
        if arm.is_empty() {
            g.bad("report.arm: expected nonempty string");
        }
        summary.arm = Some(arm.to_string());
    }
    if let Some(options) = arr_field(root, "node_options", "report", g) {
        let mut parsed = Vec::new();
        let mut ok = true;
        for (index, item) in options.iter().enumerate() {
            match item.as_str() {
                Some(text) => parsed.push(text.to_string()),
                None => {
                    g.bad(format!(
                        "report.node_options[{index}]: expected string, got {}",
                        kind(item)
                    ));
                    ok = false;
                }
            }
        }
        if ok {
            summary.node_options = Some(parsed);
        }
    }
    let host = str_field(root, "host", "report", g);
    check_str!(g, "report.host", host, EXPECTED_HOST);
    summary.host = host.map(str::to_string);
    let provider = str_field(root, "provider", "report", g);
    check_str!(g, "report.provider", provider, EXPECTED_PROVIDER);
    summary.provider = provider.map(str::to_string);
    let model = str_field(root, "model", "report", g);
    check_str!(g, "report.model", model, EXPECTED_MODEL);
    summary.model = model.map(str::to_string);
    let turns = u64_field(root, "turns_requested", "report", g);
    check_u64!(g, "report.turns_requested", turns, EXPECTED_TURNS as u64,);
    summary.turns_requested = turns;
    let lines = u64_field(root, "lines_per_response", "report", g);
    check_u64!(g, "report.lines_per_response", lines, EXPECTED_LINES);
    summary.lines_per_response = lines;
    let max_prompt = u64_field(root, "max_prompt_tokens_env", "report", g);
    check_u64!(
        g,
        "report.max_prompt_tokens_env",
        max_prompt,
        EXPECTED_MAX_PROMPT_TOKENS,
    );
    summary.max_prompt_tokens_env = max_prompt;
    let max_output = u64_field(root, "max_output_tokens_env", "report", g);
    check_u64!(
        g,
        "report.max_output_tokens_env",
        max_output,
        EXPECTED_MAX_OUTPUT_TOKENS,
    );
    summary.max_output_tokens_env = max_output;
    let settle = f64_field(root, "settle_s", "report", g);
    if let Some(value) = settle {
        if value < 0.0 {
            g.bad(format!(
                "report.settle_s: expected nonnegative, got {value}"
            ));
        }
    }
    summary.settle_s = settle;
    let arm_limit = f64_field(root, "arm_limit_seconds", "report", g);
    if let Some(value) = arm_limit {
        if !value.is_finite() || value <= 0.0 {
            g.bad(format!(
                "report.arm_limit_seconds: expected positive, got {value}"
            ));
        }
    }
    summary.arm_limit_seconds = arm_limit;

    if let Some(row_fields) = arr_field(root, "row_fields", "report", g) {
        let mut parsed = Vec::new();
        let mut ok = true;
        for item in row_fields {
            match item.as_str() {
                Some(text) => parsed.push(text.to_string()),
                None => ok = false,
            }
        }
        if ok {
            summary.row_fields = Some(parsed);
        }
    }

    let started = str_field(root, "started_at_utc", "report", g).map(str::to_string);
    let finished = str_field(root, "finished_at_utc", "report", g).map(str::to_string);
    let last_sample = str_field(root, "last_sample_at_utc", "report", g).map(str::to_string);
    let started_ms = started.as_deref().and_then(|s| {
        parse_utc_ms(s).or_else(|| {
            g.bad("report.started_at_utc: invalid UTC timestamp");
            None
        })
    });
    let finished_ms = finished.as_deref().and_then(|s| {
        parse_utc_ms(s).or_else(|| {
            g.bad("report.finished_at_utc: invalid UTC timestamp");
            None
        })
    });
    let last_sample_ms = last_sample.as_deref().and_then(|s| {
        parse_utc_ms(s).or_else(|| {
            g.bad("report.last_sample_at_utc: invalid UTC timestamp");
            None
        })
    });
    if let (Some(started), Some(finished)) = (started_ms, finished_ms) {
        if finished < started {
            g.bad("report.finished_at_utc is before report.started_at_utc");
        }
    }
    let elapsed = f64_field(root, "elapsed_s", "report", g);
    if let Some(value) = elapsed {
        if !value.is_finite() || value <= 0.0 {
            g.bad(format!("report.elapsed_s: expected positive, got {value}"));
        }
    }
    if let Some(rows) = rows {
        let first_row = &rows[0];
        let last_row = &rows[rows.len() - 1];
        if let Some(last_sample) = &last_sample {
            if last_sample != &last_row.sample_ts {
                g.bad(format!(
                    "report.last_sample_at_utc: expected row timestamp {}, got {}",
                    short_str(&last_row.sample_ts),
                    short_str(last_sample)
                ));
            }
        }
        if let (Some(ms), Some(last_ms)) = (last_sample_ms, finished_ms) {
            if ms != last_row.sample_ts_ms {
                g.bad(
                    "report.last_sample_at_utc: timestamp differs from final row sample timestamp",
                );
            }
            if last_ms < ms {
                g.bad("report.finished_at_utc is before final row sample timestamp");
            }
        }
        if let Some(started_ms) = started_ms {
            if started_ms > first_row.sample_ts_ms {
                g.bad("report.started_at_utc is after first row sample timestamp");
            }
            let mut max_diff = 0.0f64;
            for row in rows {
                let diff = ((row.sample_ts_ms - started_ms) as f64 / 1000.0 - row.elapsed_s).abs();
                if diff > max_diff {
                    max_diff = diff;
                }
            }
            if max_diff > 0.05 {
                g.bad(format!(
                    "rows[][3] elapsed_s: differs from started_at_utc timestamp by up to {:.3}s",
                    max_diff
                ));
            }
        }
        if let Some(elapsed) = elapsed {
            if elapsed + 0.001 < last_row.elapsed_s {
                g.bad(format!(
                    "report.elapsed_s {elapsed} is less than final row elapsed_s {}",
                    last_row.elapsed_s
                ));
            }
            if let (Some(started_ms), Some(finished_ms)) = (started_ms, finished_ms) {
                let span = (finished_ms - started_ms) as f64 / 1000.0;
                if elapsed > span + 2.0 {
                    g.bad(format!(
                        "report.elapsed_s {elapsed} exceeds started/finished timestamp span {span:.3}s by more than 2s"
                    ));
                }
            }
        }
        g.set("elapsed_s_present", json!(elapsed));
        g.set("first_row_elapsed_s", json!(first_row.elapsed_s));
        g.set("last_row_elapsed_s", json!(last_row.elapsed_s));
    } else {
        g.miss("workload: rows unavailable for elapsed/timestamp consistency checks");
    }
    g.set("arm_present", json!(summary.arm));
    g.set("node_options_present", json!(summary.node_options));
    summary
}

fn validate_exit(root: &Map<String, Value>, g: &mut Group) {
    check_bool!(
        g,
        "report.completed",
        bool_field(root, "completed", "report", g),
        true,
    );
    check_bool!(
        g,
        "report.timed_out",
        bool_field(root, "timed_out", "report", g),
        false,
    );
    check_bool!(
        g,
        "report.partial_preserved",
        bool_field(root, "partial_preserved", "report", g),
        false,
    );
    for key in ["failure", "failure_detail", "pending_incomplete_request"] {
        match field(root, key, "report", g) {
            Some(Value::Null) => {}
            Some(other) => g.bad(format!(
                "report.{key}: expected null, got {}",
                short_value(other)
            )),
            None => {}
        }
    }
    check_u64!(
        g,
        "report.turns_completed",
        u64_field(root, "turns_completed", "report", g),
        EXPECTED_TURNS as u64,
    );
    if let Some(completion) = obj_field(root, "completion_checks", "report", g) {
        let path = "report.completion_checks";
        check_bool!(
            g,
            &format!("{path}.ok"),
            bool_field(completion, "ok", path, g),
            true,
        );
        if let Some(errors) = arr_field(completion, "errors", path, g) {
            if !errors.is_empty() {
                g.bad(format!(
                    "{path}.errors: expected empty, got {}",
                    short_value(&Value::Array(errors.clone()))
                ));
            }
        }
    }
    if let Some(close) = obj_field(root, "close", "report", g) {
        let path = "report.close";
        check_str!(
            g,
            &format!("{path}.method"),
            str_field(close, "method", path, g),
            "/exit",
        );
        check_bool!(
            g,
            &format!("{path}.clean"),
            bool_field(close, "clean", path, g),
            true,
        );
        check_bool!(
            g,
            &format!("{path}.eof_seen"),
            bool_field(close, "eof_seen", path, g),
            true,
        );
        check_u64!(
            g,
            &format!("{path}.exit_status"),
            u64_field(close, "exit_status", path, g),
            0,
        );
        match field(close, "signal", path, g) {
            Some(Value::Null) => {}
            Some(other) => g.bad(format!(
                "{path}.signal: expected null, got {}",
                short_value(other)
            )),
            None => {}
        }
    }
    if let Some(workspace) = obj_field(root, "workspace", "report", g) {
        let path = "report.workspace";
        check_bool!(
            g,
            &format!("{path}.empty_at_start"),
            bool_field(workspace, "empty_at_start", path, g),
            true,
        );
        check_bool!(
            g,
            &format!("{path}.session_only_folder_confirmation"),
            bool_field(workspace, "session_only_folder_confirmation", path, g),
            true,
        );
        check_bool!(
            g,
            &format!("{path}.workdir_unchanged"),
            bool_field(workspace, "workdir_unchanged", path, g),
            true,
        );
        check_bool!(
            g,
            &format!("{path}.trusted_folder_persisted"),
            bool_field(workspace, "trusted_folder_persisted", path, g),
            false,
        );
        check_bool!(
            g,
            &format!("{path}.disposable_cleaned"),
            bool_field(workspace, "disposable_cleaned", path, g),
            true,
        );
        let _ = u64_field(workspace, "home_files_created", path, g);
    }
    if let Some(fixture) = obj_field(root, "fixture", "report", g) {
        let path = "report.fixture";
        let issue_count = u64_field(fixture, "issue_count", path, g);
        check_u64!(g, &format!("{path}.issue_count"), issue_count, 0);
        if let Some(issues) = arr_field(fixture, "issues", path, g) {
            if !issues.is_empty() {
                g.bad(format!(
                    "{path}.issues: expected empty, got {}",
                    short_value(&Value::Array(issues.clone()))
                ));
            }
            if let Some(count) = issue_count {
                if issues.len() as u64 != count {
                    g.bad(format!(
                        "{path}.issue_count: {count} != issues length {}",
                        issues.len()
                    ));
                }
            }
        }
        if let Some(before) = arr_field(fixture, "fixture_issues_before_shutdown", path, g) {
            if !before.is_empty() {
                g.bad(format!(
                    "{path}.fixture_issues_before_shutdown: expected empty, got {}",
                    short_value(&Value::Array(before.clone()))
                ));
            }
        }
        check_bool!(
            g,
            &format!("{path}.handled_honestly"),
            bool_field(fixture, "handled_honestly", path, g),
            true,
        );
    }
    if let Some(credentials) = obj_field(root, "credentials", "report", g) {
        let path = "report.credentials";
        check_bool!(
            g,
            &format!("{path}.github_token_env"),
            bool_field(credentials, "github_token_env", path, g),
            false,
        );
        check_bool!(
            g,
            &format!("{path}.provider_api_key_env"),
            bool_field(credentials, "provider_api_key_env", path, g),
            false,
        );
        check_bool!(
            g,
            &format!("{path}.provider_bearer_token_env"),
            bool_field(credentials, "provider_bearer_token_env", path, g),
            false,
        );
    }
    if let Some(network) = obj_field(root, "network", "report", g) {
        let path = "report.network";
        check_bool!(
            g,
            &format!("{path}.ambient_env_forwarded"),
            bool_field(network, "ambient_env_forwarded", path, g),
            false,
        );
        check_bool!(
            g,
            &format!("{path}.credentials_in_child_env"),
            bool_field(network, "credentials_in_child_env", path, g),
            false,
        );
        check_bool!(
            g,
            &format!("{path}.default_route_present"),
            bool_field(network, "default_route_present", path, g),
            false,
        );
        check_str!(
            g,
            &format!("{path}.external_connect"),
            str_field(network, "external_connect", path, g),
            "denied",
        );
        check_str!(
            g,
            &format!("{path}.loopback_connect"),
            str_field(network, "loopback_connect", path, g),
            "allowed",
        );
        if let Some(interfaces) = arr_field(network, "interfaces", path, g) {
            let got: Vec<&str> = interfaces.iter().filter_map(Value::as_str).collect();
            if interfaces.len() != got.len() || got != vec!["lo"] {
                g.bad(format!(
                    "{path}.interfaces: expected [\"lo\"], got {}",
                    short_value(&Value::Array(interfaces.clone()))
                ));
            }
        }
        if let Some(method) = str_field(network, "method", path, g) {
            if !method.contains("unshare") || !method.contains("loopback") {
                g.bad(format!(
                    "{path}.method: expected unshare/loopback isolation description, got {}",
                    short_str(method)
                ));
            }
        }
    }
    if let Some(grants) = arr_field(root, "tool_grants", "report", g) {
        if !grants.is_empty() {
            g.bad(format!(
                "report.tool_grants: expected empty, got {}",
                short_value(&Value::Array(grants.clone()))
            ));
        }
    }
    if let Some(close) = root.get("close").and_then(Value::as_object) {
        g.set(
            "exit_method",
            json!(close.get("method").and_then(Value::as_str)),
        );
        g.set(
            "exit_status",
            json!(close.get("exit_status").and_then(Value::as_u64)),
        );
        g.set(
            "close_clean",
            json!(close.get("clean").and_then(Value::as_bool)),
        );
    }
}

#[derive(Default, Clone)]
#[allow(dead_code)]
struct WorkloadFingerprint {
    arm: Option<String>,
    node_options: Option<Vec<String>>,
    turns_requested: Option<u64>,
    lines_per_response: Option<u64>,
    max_prompt_tokens_env: Option<u64>,
    max_output_tokens_env: Option<u64>,
    model: Option<String>,
    provider: Option<String>,
    host: Option<String>,
    settle_s: Option<f64>,
    arm_limit_seconds: Option<f64>,
    row_fields: Option<Vec<String>>,
}

#[derive(Default, Clone)]
pub struct Metrics {
    arm: Option<String>,
    node_options: Option<Vec<String>>,
    workload: WorkloadFingerprint,
    elapsed_s: Option<f64>,
    peak_pss_kib: Option<u64>,
    peak_pss_anon_kib: Option<u64>,
    peak_pss_file_kib: Option<u64>,
    peak_rss_kib: Option<u64>,
    last_turn_pss_kib: Option<u64>,
    baseline_pss_kib: Option<u64>,
    baseline_rss_kib: Option<u64>,
    pss_integral_kib_s: Option<f64>,
    pss_integral_duration_s: Option<f64>,
    pss_integral_mean_pss_kib: Option<f64>,
    segments: Option<Vec<SegmentMetric>>,
    growth: Option<GrowthMetric>,
    row_request_markers: Option<Vec<String>>,
    row_response_markers: Option<Vec<String>>,
    row_visible_markers: Option<Vec<String>>,
    row_request_bytes: Option<Vec<u64>>,
    row_response_bytes: Option<Vec<u64>>,
    timeline_entries: Option<Vec<TimelineMetric>>,
    timeline_extra_indices: Option<Vec<(u64, u64)>>,
    timeline_extra_turns: Option<Vec<u64>>,
    compaction_event_counts: Option<BTreeMap<String, u64>>,
    drops: Option<Vec<DropInfo>>,
    markers_observed: Option<usize>,
}

#[derive(Clone)]
struct TimelineMetric {
    request_index: u64,
    last_turn: u64,
    request_marker: String,
    response_marker: String,
    request_bytes: u64,
    response_bytes: u64,
    request_path: String,
}

fn extract_metrics(
    root: &Map<String, Value>,
    rows: Option<&Vec<Row>>,
    timeline: Option<&TimelineData>,
    workload: &WorkloadSummary,
    markers: &MarkerSummary,
) -> Metrics {
    let mut metrics = Metrics {
        arm: workload.arm.clone(),
        node_options: workload.node_options.clone(),
        workload: WorkloadFingerprint {
            arm: workload.arm.clone(),
            node_options: workload.node_options.clone(),
            turns_requested: workload.turns_requested,
            lines_per_response: workload.lines_per_response,
            max_prompt_tokens_env: workload.max_prompt_tokens_env,
            max_output_tokens_env: workload.max_output_tokens_env,
            model: workload.model.clone(),
            provider: workload.provider.clone(),
            host: workload.host.clone(),
            settle_s: workload.settle_s,
            arm_limit_seconds: workload.arm_limit_seconds,
            row_fields: workload.row_fields.clone(),
        },
        elapsed_s: root.get("elapsed_s").and_then(Value::as_f64),
        markers_observed: markers.observed,
        ..Default::default()
    };

    if let Some(baseline) = root.get("baseline_memory").and_then(Value::as_object) {
        metrics.baseline_pss_kib = baseline.get("pss_kib").and_then(Value::as_u64);
        metrics.baseline_rss_kib = baseline.get("rss_kib").and_then(Value::as_u64);
    }
    if let Some(compaction) = root.get("compaction").and_then(Value::as_object) {
        if let Some(ec) = compaction.get("event_counts").and_then(Value::as_object) {
            let mut counts = BTreeMap::new();
            let mut ok = true;
            for (key, value) in ec {
                match value.as_u64() {
                    Some(number) => {
                        counts.insert(key.clone(), number);
                    }
                    None => ok = false,
                }
            }
            if ok {
                metrics.compaction_event_counts = Some(counts);
            }
        }
    }

    if let Some(rows) = rows {
        metrics.peak_pss_kib = rows.iter().map(|row| row.pss_kib).max();
        metrics.peak_pss_anon_kib = rows.iter().map(|row| row.pss_anon_kib).max();
        metrics.peak_pss_file_kib = rows.iter().map(|row| row.pss_file_kib).max();
        metrics.peak_rss_kib = rows.iter().map(|row| row.rss_kib).max();
        metrics.last_turn_pss_kib = rows.last().map(|row| row.pss_kib);
        metrics.row_request_markers =
            Some(rows.iter().map(|row| row.request_marker.clone()).collect());
        metrics.row_response_markers =
            Some(rows.iter().map(|row| row.response_marker.clone()).collect());
        metrics.row_visible_markers =
            Some(rows.iter().map(|row| row.visible_marker.clone()).collect());
        metrics.row_request_bytes = Some(rows.iter().map(|row| row.request_bytes).collect());
        metrics.row_response_bytes = Some(rows.iter().map(|row| row.response_bytes).collect());
        metrics.drops = Some(compute_drops(rows));
        metrics.segments = Some(compute_segments(rows));
        if let Some(integral) = compute_integral(rows) {
            metrics.pss_integral_kib_s = Some(integral.integral_kib_s);
            metrics.pss_integral_duration_s = Some(integral.duration_s);
            metrics.pss_integral_mean_pss_kib = Some(integral.mean_pss_kib);
        }
        metrics.growth = compute_growth(rows);
    }
    if let Some(timeline) = timeline {
        metrics.timeline_entries = Some(
            timeline
                .entries
                .iter()
                .map(|entry| TimelineMetric {
                    request_index: entry.request_index,
                    last_turn: entry.last_turn,
                    request_marker: entry.request_marker.clone(),
                    response_marker: entry.response_marker.clone(),
                    request_bytes: entry.request_bytes,
                    response_bytes: entry.response_bytes,
                    request_path: entry.path.clone(),
                })
                .collect(),
        );
        metrics.timeline_extra_indices = Some(
            timeline
                .extras
                .iter()
                .map(|extra| (extra.turn, extra.entry.request_index))
                .collect(),
        );
        metrics.timeline_extra_turns =
            Some(timeline.extras.iter().map(|extra| extra.turn).collect());
    }
    metrics
}

fn metrics_to_json(metrics: &Metrics) -> Value {
    json!({
        "arm": metrics.arm,
        "node_options": metrics.node_options,
        "turns_requested": metrics.workload.turns_requested,
        "lines_per_response": metrics.workload.lines_per_response,
        "max_prompt_tokens_env": metrics.workload.max_prompt_tokens_env,
        "max_output_tokens_env": metrics.workload.max_output_tokens_env,
        "model": metrics.workload.model,
        "provider": metrics.workload.provider,
        "host": metrics.workload.host,
        "settle_s": metrics.workload.settle_s,
        "arm_limit_seconds": metrics.workload.arm_limit_seconds,
        "elapsed_s": metrics.elapsed_s,
        "peak_pss_kib": metrics.peak_pss_kib,
        "peak_pss_anon_kib": metrics.peak_pss_anon_kib,
        "peak_pss_file_kib": metrics.peak_pss_file_kib,
        "peak_rss_kib": metrics.peak_rss_kib,
        "last_turn_pss_kib": metrics.last_turn_pss_kib,
        "baseline_pss_kib": metrics.baseline_pss_kib,
        "baseline_rss_kib": metrics.baseline_rss_kib,
        "pss_sampled_integral_kib_s": metrics.pss_integral_kib_s,
        "pss_sampled_integral_duration_s": metrics.pss_integral_duration_s,
        "pss_sampled_integral_mean_pss_kib": metrics.pss_integral_mean_pss_kib,
        "segments": metrics.segments.as_ref().map(|segments| {
            segments.iter().map(SegmentMetric::to_json).collect::<Vec<_>>()
        }),
        "memory_growth_after_turn_200": metrics.growth.as_ref().map(GrowthMetric::to_json),
        "visible_markers_observed": metrics.markers_observed,
        "timeline_entry_count": metrics.timeline_entries.as_ref().map(|v| v.len()),
        "extra_provider_request_indices": metrics.timeline_extra_indices,
        "extra_provider_request_turns": metrics.timeline_extra_turns,
    })
}

pub struct AnalyzedReport {
    pub output: Value,
    pub metrics: Metrics,
    pub missing: Vec<String>,
    pub mismatches: Vec<String>,
    pub complete: bool,
    pub valid: bool,
    pub status: String,
}

fn finish_report(
    label: &str,
    groups: BTreeMap<&'static str, Group>,
    metrics: Metrics,
) -> AnalyzedReport {
    let mut checks = Map::new();
    let mut missing_set = BTreeSet::new();
    let mut mismatch_set = BTreeSet::new();
    for (name, group) in &groups {
        checks.insert((*name).to_string(), group.to_json());
        missing_set.extend(group.missing.iter().cloned());
        mismatch_set.extend(group.mismatches.iter().cloned());
    }
    let all_missing: Vec<String> = missing_set.into_iter().collect();
    let all_mismatches: Vec<String> = mismatch_set.into_iter().collect();
    let complete = all_missing.is_empty();
    let valid = complete && all_mismatches.is_empty();
    let status = if !all_mismatches.is_empty() {
        "invalid"
    } else if !all_missing.is_empty() {
        "incomplete"
    } else {
        "valid"
    };
    let output = json!({
        "label": label,
        "status": status,
        "complete": complete,
        "valid": valid,
        "checks_ok": valid,
        "missing_checks": all_missing,
        "mismatches": all_mismatches,
        "checks": Value::Object(checks),
        "metrics": metrics_to_json(&metrics),
    });
    AnalyzedReport {
        output,
        metrics,
        missing: all_missing,
        mismatches: all_mismatches,
        complete,
        valid,
        status: status.to_string(),
    }
}

pub fn rejected_report(label: &str, reason: &str) -> AnalyzedReport {
    let mut group = Group::new();
    group.bad(reason);
    let mut groups = BTreeMap::new();
    groups.insert("input", group);
    finish_report(label, groups, Metrics::default())
}

pub fn analyze_value(label: &str, value: &Value) -> AnalyzedReport {
    let mut groups: BTreeMap<&'static str, Group> = BTreeMap::new();
    let Some(root) = value.as_object() else {
        let mut group = Group::new();
        group.bad(format!("report: expected JSON object, got {}", kind(value)));
        groups.insert("input", group);
        return finish_report(label, groups, Metrics::default());
    };

    let mut source = Group::new();
    validate_source_identity(root, &mut source);
    groups.insert("source_identity", source);

    let mut rows_group = Group::new();
    let rows = parse_rows(root, &mut rows_group);
    groups.insert("rows_and_turns", rows_group);

    // Re-run workload with rows now available.
    let mut workload_group = Group::new();
    let workload = validate_workload(root, rows.as_deref(), &mut workload_group);
    groups.insert("workload", workload_group);

    let mut markers_group = Group::new();
    let markers = validate_markers(root, rows.as_deref(), &mut markers_group);
    groups.insert("markers", markers_group);

    let mut timeline_group = Group::new();
    let timeline = parse_timeline(root, rows.as_deref(), &mut timeline_group);
    groups.insert("timeline_delivery", timeline_group);

    let mut compaction_group = Group::new();
    let _compaction = validate_compaction(
        root,
        rows.as_deref(),
        timeline.as_ref(),
        &mut compaction_group,
    );
    groups.insert("compaction_and_truncations", compaction_group);

    let mut counts_group = Group::new();
    let _counts = validate_counts(
        root,
        rows.as_deref(),
        timeline.as_ref(),
        &markers,
        &mut counts_group,
    );
    groups.insert("counts_and_accounting", counts_group);

    let mut exit_group = Group::new();
    validate_exit(root, &mut exit_group);
    groups.insert("exit_and_integrity", exit_group);

    let mut memory_group = Group::new();
    let _memory = validate_memory(root, rows.as_deref(), timeline.as_ref(), &mut memory_group);
    groups.insert("memory_samples", memory_group);

    let mut segments_group = Group::new();
    let _segments = validate_segments(rows.as_deref(), &mut segments_group);
    groups.insert("per_100_turn_segments", segments_group);

    let mut integral_group = Group::new();
    let _integral = validate_integral(rows.as_deref(), &mut integral_group);
    groups.insert("pss_sampled_integral", integral_group);

    let mut growth_group = Group::new();
    let _growth = validate_growth(rows.as_deref(), &mut growth_group);
    groups.insert("memory_growth_after_turn_200", growth_group);

    let metrics = extract_metrics(root, rows.as_ref(), timeline.as_ref(), &workload, &markers);
    let mut analyzed = finish_report(label, groups, metrics);
    if label.is_empty() {
        // The CLI supplies a sanitized nonempty label; keep library calls
        // deterministic for direct users as well.
        if let Some(obj) = analyzed.output.as_object_mut() {
            obj.insert("label".to_string(), json!("report.json"));
        }
    }
    analyzed
}

fn delta_json(base: Option<f64>, other: Option<f64>) -> Option<Value> {
    let (base, other) = (base?, other?);
    let delta = other - base;
    let percent = if base != 0.0 {
        Some((delta / base * 100.0 * 1000.0).round() / 1000.0)
    } else {
        None
    };
    Some(json!({
        "baseline": base,
        "comparison": other,
        "delta": (delta * 1000.0).round() / 1000.0,
        "percent_delta": percent,
    }))
}

fn compare_metrics(base: &Metrics, other: &Metrics, g: &mut Group) {
    let fields: [(&str, Option<f64>, Option<f64>); 12] = [
        ("elapsed_s", base.elapsed_s, other.elapsed_s),
        (
            "peak_pss_kib",
            base.peak_pss_kib.map(|v| v as f64),
            other.peak_pss_kib.map(|v| v as f64),
        ),
        (
            "peak_pss_anon_kib",
            base.peak_pss_anon_kib.map(|v| v as f64),
            other.peak_pss_anon_kib.map(|v| v as f64),
        ),
        (
            "peak_pss_file_kib",
            base.peak_pss_file_kib.map(|v| v as f64),
            other.peak_pss_file_kib.map(|v| v as f64),
        ),
        (
            "peak_rss_kib",
            base.peak_rss_kib.map(|v| v as f64),
            other.peak_rss_kib.map(|v| v as f64),
        ),
        (
            "last_turn_pss_kib",
            base.last_turn_pss_kib.map(|v| v as f64),
            other.last_turn_pss_kib.map(|v| v as f64),
        ),
        (
            "pss_sampled_integral_kib_s",
            base.pss_integral_kib_s,
            other.pss_integral_kib_s,
        ),
        (
            "pss_sampled_integral_mean_pss_kib",
            base.pss_integral_mean_pss_kib,
            other.pss_integral_mean_pss_kib,
        ),
        (
            "memory_growth_after_turn_200_pss_growth_kib",
            base.growth.as_ref().map(|v| v.pss_growth_kib as f64),
            other.growth.as_ref().map(|v| v.pss_growth_kib as f64),
        ),
        (
            "memory_growth_after_turn_200_anchor_pss_kib",
            base.growth.as_ref().map(|v| v.anchor_pss_kib as f64),
            other.growth.as_ref().map(|v| v.anchor_pss_kib as f64),
        ),
        (
            "memory_growth_after_turn_200_peak_pss_growth_kib",
            base.growth.as_ref().map(|v| v.peak_pss_growth_kib as f64),
            other.growth.as_ref().map(|v| v.peak_pss_growth_kib as f64),
        ),
        (
            "memory_growth_after_turn_200_elapsed_after_s",
            base.growth.as_ref().map(|v| v.elapsed_after_turn_200_s),
            other.growth.as_ref().map(|v| v.elapsed_after_turn_200_s),
        ),
    ];
    let mut all = Map::new();
    for (name, base_value, other_value) in fields {
        match delta_json(base_value, other_value) {
            Some(value) => {
                all.insert(name.to_string(), value);
            }
            None => {
                if base_value.is_none() {
                    g.miss(format!("paired_deltas.{name}: baseline metric unavailable"));
                }
                if other_value.is_none() {
                    g.miss(format!(
                        "paired_deltas.{name}: comparison metric unavailable"
                    ));
                }
            }
        }
    }

    // Per-100-turn paired segment deltas.
    match (&base.segments, &other.segments) {
        (Some(base_segments), Some(other_segments))
            if base_segments.len() == other_segments.len() =>
        {
            let mut segments = Vec::new();
            for (b, o) in base_segments.iter().zip(other_segments.iter()) {
                let wall = delta_json(Some(b.wall_s), Some(o.wall_s));
                let sum_turn = delta_json(Some(b.sum_turn_elapsed_s), Some(o.sum_turn_elapsed_s));
                let p50 = delta_json(Some(b.p50_turn_latency_s), Some(o.p50_turn_latency_s));
                let p95 = delta_json(Some(b.p95_turn_latency_s), Some(o.p95_turn_latency_s));
                let peak = delta_json(Some(b.peak_pss_kib as f64), Some(o.peak_pss_kib as f64));
                segments.push(json!({
                    "from_turn": b.from_turn,
                    "to_turn": b.to_turn,
                    "turns": b.turns,
                    "wall_s": wall,
                    "sum_turn_elapsed_s": sum_turn,
                    "p50_turn_latency_s": p50,
                    "p95_turn_latency_s": p95,
                    "peak_pss_kib": peak,
                }));
            }
            all.insert("segments".to_string(), Value::Array(segments));
        }
        (None, _) => g.miss("paired_deltas.segments: baseline segments unavailable"),
        (_, None) => g.miss("paired_deltas.segments: comparison segments unavailable"),
        _ => g.bad("paired_deltas.segments: segment counts differ"),
    }

    g.set("metrics", Value::Object(all));
}

fn validate_match(base: &AnalyzedReport, other: &AnalyzedReport, g: &mut Group) {
    let base_workload = &base.metrics.workload;
    let other_workload = &other.metrics.workload;
    let mut config_mismatches = Vec::new();
    macro_rules! eq_opt {
        ($label:expr, $a:expr, $b:expr) => {
            match (&$a, &$b) {
                (Some(left), Some(right)) => {
                    if left != right {
                        g.bad(format!(
                            "matched.workload.{}: baseline {} != comparison {}",
                            $label,
                            short_value(&json!(left)),
                            short_value(&json!(right))
                        ));
                        config_mismatches.push($label.to_string());
                    }
                }
                (None, None) => g.miss(format!(
                    "matched.workload.{}: unavailable in both reports",
                    $label
                )),
                (None, _) => g.miss(format!("matched.workload.{}: baseline unavailable", $label)),
                (_, None) => g.miss(format!(
                    "matched.workload.{}: comparison unavailable",
                    $label
                )),
            }
        };
    }
    eq_opt!(
        "turns_requested",
        base_workload.turns_requested,
        other_workload.turns_requested
    );
    eq_opt!(
        "lines_per_response",
        base_workload.lines_per_response,
        other_workload.lines_per_response
    );
    eq_opt!(
        "max_prompt_tokens_env",
        base_workload.max_prompt_tokens_env,
        other_workload.max_prompt_tokens_env
    );
    eq_opt!(
        "max_output_tokens_env",
        base_workload.max_output_tokens_env,
        other_workload.max_output_tokens_env
    );
    eq_opt!("model", base_workload.model, other_workload.model);
    eq_opt!("provider", base_workload.provider, other_workload.provider);
    eq_opt!("host", base_workload.host, other_workload.host);
    eq_opt!("settle_s", base_workload.settle_s, other_workload.settle_s);
    eq_opt!(
        "arm_limit_seconds",
        base_workload.arm_limit_seconds,
        other_workload.arm_limit_seconds
    );
    eq_opt!(
        "row_fields",
        base_workload.row_fields,
        other_workload.row_fields
    );
    g.set("workload_config_equal", json!(config_mismatches.is_empty()));
    if !config_mismatches.is_empty() {
        g.set("workload_config_mismatch_fields", json!(config_mismatches));
    }

    // Same-turn marker and request/response byte matching.
    match (
        &base.metrics.row_request_bytes,
        &other.metrics.row_request_bytes,
        &base.metrics.row_response_bytes,
        &other.metrics.row_response_bytes,
        &base.metrics.row_request_markers,
        &other.metrics.row_request_markers,
        &base.metrics.row_response_markers,
        &other.metrics.row_response_markers,
        &base.metrics.row_visible_markers,
        &other.metrics.row_visible_markers,
    ) {
        (
            Some(base_req),
            Some(other_req),
            Some(base_resp),
            Some(other_resp),
            Some(base_req_markers),
            Some(other_req_markers),
            Some(base_resp_markers),
            Some(other_resp_markers),
            Some(base_vis_markers),
            Some(other_vis_markers),
        ) => {
            if base_req.len() != EXPECTED_TURNS || other_req.len() != EXPECTED_TURNS {
                g.miss(format!(
                    "matched.same_turn_markers_and_bytes: expected 650 rows in both reports, got {} and {}",
                    base_req.len(),
                    other_req.len()
                ));
            } else {
                let mut request_byte_mismatch_turns = Vec::new();
                let mut response_byte_mismatch_turns = Vec::new();
                let mut marker_mismatch_turns = Vec::new();
                let mut timeline_ok = true;
                for turn in 0..EXPECTED_TURNS {
                    if base_req[turn] != other_req[turn] {
                        request_byte_mismatch_turns.push(turn);
                        timeline_ok = false;
                        g.bad(format!(
                            "matched.same_turn: turn {turn} request_bytes baseline {} != comparison {}",
                            base_req[turn], other_req[turn]
                        ));
                    }
                    if base_resp[turn] != other_resp[turn] {
                        response_byte_mismatch_turns.push(turn);
                        timeline_ok = false;
                        g.bad(format!(
                            "matched.same_turn: turn {turn} response_bytes baseline {} != comparison {}",
                            base_resp[turn], other_resp[turn]
                        ));
                    }
                    if base_req_markers[turn] != other_req_markers[turn]
                        || base_resp_markers[turn] != other_resp_markers[turn]
                        || base_vis_markers[turn] != other_vis_markers[turn]
                    {
                        marker_mismatch_turns.push(turn);
                        timeline_ok = false;
                        g.bad(format!(
                            "matched.same_turn: turn {turn} marker differs between reports"
                        ));
                    }
                }
                g.set(
                    "same_turn_markers_and_bytes_equal",
                    json!(
                        request_byte_mismatch_turns.is_empty()
                            && response_byte_mismatch_turns.is_empty()
                            && marker_mismatch_turns.is_empty()
                    ),
                );
                g.set(
                    "request_bytes_mismatch_turns",
                    json!(request_byte_mismatch_turns),
                );
                g.set(
                    "response_bytes_mismatch_turns",
                    json!(response_byte_mismatch_turns),
                );
                g.set("marker_mismatch_turns", json!(marker_mismatch_turns));
                g.set("same_turn_turns_compared", json!(EXPECTED_TURNS));
                if timeline_ok {
                    g.set("same_turn_matches_650", json!(true));
                }
            }
        }
        _ => {
            g.miss(
                "matched.same_turn_markers_and_bytes: baseline or comparison rows/metrics unavailable",
            );
        }
    }

    // Timeline request/response byte and marker matching by request index/turn.
    match (
        &base.metrics.timeline_entries,
        &other.metrics.timeline_entries,
    ) {
        (Some(base_entries), Some(other_entries)) => {
            if base_entries.len() != other_entries.len() {
                g.bad(format!(
                    "matched.timeline: baseline {} entries != comparison {} entries",
                    base_entries.len(),
                    other_entries.len()
                ));
            } else {
                let mut mismatches = Vec::new();
                for (index, (b, o)) in base_entries.iter().zip(other_entries.iter()).enumerate() {
                    if b.request_index != o.request_index
                        || b.last_turn != o.last_turn
                        || b.request_marker != o.request_marker
                        || b.response_marker != o.response_marker
                        || b.request_bytes != o.request_bytes
                        || b.response_bytes != o.response_bytes
                        || b.request_path != o.request_path
                    {
                        mismatches.push(index);
                        g.bad(format!(
                            "matched.timeline: entry {index} differs between reports"
                        ));
                    }
                }
                g.set("timeline_entries_equal", json!(mismatches.is_empty()));
                g.set("timeline_mismatch_entry_indices", json!(mismatches));
            }
        }
        (None, _) => g.miss("matched.timeline: baseline timeline metrics unavailable"),
        (_, None) => g.miss("matched.timeline: comparison timeline metrics unavailable"),
    }

    // Compaction/truncation accounting matching.
    match (
        &base.metrics.compaction_event_counts,
        &other.metrics.compaction_event_counts,
        &base.metrics.drops,
        &other.metrics.drops,
        &base.metrics.timeline_extra_indices,
        &other.metrics.timeline_extra_indices,
    ) {
        (
            Some(base_counts),
            Some(other_counts),
            Some(base_drops),
            Some(other_drops),
            Some(base_extras),
            Some(other_extras),
        ) => {
            if base_counts != other_counts {
                g.bad(format!(
                    "matched.compaction: event_counts baseline {} != comparison {}",
                    json!(base_counts),
                    json!(other_counts)
                ));
            }
            if base_drops != other_drops {
                g.bad("matched.compaction: request-byte drop events differ between reports");
            }
            if base_extras != other_extras {
                g.bad(format!(
                    "matched.compaction: extra request indices baseline {:?} != comparison {:?}",
                    base_extras, other_extras
                ));
            }
            g.set(
                "compaction_and_truncation_equal",
                json!(
                    base_counts == other_counts
                        && base_drops == other_drops
                        && base_extras == other_extras
                ),
            );
            g.set("baseline_compaction_counts", json!(base_counts));
            g.set("comparison_compaction_counts", json!(other_counts));
        }
        _ => g.miss(
            "matched.compaction: compaction/timeline metrics unavailable in one or both reports",
        ),
    }
}

fn compare_reports(base: &AnalyzedReport, other: &AnalyzedReport) -> Value {
    let mut match_group = Group::new();
    validate_match(base, other, &mut match_group);
    let mut delta_group = Group::new();
    compare_metrics(&base.metrics, &other.metrics, &mut delta_group);

    let matched_ok = match_group.ok();
    let delta_ok = delta_group.ok();
    json!({
        "baseline": base.output.get("label").cloned().unwrap_or(Value::Null),
        "comparison": other.output.get("label").cloned().unwrap_or(Value::Null),
        "comparison_arm": other.metrics.arm,
        "comparison_node_options": other.metrics.node_options,
        "matched": {
            "ok": matched_ok,
            "status": if !match_group.missing.is_empty() {
                "incomplete"
            } else if !match_group.mismatches.is_empty() {
                "invalid"
            } else {
                "valid"
            },
            "missing": match_group.missing.iter().cloned().collect::<Vec<_>>(),
            "mismatches": match_group.mismatches.iter().cloned().collect::<Vec<_>>(),
            "details": Value::Object(match_group.details.clone()),
        },
        "paired_deltas": {
            "ok": delta_ok,
            "status": if !delta_group.missing.is_empty() {
                "incomplete"
            } else if !delta_group.mismatches.is_empty() {
                "invalid"
            } else {
                "valid"
            },
            "missing": delta_group.missing.iter().cloned().collect::<Vec<_>>(),
            "mismatches": delta_group.mismatches.iter().cloned().collect::<Vec<_>>(),
            "note": "descriptive paired differences versus baseline only; no win or policy preference is claimed",
            "details": Value::Object(delta_group.details.clone()),
        },
        "wins_claimed": false,
        "winner": Value::Null,
    })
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
        // Bearer tokens (case-insensitive "bearer" followed by whitespace).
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
        // Sensitive KEY=value assignments (HOME=, TOKEN=, KEY=, SECRET=,
        // PASSWORD= and variants). Look back at the identifier we already
        // emitted; handle the common simple case from the current index.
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
                // Remove the already-emitted sensitive name as well as its
                // value, so the output cannot contain "HOME=" or "TOKEN=".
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

pub fn build_document(reports: &[AnalyzedReport]) -> Value {
    let mut comparisons = Vec::new();
    for other in reports.iter().skip(1) {
        if let Some(base) = reports.first() {
            comparisons.push(compare_reports(base, other));
        }
    }
    let any_report_mismatch = reports.iter().any(|report| !report.mismatches.is_empty());
    let any_report_missing = reports.iter().any(|report| !report.missing.is_empty());
    let any_comparison_mismatch = comparisons.iter().any(|comparison| {
        ["matched", "paired_deltas"].iter().any(|part| {
            comparison
                .get(*part)
                .and_then(|v| v.get("mismatches"))
                .and_then(Value::as_array)
                .map(|items| !items.is_empty())
                .unwrap_or(false)
        })
    });
    let any_comparison_missing = comparisons.iter().any(|comparison| {
        comparison
            .get("matched")
            .and_then(|v| v.get("missing"))
            .and_then(Value::as_array)
            .map(|a| !a.is_empty())
            .unwrap_or(false)
            || comparison
                .get("paired_deltas")
                .and_then(|v| v.get("missing"))
                .and_then(Value::as_array)
                .map(|a| !a.is_empty())
                .unwrap_or(false)
    });
    let invalid = any_report_mismatch || any_comparison_mismatch;
    let incomplete = any_report_missing || any_comparison_missing;
    let status = if invalid {
        "invalid"
    } else if incomplete {
        "incomplete"
    } else {
        "valid"
    };
    let reports_out: Vec<Value> = reports.iter().map(|report| report.output.clone()).collect();
    let mut document = json!({
        "schema": "ozma.j12.timeline.v1",
        "tool": "ozma-j12-timeline",
        "mode": "offline_sustained_650_independent_validation_and_comparison",
        "status": status,
        "complete": !incomplete,
        "valid": !invalid && !incomplete,
        "wins_claimed": false,
        "winner": Value::Null,
        "claims_note": "Descriptive independent validation and paired deltas only; no policy win or preference is claimed.",
        "expected_shape": {
            "turns": EXPECTED_TURNS,
            "lines_per_response": EXPECTED_LINES,
            "max_prompt_tokens": EXPECTED_MAX_PROMPT_TOKENS,
            "max_output_tokens": EXPECTED_MAX_OUTPUT_TOKENS,
            "compaction_extra_requests": EXPECTED_EXTRA_COMPACTION_REQUESTS,
            "compaction_start_events": EXPECTED_COMPACTION_START_EVENTS,
            "compaction_complete_events": EXPECTED_COMPACTION_COMPLETE_EVENTS,
            "compaction_session_events": EXPECTED_COMPACTION_SESSION_EVENTS,
            "truncation_events": EXPECTED_TRUNCATION_EVENTS,
            "all_session_events": EXPECTED_ALL_SESSION_EVENTS,
        },
        "reports": reports_out,
        "comparisons": comparisons,
    });
    sanitize_value(&mut document);
    document
}

pub fn analyze_texts(inputs: &[(String, String)]) -> Value {
    let mut reports = Vec::new();
    let mut used_labels: BTreeMap<String, usize> = BTreeMap::new();
    for (raw_label, text) in inputs {
        let mut label = sanitize_text(raw_label);
        if label.is_empty() {
            label = "report.json".to_string();
        }
        let count = used_labels.entry(label.clone()).or_insert(0);
        *count += 1;
        if *count > 1 {
            label = format!("{label}#{count}");
        }
        match serde_json::from_str::<Value>(text) {
            Ok(value) => reports.push(analyze_value(&label, &value)),
            Err(error) => reports.push(rejected_report(
                &label,
                &format!("report: invalid JSON ({error})"),
            )),
        }
    }
    build_document(&reports)
}
