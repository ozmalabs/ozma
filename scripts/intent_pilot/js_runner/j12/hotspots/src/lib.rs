use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Map, Value};

pub const FACTS_SCHEMA: &str = "ozma-js-j12-hotspots-facts/1";
pub const REPORT_SCHEMA: &str = "ozma-js-j12-hotspots-report/1";
pub const DECISION_SCHEMA: &str = "ozma-js-j12-hotspots-decision/1";

const ARMS: [&str; 2] = ["loader_default", "loader_optimize"];
const MAX_REGION_BYTES_FOR_REUSE: u64 = 4096;

const FORBIDDEN_EVIDENCE_SUBSTRINGS: [&str; 15] = [
    "/tmp",
    "/home",
    "/applications",
    "node_modules",
    "file://",
    "CTXMARK",
    "ENDREPLY",
    "const record_",
    "generate a sample",
    "SECRET_PROMPT",
    "DO_NOT_LEAK",
    "```",
    "function ",
    "const ",
    "let ",
];

fn valid_node_kind(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b == b'_' || b.is_ascii_digit())
}

fn valid_builtin_label(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':'))
}

fn valid_region_id(value: &str) -> bool {
    let parts: Vec<&str> = value.split(':').collect();
    if parts.len() != 5 {
        return false;
    }
    valid_node_kind(parts[0])
        && parts[1..]
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
}

fn valid_hex_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn needle<'a>(value: &'a Value, key: &str) -> Result<&'a Value, String> {
    value.get(key).ok_or_else(|| format!("missing field {key}"))
}

fn req_obj<'a>(value: &'a Value, key: &str) -> Result<&'a Map<String, Value>, String> {
    needle(value, key)?
        .as_object()
        .ok_or_else(|| format!("field {key} must be an object"))
}

fn req_arr<'a>(value: &'a Value, key: &str) -> Result<&'a Vec<Value>, String> {
    needle(value, key)?
        .as_array()
        .ok_or_else(|| format!("field {key} must be an array"))
}

fn req_str<'a>(value: &'a Value, key: &str) -> Result<&'a str, String> {
    needle(value, key)?
        .as_str()
        .ok_or_else(|| format!("field {key} must be a string"))
}

fn req_u64(value: &Value, key: &str) -> Result<u64, String> {
    needle(value, key)?
        .as_u64()
        .ok_or_else(|| format!("field {key} must be a non-negative integer"))
}

fn req_bool(value: &Value, key: &str) -> Result<bool, String> {
    needle(value, key)?
        .as_bool()
        .ok_or_else(|| format!("field {key} must be a boolean"))
}

fn parse_count_map(
    value: &Value,
    key: &str,
    validate_key: fn(&str) -> bool,
    label: &str,
) -> Result<BTreeMap<String, u64>, String> {
    let map = req_obj(value, key)?;
    let mut out = BTreeMap::new();
    for (name, raw) in map {
        if !validate_key(name) {
            return Err(format!("invalid {label} label in {key}"));
        }
        let count = raw
            .as_u64()
            .ok_or_else(|| format!("count for {label} in {key} must be an integer"))?;
        out.insert(name.clone(), count);
    }
    Ok(out)
}

fn parse_arm_u64(value: &Value, key: &str) -> Result<BTreeMap<String, u64>, String> {
    let map = req_obj(value, key)?;
    let mut out = BTreeMap::new();
    for arm in ARMS {
        let count = map
            .get(arm)
            .and_then(Value::as_u64)
            .ok_or_else(|| format!("field {key}.{arm} must be a non-negative integer"))?;
        out.insert(arm.to_string(), count);
    }
    if map.len() != ARMS.len() {
        return Err(format!(
            "field {key} must contain exactly the two fixed arms"
        ));
    }
    Ok(out)
}

fn parse_arm_bool(value: &Value, key: &str) -> Result<BTreeMap<String, bool>, String> {
    let map = req_obj(value, key)?;
    let mut out = BTreeMap::new();
    for arm in ARMS {
        let flag = map
            .get(arm)
            .and_then(Value::as_bool)
            .ok_or_else(|| format!("field {key}.{arm} must be a boolean"))?;
        out.insert(arm.to_string(), flag);
    }
    if map.len() != ARMS.len() {
        return Err(format!(
            "field {key} must contain exactly the two fixed arms"
        ));
    }
    Ok(out)
}

#[derive(Clone)]
struct Position {
    line: u64,
    column: u64,
    byte_offset: u64,
    line_utf16_units: u64,
    line_utf8_bytes: u64,
    utf16_byte_delta: u64,
    node_kind: String,
    node_named: bool,
    named_node_kind: String,
    node_start_line: u64,
    node_start_column: u64,
    on_node_start: bool,
    primary_region_id: String,
    enclosing_region_ids: Vec<String>,
    clean: bool,
    samples: BTreeMap<String, u64>,
    segments: BTreeMap<String, u64>,
    repeated: BTreeMap<String, bool>,
}

#[derive(Clone)]
struct Region {
    region_id: String,
    region_kind: String,
    start_line: u64,
    start_column: u64,
    end_line: u64,
    end_column: u64,
    utf8_bytes: u64,
    clean: bool,
    evidence_complete: bool,
    enclosing_region_ids: Vec<String>,
    named_node_count: u64,
    total_node_count: u64,
    unnamed_node_count: u64,
    node_kinds: BTreeMap<String, u64>,
    loop_count: u64,
    loop_kinds: BTreeMap<String, u64>,
    max_loop_nesting: u64,
    allocation_count: u64,
    allocation_kinds: BTreeMap<String, u64>,
    nested_function_count: u64,
    builtin_operations: BTreeMap<String, u64>,
    builtin_operation_total: u64,
    call_expression_count: u64,
    call_callee_kinds: BTreeMap<String, u64>,
    new_expression_count: u64,
    member_expression_count: u64,
    subscript_expression_count: u64,
    dynamic_boundaries: BTreeMap<String, u64>,
    dynamic_boundary_total: u64,
    dynamic_boundary_flags: Vec<String>,
}

struct Inputs {
    report_sha256: String,
    report_schema: String,
    source_sha256: String,
    source_bytes: u64,
    source_lines: u64,
    parser_has_error: bool,
    parser_error_nodes: u64,
    parser_missing_nodes: u64,
    parser_nodes_total: u64,
    parser_named_nodes_total: u64,
    mapping_cdp_line_base: u64,
    positions_resolved: u64,
    regions_resolved: u64,
    app_js_samples: BTreeMap<String, u64>,
    segments_closed: BTreeMap<String, u64>,
    positions: Vec<Position>,
    regions: BTreeMap<String, Region>,
    pattern_ids: Vec<String>,
    pattern_gate_basis: String,
}

fn parse_ids(value: &Value, key: &str) -> Result<Vec<String>, String> {
    let array = req_arr(value, key)?;
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for item in array {
        let text = item
            .as_str()
            .ok_or_else(|| format!("{key} entries must be strings"))?;
        if !valid_region_id(text) || !seen.insert(text.to_string()) {
            return Err(format!("{key} contains an invalid or duplicate region id"));
        }
        out.push(text.to_string());
    }
    Ok(out)
}

fn parse_inputs(facts: &Value) -> Result<Inputs, String> {
    let schema = req_str(facts, "schema")?;
    if schema != FACTS_SCHEMA {
        return Err("unexpected facts schema".to_string());
    }
    let report = req_obj(facts, "report")?;
    let report_value = Value::Object(report.clone());
    let report_schema = req_str(&report_value, "schema")?.to_string();
    if report_schema != "ozma-js-j12-profiling-report/1" {
        return Err("unexpected profiling report schema".to_string());
    }
    let report_sha256 = req_str(&report_value, "sha256")?.to_string();
    if !valid_hex_sha256(&report_sha256) {
        return Err("invalid report sha256".to_string());
    }

    let source = req_obj(facts, "source")?;
    let source_value = Value::Object(source.clone());
    let source_label = req_str(&source_value, "label")?;
    if source_label != "app_bundle" {
        return Err("source label must be app_bundle".to_string());
    }
    let source_sha256 = req_str(&source_value, "sha256")?.to_string();
    if !valid_hex_sha256(&source_sha256) {
        return Err("invalid source sha256".to_string());
    }
    let source_bytes = req_u64(&source_value, "bytes")?;
    let source_lines = req_u64(&source_value, "lines")?;
    if source_bytes == 0 || source_lines == 0 {
        return Err("source byte and line counts must be positive".to_string());
    }

    let parser = req_obj(facts, "parser")?;
    let parser_value = Value::Object(parser.clone());
    if req_str(&parser_value, "api")? != "ozagia.index.js_bindings.parse" {
        return Err("unexpected parser api".to_string());
    }
    if req_str(&parser_value, "suffix")? != ".js" {
        return Err("unexpected parser suffix".to_string());
    }
    let parser_has_error = req_bool(&parser_value, "root_has_error")?;
    let parser_error_nodes = req_u64(&parser_value, "error_nodes")?;
    let parser_missing_nodes = req_u64(&parser_value, "missing_nodes")?;
    let parser_nodes_total = req_u64(&parser_value, "nodes_total")?;
    let parser_named_nodes_total = req_u64(&parser_value, "named_nodes_total")?;

    let mapping = req_obj(facts, "mapping")?;
    let mapping_value = Value::Object(mapping.clone());
    let mapping_cdp_line_base = req_u64(&mapping_value, "cdp_line_base")?;
    if mapping_cdp_line_base != 0 {
        return Err("cdp line base must be zero".to_string());
    }
    if !req_bool(&mapping_value, "report_line_is_cdp_plus_one")? {
        return Err("report line must be CDP line plus one".to_string());
    }
    if req_str(&mapping_value, "column_encoding")? != "utf-16" {
        return Err("column encoding must be utf-16".to_string());
    }
    if !req_bool(&mapping_value, "utf16_byte_correction")? {
        return Err("utf16 byte correction must be enabled".to_string());
    }
    let positions_resolved = req_u64(&mapping_value, "positions_resolved")?;
    let regions_resolved = req_u64(&mapping_value, "regions_resolved")?;

    let arms = req_obj(facts, "arms")?;
    let mut app_js_samples = BTreeMap::new();
    let mut segments_closed = BTreeMap::new();
    for arm in ARMS {
        let arm_value = arms.get(arm).ok_or_else(|| format!("missing arm {arm}"))?;
        let arm_obj = arm_value
            .as_object()
            .ok_or_else(|| format!("arm {arm} must be an object"))?;
        let arm_typed = Value::Object(arm_obj.clone());
        let samples = req_u64(&arm_typed, "app_js_samples")?;
        if samples == 0 {
            return Err(format!("arm {arm} app_js_samples must be positive"));
        }
        let segments = req_u64(&arm_typed, "segments_closed")?;
        if segments == 0 {
            return Err(format!("arm {arm} segments_closed must be positive"));
        }
        app_js_samples.insert(arm.to_string(), samples);
        segments_closed.insert(arm.to_string(), segments);
    }
    if arms.len() != ARMS.len() {
        return Err("arms must contain exactly the two fixed arms".to_string());
    }

    let gate = req_obj(facts, "pattern_gate")?;
    let gate_value = Value::Object(gate.clone());
    let supplied = req_bool(&gate_value, "exact_existing_graph_patterns_supplied")?;
    let catalog_status = req_str(&gate_value, "catalog_status")?;
    if catalog_status != "unavailable" {
        return Err("unsupported existing graph pattern catalog status".to_string());
    }
    let catalog_verifier = req_str(&gate_value, "catalog_verifier")?;
    if catalog_verifier != "none" {
        return Err("unsupported existing graph pattern catalog verifier".to_string());
    }
    let exhaustive_search_performed = req_bool(&gate_value, "exhaustive_search_performed")?;
    if exhaustive_search_performed {
        return Err("unsupported exhaustive existing graph pattern search claim".to_string());
    }
    let pattern_gate_basis = req_str(&gate_value, "basis")?.to_string();
    let pattern_ids = parse_ids(&gate_value, "matched_pattern_ids")?;
    if !pattern_ids.is_empty() {
        return Err(
            "nonempty matched pattern ids require a rust catalog verifier and are rejected"
                .to_string(),
        );
    }
    if supplied {
        return Err(
            "unsupported exact existing graph pattern catalog claim: catalog is unavailable"
                .to_string(),
        );
    }

    let positions_array = req_arr(facts, "positions")?;
    if positions_array.is_empty() {
        return Err("positions must not be empty".to_string());
    }
    if positions_array.len() as u64 != positions_resolved {
        return Err("positions_resolved does not match positions length".to_string());
    }
    let mut positions = Vec::new();
    let mut position_keys = BTreeSet::new();
    for raw in positions_array {
        let obj = raw
            .as_object()
            .ok_or_else(|| "position entry must be an object".to_string())?;
        let value = Value::Object(obj.clone());
        let line = req_u64(&value, "line")?;
        let column = req_u64(&value, "column")?;
        if line == 0 || column == 0 {
            return Err("position coordinates must be one-based positive integers".to_string());
        }
        if !position_keys.insert((line, column)) {
            return Err("duplicate position coordinate".to_string());
        }
        let node_kind = req_str(&value, "node_kind")?.to_string();
        if !valid_node_kind(&node_kind) {
            return Err("invalid position node kind".to_string());
        }
        let node_named = req_bool(&value, "node_named")?;
        let named_node_kind = req_str(&value, "named_node_kind")?.to_string();
        if !valid_node_kind(&named_node_kind) {
            return Err("invalid named position node kind".to_string());
        }
        let primary_region_id = req_str(&value, "primary_region_id")?.to_string();
        if !valid_region_id(&primary_region_id) {
            return Err("invalid primary region id".to_string());
        }
        let enclosing_region_ids = parse_ids(&value, "enclosing_region_ids")?;
        if !enclosing_region_ids
            .iter()
            .any(|item| item == &primary_region_id)
        {
            return Err("enclosing region ids must include primary region id".to_string());
        }
        let clean = req_bool(&value, "clean")?;
        positions.push(Position {
            line,
            column,
            byte_offset: req_u64(&value, "byte_offset")?,
            line_utf16_units: req_u64(&value, "line_utf16_units")?,
            line_utf8_bytes: req_u64(&value, "line_utf8_bytes")?,
            utf16_byte_delta: req_u64(&value, "utf16_byte_delta")?,
            node_kind,
            node_named,
            named_node_kind,
            node_start_line: req_u64(&value, "node_start_line")?,
            node_start_column: req_u64(&value, "node_start_column")?,
            on_node_start: req_bool(&value, "on_node_start")?,
            primary_region_id,
            enclosing_region_ids,
            clean,
            samples: parse_arm_u64(&value, "arm_samples")?,
            segments: parse_arm_u64(&value, "arm_segments_present")?,
            repeated: parse_arm_bool(&value, "arm_repeated")?,
        });
    }

    let regions_array = req_arr(facts, "regions")?;
    if regions_array.is_empty() {
        return Err("regions must not be empty".to_string());
    }
    if regions_array.len() as u64 != regions_resolved {
        return Err("regions_resolved does not match regions length".to_string());
    }
    let mut regions = BTreeMap::new();
    for raw in regions_array {
        let obj = raw
            .as_object()
            .ok_or_else(|| "region entry must be an object".to_string())?;
        let value = Value::Object(obj.clone());
        let region_id = req_str(&value, "region_id")?.to_string();
        if !valid_region_id(&region_id) || regions.contains_key(&region_id) {
            return Err("invalid or duplicate region id".to_string());
        }
        let region_kind = req_str(&value, "region_kind")?.to_string();
        if !valid_node_kind(&region_kind) {
            return Err("invalid region kind".to_string());
        }
        let start_line = req_u64(&value, "start_line")?;
        let start_column = req_u64(&value, "start_column")?;
        let end_line = req_u64(&value, "end_line")?;
        let end_column = req_u64(&value, "end_column")?;
        if start_line == 0 || start_column == 0 || end_line == 0 || end_column == 0 {
            return Err("region coordinates must be one-based positive integers".to_string());
        }
        let flags_raw = req_arr(&value, "dynamic_boundary_flags")?;
        let mut dynamic_boundary_flags = Vec::new();
        for item in flags_raw {
            let label = item
                .as_str()
                .ok_or_else(|| "dynamic boundary flags must be strings".to_string())?;
            if !valid_node_kind(label) {
                return Err("invalid dynamic boundary flag".to_string());
            }
            dynamic_boundary_flags.push(label.to_string());
        }
        let region = Region {
            region_id: region_id.clone(),
            region_kind,
            start_line,
            start_column,
            end_line,
            end_column,
            utf8_bytes: req_u64(&value, "utf8_bytes")?,
            clean: req_bool(&value, "clean")?,
            evidence_complete: req_bool(&value, "evidence_complete")?,
            enclosing_region_ids: parse_ids(&value, "enclosing_region_ids")?,
            named_node_count: req_u64(&value, "named_node_count")?,
            total_node_count: req_u64(&value, "total_node_count")?,
            unnamed_node_count: req_u64(&value, "unnamed_node_count")?,
            node_kinds: parse_count_map(&value, "node_kinds", valid_node_kind, "node kind")?,
            loop_count: req_u64(&value, "loop_count")?,
            loop_kinds: parse_count_map(&value, "loop_kinds", valid_node_kind, "loop kind")?,
            max_loop_nesting: req_u64(&value, "max_loop_nesting")?,
            allocation_count: req_u64(&value, "allocation_count")?,
            allocation_kinds: parse_count_map(
                &value,
                "allocation_kinds",
                valid_node_kind,
                "allocation kind",
            )?,
            nested_function_count: req_u64(&value, "nested_function_count")?,
            builtin_operations: parse_count_map(
                &value,
                "builtin_operations",
                valid_builtin_label,
                "builtin operation",
            )?,
            builtin_operation_total: req_u64(&value, "builtin_operation_total")?,
            call_expression_count: req_u64(&value, "call_expression_count")?,
            call_callee_kinds: parse_count_map(
                &value,
                "call_callee_kinds",
                valid_node_kind,
                "callee kind",
            )?,
            new_expression_count: req_u64(&value, "new_expression_count")?,
            member_expression_count: req_u64(&value, "member_expression_count")?,
            subscript_expression_count: req_u64(&value, "subscript_expression_count")?,
            dynamic_boundaries: parse_count_map(
                &value,
                "dynamic_boundaries",
                valid_node_kind,
                "dynamic boundary",
            )?,
            dynamic_boundary_total: req_u64(&value, "dynamic_boundary_total")?,
            dynamic_boundary_flags,
        };
        if region.loop_count != region.loop_kinds.values().sum::<u64>() {
            return Err("loop_count does not match loop_kinds total".to_string());
        }
        if region.allocation_count != region.allocation_kinds.values().sum::<u64>() {
            return Err("allocation_count does not match allocation_kinds total".to_string());
        }
        if region.builtin_operation_total != region.builtin_operations.values().sum::<u64>() {
            return Err("builtin_operation_total does not match map total".to_string());
        }
        if region.dynamic_boundary_total != region.dynamic_boundaries.values().sum::<u64>() {
            return Err("dynamic_boundary_total does not match map total".to_string());
        }
        if region.named_node_count + region.unnamed_node_count != region.total_node_count {
            return Err("named and unnamed node counts must sum to total".to_string());
        }
        if region.named_node_count != region.node_kinds.values().sum::<u64>() {
            return Err("named_node_count does not match node_kinds total".to_string());
        }
        regions.insert(region_id, region);
    }

    for position in &positions {
        if !regions.contains_key(&position.primary_region_id) {
            return Err("position references an unknown primary region".to_string());
        }
    }

    Ok(Inputs {
        report_sha256,
        report_schema,
        source_sha256,
        source_bytes,
        source_lines,
        parser_has_error,
        parser_error_nodes,
        parser_missing_nodes,
        parser_nodes_total,
        parser_named_nodes_total,
        mapping_cdp_line_base,
        positions_resolved,
        regions_resolved,
        app_js_samples,
        segments_closed,
        positions,
        regions,
        pattern_ids,
        pattern_gate_basis,
    })
}

fn round4(value: f64) -> f64 {
    (value * 10_000.0).round() / 10_000.0
}

fn share(value: u64, denominator: u64) -> Value {
    if denominator == 0 {
        Value::Null
    } else {
        json!(round4(value as f64 / denominator as f64))
    }
}

fn arm_share_map(total: u64, denominators: &BTreeMap<String, u64>) -> BTreeMap<String, Value> {
    ARMS.iter()
        .map(|arm| {
            (
                (*arm).to_string(),
                share(total, *denominators.get(*arm).unwrap_or(&0)),
            )
        })
        .collect()
}

fn sorted_count_map(entries: &BTreeMap<String, u64>) -> BTreeMap<String, u64> {
    entries.clone()
}

fn region_json(region: &Region) -> Value {
    json!({
        "region_id": region.region_id,
        "region_kind": region.region_kind,
        "start_line": region.start_line,
        "start_column": region.start_column,
        "end_line": region.end_line,
        "end_column": region.end_column,
        "utf8_bytes": region.utf8_bytes,
        "clean": region.clean,
        "evidence_complete": region.evidence_complete,
        "enclosing_region_ids": region.enclosing_region_ids,
        "named_node_count": region.named_node_count,
        "total_node_count": region.total_node_count,
        "unnamed_node_count": region.unnamed_node_count,
        "node_kinds": sorted_count_map(&region.node_kinds),
        "loop_count": region.loop_count,
        "loop_kinds": sorted_count_map(&region.loop_kinds),
        "max_loop_nesting": region.max_loop_nesting,
        "allocation_count": region.allocation_count,
        "allocation_kinds": sorted_count_map(&region.allocation_kinds),
        "nested_function_count": region.nested_function_count,
        "builtin_operations": sorted_count_map(&region.builtin_operations),
        "builtin_operation_total": region.builtin_operation_total,
        "call_expression_count": region.call_expression_count,
        "call_callee_kinds": sorted_count_map(&region.call_callee_kinds),
        "new_expression_count": region.new_expression_count,
        "member_expression_count": region.member_expression_count,
        "subscript_expression_count": region.subscript_expression_count,
        "dynamic_boundaries": sorted_count_map(&region.dynamic_boundaries),
        "dynamic_boundary_total": region.dynamic_boundary_total,
        "dynamic_boundary_flags": region.dynamic_boundary_flags,
    })
}

fn add_counts(target: &mut BTreeMap<String, u64>, source: &BTreeMap<String, u64>) {
    for (key, value) in source {
        *target.entry(key.clone()).or_insert(0) += value;
    }
}

fn evaluate_gates(region: &Region, exact_pattern_match: bool) -> BTreeMap<String, bool> {
    let mut gates = BTreeMap::new();
    gates.insert(
        "exact_existing_graph_pattern_catalog_available".into(),
        false,
    );
    gates.insert(
        "exact_existing_graph_pattern_exhaustive_search_performed".into(),
        false,
    );
    gates.insert(
        "exact_existing_graph_pattern_match".into(),
        exact_pattern_match,
    );
    gates.insert("region_clean".into(), region.clean);
    gates.insert("region_evidence_complete".into(), region.evidence_complete);
    gates.insert("no_loops".into(), region.loop_count == 0);
    gates.insert("no_allocations".into(), region.allocation_count == 0);
    gates.insert(
        "no_dynamic_boundaries".into(),
        region.dynamic_boundary_total == 0,
    );
    gates.insert(
        "no_nested_functions".into(),
        region.nested_function_count == 0,
    );
    gates.insert(
        "bounded_region_bytes".into(),
        region.utf8_bytes <= MAX_REGION_BYTES_FOR_REUSE,
    );
    gates
}

fn gate_reasons(gates: &BTreeMap<String, bool>) -> Vec<String> {
    let mut reasons = Vec::new();
    if !*gates
        .get("exact_existing_graph_pattern_catalog_available")
        .unwrap_or(&false)
    {
        reasons.push("exact_existing_graph_pattern_catalog_unavailable".to_string());
    }
    if !*gates
        .get("exact_existing_graph_pattern_exhaustive_search_performed")
        .unwrap_or(&false)
    {
        reasons.push("exact_existing_graph_pattern_exhaustive_search_not_performed".to_string());
    }
    if !*gates
        .get("exact_existing_graph_pattern_match")
        .unwrap_or(&false)
    {
        reasons.push("exact_existing_graph_pattern_match_not_evaluated".to_string());
    }
    if !*gates.get("region_clean").unwrap_or(&false) {
        reasons.push("region_parse_error_boundary".to_string());
    }
    if !*gates.get("region_evidence_complete").unwrap_or(&false) {
        reasons.push("region_budget_or_parse_incomplete".to_string());
    }
    if !*gates.get("no_loops").unwrap_or(&false) {
        reasons.push("loops_present".to_string());
    }
    if !*gates.get("no_allocations").unwrap_or(&false) {
        reasons.push("allocations_present".to_string());
    }
    if !*gates.get("no_dynamic_boundaries").unwrap_or(&false) {
        reasons.push("dynamic_boundaries_present".to_string());
    }
    if !*gates.get("no_nested_functions").unwrap_or(&false) {
        reasons.push("nested_functions_present".to_string());
    }
    if !*gates.get("bounded_region_bytes").unwrap_or(&false) {
        reasons.push("region_exceeds_bounded_size".to_string());
    }
    reasons
}

fn string_is_sanitized(text: &str) -> bool {
    if text.len() > 500 {
        return false;
    }
    if text
        .chars()
        .any(|ch| ch.is_control() || matches!(ch, '`' | '"' | '\'' | ';' | '{' | '}' | '<' | '>'))
    {
        return false;
    }
    if FORBIDDEN_EVIDENCE_SUBSTRINGS
        .iter()
        .any(|pattern| text.contains(pattern))
    {
        return false;
    }
    true
}

fn check_sanitized_value(value: &Value) -> Result<(), String> {
    match value {
        Value::String(text) => {
            if !string_is_sanitized(text) {
                return Err("report string failed sanitization".to_string());
            }
            Ok(())
        }
        Value::Array(items) => {
            for item in items {
                check_sanitized_value(item)?;
            }
            Ok(())
        }
        Value::Object(map) => {
            for (key, item) in map {
                if !string_is_sanitized(key) {
                    return Err("report key failed sanitization".to_string());
                }
                check_sanitized_value(item)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Validate input facts, aggregate sample-weighted structure, and emit a sanitized report.
pub fn aggregate_facts(facts: &Value) -> Result<Value, String> {
    let inputs = parse_inputs(facts)?;

    let mut positions: Vec<Position> = inputs.positions.clone();
    positions.sort_by(|a, b| {
        let a_total: u64 = ARMS
            .iter()
            .map(|arm| *a.samples.get(*arm).unwrap_or(&0))
            .sum();
        let b_total: u64 = ARMS
            .iter()
            .map(|arm| *b.samples.get(*arm).unwrap_or(&0))
            .sum();
        b_total
            .cmp(&a_total)
            .then_with(|| a.line.cmp(&b.line))
            .then_with(|| a.column.cmp(&b.column))
    });

    let mut hotspots = Vec::new();
    let mut region_positions: BTreeMap<String, Vec<(u64, u64)>> = BTreeMap::new();
    let mut region_samples: BTreeMap<String, BTreeMap<String, u64>> = BTreeMap::new();
    let mut enclosing_position_counts: BTreeMap<String, u64> = BTreeMap::new();
    let mut enclosing_sample_counts: BTreeMap<String, u64> = BTreeMap::new();
    for region_id in inputs.regions.keys() {
        region_positions.insert(region_id.clone(), Vec::new());
        region_samples.insert(region_id.clone(), BTreeMap::new());
    }

    let mut total_position_samples = 0_u64;
    for (index, position) in positions.iter().enumerate() {
        let total: u64 = ARMS
            .iter()
            .map(|arm| *position.samples.get(*arm).unwrap_or(&0))
            .sum();
        total_position_samples += total;
        region_positions
            .entry(position.primary_region_id.clone())
            .or_default()
            .push((position.line, position.column));
        for arm in ARMS {
            *region_samples
                .entry(position.primary_region_id.clone())
                .or_default()
                .entry((*arm).to_string())
                .or_insert(0) += *position.samples.get(arm).unwrap_or(&0);
        }
        for region_id in &position.enclosing_region_ids {
            *enclosing_position_counts
                .entry(region_id.clone())
                .or_insert(0) += 1;
            *enclosing_sample_counts
                .entry(region_id.clone())
                .or_insert(0) += total;
        }
        hotspots.push(json!({
            "rank": index + 1,
            "line": position.line,
            "column": position.column,
            "total_samples": total,
            "samples": position.samples,
            "sample_share_of_app_js": arm_share_map(total, &inputs.app_js_samples),
            "segments_present": position.segments,
            "repeated_across_segments": position.repeated,
            "byte_offset": position.byte_offset,
            "line_utf16_units": position.line_utf16_units,
            "line_utf8_bytes": position.line_utf8_bytes,
            "utf16_byte_delta": position.utf16_byte_delta,
            "node_kind": position.node_kind,
            "node_named": position.node_named,
            "named_node_kind": position.named_node_kind,
            "node_start_line": position.node_start_line,
            "node_start_column": position.node_start_column,
            "on_node_start": position.on_node_start,
            "primary_region_id": position.primary_region_id,
            "enclosing_region_ids": position.enclosing_region_ids,
            "clean": position.clean,
        }));
    }

    let mut region_rows: Vec<(String, u64, Value)> = Vec::new();
    let mut node_kind_totals: BTreeMap<String, u64> = BTreeMap::new();
    let mut loop_totals: BTreeMap<String, u64> = BTreeMap::new();
    let mut allocation_totals: BTreeMap<String, u64> = BTreeMap::new();
    let mut builtin_totals: BTreeMap<String, u64> = BTreeMap::new();
    let mut dynamic_totals: BTreeMap<String, u64> = BTreeMap::new();
    let mut total_loops = 0_u64;
    let mut total_allocations = 0_u64;
    let mut total_builtin_ops = 0_u64;
    let mut total_dynamic_boundaries = 0_u64;
    let mut clean_regions = 0_u64;
    let mut complete_regions = 0_u64;

    let mut dominant_region_opt: Option<Region> = None;
    let mut dominant_region_id: Option<String> = None;
    let top_primary = positions.first().map(|item| item.primary_region_id.clone());

    for (region_id, region) in &inputs.regions {
        let samples = region_samples.get(region_id).cloned().unwrap_or_default();
        let total: u64 = ARMS
            .iter()
            .map(|arm| *samples.get(*arm).unwrap_or(&0))
            .sum();
        let points = region_positions.get(region_id).cloned().unwrap_or_default();
        let mut row = region_json(region);
        let object = row
            .as_object_mut()
            .ok_or_else(|| "internal region JSON error".to_string())?;
        object.insert("total_samples".into(), json!(total));
        object.insert("samples".into(), json!(samples));
        object.insert(
            "sample_share_of_app_js".into(),
            json!(arm_share_map(total, &inputs.app_js_samples)),
        );
        object.insert("hotspot_position_count".into(), json!(points.len()));
        object.insert("hotspot_positions".into(), json!(points));
        region_rows.push((region_id.clone(), total, row));
        add_counts(&mut node_kind_totals, &region.node_kinds);
        add_counts(&mut loop_totals, &region.loop_kinds);
        add_counts(&mut allocation_totals, &region.allocation_kinds);
        add_counts(&mut builtin_totals, &region.builtin_operations);
        add_counts(&mut dynamic_totals, &region.dynamic_boundaries);
        total_loops += region.loop_count;
        total_allocations += region.allocation_count;
        total_builtin_ops += region.builtin_operation_total;
        total_dynamic_boundaries += region.dynamic_boundary_total;
        if region.clean {
            clean_regions += 1;
        }
        if region.evidence_complete {
            complete_regions += 1;
        }
        if top_primary.as_deref() == Some(region_id.as_str()) {
            dominant_region_opt = Some(region.clone());
            dominant_region_id = Some(region_id.clone());
        }
    }

    region_rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let region_values: Vec<Value> = region_rows.into_iter().map(|(_, _, row)| row).collect();
    let dominant_region = dominant_region_opt
        .ok_or_else(|| "no dominant region found for top position".to_string())?;
    let dominant_region_id =
        dominant_region_id.ok_or_else(|| "missing dominant region id".to_string())?;
    let dominant_samples = region_samples
        .get(&dominant_region_id)
        .cloned()
        .unwrap_or_default();
    let dominant_total: u64 = ARMS
        .iter()
        .map(|arm| *dominant_samples.get(*arm).unwrap_or(&0))
        .sum();
    let dominant_hotspots: Vec<&Position> = positions
        .iter()
        .filter(|item| item.primary_region_id == dominant_region_id)
        .collect();

    let exact_pattern_match = !inputs.pattern_ids.is_empty();
    let gates = evaluate_gates(&dominant_region, exact_pattern_match);
    let reasons = gate_reasons(&gates);
    let qualified = gates.values().all(|flag| *flag);
    let decision_label = if qualified {
        "narrowly_qualified_static_pattern"
    } else {
        "abstain"
    };
    let decision_conclusion = if qualified {
        "Narrow static pattern qualification only. All exact pattern and structural purity gates matched for the dominant region. No runtime reuse or application change is authorized by profiling counts alone."
    } else {
        "Abstain. The dominant CPU-profile region cannot be evaluated against an exact existing graph pattern because the catalog and Rust verifier are unavailable and no exhaustive search was performed. It also fails structural purity gates for narrow reuse. No application change was made."
    };
    let caveats = [
        "cpu_profile_samples_count_function_start_positions_only",
        "no_allocation_lifetime_aliasing_or_retention_evidence",
        "no_source_snippet_or_user_content_retained",
        "existing_graph_pattern_catalog_unavailable_not_exhaustive_search",
    ];
    let caveat_values: Vec<Value> = caveats.iter().map(|item| json!(item)).collect();
    let reason_values: Vec<Value> = reasons.iter().map(|item| json!(item)).collect();
    let pattern_ids: Vec<Value> = inputs.pattern_ids.iter().map(|item| json!(item)).collect();

    let gate_map: BTreeMap<String, bool> = gates.clone();
    let decision = json!({
        "schema": DECISION_SCHEMA,
        "dominant_position": {"line": positions[0].line, "column": positions[0].column},
        "dominant_region_id": dominant_region_id,
        "dominant_region_total_samples": dominant_total,
        "dominant_region_sample_share_of_app_js": arm_share_map(dominant_total, &inputs.app_js_samples),
        "dominant_region_hotspot_positions": dominant_hotspots.len(),
        "decision": decision_label,
        "qualified_for_narrow_reuse": qualified,
        "gates": gate_map,
        "reasons": reason_values,
        "caveats": caveat_values,
        "exact_existing_graph_patterns": {
            "catalog_status": "unavailable",
            "catalog_verifier": "none",
            "exhaustive_search_performed": false,
            "search_scope": "not_performed_catalog_unavailable",
            "matched": false,
            "match_evaluated": false,
            "matched_pattern_ids": pattern_ids,
            "basis": inputs.pattern_gate_basis,
        },
        "application_changed": false,
        "replacement_implemented": false,
        "runtime_reuse_authorized": false,
        "sampling_basis": "cpu_profile_function_start_positions_only",
        "gc_subtype_labels_used": false,
        "conclusion": decision_conclusion,
    });

    let dominant_analysis = json!({
        "region_id": dominant_region.region_id.clone(),
        "region": region_json(&dominant_region),
        "total_samples": dominant_total,
        "samples": dominant_samples,
        "sample_share_of_app_js": arm_share_map(dominant_total, &inputs.app_js_samples),
        "hotspot_positions": dominant_hotspots.iter().map(|item| json!({"line": item.line, "column": item.column, "samples": item.samples})).collect::<Vec<_>>(),
        "decision": decision,
    });

    let mut enclosing_rows = BTreeMap::new();
    for (region_id, count) in &enclosing_position_counts {
        enclosing_rows.insert(
            region_id.clone(),
            json!({
                "positions": count,
                "samples": enclosing_sample_counts.get(region_id).copied().unwrap_or(0),
            }),
        );
    }

    let report = json!({
        "schema": REPORT_SCHEMA,
        "scope": "Static read-only J12 hotspot structure aggregation. No application change, no code execution and no timing claim",
        "method": {
            "profiling_input_schema": inputs.report_schema,
            "position_source": "arms cpu_profile app_source_positions only",
            "gc_subtype_labels_ignored": true,
            "gc_subtype_label_fields_used": 0,
            "cdp_line_base": inputs.mapping_cdp_line_base,
            "report_line_is_cdp_plus_one": true,
            "column_encoding": "utf-16",
            "utf16_byte_correction": true,
            "parser_api": "ozagia.index.js_bindings.parse",
            "parser_suffix": ".js",
            "existing_graph_pattern_catalog": "unavailable_no_rust_verifier",
            "existing_graph_pattern_exhaustive_search_performed": false,
            "existing_graph_pattern_claims_rejected": true,
            "samples_are_cpu_profile_function_start_counts_not_durations": true,
            "no_timing_claim": true,
        },
        "inputs": {
            "report_sha256": inputs.report_sha256,
            "source_label": "app_bundle",
            "source_sha256": inputs.source_sha256,
            "source_bytes": inputs.source_bytes,
            "source_lines": inputs.source_lines,
            "parser": {
                "root_has_error": inputs.parser_has_error,
                "error_nodes": inputs.parser_error_nodes,
                "missing_nodes": inputs.parser_missing_nodes,
                "nodes_total": inputs.parser_nodes_total,
                "named_nodes_total": inputs.parser_named_nodes_total,
            },
            "arms": {
                "loader_default": {
                    "app_js_samples": inputs.app_js_samples["loader_default"],
                    "segments_closed": inputs.segments_closed["loader_default"],
                },
                "loader_optimize": {
                    "app_js_samples": inputs.app_js_samples["loader_optimize"],
                    "segments_closed": inputs.segments_closed["loader_optimize"],
                },
            },
            "positions_resolved": inputs.positions_resolved,
            "regions_resolved": inputs.regions_resolved,
        },
        "hotspots": hotspots,
        "top_hotspots": hotspots.iter().take(10).cloned().collect::<Vec<_>>(),
        "regions": region_values,
        "dominant_region": dominant_analysis,
        "decision": decision,
        "aggregates": {
            "unique_positions": inputs.positions_resolved,
            "unique_regions": inputs.regions_resolved,
            "clean_positions": positions.iter().filter(|item| item.clean).count(),
            "clean_regions": clean_regions,
            "complete_regions": complete_regions,
            "total_position_samples": total_position_samples,
            "total_loops_across_regions": total_loops,
            "total_allocations_across_regions": total_allocations,
            "total_builtin_operations_across_regions": total_builtin_ops,
            "total_dynamic_boundaries_across_regions": total_dynamic_boundaries,
            "node_kind_totals_across_regions": sorted_count_map(&node_kind_totals),
            "loop_totals_across_regions": sorted_count_map(&loop_totals),
            "allocation_totals_across_regions": sorted_count_map(&allocation_totals),
            "builtin_operation_totals_across_regions": sorted_count_map(&builtin_totals),
            "dynamic_boundary_totals_across_regions": sorted_count_map(&dynamic_totals),
            "enclosing_region_identity_presence": enclosing_rows,
            "overlap_note": "Region facts and sums include nested regions and are not disjoint totals.",
        },
        "limits": [
            "Read-only static analysis of the pinned Copilot 1.0.63 app payload with Ozagia js_bindings parse.",
            "Only CPU-profile source positions from the profiling report are used. GC subtype labels are ignored.",
            "CPU-profile samples count function-start positions and do not measure duration, allocation bytes or retained memory.",
            "No source snippets, prompts, credentials or user content are copied into this report.",
            "No application file, loader, host or runtime policy was modified and no runtime reuse is authorized.",
        ],
        "checksums": {
            "report_sha256": inputs.report_sha256,
            "source_sha256": inputs.source_sha256,
        },
    });
    check_sanitized_value(&report)?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn count_map(pairs: &[(&str, u64)]) -> Value {
        let mut map = Map::new();
        for (key, value) in pairs {
            map.insert((*key).to_string(), json!(value));
        }
        Value::Object(map)
    }

    fn arm_counts(default: u64, optimize: u64) -> Value {
        json!({"loader_default": default, "loader_optimize": optimize})
    }

    fn arm_segments(default: u64, optimize: u64) -> Value {
        json!({"loader_default": default, "loader_optimize": optimize})
    }

    fn arm_bools(default: bool, optimize: bool) -> Value {
        json!({"loader_default": default, "loader_optimize": optimize})
    }

    fn region_value(
        id: &str,
        kind: &str,
        loops: u64,
        allocations: u64,
        dynamic: u64,
        clean: bool,
    ) -> Value {
        json!({
            "region_id": id,
            "region_kind": kind,
            "start_line": 1,
            "start_column": 1,
            "end_line": 1,
            "end_column": 20,
            "utf8_bytes": 19,
            "clean": clean,
            "evidence_complete": true,
            "enclosing_region_ids": [],
            "named_node_count": 2,
            "total_node_count": 3,
            "unnamed_node_count": 1,
            "node_kinds": count_map(&[("identifier", 1), (kind, 1)]),
            "loop_count": loops,
            "loop_kinds": if loops > 0 { count_map(&[("for_statement", loops)]) } else { count_map(&[]) },
            "max_loop_nesting": if loops > 0 { 1 } else { 0 },
            "allocation_count": allocations,
            "allocation_kinds": if allocations > 0 { count_map(&[("object", allocations)]) } else { count_map(&[]) },
            "nested_function_count": 0,
            "builtin_operations": count_map(&[("Object.freeze", 1)]),
            "builtin_operation_total": 1,
            "call_expression_count": 1,
            "call_callee_kinds": count_map(&[("member_expression", 1)]),
            "new_expression_count": 0,
            "member_expression_count": 1,
            "subscript_expression_count": 0,
            "dynamic_boundaries": if dynamic > 0 { count_map(&[("assignment_expression", dynamic)]) } else { count_map(&[]) },
            "dynamic_boundary_total": dynamic,
            "dynamic_boundary_flags": if dynamic > 0 { json!(["assignment_expression"]) } else { json!([]) },
        })
    }

    fn facts_for(regions: Vec<Value>, positions: Vec<Value>) -> Value {
        json!({
            "schema": FACTS_SCHEMA,
            "report": {
                "schema": "ozma-js-j12-profiling-report/1",
                "sha256": "a".repeat(64),
            },
            "source": {
                "label": "app_bundle",
                "sha256": "b".repeat(64),
                "bytes": 1000,
                "lines": 10,
            },
            "parser": {
                "api": "ozagia.index.js_bindings.parse",
                "suffix": ".js",
                "root_has_error": false,
                "error_nodes": 0,
                "missing_nodes": 0,
                "nodes_total": 10,
                "named_nodes_total": 8,
            },
            "mapping": {
                "cdp_line_base": 0,
                "report_line_is_cdp_plus_one": true,
                "column_encoding": "utf-16",
                "utf16_byte_correction": true,
                "positions_resolved": positions.len(),
                "regions_resolved": regions.len(),
            },
            "arms": {
                "loader_default": {"app_js_samples": 100, "segments_closed": 10},
                "loader_optimize": {"app_js_samples": 200, "segments_closed": 20},
            },
            "pattern_gate": {
                "exact_existing_graph_patterns_supplied": false,
                "catalog_status": "unavailable",
                "catalog_verifier": "none",
                "exhaustive_search_performed": false,
                "matched_pattern_ids": [],
                "basis": "catalog unavailable and no exhaustive search performed",
            },
            "positions": positions,
            "regions": regions,
        })
    }

    fn position_value(
        line: u64,
        column: u64,
        region_id: &str,
        default: u64,
        optimize: u64,
    ) -> Value {
        json!({
            "line": line,
            "column": column,
            "byte_offset": 10,
            "line_utf16_units": 20,
            "line_utf8_bytes": 24,
            "utf16_byte_delta": 4,
            "node_kind": "unnamed_token",
            "node_named": false,
            "named_node_kind": "formal_parameters",
            "node_start_line": line,
            "node_start_column": column,
            "on_node_start": true,
            "primary_region_id": region_id,
            "enclosing_region_ids": [region_id],
            "clean": true,
            "arm_samples": arm_counts(default, optimize),
            "arm_segments_present": arm_segments(default, optimize),
            "arm_repeated": arm_bools(true, true),
        })
    }

    #[test]
    fn aggregates_ranks_regions_and_structural_totals() {
        let r1 = "function_expression:1:1:1:20";
        let r2 = "function_expression:2:1:2:20";
        let facts = facts_for(
            vec![
                region_value(r1, "function_expression", 2, 1, 2, true),
                region_value(r2, "function_expression", 0, 0, 0, true),
            ],
            vec![
                position_value(1, 5, r1, 10, 20),
                position_value(2, 5, r2, 50, 60),
            ],
        );
        let report = aggregate_facts(&facts).expect("valid facts");
        assert_eq!(report["schema"], REPORT_SCHEMA);
        assert_eq!(report["hotspots"][0]["line"], 2);
        assert_eq!(report["hotspots"][0]["samples"]["loader_default"], 50);
        assert_eq!(report["hotspots"][1]["line"], 1);
        assert_eq!(report["regions"][0]["region_id"], r2);
        assert_eq!(report["regions"][1]["total_samples"], 30);
        assert_eq!(report["aggregates"]["unique_positions"], 2);
        assert_eq!(report["aggregates"]["total_position_samples"], 140);
        assert_eq!(report["aggregates"]["total_loops_across_regions"], 2);
        assert_eq!(report["aggregates"]["total_allocations_across_regions"], 1);
        assert_eq!(
            report["aggregates"]["node_kind_totals_across_regions"]["identifier"],
            2
        );
        assert_eq!(
            report["aggregates"]["builtin_operation_totals_across_regions"]["Object.freeze"],
            2
        );
    }

    #[test]
    fn dominant_dynamic_region_must_abstain() {
        let r1 = "function_expression:1:1:1:20";
        let facts = facts_for(
            vec![region_value(r1, "function_expression", 2, 1, 3, true)],
            vec![position_value(1, 5, r1, 90, 80)],
        );
        let report = aggregate_facts(&facts).expect("valid facts");
        assert_eq!(report["decision"]["decision"], "abstain");
        assert_eq!(report["decision"]["qualified_for_narrow_reuse"], false);
        let reasons = report["decision"]["reasons"].as_array().unwrap();
        assert!(reasons
            .iter()
            .any(|item| item == "exact_existing_graph_pattern_catalog_unavailable"));
        assert!(reasons.iter().any(|item| {
            item == "exact_existing_graph_pattern_exhaustive_search_not_performed"
        }));
        assert!(reasons
            .iter()
            .any(|item| item == "exact_existing_graph_pattern_match_not_evaluated"));
        assert!(reasons.iter().any(|item| item == "loops_present"));
        assert!(reasons.iter().any(|item| item == "allocations_present"));
        assert!(reasons
            .iter()
            .any(|item| item == "dynamic_boundaries_present"));
        assert_eq!(report["decision"]["application_changed"], false);
        assert_eq!(
            report["decision"]["exact_existing_graph_patterns"]["catalog_status"],
            "unavailable"
        );
        assert_eq!(
            report["decision"]["exact_existing_graph_patterns"]["exhaustive_search_performed"],
            false
        );
        assert_eq!(
            report["decision"]["exact_existing_graph_patterns"]["match_evaluated"],
            false
        );
    }

    #[test]
    fn clean_region_still_abstains_without_catalog() {
        let r1 = "function_expression:1:1:1:20";
        let facts = facts_for(
            vec![region_value(r1, "function_expression", 0, 0, 0, true)],
            vec![position_value(1, 5, r1, 10, 10)],
        );
        let report = aggregate_facts(&facts).expect("valid facts");
        assert_eq!(report["decision"]["decision"], "abstain");
        assert_eq!(report["decision"]["qualified_for_narrow_reuse"], false);
        assert_eq!(report["decision"]["gates"]["no_loops"], true);
        assert_eq!(report["decision"]["gates"]["no_allocations"], true);
        assert_eq!(report["decision"]["gates"]["no_dynamic_boundaries"], true);
        assert_eq!(
            report["decision"]["gates"]["exact_existing_graph_pattern_catalog_available"],
            false
        );
        assert_eq!(
            report["decision"]["gates"]["exact_existing_graph_pattern_exhaustive_search_performed"],
            false
        );
        assert_eq!(
            report["decision"]["gates"]["exact_existing_graph_pattern_match"],
            false
        );
        assert_eq!(report["decision"]["runtime_reuse_authorized"], false);
    }

    #[test]
    fn rejects_fabricated_pattern_ids_for_both_supplied_states() {
        let r1 = "function_expression:1:1:1:20";
        for supplied in [false, true] {
            for fabricated in [
                "function_expression:1:1:1:20",
                "fabricated_pattern_id",
                "Object.freeze",
            ] {
                let mut facts = facts_for(
                    vec![region_value(r1, "function_expression", 0, 0, 0, true)],
                    vec![position_value(1, 5, r1, 10, 10)],
                );
                facts["pattern_gate"]["exact_existing_graph_patterns_supplied"] = json!(supplied);
                facts["pattern_gate"]["matched_pattern_ids"] = json!([fabricated]);
                let error = aggregate_facts(&facts)
                    .expect_err("fabricated matched pattern ids must be rejected");
                assert!(
                    error.contains("pattern"),
                    "unexpected rejection message: {error}"
                );
            }
        }
    }

    #[test]
    fn rejects_unsupported_catalog_claims_and_search_flags() {
        let r1 = "function_expression:1:1:1:20";
        let base_facts = || {
            facts_for(
                vec![region_value(r1, "function_expression", 0, 0, 0, true)],
                vec![position_value(1, 5, r1, 10, 10)],
            )
        };
        let mut supplied = base_facts();
        supplied["pattern_gate"]["exact_existing_graph_patterns_supplied"] = json!(true);
        assert!(aggregate_facts(&supplied).is_err());

        let mut status = base_facts();
        status["pattern_gate"]["catalog_status"] = json!("available");
        assert!(aggregate_facts(&status).is_err());

        let mut verifier = base_facts();
        verifier["pattern_gate"]["catalog_verifier"] = json!("rust_verifier");
        assert!(aggregate_facts(&verifier).is_err());

        let mut exhaustive = base_facts();
        exhaustive["pattern_gate"]["exhaustive_search_performed"] = json!(true);
        assert!(aggregate_facts(&exhaustive).is_err());
    }

    #[test]
    fn sanitizer_rejects_paths_and_source_like_strings() {
        for bad in [
            "/tmp/example",
            "const x = 1",
            "function foo(){}",
            "line;more",
            "back`tick",
            "CTXMARK_0000",
        ] {
            assert!(!string_is_sanitized(bad), "should reject {bad}");
        }
        assert!(string_is_sanitized("function_expression:1:2:3:4"));
        assert!(string_is_sanitized("Object.freeze"));
        assert!(string_is_sanitized("utf-16"));
    }

    #[test]
    fn rejects_inconsistent_counts() {
        let r1 = "function_expression:1:1:1:20";
        let mut region = region_value(r1, "function_expression", 2, 1, 2, true);
        region["loop_kinds"] = count_map(&[("for_statement", 1)]);
        let facts = facts_for(vec![region], vec![position_value(1, 5, r1, 1, 1)]);
        assert!(aggregate_facts(&facts).is_err());
    }
}
