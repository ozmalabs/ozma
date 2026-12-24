//! Pinned, reviewed syntax graph and conservative selector for one
//! experimental joint `path.basename`/`path.dirname` (`posix-path-v1`)
//! dispatch policy.
//!
//! The graph is embedded into `ozma-run` at compile time.  It contains only
//! bounded syntax facts for the pinned Copilot 0.0.369 `index.js`: file hashes,
//! import bindings, call-site line numbers/classes and explicit limitations.
//! No application source text or snippets are retained.
//!
//! Selection qualifies only when the embedded graph matches both its pinned
//! digest and the pinned entry digest, the entry and graph files match on
//! disk, the policy is enabled and its dispatch matches `basename-v1`, and the
//! preload/addon paths are valid regular files.  Every other case falls back
//! to the specified host without preload and without retrying.

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

pub const GRAPH_SCHEMA: &str = "ozma-js-selection-graph/1";
pub const POLICY_NAME: &str = "ozma-js-selection-policy/1";
pub const POLICY_MODE: &str = "opt-in-process-wide-preload";
pub const POLICY_FALLBACK: &str = "host-without-preload";
pub const DISPATCH: &str = "posix-path-v1";
pub const QUALIFYING_OPERATIONS: [&str; 2] = ["basename", "dirname"];
pub const PACKAGE_NAME: &str = "@github/copilot";
pub const PACKAGE_VERSION: &str = "0.0.369";
pub const ENTRY_LABEL: &str = "index.js";
pub const EXTRACTOR_NAME: &str = "ozagia.index.js_bindings.parse";

/// SHA-256 of the unchanged pinned Copilot 0.0.369 `index.js`.
pub const PINNED_ENTRY_SHA256: &str =
    "8d92a3f72ae19ed0cc0b18cd4e37bac0f4bf198f78fe9532f52482c4d7f482cf";

/// SHA-256 of the checked-in `graph.json` bytes.  Any alteration to the graph
/// record, including a different entry pin, changes this digest and makes the
/// selector reject the embedded graph instead of silently authorizing it.
pub const PINNED_GRAPH_SHA256: &str =
    "0fa6feb6733e84caf18b8fcf05ddbefded7ada4200bfab8186468757a4bf2770";

pub const ENV_ENTRY: &str = "OZMA_JS_ENTRY";
pub const ENV_DISPATCH: &str = "OZMA_JS_DISPATCH";
pub const ENV_ADDON: &str = "OZMA_JS_ADDON";
pub const ENV_STATS: &str = "OZMA_JS_STATS";
pub const ENV_ATTRIBUTION: &str = "OZMA_JS_ATTRIBUTION";
pub const ENV_KEYS: [&str; 5] = [
    ENV_ENTRY,
    ENV_DISPATCH,
    ENV_ADDON,
    ENV_STATS,
    ENV_ATTRIBUTION,
];

pub const REASON_SELECTED: &str = "selected";
pub const REASON_DISABLED: &str = "disabled";
pub const REASON_INVALID_ARGUMENTS: &str = "invalid_arguments";
pub const REASON_GRAPH_INVALID: &str = "graph_invalid";
pub const REASON_POLICY_INVALID: &str = "policy_invalid";
pub const REASON_ENTRY_INVALID: &str = "entry_invalid";
pub const REASON_ENTRY_MISMATCH: &str = "entry_sha256_mismatch";
pub const REASON_FILES_INVALID: &str = "files_invalid";

const FORBIDDEN_KEYS: [&str; 10] = [
    "snippet",
    "snippets",
    "source_text",
    "raw_source",
    "source_code",
    "content",
    "text",
    "code",
    "source",
    "sources",
];

const GRAPH_LIMITS: [&str; 9] = [
    "Static syntax inventory for one pinned entry; the application is not executed and no source text or snippets are retained.",
    "whole_file_eligible is false: the parser reports ERROR nodes in index.js, so only error-free import/call subtrees contribute bounded evidence.",
    "Import bindings and call classes are syntactic evidence without scope or shadow resolution; they do not prove runtime call targets.",
    "Joint selection requires error-free path-bound evidence for both basename and dirname; runtime counts are not established by this graph.",
    "Unresolved basename/dirname member calls are counted separately and are not attributed to path/node:path.",
    "Selection authorizes one process-wide preload dispatch for posix-path-v1; it does not establish per-call-site replacement.",
    "Graph hashes authenticate the pinned entry bytes only; they do not establish full application compatibility, native execution or memory savings.",
    "Bundled CommonJS require wrappers and dynamic loads are outside this ESM import/call inventory.",
    "This is an experimental joint API-only binding with no production enablement or publishing claim.",
];

/// Smaller bounds are deliberate: the graph is a compact reviewed record, not
/// a place to smuggle application source.
const MAX_FACT_STRING_LEN: usize = 240;
const MAX_SITES: usize = 2048;
const MAX_BINDINGS: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphFile {
    pub path: String,
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedGraph {
    pub entry_path: String,
    pub entry_sha256: String,
    pub entry_bytes: u64,
    pub files: Vec<GraphFile>,
    pub policy_name: String,
    pub dispatch: String,
    pub policy_mode: String,
    pub policy_fallback: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionOutcome {
    pub selected: bool,
    pub reason: &'static str,
    pub canonical_entry: Option<PathBuf>,
    pub canonical_addon: Option<PathBuf>,
    /// True when the embedded graph and graph policy are valid and the entry
    /// bytes match the compile-time pin, even if native dispatch is disabled
    /// or a dispatch file check failed.  Used only for the independent
    /// `--low-memory` V8 host option.
    pub pinned_app_matched: bool,
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex_lower(&hasher.finalize())
}

pub fn sha256_file(path: &Path) -> Result<(String, u64), String> {
    let mut file = File::open(path).map_err(|error| format!("open {}: {error}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    let mut total = 0_u64;
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("read {}: {error}", path.display()))?;
        if read == 0 {
            break;
        }
        total += read as u64;
        hasher.update(&buffer[..read]);
    }
    Ok((hex_lower(&hasher.finalize()), total))
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn is_safe_relative_path(value: &str) -> bool {
    if value.is_empty()
        || value.len() > MAX_FACT_STRING_LEN
        || value.contains('\\')
        || value.contains('\0')
    {
        return false;
    }
    let path = Path::new(value);
    if path.is_absolute() {
        return false;
    }
    let mut has_normal = false;
    for component in path.components() {
        match component {
            Component::Normal(_) => has_normal = true,
            Component::CurDir => {}
            _ => return false,
        }
    }
    has_normal
}

fn is_safe_identifier(value: &str) -> bool {
    if value.is_empty() || value.len() > 64 {
        return false;
    }
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_' || first == '$') {
        return false;
    }
    chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '$')
}

fn check_string_bounds(value: &Value) -> Result<(), String> {
    match value {
        Value::String(text) => {
            if text.len() > MAX_FACT_STRING_LEN || text.contains('\n') || text.contains('\r') {
                return Err("string fact exceeds compact bounds".to_string());
            }
        }
        Value::Array(items) => {
            for item in items {
                check_string_bounds(item)?;
            }
        }
        Value::Object(map) => {
            for (key, item) in map {
                if FORBIDDEN_KEYS.contains(&key.as_str()) {
                    return Err(format!("forbidden snippet-like key {key:?}"));
                }
                if key.len() > 80 || key.contains('\n') || key.contains('\r') {
                    return Err("object key exceeds compact bounds".to_string());
                }
                check_string_bounds(item)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn object<'a>(parent: &'a Value, key: &str) -> Result<&'a Map<String, Value>, String> {
    parent
        .get(key)
        .and_then(Value::as_object)
        .ok_or_else(|| format!("missing or non-object field {key:?}"))
}

fn array<'a>(parent: &'a Value, key: &str) -> Result<&'a Vec<Value>, String> {
    parent
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("missing or non-array field {key:?}"))
}

fn required_str<'a>(parent: &'a Value, key: &str) -> Result<&'a str, String> {
    parent
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing or non-string field {key:?}"))
}

fn required_u64(parent: &Value, key: &str) -> Result<u64, String> {
    parent
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("missing or non-integer field {key:?}"))
}

fn required_bool(parent: &Value, key: &str) -> Result<bool, String> {
    parent
        .get(key)
        .and_then(Value::as_bool)
        .ok_or_else(|| format!("missing or non-boolean field {key:?}"))
}

fn map_str<'a>(map: &'a Map<String, Value>, key: &str) -> Result<&'a str, String> {
    map.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing or non-string field {key:?}"))
}

fn map_u64(map: &Map<String, Value>, key: &str) -> Result<u64, String> {
    map.get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("missing or non-integer field {key:?}"))
}

fn map_bool(map: &Map<String, Value>, key: &str) -> Result<bool, String> {
    map.get(key)
        .and_then(Value::as_bool)
        .ok_or_else(|| format!("missing or non-boolean field {key:?}"))
}

fn map_array<'a>(map: &'a Map<String, Value>, key: &str) -> Result<&'a Vec<Value>, String> {
    map.get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("missing or non-array field {key:?}"))
}

fn map_object<'a>(
    map: &'a Map<String, Value>,
    key: &str,
) -> Result<&'a Map<String, Value>, String> {
    map.get(key)
        .and_then(Value::as_object)
        .ok_or_else(|| format!("missing or non-object field {key:?}"))
}

fn validate_package(doc: &Value) -> Result<(), String> {
    let package = object(doc, "package")?;
    let name = map_str(package, "name")?;
    let version = map_str(package, "version")?;
    if name != PACKAGE_NAME || version != PACKAGE_VERSION {
        return Err("package pin does not match the reviewed record".to_string());
    }
    Ok(())
}

fn validate_entry(doc: &Value) -> Result<(String, String, u64), String> {
    let entry = object(doc, "entry")?;
    let path = map_str(entry, "path")?.to_string();
    let sha256 = map_str(entry, "sha256")?.to_string();
    let bytes = map_u64(entry, "bytes")?;
    if path != ENTRY_LABEL || !is_safe_relative_path(&path) {
        return Err("entry path does not match the reviewed pin".to_string());
    }
    if !is_sha256_hex(&sha256) || sha256 != PINNED_ENTRY_SHA256 {
        return Err("entry digest does not match the reviewed pin".to_string());
    }
    if bytes == 0 {
        return Err("entry byte length is zero".to_string());
    }
    Ok((path, sha256, bytes))
}

fn validate_parse(doc: &Value) -> Result<(), String> {
    let parse = object(doc, "parse")?;
    if map_str(parse, "extractor")? != EXTRACTOR_NAME {
        return Err("unexpected extractor name".to_string());
    }
    if map_str(parse, "suffix_used")? != ".js" {
        return Err("unexpected parser suffix".to_string());
    }
    if map_u64(parse, "nodes_total")? == 0 {
        return Err("parser node count is zero".to_string());
    }
    let has_error = map_bool(parse, "has_error")?;
    let whole_file_eligible = map_bool(parse, "whole_file_eligible")?;
    if whole_file_eligible {
        return Err("whole_file_eligible must be false for this record".to_string());
    }
    if !map_bool(parse, "clean_evidence_only")? {
        return Err("clean_evidence_only must be true".to_string());
    }
    let error_nodes = map_u64(parse, "error_nodes")?;
    if has_error != (error_nodes > 0) {
        return Err("parse error flag does not match error node count".to_string());
    }
    Ok(())
}

fn validate_imports(doc: &Value) -> Result<(), String> {
    let imports = object(doc, "imports")?;
    let total = map_u64(imports, "total")?;
    let path = map_u64(imports, "path")?;
    let node_path = map_u64(imports, "node:path")?;
    let clean_total = map_u64(imports, "clean_total")?;
    let unclean_excluded = map_u64(imports, "unclean_excluded")?;
    if total != path + node_path {
        return Err("import specifier counts do not sum to total".to_string());
    }
    if total != clean_total + unclean_excluded {
        return Err("clean/unclean import counts do not sum to total".to_string());
    }
    let bindings = map_array(imports, "path_bindings")?;
    if bindings.len() > MAX_BINDINGS {
        return Err("too many import bindings for a compact graph".to_string());
    }
    let mut seen = BTreeSet::new();
    for binding in bindings {
        if !binding.is_object() {
            return Err("import binding is not an object".to_string());
        }
        let line = required_u64(binding, "line")?;
        let specifier = required_str(binding, "specifier")?;
        let kind = required_str(binding, "kind")?;
        let local = required_str(binding, "local")?;
        if line == 0 || !is_safe_identifier(local) {
            return Err("invalid import binding line or local name".to_string());
        }
        if specifier != "path" && specifier != "node:path" {
            return Err("import binding has unsupported specifier".to_string());
        }
        let imported = match kind {
            "default" | "namespace" => {
                if binding.get("imported").is_some() {
                    return Err(
                        "default/namespace binding unexpectedly has imported name".to_string()
                    );
                }
                None
            }
            "named" => {
                let imported = required_str(binding, "imported")?;
                if !matches!(imported, "basename" | "dirname" | "posix" | "win32") {
                    return Err("named binding is not path-function relevant".to_string());
                }
                Some(imported)
            }
            _ => return Err("unsupported import binding kind".to_string()),
        };
        let key = (
            line,
            specifier.to_string(),
            kind.to_string(),
            local.to_string(),
            imported.map(str::to_string),
        );
        if !seen.insert(key) {
            return Err("duplicate import binding record".to_string());
        }
    }
    Ok(())
}

fn validate_operation_calls(operation: &str, value: &Value) -> Result<u64, String> {
    let op = value
        .as_object()
        .ok_or_else(|| format!("{operation} call evidence is not an object"))?;
    let total = map_u64(op, "total")?;
    let path_bound = map_object(op, "path_bound")?;
    let pb_total = map_u64(path_bound, "total")?;
    if pb_total == 0 {
        return Err(format!(
            "missing qualifying error-free path-bound {operation} evidence"
        ));
    }
    let direct = map_u64(path_bound, "direct_alias")?;
    let default_member = map_u64(path_bound, "default_or_namespace_member")?;
    let posix_member = map_u64(path_bound, "posix_or_win32_member")?;
    if pb_total != direct + default_member + posix_member {
        return Err(format!(
            "{operation} path-bound call classes do not sum to total"
        ));
    }
    let sites = map_array(path_bound, "sites")?;
    if sites.len() > MAX_SITES || sites.len() as u64 != pb_total {
        return Err(format!(
            "{operation} path-bound call site list does not match total"
        ));
    }
    let mut observed = (0_u64, 0_u64, 0_u64);
    for site in sites {
        if !site.is_object() {
            return Err("call site is not an object".to_string());
        }
        let line = required_u64(site, "line")?;
        let import_line = required_u64(site, "import_line")?;
        let arg_count = required_u64(site, "arg_count")?;
        let specifier = required_str(site, "specifier")?;
        let kind = required_str(site, "kind")?;
        if line == 0 || import_line == 0 || arg_count > 16 {
            return Err("invalid path-bound call site fact".to_string());
        }
        if specifier != "path" && specifier != "node:path" {
            return Err("path-bound call has unsupported specifier".to_string());
        }
        match kind {
            "direct_alias" => observed.0 += 1,
            "default_or_namespace_member" => observed.1 += 1,
            "posix_or_win32_member" => observed.2 += 1,
            _ => return Err("unsupported path-bound call kind".to_string()),
        }
    }
    if observed != (direct, default_member, posix_member) {
        return Err(format!(
            "{operation} path-bound call class counts do not match sites"
        ));
    }

    let unresolved = map_object(op, "unresolved_member")?;
    let unresolved_total = map_u64(unresolved, "total")?;
    let unresolved_sites = map_array(unresolved, "sites")?;
    if unresolved_sites.len() > MAX_SITES || unresolved_sites.len() as u64 != unresolved_total {
        return Err(format!(
            "{operation} unresolved call site list does not match total"
        ));
    }
    for site in unresolved_sites {
        if !site.is_object() {
            return Err("unresolved call site is not an object".to_string());
        }
        if required_u64(site, "line")? == 0 || required_u64(site, "arg_count")? > 16 {
            return Err("invalid unresolved call site fact".to_string());
        }
    }
    if total != pb_total + unresolved_total {
        return Err(format!(
            "{operation} path-bound and unresolved calls do not sum to total"
        ));
    }
    Ok(total)
}

fn validate_calls(doc: &Value) -> Result<(), String> {
    let calls = object(doc, "calls")?;
    let total = map_u64(calls, "total")?;
    let clean_total = map_u64(calls, "clean_total")?;
    let unclean_excluded = map_u64(calls, "unclean_excluded")?;
    if total != clean_total + unclean_excluded {
        return Err("clean/unclean call counts do not sum to total".to_string());
    }
    if !map_bool(calls, "error_free_only")? {
        return Err("calls.error_free_only must be true".to_string());
    }
    let required = map_array(calls, "required_operations")?;
    if required.len() != QUALIFYING_OPERATIONS.len()
        || required
            .iter()
            .zip(QUALIFYING_OPERATIONS.iter())
            .any(|(value, expected)| value.as_str() != Some(*expected))
    {
        return Err("required_operations must be [basename, dirname]".to_string());
    }
    let operations = map_object(calls, "operations")?;
    if operations.len() != QUALIFYING_OPERATIONS.len() {
        return Err("unexpected operations in joint call evidence".to_string());
    }
    let mut clean_sum = 0_u64;
    for operation in QUALIFYING_OPERATIONS {
        let value = operations
            .get(operation)
            .ok_or_else(|| format!("missing {operation} call evidence"))?;
        clean_sum += validate_operation_calls(operation, value)?;
    }
    if clean_sum != clean_total {
        return Err("operation totals do not sum to clean total".to_string());
    }
    Ok(())
}

fn validate_policy(doc: &Value) -> Result<(String, String, String, String), String> {
    let policy = object(doc, "policy")?;
    let name = map_str(policy, "name")?.to_string();
    let dispatch = map_str(policy, "dispatch")?.to_string();
    let mode = map_str(policy, "mode")?.to_string();
    let fallback = map_str(policy, "fallback")?.to_string();
    if name != POLICY_NAME
        || dispatch != DISPATCH
        || mode != POLICY_MODE
        || fallback != POLICY_FALLBACK
    {
        return Err("policy does not match supported basename-v1 selection".to_string());
    }
    Ok((name, dispatch, mode, fallback))
}

fn validate_files(
    doc: &Value,
    entry_path: &str,
    entry_sha: &str,
    entry_bytes: u64,
) -> Result<Vec<GraphFile>, String> {
    let files = array(doc, "files")?;
    if files.is_empty() || files.len() > MAX_BINDINGS {
        return Err("files list is empty or too large".to_string());
    }
    let mut out = Vec::with_capacity(files.len());
    let mut seen = BTreeSet::new();
    let mut has_entry = false;
    for file in files {
        if !file.is_object() {
            return Err("file record is not an object".to_string());
        }
        let path = required_str(file, "path")?.to_string();
        let sha256 = required_str(file, "sha256")?.to_string();
        let bytes = required_u64(file, "bytes")?;
        if !is_safe_relative_path(&path) || !is_sha256_hex(&sha256) || bytes == 0 {
            return Err("invalid file record".to_string());
        }
        if !seen.insert(path.clone()) {
            return Err("duplicate file record".to_string());
        }
        if path == entry_path {
            if sha256 != entry_sha || bytes != entry_bytes {
                return Err("entry record disagrees with files list".to_string());
            }
            has_entry = true;
        }
        out.push(GraphFile {
            path,
            sha256,
            bytes,
        });
    }
    if !has_entry {
        return Err("files list does not contain the entry record".to_string());
    }
    Ok(out)
}

fn validate_limits(doc: &Value) -> Result<(), String> {
    let limits = array(doc, "limits")?;
    if limits.is_empty() || limits.len() > 32 {
        return Err("limits list is empty or too long".to_string());
    }
    for limit in limits {
        let Some(text) = limit.as_str() else {
            return Err("limit entry is not a string".to_string());
        };
        if text.is_empty() {
            return Err("empty limit entry".to_string());
        }
    }
    Ok(())
}

/// Validate the reviewed graph record's syntax facts and pins without
/// requiring its byte digest.  Used by the graph builder and unit tests.
pub fn validate_graph_document(text: &str) -> Result<PinnedGraph, String> {
    let value: Value =
        serde_json::from_str(text).map_err(|error| format!("invalid graph JSON: {error}"))?;
    check_string_bounds(&value)?;
    if !value.is_object() {
        return Err("graph root is not an object".to_string());
    }
    if required_str(&value, "schema")? != GRAPH_SCHEMA {
        return Err("unsupported graph schema".to_string());
    }
    if required_bool(&value, "whole_file_eligible")? {
        return Err("whole_file_eligible must be false".to_string());
    }
    validate_package(&value)?;
    let (entry_path, entry_sha256, entry_bytes) = validate_entry(&value)?;
    validate_parse(&value)?;
    validate_imports(&value)?;
    validate_calls(&value)?;
    let (policy_name, dispatch, policy_mode, policy_fallback) = validate_policy(&value)?;
    let files = validate_files(&value, &entry_path, &entry_sha256, entry_bytes)?;
    validate_limits(&value)?;
    Ok(PinnedGraph {
        entry_path,
        entry_sha256,
        entry_bytes,
        files,
        policy_name,
        dispatch,
        policy_mode,
        policy_fallback,
    })
}

/// Validate the compile-time embedded graph against its pinned byte digest.
/// Any modification to the graph record is rejected, not silently trusted.
pub fn validate_pinned_graph(
    bytes: &[u8],
    expected_graph_sha256: &str,
) -> Result<PinnedGraph, String> {
    if !is_sha256_hex(expected_graph_sha256) || expected_graph_sha256 == "0".repeat(64) {
        return Err("graph digest pin is not configured".to_string());
    }
    let actual = sha256_hex(bytes);
    if actual != expected_graph_sha256 {
        return Err("embedded graph digest does not match compile-time pin".to_string());
    }
    let text = std::str::from_utf8(bytes).map_err(|_| "embedded graph is not UTF-8".to_string())?;
    validate_graph_document(text)
}

fn validate_facts_document(value: &Value) -> Result<(), String> {
    check_string_bounds(value)?;
    if !value.is_object() {
        return Err("facts root is not an object".to_string());
    }
    if required_u64(value, "schema_version")? != 1 {
        return Err("unsupported facts schema_version".to_string());
    }
    validate_package(value)?;
    let (entry_path, entry_sha256, entry_bytes) = validate_entry(value)?;
    if entry_path != ENTRY_LABEL || entry_sha256 != PINNED_ENTRY_SHA256 || entry_bytes == 0 {
        return Err("facts entry does not match pinned entry".to_string());
    }
    validate_parse(value)?;
    validate_imports(value)?;
    validate_calls(value)?;
    Ok(())
}

fn copy_keys(source: &Map<String, Value>, keys: &[&str]) -> Result<Map<String, Value>, String> {
    let mut out = Map::new();
    for key in keys {
        let value = source
            .get(*key)
            .cloned()
            .ok_or_else(|| format!("facts missing field {key:?}"))?;
        out.insert((*key).to_string(), value);
    }
    Ok(out)
}

/// Aggregate bounded Ozagia syntax facts into the compact reviewed graph.
/// The graph builder refuses any other package/entry pin and rejects
/// snippet-like fields or unbounded strings.
pub fn build_graph_from_facts(facts_bytes: &[u8]) -> Result<String, String> {
    let value: Value = serde_json::from_slice(facts_bytes)
        .map_err(|error| format!("invalid facts JSON: {error}"))?;
    validate_facts_document(&value)?;

    let package = object(&value, "package")?;
    let entry = object(&value, "entry")?;
    let parse = object(&value, "parse")?;
    let imports = object(&value, "imports")?;
    let calls = object(&value, "calls")?;

    let package_out = Value::Object(copy_keys(package, &["name", "version"])?);
    let entry_out = Value::Object(copy_keys(entry, &["path", "sha256", "bytes"])?);
    let parse_out = Value::Object(copy_keys(
        parse,
        &[
            "extractor",
            "suffix_used",
            "has_error",
            "error_nodes",
            "missing_nodes",
            "nodes_total",
            "named_nodes",
            "whole_file_eligible",
            "clean_evidence_only",
        ],
    )?);
    let imports_out = copy_keys(
        imports,
        &[
            "total",
            "path",
            "node:path",
            "clean_total",
            "unclean_excluded",
            "path_bindings",
        ],
    )?;

    let calls_out = Value::Object(copy_keys(
        calls,
        &[
            "total",
            "clean_total",
            "unclean_excluded",
            "error_free_only",
            "required_operations",
            "operations",
        ],
    )?);

    let entry_path = map_str(entry, "path")?;
    let entry_sha = map_str(entry, "sha256")?;
    let entry_bytes = map_u64(entry, "bytes")?;
    let graph = json!({
        "schema": GRAPH_SCHEMA,
        "whole_file_eligible": false,
        "package": package_out,
        "entry": entry_out,
        "files": [{
            "path": entry_path,
            "sha256": entry_sha,
            "bytes": entry_bytes,
        }],
        "policy": {
            "name": POLICY_NAME,
            "dispatch": DISPATCH,
            "mode": POLICY_MODE,
            "fallback": POLICY_FALLBACK,
        },
        "parse": parse_out,
        "imports": imports_out,
        "calls": calls_out,
        "limits": GRAPH_LIMITS,
    });
    let rendered = serde_json::to_string_pretty(&graph)
        .map_err(|error| format!("serialize graph: {error}"))?;
    let rendered = format!("{rendered}\n");
    // Round-trip through the same validator the selector uses.
    validate_graph_document(&rendered)?;
    Ok(rendered)
}

fn policy_matches(graph: &PinnedGraph) -> bool {
    graph.policy_name == POLICY_NAME
        && graph.dispatch == DISPATCH
        && graph.policy_mode == POLICY_MODE
        && graph.policy_fallback == POLICY_FALLBACK
}

fn match_pinned_entry(graph: &PinnedGraph, entry: &Path) -> Result<PathBuf, &'static str> {
    let Ok(canonical_entry) = fs::canonicalize(entry) else {
        return Err(REASON_ENTRY_INVALID);
    };
    let Ok(metadata) = fs::metadata(&canonical_entry) else {
        return Err(REASON_ENTRY_INVALID);
    };
    if !metadata.is_file() {
        return Err(REASON_ENTRY_INVALID);
    }
    let Ok((entry_sha, entry_bytes)) = sha256_file(&canonical_entry) else {
        return Err(REASON_ENTRY_INVALID);
    };
    if entry_sha != graph.entry_sha256
        || entry_sha != PINNED_ENTRY_SHA256
        || entry_bytes != graph.entry_bytes
    {
        return Err(REASON_ENTRY_MISMATCH);
    }
    Ok(canonical_entry)
}

/// Select or reject the pinned `posix-path-v1` dispatch for an entry
/// invocation.  `check_pinned_entry` is set for `--low-memory` while
/// `--disable` is active so the independent V8 option can still be tied to
/// the matched pinned application.  Every rejection is a fallback decision,
/// never a retry.
pub fn evaluate(
    disabled: bool,
    check_pinned_entry: bool,
    entry: &Path,
    preload: &Path,
    addon: &Path,
    graph_bytes: &[u8],
    expected_graph_sha256: &str,
) -> SelectionOutcome {
    let rejected = |reason: &'static str, pinned_app_matched: bool| SelectionOutcome {
        selected: false,
        reason,
        canonical_entry: None,
        canonical_addon: None,
        pinned_app_matched,
    };
    if disabled {
        let matched = if check_pinned_entry {
            validate_pinned_graph(graph_bytes, expected_graph_sha256)
                .ok()
                .filter(policy_matches)
                .is_some_and(|graph| match_pinned_entry(&graph, entry).is_ok())
        } else {
            false
        };
        return rejected(REASON_DISABLED, matched);
    }
    let Ok(graph) = validate_pinned_graph(graph_bytes, expected_graph_sha256) else {
        return rejected(REASON_GRAPH_INVALID, false);
    };
    if !policy_matches(&graph) {
        return rejected(REASON_POLICY_INVALID, false);
    }
    let canonical_entry = match match_pinned_entry(&graph, entry) {
        Ok(path) => path,
        Err(reason) => return rejected(reason, false),
    };
    if validate_files_on_disk(&graph, &canonical_entry).is_err() {
        return rejected(REASON_FILES_INVALID, true);
    }
    if !preload.is_absolute() || !addon.is_absolute() {
        return rejected(REASON_FILES_INVALID, true);
    }
    let Ok(canonical_preload) = fs::canonicalize(preload) else {
        return rejected(REASON_FILES_INVALID, true);
    };
    if !canonical_preload.is_file() {
        return rejected(REASON_FILES_INVALID, true);
    }
    let Ok(canonical_addon) = fs::canonicalize(addon) else {
        return rejected(REASON_FILES_INVALID, true);
    };
    if !canonical_addon.is_file() {
        return rejected(REASON_FILES_INVALID, true);
    }
    SelectionOutcome {
        selected: true,
        reason: REASON_SELECTED,
        canonical_entry: Some(canonical_entry),
        canonical_addon: Some(canonical_addon),
        pinned_app_matched: true,
    }
}

fn validate_files_on_disk(graph: &PinnedGraph, canonical_entry: &Path) -> Result<(), String> {
    let parent = canonical_entry
        .parent()
        .ok_or_else(|| "canonical entry has no parent directory".to_string())?;
    for file in &graph.files {
        let path = if file.path == graph.entry_path {
            canonical_entry.to_path_buf()
        } else {
            parent.join(&file.path)
        };
        let metadata =
            fs::metadata(&path).map_err(|error| format!("stat {}: {error}", path.display()))?;
        if !metadata.is_file() {
            return Err("graph file is not a regular file".to_string());
        }
        let (sha, bytes) = sha256_file(&path)?;
        if sha != file.sha256 || bytes != file.bytes {
            return Err("graph file hash mismatch".to_string());
        }
    }
    Ok(())
}

pub fn selection_json(selected: bool, reason: &str) -> String {
    let escaped = serde_json::to_string(reason).unwrap_or_else(|_| "\"error\"".to_string());
    format!("{{\"selected\":{selected},\"reason\":{escaped}}}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph_bytes() -> &'static [u8] {
        include_bytes!("../graph.json")
    }

    #[test]
    fn embedded_graph_matches_pin_and_structure() {
        let graph = validate_pinned_graph(graph_bytes(), PINNED_GRAPH_SHA256)
            .expect("embedded graph valid");
        assert_eq!(graph.entry_sha256, PINNED_ENTRY_SHA256);
        assert_eq!(graph.dispatch, DISPATCH);
        assert_eq!(sha256_hex(graph_bytes()), PINNED_GRAPH_SHA256);
    }

    #[test]
    fn whole_file_is_explicitly_ineligible_and_clean_only() {
        let value: Value = serde_json::from_slice(graph_bytes()).unwrap();
        assert_eq!(value["whole_file_eligible"], Value::Bool(false));
        assert_eq!(value["parse"]["whole_file_eligible"], Value::Bool(false));
        assert_eq!(value["parse"]["has_error"], Value::Bool(true));
        assert_eq!(value["parse"]["clean_evidence_only"], Value::Bool(true));
        assert_eq!(
            value["parse"]["extractor"],
            Value::String(EXTRACTOR_NAME.to_string())
        );
        let text = String::from_utf8(graph_bytes().to_vec()).unwrap();
        let lower = text.to_ascii_lowercase();
        for forbidden in [
            "snippet\":",
            "source_text\":",
            "raw_source\":",
            "function ",
            "=>",
            "return ",
        ] {
            assert!(
                !lower.contains(forbidden),
                "unexpected source-like content {forbidden:?}"
            );
        }
    }

    #[test]
    fn altered_graph_bytes_never_validate_even_with_changed_pin() {
        let original = std::str::from_utf8(graph_bytes()).unwrap();
        let mutated = original.replacen(ENTRY_LABEL, "index.js ", 1);
        assert_ne!(mutated, original);
        assert!(validate_pinned_graph(mutated.as_bytes(), PINNED_GRAPH_SHA256).is_err());
        let changed_pin = "f".repeat(64);
        assert!(validate_pinned_graph(mutated.as_bytes(), &changed_pin).is_err());
        assert!(validate_pinned_graph(graph_bytes(), &changed_pin).is_err());
    }

    #[test]
    fn altered_semantics_cannot_authorize_unsupported_pin() {
        let original: Value = serde_json::from_slice(graph_bytes()).unwrap();

        let mut entry_changed = original.clone();
        entry_changed["entry"]["sha256"] = Value::String("a".repeat(64));
        entry_changed["files"][0]["sha256"] = Value::String("a".repeat(64));
        assert!(validate_graph_document(&entry_changed.to_string()).is_err());

        let mut policy_changed = original.clone();
        policy_changed["policy"]["dispatch"] = Value::String("other-v1".to_string());
        assert!(validate_graph_document(&policy_changed.to_string()).is_err());

        let mut whole_changed = original.clone();
        whole_changed["whole_file_eligible"] = Value::Bool(true);
        assert!(validate_graph_document(&whole_changed.to_string()).is_err());

        let mut parse_changed = original.clone();
        parse_changed["parse"]["whole_file_eligible"] = Value::Bool(true);
        assert!(validate_graph_document(&parse_changed.to_string()).is_err());

        let mut files_changed = original.clone();
        files_changed["files"][0]["path"] = Value::String("../escape.js".to_string());
        assert!(validate_graph_document(&files_changed.to_string()).is_err());

        let mut calls_changed = original.clone();
        calls_changed["calls"]["operations"]["basename"]["path_bound"]["total"] = Value::from(999);
        assert!(validate_graph_document(&calls_changed.to_string()).is_err());

        let mut dirname_removed = original.clone();
        dirname_removed["calls"]["operations"]["dirname"] = json!({
            "total": 0,
            "path_bound": {
                "total": 0,
                "direct_alias": 0,
                "default_or_namespace_member": 0,
                "posix_or_win32_member": 0,
                "sites": [],
            },
            "unresolved_member": {"total": 0, "sites": []},
        });
        assert!(validate_graph_document(&dirname_removed.to_string())
            .unwrap_err()
            .contains("dirname"));

        let mut snippet = original.clone();
        snippet["extra"] = json!({"snippet": "const source = 1;"});
        assert!(validate_graph_document(&snippet.to_string()).is_err());
    }

    #[test]
    fn builder_rejects_unpinned_package_or_entry() {
        let graph: Value = serde_json::from_slice(graph_bytes()).unwrap();
        let mut facts = json!({
            "schema_version": 1,
            "package": {"name": PACKAGE_NAME, "version": PACKAGE_VERSION},
            "entry": {
                "path": ENTRY_LABEL,
                "sha256": PINNED_ENTRY_SHA256,
                "bytes": graph["entry"]["bytes"],
            },
            "parse": {
                "extractor": EXTRACTOR_NAME,
                "suffix_used": ".js",
                "has_error": true,
                "error_nodes": 1,
                "missing_nodes": 0,
                "nodes_total": 10,
                "named_nodes": 5,
                "whole_file_eligible": false,
                "clean_evidence_only": true,
            },
            "imports": {
                "total": 0,
                "path": 0,
                "node:path": 0,
                "clean_total": 0,
                "unclean_excluded": 0,
                "path_bindings": [],
            },
            "calls": {
                "total": 2,
                "clean_total": 2,
                "unclean_excluded": 0,
                "error_free_only": true,
                "required_operations": ["basename", "dirname"],
                "operations": {
                    "basename": {
                        "total": 1,
                        "path_bound": {
                            "total": 1,
                            "direct_alias": 1,
                            "default_or_namespace_member": 0,
                            "posix_or_win32_member": 0,
                            "sites": [{
                                "line": 1,
                                "kind": "direct_alias",
                                "specifier": "path",
                                "import_line": 1,
                                "arg_count": 1,
                            }],
                        },
                        "unresolved_member": {"total": 0, "sites": []},
                    },
                    "dirname": {
                        "total": 1,
                        "path_bound": {
                            "total": 1,
                            "direct_alias": 1,
                            "default_or_namespace_member": 0,
                            "posix_or_win32_member": 0,
                            "sites": [{
                                "line": 2,
                                "kind": "direct_alias",
                                "specifier": "path",
                                "import_line": 1,
                                "arg_count": 1,
                            }],
                        },
                        "unresolved_member": {"total": 0, "sites": []},
                    },
                },
            },
        });
        assert!(build_graph_from_facts(facts.to_string().as_bytes()).is_ok());
        facts["entry"]["sha256"] = Value::String("b".repeat(64));
        assert!(build_graph_from_facts(facts.to_string().as_bytes()).is_err());
        facts["entry"]["sha256"] = Value::String(PINNED_ENTRY_SHA256.to_string());
        facts["package"]["version"] = Value::String("0.0.370".to_string());
        assert!(build_graph_from_facts(facts.to_string().as_bytes()).is_err());
    }

    #[test]
    fn selection_reason_for_disabled_does_not_require_graph() {
        let outcome = evaluate(
            true,
            false,
            Path::new("/nonexistent"),
            Path::new("/x"),
            Path::new("/y"),
            b"bad",
            "bad",
        );
        assert!(!outcome.selected);
        assert_eq!(outcome.reason, REASON_DISABLED);
        assert!(!outcome.pinned_app_matched);
    }

    #[test]
    fn selection_reason_for_altered_graph() {
        let outcome = evaluate(
            false,
            false,
            Path::new("/nonexistent"),
            Path::new("/x"),
            Path::new("/y"),
            b"{}",
            PINNED_GRAPH_SHA256,
        );
        assert!(!outcome.selected);
        assert_eq!(outcome.reason, REASON_GRAPH_INVALID);
        assert!(!outcome.pinned_app_matched);
    }

    #[test]
    fn stats_json_shape_is_stable() {
        assert_eq!(
            selection_json(true, REASON_SELECTED),
            "{\"selected\":true,\"reason\":\"selected\"}"
        );
        assert_eq!(
            selection_json(false, REASON_DISABLED),
            "{\"selected\":false,\"reason\":\"disabled\"}"
        );
    }
}
