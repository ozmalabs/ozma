//! Static graph aggregation for the pinned Copilot JS application.
//!
//! Python performs read-only discovery, hashing and bounded Ozagia tree-sitter
//! extraction, then sends syntax facts over stdin.  This crate resolves module
//! specifiers, computes closures/cycles, aggregates static import/require,
//! Node API, worker/addon boundary and parse-failure inventories, and applies
//! the conservative placement-eligibility rules.  No source text is retained.

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::time::Instant;

const SCHEMA: &str = "ozma-js-runner.graph/1";
const POLICY: &str = "conservative-placement/1";
const JS_SUFFIXES: [&str; 3] = ["js", "mjs", "cjs"];

const NODE_BUILTINS: &[&str] = &[
    "assert",
    "assert/strict",
    "async_hooks",
    "buffer",
    "child_process",
    "cluster",
    "console",
    "constants",
    "crypto",
    "dgram",
    "diagnostics_channel",
    "dns",
    "dns/promises",
    "domain",
    "events",
    "fs",
    "fs/promises",
    "http",
    "http2",
    "https",
    "inspector",
    "inspector/promises",
    "module",
    "net",
    "os",
    "path",
    "path/posix",
    "path/win32",
    "perf_hooks",
    "process",
    "punycode",
    "querystring",
    "readline",
    "readline/promises",
    "repl",
    "sea",
    "sqlite",
    "stream",
    "stream/consumers",
    "stream/promises",
    "stream/web",
    "string_decoder",
    "sys",
    "test",
    "test/reporters",
    "timers",
    "timers/promises",
    "tls",
    "trace_events",
    "tty",
    "url",
    "util",
    "util/types",
    "v8",
    "vm",
    "wasi",
    "worker_threads",
    "zlib",
];

const NODE_GLOBALS: &[&str] = &[
    "process",
    "Buffer",
    "require",
    "__dirname",
    "__filename",
    "setImmediate",
];

fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut out, "{:02x}", byte);
    }
    out
}

fn field_str<'a>(value: &'a Value, key: &str) -> Result<&'a str, String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing string field '{key}'"))
}

fn opt_str<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn field_u64(value: &Value, key: &str) -> Result<u64, String> {
    value
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("missing unsigned integer field '{key}'"))
}

fn opt_u64(value: &Value, key: &str) -> u64 {
    value.get(key).and_then(Value::as_u64).unwrap_or(0)
}

fn opt_bool(value: &Value, key: &str) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(false)
}

#[derive(Clone)]
struct EdgeInput {
    kind: String,
    specifier: Option<String>,
    count: u64,
}

#[derive(Clone)]
struct BoundaryLiteral {
    category: String,
    value: String,
    count: u64,
}

#[derive(Clone)]
struct FileInput {
    path: String,
    sha256: String,
    bytes: u64,
    lines: u64,
    utf8: bool,
    parser: String,
    parser_suffix_used: String,
    parse_status: String,
    parse_error: String,
    tree_returned: bool,
    has_error: bool,
    error_nodes: u64,
    missing_nodes: u64,
    nodes_total: u64,
    named_nodes: u64,
    errors: Vec<Value>,
    missing: Vec<Value>,
    edges: Vec<EdgeInput>,
    globals: BTreeMap<String, u64>,
    worker_constructors: u64,
    worker_api_refs: BTreeMap<String, u64>,
    boundary_literals: Vec<BoundaryLiteral>,
    require_shim_defined: bool,
    create_require_calls: u64,
    eval_calls: u64,
    function_constructors: u64,
    process_loading_calls: u64,
    network_calls: u64,
}

#[derive(Clone)]
struct EntrySeed {
    kind: String,
    path: String,
}

fn parse_count_map(value: &Value, key: &str) -> BTreeMap<String, u64> {
    let mut map = BTreeMap::new();
    if let Some(obj) = value.get(key).and_then(Value::as_object) {
        for (name, count) in obj {
            if let Some(n) = count.as_u64() {
                if n > 0 {
                    map.insert(name.clone(), n);
                }
            }
        }
    }
    map
}

fn parse_file(item: &Value) -> Result<FileInput, String> {
    let path = field_str(item, "path")?.to_string();
    let sha256 = field_str(item, "sha256")?.to_string();
    if sha256.len() != 64 {
        return Err(format!("invalid sha256 for {path}"));
    }
    let mut edges = Vec::new();
    for (index, edge) in item
        .get("edges")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .enumerate()
    {
        let kind = field_str(edge, "kind")
            .map_err(|e| format!("{path} edge[{index}]: {e}"))?
            .to_string();
        let specifier = edge
            .get("specifier")
            .and_then(Value::as_str)
            .map(str::to_string);
        let count = opt_u64(edge, "count");
        if count == 0 {
            return Err(format!("{path} edge[{index}] has zero count"));
        }
        edges.push(EdgeInput {
            kind,
            specifier,
            count,
        });
    }
    let mut boundary_literals = Vec::new();
    for literal in item
        .get("boundary_literals")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
        let category = literal
            .get("category")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let value = literal
            .get("value")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let count = opt_u64(literal, "count");
        if !category.is_empty() && !value.is_empty() && count > 0 {
            boundary_literals.push(BoundaryLiteral {
                category,
                value,
                count,
            });
        }
    }
    let mut worker_api_refs = BTreeMap::new();
    if let Some(obj) = item.get("worker_api_refs").and_then(Value::as_object) {
        for (name, count) in obj {
            if let Some(n) = count.as_u64() {
                if n > 0 {
                    worker_api_refs.insert(name.clone(), n);
                }
            }
        }
    }
    Ok(FileInput {
        path,
        sha256,
        bytes: field_u64(item, "bytes")?,
        lines: opt_u64(item, "lines"),
        utf8: opt_bool(item, "utf8"),
        parser: opt_str(item, "parser").unwrap_or("unknown").to_string(),
        parser_suffix_used: opt_str(item, "parser_suffix_used")
            .unwrap_or(".js")
            .to_string(),
        parse_status: opt_str(item, "parse_status")
            .unwrap_or("unknown")
            .to_string(),
        parse_error: opt_str(item, "parse_error").unwrap_or("").to_string(),
        tree_returned: opt_bool(item, "tree_returned"),
        has_error: opt_bool(item, "has_error"),
        error_nodes: opt_u64(item, "error_nodes"),
        missing_nodes: opt_u64(item, "missing_nodes"),
        nodes_total: opt_u64(item, "nodes_total"),
        named_nodes: opt_u64(item, "named_nodes"),
        errors: item
            .get("errors")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
        missing: item
            .get("missing")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
        edges,
        globals: parse_count_map(item, "globals"),
        worker_constructors: opt_u64(item, "worker_constructors"),
        worker_api_refs,
        boundary_literals,
        require_shim_defined: opt_bool(item, "require_shim_defined"),
        create_require_calls: opt_u64(item, "create_require_calls"),
        eval_calls: opt_u64(item, "eval_calls"),
        function_constructors: opt_u64(item, "function_constructors"),
        process_loading_calls: opt_u64(item, "process_loading_calls"),
        network_calls: opt_u64(item, "network_calls"),
    })
}

fn parse_files(input: &Value) -> Result<BTreeMap<String, FileInput>, String> {
    let mut files = BTreeMap::new();
    for (index, item) in input
        .get("files")
        .and_then(Value::as_array)
        .ok_or("missing files array")?
        .iter()
        .enumerate()
    {
        let file = parse_file(item).map_err(|e| format!("file record {index}: {e}"))?;
        if files.insert(file.path.clone(), file).is_some() {
            return Err(format!("duplicate file path in input record {index}"));
        }
    }
    if files.is_empty() {
        return Err("no JavaScript files were extracted".to_string());
    }
    Ok(files)
}

fn normalize_builtin(spec: &str) -> Option<String> {
    if let Some(stripped) = spec.strip_prefix("node:") {
        return Some(stripped.to_string());
    }
    if NODE_BUILTINS.contains(&spec) {
        return Some(spec.to_string());
    }
    None
}

fn extension_of(path: &str) -> Option<&str> {
    let last = path.rsplit('/').next().unwrap_or(path);
    let pos = last.rfind('.')?;
    if pos == 0 {
        return None;
    }
    Some(&last[pos + 1..])
}

fn normalize_join(base_dir: &str, spec: &str) -> Option<String> {
    if spec.starts_with('/') {
        return None;
    }
    let mut parts: Vec<&str> = base_dir.split('/').filter(|s| !s.is_empty()).collect();
    for segment in spec.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

fn resolve_js_candidate(path: &str, files: &BTreeMap<String, FileInput>) -> Option<String> {
    if files.contains_key(path) {
        return Some(path.to_string());
    }
    let last = path.rsplit('/').next().unwrap_or(path);
    if let Some(dot) = last.rfind('.') {
        let stem = &path[..path.len() - last.len() + dot];
        for suffix in [".js", ".mjs", ".cjs"] {
            let candidate = format!("{stem}{suffix}");
            if files.contains_key(&candidate) {
                return Some(candidate);
            }
        }
    } else {
        for suffix in [".js", ".mjs", ".cjs"] {
            let candidate = format!("{path}{suffix}");
            if files.contains_key(&candidate) {
                return Some(candidate);
            }
        }
    }
    for index in ["index.js", "index.mjs", "index.cjs"] {
        let candidate = format!("{path}/{index}");
        if files.contains_key(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn parent_dir(path: &str) -> &str {
    path.rsplit_once('/').map(|(dir, _)| dir).unwrap_or("")
}

fn is_addon_package_name(name: &str) -> bool {
    name.starts_with("@img/")
        || name.starts_with("@teddyzhu/")
        || matches!(name, "sharp" | "clipboard" | "keytar")
}

fn split_package(spec: &str) -> (String, String) {
    let parts: Vec<&str> = spec.split('/').collect();
    if spec.starts_with('@') && parts.len() >= 2 {
        let name = format!("{}/{}", parts[0], parts[1]);
        let subpath = if parts.len() > 2 {
            parts[2..].join("/")
        } else {
            String::new()
        };
        (name, subpath)
    } else {
        let name = parts[0].to_string();
        let subpath = if parts.len() > 1 {
            parts[1..].join("/")
        } else {
            String::new()
        };
        (name, subpath)
    }
}

fn package_dir_candidates(importer: &str, package: &str) -> Vec<String> {
    let mut dirs = Vec::new();
    let mut base = parent_dir(importer);
    loop {
        if base.is_empty() {
            dirs.push(format!("node_modules/{package}"));
        } else {
            dirs.push(format!("{base}/node_modules/{package}"));
        }
        if base.is_empty() {
            break;
        }
        base = parent_dir(base);
    }
    dirs
}

fn package_dir_known(
    candidate: &str,
    files: &BTreeMap<String, FileInput>,
    package_dirs: &BTreeSet<String>,
    assets: &BTreeSet<String>,
) -> bool {
    if package_dirs.contains(candidate) {
        return true;
    }
    let prefix = format!("{candidate}/");
    if files.keys().any(|path| path.starts_with(&prefix)) {
        return true;
    }
    if assets.iter().any(|path| path.starts_with(&prefix)) {
        return true;
    }
    // A package can be an empty directory or contain only package metadata;
    // package_dirs already covers any directory with a package.json.
    false
}

fn resolve_package_js(
    package_dir: &str,
    subpath: &str,
    files: &BTreeMap<String, FileInput>,
) -> Option<String> {
    if !subpath.is_empty() {
        return resolve_js_candidate(&format!("{package_dir}/{subpath}"), files);
    }
    resolve_js_candidate(package_dir, files)
}

enum Resolution {
    NodeBuiltin {
        builtin: String,
    },
    File {
        target: String,
        kind: &'static str,
        scope: String,
    },
    AddonBoundary {
        package: String,
        package_present: bool,
        package_path: Option<String>,
        asset_present: bool,
    },
    WasmBoundary {
        candidate: String,
        asset_present: bool,
    },
    RelativeUnresolved {
        candidate: String,
    },
    ExternalUnresolved {
        package: String,
    },
    Nonliteral,
}

fn has_asset_prefix(assets: &BTreeSet<String>, prefix: &str) -> bool {
    let slash = format!("{prefix}/");
    assets.iter().any(|path| path.starts_with(&slash))
}

fn resolve_spec(
    importer: &str,
    spec: &str,
    files: &BTreeMap<String, FileInput>,
    package_dirs: &BTreeSet<String>,
    assets: &BTreeSet<String>,
) -> Resolution {
    if spec.is_empty() {
        return Resolution::RelativeUnresolved {
            candidate: String::new(),
        };
    }
    if let Some(builtin) = normalize_builtin(spec) {
        return Resolution::NodeBuiltin { builtin };
    }
    if spec.starts_with('.') {
        let base_dir = parent_dir(importer);
        let Some(path) = normalize_join(base_dir, spec) else {
            return Resolution::RelativeUnresolved {
                candidate: spec.to_string(),
            };
        };
        if let Some(target) = resolve_js_candidate(&path, files) {
            return Resolution::File {
                target,
                kind: "relative_js",
                scope: "relative".to_string(),
            };
        }
        if extension_of(&path) == Some("node") {
            return Resolution::AddonBoundary {
                package: String::new(),
                package_present: false,
                package_path: None,
                asset_present: assets.contains(&path),
            };
        }
        if extension_of(&path) == Some("wasm") {
            return Resolution::WasmBoundary {
                asset_present: assets.contains(&path),
                candidate: path,
            };
        }
        return Resolution::RelativeUnresolved { candidate: path };
    }

    let (package, subpath) = split_package(spec);
    let mut found_dirs = Vec::new();
    for candidate in package_dir_candidates(importer, &package) {
        if package_dir_known(&candidate, files, package_dirs, assets) {
            found_dirs.push((candidate, "node_modules_ancestor".to_string()));
            break;
        }
    }
    if found_dirs.is_empty() {
        let suffix = format!("/node_modules/{package}");
        for dir in package_dirs {
            if dir == &package || dir.ends_with(&suffix) {
                found_dirs.push((dir.clone(), "package_root_search".to_string()));
            }
        }
    }
    if let Some((package_dir, scope)) = found_dirs.first() {
        if let Some(target) = resolve_package_js(package_dir, &subpath, files) {
            return Resolution::File {
                target,
                kind: "bare_resolved_js",
                scope: scope.clone(),
            };
        }
        if is_addon_package_name(&package) || has_asset_prefix(assets, package_dir) {
            return Resolution::AddonBoundary {
                package: package.clone(),
                package_present: true,
                package_path: Some(package_dir.clone()),
                asset_present: has_asset_prefix(assets, package_dir),
            };
        }
        return Resolution::ExternalUnresolved {
            package: package.clone(),
        };
    }
    if is_addon_package_name(&package) {
        return Resolution::AddonBoundary {
            package,
            package_present: false,
            package_path: None,
            asset_present: false,
        };
    }
    Resolution::ExternalUnresolved { package }
}

fn resolution_json(
    resolution: &Resolution,
    specifier: &str,
) -> (Value, Option<String>, Option<String>) {
    match resolution {
        Resolution::NodeBuiltin { builtin } => (
            json!({"kind": "node_builtin", "builtin": builtin}),
            Some(builtin.clone()),
            None,
        ),
        Resolution::File {
            target,
            kind,
            scope,
        } => (
            json!({"kind": kind, "target": target, "scope": scope}),
            None,
            Some(target.clone()),
        ),
        Resolution::AddonBoundary {
            package,
            package_present,
            package_path,
            asset_present,
        } => (
            json!({
                "kind": "addon_boundary",
                "package": package,
                "package_present": package_present,
                "package_path": package_path,
                "asset_present": asset_present,
            }),
            None,
            None,
        ),
        Resolution::WasmBoundary {
            candidate,
            asset_present,
        } => (
            json!({
                "kind": "wasm_boundary",
                "candidate": candidate,
                "asset_present": asset_present,
            }),
            None,
            None,
        ),
        Resolution::RelativeUnresolved { candidate } => (
            json!({
                "kind": "relative_unresolved",
                "candidate": candidate,
                "specifier": specifier,
            }),
            None,
            None,
        ),
        Resolution::ExternalUnresolved { package } => (
            json!({
                "kind": "external_unresolved",
                "package": package,
                "specifier": specifier,
            }),
            None,
            None,
        ),
        Resolution::Nonliteral => (json!({"kind": "nonliteral"}), None, None),
    }
}

fn parse_package(input: &Value) -> Result<(Map<String, Value>, Value), String> {
    let package_wire = input
        .get("package_json")
        .ok_or("missing package_json metadata")?;
    let text = field_str(package_wire, "text")?;
    let parsed: Value =
        serde_json::from_str(text).map_err(|error| format!("invalid package.json: {error}"))?;
    let mut info = Map::new();
    info.insert(
        "name".to_string(),
        Value::String(opt_str(&parsed, "name").unwrap_or("unknown").to_string()),
    );
    info.insert(
        "version".to_string(),
        Value::String(opt_str(&parsed, "version").unwrap_or("unknown").to_string()),
    );
    info.insert(
        "type".to_string(),
        Value::String(opt_str(&parsed, "type").unwrap_or("").to_string()),
    );
    info.insert(
        "engines_node".to_string(),
        parsed
            .get("engines")
            .and_then(|engines| engines.get("node"))
            .and_then(Value::as_str)
            .map(|value| Value::String(value.to_string()))
            .unwrap_or(Value::Null),
    );
    info.insert(
        "build_git_commit".to_string(),
        parsed
            .get("buildMetadata")
            .and_then(|metadata| metadata.get("gitCommit"))
            .and_then(Value::as_str)
            .map(|value| Value::String(value.to_string()))
            .unwrap_or(Value::Null),
    );
    info.insert(
        "package_json_path".to_string(),
        Value::String(
            opt_str(package_wire, "path")
                .unwrap_or("package.json")
                .to_string(),
        ),
    );
    info.insert(
        "package_json_sha256".to_string(),
        Value::String(opt_str(package_wire, "sha256").unwrap_or("").to_string()),
    );
    info.insert(
        "package_json_bytes".to_string(),
        json!(opt_u64(package_wire, "bytes")),
    );
    Ok((info, parsed))
}

fn normalize_entry_path(raw: &str) -> String {
    raw.trim_start_matches("./").replace('\\', "/")
}

fn is_js_path(raw: &str) -> bool {
    match extension_of(raw) {
        Some(ext) => JS_SUFFIXES.contains(&ext),
        None => false,
    }
}

fn collect_export_entries(
    value: &Value,
    subpath: &str,
    out: &mut Vec<EntrySeed>,
    seen: &mut BTreeSet<(String, String)>,
) {
    match value {
        Value::String(text) if is_js_path(text) => {
            let kind = if subpath == "./sdk" || subpath == "sdk" {
                "sdk".to_string()
            } else {
                "export".to_string()
            };
            let path = normalize_entry_path(text);
            if seen.insert((kind.clone(), path.clone())) {
                out.push(EntrySeed { kind, path });
            }
        }
        Value::Object(map) => {
            for (key, item) in map {
                if key == "types" {
                    continue;
                }
                let next_subpath = if key.starts_with('.') || key.starts_with("./") {
                    key.as_str()
                } else {
                    subpath
                };
                collect_export_entries(item, next_subpath, out, seen);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_export_entries(item, subpath, out, seen);
            }
        }
        _ => {}
    }
}

fn discover_entries(pkg: &Value, files: &BTreeMap<String, FileInput>) -> Vec<EntrySeed> {
    let mut entries = Vec::new();
    let mut seen = BTreeSet::new();
    if let Some(bin) = pkg.get("bin") {
        match bin {
            Value::String(path) => {
                let path = normalize_entry_path(path);
                if seen.insert(("bin".to_string(), path.clone())) {
                    entries.push(EntrySeed {
                        kind: "bin".to_string(),
                        path,
                    });
                }
            }
            Value::Object(map) => {
                for (_name, value) in map {
                    if let Some(path) = value.as_str() {
                        let path = normalize_entry_path(path);
                        if seen.insert(("bin".to_string(), path.clone())) {
                            entries.push(EntrySeed {
                                kind: "bin".to_string(),
                                path,
                            });
                        }
                    }
                }
            }
            _ => {}
        }
    }
    if let Some(exports) = pkg.get("exports") {
        collect_export_entries(exports, "", &mut entries, &mut seen);
    }
    for path in files.keys() {
        if path.starts_with("worker/") {
            let kind = "worker".to_string();
            if seen.insert((kind.clone(), path.clone())) {
                entries.push(EntrySeed {
                    kind,
                    path: path.clone(),
                });
            }
        }
    }
    entries.sort_by(|a, b| {
        let rank = |kind: &str| match kind {
            "bin" => 0,
            "sdk" => 1,
            "worker" => 2,
            "export" => 3,
            _ => 4,
        };
        (rank(&a.kind), &a.kind, &a.path).cmp(&(rank(&b.kind), &b.kind, &b.path))
    });
    entries
}

fn closure_for(start: &str, outgoing: &BTreeMap<String, BTreeSet<String>>) -> BTreeSet<String> {
    let mut seen = BTreeSet::new();
    seen.insert(start.to_string());
    let mut queue = VecDeque::new();
    queue.push_back(start.to_string());
    while let Some(current) = queue.pop_front() {
        if let Some(targets) = outgoing.get(&current) {
            for target in targets {
                if seen.insert(target.clone()) {
                    queue.push_back(target.clone());
                }
            }
        }
    }
    seen
}

fn compute_cycles(
    nodes: &BTreeSet<String>,
    adjacency: &BTreeMap<String, BTreeSet<String>>,
) -> Vec<Value> {
    struct Tarjan<'a> {
        adjacency: &'a BTreeMap<String, BTreeSet<String>>,
        index: BTreeMap<String, usize>,
        low: BTreeMap<String, usize>,
        on_stack: BTreeSet<String>,
        stack: Vec<String>,
        next: usize,
        components: Vec<Vec<String>>,
    }
    impl<'a> Tarjan<'a> {
        fn visit(&mut self, node: &str) {
            let idx = self.next;
            self.next += 1;
            self.index.insert(node.to_string(), idx);
            self.low.insert(node.to_string(), idx);
            self.stack.push(node.to_string());
            self.on_stack.insert(node.to_string());
            if let Some(targets) = self.adjacency.get(node) {
                for target in targets {
                    if !self.index.contains_key(target) {
                        self.visit(target);
                        let low_target = *self.low.get(target).unwrap_or(&usize::MAX);
                        let low_node = *self.low.get(node).unwrap_or(&usize::MAX);
                        if low_target < low_node {
                            self.low.insert(node.to_string(), low_target);
                        }
                    } else if self.on_stack.contains(target) {
                        let target_index = *self.index.get(target).unwrap_or(&usize::MAX);
                        let low_node = *self.low.get(node).unwrap_or(&usize::MAX);
                        if target_index < low_node {
                            self.low.insert(node.to_string(), target_index);
                        }
                    }
                }
            }
            let idx_node = *self.index.get(node).unwrap_or(&usize::MAX);
            let low_node = *self.low.get(node).unwrap_or(&usize::MAX);
            if low_node == idx_node {
                let mut component = Vec::new();
                while let Some(item) = self.stack.pop() {
                    self.on_stack.remove(&item);
                    component.push(item.clone());
                    if item == node {
                        break;
                    }
                }
                self.components.push(component);
            }
        }
    }
    let mut state = Tarjan {
        adjacency,
        index: BTreeMap::new(),
        low: BTreeMap::new(),
        on_stack: BTreeSet::new(),
        stack: Vec::new(),
        next: 0,
        components: Vec::new(),
    };
    for node in nodes {
        if !state.index.contains_key(node) {
            state.visit(node);
        }
    }
    let mut cycles = Vec::new();
    for mut component in state.components {
        if component.len() > 1 {
            component.sort();
            cycles.push(json!({
                "kind": "mutual_cycle",
                "files": component,
            }));
        } else if let Some(only) = component.first() {
            let self_loop = adjacency
                .get(only)
                .map(|targets| targets.contains(only))
                .unwrap_or(false);
            if self_loop {
                cycles.push(json!({
                    "kind": "self_cycle",
                    "files": [only],
                }));
            }
        }
    }
    cycles.sort_by(|a, b| {
        let fa = a["files"][0].as_str().unwrap_or("");
        let fb = b["files"][0].as_str().unwrap_or("");
        fa.cmp(fb)
    });
    cycles
}

fn role_for(
    path: &str,
    bytes: u64,
    entry_kinds: &BTreeSet<String>,
    reasons: &BTreeSet<String>,
) -> String {
    if entry_kinds.contains("bin") {
        return "app_entry".to_string();
    }
    if entry_kinds.contains("sdk") {
        return "sdk_entry".to_string();
    }
    if entry_kinds.contains("worker") || path.starts_with("worker/") {
        return "worker_entry".to_string();
    }
    if bytes == 0 {
        return "empty_stub".to_string();
    }
    if reasons.contains("wasm_boundary") && path.ends_with(".node.js") {
        return "wasm_addon_runtime".to_string();
    }
    if path.contains("/node_modules/@emnapi/runtime/") {
        return "wasm_runtime_support".to_string();
    }
    if path.starts_with("clipboard/") && reasons.contains("addon_boundary") {
        return "native_addon_loader".to_string();
    }
    if reasons.contains("addon_boundary") {
        return "addon_module".to_string();
    }
    if reasons.contains("worker_boundary") {
        return "worker_module".to_string();
    }
    if reasons.contains("node_api_dependency") {
        return "node_module".to_string();
    }
    "pure_js_module".to_string()
}

fn sorted_map_json(map: &BTreeMap<String, u64>) -> Value {
    let mut obj = Map::new();
    for (key, value) in map {
        obj.insert(key.clone(), json!(value));
    }
    Value::Object(obj)
}

fn build_report(input: &Value) -> Result<Value, String> {
    let compute_start = Instant::now();
    let files = parse_files(input)?;
    let (package_wire, parsed_pkg) = parse_package(input)?;
    let entries = discover_entries(&parsed_pkg, &files);
    let assets: Vec<Value> = input
        .get("boundary_assets")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let asset_paths: BTreeSet<String> = input
        .get("boundary_assets")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("path").and_then(Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let package_dirs: BTreeSet<String> = input
        .get("package_dirs")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    let mut outgoing: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut resolved_edges: Vec<Value> = Vec::new();
    let mut file_imports: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    let mut file_builtins: BTreeMap<String, BTreeMap<String, u64>> = BTreeMap::new();
    let mut file_globals: BTreeMap<String, BTreeMap<String, u64>> = BTreeMap::new();
    let mut file_own_reasons: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut file_effects: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut file_resolution_counts: BTreeMap<String, BTreeMap<String, u64>> = BTreeMap::new();
    let mut file_edge_counts: BTreeMap<String, BTreeMap<String, u64>> = BTreeMap::new();

    for file in files.values() {
        let mut own_reasons = BTreeSet::new();
        let mut imports_wire = Vec::new();
        let mut builtins: BTreeMap<String, u64> = BTreeMap::new();
        let mut resolution_counts: BTreeMap<String, u64> = BTreeMap::new();
        let mut edge_counts: BTreeMap<String, u64> = BTreeMap::new();
        let mut effects = BTreeSet::new();
        let mut has_worker_threads = false;
        let mut has_addon_edge = false;
        let mut has_wasm_edge = false;

        if !file.utf8 {
            own_reasons.insert("invalid_utf8".to_string());
        } else if file.parse_status == "parse_exception" {
            own_reasons.insert("parse_exception".to_string());
        } else if file.parse_status != "ok" {
            own_reasons.insert("parse_error".to_string());
        } else if file.has_error || file.error_nodes > 0 || file.missing_nodes > 0 {
            own_reasons.insert("parse_errors".to_string());
        }
        if file.bytes == 0 {
            own_reasons.insert("empty_file".to_string());
        }
        if file.require_shim_defined {
            own_reasons.insert("require_shim".to_string());
        }
        if file.create_require_calls > 0 {
            own_reasons.insert("create_require".to_string());
            effects.insert("create_require".to_string());
        }
        if file.eval_calls > 0 {
            own_reasons.insert("eval_call".to_string());
            effects.insert("eval_call".to_string());
        }
        if file.function_constructors > 0 {
            own_reasons.insert("function_constructor".to_string());
            effects.insert("function_constructor".to_string());
        }
        if file.process_loading_calls > 0 {
            own_reasons.insert("process_loading".to_string());
            effects.insert("process_loading".to_string());
        }
        if file.network_calls > 0 {
            own_reasons.insert("network_api".to_string());
            effects.insert("network_call".to_string());
        }

        for edge in &file.edges {
            edge_counts.insert(
                edge.kind.clone(),
                edge_counts.get(&edge.kind).cloned().unwrap_or(0) + edge.count,
            );
            if edge.kind == "dynamic_import" || edge.kind == "dynamic_import_nonliteral" {
                own_reasons.insert("dynamic_import".to_string());
                effects.insert(edge.kind.clone());
            }
            if edge.kind == "require_nonliteral" || edge.kind == "require_shim_nonliteral" {
                own_reasons.insert("dynamic_require".to_string());
                effects.insert(edge.kind.clone());
            }
            if edge.kind == "require_shim" || edge.kind == "require_shim_nonliteral" {
                own_reasons.insert("require_shim".to_string());
                effects.insert("require_shim".to_string());
            }
            if edge.kind == "require" {
                effects.insert("require_call".to_string());
            }
            let resolution = match &edge.specifier {
                None => Resolution::Nonliteral,
                Some(specifier) => {
                    resolve_spec(&file.path, specifier, &files, &package_dirs, &asset_paths)
                }
            };
            let (resolution_value, builtin_opt, target_opt) = match &edge.specifier {
                None => (json!({"kind": "nonliteral"}), None, None),
                Some(specifier) => resolution_json(&resolution, specifier),
            };
            let resolution_kind = resolution_value
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string();
            *resolution_counts
                .entry(resolution_kind.clone())
                .or_insert(0) += edge.count;
            if let Some(specifier) = &edge.specifier {
                imports_wire.push(json!({
                    "specifier": specifier,
                    "kind": edge.kind,
                    "count": edge.count,
                    "resolution": resolution_value,
                }));
            } else {
                imports_wire.push(json!({
                    "specifier": Value::Null,
                    "kind": edge.kind,
                    "count": edge.count,
                    "resolution": resolution_value,
                }));
            }
            if let Some(builtin) = builtin_opt {
                *builtins.entry(builtin.clone()).or_insert(0) += edge.count;
                if builtin == "worker_threads" {
                    has_worker_threads = true;
                }
            }
            if let Some(target) = target_opt {
                outgoing
                    .entry(file.path.clone())
                    .or_default()
                    .insert(target.clone());
                resolved_edges.push(json!({
                    "from": file.path,
                    "to": target,
                    "specifier": edge.specifier,
                    "kind": edge.kind,
                    "count": edge.count,
                }));
            }
            match resolution_kind.as_str() {
                "relative_unresolved" => {
                    own_reasons.insert("unresolved_import".to_string());
                }
                "external_unresolved" => {
                    own_reasons.insert("external_dependency".to_string());
                }
                "addon_boundary" => {
                    own_reasons.insert("addon_boundary".to_string());
                    has_addon_edge = true;
                }
                "wasm_boundary" => {
                    own_reasons.insert("wasm_boundary".to_string());
                    has_wasm_edge = true;
                }
                _ => {}
            }
        }

        let has_node_global = file
            .globals
            .keys()
            .any(|name| NODE_GLOBALS.contains(&name.as_str()));
        if !builtins.is_empty() || has_node_global {
            own_reasons.insert("node_api_dependency".to_string());
            effects.insert("node_api".to_string());
        }
        if file.globals.get("WebAssembly").copied().unwrap_or(0) > 0 {
            own_reasons.insert("wasm_boundary".to_string());
            effects.insert("wasm_boundary".to_string());
        }
        let has_worker_literal = file.boundary_literals.iter().any(|literal| {
            matches!(
                literal.category.as_str(),
                "worker_script_path" | "worker_runtime"
            )
        });
        let has_addon_literal = file.boundary_literals.iter().any(|literal| {
            matches!(
                literal.category.as_str(),
                "native_addon_path" | "addon_package" | "prebuild_marker"
            )
        });
        let has_wasm_literal = file
            .boundary_literals
            .iter()
            .any(|literal| literal.category == "wasm_path");
        if has_worker_threads
            || file.worker_constructors > 0
            || !file.worker_api_refs.is_empty()
            || has_worker_literal
            || file.path.starts_with("worker/")
        {
            own_reasons.insert("worker_boundary".to_string());
            effects.insert("worker_boundary".to_string());
        }
        if has_addon_edge || has_addon_literal {
            own_reasons.insert("addon_boundary".to_string());
            effects.insert("addon_boundary".to_string());
        }
        if has_wasm_edge || has_wasm_literal {
            own_reasons.insert("wasm_boundary".to_string());
            effects.insert("wasm_boundary".to_string());
        }
        if file.require_shim_defined {
            effects.insert("require_shim".to_string());
        }
        if file.worker_constructors > 0 {
            effects.insert("worker_constructor".to_string());
        }
        if !own_reasons.is_empty() {
            // Eligibility is conservative; no implicit allow reason exists.
        }

        file_imports.insert(file.path.clone(), imports_wire);
        file_builtins.insert(file.path.clone(), builtins);
        file_globals.insert(file.path.clone(), file.globals.clone());
        file_own_reasons.insert(file.path.clone(), own_reasons);
        file_effects.insert(file.path.clone(), effects);
        file_resolution_counts.insert(file.path.clone(), resolution_counts);
        file_edge_counts.insert(file.path.clone(), edge_counts);
    }

    let all_paths: BTreeSet<String> = files.keys().cloned().collect();
    let cycles = compute_cycles(&all_paths, &outgoing);

    let mut file_closures: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut file_closure_reasons: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for path in files.keys() {
        let closure = closure_for(path, &outgoing);
        let mut reasons = BTreeSet::new();
        for member in &closure {
            if let Some(own) = file_own_reasons.get(member) {
                reasons.extend(own.iter().cloned());
            }
        }
        file_closures.insert(path.clone(), closure.into_iter().collect());
        file_closure_reasons.insert(path.clone(), reasons);
    }

    let mut entries_wire = Vec::new();
    let mut closure_manifests = Map::new();
    let mut entry_keys_by_path: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut entry_kinds_by_path: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for seed in &entries {
        let key = format!("{}:{}", seed.kind, seed.path);
        entry_kinds_by_path
            .entry(seed.path.clone())
            .or_default()
            .insert(seed.kind.clone());
        let exists = files.contains_key(&seed.path);
        let (closure_files, reasons): (Vec<String>, BTreeSet<String>) = if exists {
            let closure = closure_for(&seed.path, &outgoing);
            let mut reasons = BTreeSet::new();
            for member in &closure {
                if let Some(own) = file_own_reasons.get(member) {
                    reasons.extend(own.iter().cloned());
                }
            }
            (closure.into_iter().collect(), reasons)
        } else {
            let mut reasons = BTreeSet::new();
            reasons.insert("missing_entry".to_string());
            (Vec::new(), reasons)
        };
        let mut manifest_material = String::new();
        let mut closure_bytes = 0u64;
        for member in &closure_files {
            entry_keys_by_path
                .entry(member.clone())
                .or_default()
                .insert(key.clone());
            if let Some(file) = files.get(member) {
                manifest_material.push_str(&format!("{}\0{}\n", member, file.sha256));
                closure_bytes += file.bytes;
            }
        }
        let manifest_sha = sha256_hex(manifest_material.as_bytes());
        closure_manifests.insert(key.clone(), Value::String(manifest_sha.clone()));
        entries_wire.push(json!({
            "kind": seed.kind,
            "path": seed.path,
            "exists": exists,
            "closure": closure_files,
            "closure_bytes": closure_bytes,
            "closure_sha256": manifest_sha,
            "eligible": reasons.is_empty(),
            "reasons": reasons.into_iter().collect::<Vec<_>>(),
        }));
    }

    // Aggregate top-level node API inventory.
    let mut aggregate_builtins: BTreeMap<String, u64> = BTreeMap::new();
    let mut aggregate_globals: BTreeMap<String, u64> = BTreeMap::new();
    let mut files_using_node_api = Vec::new();
    let mut files_using_builtins = Vec::new();
    for file in files.values() {
        if !file_builtins
            .get(&file.path)
            .map(|m| m.is_empty())
            .unwrap_or(true)
        {
            files_using_builtins.push(file.path.clone());
            files_using_node_api.push(file.path.clone());
        } else if file_globals
            .get(&file.path)
            .map(|m| m.keys().any(|name| NODE_GLOBALS.contains(&name.as_str())))
            .unwrap_or(false)
        {
            files_using_node_api.push(file.path.clone());
        }
        for (name, count) in &file_builtins[&file.path] {
            *aggregate_builtins.entry(name.clone()).or_insert(0) += count;
        }
        for (name, count) in &file_globals[&file.path] {
            *aggregate_globals.entry(name.clone()).or_insert(0) += count;
        }
    }

    // Aggregate boundary facts.
    let mut worker_entry_files = Vec::new();
    let mut worker_threads_files = Vec::new();
    let mut worker_constructor_files = Vec::new();
    let mut worker_script_references = Vec::new();
    let mut worker_api_files = Vec::new();
    let mut addon_boundary_files = Vec::new();
    let mut wasm_boundary_files = Vec::new();
    let mut create_require_files = Vec::new();
    for file in files.values() {
        let reasons = &file_own_reasons[&file.path];
        if file.path.starts_with("worker/") {
            worker_entry_files.push(file.path.clone());
        }
        if file_builtins[&file.path].contains_key("worker_threads") {
            worker_threads_files.push(file.path.clone());
        }
        if file.worker_constructors > 0 {
            worker_constructor_files.push(file.path.clone());
        }
        if !file.worker_api_refs.is_empty() {
            worker_api_files.push(file.path.clone());
        }
        for literal in &file.boundary_literals {
            if literal.category == "worker_script_path" {
                worker_script_references.push(json!({
                    "path": file.path,
                    "value": literal.value,
                    "count": literal.count,
                }));
            }
        }
        if reasons.contains("addon_boundary") {
            addon_boundary_files.push(file.path.clone());
        }
        if reasons.contains("wasm_boundary") {
            wasm_boundary_files.push(file.path.clone());
        }
        if file.create_require_calls > 0 {
            create_require_files.push(file.path.clone());
        }
    }
    let mut asset_counts: BTreeMap<String, u64> = BTreeMap::new();
    let mut addon_specifier_edges = 0u64;
    let mut wasm_specifier_edges = 0u64;
    for file in files.values() {
        for edge in &file.edges {
            if let Some(specifier) = &edge.specifier {
                let resolution =
                    resolve_spec(&file.path, specifier, &files, &package_dirs, &asset_paths);
                match resolution {
                    Resolution::AddonBoundary { .. } => addon_specifier_edges += edge.count,
                    Resolution::WasmBoundary { .. } => wasm_specifier_edges += edge.count,
                    _ => {}
                }
            }
        }
    }
    for asset in &assets {
        let kind = asset
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        *asset_counts.entry(kind.to_string()).or_insert(0) += 1;
    }

    // Per-file output.
    let mut files_wire = Vec::new();
    let mut total_bytes = 0u64;
    let mut total_lines = 0u64;
    let mut total_nodes = 0u64;
    let mut total_named_nodes = 0u64;
    let mut total_error_nodes = 0u64;
    let mut total_missing_nodes = 0u64;
    let mut parsed_files = 0u64;
    let mut parse_exceptions = 0u64;
    let mut invalid_utf8_files = 0u64;
    let mut tree_error_files = 0u64;
    let mut clean_tree_files = 0u64;
    let mut empty_files = 0u64;
    let mut placement_eligible_files = 0u64;
    let mut extension_stats: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    let mut edges_by_kind: BTreeMap<String, u64> = BTreeMap::new();
    let mut resolutions_by_kind: BTreeMap<String, u64> = BTreeMap::new();
    let mut worker_boundary_files = 0u64;
    let mut addon_boundary_file_count = 0u64;
    let mut wasm_boundary_file_count = 0u64;

    for file in files.values() {
        total_bytes += file.bytes;
        total_lines += file.lines;
        total_nodes += file.nodes_total;
        total_named_nodes += file.named_nodes;
        total_error_nodes += file.error_nodes;
        total_missing_nodes += file.missing_nodes;
        if file.parse_status == "ok" {
            parsed_files += 1;
            if file.utf8 {
                if file.has_error || file.error_nodes > 0 || file.missing_nodes > 0 {
                    tree_error_files += 1;
                } else {
                    clean_tree_files += 1;
                }
            }
        } else if file.parse_status == "parse_exception" {
            parse_exceptions += 1;
        } else if file.parse_status == "invalid_utf8" {
            invalid_utf8_files += 1;
            parse_exceptions += 1;
        }
        if file.bytes == 0 {
            empty_files += 1;
        }
        let suffix = format!(".{}", extension_of(&file.path).unwrap_or("js"));
        let stat = extension_stats.entry(suffix).or_default();
        let files_count = stat.get("files").and_then(Value::as_u64).unwrap_or(0) + 1;
        let bytes_count = stat.get("bytes").and_then(Value::as_u64).unwrap_or(0) + file.bytes;
        let parsed_count = stat.get("parsed").and_then(Value::as_u64).unwrap_or(0)
            + u64::from(file.parse_status == "ok");
        let tree_errors_count = stat.get("tree_errors").and_then(Value::as_u64).unwrap_or(0)
            + u64::from(file.has_error || file.error_nodes > 0 || file.missing_nodes > 0);
        let parse_exceptions_count = stat
            .get("parse_exceptions")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            + u64::from(file.parse_status != "ok");
        stat.insert("files".to_string(), json!(files_count));
        stat.insert("bytes".to_string(), json!(bytes_count));
        stat.insert("parsed".to_string(), json!(parsed_count));
        stat.insert("tree_errors".to_string(), json!(tree_errors_count));
        stat.insert(
            "parse_exceptions".to_string(),
            json!(parse_exceptions_count),
        );

        for (kind, count) in &file_edge_counts[&file.path] {
            *edges_by_kind.entry(kind.clone()).or_insert(0) += count;
        }
        for (kind, count) in &file_resolution_counts[&file.path] {
            *resolutions_by_kind.entry(kind.clone()).or_insert(0) += count;
        }

        let closure_reasons = file_closure_reasons[&file.path].clone();
        let own_reasons = file_own_reasons[&file.path].clone();
        let eligible = closure_reasons.is_empty();
        if eligible {
            placement_eligible_files += 1;
        }
        if own_reasons.contains("worker_boundary") {
            worker_boundary_files += 1;
        }
        if own_reasons.contains("addon_boundary") {
            addon_boundary_file_count += 1;
        }
        if own_reasons.contains("wasm_boundary") {
            wasm_boundary_file_count += 1;
        }
        let entry_kinds = entry_kinds_by_path
            .get(&file.path)
            .cloned()
            .unwrap_or_default();
        let role = role_for(&file.path, file.bytes, &entry_kinds, &own_reasons);
        let mut boundary_literals = Vec::new();
        for literal in &file.boundary_literals {
            boundary_literals.push(json!({
                "category": literal.category,
                "value": literal.value,
                "count": literal.count,
            }));
        }
        let entry_keys: Vec<String> = entry_keys_by_path
            .get(&file.path)
            .map(|set| set.iter().cloned().collect())
            .unwrap_or_default();
        files_wire.push(json!({
            "path": file.path,
            "sha256": file.sha256,
            "bytes": file.bytes,
            "lines": file.lines,
            "utf8": file.utf8,
            "role": role,
            "parser": file.parser,
            "parser_suffix": format!(".{}", extension_of(&file.path).unwrap_or("js")),
            "parser_suffix_used": file.parser_suffix_used,
            "parse": {
                "status": file.parse_status,
                "parse_error": file.parse_error,
                "tree_returned": file.tree_returned,
                "has_error": file.has_error,
                "error_nodes": file.error_nodes,
                "missing_nodes": file.missing_nodes,
                "nodes_total": file.nodes_total,
                "named_nodes": file.named_nodes,
                "errors": file.errors,
                "missing": file.missing,
            },
            "imports": file_imports[&file.path],
            "node_apis": {
                "builtins": sorted_map_json(&file_builtins[&file.path]),
                "globals": sorted_map_json(&file_globals[&file.path]),
            },
            "effects": file_effects[&file.path].iter().cloned().collect::<Vec<_>>(),
            "worker_constructors": file.worker_constructors,
            "worker_api_refs": sorted_map_json(&file.worker_api_refs),
            "boundary_literals": boundary_literals,
            "eligibility": {
                "eligible": eligible,
                "reasons": closure_reasons.into_iter().collect::<Vec<_>>(),
                "own_reasons": own_reasons.into_iter().collect::<Vec<_>>(),
                "closure": file_closures[&file.path],
            },
            "entries": entry_keys,
        }));
    }
    files_wire.sort_by(|a, b| {
        a["path"]
            .as_str()
            .unwrap_or("")
            .cmp(b["path"].as_str().unwrap_or(""))
    });

    let eligible_entries = entries_wire
        .iter()
        .filter(|entry| {
            entry
                .get("eligible")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        })
        .count() as u64;
    let manifest_material: String = files
        .values()
        .map(|file| format!("{}\0{}\0{}\n", file.path, file.sha256, file.bytes))
        .collect();
    let source_manifest_sha = sha256_hex(manifest_material.as_bytes());
    let discovered_files = files.len() as u64;
    let coverage_fraction = if discovered_files == 0 {
        0.0
    } else {
        parsed_files as f64 / discovered_files as f64
    };
    let clean_fraction = if discovered_files == 0 {
        0.0
    } else {
        clean_tree_files as f64 / discovered_files as f64
    };
    let timing_input = input
        .get("timing")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut timing = timing_input;
    timing.insert(
        "rust_compute_seconds".to_string(),
        serde_json::Number::from_f64(compute_start.elapsed().as_secs_f64())
            .map(Value::Number)
            .unwrap_or(Value::Null),
    );
    let mut extractor = input
        .get("extractor")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    extractor.insert(
        "rust_aggregator".to_string(),
        Value::String("copilot_js_graph".to_string()),
    );
    let mut resolution_counts_wire = Map::new();
    for (kind, count) in &resolutions_by_kind {
        resolution_counts_wire.insert(kind.clone(), json!(count));
    }
    let mut edge_counts_wire = Map::new();
    for (kind, count) in &edges_by_kind {
        edge_counts_wire.insert(kind.clone(), json!(count));
    }
    let mut asset_counts_wire = Map::new();
    for (kind, count) in &asset_counts {
        asset_counts_wire.insert(kind.clone(), json!(count));
    }
    let mut extension_wire = Map::new();
    for (suffix, stat) in &extension_stats {
        extension_wire.insert(suffix.clone(), Value::Object(stat.clone()));
    }

    let coverage = json!({
        "js_files_discovered": discovered_files,
        "js_files_attempted": discovered_files,
        "js_files_utf8_valid": discovered_files - invalid_utf8_files,
        "js_files_parsed": parsed_files,
        "js_files_parse_exceptions": parse_exceptions,
        "js_files_tree_errors": tree_error_files,
        "js_files_clean_trees": clean_tree_files,
        "js_files_empty": empty_files,
        "js_files_skipped": 0,
        "skipped": [],
        "js_bytes": total_bytes,
        "js_lines": total_lines,
        "coverage_fraction": coverage_fraction,
        "clean_tree_fraction": clean_fraction,
        "by_extension": extension_wire,
        "parse_errors": {
            "error_nodes": total_error_nodes,
            "missing_nodes": total_missing_nodes,
            "files_with_tree_errors": tree_error_files,
        },
    });

    let summary = json!({
        "js_files": discovered_files,
        "js_bytes": total_bytes,
        "js_lines": total_lines,
        "parsed_files": parsed_files,
        "parse_exception_files": parse_exceptions,
        "tree_error_files": tree_error_files,
        "clean_tree_files": clean_tree_files,
        "empty_files": empty_files,
        "error_nodes": total_error_nodes,
        "missing_nodes": total_missing_nodes,
        "nodes_total": total_nodes,
        "named_nodes": total_named_nodes,
        "entries": entries_wire.len(),
        "edge_occurrences_by_kind": edge_counts_wire,
        "resolved_occurrences_by_kind": resolution_counts_wire,
        "node_builtin_unique": aggregate_builtins.len(),
        "node_builtin_files": files_using_builtins.len(),
        "node_api_files": files_using_node_api.len(),
        "worker_boundary_files": worker_boundary_files,
        "addon_boundary_files": addon_boundary_file_count,
        "wasm_boundary_files": wasm_boundary_file_count,
        "placement_eligible_files": placement_eligible_files,
        "placement_ineligible_files": discovered_files - placement_eligible_files,
        "eligible_entries": eligible_entries,
        "ineligible_entries": entries_wire.len() as u64 - eligible_entries,
        "cycles": cycles.len(),
    });

    let scope = json!({
        "package": package_wire.get("name").cloned().unwrap_or(Value::from("unknown")),
        "version": parsed_pkg.get("version").cloned().unwrap_or(Value::from("unknown")),
        "source_root": input.get("source_root").cloned().unwrap_or(Value::Null),
        "js_extensions": JS_SUFFIXES.iter().map(|s| format!(".{s}")).collect::<Vec<_>>(),
        "mode": "static-offline-read-only",
        "executed": false,
        "source_copied": false,
        "eligibility_policy": POLICY,
        "parser": "ozagia.index.js_bindings.parse (tree-sitter TSX grammar)",
    });

    let boundaries = json!({
        "worker": {
            "worker_entry_files": worker_entry_files,
            "worker_threads_files": worker_threads_files,
            "worker_constructor_files": worker_constructor_files,
            "worker_api_files": worker_api_files,
            "worker_script_references": worker_script_references,
            "summary": {
                "worker_entry_files": worker_entry_files.len(),
                "worker_threads_files": worker_threads_files.len(),
                "worker_constructor_files": worker_constructor_files.len(),
                "worker_api_files": worker_api_files.len(),
                "worker_boundary_files": worker_boundary_files,
            },
        },
        "addon": {
            "files_with_addon_boundary": addon_boundary_files,
            "files_with_wasm_boundary": wasm_boundary_files,
            "files_with_create_require": create_require_files,
            "native_addon_specifier_occurrences": addon_specifier_edges,
            "wasm_specifier_occurrences": wasm_specifier_edges,
            "asset_counts_by_kind": asset_counts_wire,
            "assets": assets,
        },
    });

    let node_api_inventory = json!({
        "builtins": sorted_map_json(&aggregate_builtins),
        "globals": sorted_map_json(&aggregate_globals),
        "files_using_node_api": files_using_node_api,
        "files_using_node_builtins": files_using_builtins,
    });

    let graph = json!({
        "resolved_edges": resolved_edges,
        "cycles": cycles,
        "resolved_edge_count": resolved_edges.len(),
        "unresolved_occurrences": resolutions_by_kind.get("relative_unresolved").copied().unwrap_or(0),
        "external_occurrences": resolutions_by_kind.get("external_unresolved").copied().unwrap_or(0),
        "addon_boundary_occurrences": resolutions_by_kind.get("addon_boundary").copied().unwrap_or(0),
        "wasm_boundary_occurrences": resolutions_by_kind.get("wasm_boundary").copied().unwrap_or(0),
        "nonliteral_occurrences": resolutions_by_kind.get("nonliteral").copied().unwrap_or(0),
    });

    let checksums = json!({
        "source_file_manifest_sha256": source_manifest_sha,
        "closure_manifests_sha256": closure_manifests,
        "tool_sources_manifest_sha256": extractor.get("tool_sources_manifest_sha256").cloned().unwrap_or(Value::Null),
        "extractor_sha256": extractor.get("extractor_sha256").cloned().unwrap_or(Value::Null),
        "rust_binary_sha256": extractor.get("rust_binary_sha256").cloned().unwrap_or(Value::Null),
    });

    Ok(json!({
        "schema": SCHEMA,
        "scope": scope,
        "package": package_wire,
        "summary": summary,
        "coverage": coverage,
        "entries": entries_wire,
        "files": files_wire,
        "graph": graph,
        "node_api_inventory": node_api_inventory,
        "boundaries": boundaries,
        "checksums": checksums,
        "extractor": extractor,
        "timing": timing,
    }))
}

pub fn build_report_from_slice(input_slice: &[u8]) -> Result<Value, String> {
    let input: Value = serde_json::from_slice(input_slice)
        .map_err(|error| format!("invalid extraction JSON: {error}"))?;
    build_report(&input)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, bytes: u64, edges: Vec<EdgeInput>, globals: &[(&str, u64)]) -> FileInput {
        FileInput {
            path: path.to_string(),
            sha256: "0".repeat(64),
            bytes,
            lines: 1,
            utf8: true,
            parser: "test".to_string(),
            parser_suffix_used: ".js".to_string(),
            parse_status: "ok".to_string(),
            parse_error: String::new(),
            tree_returned: true,
            has_error: false,
            error_nodes: 0,
            missing_nodes: 0,
            nodes_total: 1,
            named_nodes: 1,
            errors: Vec::new(),
            missing: Vec::new(),
            edges,
            globals: globals.iter().map(|(k, v)| (k.to_string(), *v)).collect(),
            worker_constructors: 0,
            worker_api_refs: BTreeMap::new(),
            boundary_literals: Vec::new(),
            require_shim_defined: false,
            create_require_calls: 0,
            eval_calls: 0,
            function_constructors: 0,
            process_loading_calls: 0,
            network_calls: 0,
        }
    }

    #[test]
    fn normalizes_node_builtins() {
        assert_eq!(normalize_builtin("node:fs"), Some("fs".to_string()));
        assert_eq!(
            normalize_builtin("fs/promises"),
            Some("fs/promises".to_string())
        );
        assert_eq!(normalize_builtin("tslib"), None);
    }

    #[test]
    fn resolves_relative_and_package_edges_conservatively() {
        let mut files = BTreeMap::new();
        files.insert(
            "index.js".to_string(),
            file("index.js", 10, Vec::new(), &[]),
        );
        files.insert(
            "lib/a.mjs".to_string(),
            file("lib/a.mjs", 10, Vec::new(), &[]),
        );
        files.insert(
            "sharp/node_modules/@emnapi/runtime/index.js".to_string(),
            file(
                "sharp/node_modules/@emnapi/runtime/index.js",
                10,
                Vec::new(),
                &[],
            ),
        );
        let package_dirs: BTreeSet<String> = ["", "sharp/node_modules/@emnapi/runtime"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let assets = BTreeSet::new();
        match resolve_spec("index.js", "./lib/a.js", &files, &package_dirs, &assets) {
            Resolution::File { target, kind, .. } => {
                assert_eq!(target, "lib/a.mjs");
                assert_eq!(kind, "relative_js");
            }
            _ => panic!("expected relative resolution"),
        }
        match resolve_spec(
            "sharp/index.js",
            "@emnapi/runtime",
            &files,
            &package_dirs,
            &assets,
        ) {
            Resolution::File { target, .. } => {
                assert_eq!(target, "sharp/node_modules/@emnapi/runtime/index.js")
            }
            _ => panic!("expected package resolution"),
        }
        match resolve_spec(
            "clipboard/index.js",
            "./x.node",
            &files,
            &package_dirs,
            &assets,
        ) {
            Resolution::AddonBoundary { .. } => {}
            _ => panic!("expected addon boundary"),
        }
    }

    #[test]
    fn eligibility_propagates_over_closures() {
        let mut files = BTreeMap::new();
        files.insert(
            "index.js".to_string(),
            file(
                "index.js",
                10,
                vec![EdgeInput {
                    kind: "import".to_string(),
                    specifier: Some("./lib.js".to_string()),
                    count: 1,
                }],
                &[],
            ),
        );
        files.insert(
            "lib.js".to_string(),
            file("lib.js", 10, Vec::new(), &[("process", 1)]),
        );
        let package = json!({"name": "demo", "version": "1.0.0", "bin": "index.js"});
        let input = json!({
            "schema_version": 1,
            "source_root": "/tmp/demo",
            "package_json": {
                "path": "package.json",
                "sha256": "0".repeat(64),
                "bytes": 1,
                "text": package.to_string()
            },
            "files": files.values().map(|f| json!({
                "path": f.path, "sha256": f.sha256, "bytes": f.bytes, "lines": f.lines,
                "utf8": f.utf8, "parser": f.parser, "parser_suffix_used": f.parser_suffix_used,
                "parse_status": f.parse_status, "parse_error": f.parse_error,
                "tree_returned": f.tree_returned, "has_error": f.has_error,
                "error_nodes": f.error_nodes, "missing_nodes": f.missing_nodes,
                "nodes_total": f.nodes_total, "named_nodes": f.named_nodes,
                "errors": f.errors, "missing": f.missing,
                "edges": f.edges.iter().map(|e| json!({"kind": e.kind, "specifier": e.specifier, "count": e.count})).collect::<Vec<_>>(),
                "globals": f.globals, "worker_constructors": 0, "worker_api_refs": {},
                "boundary_literals": [], "require_shim_defined": false,
                "create_require_calls": 0, "eval_calls": 0,
                "function_constructors": 0, "process_loading_calls": 0, "network_calls": 0
            })).collect::<Vec<_>>(),
            "boundary_assets": [],
            "package_dirs": [""],
            "extractor": {},
            "timing": {}
        });
        let report = build_report(&input).unwrap();
        let index = report["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["path"] == "index.js")
            .unwrap();
        assert_eq!(index["eligibility"]["eligible"], false);
        assert!(index["eligibility"]["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "node_api_dependency"));
        assert_eq!(report["entries"][0]["eligible"], false);
    }
}
