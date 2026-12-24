//! Verify dependency evidence, generated output, fail-closed mutations,
//! supported regenerations and Rust checks for the layout candidates.

use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{self, Command};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const DEFAULT_SOURCE: &str = "/tmp/opencode/claude-code-bench/mods/diff/hooks/views/layout";
const REVISION: &str = "c0b4966359f4063b7c3fbf190e8fa3aa31c10c60";

struct Mutation {
    name: &'static str,
    file: &'static str,
    old: &'static str,
    new: &'static str,
    delete: bool,
    expect: &'static str,
}

const MUTATIONS: &[Mutation] = &[
    Mutation {
        name: "algorithm_operator_changed",
        file: "cell-width/cell-width.ts",
        old: "point < FIRST_WIDE_POINT",
        new: "point <= FIRST_WIDE_POINT",
        delete: false,
        expect: "unsupported algorithm change",
    },
    Mutation {
        name: "charged_width_literal_changed",
        file: "charged-width/charged-width.ts",
        old: "Math.max(1, cellWidth(character))",
        new: "Math.max(2, cellWidth(character))",
        delete: false,
        expect: "unsupported algorithm change",
    },
    Mutation {
        name: "algorithm_extra_top_level_statement",
        file: "cell-width/cell-width.ts",
        old: "import { ZERO_WIDTH_RANGES } from './zero-width-ranges'",
        new: "import { ZERO_WIDTH_RANGES } from './zero-width-ranges'\nconst extra = 1",
        delete: false,
        expect: "unsupported top-level statement",
    },
    Mutation {
        name: "algorithm_extra_import",
        file: "charged-width/charged-width.ts",
        old: "import { cellWidth } from '../cell-width'",
        new: "import { cellWidth } from '../cell-width'\nimport { WIDE_RANGES } from '../cell-width/wide-ranges'",
        delete: false,
        expect: "unexpected import",
    },
    Mutation {
        name: "algorithm_export_renamed",
        file: "cell-width/cell-width.ts",
        old: "export function cellWidth(",
        new: "export function cellWidthPath(",
        delete: false,
        expect: "not exported",
    },
    Mutation {
        name: "cell_width_wide_value_changed",
        file: "cell-width/cell-width.ts",
        old: "isWide ? 2 : 1",
        new: "isWide ? 3 : 1",
        delete: false,
        expect: "unsupported algorithm change",
    },
    Mutation {
        name: "signature_changed",
        file: "cell-width/cell-width.ts",
        old: "export function cellWidth(text: string)",
        new: "export function cellWidth(text: number)",
        delete: false,
        expect: "signature changed",
    },
    Mutation {
        name: "range_tuple_shape_changed",
        file: "cell-width/wide-ranges/wide-ranges.ts",
        old: "[0x1100, 0x115f]",
        new: "[0x1100, 0x115f, 0x1200]",
        delete: false,
        expect: "must be [low, high] pairs",
    },
    Mutation {
        name: "range_low_greater_than_high",
        file: "cell-width/wide-ranges/wide-ranges.ts",
        old: "[0x1100, 0x115f]",
        new: "[0x1200, 0x1100]",
        delete: false,
        expect: "low > high",
    },
    Mutation {
        name: "syntax_error",
        file: "charged-width/charged-width.ts",
        old: "  return charged\n}",
        new: "  return charged\n",
        delete: false,
        expect: "syntax error",
    },
    Mutation {
        name: "missing_dependency",
        file: "cell-width/zero-width-ranges/zero-width-ranges.ts",
        old: "",
        new: "",
        delete: true,
        expect: "cannot resolve module",
    },
    Mutation {
        name: "barrel_extra_reexport",
        file: "cell-width/index.ts",
        old: "export * from './wide-ranges'",
        new: "export * from './wide-ranges'\nexport * from './missing'",
        delete: false,
        expect: "cannot resolve module",
    },
];

fn sha256_bytes(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    format!("{:x}", hasher.finalize())
}

fn sha256_file(path: &Path) -> Result<String, String> {
    fs::read(path)
        .map(|data| sha256_bytes(&data))
        .map_err(|error| format!("read {}: {error}", path.display()))
}

fn copy_dir_all(from: &Path, to: &Path) -> Result<(), String> {
    fs::create_dir_all(to).map_err(|error| format!("create {}: {error}", to.display()))?;
    let entries =
        fs::read_dir(from).map_err(|error| format!("read {}: {error}", from.display()))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("read dir entry: {error}"))?;
        let path = entry.path();
        let target = to.join(entry.file_name());
        if path.is_dir() {
            copy_dir_all(&path, &target)?;
        } else if path.is_file() {
            fs::copy(&path, &target)
                .map_err(|error| format!("copy {}: {error}", path.display()))?;
        }
    }
    Ok(())
}

fn run_process(
    command: &[String],
    envs: &[(&str, &str)],
) -> Result<(bool, String, String), String> {
    let mut process = Command::new(&command[0]);
    process.args(&command[1..]);
    for (key, value) in envs {
        process.env(key, value);
    }
    let output = process
        .output()
        .map_err(|error| format!("spawn {}: {error}", command.join(" ")))?;
    Ok((
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
    ))
}

fn temp_dir(prefix: &str) -> Result<PathBuf, String> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = Path::new("/tmp/opencode").join(format!("{prefix}-{}-{nanos}", process::id()));
    fs::create_dir_all(&dir).map_err(|error| format!("create {}: {error}", dir.display()))?;
    Ok(dir)
}

fn check_graph(source: &Path, generated_path: &Path) -> Result<Value, String> {
    let graph_path = generated_path
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .map(|root| root.join("results/graph.json"))
        .unwrap_or_else(|| PathBuf::from("results/graph.json"));
    let graph_path = if graph_path.is_file() {
        graph_path
    } else {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../results/graph.json")
    };
    let graph: Value = serde_json::from_str(
        &fs::read_to_string(&graph_path).map_err(|error| format!("read graph: {error}"))?,
    )
    .map_err(|error| format!("parse graph: {error}"))?;
    let digest = graph["digest_sha256"]
        .as_str()
        .ok_or_else(|| "graph missing digest_sha256".to_string())?
        .to_string();
    let mut without_digest = graph.clone();
    without_digest
        .as_object_mut()
        .ok_or_else(|| "graph is not an object".to_string())?
        .remove("digest_sha256");
    let computed = sha256_bytes(
        serde_json::to_string(&without_digest)
            .map_err(|error| format!("serialize graph: {error}"))?
            .as_bytes(),
    );
    if digest != computed {
        return Err("graph digest does not match graph content".into());
    }
    let files = graph["files"]
        .as_array()
        .ok_or_else(|| "graph missing files".to_string())?;
    for entry in files {
        let rel = entry["path"]
            .as_str()
            .ok_or_else(|| "graph file missing path".to_string())?;
        let actual = sha256_file(&source.join(rel))?;
        if entry["sha256"].as_str() != Some(actual.as_str()) {
            return Err(format!("source file changed since graph evidence: {rel}"));
        }
    }
    let edges = graph["edges"]
        .as_array()
        .ok_or_else(|| "graph missing edges".to_string())?;
    let mut kinds = serde_json::Map::new();
    for edge in edges {
        let kind = edge["kind"]
            .as_str()
            .ok_or_else(|| "edge missing kind".to_string())?;
        let count = kinds.get(kind).and_then(Value::as_u64).unwrap_or(0) + 1;
        kinds.insert(kind.to_string(), json!(count));
    }
    for required in ["import", "import-symbol", "reexport", "call", "reference"] {
        if kinds.get(required).and_then(Value::as_u64).unwrap_or(0) < 1 {
            return Err(format!("graph evidence lacks {required} edges"));
        }
    }
    let mut calls = BTreeSet::new();
    let mut refs = BTreeSet::new();
    for edge in edges {
        let kind = edge["kind"].as_str().unwrap_or("");
        let from = edge["from"].as_str().unwrap_or("");
        let via = edge["via"].as_str().unwrap_or("");
        let function = from.split('#').next_back().unwrap_or("");
        if kind == "call" {
            calls.insert((function.to_string(), via.to_string()));
        }
        if kind == "reference" && from.ends_with("cell-width.ts#cellWidth") {
            refs.insert((function.to_string(), via.to_string()));
        }
    }
    let expected_calls: BTreeSet<(String, String)> = [("chargedWidth", "cellWidth")]
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
    if calls != expected_calls {
        return Err(format!("call graph changed: {calls:?}"));
    }
    let expected_refs: BTreeSet<(String, String)> = [
        ("cellWidth", "FIRST_WIDE_POINT"),
        ("cellWidth", "WIDE_RANGES"),
        ("cellWidth", "ZERO_WIDTH_RANGES"),
    ]
    .iter()
    .map(|(a, b)| (a.to_string(), b.to_string()))
    .collect();
    if refs != expected_refs {
        return Err(format!("constant references changed: {refs:?}"));
    }
    let nodes = graph["nodes"]
        .as_array()
        .ok_or_else(|| "graph missing nodes".to_string())?;
    let mut first = None;
    let mut wide = Vec::new();
    let mut zero = Vec::new();
    for node in nodes {
        if node["kind"].as_str() != Some("constant") {
            continue;
        }
        match node["name"].as_str().unwrap_or("") {
            "FIRST_WIDE_POINT" => first = node["value"].as_u64().map(|v| v as u32),
            "WIDE_RANGES" => {
                wide = node["value"]
                    .as_array()
                    .map(|pairs| {
                        pairs
                            .iter()
                            .filter_map(|pair| {
                                Some((pair[0].as_u64()? as u32, pair[1].as_u64()? as u32))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
            }
            "ZERO_WIDTH_RANGES" => {
                zero = node["value"]
                    .as_array()
                    .map(|pairs| {
                        pairs
                            .iter()
                            .filter_map(|pair| {
                                Some((pair[0].as_u64()? as u32, pair[1].as_u64()? as u32))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
            }
            _ => {}
        }
    }
    let first = first.ok_or_else(|| "graph lacks FIRST_WIDE_POINT".to_string())?;
    if wide.is_empty() || zero.is_empty() {
        return Err("graph lacks width ranges".into());
    }
    let generated =
        fs::read_to_string(generated_path).map_err(|error| format!("read generated: {error}"))?;
    for (low, high) in wide.iter().chain(zero.iter()) {
        if !generated.contains(&format!("(0x{low:04x}, 0x{high:04x})")) {
            return Err(format!(
                "generated Rust lacks graph range ({low:#x}, {high:#x})"
            ));
        }
    }
    if !generated.contains(&format!("pub const FIRST_WIDE_POINT: u32 = 0x{first:04x};")) {
        return Err("generated Rust lacks graph FIRST_WIDE_POINT".into());
    }
    Ok(json!({
        "digest_sha256": digest,
        "files": files.len(),
        "nodes": nodes.len(),
        "edges": edges.len(),
        "edge_kinds": kinds,
        "parser": graph["parser"],
    }))
}

fn check_current_generation(
    generator: &Path,
    source: &Path,
    generated: &Path,
    graph: &Path,
) -> Result<Value, String> {
    let (ok, stdout, stderr) = run_process(
        &[
            generator.display().to_string(),
            "--check".into(),
            "--source".into(),
            source.display().to_string(),
            "--out".into(),
            generated.display().to_string(),
            "--graph-out".into(),
            graph.display().to_string(),
        ],
        &[],
    )?;
    if !ok {
        return Err(format!(
            "generated output is stale or generator refused:\n{stderr}"
        ));
    }
    let stdout = stdout.trim().to_string();
    Ok(json!({
        "returncode": 0,
        "stdout": stdout,
        "generated_sha256": sha256_file(generated)?,
        "graph_sha256": sha256_file(graph)?,
    }))
}

fn check_stale_guard(
    generator: &Path,
    source: &Path,
    generated: &Path,
    tmp: &Path,
) -> Result<Value, String> {
    let stale = tmp.join("stale.rs");
    let mut data = fs::read(generated).map_err(|error| format!("read generated: {error}"))?;
    data.extend_from_slice(b"\n// drift\n");
    fs::write(&stale, &data).map_err(|error| format!("write stale: {error}"))?;
    let graph_out = tmp.join("stale-graph.json");
    let (ok, _stdout, stderr) = run_process(
        &[
            generator.display().to_string(),
            "--check".into(),
            "--source".into(),
            source.display().to_string(),
            "--out".into(),
            stale.display().to_string(),
            "--graph-out".into(),
            graph_out.display().to_string(),
        ],
        &[],
    )?;
    if ok || !stderr.contains("stale") {
        return Err(format!("stale generation check did not refuse: {stderr}"));
    }
    if fs::read(&stale).map_err(|error| format!("read stale: {error}"))? != data {
        return Err("--check modified output".into());
    }
    if graph_out.exists() {
        return Err("--check wrote graph output".into());
    }
    Ok(json!({
        "returncode": 2,
        "stderr": stderr.trim(),
        "output_unchanged": true,
        "graph_written": false,
    }))
}

fn run_fail_closed(generator: &Path, source: &Path, tmp: &Path) -> Result<Vec<Value>, String> {
    let mut results = Vec::new();
    let fail_dir = tmp.join("mutations");
    fs::create_dir_all(&fail_dir).map_err(|error| format!("create mutations dir: {error}"))?;
    for spec in MUTATIONS {
        let copy = fail_dir.join(spec.name);
        copy_dir_all(source, &copy)?;
        let target = copy.join(spec.file);
        if spec.delete {
            fs::remove_file(&target)
                .map_err(|error| format!("delete {}: {error}", target.display()))?;
        } else {
            let original = fs::read_to_string(&target)
                .map_err(|error| format!("read {}: {error}", target.display()))?;
            if !original.contains(spec.old) {
                return Err(format!(
                    "mutation fixture text not found in {}: {:?}",
                    spec.file, spec.old
                ));
            }
            fs::write(&target, original.replacen(spec.old, spec.new, 1))
                .map_err(|error| format!("write {}: {error}", target.display()))?;
        }
        let out = fail_dir.join(format!("{}.rs", spec.name));
        let graph_out = fail_dir.join(format!("{}.graph.json", spec.name));
        let (ok, _stdout, stderr) = run_process(
            &[
                generator.display().to_string(),
                "--source".into(),
                copy.display().to_string(),
                "--out".into(),
                out.display().to_string(),
                "--graph-out".into(),
                graph_out.display().to_string(),
            ],
            &[],
        )?;
        if ok {
            return Err(format!("mutation {} was not refused", spec.name));
        }
        if out.exists() || graph_out.exists() {
            return Err(format!("mutation {} wrote an output", spec.name));
        }
        if !stderr.contains("layout-generate: refused:") {
            return Err(format!(
                "mutation {} refusal lacked diagnostic: {stderr}",
                spec.name
            ));
        }
        if !stderr.contains(spec.expect) {
            return Err(format!(
                "mutation {} refusal {:?} lacks {:?}",
                spec.name,
                stderr.trim(),
                spec.expect
            ));
        }
        results.push(json!({
            "name": spec.name,
            "file": spec.file,
            "returncode": 2,
            "stderr": stderr.trim(),
            "output_written": false,
        }));
    }
    Ok(results)
}

fn run_supported_changes(
    generator: &Path,
    source: &Path,
    tmp: &Path,
) -> Result<Vec<Value>, String> {
    let mut results = Vec::new();
    let pos_dir = tmp.join("positives");
    fs::create_dir_all(&pos_dir).map_err(|error| format!("create positives dir: {error}"))?;
    // 1. Reviewed data-table range update is parsed from the graph and emitted.
    let copy = pos_dir.join("data-update");
    copy_dir_all(source, &copy)?;
    let ranges = copy.join("cell-width/wide-ranges/wide-ranges.ts");
    let original = fs::read_to_string(&ranges).map_err(|error| format!("read ranges: {error}"))?;
    fs::write(
        &ranges,
        original.replacen("[0x1100, 0x115f]", "[0x1101, 0x115f]", 1),
    )
    .map_err(|error| format!("write ranges: {error}"))?;
    let out = pos_dir.join("data-update.rs");
    let graph_out = pos_dir.join("data-update.graph.json");
    let (ok, _stdout, stderr) = run_process(
        &[
            generator.display().to_string(),
            "--source".into(),
            copy.display().to_string(),
            "--out".into(),
            out.display().to_string(),
            "--graph-out".into(),
            graph_out.display().to_string(),
        ],
        &[],
    )?;
    if !ok {
        return Err(format!("supported range data update was refused: {stderr}"));
    }
    let rendered = fs::read_to_string(&out).map_err(|error| format!("read out: {error}"))?;
    if !rendered.contains("(0x1101, 0x115f)") {
        return Err("generated Rust did not carry updated range data".into());
    }
    results.push(json!({
        "name": "supported_range_data_update",
        "returncode": 0,
        "regenerated_value_present": true,
    }));
    // 2. Comment-only edit outside syntax shape is accepted.
    let copy = pos_dir.join("comment-update");
    copy_dir_all(source, &copy)?;
    let entry = copy.join("cell-width/cell-width.ts");
    let original = fs::read_to_string(&entry).map_err(|error| format!("read entry: {error}"))?;
    fs::write(&entry, format!("{original}\n// docs-only change\n"))
        .map_err(|error| format!("write entry: {error}"))?;
    let out = pos_dir.join("comment-update.rs");
    let graph_out = pos_dir.join("comment-update.graph.json");
    let (ok, _stdout, stderr) = run_process(
        &[
            generator.display().to_string(),
            "--source".into(),
            copy.display().to_string(),
            "--out".into(),
            out.display().to_string(),
            "--graph-out".into(),
            graph_out.display().to_string(),
        ],
        &[],
    )?;
    if !ok {
        return Err(format!("comment-only source change was refused: {stderr}"));
    }
    let rendered = fs::read_to_string(&out).map_err(|error| format!("read out: {error}"))?;
    if !rendered.contains("pub fn cell_width") {
        return Err("comment-only regeneration lost the candidate function".into());
    }
    results.push(json!({
        "name": "supported_comment_only_change",
        "returncode": 0,
        "regenerated_function_present": true,
    }));
    Ok(results)
}

fn run_rust_checks(manifest: &Path) -> Result<Value, String> {
    let target = env::var("CARGO_TARGET_DIR")
        .unwrap_or_else(|_| manifest.join("target").display().to_string());
    let commands = [
        vec![
            "cargo".to_string(),
            "test".into(),
            "--offline".into(),
            "--locked".into(),
            "--manifest-path".into(),
            manifest.join("Cargo.toml").display().to_string(),
        ],
        vec![
            "cargo".to_string(),
            "build".into(),
            "--release".into(),
            "--offline".into(),
            "--locked".into(),
            "--manifest-path".into(),
            manifest.join("Cargo.toml").display().to_string(),
        ],
    ];
    let mut results = Vec::new();
    for command in commands {
        let (ok, stdout, stderr) = run_process(&command, &[("CARGO_TARGET_DIR", &target)])?;
        if !ok {
            return Err(format!(
                "Rust check failed: {}\n{stdout}\n{stderr}",
                command.join(" ")
            ));
        }
        let summary: Vec<String> = (stdout + &stderr)
            .lines()
            .filter(|line| line.contains("test result:") || line.contains("Finished"))
            .map(|line| line.trim().to_string())
            .collect();
        results.push(json!({
            "command": format!("{} {}", command[0], command[1]),
            "returncode": 0,
            "summary": summary,
        }));
    }
    Ok(json!({
        "target_dir": target,
        "commands": results,
    }))
}

fn run() -> Result<(), String> {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let layout_dir = manifest
        .parent()
        .ok_or_else(|| "bad manifest dir".to_string())?;
    let mut source = PathBuf::from(DEFAULT_SOURCE);
    let mut output = layout_dir.join("results/generation.json");
    let mut skip_cargo = false;
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--source" => {
                source = PathBuf::from(args.next().ok_or_else(|| "missing --source".to_string())?);
            }
            "--output" => {
                output = PathBuf::from(args.next().ok_or_else(|| "missing --output".to_string())?);
            }
            "--skip-cargo" => skip_cargo = true,
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    let source = source
        .canonicalize()
        .map_err(|error| format!("resolve source {}: {error}", source.display()))?;
    if !source.is_dir() {
        return Err(format!(
            "source layout directory not found: {}",
            source.display()
        ));
    }
    let exe = env::current_exe().map_err(|error| format!("current_exe: {error}"))?;
    let generator = exe
        .parent()
        .ok_or_else(|| "binary has no parent".to_string())?
        .join("layout-generate");
    if !generator.is_file() {
        return Err(format!(
            "layout-generate not found next to {}; build all bins first",
            exe.display()
        ));
    }
    let generated = manifest.join("src/generated.rs");
    let graph = layout_dir.join("results/graph.json");
    let repo = source
        .ancestors()
        .nth(5)
        .ok_or_else(|| "source path is not under a repo".to_string())?;
    let (head_ok, head_out, _head_err) = run_process(
        &[
            "git".into(),
            "-C".into(),
            repo.display().to_string(),
            "rev-parse".into(),
            "HEAD".into(),
        ],
        &[],
    )?;
    let head = head_out.trim().to_string();
    if !head_ok || head != REVISION {
        return Err(format!(
            "upstream revision mismatch: {head:?} != {REVISION}"
        ));
    }
    let tmp = temp_dir("claude-bench-layout-verify")?;
    let result = (|| -> Result<(), String> {
        let graph_report = check_graph(&source, &generated)?;
        let current = check_current_generation(&generator, &source, &generated, &graph)?;
        let stale = check_stale_guard(&generator, &source, &generated, &tmp)?;
        let rust = if skip_cargo {
            json!({"skipped": true})
        } else {
            run_rust_checks(&manifest)?
        };
        let failures = run_fail_closed(&generator, &source, &tmp)?;
        let positives = run_supported_changes(&generator, &source, &tmp)?;
        let report = json!({
            "schema": "claude-bench-layout.generation.v1",
            "source": source.display().to_string(),
            "upstream_revision": head,
            "generated_sha256": sha256_file(&generated)?,
            "graph_sha256": sha256_file(&graph)?,
            "graph": graph_report,
            "current_generation": current,
            "stale_check": stale,
            "rust_checks": rust,
            "fail_closed": failures,
            "supported_changes": positives,
            "summary": {
                "fail_closed_cases": MUTATIONS.len(),
                "fail_closed_all_refused_without_output": true,
                "supported_cases": positives.len(),
                "rust_tests_passed": if skip_cargo { Value::Null } else { json!(true) },
            },
        });
        if let Some(parent) = output.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("create {}: {error}", parent.display()))?;
        }
        fs::write(
            &output,
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())? + "\n",
        )
        .map_err(|error| format!("write {}: {error}", output.display()))?;
        println!(
            "{}",
            serde_json::to_string_pretty(&report["summary"]).map_err(|e| e.to_string())?
        );
        Ok(())
    })();
    let _ = fs::remove_dir_all(&tmp);
    result
}

fn main() {
    if let Err(error) = run() {
        eprintln!("layout-verify: {error}");
        process::exit(2);
    }
}
