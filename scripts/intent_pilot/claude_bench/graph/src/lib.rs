//! Structural census computation for Claude Code mod hook sources.
//!
//! Python performs bounded tree-sitter extraction using Ozagia's TypeScript /
//! TSX parser and sends transformed, length-prefixed structural streams over
//! stdin.  This crate computes their SHA-256 fingerprints with `sha2`,
//! matches and groups repeated function regions, selects conservative
//! copy/ownership opportunities, and assembles `report.json` with checksum
//! evidence.  No source text or canonical token dump is retained in output.

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::time::Instant;

const SUBSTANTIAL_MIN_TOKENS: u64 = 16;
const SUBSTANTIAL_MIN_LINES: u64 = 2;
const OPPORTUNITY_MIN_DISTINCT_FILES: usize = 2;
const REPRESENTATIVE_CAP: usize = 20;
const POLICY_REPRESENTATIVE_CAP: usize = 10;
const MAX_OCCURRENCES_PER_GROUP: usize = 12;
const MAX_OCCURRENCES_PER_POLICY_GROUP: usize = 8;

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

fn round6(value: f64) -> Value {
    let rounded = (value * 1_000_000.0).round() / 1_000_000.0;
    serde_json::Number::from_f64(rounded)
        .map(Value::Number)
        .unwrap_or(Value::Null)
}

fn field_str<'a>(value: &'a Value, key: &str) -> Result<&'a str, String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing string field '{key}'"))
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
struct Region {
    id: u64,
    path: String,
    module: String,
    kind: String,
    name: String,
    start_line: u64,
    end_line: u64,
    start_byte: u64,
    end_byte: u64,
    line_count: u64,
    byte_count: u64,
    token_count: u64,
    nesting_depth: u64,
    token_sha: String,
    structural_sha: String,
    parser: String,
}

#[derive(Clone)]
struct FileRecord {
    path: String,
    module: String,
    sha256: String,
    bytes: u64,
    status: String,
    function_count: u64,
    line_count: u64,
    parser: Option<String>,
}

struct Group {
    id: String,
    structural_sha: String,
    token_variants: Vec<(String, usize)>,
    occurrences: Vec<usize>,
    files: BTreeSet<String>,
    mods: BTreeSet<String>,
    token_count: u64,
    min_lines: u64,
    max_lines: u64,
    min_bytes: u64,
    max_bytes: u64,
    exact_token_match: bool,
    classification: String,
    policy_touched: bool,
    substantial: bool,
}

impl Group {
    fn score(&self) -> u64 {
        let mut score = 0u64;
        if self.substantial {
            score += 1_000_000;
        }
        match self.classification.as_str() {
            "cross_mod" => score += 100_000,
            "same_mod" => score += 10_000,
            _ => {}
        }
        score
            + self.token_count.saturating_mul(100)
            + (self.occurrences.len() as u64).saturating_mul(10)
            + self.files.len() as u64
    }
}

fn parse_regions(input: &Value) -> Result<Vec<Region>, String> {
    let functions = field_array(input, "functions")?;
    let mut regions = Vec::with_capacity(functions.len());
    for (index, item) in functions.iter().enumerate() {
        let canonical_token = field_str(item, "canonical_token")?;
        let canonical_structural = field_str(item, "canonical_structural")?;
        let token_sha = sha256_hex(canonical_token.as_bytes());
        let structural_sha = sha256_hex(canonical_structural.as_bytes());
        let start_line = field_u64(item, "start_line")?;
        let end_line = field_u64(item, "end_line")?;
        let start_byte = field_u64(item, "start_byte")?;
        let end_byte = field_u64(item, "end_byte")?;
        let line_count = end_line
            .checked_sub(start_line)
            .and_then(|d| d.checked_add(1))
            .ok_or_else(|| format!("invalid line range in function record {index}"))?;
        let byte_count = end_byte
            .checked_sub(start_byte)
            .ok_or_else(|| format!("invalid byte range in function record {index}"))?;
        let token_count = field_u64(item, "token_count")?;
        if token_count == 0 {
            return Err(format!(
                "function record {index} has zero structural tokens"
            ));
        }
        let parser = item
            .get("parser")
            .and_then(Value::as_str)
            .unwrap_or("tree-sitter")
            .to_string();
        if !matches!(
            parser.as_str(),
            "tree-sitter" | "typescript-compiler-fallback"
        ) {
            return Err(format!(
                "unknown parser '{parser}' at function record {index}"
            ));
        }
        regions.push(Region {
            id: item
                .get("id")
                .and_then(Value::as_u64)
                .unwrap_or(index as u64),
            path: field_str(item, "path")?.to_string(),
            module: field_str(item, "mod")?.to_string(),
            kind: field_str(item, "kind")?.to_string(),
            name: field_str(item, "name")?.to_string(),
            start_line,
            end_line,
            start_byte,
            end_byte,
            line_count,
            byte_count,
            token_count,
            nesting_depth: item
                .get("nesting_depth")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            token_sha,
            structural_sha,
            parser,
        });
    }
    Ok(regions)
}

fn parse_files(input: &Value) -> Result<Vec<FileRecord>, String> {
    let files = field_array(input, "files")?;
    let mut out = Vec::with_capacity(files.len());
    for (index, item) in files.iter().enumerate() {
        let status = field_str(item, "status")?.to_string();
        if !matches!(status.as_str(), "parsed" | "parse_failed" | "skipped") {
            return Err(format!("unknown file status '{status}' at record {index}"));
        }
        let sha256 = field_str(item, "sha256")?.to_string();
        if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!("invalid sha256 at file record {index}"));
        }
        let parser = match item.get("parser").and_then(Value::as_str) {
            Some(value) if matches!(value, "tree-sitter" | "typescript-compiler-fallback") => {
                Some(value.to_string())
            }
            Some(other) => {
                return Err(format!("unknown parser '{other}' at file record {index}"));
            }
            None if status == "parsed" => Some("tree-sitter".to_string()),
            None => None,
        };
        if status == "parsed" && parser.is_none() {
            return Err(format!("parsed file record {index} is missing parser"));
        }
        out.push(FileRecord {
            path: field_str(item, "path")?.to_string(),
            module: field_str(item, "mod")?.to_string(),
            sha256,
            bytes: field_u64(item, "bytes")?,
            status,
            function_count: item
                .get("function_count")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            line_count: item.get("line_count").and_then(Value::as_u64).unwrap_or(0),
            parser,
        });
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

fn build_groups(regions: &[Region], policy_mods: &BTreeSet<String>) -> Result<Vec<Group>, String> {
    let mut by_structural: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (index, region) in regions.iter().enumerate() {
        by_structural
            .entry(region.structural_sha.clone())
            .or_default()
            .push(index);
    }

    let mut used_ids = BTreeSet::new();
    let mut groups = Vec::new();
    for (structural_sha, mut indices) in by_structural {
        if indices.len() < 2 {
            continue;
        }
        indices.sort_by(|&a, &b| {
            let ra = &regions[a];
            let rb = &regions[b];
            (ra.path.as_str(), ra.start_byte, ra.id).cmp(&(rb.path.as_str(), rb.start_byte, rb.id))
        });

        let short = format!("rg-{}", &structural_sha[..16]);
        let id = if used_ids.insert(short.clone()) {
            short
        } else {
            let full = format!("rg-{structural_sha}");
            used_ids.insert(full.clone());
            full
        };

        let mut token_counts: BTreeMap<String, usize> = BTreeMap::new();
        let mut files = BTreeSet::new();
        let mut mods = BTreeSet::new();
        let first = &regions[indices[0]];
        let token_count = first.token_count;
        let mut min_lines = u64::MAX;
        let mut max_lines = 0u64;
        let mut min_bytes = u64::MAX;
        let mut max_bytes = 0u64;
        for &index in &indices {
            let region = &regions[index];
            *token_counts.entry(region.token_sha.clone()).or_insert(0) += 1;
            files.insert(region.path.clone());
            mods.insert(region.module.clone());
            min_lines = min_lines.min(region.line_count);
            max_lines = max_lines.max(region.line_count);
            min_bytes = min_bytes.min(region.byte_count);
            max_bytes = max_bytes.max(region.byte_count);
        }
        let exact_token_match = token_counts.len() == 1;
        let classification = if files.len() == 1 {
            "same_file"
        } else if mods.len() == 1 {
            "same_mod"
        } else {
            "cross_mod"
        };
        let policy_touched = mods.iter().any(|m| policy_mods.contains(m));
        let substantial =
            token_count >= SUBSTANTIAL_MIN_TOKENS && max_lines >= SUBSTANTIAL_MIN_LINES;
        groups.push(Group {
            id,
            structural_sha,
            token_variants: token_counts.into_iter().collect(),
            occurrences: indices,
            files,
            mods,
            token_count,
            min_lines,
            max_lines,
            min_bytes,
            max_bytes,
            exact_token_match,
            classification: classification.to_string(),
            policy_touched,
            substantial,
        });
    }
    // Deterministic base order; score sorting is applied where needed.
    groups.sort_by(|a, b| a.structural_sha.cmp(&b.structural_sha));
    Ok(groups)
}

fn occurrence_json(region: &Region) -> Value {
    json!({
        "function_id": region.id,
        "path": region.path,
        "mod": region.module,
        "name": region.name,
        "kind": region.kind,
        "start_line": region.start_line,
        "end_line": region.end_line,
        "start_byte": region.start_byte,
        "end_byte": region.end_byte,
        "line_count": region.line_count,
        "byte_count": region.byte_count,
        "token_count": region.token_count,
        "nesting_depth": region.nesting_depth,
        "parser": region.parser,
        "token_sha256": region.token_sha,
        "structural_sha256": region.structural_sha
    })
}

fn group_json(group: &Group, regions: &[Region], occurrence_limit: usize) -> Value {
    let occurrence_values: Vec<Value> = group
        .occurrences
        .iter()
        .take(occurrence_limit)
        .map(|&index| occurrence_json(&regions[index]))
        .collect();
    let omitted = group
        .occurrences
        .len()
        .saturating_sub(occurrence_values.len());
    let token_variants: Vec<Value> = group
        .token_variants
        .iter()
        .map(|(sha, count)| json!({"token_sha256": sha, "count": count}))
        .collect();
    let token_sha = if group.token_variants.len() == 1 {
        Value::String(group.token_variants[0].0.clone())
    } else {
        Value::Null
    };
    json!({
        "id": group.id,
        "structural_sha256": group.structural_sha,
        "token_sha256": token_sha,
        "token_variants": token_variants,
        "exact_token_match": group.exact_token_match,
        "classification": group.classification,
        "policy_touched": group.policy_touched,
        "substantial": group.substantial,
        "occurrence_count": group.occurrences.len(),
        "file_count": group.files.len(),
        "mods": group.mods.iter().cloned().collect::<Vec<_>>(),
        "token_count": group.token_count,
        "min_line_count": group.min_lines,
        "max_line_count": group.max_lines,
        "min_byte_count": group.min_bytes,
        "max_byte_count": group.max_bytes,
        "occurrences": occurrence_values,
        "occurrences_omitted": omitted
    })
}

fn common_directory(paths: &[String]) -> Option<String> {
    let mut common: Option<Vec<String>> = None;
    for path in paths {
        let components: Vec<String> = path.split('/').map(ToString::to_string).collect();
        if components.len() <= 1 {
            return None;
        }
        let directory: Vec<String> = components[..components.len() - 1].to_vec();
        common = Some(match common {
            None => directory,
            Some(existing) => {
                let shared = existing
                    .iter()
                    .zip(directory.iter())
                    .take_while(|(a, b)| a == b)
                    .map(|(a, _)| a.clone())
                    .collect::<Vec<_>>();
                shared
            }
        });
        if common.as_ref().map(|v| v.is_empty()).unwrap_or(true) {
            return None;
        }
    }
    common.and_then(|parts| {
        if parts.is_empty() {
            None
        } else {
            Some(parts.join("/"))
        }
    })
}

fn enrich_records(
    input: &Value,
    key: &str,
    policy_mods: &BTreeSet<String>,
) -> Result<Vec<Value>, String> {
    let values = match input.get(key).and_then(Value::as_array) {
        Some(items) => items.clone(),
        None => Vec::new(),
    };
    let mut out = values;
    for item in &mut out {
        if let Some(object) = item.as_object_mut() {
            let module = object
                .get("mod")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            object.insert(
                "policy_mod".to_string(),
                json!(policy_mods.contains(&module)),
            );
            object.remove("canonical");
            object.remove("canonical_token");
            object.remove("canonical_structural");
            object.remove("source");
            object.remove("source_text");
            object.remove("snippet");
        }
    }
    out.sort_by(|a, b| {
        a.get("path")
            .and_then(Value::as_str)
            .unwrap_or("")
            .cmp(b.get("path").and_then(Value::as_str).unwrap_or(""))
    });
    Ok(out)
}

fn build_coverage(
    files: &[FileRecord],
    regions: &[Region],
    policy_mods: &BTreeSet<String>,
) -> Result<(Value, BTreeMap<String, u64>), String> {
    let mut by_file_regions: BTreeMap<String, u64> = BTreeMap::new();
    let mut by_mod_functions: BTreeMap<String, u64> = BTreeMap::new();
    let mut parsed_by_parser: BTreeMap<String, u64> = BTreeMap::new();
    for region in regions {
        *by_file_regions.entry(region.path.clone()).or_insert(0) += 1;
        *by_mod_functions.entry(region.module.clone()).or_insert(0) += 1;
    }
    for file in files {
        let observed = by_file_regions.get(&file.path).copied().unwrap_or(0);
        if observed != file.function_count {
            return Err(format!(
                "function_count mismatch for {}: input {}, recomputed {}",
                file.path, file.function_count, observed
            ));
        }
    }

    #[derive(Default)]
    struct Accum {
        discovered: u64,
        attempted: u64,
        parsed: u64,
        failed: u64,
        skipped: u64,
        bytes_discovered: u64,
        bytes_parsed: u64,
        bytes_failed: u64,
        bytes_skipped: u64,
        functions: u64,
    }
    let mut accum: BTreeMap<String, Accum> = BTreeMap::new();
    for file in files {
        let entry = accum.entry(file.module.clone()).or_default();
        entry.discovered += 1;
        entry.bytes_discovered += file.bytes;
        match file.status.as_str() {
            "parsed" => {
                entry.attempted += 1;
                entry.parsed += 1;
                entry.bytes_parsed += file.bytes;
                let parser = file.parser.as_deref().unwrap_or("unknown");
                *parsed_by_parser.entry(parser.to_string()).or_insert(0) += 1;
            }
            "parse_failed" => {
                entry.attempted += 1;
                entry.failed += 1;
                entry.bytes_failed += file.bytes;
            }
            "skipped" => {
                entry.skipped += 1;
                entry.bytes_skipped += file.bytes;
            }
            _ => {}
        }
    }
    for (module, count) in &by_mod_functions {
        accum.entry(module.clone()).or_default().functions = *count;
    }

    let mut by_mod = Map::new();
    let mut totals = Accum::default();
    for (module, a) in accum {
        totals.discovered += a.discovered;
        totals.attempted += a.attempted;
        totals.parsed += a.parsed;
        totals.failed += a.failed;
        totals.skipped += a.skipped;
        totals.bytes_discovered += a.bytes_discovered;
        totals.bytes_parsed += a.bytes_parsed;
        totals.bytes_failed += a.bytes_failed;
        totals.bytes_skipped += a.bytes_skipped;
        totals.functions += a.functions;
        let policy = policy_mods.contains(&module);
        by_mod.insert(
            module,
            json!({
                "files_discovered": a.discovered,
                "files_attempted": a.attempted,
                "files_parsed": a.parsed,
                "parse_failures": a.failed,
                "skipped_files": a.skipped,
                "bytes_discovered": a.bytes_discovered,
                "bytes_parsed": a.bytes_parsed,
                "bytes_parse_failed": a.bytes_failed,
                "bytes_skipped": a.bytes_skipped,
                "functions": a.functions,
                "policy_read_only": policy,
                "inventory_only": policy
            }),
        );
    }

    let mut by_kind: BTreeMap<String, u64> = BTreeMap::new();
    for region in regions {
        *by_kind.entry(region.kind.clone()).or_insert(0) += 1;
    }
    let by_kind_json: Map<String, Value> = by_kind
        .into_iter()
        .map(|(kind, count)| (kind, json!(count)))
        .collect();

    let parsed_ratio_discovered = if totals.discovered == 0 {
        0.0
    } else {
        totals.parsed as f64 / totals.discovered as f64
    };
    let parse_ratio_attempted = if totals.attempted == 0 {
        0.0
    } else {
        totals.parsed as f64 / totals.attempted as f64
    };
    let coverage = json!({
        "scope": "mods/*/hooks/**/*.ts(x)",
        "discovered_files": totals.discovered,
        "attempted_files": totals.attempted,
        "parsed_files": totals.parsed,
        "parse_failed_files": totals.failed,
        "skipped_files": totals.skipped,
        "parsed_fraction_of_discovered": round6(parsed_ratio_discovered),
        "parse_success_fraction_of_attempted": round6(parse_ratio_attempted),
        "bytes_discovered": totals.bytes_discovered,
        "bytes_parsed": totals.bytes_parsed,
        "bytes_parse_failed": totals.bytes_failed,
        "bytes_skipped": totals.bytes_skipped,
        "functions": totals.functions,
        "by_mod": Value::Object(by_mod),
        "functions_by_kind": Value::Object(by_kind_json),
        "parsed_by_parser": parsed_by_parser
            .into_iter()
            .map(|(parser, count)| (parser, json!(count)))
            .collect::<Map<String, Value>>(),
        "policy_mods": policy_mods.iter().cloned().collect::<Vec<_>>()
    });
    Ok((coverage, by_file_regions))
}

fn build_checksums(input: &Value, files: &[FileRecord], regions: &[Region]) -> Value {
    let mut manifest = String::new();
    for file in files {
        manifest.push_str(&file.path);
        manifest.push('\0');
        manifest.push_str(&file.sha256);
        manifest.push('\n');
    }
    let source_file_manifest_sha256 = sha256_hex(manifest.as_bytes());

    let mods: BTreeSet<String> = files.iter().map(|f| f.module.clone()).collect();
    let mut per_mod = Map::new();
    for module in mods {
        let mut material = String::new();
        for file in files.iter().filter(|f| f.module == module) {
            material.push_str(&file.path);
            material.push('\0');
            material.push_str(&file.sha256);
            material.push('\n');
        }
        per_mod.insert(module, Value::String(sha256_hex(material.as_bytes())));
    }

    let mut sorted_regions: Vec<&Region> = regions.iter().collect();
    sorted_regions.sort_by(|a, b| {
        (a.path.as_str(), a.start_byte, a.id).cmp(&(b.path.as_str(), b.start_byte, b.id))
    });
    let mut function_manifest = String::new();
    for region in sorted_regions {
        let _ = writeln!(
            &mut function_manifest,
            "{}\0{}\0{}\0{}",
            region.path, region.start_byte, region.token_sha, region.structural_sha
        );
    }
    let function_fingerprint_manifest_sha256 = sha256_hex(function_manifest.as_bytes());

    let mut checksums = input
        .get("checksums")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    checksums.insert(
        "source_file_manifest_sha256".to_string(),
        Value::String(source_file_manifest_sha256),
    );
    checksums.insert(
        "source_files_per_mod_manifest_sha256".to_string(),
        Value::Object(per_mod),
    );
    checksums.insert(
        "function_fingerprint_manifest_sha256".to_string(),
        Value::String(function_fingerprint_manifest_sha256),
    );
    Value::Object(checksums)
}

struct OpportunityCandidate<'a> {
    group: &'a Group,
    token_sha: String,
    occurrences: Vec<usize>,
    mods: BTreeSet<String>,
    classification: String,
    token_count: u64,
    min_lines: u64,
    max_lines: u64,
}

fn build_opportunities(
    groups: &[Group],
    regions: &[Region],
    policy_mods: &BTreeSet<String>,
) -> (Vec<Value>, Vec<Value>) {
    let mut candidates: Vec<OpportunityCandidate> = Vec::new();
    let mut suppressed: Vec<Value> = Vec::new();
    for group in groups {
        let mut by_token: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for &index in &group.occurrences {
            by_token
                .entry(regions[index].token_sha.clone())
                .or_default()
                .push(index);
        }
        for (token_sha, occurrences) in by_token {
            let mut files = BTreeSet::new();
            let mut mods = BTreeSet::new();
            let mut min_lines = u64::MAX;
            let mut max_lines = 0u64;
            for &index in &occurrences {
                let region = &regions[index];
                files.insert(region.path.clone());
                mods.insert(region.module.clone());
                min_lines = min_lines.min(region.line_count);
                max_lines = max_lines.max(region.line_count);
            }
            let classification = if files.len() == 1 {
                "same_file"
            } else if mods.len() == 1 {
                "same_mod"
            } else {
                "cross_mod"
            };
            let eligible_shape = group.token_count >= SUBSTANTIAL_MIN_TOKENS
                && max_lines >= SUBSTANTIAL_MIN_LINES
                && files.len() >= OPPORTUNITY_MIN_DISTINCT_FILES;
            let touches_policy = mods.iter().any(|m| policy_mods.contains(m));
            if touches_policy {
                if eligible_shape {
                    suppressed.push(json!({
                        "group_id": group.id,
                        "structural_sha256": group.structural_sha,
                        "token_sha256": token_sha,
                        "mods": mods.iter().cloned().collect::<Vec<_>>(),
                        "classification": classification,
                        "token_count": group.token_count,
                        "occurrence_count": occurrences.len(),
                        "reason": "policy_mod_read_only_inventory_only"
                    }));
                }
                continue;
            }
            if !eligible_shape {
                continue;
            }
            candidates.push(OpportunityCandidate {
                group,
                token_sha,
                occurrences,
                mods,
                classification: classification.to_string(),
                token_count: group.token_count,
                min_lines,
                max_lines,
            });
        }
    }
    candidates.sort_by(|a, b| {
        b.token_count
            .cmp(&a.token_count)
            .then_with(|| b.occurrences.len().cmp(&a.occurrences.len()))
            .then_with(|| a.group.structural_sha.cmp(&b.group.structural_sha))
            .then_with(|| a.token_sha.cmp(&b.token_sha))
    });
    suppressed.sort_by(|a, b| {
        b.get("token_count")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .cmp(&a.get("token_count").and_then(Value::as_u64).unwrap_or(0))
            .then_with(|| {
                a.get("group_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .cmp(b.get("group_id").and_then(Value::as_str).unwrap_or(""))
            })
    });

    let mut opportunities = Vec::with_capacity(candidates.len());
    for (ordinal, candidate) in candidates.into_iter().enumerate() {
        let occurrences: Vec<Value> = candidate
            .occurrences
            .iter()
            .map(|&index| occurrence_json(&regions[index]))
            .collect();
        let first = &regions[candidate.occurrences[0]];
        let paths: Vec<String> = candidate
            .occurrences
            .iter()
            .map(|&index| regions[index].path.clone())
            .collect();
        let common_dir = common_directory(&paths);
        let cross_mod = candidate.classification == "cross_mod";
        let owner_mod = if candidate.classification == "same_mod" {
            candidate
                .mods
                .iter()
                .next()
                .map(|m| Value::String(m.clone()))
                .unwrap_or(Value::Null)
        } else {
            Value::Null
        };
        let action = if cross_mod {
            "review_copy_or_shared_helper_owner"
        } else {
            "review_same_mod_shared_helper_owner"
        };
        let copy_or_ownership = if cross_mod {
            "cross_mod_copy_or_shared_owner_candidate"
        } else {
            "same_mod_ownership_candidate"
        };
        let ownership_note = if cross_mod {
            "Exact structural and token match spans more than one mod. No existing owner is assumed; review whether to share or copy the region under a chosen owner."
        } else {
            "Exact structural and token match spans files in one mod. Review whether a single helper owner in the common directory should replace the copies."
        };
        opportunities.push(json!({
            "id": format!("opp-{:04}", ordinal + 1),
            "group_id": candidate.group.id,
            "kind": "repeated_function_region",
            "classification": candidate.classification,
            "action": action,
            "copy_or_ownership": copy_or_ownership,
            "confidence": "conservative_exact_fingerprint",
            "review_required": true,
            "applied": false,
            "basis": {
                "structural_sha256": candidate.group.structural_sha,
                "token_sha256": candidate.token_sha,
                "exact_token_match": true,
                "token_count": candidate.token_count,
                "min_line_count": candidate.min_lines,
                "max_line_count": candidate.max_lines,
                "thresholds": {
                    "min_tokens": SUBSTANTIAL_MIN_TOKENS,
                    "min_lines": SUBSTANTIAL_MIN_LINES,
                    "min_distinct_files": OPPORTUNITY_MIN_DISTINCT_FILES
                }
            },
            "ownership": {
                "scope": candidate.classification,
                "owner_mod": owner_mod,
                "candidate_owner_directory": common_dir.map(Value::String).unwrap_or(Value::Null),
                "existing_owner_assumed": false,
                "note": ownership_note
            },
            "representative": {
                "path": first.path,
                "mod": first.module,
                "name": first.name,
                "kind": first.kind,
                "start_line": first.start_line,
                "end_line": first.end_line
            },
            "occurrence_count": occurrences.len(),
            "occurrences": occurrences
        }));
    }
    (opportunities, suppressed)
}

pub fn build_report(input: &Value) -> Result<Value, String> {
    let compute_start = Instant::now();
    let policy_mods: BTreeSet<String> = input
        .get("policy_mods")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();

    let hash_start = Instant::now();
    let regions = parse_regions(input)?;
    let files = parse_files(input)?;
    let hashing_seconds = hash_start.elapsed().as_secs_f64();

    let group_start = Instant::now();
    let groups = build_groups(&regions, &policy_mods)?;
    let grouping_seconds = group_start.elapsed().as_secs_f64();

    let opportunity_start = Instant::now();
    let (opportunities, suppressed_policy_groups) =
        build_opportunities(&groups, &regions, &policy_mods);
    let opportunity_seconds = opportunity_start.elapsed().as_secs_f64();

    let coverage_start = Instant::now();
    let (coverage, _) = build_coverage(&files, &regions, &policy_mods)?;
    let checksums = build_checksums(input, &files, &regions);
    let coverage_seconds = coverage_start.elapsed().as_secs_f64();

    let repeated_count = groups.len();
    let exact_repeated_count = groups.iter().filter(|g| g.exact_token_match).count();
    let rename_variant_count = groups.len() - exact_repeated_count;
    let substantial_count = groups.iter().filter(|g| g.substantial).count();
    let matched_functions: usize = groups.iter().map(|g| g.occurrences.len()).sum();
    let exact_matched_functions: usize = groups
        .iter()
        .filter(|g| g.exact_token_match)
        .map(|g| g.occurrences.len())
        .sum();
    let mut by_token: BTreeMap<String, usize> = BTreeMap::new();
    for region in &regions {
        *by_token.entry(region.token_sha.clone()).or_insert(0) += 1;
    }
    let exact_token_repeated_groups = by_token.values().filter(|&&count| count >= 2).count();
    let exact_token_matched_functions: usize = by_token.values().filter(|&&count| count >= 2).sum();
    let cross_mod_groups = groups
        .iter()
        .filter(|g| g.classification == "cross_mod")
        .count();
    let same_mod_groups = groups
        .iter()
        .filter(|g| g.classification == "same_mod")
        .count();
    let same_file_groups = groups
        .iter()
        .filter(|g| g.classification == "same_file")
        .count();
    let policy_touched_groups = groups.iter().filter(|g| g.policy_touched).count();
    let unique_structural = {
        let mut set = BTreeSet::new();
        for region in &regions {
            set.insert(region.structural_sha.clone());
        }
        set.len()
    };

    let mut sorted_groups: Vec<&Group> = groups.iter().collect();
    sorted_groups.sort_by(|a, b| {
        b.score()
            .cmp(&a.score())
            .then_with(|| a.structural_sha.cmp(&b.structural_sha))
    });
    let representative: Vec<Value> = sorted_groups
        .iter()
        .take(REPRESENTATIVE_CAP)
        .map(|group| group_json(group, &regions, MAX_OCCURRENCES_PER_GROUP))
        .collect();

    let mut policy_groups: Vec<&Group> = groups.iter().filter(|g| g.policy_touched).collect();
    policy_groups.sort_by(|a, b| {
        b.score()
            .cmp(&a.score())
            .then_with(|| a.structural_sha.cmp(&b.structural_sha))
    });
    let policy_representative: Vec<Value> = policy_groups
        .iter()
        .take(POLICY_REPRESENTATIVE_CAP)
        .map(|group| group_json(group, &regions, MAX_OCCURRENCES_PER_POLICY_GROUP))
        .collect();

    let policy_files = files
        .iter()
        .filter(|f| policy_mods.contains(&f.module))
        .count();
    let policy_functions = regions
        .iter()
        .filter(|r| policy_mods.contains(&r.module))
        .count();

    let matching = json!({
        "functions_total": regions.len(),
        "unique_structural_fingerprints": unique_structural,
        "repeated_structural_groups": repeated_count,
        "exact_repeated_groups": exact_repeated_count,
        "rename_variant_groups": rename_variant_count,
        "substantial_repeated_groups": substantial_count,
        "matched_function_regions": matched_functions,
        "exact_matched_function_regions": exact_matched_functions,
        "exact_token_repeated_groups": exact_token_repeated_groups,
        "exact_token_matched_function_regions": exact_token_matched_functions,
        "cross_mod_repeated_groups": cross_mod_groups,
        "same_mod_repeated_groups": same_mod_groups,
        "same_file_repeated_groups": same_file_groups,
        "policy_touched_repeated_groups": policy_touched_groups,
        "thresholds": {
            "substantial_min_tokens": SUBSTANTIAL_MIN_TOKENS,
            "substantial_min_lines": SUBSTANTIAL_MIN_LINES
        }
    });

    let skipped = enrich_records(input, "skipped", &policy_mods)?;
    let parse_failures = enrich_records(input, "parse_failures", &policy_mods)?;

    let files_json: Vec<Value> = files
        .iter()
        .map(|file| {
            json!({
                "path": file.path,
                "mod": file.module,
                "sha256": file.sha256,
                "bytes": file.bytes,
                "line_count": file.line_count,
                "status": file.status,
                "function_count": file.function_count,
                "parser": file.parser,
                "policy_mod": policy_mods.contains(&file.module)
            })
        })
        .collect();

    let mut timing = input
        .get("timing")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    timing.insert("rust_hashing_seconds".to_string(), round6(hashing_seconds));
    timing.insert(
        "rust_grouping_seconds".to_string(),
        round6(grouping_seconds),
    );
    timing.insert(
        "rust_opportunity_seconds".to_string(),
        round6(opportunity_seconds),
    );
    timing.insert(
        "rust_coverage_and_checksum_seconds".to_string(),
        round6(coverage_seconds),
    );
    timing.insert(
        "rust_compute_seconds".to_string(),
        round6(compute_start.elapsed().as_secs_f64()),
    );

    let report = json!({
        "schema": "claude-code-bench.graph-census/1",
        "schema_version": 1,
        "generated_at": input.get("generated_at").cloned().unwrap_or(Value::Null),
        "scope": {
            "root": input.get("source_root").cloned().unwrap_or(Value::Null),
            "pattern": "mods/*/hooks/**/*.ts(x)",
            "policy_mods": policy_mods.iter().cloned().collect::<Vec<_>>(),
            "policy_handling": "read-only inventory only"
        },
        "method": {
            "extraction": "Ozagia tree-sitter TypeScript/TSX parser (ozagia.index.js_bindings.parse) via ozagia/.venv/bin/python, with a verified TypeScript compiler API fallback (ts.createSourceFile parseDiagnostics + AST leaf extraction) for grammar-unsupported valid syntax; parser provenance is recorded per file and function",
            "computation": "Rust crate claude_bench_graph with offline serde_json and sha2",
            "token_fingerprint": "SHA-256 of length-prefixed leaf (node-type, exact-text) stream excluding comments; whitespace is absent from the syntax tree",
            "structural_fingerprint": "SHA-256 of length-prefixed leaf stream with identifier tokens alpha-normalized by first occurrence; property/type identifiers and literals are preserved",
            "grouping": "groups by structural_sha256; exact_token_match is true when every occurrence also shares token_sha256",
            "opportunity_policy": "only exact-token, substantial, multi-file repeated groups outside policy mods; review-only and never applied",
            "source_emission": "report contains locations, counts, fingerprints and checksums only; no source text or canonical token dumps"
        },
        "extractor": input.get("extractor").cloned().unwrap_or(Value::Null),
        "coverage": coverage,
        "skipped": skipped,
        "parse_failures": parse_failures,
        "repeated_regions": {
            "representation_limit": REPRESENTATIVE_CAP,
            "max_occurrences_per_group": MAX_OCCURRENCES_PER_GROUP,
            "thresholds": {
                "substantial_min_tokens": SUBSTANTIAL_MIN_TOKENS,
                "substantial_min_lines": SUBSTANTIAL_MIN_LINES
            },
            "matching": matching,
            "representative": representative
        },
        "opportunities": {
            "thresholds": {
                "min_tokens": SUBSTANTIAL_MIN_TOKENS,
                "min_lines": SUBSTANTIAL_MIN_LINES,
                "min_distinct_files": OPPORTUNITY_MIN_DISTINCT_FILES,
                "requires_exact_token_match": true,
                "policy_mods_excluded": true
            },
            "total": opportunities.len(),
            "items": opportunities,
            "suppressed_policy_groups": suppressed_policy_groups
        },
        "policy_inventory": {
            "policy_mods": policy_mods.iter().cloned().collect::<Vec<_>>(),
            "policy_files": policy_files,
            "policy_functions": policy_functions,
            "repeated_groups_touching_policy": policy_groups.len(),
            "suppressed_opportunity_groups": suppressed_policy_groups,
            "representative_groups": policy_representative,
            "note": "Policy mods are parsed and grouped for inventory evidence only. No copy or ownership opportunity is emitted for any group touching a policy mod. No upstream file is modified."
        },
        "timing": timing,
        "checksums": checksums,
        "files": files_json
    });
    Ok(report)
}

pub fn build_report_from_slice(bytes: &[u8]) -> Result<Value, String> {
    let input: Value =
        serde_json::from_slice(bytes).map_err(|err| format!("invalid census input JSON: {err}"))?;
    build_report(&input)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, module: &str, status: &str, function_count: u64) -> Value {
        json!({
            "path": path,
            "mod": module,
            "sha256": "a".repeat(64),
            "bytes": 100,
            "line_count": 10,
            "status": status,
            "function_count": function_count
        })
    }

    fn region(
        id: u64,
        path: &str,
        module: &str,
        name: &str,
        canonical_token: &str,
        canonical_structural: &str,
        token_count: u64,
    ) -> Value {
        json!({
            "id": id,
            "path": path,
            "mod": module,
            "kind": "function_declaration",
            "name": name,
            "start_line": 1,
            "end_line": 3,
            "start_byte": 0,
            "end_byte": 80,
            "line_count": 3,
            "byte_count": 80,
            "token_count": token_count,
            "nesting_depth": 0,
            "canonical_token": canonical_token,
            "canonical_structural": canonical_structural
        })
    }

    fn fixture(functions: Vec<Value>, files: Vec<Value>) -> Value {
        json!({
            "schema_version": 1,
            "source_root": "/tmp/example",
            "generated_at": "2026-12-23T00:00:00+00:00",
            "policy_mods": ["sec-default"],
            "extractor": {"name": "test"},
            "timing": {"extract_seconds": 0.1},
            "files": files,
            "skipped": [],
            "parse_failures": [],
            "functions": functions,
            "checksums": {
                "extractor_sha256": "b".repeat(64),
                "rust_binary_sha256": "c".repeat(64),
                "rust_sources_manifest_sha256": "d".repeat(64)
            }
        })
    }

    #[test]
    fn groups_exact_copy_and_emits_conservative_opportunity() {
        let token = "1:a2:b3:c4:d5:e6:f7:g8:h9:i10:j11:k12:l13:m14:n15:o16:p17:q18:r19:s20:t";
        let structural = token;
        let input = fixture(
            vec![
                region(
                    0,
                    "diff/hooks/a.ts",
                    "diff",
                    "helper",
                    token,
                    structural,
                    20,
                ),
                region(
                    1,
                    "telemetry/hooks/b.ts",
                    "telemetry",
                    "helper",
                    token,
                    structural,
                    20,
                ),
            ],
            vec![
                file("diff/hooks/a.ts", "diff", "parsed", 1),
                file("telemetry/hooks/b.ts", "telemetry", "parsed", 1),
            ],
        );
        let report = build_report(&input).unwrap();
        assert_eq!(report["coverage"]["functions"], 1 + 1);
        assert_eq!(
            report["repeated_regions"]["matching"]["repeated_structural_groups"],
            1
        );
        assert_eq!(report["opportunities"]["total"], 1);
        let opp = &report["opportunities"]["items"][0];
        assert_eq!(opp["classification"], "cross_mod");
        assert_eq!(opp["review_required"], true);
        assert_eq!(opp["applied"], false);
        assert_eq!(opp["basis"]["exact_token_match"], true);
        assert_eq!(
            report["checksums"]["source_file_manifest_sha256"]
                .as_str()
                .unwrap()
                .len(),
            64
        );
    }

    #[test]
    fn rename_variant_is_grouped_but_not_opportunity() {
        let token_a = "1:a2:x3:b";
        let token_b = "1:a2:y3:b";
        let structural = "1:a2:$03:b";
        let input = fixture(
            vec![
                region(0, "diff/hooks/a.ts", "diff", "a", token_a, structural, 3),
                region(1, "diff/hooks/b.ts", "diff", "b", token_b, structural, 3),
            ],
            vec![
                file("diff/hooks/a.ts", "diff", "parsed", 1),
                file("diff/hooks/b.ts", "diff", "parsed", 1),
            ],
        );
        let report = build_report(&input).unwrap();
        assert_eq!(report["opportunities"]["total"], 0);
        let group = &report["repeated_regions"]["representative"][0];
        assert_eq!(group["exact_token_match"], false);
        assert_eq!(group["occurrence_count"], 2);
    }

    #[test]
    fn exact_token_subgroup_of_variant_group_is_eligible() {
        let token_a = "20:aaaaaaaaaaaaaaaaaaaa";
        let token_b = "20:bbbbbbbbbbbbbbbbbbbb";
        let structural = "20:cccccccccccccccccccc";
        let input = fixture(
            vec![
                region(0, "diff/hooks/a.ts", "diff", "a", token_a, structural, 20),
                region(
                    1,
                    "telemetry/hooks/b.ts",
                    "telemetry",
                    "b",
                    token_a,
                    structural,
                    20,
                ),
                region(2, "easel/hooks/c.ts", "easel", "c", token_b, structural, 20),
            ],
            vec![
                file("diff/hooks/a.ts", "diff", "parsed", 1),
                file("telemetry/hooks/b.ts", "telemetry", "parsed", 1),
                file("easel/hooks/c.ts", "easel", "parsed", 1),
            ],
        );
        let report = build_report(&input).unwrap();
        assert_eq!(report["opportunities"]["total"], 1);
        let opp = &report["opportunities"]["items"][0];
        assert_eq!(opp["classification"], "cross_mod");
        assert_eq!(opp["occurrence_count"], 2);
        assert_eq!(
            opp["basis"]["token_sha256"],
            opp["occurrences"][0]["token_sha256"]
        );
        assert_eq!(
            opp["basis"]["token_sha256"],
            opp["occurrences"][1]["token_sha256"]
        );
        assert_eq!(
            report["repeated_regions"]["representative"][0]["exact_token_match"],
            false
        );
    }

    #[test]
    fn policy_mod_group_is_inventory_only() {
        let token = "1:a2:b3:c4:d5:e6:f7:g8:h9:i10:j11:k12:l13:m14:n15:o16:p";
        let input = fixture(
            vec![
                region(
                    0,
                    "sec-default/hooks/a.ts",
                    "sec-default",
                    "a",
                    token,
                    token,
                    20,
                ),
                region(
                    1,
                    "sec-default/hooks/b.ts",
                    "sec-default",
                    "b",
                    token,
                    token,
                    20,
                ),
            ],
            vec![
                file("sec-default/hooks/a.ts", "sec-default", "parsed", 1),
                file("sec-default/hooks/b.ts", "sec-default", "parsed", 1),
            ],
        );
        let report = build_report(&input).unwrap();
        assert_eq!(report["opportunities"]["total"], 0);
        assert_eq!(report["policy_inventory"]["policy_functions"], 2);
        assert_eq!(
            report["policy_inventory"]["suppressed_opportunity_groups"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            report["policy_inventory"]["representative_groups"][0]["policy_touched"],
            true
        );
    }

    #[test]
    fn parser_provenance_is_preserved_in_files_regions_and_coverage() {
        let token = "1:a2:b3:c4:d5:e6:f7:g8:h9:i10:j11:k12:l13:m14:n15:o16:p17:q18:r19:s20:t";
        let mut fallback_file = file("diff/hooks/fallback.ts", "diff", "parsed", 1);
        fallback_file["parser"] = json!("typescript-compiler-fallback");
        let mut fallback_region = region(
            1,
            "diff/hooks/fallback.ts",
            "diff",
            "helper",
            token,
            token,
            20,
        );
        fallback_region["parser"] = json!("typescript-compiler-fallback");
        let ts_file = file("telemetry/hooks/ts.ts", "telemetry", "parsed", 1);
        let ts_region = region(
            0,
            "telemetry/hooks/ts.ts",
            "telemetry",
            "helper",
            token,
            token,
            20,
        );
        let input = fixture(
            vec![fallback_region, ts_region],
            vec![fallback_file, ts_file],
        );
        let report = build_report(&input).unwrap();
        assert_eq!(report["coverage"]["parsed_by_parser"]["tree-sitter"], 1);
        assert_eq!(
            report["coverage"]["parsed_by_parser"]["typescript-compiler-fallback"],
            1
        );
        assert_eq!(report["files"][0]["parser"], "typescript-compiler-fallback");
        assert_eq!(report["files"][1]["parser"], "tree-sitter");
        let group = &report["repeated_regions"]["representative"][0];
        assert_eq!(
            group["occurrences"][0]["parser"],
            "typescript-compiler-fallback"
        );
        assert_eq!(group["occurrences"][1]["parser"], "tree-sitter");
        let opp = &report["opportunities"]["items"][0];
        assert_eq!(
            opp["occurrences"][0]["parser"],
            "typescript-compiler-fallback"
        );
        assert_eq!(opp["occurrences"][1]["parser"], "tree-sitter");
    }

    #[test]
    fn unknown_parser_is_rejected() {
        let token = "1:a2:b";
        let mut fallback_file = file("diff/hooks/a.ts", "diff", "parsed", 1);
        fallback_file["parser"] = json!("unknown-parser");
        let input = fixture(
            vec![region(0, "diff/hooks/a.ts", "diff", "a", token, token, 2)],
            vec![fallback_file],
        );
        assert!(build_report(&input).is_err());
    }

    #[test]
    fn function_count_mismatch_is_rejected() {
        let token = "1:a2:b";
        let input = fixture(
            vec![region(0, "diff/hooks/a.ts", "diff", "a", token, token, 2)],
            vec![file("diff/hooks/a.ts", "diff", "parsed", 0)],
        );
        assert!(build_report(&input).is_err());
    }
}
