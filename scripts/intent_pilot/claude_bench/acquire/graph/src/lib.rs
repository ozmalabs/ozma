//! Rust decisions and resolution for public Claude Code hook module closures.
//!
//! Python performs only filesystem discovery and Ozagia tree-sitter extraction,
//! sending syntax facts over stdin.  This crate discovers hook entries from
//! hooks.json modules, resolves runtime imports/exports (including `.js` to
//! TypeScript, directory indexes, TSX and cycles), selects closures, decides
//! eligibility, groups shared immutable exact regions and records per-file
//! provenance.  No source text is emitted in the report.

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::time::Instant;

const SCHEMA: &str = "claude-code-bench.hook-module-graph/1";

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

fn field_array<'a>(value: &'a Value, key: &str) -> Result<&'a Vec<Value>, String> {
    value
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("missing array field '{key}'"))
}

#[derive(Clone)]
struct EdgeInput {
    specifier: String,
    kind: String,
    line: u64,
    form: String,
}

#[derive(Clone)]
struct RegionInput {
    path: String,
    kind: String,
    name: String,
    start_line: u64,
    end_line: u64,
    start_byte: u64,
    end_byte: u64,
    bytes: u64,
    sha256: String,
}

struct FileInput {
    path: String,
    mod_name: String,
    sha256: String,
    bytes: u64,
    lines: u64,
    parser: String,
    parser_detail: String,
    imports: Vec<EdgeInput>,
    exports: Vec<EdgeInput>,
    effects: BTreeSet<String>,
    regions: Vec<RegionInput>,
}

struct ModInput {
    mod_name: String,
    hooks_json_path: String,
    hooks_json_sha256: String,
    hooks_json_text: String,
}

struct ResolvedEdge {
    from: String,
    to: String,
    specifier: String,
    kind: String,
    line: u64,
    form: String,
}

struct UnresolvedEdge {
    from: String,
    specifier: String,
    kind: String,
    line: u64,
}

struct ExternalEdge {
    from: String,
    specifier: String,
    kind: String,
    line: u64,
    allowed_host: bool,
}

#[derive(Clone)]
struct EntrySeed {
    mod_name: String,
    entry: String,
    exists: bool,
}

fn parse_edges(value: &Value, key: &str) -> Result<Vec<EdgeInput>, String> {
    let mut edges = Vec::new();
    if let Some(items) = value.get(key).and_then(Value::as_array) {
        for (index, item) in items.iter().enumerate() {
            let specifier = field_str(item, "specifier")
                .map_err(|e| format!("{key}[{index}]: {e}"))?
                .to_string();
            let kind = opt_str(item, "kind").unwrap_or("import").to_string();
            let line = item.get("line").and_then(Value::as_u64).unwrap_or(0);
            let form = opt_str(item, "form").unwrap_or("static").to_string();
            edges.push(EdgeInput {
                specifier,
                kind,
                line,
                form,
            });
        }
    }
    Ok(edges)
}

fn parse_files(input: &Value) -> Result<BTreeMap<String, FileInput>, String> {
    let items = field_array(input, "files")?;
    let mut files = BTreeMap::new();
    for (index, item) in items.iter().enumerate() {
        let path = field_str(item, "path")?.to_string();
        if files.contains_key(&path) {
            return Err(format!("duplicate file path '{path}' at record {index}"));
        }
        let sha256 = field_str(item, "sha256")?.to_string();
        if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!("invalid sha256 for '{path}'"));
        }
        let mut effects = BTreeSet::new();
        if let Some(list) = item.get("effects").and_then(Value::as_array) {
            for effect in list {
                if let Some(text) = effect.as_str() {
                    effects.insert(text.to_string());
                }
            }
        }
        let mut regions = Vec::new();
        if let Some(list) = item.get("regions").and_then(Value::as_array) {
            for (rindex, region) in list.iter().enumerate() {
                let region_sha = field_str(region, "sha256")
                    .map_err(|e| format!("region {path}[{rindex}]: {e}"))?
                    .to_string();
                if region_sha.len() != 64 {
                    return Err(format!("invalid region sha256 for {path}[{rindex}]"));
                }
                regions.push(RegionInput {
                    path: path.clone(),
                    kind: opt_str(region, "kind").unwrap_or("function").to_string(),
                    name: opt_str(region, "name").unwrap_or("<anonymous>").to_string(),
                    start_line: region
                        .get("start_line")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    end_line: region.get("end_line").and_then(Value::as_u64).unwrap_or(0),
                    start_byte: region
                        .get("start_byte")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    end_byte: region.get("end_byte").and_then(Value::as_u64).unwrap_or(0),
                    bytes: region.get("bytes").and_then(Value::as_u64).unwrap_or(0),
                    sha256: region_sha,
                });
            }
        }
        files.insert(
            path.clone(),
            FileInput {
                path,
                mod_name: field_str(item, "mod")?.to_string(),
                sha256,
                bytes: field_u64(item, "bytes")?,
                lines: item.get("lines").and_then(Value::as_u64).unwrap_or(0),
                parser: opt_str(item, "parser").unwrap_or("unknown").to_string(),
                parser_detail: opt_str(item, "parser_detail").unwrap_or("").to_string(),
                imports: parse_edges(item, "imports")?,
                exports: parse_edges(item, "exports")?,
                effects,
                regions,
            },
        );
    }
    Ok(files)
}

fn parse_mods(input: &Value) -> Vec<ModInput> {
    let mut mods = Vec::new();
    if let Some(items) = input.get("mods").and_then(Value::as_array) {
        for item in items {
            let mod_name = item.get("mod").and_then(Value::as_str).unwrap_or("");
            if mod_name.is_empty() {
                continue;
            }
            mods.push(ModInput {
                mod_name: mod_name.to_string(),
                hooks_json_path: item
                    .get("hooks_json_path")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                hooks_json_sha256: item
                    .get("hooks_json_sha256")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                hooks_json_text: item
                    .get("hooks_json_text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            });
        }
    }
    mods.sort_by(|a, b| a.mod_name.cmp(&b.mod_name));
    mods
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
        return None;
    }
    Some(parts.join("/"))
}

enum Resolution {
    File(String),
    External,
    Unresolved,
}

fn extension_of(path: &str) -> Option<&str> {
    let last = path.rsplit('/').next().unwrap_or(path);
    let pos = last.rfind('.')?;
    if pos == 0 {
        return None;
    }
    Some(&last[pos + 1..])
}

fn resolve_spec(importer: &str, spec: &str, files: &BTreeMap<String, FileInput>) -> Resolution {
    if spec.is_empty() {
        return Resolution::Unresolved;
    }
    if !spec.starts_with('.') && !spec.starts_with('/') {
        return Resolution::External;
    }
    let base_dir = importer.rsplit_once('/').map(|(dir, _)| dir).unwrap_or("");
    let Some(path) = normalize_join(base_dir, spec) else {
        return Resolution::Unresolved;
    };
    let mut candidates: Vec<String> = Vec::new();
    let ext = extension_of(&path);
    if matches!(ext, Some("js") | Some("jsx") | Some("mjs") | Some("cjs")) {
        let last = path.rsplit('/').next().unwrap_or(&path);
        let stem = &path[..path.len() - last.len() + last.rfind('.').unwrap_or(0)];
        for suffix in [".ts", ".tsx", ".d.ts", ".mts", ".cts"] {
            candidates.push(format!("{stem}{suffix}"));
        }
        candidates.push(path.clone());
    } else {
        candidates.push(path.clone());
        for suffix in [".ts", ".tsx", ".d.ts", ".js", ".jsx", ".mjs", ".cjs"] {
            candidates.push(format!("{path}{suffix}"));
        }
        for index in [
            "index.ts",
            "index.tsx",
            "index.d.ts",
            "index.js",
            "index.jsx",
        ] {
            candidates.push(format!("{path}/{index}"));
        }
    }
    for candidate in candidates {
        if files.contains_key(&candidate) {
            return Resolution::File(candidate);
        }
    }
    Resolution::Unresolved
}

fn host_external(spec: &str) -> bool {
    spec == "claude-code" || spec.starts_with("claude-code/")
}

fn discover_entries(
    mods: &[ModInput],
    files: &BTreeMap<String, FileInput>,
) -> (Vec<EntrySeed>, Vec<Value>) {
    let mut entries = Vec::new();
    let mut errors = Vec::new();
    for mod_input in mods {
        let parsed: Result<Value, _> = serde_json::from_str(&mod_input.hooks_json_text);
        let document = match parsed {
            Ok(value) => value,
            Err(error) => {
                errors.push(json!({
                    "mod": mod_input.mod_name,
                    "path": mod_input.hooks_json_path,
                    "sha256": mod_input.hooks_json_sha256,
                    "error": format!("invalid hooks.json: {error}"),
                }));
                continue;
            }
        };
        let modules = match document.get("modules").and_then(Value::as_array) {
            Some(items) => items,
            None => {
                errors.push(json!({
                    "mod": mod_input.mod_name,
                    "path": mod_input.hooks_json_path,
                    "sha256": mod_input.hooks_json_sha256,
                    "error": "hooks.json has no modules array",
                }));
                continue;
            }
        };
        let hooks_dir = format!("mods/{}/hooks", mod_input.mod_name);
        for module in modules {
            let Some(declared) = module.as_str() else {
                errors.push(json!({
                    "mod": mod_input.mod_name,
                    "path": mod_input.hooks_json_path,
                    "error": "non-string module entry",
                }));
                continue;
            };
            let normalized_spec = if declared.starts_with('.') || declared.starts_with('/') {
                declared.to_string()
            } else {
                format!("./{declared}")
            };
            let synthetic = format!("{hooks_dir}/__hooks_json__.ts");
            let (entry, exists) = match resolve_spec(&synthetic, &normalized_spec, files) {
                Resolution::File(path) => (path, true),
                _ => (
                    normalize_join(&hooks_dir, &normalized_spec).unwrap_or_else(|| {
                        format!("{hooks_dir}/{}", declared.trim_start_matches("./"))
                    }),
                    false,
                ),
            };
            entries.push(EntrySeed {
                mod_name: mod_input.mod_name.clone(),
                entry,
                exists,
            });
        }
    }
    entries.sort_by(|a, b| {
        (a.mod_name.as_str(), a.entry.as_str()).cmp(&(b.mod_name.as_str(), b.entry.as_str()))
    });
    entries.dedup_by(|a, b| a.mod_name == b.mod_name && a.entry == b.entry);
    (entries, errors)
}

fn compute_cycles(
    nodes: &BTreeSet<String>,
    adjacency: &BTreeMap<String, BTreeSet<String>>,
) -> Vec<Value> {
    struct Tarjan<'a> {
        nodes: Vec<&'a String>,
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
    let node_list: Vec<&String> = nodes.iter().collect();
    let mut state = Tarjan {
        nodes: node_list,
        adjacency,
        index: BTreeMap::new(),
        low: BTreeMap::new(),
        on_stack: BTreeSet::new(),
        stack: Vec::new(),
        next: 0,
        components: Vec::new(),
    };
    for node in state.nodes.clone() {
        if !state.index.contains_key(node) {
            state.visit(node);
        }
    }
    let mut cycles = Vec::new();
    for mut component in state.components {
        if component.len() > 1 {
            component.sort();
            cycles.push(json!({
                "files": component,
                "kind": "mutual_cycle",
                "size": component.len(),
            }));
        } else if component.len() == 1 {
            let only = &component[0];
            let self_loop = adjacency
                .get(only)
                .map(|targets| targets.contains(only))
                .unwrap_or(false);
            if self_loop {
                cycles.push(json!({
                    "files": component,
                    "kind": "self_cycle",
                    "size": 1,
                }));
            }
        }
    }
    cycles.sort_by(|a, b| {
        let fa = a["files"][0].as_str().unwrap_or("");
        let fb = b["files"][0].as_str().unwrap_or("");
        (fa, a["kind"].as_str().unwrap_or("")).cmp(&(fb, b["kind"].as_str().unwrap_or("")))
    });
    cycles
}

pub fn build_report_from_slice(input_slice: &[u8]) -> Result<Value, String> {
    let compute_start = Instant::now();
    let input: Value = serde_json::from_slice(input_slice)
        .map_err(|error| format!("invalid extraction JSON: {error}"))?;
    let files = parse_files(&input)?;
    let mods = parse_mods(&input);
    let policy_mods: BTreeSet<String> = input
        .get("policy_mods")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let known_public_mods: BTreeSet<String> = input
        .get("known_public_mods")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let (entry_seeds, hooks_errors) = discover_entries(&mods, &files);

    let mut resolved_edges: Vec<ResolvedEdge> = Vec::new();
    let mut unresolved_edges: Vec<UnresolvedEdge> = Vec::new();
    let mut external_edges: Vec<ExternalEdge> = Vec::new();
    let mut outgoing: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut incoming: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

    for file in files.values() {
        for edge in file.imports.iter().chain(file.exports.iter()) {
            match resolve_spec(&file.path, &edge.specifier, &files) {
                Resolution::File(target) => {
                    outgoing
                        .entry(file.path.clone())
                        .or_default()
                        .insert(target.clone());
                    incoming
                        .entry(target.clone())
                        .or_default()
                        .insert(file.path.clone());
                    resolved_edges.push(ResolvedEdge {
                        from: file.path.clone(),
                        to: target,
                        specifier: edge.specifier.clone(),
                        kind: edge.kind.clone(),
                        line: edge.line,
                        form: edge.form.clone(),
                    });
                }
                Resolution::External => {
                    external_edges.push(ExternalEdge {
                        from: file.path.clone(),
                        specifier: edge.specifier.clone(),
                        kind: edge.kind.clone(),
                        line: edge.line,
                        allowed_host: host_external(&edge.specifier),
                    });
                }
                Resolution::Unresolved => {
                    unresolved_edges.push(UnresolvedEdge {
                        from: file.path.clone(),
                        specifier: edge.specifier.clone(),
                        kind: edge.kind.clone(),
                        line: edge.line,
                    });
                }
            }
        }
    }
    resolved_edges.sort_by(|a, b| {
        (&a.from, a.line, &a.specifier, &a.to).cmp(&(&b.from, b.line, &b.specifier, &b.to))
    });
    unresolved_edges
        .sort_by(|a, b| (&a.from, a.line, &a.specifier).cmp(&(&b.from, b.line, &b.specifier)));
    external_edges
        .sort_by(|a, b| (&a.from, a.line, &a.specifier).cmp(&(&b.from, b.line, &b.specifier)));

    // Phase 1: compute closures for every hooks.json entry.
    struct EntryClosure {
        seed: EntrySeed,
        files: BTreeSet<String>,
        reasons: BTreeSet<String>,
        eligibility: Value,
        key: String,
    }
    let mut closures: Vec<EntryClosure> = Vec::new();
    for seed in entry_seeds {
        let key = format!("{}:{}", seed.mod_name, seed.entry);
        let mut closure_files = BTreeSet::new();
        let mut reasons = BTreeSet::new();
        if !seed.exists {
            reasons.insert("missing_entry".to_string());
        } else {
            let mut queue = VecDeque::new();
            closure_files.insert(seed.entry.clone());
            queue.push_back(seed.entry.clone());
            while let Some(current) = queue.pop_front() {
                if let Some(targets) = outgoing.get(&current) {
                    for target in targets {
                        if closure_files.insert(target.clone()) {
                            queue.push_back(target.clone());
                        }
                    }
                }
            }
        }
        if policy_mods.contains(&seed.mod_name) {
            reasons.insert("policy_mod".to_string());
        } else if !known_public_mods.contains(&seed.mod_name) {
            reasons.insert("unknown_mod".to_string());
        }
        if closure_files.iter().any(|path| {
            files
                .get(path)
                .map(|file| file.mod_name != seed.mod_name)
                .unwrap_or(false)
        }) {
            // Cross-module closure is recorded but not automatically unsafe.
        }
        let mut effects = BTreeSet::new();
        for path in &closure_files {
            let Some(file) = files.get(path) else {
                reasons.insert(format!("missing_file:{path}"));
                continue;
            };
            if file.parser == "unparsed" {
                reasons.insert(format!("unparsed_file:{path}"));
            }
            for effect in &file.effects {
                effects.insert(effect.clone());
                reasons.insert(format!("effect_unsafe:{effect}"));
            }
        }
        for edge in &unresolved_edges {
            if closure_files.contains(&edge.from) {
                reasons.insert(format!(
                    "unresolved_import:{}:{}",
                    edge.from, edge.specifier
                ));
            }
        }
        for edge in &external_edges {
            if closure_files.contains(&edge.from) && !edge.allowed_host {
                reasons.insert(format!("unknown_dependency:{}", edge.specifier));
            }
        }
        let policy_flag = policy_mods.contains(&seed.mod_name);
        let known_flag = policy_flag || known_public_mods.contains(&seed.mod_name);
        let complete_flag = !reasons.iter().any(|reason| {
            reason == "missing_entry"
                || reason.starts_with("unresolved_import:")
                || reason.starts_with("missing_file:")
                || reason.starts_with("unparsed_file:")
        });
        let effect_safe_flag = !reasons.iter().any(|reason| {
            reason.starts_with("effect_unsafe:") || reason.starts_with("unknown_dependency:")
        });
        let eligibility = json!({
            "policy_mod": policy_flag,
            "known_mod": known_flag,
            "complete_closure": complete_flag,
            "effect_safe": effect_safe_flag,
            "eligible": reasons.is_empty(),
        });
        closures.push(EntryClosure {
            seed,
            files: closure_files,
            reasons,
            eligibility,
            key,
        });
    }

    let mut closure_union: BTreeSet<String> = BTreeSet::new();
    let mut file_entries: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for closure in &closures {
        for path in &closure.files {
            closure_union.insert(path.clone());
            file_entries
                .entry(path.clone())
                .or_default()
                .insert(closure.key.clone());
        }
    }

    let cycles = compute_cycles(&closure_union, &outgoing);

    // Phase 2: shared immutable exact regions across distinct closure files.
    let mut region_groups: BTreeMap<String, Vec<&RegionInput>> = BTreeMap::new();
    for path in &closure_union {
        if let Some(file) = files.get(path) {
            for region in &file.regions {
                region_groups
                    .entry(region.sha256.clone())
                    .or_default()
                    .push(region);
            }
        }
    }
    let mut shared_regions = Vec::new();
    let mut path_shared_regions: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (region_sha, occurrences) in region_groups {
        let distinct_paths: BTreeSet<&str> = occurrences.iter().map(|r| r.path.as_str()).collect();
        if distinct_paths.len() < 2 {
            continue;
        }
        let id = format!("sr-{}", &region_sha[..12.min(region_sha.len())]);
        let mut sorted_occurrences = occurrences.clone();
        sorted_occurrences.sort_by(|a, b| {
            (&a.path, a.start_byte, a.start_line).cmp(&(&b.path, b.start_byte, b.start_line))
        });
        let mut occ_values = Vec::new();
        for region in &sorted_occurrences {
            path_shared_regions
                .entry(region.path.clone())
                .or_default()
                .insert(id.clone());
            let mut entry_keys: Vec<String> = file_entries
                .get(&region.path)
                .map(|set| set.iter().cloned().collect())
                .unwrap_or_default();
            entry_keys.sort();
            let file_sha = files
                .get(&region.path)
                .map(|file| file.sha256.clone())
                .unwrap_or_default();
            let parser = files
                .get(&region.path)
                .map(|file| file.parser.clone())
                .unwrap_or_default();
            occ_values.push(json!({
                "path": region.path,
                "mod": files.get(&region.path).map(|f| f.mod_name.clone()).unwrap_or_default(),
                "kind": region.kind,
                "name": region.name,
                "start_line": region.start_line,
                "end_line": region.end_line,
                "start_byte": region.start_byte,
                "end_byte": region.end_byte,
                "file_sha256": file_sha,
                "parser": parser,
                "entries": entry_keys,
            }));
        }
        let first = sorted_occurrences[0];
        shared_regions.push(json!({
            "id": id,
            "sha256": region_sha,
            "immutable": true,
            "exact": true,
            "kind": first.kind,
            "name": first.name,
            "bytes": first.bytes,
            "occurrence_count": occ_values.len(),
            "distinct_files": distinct_paths.len(),
            "mods": sorted_strings(distinct_paths.iter().filter_map(|p| files.get(*p).map(|f| f.mod_name.clone())).collect()),
            "occurrences": occ_values,
        }));
    }
    shared_regions.sort_by(|a, b| {
        a["sha256"]
            .as_str()
            .unwrap_or("")
            .cmp(b["sha256"].as_str().unwrap_or(""))
    });

    let mut file_groups: BTreeMap<String, Vec<&FileInput>> = BTreeMap::new();
    for path in &closure_union {
        if let Some(file) = files.get(path) {
            file_groups
                .entry(file.sha256.clone())
                .or_default()
                .push(file);
        }
    }
    let mut shared_files = Vec::new();
    let mut path_shared_files: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (file_sha, occurrences) in file_groups {
        let distinct_paths: BTreeSet<&str> = occurrences.iter().map(|f| f.path.as_str()).collect();
        if distinct_paths.len() < 2 {
            continue;
        }
        let id = format!("sf-{}", &file_sha[..12.min(file_sha.len())]);
        let mut sorted_occurrences = occurrences;
        sorted_occurrences.sort_by(|a, b| a.path.cmp(&b.path));
        let mut occ_values = Vec::new();
        for file in &sorted_occurrences {
            path_shared_files
                .entry(file.path.clone())
                .or_default()
                .insert(id.clone());
            let mut entry_keys: Vec<String> = file_entries
                .get(&file.path)
                .map(|set| set.iter().cloned().collect())
                .unwrap_or_default();
            entry_keys.sort();
            occ_values.push(json!({
                "path": file.path,
                "mod": file.mod_name,
                "entries": entry_keys,
            }));
        }
        let first = sorted_occurrences[0];
        shared_files.push(json!({
            "id": id,
            "sha256": file_sha,
            "immutable": true,
            "exact": true,
            "bytes": first.bytes,
            "occurrence_count": occ_values.len(),
            "occurrences": occ_values,
        }));
    }
    shared_files.sort_by(|a, b| {
        a["sha256"]
            .as_str()
            .unwrap_or("")
            .cmp(b["sha256"].as_str().unwrap_or(""))
    });

    // Phase 3: build entry records with per-file provenance.
    let mut entries_values = Vec::new();
    let mut closure_manifests = serde_json::Map::new();
    for closure in &closures {
        let closure_files: Vec<String> = closure.files.iter().cloned().collect();
        let mut manifest_material = String::new();
        for path in &closure_files {
            if let Some(file) = files.get(path) {
                manifest_material.push_str(&format!("{path}\0{}\n", file.sha256));
            }
        }
        let manifest_sha = sha256_hex(manifest_material.as_bytes());
        closure_manifests.insert(closure.key.clone(), Value::String(manifest_sha.clone()));
        let mut entry_unresolved = Vec::new();
        let mut entry_external = Vec::new();
        let mut entry_effects = BTreeSet::new();
        let mut entry_shared_regions = BTreeSet::new();
        let mut entry_shared_files = BTreeSet::new();
        let mut total_bytes = 0u64;
        for path in &closure_files {
            if let Some(set) = path_shared_regions.get(path) {
                entry_shared_regions.extend(set.iter().cloned());
            }
            if let Some(set) = path_shared_files.get(path) {
                entry_shared_files.extend(set.iter().cloned());
            }
            if let Some(file) = files.get(path) {
                total_bytes += file.bytes;
                entry_effects.extend(file.effects.iter().cloned());
            }
        }
        for edge in &unresolved_edges {
            if closure.files.contains(&edge.from) {
                entry_unresolved.push(json!({
                    "from": edge.from,
                    "specifier": edge.specifier,
                    "kind": edge.kind,
                    "line": edge.line,
                }));
            }
        }
        for edge in &external_edges {
            if closure.files.contains(&edge.from) {
                entry_external.push(json!({
                    "from": edge.from,
                    "specifier": edge.specifier,
                    "kind": edge.kind,
                    "line": edge.line,
                    "allowed_host": edge.allowed_host,
                }));
            }
        }
        let mut provenance = Vec::new();
        for path in &closure_files {
            let Some(file) = files.get(path) else {
                continue;
            };
            let imported_by: Vec<String> = incoming
                .get(path)
                .map(|set| {
                    set.iter()
                        .filter(|importer| closure.files.contains(*importer))
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            let shared_ids: Vec<String> = path_shared_regions
                .get(path)
                .map(|set| set.iter().cloned().collect())
                .unwrap_or_default();
            provenance.push(json!({
                "path": path,
                "mod": file.mod_name,
                "role": if path == &closure.seed.entry { "entry" } else { "dependency" },
                "sha256": file.sha256,
                "bytes": file.bytes,
                "lines": file.lines,
                "parser": file.parser,
                "parser_detail": file.parser_detail,
                "imported_by": imported_by,
                "shared_region_ids": shared_ids,
                "region_count": file.regions.len(),
            }));
        }
        let entry_sha = files.get(&closure.seed.entry).map(|f| f.sha256.clone());
        entries_values.push(json!({
            "mod": closure.seed.mod_name,
            "entry": closure.seed.entry,
            "files": closure_files,
            "eligible": closure.reasons.is_empty(),
            "reasons": closure.reasons.iter().cloned().collect::<Vec<_>>(),
            "eligibility": closure.eligibility,
            "entry_exists": closure.seed.exists,
            "entry_sha256": entry_sha,
            "file_count": closure.files.len(),
            "total_bytes": total_bytes,
            "closure_manifest_sha256": manifest_sha,
            "shared_region_ids": entry_shared_regions.into_iter().collect::<Vec<_>>(),
            "shared_file_ids": entry_shared_files.into_iter().collect::<Vec<_>>(),
            "effects": entry_effects.into_iter().collect::<Vec<_>>(),
            "unresolved_imports": entry_unresolved,
            "external_imports": entry_external,
            "provenance": provenance,
        }));
    }

    // Top-level per-file provenance for every discovered hook source file.
    let mut file_values = Vec::new();
    let mut source_manifest_material = String::new();
    for (path, file) in &files {
        source_manifest_material.push_str(&format!("{path}\0{}\n", file.sha256));
        let file_resolved: Vec<Value> = resolved_edges
            .iter()
            .filter(|edge| &edge.from == path)
            .map(|edge| {
                json!({
                    "specifier": edge.specifier,
                    "target": edge.to,
                    "kind": edge.kind,
                    "line": edge.line,
                    "form": edge.form,
                })
            })
            .collect();
        let file_unresolved: Vec<Value> = unresolved_edges
            .iter()
            .filter(|edge| &edge.from == path)
            .map(|edge| {
                json!({
                    "specifier": edge.specifier,
                    "kind": edge.kind,
                    "line": edge.line,
                })
            })
            .collect();
        let file_external: Vec<Value> = external_edges
            .iter()
            .filter(|edge| &edge.from == path)
            .map(|edge| {
                json!({
                    "specifier": edge.specifier,
                    "kind": edge.kind,
                    "line": edge.line,
                    "allowed_host": edge.allowed_host,
                })
            })
            .collect();
        let imported_by: Vec<String> = incoming
            .get(path)
            .map(|set| set.iter().cloned().collect())
            .unwrap_or_default();
        let entries_for_file: Vec<String> = file_entries
            .get(path)
            .map(|set| set.iter().cloned().collect())
            .unwrap_or_default();
        let shared_ids: Vec<String> = path_shared_regions
            .get(path)
            .map(|set| set.iter().cloned().collect())
            .unwrap_or_default();
        let shared_file_ids: Vec<String> = path_shared_files
            .get(path)
            .map(|set| set.iter().cloned().collect())
            .unwrap_or_default();
        file_values.push(json!({
            "path": path,
            "mod": file.mod_name,
            "sha256": file.sha256,
            "bytes": file.bytes,
            "lines": file.lines,
            "parser": file.parser,
            "parser_detail": file.parser_detail,
            "closure": closure_union.contains(path),
            "entries": entries_for_file,
            "imports": file_resolved,
            "unresolved_imports": file_unresolved,
            "external_imports": file_external,
            "effects": file.effects.iter().cloned().collect::<Vec<_>>(),
            "region_count": file.regions.len(),
            "shared_region_ids": shared_ids,
            "shared_file_ids": shared_file_ids,
            "provenance": {
                "sha256": file.sha256,
                "bytes": file.bytes,
                "parser": file.parser,
                "parser_detail": file.parser_detail,
                "imported_by": imported_by,
                "entries": entries_for_file,
                "origin": "mods/*/hooks/**/*.ts(x)",
            },
        }));
    }

    let shared_region_material = shared_regions
        .iter()
        .map(|group| {
            format!(
                "{}\0{}\0{}\n",
                group["id"].as_str().unwrap_or(""),
                group["sha256"].as_str().unwrap_or(""),
                group["occurrence_count"].as_u64().unwrap_or(0)
            )
        })
        .collect::<String>();
    let shared_region_manifest_sha256 = sha256_hex(shared_region_material.as_bytes());
    let source_manifest_sha256 = sha256_hex(source_manifest_material.as_bytes());

    let eligible_count = entries_values
        .iter()
        .filter(|entry| entry["eligible"].as_bool() == Some(true))
        .count();
    let policy_entries = entries_values
        .iter()
        .filter(|entry| {
            entry["mod"]
                .as_str()
                .map(|m| policy_mods.contains(m))
                .unwrap_or(false)
        })
        .count();
    let parse_fallback_files = files
        .values()
        .filter(|file| file.parser != "ozagia-tree-sitter")
        .count();
    let effect_files = files
        .values()
        .filter(|file| !file.effects.is_empty())
        .count();
    let summary = json!({
        "mods_with_hooks_json": mods.len(),
        "entries_total": entries_values.len(),
        "eligible_entries": eligible_count,
        "ineligible_entries": entries_values.len().saturating_sub(eligible_count),
        "policy_entries": policy_entries,
        "files_discovered": files.len(),
        "closure_files_unique": closure_union.len(),
        "shared_region_groups": shared_regions.len(),
        "shared_file_groups": shared_files.len(),
        "cycle_groups": cycles.len(),
        "parse_fallback_files": parse_fallback_files,
        "effect_files": effect_files,
        "resolved_edge_count": resolved_edges.len(),
        "unresolved_edge_count": unresolved_edges.len(),
        "external_edge_count": external_edges.len(),
    });

    let mut input_timing = input
        .get("timing")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    input_timing.insert(
        "rust_compute_seconds".to_string(),
        json!((Instant::now() - compute_start).as_secs_f64()),
    );
    let extractor = input.get("extractor").cloned().unwrap_or_else(|| json!({}));
    let checksums = json!({
        "source_file_manifest_sha256": source_manifest_sha256,
        "closure_manifests_sha256": closure_manifests,
        "shared_region_manifest_sha256": shared_region_manifest_sha256,
        "extractor_sha256": extractor.get("extractor_sha256").cloned().unwrap_or(Value::Null),
        "rust_binary_sha256": extractor.get("rust_binary_sha256").cloned().unwrap_or(Value::Null),
        "tool_sources_manifest_sha256": extractor.get("tool_sources_manifest_sha256").cloned().unwrap_or(Value::Null),
    });

    Ok(json!({
        "schema": SCHEMA,
        "generated_at": input.get("generated_at").cloned().unwrap_or(Value::Null),
        "scope": {
            "source_root": input.get("source_root").cloned().unwrap_or(Value::Null),
            "mods_root": input.get("mods_root").cloned().unwrap_or(Value::Null),
            "upstream_read_only": true,
            "entry_discovery": "mods/*/hooks/hooks.json modules[]",
            "policy_mods": policy_mods.iter().cloned().collect::<Vec<_>>(),
            "known_public_mods": known_public_mods.iter().cloned().collect::<Vec<_>>(),
            "runtime_imports_only": true,
            "resolution": [
                "relative specifier from importing file directory",
                ".js/.jsx/.mjs/.cjs -> .ts/.tsx/.d.ts/.mts/.cts then exact",
                "exact, .ts, .tsx, .d.ts, .js, .jsx, .mjs, .cjs",
                "directory index.ts/index.tsx/index.d.ts/index.js/index.jsx",
                "cycles permitted via visited-set closure",
                "bare claude-code* allowed host external; other bare imports in closure are unknown/effect-unsafe"
            ],
        },
        "summary": summary,
        "entries": entries_values,
        "shared_regions": shared_regions,
        "shared_files": shared_files,
        "cycles": cycles,
        "hooks_json_errors": hooks_errors,
        "graph": {
            "nodes": files.len(),
            "resolved_edges": resolved_edges.len(),
            "unresolved_imports": unresolved_edges.iter().map(|edge| json!({
                "from": edge.from,
                "specifier": edge.specifier,
                "kind": edge.kind,
                "line": edge.line,
            })).collect::<Vec<_>>(),
            "external_imports": external_edges.iter().map(|edge| json!({
                "from": edge.from,
                "specifier": edge.specifier,
                "kind": edge.kind,
                "line": edge.line,
                "allowed_host": edge.allowed_host,
            })).collect::<Vec<_>>(),
        },
        "files": file_values,
        "extractor": extractor,
        "timing": Value::Object(input_timing),
        "checksums": checksums,
    }))
}

fn sorted_strings(items: Vec<String>) -> Vec<String> {
    let set: BTreeSet<String> = items.into_iter().collect();
    set.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file_json(path: &str, mod_name: &str, imports: &[&str], parser: &str) -> Value {
        json!({
            "path": path,
            "mod": mod_name,
            "sha256": "a".repeat(64),
            "bytes": 10,
            "lines": 1,
            "parser": parser,
            "parser_detail": "test",
            "imports": imports.iter().map(|spec| json!({"specifier": spec, "kind": "import", "line": 1, "form": "static"})).collect::<Vec<_>>(),
            "exports": [],
            "effects": [],
            "regions": [],
        })
    }

    #[test]
    fn resolves_js_to_ts_and_tsx_and_directory_index() {
        let mut files = BTreeMap::new();
        for (path, mod_name) in [
            ("mods/diff/hooks/register.ts", "diff"),
            ("mods/diff/hooks/a.ts", "diff"),
            ("mods/diff/hooks/widget.tsx", "diff"),
            ("mods/diff/hooks/types/index.ts", "diff"),
        ] {
            let parsed = parse_files(
                &json!({"files": [file_json(path, mod_name, &[], "ozagia-tree-sitter")]}),
            )
            .unwrap();
            let (p, f) = parsed.into_iter().next().unwrap();
            files.insert(p, f);
        }
        assert!(matches!(
            resolve_spec("mods/diff/hooks/register.ts", "./a.js", &files),
            Resolution::File(path) if path == "mods/diff/hooks/a.ts"
        ));
        assert!(matches!(
            resolve_spec("mods/diff/hooks/register.ts", "./widget.js", &files),
            Resolution::File(path) if path == "mods/diff/hooks/widget.tsx"
        ));
        assert!(matches!(
            resolve_spec("mods/diff/hooks/register.ts", "./types", &files),
            Resolution::File(path) if path == "mods/diff/hooks/types/index.ts"
        ));
        assert!(matches!(
            resolve_spec("mods/diff/hooks/register.ts", "./types/", &files),
            Resolution::File(path) if path == "mods/diff/hooks/types/index.ts"
        ));
        assert!(matches!(
            resolve_spec("mods/diff/hooks/register.ts", "left-pad", &files),
            Resolution::External
        ));
    }

    #[test]
    fn builds_entries_closures_cycles_shared_regions_and_eligibility() {
        let region = |name: &str, sha: &str| {
            json!({
                "kind": "function_declaration",
                "name": name,
                "start_line": 1,
                "end_line": 3,
                "start_byte": 0,
                "end_byte": 20,
                "bytes": 20,
                "sha256": sha,
            })
        };
        let mut files = Vec::new();
        for (path, mod_name, imports, exports, effects, regions) in [
            (
                "mods/diff/hooks/register.ts",
                "diff",
                vec![json!({"specifier": "./a.js", "kind": "import", "line": 1, "form": "static"})],
                vec![
                    json!({"specifier": "./cycle-a", "kind": "export", "line": 2, "form": "star"}),
                ],
                Vec::<String>::new(),
                vec![region("shared", &"b".repeat(64))],
            ),
            (
                "mods/diff/hooks/a.ts",
                "diff",
                vec![
                    json!({"specifier": "./widget.js", "kind": "import", "line": 1, "form": "static"}),
                ],
                Vec::<Value>::new(),
                Vec::<String>::new(),
                vec![region("shared", &"b".repeat(64))],
            ),
            (
                "mods/diff/hooks/widget.tsx",
                "diff",
                Vec::<Value>::new(),
                Vec::<Value>::new(),
                Vec::<String>::new(),
                Vec::new(),
            ),
            (
                "mods/diff/hooks/cycle-a.ts",
                "diff",
                vec![
                    json!({"specifier": "./cycle-b", "kind": "import", "line": 1, "form": "static"}),
                ],
                Vec::<Value>::new(),
                Vec::<String>::new(),
                Vec::new(),
            ),
            (
                "mods/diff/hooks/cycle-b.ts",
                "diff",
                vec![
                    json!({"specifier": "./cycle-a", "kind": "import", "line": 1, "form": "static"}),
                ],
                Vec::<Value>::new(),
                Vec::<String>::new(),
                Vec::new(),
            ),
            (
                "mods/sec-default/hooks/register.ts",
                "sec-default",
                Vec::<Value>::new(),
                Vec::<Value>::new(),
                Vec::<String>::new(),
                Vec::new(),
            ),
            (
                "mods/unknownmod/hooks/register.ts",
                "unknownmod",
                Vec::<Value>::new(),
                Vec::<Value>::new(),
                Vec::<String>::new(),
                Vec::new(),
            ),
            (
                "mods/effects/hooks/register.ts",
                "effects",
                Vec::<Value>::new(),
                Vec::<Value>::new(),
                vec!["dynamic_import".to_string()],
                Vec::new(),
            ),
        ] {
            files.push(json!({
                "path": path,
                "mod": mod_name,
                "sha256": sha256_hex(path.as_bytes()),
                "bytes": 100,
                "lines": 3,
                "parser": "ozagia-tree-sitter",
                "parser_detail": "test",
                "imports": imports,
                "exports": exports,
                "effects": effects,
                "regions": regions,
            }));
        }
        let mods = vec![
            json!({"mod": "diff", "hooks_json_path": "mods/diff/hooks/hooks.json", "hooks_json_sha256": sha256_hex(b"diff"), "hooks_json_text": r#"{"modules":["./register.ts"]}"#}),
            json!({"mod": "sec-default", "hooks_json_path": "mods/sec-default/hooks/hooks.json", "hooks_json_sha256": sha256_hex(b"sec"), "hooks_json_text": r#"{"modules":["./register.ts"]}"#}),
            json!({"mod": "unknownmod", "hooks_json_path": "mods/unknownmod/hooks/hooks.json", "hooks_json_sha256": sha256_hex(b"unknown"), "hooks_json_text": r#"{"modules":["./register.ts"]}"#}),
            json!({"mod": "effects", "hooks_json_path": "mods/effects/hooks/hooks.json", "hooks_json_sha256": sha256_hex(b"effects"), "hooks_json_text": r#"{"modules":["./register.ts"]}"#}),
        ];
        let input = json!({
            "schema_version": 1,
            "source_root": "/tmp/fake",
            "mods_root": "/tmp/fake/mods",
            "generated_at": "2026-01-01T00:00:00Z",
            "policy_mods": ["sec-default"],
            "known_public_mods": ["diff"],
            "mods": mods,
            "files": files,
            "extractor": {"extractor_sha256": "c".repeat(64), "rust_binary_sha256": "d".repeat(64), "tool_sources_manifest_sha256": "e".repeat(64)},
            "timing": {},
        });
        let report = build_report_from_slice(input.to_string().as_bytes()).unwrap();
        let entries = report["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 4);
        let diff = entries.iter().find(|e| e["mod"] == "diff").unwrap();
        assert_eq!(diff["eligible"], true);
        let expected: BTreeSet<String> = [
            "mods/diff/hooks/register.ts",
            "mods/diff/hooks/a.ts",
            "mods/diff/hooks/widget.tsx",
            "mods/diff/hooks/cycle-a.ts",
            "mods/diff/hooks/cycle-b.ts",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let got: BTreeSet<String> = diff["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        assert_eq!(got, expected);
        assert!(report["cycles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|cycle| cycle["files"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f == "mods/diff/hooks/cycle-a.ts")));
        let shared = report["shared_regions"].as_array().unwrap();
        assert_eq!(shared.len(), 1);
        assert_eq!(shared[0]["immutable"], true);
        assert_eq!(shared[0]["exact"], true);
        assert_eq!(shared[0]["occurrence_count"], 2);
        for entry in entries {
            if entry["mod"] == "diff" {
                assert_eq!(entry["eligible"], true);
            } else {
                assert_eq!(entry["eligible"], false);
            }
        }
        let sec = entries.iter().find(|e| e["mod"] == "sec-default").unwrap();
        assert!(sec["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r == "policy_mod"));
        let unknown = entries.iter().find(|e| e["mod"] == "unknownmod").unwrap();
        assert!(unknown["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r == "unknown_mod"));
        let effects = entries.iter().find(|e| e["mod"] == "effects").unwrap();
        assert!(effects["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r == "effect_unsafe:dynamic_import"));
    }
}
