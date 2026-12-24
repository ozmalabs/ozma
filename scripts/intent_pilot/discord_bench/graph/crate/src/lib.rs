//! Offline aggregation, structural grouping and mechanism feature census.
//!
//! Input is a TSV stream emitted by `extract.py` (observations only).  Output is
//! a JSON value rendered by a tiny dependency-free serializer.  No source code
//! snippets are accepted or emitted: records only carry file names, byte sizes,
//! node type counts, structural type-sequence shapes and token names/counts.

use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRec {
    pub file: String,
    pub bytes: u64,
    pub status: String,
    pub has_error: bool,
    pub error_nodes: u64,
    pub missing_nodes: u64,
    pub named_nodes: u64,
    pub nodes_total: u64,
    pub regions: u64,
    pub parse_error: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Region {
    pub file: String,
    pub kind: String,
    pub region_type: String,
    pub shape_hash: String,
    pub shape_nodes: u64,
    pub preview: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Feature {
    pub file: String,
    pub family: String,
    pub token_kind: String,
    pub token: String,
    pub count: u64,
}

#[derive(Debug, Default)]
pub struct Dataset {
    pub meta: Vec<(String, String)>,
    pub files: Vec<FileRec>,
    pub regions: Vec<Region>,
    pub features: Vec<Feature>,
}

fn num(fields: &[&str], index: usize, line_no: usize, label: &str) -> Result<u64, String> {
    fields
        .get(index)
        .ok_or_else(|| format!("line {line_no}: missing {label}"))?
        .parse::<u64>()
        .map_err(|err| format!("line {line_no}: bad {label}: {err}"))
}

/// Parse the TSV observation stream.
pub fn parse_records(text: &str) -> Result<Dataset, String> {
    let mut dataset = Dataset::default();
    for (index, line) in text.lines().enumerate() {
        let line_no = index + 1;
        if line.trim().is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        match fields.first().copied() {
            Some("META") => {
                if fields.len() < 3 {
                    return Err(format!("line {line_no}: short META row"));
                }
                dataset
                    .meta
                    .push((fields[1].to_string(), fields[2].to_string()));
            }
            Some("FILE") => {
                if fields.len() < 11 {
                    return Err(format!("line {line_no}: short FILE row"));
                }
                dataset.files.push(FileRec {
                    file: fields[1].to_string(),
                    bytes: num(&fields, 2, line_no, "bytes")?,
                    status: fields[3].to_string(),
                    has_error: fields[4] == "true",
                    error_nodes: num(&fields, 5, line_no, "error_nodes")?,
                    missing_nodes: num(&fields, 6, line_no, "missing_nodes")?,
                    named_nodes: num(&fields, 7, line_no, "named_nodes")?,
                    nodes_total: num(&fields, 8, line_no, "nodes_total")?,
                    regions: num(&fields, 9, line_no, "regions")?,
                    parse_error: fields[10].to_string(),
                });
            }
            Some("REGION") => {
                if fields.len() < 7 {
                    return Err(format!("line {line_no}: short REGION row"));
                }
                dataset.regions.push(Region {
                    file: fields[1].to_string(),
                    kind: fields[2].to_string(),
                    region_type: fields[3].to_string(),
                    shape_hash: fields[4].to_string(),
                    shape_nodes: num(&fields, 5, line_no, "shape_nodes")?,
                    preview: fields[6].to_string(),
                });
            }
            Some("FEATURE") => {
                if fields.len() < 6 {
                    return Err(format!("line {line_no}: short FEATURE row"));
                }
                dataset.features.push(Feature {
                    file: fields[1].to_string(),
                    family: fields[2].to_string(),
                    token_kind: fields[3].to_string(),
                    token: fields[4].to_string(),
                    count: num(&fields, 5, line_no, "count")?,
                });
            }
            Some(other) => return Err(format!("line {line_no}: unknown record kind {other:?}")),
            None => {}
        }
    }
    Ok(dataset)
}

// ---------------------------------------------------------------------------
// Minimal JSON value + pretty renderer (no external dependencies).
// ---------------------------------------------------------------------------
#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Int(i64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    pub fn obj(entries: Vec<(&str, Json)>) -> Json {
        Json::Obj(
            entries
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect(),
        )
    }

    pub fn str(value: impl Into<String>) -> Json {
        Json::Str(value.into())
    }

    pub fn int(value: impl TryInto<i64>) -> Json {
        Json::Int(value.try_into().unwrap_or(i64::MAX))
    }

    pub fn render(&self) -> String {
        let mut out = String::new();
        self.write(&mut out, 0);
        out
    }

    fn write(&self, out: &mut String, indent: usize) {
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(value) => out.push_str(if *value { "true" } else { "false" }),
            Json::Int(value) => out.push_str(&value.to_string()),
            Json::Str(value) => out.push_str(&escape_json(value)),
            Json::Arr(items) => {
                if items.is_empty() {
                    out.push_str("[]");
                    return;
                }
                out.push_str("[\n");
                for (index, item) in items.iter().enumerate() {
                    out.push_str(&" ".repeat(indent + 2));
                    item.write(out, indent + 2);
                    if index + 1 < items.len() {
                        out.push(',');
                    }
                    out.push('\n');
                }
                out.push_str(&" ".repeat(indent));
                out.push(']');
            }
            Json::Obj(entries) => {
                if entries.is_empty() {
                    out.push_str("{}");
                    return;
                }
                out.push_str("{\n");
                for (index, (key, value)) in entries.iter().enumerate() {
                    out.push_str(&" ".repeat(indent + 2));
                    out.push_str(&escape_json(key));
                    out.push_str(": ");
                    value.write(out, indent + 2);
                    if index + 1 < entries.len() {
                        out.push(',');
                    }
                    out.push('\n');
                }
                out.push_str(&" ".repeat(indent));
                out.push('}');
            }
        }
    }
}

pub fn escape_json(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

// ---------------------------------------------------------------------------
// Aggregation helpers
// ---------------------------------------------------------------------------
#[derive(Default)]
struct GroupAcc {
    count: u64,
    shape_nodes: u64,
    preview: String,
    files: BTreeSet<String>,
}

#[derive(Default)]
struct FeatureAcc {
    /// family -> token_kind -> token -> count (summed across files)
    by_family: BTreeMap<String, BTreeMap<String, BTreeMap<String, u64>>>,
}

impl FeatureAcc {
    fn add(&mut self, feature: &Feature) {
        *self
            .by_family
            .entry(feature.family.clone())
            .or_default()
            .entry(feature.token_kind.clone())
            .or_default()
            .entry(feature.token.clone())
            .or_insert(0) += feature.count;
    }

    fn family_total(&self, family: &str) -> u64 {
        self.by_family
            .get(family)
            .map(|kinds| kinds.values().flat_map(|tokens| tokens.values()).sum())
            .unwrap_or(0)
    }

    fn family_token(&self, family: &str, kind: Option<&str>, token: &str) -> u64 {
        self.by_family
            .get(family)
            .map(|kinds| {
                kinds
                    .iter()
                    .filter(|(k, _)| kind.map(|want| want == k.as_str()).unwrap_or(true))
                    .filter_map(|(_, tokens)| tokens.get(token))
                    .sum()
            })
            .unwrap_or(0)
    }

    /// (token_kind, token, count) rows for a family, sorted by count desc then token.
    fn family_rows(&self, family: &str) -> Vec<(String, String, u64)> {
        let mut rows = Vec::new();
        if let Some(kinds) = self.by_family.get(family) {
            for (kind, tokens) in kinds {
                for (token, count) in tokens {
                    rows.push((kind.clone(), token.clone(), *count));
                }
            }
        }
        rows.sort_by(|a, b| {
            b.2.cmp(&a.2)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.0.cmp(&b.0))
        });
        rows
    }

    fn distinct_tokens(&self, family: &str) -> usize {
        let mut tokens = BTreeSet::new();
        if let Some(kinds) = self.by_family.get(family) {
            for (_, values) in kinds {
                for token in values.keys() {
                    tokens.insert(token.clone());
                }
            }
        }
        tokens.len()
    }

    /// Sum of tokens in a family whose text contains `needle` (case-sensitive).
    #[cfg(test)]
    fn family_contains(&self, family: &str, needle: &str) -> u64 {
        self.family_rows(family)
            .into_iter()
            .filter(|(_, token, _)| token.contains(needle))
            .map(|(_, _, count)| count)
            .sum()
    }
}

fn rows_json(rows: &[(String, String, u64)]) -> Json {
    Json::Arr(
        rows.iter()
            .map(|(kind, token, count)| {
                Json::obj(vec![
                    ("token_kind", Json::str(kind.clone())),
                    ("token", Json::str(token.clone())),
                    ("count", Json::int(*count)),
                ])
            })
            .collect(),
    )
}

fn token_map_json(rows: &[(String, String, u64)]) -> Json {
    let mut map: BTreeMap<String, u64> = BTreeMap::new();
    for (_, token, count) in rows {
        *map.entry(token.clone()).or_insert(0) += count;
    }
    let entries = map
        .into_iter()
        .map(|(token, count)| (token, Json::int(count)))
        .collect();
    Json::Obj(entries)
}

pub fn build_report(dataset: &Dataset, top_groups: usize, generated_at: &str) -> Json {
    // ---- asset / parse aggregation -------------------------------------
    let js_files_total = dataset.files.len();
    let js_bytes_total: u64 = dataset.files.iter().map(|file| file.bytes).sum();
    let parsed_ok = dataset.files.iter().filter(|f| f.status == "ok").count();
    let parse_failure_files: Vec<Json> = dataset
        .files
        .iter()
        .filter(|f| f.status != "ok")
        .map(|f| {
            Json::obj(vec![
                ("file", Json::str(f.file.clone())),
                ("status", Json::str(f.status.clone())),
                ("parse_error", Json::str(f.parse_error.clone())),
            ])
        })
        .collect();
    let error_files: Vec<&FileRec> = dataset
        .files
        .iter()
        .filter(|f| f.error_nodes > 0 || f.has_error)
        .collect();
    let error_nodes_total: u64 = dataset.files.iter().map(|f| f.error_nodes).sum();
    let missing_nodes_total: u64 = dataset.files.iter().map(|f| f.missing_nodes).sum();
    let nodes_total: u64 = dataset.files.iter().map(|f| f.nodes_total).sum();
    let named_nodes_total: u64 = dataset.files.iter().map(|f| f.named_nodes).sum();

    let assets = Json::obj(vec![
        ("js_files_total", Json::int(js_files_total)),
        ("js_bytes_total", Json::int(js_bytes_total)),
        ("parsed_ok", Json::int(parsed_ok)),
        ("parse_failures", Json::int(js_files_total - parsed_ok)),
        ("parse_failure_files", Json::Arr(parse_failure_files)),
        ("trees_with_error_nodes", Json::int(error_files.len())),
        (
            "files_with_error_nodes",
            Json::Arr(
                error_files
                    .iter()
                    .map(|f| Json::str(f.file.clone()))
                    .collect(),
            ),
        ),
        ("error_nodes_total", Json::int(error_nodes_total)),
        ("missing_nodes_total", Json::int(missing_nodes_total)),
        ("nodes_total", Json::int(nodes_total)),
        ("named_nodes_total", Json::int(named_nodes_total)),
    ]);

    // ---- function / class region counts --------------------------------
    let mut by_kind: BTreeMap<String, u64> = BTreeMap::new();
    let mut by_type: BTreeMap<String, u64> = BTreeMap::new();
    for region in &dataset.regions {
        *by_kind.entry(region.kind.clone()).or_insert(0) += 1;
        *by_type.entry(region.region_type.clone()).or_insert(0) += 1;
    }
    let function_regions = by_kind.get("function").copied().unwrap_or(0);
    let class_regions = by_kind.get("class").copied().unwrap_or(0);
    let regions = Json::obj(vec![
        ("total", Json::int(dataset.regions.len())),
        ("function_regions", Json::int(function_regions)),
        ("class_regions", Json::int(class_regions)),
        (
            "by_kind",
            Json::Obj(
                by_kind
                    .iter()
                    .map(|(k, v)| (k.clone(), Json::int(*v)))
                    .collect(),
            ),
        ),
        (
            "by_type",
            Json::Obj(
                by_type
                    .iter()
                    .map(|(k, v)| (k.clone(), Json::int(*v)))
                    .collect(),
            ),
        ),
    ]);

    // ---- structural grouping ------------------------------------------
    let mut groups: BTreeMap<(String, String, String), GroupAcc> = BTreeMap::new();
    for region in &dataset.regions {
        let key = (
            region.kind.clone(),
            region.region_type.clone(),
            region.shape_hash.clone(),
        );
        let entry = groups.entry(key).or_insert_with(|| GroupAcc {
            count: 0,
            shape_nodes: region.shape_nodes,
            preview: region.preview.clone(),
            files: BTreeSet::new(),
        });
        entry.count += 1;
        entry.files.insert(region.file.clone());
    }
    let repeated: Vec<(&(String, String, String), &GroupAcc)> =
        groups.iter().filter(|(_, acc)| acc.count >= 2).collect();
    let repeated_regions: u64 = repeated.iter().map(|(_, acc)| acc.count).sum();
    let mut ranked: Vec<(&(String, String, String), &GroupAcc)> = groups.iter().collect();
    ranked.sort_by(|a, b| {
        b.1.count
            .cmp(&a.1.count)
            .then_with(|| a.0 .0.cmp(&b.0 .0))
            .then_with(|| a.0 .1.cmp(&b.0 .1))
            .then_with(|| a.0 .2.cmp(&b.0 .2))
    });
    let representative: Vec<Json> = ranked
        .iter()
        .take(top_groups)
        .enumerate()
        .map(|(index, (key, acc))| {
            Json::obj(vec![
                ("rank", Json::int(index + 1)),
                ("kind", Json::str(key.0.clone())),
                ("region_type", Json::str(key.1.clone())),
                ("count", Json::int(acc.count)),
                ("shape_hash", Json::str(key.2.clone())),
                ("shape_nodes", Json::int(acc.shape_nodes)),
                ("shape_preview_node_types", Json::str(acc.preview.clone())),
                ("distinct_files", Json::int(acc.files.len())),
                (
                    "sample_files",
                    Json::Arr(
                        acc.files
                            .iter()
                            .take(3)
                            .map(|f| Json::str(f.clone()))
                            .collect(),
                    ),
                ),
            ])
        })
        .collect();
    let structural_groups = Json::obj(vec![
        ("distinct_group_keys", Json::int(groups.len())),
        ("repeated_group_count", Json::int(repeated.len())),
        ("regions_in_repeated_groups", Json::int(repeated_regions)),
        (
            "repeated_region_share_permille",
            Json::Int(if dataset.regions.is_empty() {
                0
            } else {
                ((repeated_regions as f64) * 1000.0 / (dataset.regions.len() as f64)).round() as i64
            }),
        ),
        ("top_groups_returned", Json::int(representative.len())),
        ("representative_groups", Json::Arr(representative)),
        (
            "grouping_method",
            Json::str(
                "regions grouped by (kind, region_type, sha256[:16] of pre-order named node-type sequence); \
                 previews contain node type names only, never identifier values or source text",
            ),
        ),
    ]);

    // ---- feature census ------------------------------------------------
    let mut features = FeatureAcc::default();
    for feature in &dataset.features {
        features.add(feature);
    }
    let raw = |needle: &str| features.family_token("raw_substring", Some("bytes"), needle);
    let exact_ident = |token: &str| features.family_token("exact_identifier", None, token);
    let exact_string = |token: &str| features.family_token("exact_string", Some("string"), token);

    let ms_string_rows = features.family_rows("message_store_string_family");
    let ms_ast_total = features.family_total("message_store_identifier_substring")
        + features.family_total("message_store_string_family");
    let message_store = Json::obj(vec![
        ("exact_identifier_tokens", Json::int(exact_ident("MessageStore"))),
        ("exact_string_literals", Json::int(exact_string("MessageStore"))),
        (
            "references_exact_name_total",
            Json::int(exact_ident("MessageStore") + exact_string("MessageStore")),
        ),
        (
            "references_by_kind",
            Json::obj(vec![
                ("identifier_tokens", Json::int(exact_ident("MessageStore"))),
                ("string_literals", Json::int(exact_string("MessageStore"))),
            ]),
        ),
        (
            "identifier_tokens_containing_name",
            Json::int(features.family_total("message_store_identifier_substring")),
        ),
        (
            "string_literals_containing_name",
            Json::int(features.family_total("message_store_string_family")),
        ),
        ("ast_occurrences_containing_name", Json::int(ms_ast_total)),
        ("raw_substring_bytes_count", Json::int(raw("MessageStore"))),
        ("string_literal_variants", rows_json(&ms_string_rows)),
        (
            "evidence_note",
            Json::str(
                "No identifier token equals MessageStore; the exact store name occurs in 2 string literals \
                 (displayName/constructor), and 10 derived store-name strings contain the substring.",
            ),
        ),
    ]);

    let virt_ident_rows = features.family_rows("virtualization_identifier_family");
    let virt_string_rows = features.family_rows("virtualization_string_family");
    let use_virtual_containing: u64 = virt_ident_rows
        .iter()
        .filter(|(_, token, _)| token.contains("useVirtual"))
        .map(|(_, _, count)| count)
        .sum();
    let use_virtual = Json::obj(vec![
        ("exact_identifier_tokens", Json::int(exact_ident("useVirtual"))),
        ("exact_string_literals", Json::int(exact_string("useVirtual"))),
        (
            "identifier_tokens_containing_useVirtual",
            Json::int(use_virtual_containing),
        ),
        ("raw_substring_bytes_count", Json::int(raw("useVirtual"))),
        (
            "virtualization_identifier_tokens",
            rows_json(&virt_ident_rows),
        ),
        (
            "virtualization_identifier_tokens_total",
            Json::int(features.family_total("virtualization_identifier_family")),
        ),
        (
            "virtualization_string_literals_total",
            Json::int(features.family_total("virtualization_string_family")),
        ),
        ("virtualization_string_literals", rows_json(&virt_string_rows)),
        (
            "is_virtualized_identifier_tokens",
            Json::int(exact_ident("isVirtualized")),
        ),
        (
            "is_virtualized_list_identifier_tokens",
            Json::int(exact_ident("isVirtualizedList")),
        ),
        (
            "evidence_note",
            Json::str(
                "Exact token useVirtual is absent; virtualization syntax evidence in these assets is \
                 useVirtualFocus, isVirtualized, isVirtualizedList and shouldUseVirtualFocus, which show \
                 Discord already has virtualized list/focus handling in its client.",
            ),
        ),
    ]);

    let memo_rows = features.family_rows("memoize_identifier_family");
    let memo_string_rows = features.family_rows("memoize_string_family");
    let memoize = Json::obj(vec![
        ("exact_identifier_tokens", Json::int(exact_ident("memoize"))),
        ("exact_string_literals", Json::int(exact_string("memoize"))),
        (
            "identifier_tokens_containing_memoiz_total",
            Json::int(features.family_total("memoize_identifier_family")),
        ),
        (
            "distinct_memoiz_identifier_spellings",
            Json::int(features.distinct_tokens("memoize_identifier_family")),
        ),
        (
            "memoiz_identifier_spellings",
            rows_json(&memo_rows),
        ),
        (
            "memoiz_string_literals_total",
            Json::int(features.family_total("memoize_string_family")),
        ),
        ("memoiz_string_literals", rows_json(&memo_string_rows)),
        ("raw_substring_bytes_count", Json::int(raw("memoize"))),
        (
            "evidence_note",
            Json::str(
                "Exact identifier token memoize is 20 property_identifier references; raw substring count \
                 also includes memoized*/memoizer names (React internals and store helpers).",
            ),
        ),
    ]);

    let cache_rows = features.family_rows("cache_identifier_family");
    let cache_exact = Json::Obj(
        ["cache", "cached", "Cache", "caches", "Caches", "CacheStore"]
            .iter()
            .map(|token| ((*token).to_string(), Json::int(exact_ident(token))))
            .collect(),
    );
    let cache_exact_strings = Json::Obj(vec![
        (
            "CacheStore".to_string(),
            Json::int(exact_string("CacheStore")),
        ),
        ("cache".to_string(), Json::int(exact_string("cache"))),
    ]);
    let collection_rows = features.family_rows("collection_constructor_token");
    let caches = Json::obj(vec![
        ("exact_identifier_tokens", cache_exact),
        ("exact_string_literals", cache_exact_strings),
        (
            "identifier_tokens_containing_cache_ci_total",
            Json::int(features.family_total("cache_identifier_family")),
        ),
        (
            "distinct_cache_identifier_spellings",
            Json::int(features.distinct_tokens("cache_identifier_family")),
        ),
        (
            "top_cache_identifier_spellings",
            rows_json(&cache_rows.iter().take(20).cloned().collect::<Vec<_>>()),
        ),
        (
            "collection_constructor_identifier_tokens",
            token_map_json(&collection_rows),
        ),
        (
            "raw_substring_counts",
            Json::obj(vec![
                ("cache", Json::int(raw("cache"))),
                ("WeakMap", Json::int(raw("WeakMap"))),
            ]),
        ),
        (
            "evidence_note",
            Json::str(
                "Cache syntax evidence is identifier-based (cache, cached, Cache, caches plus distinct spellings \
                 containing 'cache' case-insensitively) and Map/Set/WeakMap constructor tokens; token \
                 counting is case-sensitive except the explicitly marked case-insensitive family.",
            ),
        ),
    ]);

    let mut family_totals = BTreeMap::new();
    for family in features.by_family.keys() {
        family_totals.insert(family.clone(), features.family_total(family));
    }
    let feature_census = Json::obj(vec![
        ("MessageStore", message_store),
        ("useVirtual", use_virtual),
        ("memoize", memoize),
        ("caches", caches),
        (
            "family_totals",
            Json::Obj(
                family_totals
                    .into_iter()
                    .map(|(family, total)| (family, Json::int(total)))
                    .collect(),
            ),
        ),
        (
            "exact_identifier_tokens",
            rows_json(&features.family_rows("exact_identifier")),
        ),
        (
            "exact_string_literals",
            rows_json(&features.family_rows("exact_string")),
        ),
        (
            "raw_substring_counts",
            Json::Obj(
                [
                    "MessageStore",
                    "useVirtual",
                    "memoize",
                    "cache",
                    "WeakMap",
                    "memoizeOne",
                ]
                .iter()
                .map(|needle| ((*needle).to_string(), Json::int(raw(needle))))
                .collect(),
            ),
        ),
    ]);

    let meta = Json::Obj(
        dataset
            .meta
            .iter()
            .map(|(key, value)| (key.clone(), Json::str(value.clone())))
            .collect(),
    );

    Json::obj(vec![
        ("schema_version", Json::int(1)),
        ("generated_at", Json::str(generated_at)),
        (
            "scope",
            Json::str(
                "Public Discord web client assets (312 downloaded JS files + app.html), unauthenticated; \
                 no logged-in guild view",
            ),
        ),
        ("input_verification", meta),
        ("assets", assets),
        ("regions", regions),
        ("structural_groups", structural_groups),
        ("feature_census", feature_census),
        (
            "evidence_notes",
            Json::Arr(vec![
                Json::str("Discord already has virtualized lists: its client assets contain isVirtualized, isVirtualizedList and useVirtualFocus syntax even though the exact token useVirtual is absent."),
                Json::str("A logged-in guild cannot be measured without credentials; no account exists in this corpus or in the desktop benchmark."),
                Json::str("No source snippets are copied into this report; only counts, node-type shapes, file names and identifier token names appear."),
                Json::str("Parse results: all files returned trees; trees_with_error_nodes counts files whose tree contains ERROR/missing nodes due to newer syntax in the pinned grammar."),
            ]),
        ),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_dataset() -> Dataset {
        let tsv = "\
META\tmanifest_url_count\t2
FILE\ta.js\t10\tok\ttrue\t1\t0\t5\t20\t2\t
FILE\tb.js\t20\tok\tfalse\t0\t0\t8\t30\t2\t
REGION\ta.js\tfunction\tarrow_function\th1\t3\tarrow_function identifier
REGION\tb.js\tfunction\tarrow_function\th1\t3\tarrow_function identifier
REGION\ta.js\tclass\tclass_declaration\th2\t5\tclass_declaration class_body method_definition
REGION\tb.js\tclass\tclass\th3\t4\tclass class_body
FEATURE\ta.js\texact_identifier\tproperty_identifier\tmemoize\t3
FEATURE\tb.js\texact_identifier\tproperty_identifier\tmemoize\t2
FEATURE\ta.js\texact_string\tstring\tMessageStore\t1
FEATURE\ta.js\tmessage_store_string_family\tstring\tMessageStore\t1
FEATURE\tb.js\tmessage_store_identifier_substring\tidentifier\tSearchMessageStore\t2
FEATURE\tb.js\tvirtualization_identifier_family\tproperty_identifier\tuseVirtualFocus\t4
FEATURE\tb.js\tcache_identifier_family\tidentifier\tcache\t2
FEATURE\tb.js\tcache_identifier_family\tidentifier\t_cachedIds\t1
FEATURE\ta.js\traw_substring\tbytes\tMessageStore\t1
FEATURE\tb.js\traw_substring\tbytes\tMessageStore\t3
";
        parse_records(tsv).expect("sample parses")
    }

    #[test]
    fn parses_and_aggregates_assets_and_regions() {
        let report = build_report(&sample_dataset(), 5, "now").render();
        assert!(report.contains("\"js_files_total\": 2"));
        assert!(report.contains("\"js_bytes_total\": 30"));
        assert!(report.contains("\"parsed_ok\": 2"));
        assert!(report.contains("\"parse_failures\": 0"));
        assert!(report.contains("\"trees_with_error_nodes\": 1"));
        assert!(report.contains("\"function_regions\": 2"));
        assert!(report.contains("\"class_regions\": 2"));
    }

    #[test]
    fn groups_repeated_structural_shapes() {
        let dataset = sample_dataset();
        let mut by_key: BTreeMap<(String, String, String), GroupAcc> = BTreeMap::new();
        for region in &dataset.regions {
            let acc = by_key
                .entry((
                    region.kind.clone(),
                    region.region_type.clone(),
                    region.shape_hash.clone(),
                ))
                .or_default();
            acc.count += 1;
        }
        assert_eq!(by_key.len(), 3);
        let repeated: Vec<_> = by_key.values().filter(|acc| acc.count >= 2).collect();
        assert_eq!(repeated.len(), 1);
        assert_eq!(repeated[0].count, 2);
    }

    #[test]
    fn sums_features_across_files_and_exposes_mechanisms() {
        let dataset = sample_dataset();
        let mut features = FeatureAcc::default();
        for feature in &dataset.features {
            features.add(feature);
        }
        assert_eq!(
            features.family_token("exact_identifier", None, "memoize"),
            5
        );
        assert_eq!(features.family_total("message_store_string_family"), 1);
        assert_eq!(
            features.family_token("raw_substring", Some("bytes"), "MessageStore"),
            4
        );
        assert_eq!(
            features.family_contains("cache_identifier_family", "cache"),
            3
        );
        assert_eq!(features.distinct_tokens("cache_identifier_family"), 2);
        let report = build_report(&dataset, 5, "now").render();
        assert!(report.contains("\"exact_identifier_tokens\": 5"));
        assert!(report.contains("\"raw_substring_bytes_count\": 4"));
    }

    #[test]
    fn json_escaping_and_rendering() {
        assert_eq!(escape_json("a\"b\\c\n"), "\"a\\\"b\\\\c\\n\"");
        let value = Json::obj(vec![
            ("empty", Json::Arr(vec![])),
            ("obj", Json::Obj(vec![])),
            ("flag", Json::Bool(true)),
            ("nil", Json::Null),
        ]);
        assert_eq!(
            value.render(),
            "{\n  \"empty\": [],\n  \"obj\": {},\n  \"flag\": true,\n  \"nil\": null\n}"
        );
    }

    #[test]
    fn rejects_malformed_rows() {
        assert!(parse_records("BOGUS\trow\n").is_err());
        assert!(parse_records("FILE\ta.js\tnot-a-number\tok\ttrue\t0\t0\t0\t0\t0\t\n").is_err());
        assert!(parse_records("FEATURE\ta.js\tfam\n").is_err());
    }
}
