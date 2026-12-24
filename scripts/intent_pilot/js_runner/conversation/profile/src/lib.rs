//! Pinned, reviewed syntax profile and conservative selector for the
//! experimental `posix-path-v1` dispatch policy on Copilot 1.0.63.
//!
//! This crate qualifies the direct official `index.js`, its verified alternate
//! entry `npm-loader.js` (on embedded Node >=24 without optional native
//! packages), and sibling `app.js`, plus the unchanged `package.json` and the
//! Linux x64 `prebuilds/linux-x64/runtime.node` native addon actually loaded
//! by the application.  The embedded graph contains only bounded syntax facts
//! for the pinned entries: hashes, byte sizes, path import bindings,
//! basename/dirname call-site line numbers/classes and explicit limits.  No
//! application source text or snippets are retained or copied.
//!
//! Selection qualifies only when the embedded graph matches its compile-time
//! digest and policy pins, the entry and every pinned payload file match on
//! disk, the dispatch policy is enabled, and the preload/addon arguments are
//! absolute canonicalizable regular files.  For `npm-loader.js`, selection is
//! refused when the optional native `@github/copilot-linux-x64` package is
//! present in Node's package-resolution ancestors.  Every other case falls
//! back to the specified host without preload and without retrying.  This is
//! an experimental profile; the RC1 (0.0.369) pins and policy are not reused.

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

pub const GRAPH_SCHEMA: &str = "ozma-js-chat-profile-graph/2";
pub const POLICY_NAME: &str = "ozma-js-chat-profile-policy/1";
pub const POLICY_MODE: &str = "opt-in-process-wide-preload";
pub const POLICY_FALLBACK: &str = "host-without-preload";
pub const DISPATCH: &str = "posix-path-v1";
pub const QUALIFYING_OPERATIONS: [&str; 2] = ["basename", "dirname"];
pub const PACKAGE_NAME: &str = "@github/copilot";
pub const PACKAGE_VERSION: &str = "1.0.63";
pub const ENTRY_LABEL: &str = "index.js";
pub const APP_LABEL: &str = "app.js";
pub const LOADER_LABEL: &str = "npm-loader.js";
pub const PACKAGE_LABEL: &str = "package.json";
pub const RUNTIME_LABEL: &str = "prebuilds/linux-x64/runtime.node";
pub const EXTRACTOR_NAME: &str = "ozagia.index.js_bindings.parse";

/// SHA-256 and byte length of the unchanged pinned Copilot 1.0.63 `index.js`.
pub const PINNED_ENTRY_SHA256: &str =
    "b2904b2bf518a96c1bd2222b1419fbee0214820534db430c8dac48849baa934d";
pub const PINNED_ENTRY_BYTES: u64 = 16_030;

/// SHA-256 and byte length of the unchanged pinned Copilot 1.0.63 `app.js`.
pub const PINNED_APP_SHA256: &str =
    "4e546b0f9bd7fefaf70613fa6ab6fa970bef0690694a0e6d7a80791b8a0abc03";
pub const PINNED_APP_BYTES: u64 = 9_904_363;

/// SHA-256 and byte length of the unchanged pinned Copilot 1.0.63
/// `npm-loader.js` alternate entry.
pub const PINNED_LOADER_SHA256: &str =
    "75608f8c286d520a1bec7296bcfbf3e19bc65a65d4ee75744ef0fc28325e479b";
pub const PINNED_LOADER_BYTES: u64 = 1_310;

/// SHA-256 and byte length of the pinned `package.json`.
pub const PINNED_PACKAGE_SHA256: &str =
    "0891333133e93d0f81dead37b6d07ae9117c13bbdcc3670478e2e9c325d4e661";
pub const PINNED_PACKAGE_BYTES: u64 = 2_271;

/// SHA-256 and byte length of the Linux x64 `runtime.node` prebuild loaded by
/// this pinned application.
pub const PINNED_RUNTIME_SHA256: &str =
    "ac6f36a82c72c552a2927b1b06c6b297ccdf6072d52b879ab365e6090f523150";
pub const PINNED_RUNTIME_BYTES: u64 = 37_386_920;

/// SHA-256 of the checked-in `graph.json` bytes.  Any alteration to the graph
/// record, including a different payload pin, changes this digest and makes
/// the selector reject the embedded graph instead of silently authorizing it.
pub const PINNED_GRAPH_SHA256: &str =
    "fb5ddee8ebb6455dd12418745079fba1e88931a4ab210a172837c7119aa6a68c";

pub const ENV_ENTRY: &str = "OZMA_JS_ENTRY";
pub const ENV_APP: &str = "OZMA_JS_APP";
pub const ENV_DISPATCH: &str = "OZMA_JS_DISPATCH";
pub const ENV_ADDON: &str = "OZMA_JS_ADDON";
pub const ENV_STATS: &str = "OZMA_JS_STATS";
pub const ENV_ATTRIBUTION: &str = "OZMA_JS_ATTRIBUTION";
pub const ENV_KEYS: [&str; 6] = [
    ENV_ENTRY,
    ENV_APP,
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
pub const REASON_PAYLOAD_INVALID: &str = "payload_invalid";
pub const REASON_PAYLOAD_MISMATCH: &str = "payload_sha256_mismatch";
pub const REASON_NATIVE_PACKAGE: &str = "native_package_present";
pub const REASON_FILES_INVALID: &str = "files_invalid";

const EXPECTED_ASSETS: [(&str, &str, u64); 2] = [
    (PACKAGE_LABEL, PINNED_PACKAGE_SHA256, PINNED_PACKAGE_BYTES),
    (RUNTIME_LABEL, PINNED_RUNTIME_SHA256, PINNED_RUNTIME_BYTES),
];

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

const GRAPH_LIMITS: [&str; 11] = [
    "Static syntax inventory for the pinned Copilot 1.0.63 profile; the application is not executed by extraction and no source text or snippets are retained.",
    "whole_file_eligible is false: only error-free import/call subtrees contribute bounded evidence; app.js contains parser ERROR nodes.",
    "Import bindings and call classes are syntactic evidence without scope or shadow resolution; they do not prove runtime call targets or immediate caller counts.",
    "Both index.js and app.js must have error-free path-bound evidence for basename and dirname under the joint posix-path-v1 policy.",
    "Unresolved basename/dirname member calls are counted separately and are not attributed to path/node:path.",
    "Selection authorizes one process-wide preload dispatch for posix-path-v1; it does not establish per-call-site replacement or per-entry replacement.",
    "Payload pins cover index.js, app.js, npm-loader.js, package.json and prebuilds/linux-x64/runtime.node by SHA-256 and byte length only; they do not establish full application compatibility.",
    "npm-loader.js is an alternate entry only for embedded Node >=24 without optional native packages; selection is refused when @github/copilot-linux-x64 is present.",
    "OZMA_JS_APP is diagnostic metadata only; it never gates or enables dispatch and attribution remains opt-in.",
    "Graph hashes authenticate the pinned payload bytes only; they do not establish runtime call counts, native execution, provider continuity or memory savings.",
    "This is an experimental conversational-profile binding with no production enablement, publishing or account/provider claim; the RC1 0.0.369 pins are separate and unchanged.",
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    Index,
    Loader,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedGraph {
    pub entry: GraphFile,
    pub app: GraphFile,
    pub loader: GraphFile,
    pub assets: Vec<GraphFile>,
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
    pub canonical_app: Option<PathBuf>,
    pub canonical_addon: Option<PathBuf>,
    /// True when the embedded graph and policy are valid and the pinned entry
    /// plus every pinned payload file match on disk, even if native dispatch
    /// is disabled or a dispatch file check failed.  Used only for the
    /// independent `--low-memory` V8 host option.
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
    if map_str(package, "name")? != PACKAGE_NAME || map_str(package, "version")? != PACKAGE_VERSION
    {
        return Err("package pin does not match the reviewed profile record".to_string());
    }
    Ok(())
}

fn validate_entry_header(
    value: &Value,
    label: &str,
    expected_sha: &str,
    expected_bytes: u64,
) -> Result<GraphFile, String> {
    let path = required_str(value, "path")?.to_string();
    let sha256 = required_str(value, "sha256")?.to_string();
    let bytes = required_u64(value, "bytes")?;
    if path != label || !is_safe_relative_path(&path) {
        return Err(format!("{label} path does not match the reviewed pin"));
    }
    if !is_sha256_hex(&sha256) || sha256 != expected_sha {
        return Err(format!("{label} digest does not match the reviewed pin"));
    }
    if bytes != expected_bytes || bytes == 0 {
        return Err(format!(
            "{label} byte length does not match the reviewed pin"
        ));
    }
    Ok(GraphFile {
        path,
        sha256,
        bytes,
    })
}

fn validate_parse(entry: &Value, label: &str) -> Result<(), String> {
    let parse = object(entry, "parse")?;
    if map_str(parse, "extractor")? != EXTRACTOR_NAME {
        return Err(format!("{label}: unexpected extractor name"));
    }
    if map_str(parse, "suffix_used")? != ".js" {
        return Err(format!("{label}: unexpected parser suffix"));
    }
    if map_u64(parse, "nodes_total")? == 0 {
        return Err(format!("{label}: parser node count is zero"));
    }
    let has_error = map_bool(parse, "has_error")?;
    if map_bool(parse, "whole_file_eligible")? {
        return Err(format!(
            "{label}: whole_file_eligible must be false for this record"
        ));
    }
    if !map_bool(parse, "clean_evidence_only")? {
        return Err(format!("{label}: clean_evidence_only must be true"));
    }
    let error_nodes = map_u64(parse, "error_nodes")?;
    if has_error != (error_nodes > 0) {
        return Err(format!(
            "{label}: parse error flag does not match error node count"
        ));
    }
    Ok(())
}

fn validate_imports(entry: &Value, label: &str) -> Result<(), String> {
    let imports = object(entry, "imports")?;
    let total = map_u64(imports, "total")?;
    let path = map_u64(imports, "path")?;
    let node_path = map_u64(imports, "node:path")?;
    let clean_total = map_u64(imports, "clean_total")?;
    let unclean_excluded = map_u64(imports, "unclean_excluded")?;
    if total != path + node_path {
        return Err(format!(
            "{label}: import specifier counts do not sum to total"
        ));
    }
    if total != clean_total + unclean_excluded {
        return Err(format!(
            "{label}: clean/unclean import counts do not sum to total"
        ));
    }
    if clean_total == 0 {
        return Err(format!(
            "{label}: missing error-free POSIX path import evidence"
        ));
    }
    let bindings = map_array(imports, "path_bindings")?;
    if bindings.is_empty() || bindings.len() > MAX_BINDINGS {
        return Err(format!(
            "{label}: missing or oversized path import bindings"
        ));
    }
    let mut seen = BTreeSet::new();
    for binding in bindings {
        if !binding.is_object() {
            return Err(format!("{label}: import binding is not an object"));
        }
        let line = required_u64(binding, "line")?;
        let specifier = required_str(binding, "specifier")?;
        let kind = required_str(binding, "kind")?;
        let local = required_str(binding, "local")?;
        if line == 0 || !is_safe_identifier(local) {
            return Err(format!(
                "{label}: invalid import binding line or local name"
            ));
        }
        if specifier != "path" && specifier != "node:path" {
            return Err(format!("{label}: unsupported import specifier"));
        }
        let imported = match kind {
            "default" | "namespace" => {
                if binding.get("imported").is_some() {
                    return Err(format!(
                        "{label}: default/namespace binding unexpectedly has imported name"
                    ));
                }
                None
            }
            "named" => {
                let imported = required_str(binding, "imported")?;
                if !matches!(imported, "basename" | "dirname" | "posix" | "win32") {
                    return Err(format!(
                        "{label}: named binding is not path-function relevant"
                    ));
                }
                Some(imported)
            }
            _ => return Err(format!("{label}: unsupported import binding kind")),
        };
        let key = (
            line,
            specifier.to_string(),
            kind.to_string(),
            local.to_string(),
            imported.map(str::to_string),
        );
        if !seen.insert(key) {
            return Err(format!("{label}: duplicate import binding record"));
        }
    }
    Ok(())
}

fn validate_operation_calls(operation: &str, label: &str, value: &Value) -> Result<u64, String> {
    let op = value
        .as_object()
        .ok_or_else(|| format!("{label}: {operation} call evidence is not an object"))?;
    let total = map_u64(op, "total")?;
    let path_bound = map_object(op, "path_bound")?;
    let pb_total = map_u64(path_bound, "total")?;
    if pb_total == 0 {
        return Err(format!(
            "{label}: missing qualifying error-free path-bound {operation} evidence"
        ));
    }
    let direct = map_u64(path_bound, "direct_alias")?;
    let default_member = map_u64(path_bound, "default_or_namespace_member")?;
    let posix_member = map_u64(path_bound, "posix_or_win32_member")?;
    if pb_total != direct + default_member + posix_member {
        return Err(format!(
            "{label}: {operation} path-bound call classes do not sum to total"
        ));
    }
    let sites = map_array(path_bound, "sites")?;
    if sites.len() > MAX_SITES || sites.len() as u64 != pb_total {
        return Err(format!(
            "{label}: {operation} path-bound call site list does not match total"
        ));
    }
    let mut observed = (0_u64, 0_u64, 0_u64);
    for site in sites {
        if !site.is_object() {
            return Err(format!("{label}: call site is not an object"));
        }
        let line = required_u64(site, "line")?;
        let import_line = required_u64(site, "import_line")?;
        let arg_count = required_u64(site, "arg_count")?;
        let specifier = required_str(site, "specifier")?;
        let kind = required_str(site, "kind")?;
        if line == 0 || import_line == 0 || arg_count > 16 {
            return Err(format!("{label}: invalid path-bound call site fact"));
        }
        if specifier != "path" && specifier != "node:path" {
            return Err(format!(
                "{label}: path-bound call has unsupported specifier"
            ));
        }
        match kind {
            "direct_alias" => observed.0 += 1,
            "default_or_namespace_member" => observed.1 += 1,
            "posix_or_win32_member" => observed.2 += 1,
            _ => return Err(format!("{label}: unsupported path-bound call kind")),
        }
    }
    if observed != (direct, default_member, posix_member) {
        return Err(format!(
            "{label}: {operation} path-bound call class counts do not match sites"
        ));
    }

    let unresolved = map_object(op, "unresolved_member")?;
    let unresolved_total = map_u64(unresolved, "total")?;
    let unresolved_sites = map_array(unresolved, "sites")?;
    if unresolved_sites.len() > MAX_SITES || unresolved_sites.len() as u64 != unresolved_total {
        return Err(format!(
            "{label}: {operation} unresolved call site list does not match total"
        ));
    }
    for site in unresolved_sites {
        if !site.is_object() {
            return Err(format!("{label}: unresolved call site is not an object"));
        }
        if required_u64(site, "line")? == 0 || required_u64(site, "arg_count")? > 16 {
            return Err(format!("{label}: invalid unresolved call site fact"));
        }
    }
    if total != pb_total + unresolved_total {
        return Err(format!(
            "{label}: {operation} path-bound and unresolved calls do not sum to total"
        ));
    }
    Ok(total)
}

fn validate_calls(entry: &Value, label: &str) -> Result<(), String> {
    let calls = object(entry, "calls")?;
    let total = map_u64(calls, "total")?;
    let clean_total = map_u64(calls, "clean_total")?;
    let unclean_excluded = map_u64(calls, "unclean_excluded")?;
    if total != clean_total + unclean_excluded {
        return Err(format!(
            "{label}: clean/unclean call counts do not sum to total"
        ));
    }
    if clean_total == 0 {
        return Err(format!(
            "{label}: missing error-free POSIX path call evidence"
        ));
    }
    if !map_bool(calls, "error_free_only")? {
        return Err(format!("{label}: calls.error_free_only must be true"));
    }
    let required = map_array(calls, "required_operations")?;
    if required.len() != QUALIFYING_OPERATIONS.len()
        || required
            .iter()
            .zip(QUALIFYING_OPERATIONS.iter())
            .any(|(value, expected)| value.as_str() != Some(*expected))
    {
        return Err(format!(
            "{label}: required_operations must be [basename, dirname]"
        ));
    }
    let operations = map_object(calls, "operations")?;
    if operations.len() != QUALIFYING_OPERATIONS.len() {
        return Err(format!(
            "{label}: unexpected operations in joint call evidence"
        ));
    }
    let mut clean_sum = 0_u64;
    for operation in QUALIFYING_OPERATIONS {
        let value = operations
            .get(operation)
            .ok_or_else(|| format!("{label}: missing {operation} call evidence"))?;
        clean_sum += validate_operation_calls(operation, label, value)?;
    }
    if clean_sum != clean_total {
        return Err(format!(
            "{label}: operation totals do not sum to clean total"
        ));
    }
    Ok(())
}

fn validate_entry_evidence(
    value: &Value,
    label: &str,
    expected_sha: &str,
    expected_bytes: u64,
) -> Result<GraphFile, String> {
    if !value.is_object() {
        return Err(format!("{label}: entry record is not an object"));
    }
    let file = validate_entry_header(value, label, expected_sha, expected_bytes)?;
    validate_parse(value, label)?;
    validate_imports(value, label)?;
    validate_calls(value, label)?;
    Ok(file)
}

fn validate_asset_record(
    value: &Value,
    expected_path: &str,
    expected_sha: &str,
    expected_bytes: u64,
) -> Result<GraphFile, String> {
    if !value.is_object() {
        return Err("asset record is not an object".to_string());
    }
    let path = required_str(value, "path")?.to_string();
    let sha256 = required_str(value, "sha256")?.to_string();
    let bytes = required_u64(value, "bytes")?;
    if path != expected_path || !is_safe_relative_path(&path) {
        return Err("asset path does not match the reviewed pin".to_string());
    }
    if !is_sha256_hex(&sha256) || sha256 != expected_sha {
        return Err(format!(
            "{expected_path}: asset digest does not match the reviewed pin"
        ));
    }
    if bytes != expected_bytes || bytes == 0 {
        return Err(format!(
            "{expected_path}: asset byte length does not match the reviewed pin"
        ));
    }
    Ok(GraphFile {
        path,
        sha256,
        bytes,
    })
}

fn validate_assets(value: &Value) -> Result<Vec<GraphFile>, String> {
    let assets = value
        .get("assets")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing or non-array field \"assets\"".to_string())?;
    if assets.len() != EXPECTED_ASSETS.len() {
        return Err("assets list does not match the reviewed pins".to_string());
    }
    let mut out = Vec::with_capacity(assets.len());
    for (index, item) in assets.iter().enumerate() {
        let (path, sha256, bytes) = EXPECTED_ASSETS[index];
        out.push(validate_asset_record(item, path, sha256, bytes)?);
    }
    Ok(out)
}

fn validate_loader(doc: &Value) -> Result<GraphFile, String> {
    let loader = doc
        .get("loader")
        .ok_or_else(|| "missing field \"loader\"".to_string())?;
    validate_asset_record(
        loader,
        LOADER_LABEL,
        PINNED_LOADER_SHA256,
        PINNED_LOADER_BYTES,
    )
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
        return Err("policy does not match the supported conversational profile".to_string());
    }
    let entries = map_array(policy, "entries")?;
    if entries.len() != 2
        || entries[0].as_str() != Some(ENTRY_LABEL)
        || entries[1].as_str() != Some(APP_LABEL)
    {
        return Err("policy entries must be [index.js, app.js]".to_string());
    }
    Ok((name, dispatch, mode, fallback))
}

fn validate_files(
    doc: &Value,
    entry: &GraphFile,
    app: &GraphFile,
    loader: &GraphFile,
    assets: &[GraphFile],
) -> Result<Vec<GraphFile>, String> {
    let files = array(doc, "files")?;
    if files.len() != 5 || files.len() > MAX_BINDINGS {
        return Err("files list must contain exactly the five pinned payload files".to_string());
    }
    let mut out = Vec::with_capacity(files.len());
    let mut seen = BTreeSet::new();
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
        let expected = if path == ENTRY_LABEL {
            entry
        } else if path == APP_LABEL {
            app
        } else if path == LOADER_LABEL {
            loader
        } else {
            assets
                .iter()
                .find(|asset| asset.path == path)
                .ok_or_else(|| "file record is not part of the reviewed payload".to_string())?
        };
        if sha256 != expected.sha256 || bytes != expected.bytes {
            return Err("file record disagrees with the reviewed pins".to_string());
        }
        out.push(GraphFile {
            path,
            sha256,
            bytes,
        });
    }
    for expected in [entry, app, loader, &assets[0], &assets[1]] {
        if !seen.contains(&expected.path) {
            return Err("files list is missing a reviewed payload file".to_string());
        }
    }
    Ok(out)
}

fn validate_entries(doc: &Value) -> Result<(GraphFile, GraphFile), String> {
    let entries = object(doc, "entries")?;
    if entries.len() != 2 {
        return Err("entries must contain exactly index.js and app.js".to_string());
    }
    let Some(index_value) = entries.get(ENTRY_LABEL) else {
        return Err("missing index.js entry evidence".to_string());
    };
    let Some(app_value) = entries.get(APP_LABEL) else {
        return Err("missing app.js entry evidence".to_string());
    };
    let entry = validate_entry_evidence(
        index_value,
        ENTRY_LABEL,
        PINNED_ENTRY_SHA256,
        PINNED_ENTRY_BYTES,
    )?;
    let app = validate_entry_evidence(app_value, APP_LABEL, PINNED_APP_SHA256, PINNED_APP_BYTES)?;
    Ok((entry, app))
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
    let (entry, app) = validate_entries(&value)?;
    let loader = validate_loader(&value)?;
    let assets = validate_assets(&value)?;
    let (policy_name, dispatch, policy_mode, policy_fallback) = validate_policy(&value)?;
    let files = validate_files(&value, &entry, &app, &loader, &assets)?;
    validate_limits(&value)?;
    Ok(PinnedGraph {
        entry,
        app,
        loader,
        assets,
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
    if required_u64(value, "schema_version")? != 2 {
        return Err("unsupported facts schema_version".to_string());
    }
    validate_package(value)?;
    let _ = validate_entries(value)?;
    validate_loader(value)?;
    validate_assets(value)?;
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

fn copy_entry(entries: &Map<String, Value>, label: &str) -> Result<Map<String, Value>, String> {
    let source = entries
        .get(label)
        .and_then(Value::as_object)
        .ok_or_else(|| format!("facts missing entry {label:?}"))?;
    let mut out = copy_keys(source, &["path", "sha256", "bytes"])?;
    let parse = source
        .get("parse")
        .and_then(Value::as_object)
        .ok_or_else(|| format!("{label}: missing parse facts"))?;
    out.insert(
        "parse".to_string(),
        Value::Object(copy_keys(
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
        )?),
    );
    let imports = source
        .get("imports")
        .and_then(Value::as_object)
        .ok_or_else(|| format!("{label}: missing import facts"))?;
    out.insert(
        "imports".to_string(),
        Value::Object(copy_keys(
            imports,
            &[
                "total",
                "path",
                "node:path",
                "clean_total",
                "unclean_excluded",
                "path_bindings",
            ],
        )?),
    );
    let calls = source
        .get("calls")
        .and_then(Value::as_object)
        .ok_or_else(|| format!("{label}: missing call facts"))?;
    out.insert(
        "calls".to_string(),
        Value::Object(copy_keys(
            calls,
            &[
                "total",
                "clean_total",
                "unclean_excluded",
                "error_free_only",
                "required_operations",
                "operations",
            ],
        )?),
    );
    Ok(out)
}

fn copy_asset(assets: &[Value]) -> Result<Vec<Value>, String> {
    if assets.len() != EXPECTED_ASSETS.len() {
        return Err("facts assets do not match reviewed pins".to_string());
    }
    let mut out = Vec::with_capacity(assets.len());
    for (index, asset) in assets.iter().enumerate() {
        let object = asset
            .as_object()
            .ok_or_else(|| "facts asset record is not an object".to_string())?;
        out.push(Value::Object(copy_keys(
            object,
            &["path", "sha256", "bytes"],
        )?));
        let (path, sha256, bytes) = EXPECTED_ASSETS[index];
        let _ = validate_asset_record(asset, path, sha256, bytes)?;
    }
    Ok(out)
}

/// Aggregate bounded Ozagia syntax facts for index.js and app.js plus asset
/// pins into the compact reviewed profile graph.  The graph builder refuses
/// any other package/entry/payload pin and rejects snippet-like fields or
/// unbounded strings.
pub fn build_graph_from_facts(facts_bytes: &[u8]) -> Result<String, String> {
    let value: Value = serde_json::from_slice(facts_bytes)
        .map_err(|error| format!("invalid facts JSON: {error}"))?;
    validate_facts_document(&value)?;

    let package = object(&value, "package")?;
    let entries = object(&value, "entries")?;
    let loader = value
        .get("loader")
        .and_then(Value::as_object)
        .ok_or_else(|| "facts missing loader object".to_string())?;
    let assets = value
        .get("assets")
        .and_then(Value::as_array)
        .ok_or_else(|| "facts missing assets array".to_string())?;

    let package_out = Value::Object(copy_keys(package, &["name", "version"])?);
    let index_out = Value::Object(copy_entry(entries, ENTRY_LABEL)?);
    let app_out = Value::Object(copy_entry(entries, APP_LABEL)?);
    let loader_out = Value::Object(copy_keys(loader, &["path", "sha256", "bytes"])?);
    let assets_out = Value::Array(copy_asset(assets)?);

    let files = json!([
        {
            "path": ENTRY_LABEL,
            "sha256": PINNED_ENTRY_SHA256,
            "bytes": PINNED_ENTRY_BYTES,
        },
        {
            "path": APP_LABEL,
            "sha256": PINNED_APP_SHA256,
            "bytes": PINNED_APP_BYTES,
        },
        {
            "path": LOADER_LABEL,
            "sha256": PINNED_LOADER_SHA256,
            "bytes": PINNED_LOADER_BYTES,
        },
        {
            "path": PACKAGE_LABEL,
            "sha256": PINNED_PACKAGE_SHA256,
            "bytes": PINNED_PACKAGE_BYTES,
        },
        {
            "path": RUNTIME_LABEL,
            "sha256": PINNED_RUNTIME_SHA256,
            "bytes": PINNED_RUNTIME_BYTES,
        },
    ]);

    let mut entries_out = Map::new();
    entries_out.insert(ENTRY_LABEL.to_string(), index_out);
    entries_out.insert(APP_LABEL.to_string(), app_out);

    let graph = json!({
        "schema": GRAPH_SCHEMA,
        "whole_file_eligible": false,
        "package": package_out,
        "loader": loader_out,
        "files": files,
        "policy": {
            "name": POLICY_NAME,
            "dispatch": DISPATCH,
            "mode": POLICY_MODE,
            "fallback": POLICY_FALLBACK,
            "entries": [ENTRY_LABEL, APP_LABEL],
        },
        "entries": Value::Object(entries_out),
        "assets": assets_out,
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

fn match_pinned_entry(
    graph: &PinnedGraph,
    entry: &Path,
) -> Result<(PathBuf, EntryKind), &'static str> {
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
    let matches_index = entry_sha == graph.entry.sha256
        && entry_sha == PINNED_ENTRY_SHA256
        && entry_bytes == graph.entry.bytes
        && entry_bytes == PINNED_ENTRY_BYTES;
    let matches_loader = entry_sha == graph.loader.sha256
        && entry_sha == PINNED_LOADER_SHA256
        && entry_bytes == graph.loader.bytes
        && entry_bytes == PINNED_LOADER_BYTES;
    if matches_index {
        Ok((canonical_entry, EntryKind::Index))
    } else if matches_loader {
        Ok((canonical_entry, EntryKind::Loader))
    } else {
        Err(REASON_ENTRY_MISMATCH)
    }
}

/// True when Node's package resolution could find the optional native
/// `@github/copilot-linux-x64` package from either the canonical or original
/// entry path.  Checked conservatively along every ancestor.
fn optional_native_package_present(canonical_entry: &Path, original_entry: &Path) -> bool {
    for candidate in [canonical_entry, original_entry] {
        let mut current = candidate.parent();
        while let Some(dir) = current {
            let native = dir
                .join("node_modules")
                .join("@github")
                .join("copilot-linux-x64");
            if fs::symlink_metadata(&native).is_ok() {
                return true;
            }
            current = dir.parent();
        }
    }
    false
}

/// Verify every pinned payload file relative to the canonical entry's package
/// directory, returning the canonical `app.js` path.  The entry bytes were
/// already checked by `match_pinned_entry`; all five pinned files are always
/// verified, including the other supported entry.
fn validate_payload_on_disk(
    graph: &PinnedGraph,
    canonical_entry: &Path,
) -> Result<PathBuf, &'static str> {
    let Some(parent) = canonical_entry.parent() else {
        return Err(REASON_PAYLOAD_INVALID);
    };
    let mut canonical_app: Option<PathBuf> = None;
    for file in &graph.files {
        let candidate = parent.join(&file.path);
        let Ok(canonical) = fs::canonicalize(&candidate) else {
            return Err(REASON_PAYLOAD_INVALID);
        };
        let Ok(metadata) = fs::metadata(&canonical) else {
            return Err(REASON_PAYLOAD_INVALID);
        };
        if !metadata.is_file() {
            return Err(REASON_PAYLOAD_INVALID);
        }
        let Ok((sha, bytes)) = sha256_file(&canonical) else {
            return Err(REASON_PAYLOAD_INVALID);
        };
        if sha != file.sha256 || bytes != file.bytes {
            return Err(REASON_PAYLOAD_MISMATCH);
        }
        if file.path == graph.app.path {
            canonical_app = Some(canonical);
        }
    }
    canonical_app.ok_or(REASON_PAYLOAD_INVALID)
}

fn matched_pinned_payload(
    graph: &PinnedGraph,
    entry: &Path,
) -> Result<(PathBuf, EntryKind, PathBuf), &'static str> {
    let (canonical_entry, kind) = match_pinned_entry(graph, entry)?;
    let canonical_app = validate_payload_on_disk(graph, &canonical_entry)?;
    if kind == EntryKind::Loader && optional_native_package_present(&canonical_entry, entry) {
        return Err(REASON_NATIVE_PACKAGE);
    }
    Ok((canonical_entry, kind, canonical_app))
}

/// Select or reject the pinned `posix-path-v1` dispatch for a supported
/// Copilot 1.0.63 entry invocation (`index.js` or `npm-loader.js`).
/// `check_pinned_entry` is set for `--low-memory` while `--disable` is active
/// so the independent V8 option can still be tied to the matched pinned
/// payload.  Every rejection is a fallback decision, never a retry.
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
        canonical_app: None,
        canonical_addon: None,
        pinned_app_matched,
    };
    if disabled {
        let matched = if check_pinned_entry {
            validate_pinned_graph(graph_bytes, expected_graph_sha256)
                .ok()
                .filter(policy_matches)
                .is_some_and(|graph| matched_pinned_payload(&graph, entry).is_ok())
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
    let (canonical_entry, _kind, canonical_app) = match matched_pinned_payload(&graph, entry) {
        Ok(matched) => matched,
        Err(reason) => return rejected(reason, false),
    };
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
        canonical_app: Some(canonical_app),
        canonical_addon: Some(canonical_addon),
        pinned_app_matched: true,
    }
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
            .expect("embedded profile graph valid");
        assert_eq!(graph.entry.sha256, PINNED_ENTRY_SHA256);
        assert_eq!(graph.app.sha256, PINNED_APP_SHA256);
        assert_eq!(graph.loader.sha256, PINNED_LOADER_SHA256);
        assert_eq!(graph.assets[0].sha256, PINNED_PACKAGE_SHA256);
        assert_eq!(graph.assets[1].sha256, PINNED_RUNTIME_SHA256);
        assert_eq!(graph.files.len(), 5);
        assert_eq!(graph.dispatch, DISPATCH);
        assert_eq!(sha256_hex(graph_bytes()), PINNED_GRAPH_SHA256);
    }

    #[test]
    fn both_entries_are_clean_evidence_only_and_source_free() {
        let value: Value = serde_json::from_slice(graph_bytes()).unwrap();
        assert_eq!(value["whole_file_eligible"], Value::Bool(false));
        for label in [ENTRY_LABEL, APP_LABEL] {
            let entry = &value["entries"][label];
            assert_eq!(entry["parse"]["whole_file_eligible"], Value::Bool(false));
            assert_eq!(entry["parse"]["clean_evidence_only"], Value::Bool(true));
            assert_eq!(
                entry["parse"]["extractor"],
                Value::String(EXTRACTOR_NAME.to_string())
            );
            assert!(entry["imports"]["clean_total"].as_u64().unwrap() > 0);
            assert!(
                entry["calls"]["operations"]["basename"]["path_bound"]["total"]
                    .as_u64()
                    .unwrap()
                    > 0
            );
            assert!(
                entry["calls"]["operations"]["dirname"]["path_bound"]["total"]
                    .as_u64()
                    .unwrap()
                    > 0
            );
        }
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
    fn altered_semantics_cannot_authorize_unsupported_payload() {
        let original: Value = serde_json::from_slice(graph_bytes()).unwrap();

        let mut entry_changed = original.clone();
        entry_changed["entries"]["index.js"]["sha256"] = Value::String("a".repeat(64));
        assert!(validate_graph_document(&entry_changed.to_string()).is_err());

        let mut app_changed = original.clone();
        app_changed["entries"]["app.js"]["sha256"] = Value::String("a".repeat(64));
        assert!(validate_graph_document(&app_changed.to_string()).is_err());

        let mut loader_changed = original.clone();
        loader_changed["loader"]["sha256"] = Value::String("a".repeat(64));
        assert!(validate_graph_document(&loader_changed.to_string()).is_err());

        let mut loader_missing = original.clone();
        loader_missing.as_object_mut().unwrap().remove("loader");
        assert!(validate_graph_document(&loader_missing.to_string()).is_err());

        let mut package_changed = original.clone();
        package_changed["assets"][0]["sha256"] = Value::String("a".repeat(64));
        assert!(validate_graph_document(&package_changed.to_string()).is_err());

        let mut runtime_changed = original.clone();
        runtime_changed["assets"][1]["sha256"] = Value::String("a".repeat(64));
        assert!(validate_graph_document(&runtime_changed.to_string()).is_err());

        let mut policy_changed = original.clone();
        policy_changed["policy"]["dispatch"] = Value::String("other-v1".to_string());
        assert!(validate_graph_document(&policy_changed.to_string()).is_err());

        let mut whole_changed = original.clone();
        whole_changed["whole_file_eligible"] = Value::Bool(true);
        assert!(validate_graph_document(&whole_changed.to_string()).is_err());

        let mut parse_changed = original.clone();
        parse_changed["entries"]["app.js"]["parse"]["whole_file_eligible"] = Value::Bool(true);
        assert!(validate_graph_document(&parse_changed.to_string()).is_err());

        let mut files_changed = original.clone();
        files_changed["files"][0]["path"] = Value::String("../escape.js".to_string());
        assert!(validate_graph_document(&files_changed.to_string()).is_err());

        let mut files_missing = original.clone();
        files_missing["files"] = json!([
            {"path": ENTRY_LABEL, "sha256": PINNED_ENTRY_SHA256, "bytes": PINNED_ENTRY_BYTES},
            {"path": APP_LABEL, "sha256": PINNED_APP_SHA256, "bytes": PINNED_APP_BYTES},
            {"path": PACKAGE_LABEL, "sha256": PINNED_PACKAGE_SHA256, "bytes": PINNED_PACKAGE_BYTES},
        ]);
        assert!(validate_graph_document(&files_missing.to_string()).is_err());

        let mut loader_file_missing = original.clone();
        loader_file_missing["files"]
            .as_array_mut()
            .unwrap()
            .retain(|f| f["path"] != LOADER_LABEL);
        assert!(validate_graph_document(&loader_file_missing.to_string()).is_err());

        let mut calls_changed = original.clone();
        calls_changed["entries"]["app.js"]["calls"]["operations"]["basename"]["path_bound"]
            ["total"] = Value::from(999);
        assert!(validate_graph_document(&calls_changed.to_string()).is_err());

        let mut app_dirname_removed = original.clone();
        app_dirname_removed["entries"]["app.js"]["calls"]["operations"]["dirname"] = json!({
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
        assert!(validate_graph_document(&app_dirname_removed.to_string())
            .unwrap_err()
            .contains("dirname"));

        let mut imports_removed = original.clone();
        imports_removed["entries"]["app.js"]["imports"]["clean_total"] = Value::from(0);
        assert!(validate_graph_document(&imports_removed.to_string()).is_err());

        let mut app_missing = original.clone();
        app_missing["entries"]
            .as_object_mut()
            .unwrap()
            .remove(APP_LABEL);
        assert!(validate_graph_document(&app_missing.to_string()).is_err());

        let mut snippet = original.clone();
        snippet["extra"] = json!({"snippet": "const source = 1;"});
        assert!(validate_graph_document(&snippet.to_string()).is_err());
    }

    fn facts_from_graph() -> Value {
        let graph: Value = serde_json::from_slice(graph_bytes()).unwrap();
        let entries = graph["entries"].clone();
        json!({
            "schema_version": 2,
            "package": {"name": PACKAGE_NAME, "version": PACKAGE_VERSION},
            "loader": graph["loader"].clone(),
            "entries": entries,
            "assets": graph["assets"].clone(),
        })
    }

    #[test]
    fn builder_rejects_unpinned_package_or_payload() {
        let facts = facts_from_graph();
        assert!(build_graph_from_facts(facts.to_string().as_bytes()).is_ok());

        for mutate in [
            |f: &mut Value| f["package"]["version"] = Value::String("1.0.64".to_string()),
            |f: &mut Value| {
                f["entries"]["index.js"]["sha256"] = Value::String("b".repeat(64));
            },
            |f: &mut Value| {
                f["entries"]["app.js"]["sha256"] = Value::String("b".repeat(64));
            },
            |f: &mut Value| {
                f["loader"]["sha256"] = Value::String("b".repeat(64));
            },
            |f: &mut Value| {
                f["loader"]["path"] = Value::String("other-loader.js".to_string());
            },
            |f: &mut Value| {
                f["assets"][0]["sha256"] = Value::String("b".repeat(64));
            },
            |f: &mut Value| {
                f["assets"][1]["sha256"] = Value::String("b".repeat(64));
            },
            |f: &mut Value| {
                f["assets"][1]["path"] =
                    Value::String("prebuilds/darwin-arm64/runtime.node".to_string());
            },
        ] {
            let mut changed = facts.clone();
            mutate(&mut changed);
            assert!(build_graph_from_facts(changed.to_string().as_bytes()).is_err());
        }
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
        assert_eq!(
            selection_json(false, REASON_PAYLOAD_MISMATCH),
            "{\"selected\":false,\"reason\":\"payload_sha256_mismatch\"}"
        );
        assert_eq!(
            selection_json(false, REASON_NATIVE_PACKAGE),
            "{\"selected\":false,\"reason\":\"native_package_present\"}"
        );
    }
}
