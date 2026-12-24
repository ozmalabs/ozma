use claude_bench_acquire_ownership::{
    classify_json, plan_from_json_bytes, plan_from_request_json_bytes, plan_from_values,
    PlanParams, CLASSIFICATION_SCHEMA, GRAPH_SCHEMA, MEASUREMENTS_SCHEMA, PLAN_REQUEST_SCHEMA,
    PRIMARY_CLASSES,
};
use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn ownership_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn run_binary(args: &[String], stdin: Option<&[u8]>) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_ownership"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn ownership binary");
    if let Some(bytes) = stdin {
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(bytes)
            .expect("write stdin");
    }
    child.wait_with_output().expect("wait for ownership")
}

fn args(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_string()).collect()
}

fn classify_value(value: &Value) -> Output {
    let bytes = serde_json::to_vec(value).expect("serialize graph");
    run_binary(&args(&["classify"]), Some(&bytes))
}

fn error_payload(output: &Output) -> Value {
    let payload: Value = serde_json::from_slice(&output.stderr).unwrap_or_else(|_| {
        panic!(
            "stderr was not JSON: {}",
            String::from_utf8_lossy(&output.stderr)
        )
    });
    assert_eq!(payload["ok"], false);
    payload
}

fn error_code(output: &Output) -> String {
    assert!(!output.status.success(), "expected rejection");
    assert_eq!(output.status.code(), Some(1));
    error_payload(output)["error"]["code"]
        .as_str()
        .expect("error code")
        .to_string()
}

fn base_graph() -> Value {
    json!({
        "schema": GRAPH_SCHEMA,
        "session": {
            "id": "synthetic",
            "host": "test-host",
            "turns": 650,
            "response_lines": 1000
        },
        "nodes": [
            {
                "id": "durable.log",
                "kind": "log",
                "owner": "host.session",
                "lifetime": "persistent",
                "mutability": "append_only",
                "visible_current": false,
                "credential": false,
                "pending_side_effect": false,
                "evictable": false
            },
            {
                "id": "derived.view",
                "kind": "view",
                "owner": "host.session",
                "lifetime": "turn",
                "mutability": "immutable",
                "visible_current": false,
                "credential": false,
                "pending_side_effect": false,
                "evictable": true,
                "reconstructible_from": ["durable.log"]
            }
        ],
        "alias_edges": []
    })
}

fn node(id: &str, owner: &str, lifetime: &str, mutability: &str) -> Value {
    json!({
        "id": id,
        "kind": "test_node",
        "owner": owner,
        "lifetime": lifetime,
        "mutability": mutability,
        "visible_current": false,
        "credential": false,
        "pending_side_effect": false,
        "evictable": false,
        "reconstructible_from": []
    })
}

fn read_real_graph_and_measurements() -> (Value, Value) {
    let dir = ownership_dir();
    let graph: Value =
        serde_json::from_slice(&fs::read(dir.join("graph.json")).expect("graph.json"))
            .expect("parse graph.json");
    let measurements: Value = serde_json::from_slice(
        &fs::read(dir.join("measurements.json")).expect("measurements.json"),
    )
    .expect("parse measurements.json");
    (graph, measurements)
}

fn run_real_plan(sessions: u64, budget: u64) -> Output {
    let dir = ownership_dir();
    run_binary(
        &[
            "plan".to_string(),
            "--graph".to_string(),
            dir.join("graph.json").display().to_string(),
            "--measurements".to_string(),
            dir.join("measurements.json").display().to_string(),
            "--sessions".to_string(),
            sessions.to_string(),
            "--budget-bytes".to_string(),
            budget.to_string(),
        ],
        None,
    )
}

struct TempJson {
    path: PathBuf,
}

impl TempJson {
    fn new(label: &str, value: &Value) -> Self {
        let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "ownership-{label}-{}-{counter}.json",
            std::process::id()
        ));
        fs::write(
            &path,
            serde_json::to_vec(value).expect("serialize temp json"),
        )
        .expect("write temp json");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempJson {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[test]
fn representative_graph_classifies_all_six_classes_and_turn_shape() {
    let dir = ownership_dir();
    let output = run_binary(
        &args(&[
            "classify",
            "--graph",
            &dir.join("graph.json").display().to_string(),
        ]),
        None,
    );
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).expect("classification JSON");
    assert_eq!(report["schema"], CLASSIFICATION_SCHEMA);
    assert_eq!(report["session"]["turns"], 650);
    assert_eq!(report["session"]["response_lines"], 1000);
    assert_eq!(report["summary"]["validation"], "passed");
    assert_eq!(report["summary"]["total_nodes"], 22);
    let counts = &report["summary"]["class_counts"];
    for class in PRIMARY_CLASSES {
        assert!(
            counts[class].as_u64().unwrap_or(0) > 0,
            "expected representative graph to contain class {class}"
        );
    }
    assert_eq!(counts["durable"], 3);
    assert_eq!(counts["visible"], 2);
    assert_eq!(counts["shared"], 5);
    assert_eq!(counts["reconstructible"], 7);
    assert_eq!(counts["private"], 2);
    assert_eq!(counts["resident"], 3);

    let (graph, measurements) = read_real_graph_and_measurements();
    assert_eq!(report["graph_sha256"], measurements["graph_sha256"]);
    assert_eq!(
        report["graph_sha256"],
        claude_bench_acquire_ownership::canonical_digest(&graph).unwrap()
    );

    let nodes = report["nodes"].as_array().expect("nodes");
    for node in nodes {
        let class = node["class"].as_str().expect("class");
        assert!(PRIMARY_CLASSES.contains(&class));
        assert_eq!(node["private"], !node["shared"].as_bool().unwrap());
    }
    let by_id: std::collections::BTreeMap<&str, &Value> = nodes
        .iter()
        .map(|node| (node["id"].as_str().unwrap(), node))
        .collect();
    assert_eq!(by_id["pending.tool_operation"]["class"], "resident");
    assert_eq!(by_id["pending.tool_operation"]["protected"], true);
    assert_eq!(by_id["pending.tool_operation"]["pending_side_effect"], true);
    assert_eq!(by_id["session.credential_token"]["credential"], true);
    assert_eq!(by_id["session.credential_token"]["protected"], true);
    assert_eq!(by_id["session.credential_token"]["class"], "resident");
    assert_eq!(by_id["cache.prefix.rendered"]["class"], "shared");
    assert_eq!(by_id["cache.prefix.tokenized"]["shared"], true);
    assert_eq!(by_id["turn.working_buffer"]["class"], "private");
    assert_eq!(
        by_id["context.tokenized_prompt"]["class"],
        "reconstructible"
    );
    assert_eq!(by_id["session.transcript.messages"]["evictable"], false);

    let validate = run_binary(
        &args(&[
            "validate",
            "--graph",
            &dir.join("graph.json").display().to_string(),
        ]),
        None,
    );
    assert!(validate.status.success());
    let summary: Value = serde_json::from_slice(&validate.stdout).expect("validate JSON");
    assert_eq!(summary["ok"], true);
    assert_eq!(summary["schema"], CLASSIFICATION_SCHEMA);
}

#[test]
fn rejects_unknown_schema_unknown_fields_and_ambiguous_ownership() {
    let mut graph = base_graph();
    graph["schema"] = json!("ozma.claude_bench.acquire.ownership.graph/999");
    assert_eq!(error_code(&classify_value(&graph)), "unknown_schema");

    let mut graph = base_graph();
    graph["unexpected"] = json!(true);
    assert_eq!(error_code(&classify_value(&graph)), "unknown_field");

    let mut graph = base_graph();
    graph["nodes"][0]["unexpected"] = json!(1);
    assert_eq!(error_code(&classify_value(&graph)), "unknown_field");

    let mut graph = base_graph();
    graph["nodes"][0]["owner"] = json!("");
    assert_eq!(error_code(&classify_value(&graph)), "ambiguous_ownership");

    let mut graph = base_graph();
    graph["nodes"][0]["owner"] = json!("ambiguous");
    assert_eq!(error_code(&classify_value(&graph)), "ambiguous_ownership");

    let mut graph = base_graph();
    graph["nodes"][0]["owner"] = Value::Null;
    let output = classify_value(&graph);
    assert_eq!(error_code(&output), "ambiguous_ownership");

    let mut graph = base_graph();
    let mut second = node("alias.node", "host.other", "session", "immutable");
    second["owner"] = json!("host.other");
    graph["nodes"].as_array_mut().unwrap().push(second);
    graph["alias_edges"] = json!([{"from": "durable.log", "to": "alias.node"}]);
    // Alias owner mismatch is an ownership ambiguity before shared mutation checks.
    assert_eq!(error_code(&classify_value(&graph)), "ambiguous_ownership");

    let mut graph = base_graph();
    graph["nodes"][0].as_object_mut().unwrap().remove("owner");
    assert_eq!(error_code(&classify_value(&graph)), "ambiguous_ownership");
}

#[test]
fn rejects_reconstructibility_cycles_and_unknown_references() {
    let mut graph = base_graph();
    graph["nodes"] = json!([
        {
            "id": "a", "kind": "derived", "owner": "host", "lifetime": "turn",
            "mutability": "immutable", "visible_current": false, "credential": false,
            "pending_side_effect": false, "evictable": true, "reconstructible_from": ["b"]
        },
        {
            "id": "b", "kind": "derived", "owner": "host", "lifetime": "turn",
            "mutability": "immutable", "visible_current": false, "credential": false,
            "pending_side_effect": false, "evictable": true, "reconstructible_from": ["a"]
        }
    ]);
    graph["alias_edges"] = json!([]);
    assert_eq!(
        error_code(&classify_value(&graph)),
        "reconstructibility_cycle"
    );

    let mut graph = base_graph();
    graph["nodes"][1]["reconstructible_from"] = json!(["derived.view"]);
    assert_eq!(
        error_code(&classify_value(&graph)),
        "reconstructibility_cycle"
    );

    let mut graph = base_graph();
    graph["nodes"][1]["reconstructible_from"] = json!(["missing.node"]);
    assert_eq!(
        error_code(&classify_value(&graph)),
        "unknown_node_reference"
    );

    let mut graph = base_graph();
    graph["alias_edges"] = json!([{"from": "durable.log", "to": "missing.node"}]);
    assert_eq!(
        error_code(&classify_value(&graph)),
        "unknown_node_reference"
    );
}

#[test]
fn rejects_mutations_reaching_shared_nodes() {
    let mut graph = base_graph();
    graph["nodes"][0]["mutability"] = json!("mutable");
    graph["nodes"].as_array_mut().unwrap().push(node(
        "shared.buffer",
        "host.session",
        "session",
        "immutable",
    ));
    graph["alias_edges"] = json!([{"from": "durable.log", "to": "shared.buffer"}]);
    assert_eq!(
        error_code(&classify_value(&graph)),
        "mutation_reaches_shared"
    );

    let mut graph = base_graph();
    graph["nodes"][0]["lifetime"] = json!("process");
    graph["nodes"][0]["mutability"] = json!("mutable");
    assert_eq!(
        error_code(&classify_value(&graph)),
        "mutation_reaches_shared"
    );

    let mut graph = base_graph();
    graph["nodes"][0]["lifetime"] = json!("process");
    graph["nodes"][0]["mutability"] = json!("append_only");
    assert_eq!(
        error_code(&classify_value(&graph)),
        "mutation_reaches_shared"
    );

    // Immutable aliasing is the valid shared case.
    let mut graph = base_graph();
    graph["nodes"][0]["mutability"] = json!("immutable");
    graph["nodes"].as_array_mut().unwrap().push(node(
        "shared.buffer",
        "host.session",
        "session",
        "immutable",
    ));
    graph["alias_edges"] = json!([{"from": "durable.log", "to": "shared.buffer"}]);
    let output = classify_value(&graph);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let shared = report["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == "shared.buffer")
        .unwrap();
    assert_eq!(shared["class"], "shared");
    assert_eq!(shared["shared"], true);
    assert_eq!(shared["private"], false);
}

#[test]
fn rejects_pending_side_effects_marked_evictable() {
    let mut graph = base_graph();
    graph["nodes"][1]["pending_side_effect"] = json!(true);
    graph["nodes"][1]["evictable"] = json!(true);
    assert_eq!(
        error_code(&classify_value(&graph)),
        "pending_side_effect_evictable"
    );

    graph["nodes"][1]["evictable"] = json!(false);
    graph["nodes"][1]["lifetime"] = json!("operation");
    let output = classify_value(&graph);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let pending = report["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == "derived.view")
        .unwrap();
    assert_eq!(pending["class"], "resident");
    assert_eq!(pending["protected"], true);
    assert_eq!(pending["evictable"], false);
}

#[test]
fn plans_for_one_four_and_eight_sessions_and_budgets() {
    let budgets = [(1u64, 250_000_000u64), (4, 500_000_000), (8, 900_000_000)];
    for (sessions, budget) in budgets {
        let generous = run_real_plan(sessions, u64::MAX / 4);
        assert!(
            generous.status.success(),
            "sessions={sessions}: {}",
            String::from_utf8_lossy(&generous.stderr)
        );
        let generous_report: Value = serde_json::from_slice(&generous.stdout).unwrap();
        let baseline_resident = generous_report["baseline"]["resident_bytes_total"]
            .as_u64()
            .unwrap();
        assert!(baseline_resident > budget);
        assert!(
            generous_report["plan"]["resident_bytes_total"]
                .as_u64()
                .unwrap()
                <= baseline_resident
        );
        assert_eq!(generous_report["plan"]["latency_ms_per_session"], 0.0);
        assert_eq!(
            generous_report["constraints"]["resident_budget_respected"],
            true
        );
        assert_eq!(
            generous_report["constraints"]["protected_nodes_never_recomputed"],
            true
        );
        assert_eq!(
            generous_report["constraints"]["session_credentials_kept_resident"],
            true
        );
        assert_eq!(
            generous_report["constraints"]["pending_side_effects_kept_resident"],
            true
        );
        if sessions == 1 {
            assert_eq!(
                generous_report["plan"]["resident_bytes_total"],
                baseline_resident
            );
        } else {
            assert_eq!(
                generous_report["summary"]["representation_counts"]["shared"],
                5
            );
            assert!(
                generous_report["savings"]["resident_bytes_saved"]
                    .as_u64()
                    .unwrap()
                    > 0
            );
        }

        let output = run_real_plan(sessions, budget);
        assert!(
            output.status.success(),
            "sessions={sessions} budget={budget}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["ok"], true);
        assert_eq!(report["sessions"], sessions);
        assert_eq!(report["budget_bytes"], budget);
        let planned = report["plan"]["resident_bytes_total"].as_u64().unwrap();
        assert!(planned <= budget, "{planned} > {budget}");
        assert_eq!(planned, report["plan"]["pss_bytes_total"].as_u64().unwrap());
        assert!(report["plan"]["latency_ms_per_session"].as_f64().unwrap() > 0.0);
        assert_eq!(
            report["constraints"]["protected_nodes_never_recomputed"],
            true
        );
        assert_eq!(
            report["constraints"]["durable_and_visible_content_preserved"],
            true
        );
        assert_eq!(
            report["constraints"]["session_credentials_kept_resident"],
            true
        );
        assert_eq!(
            report["constraints"]["pending_side_effects_kept_resident"],
            true
        );
        assert_eq!(report["constraints"]["resident_budget_respected"], true);
        assert!(
            report["summary"]["representation_counts"]["recompute"]
                .as_u64()
                .unwrap_or(0)
                > 0
        );

        let mut recomputed = Vec::new();
        for node in report["nodes"].as_array().unwrap() {
            let representation = node["representation"].as_str().unwrap();
            let protected = node["protected"].as_bool().unwrap();
            if representation == "recompute" {
                assert!(!protected, "protected node recomputed: {}", node["id"]);
                assert_eq!(node["class"], "reconstructible");
                assert_eq!(node["reconstructible"], true);
                recomputed.push(node["id"].as_str().unwrap().to_string());
            }
            if node["id"] == "session.credential_token" || node["id"] == "pending.tool_operation" {
                assert_eq!(representation, "resident");
            }
        }
        assert!(!recomputed.is_empty());

        let repeat = run_real_plan(sessions, budget);
        assert_eq!(output.stdout, repeat.stdout, "plan must be deterministic");
    }
}

#[test]
fn rejects_infeasible_budgets_and_enforces_pss_budget() {
    for (sessions, budget) in [(1u64, 100_000_000u64), (4, 100_000_000), (8, 100_000_000)] {
        let output = run_real_plan(sessions, budget);
        assert_eq!(error_code(&output), "infeasible_budget");
        let payload = error_payload(&output);
        let details = &payload["error"]["details"];
        assert_eq!(details["sessions"], sessions);
        assert_eq!(details["budget_bytes"], budget);
        assert!(details["best_plan_resident_bytes_total"].as_u64().unwrap() > budget);
        let blocking = payload["error"]["nodes"].as_array().unwrap();
        assert!(blocking
            .iter()
            .any(|node| node == "session.credential_token"));
        assert!(blocking.iter().any(|node| node == "pending.tool_operation"));
        assert!(blocking
            .iter()
            .any(|node| node == "terminal.viewport.current"));
    }

    let dir = ownership_dir();
    let output = run_binary(
        &[
            "plan".to_string(),
            "--graph".to_string(),
            dir.join("graph.json").display().to_string(),
            "--measurements".to_string(),
            dir.join("measurements.json").display().to_string(),
            "--sessions".to_string(),
            "1".to_string(),
            "--budget-bytes".to_string(),
            "1000000000".to_string(),
            "--pss-budget-bytes".to_string(),
            "250000000".to_string(),
        ],
        None,
    );
    assert!(output.status.success());
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(report["plan"]["pss_bytes_total"].as_u64().unwrap() <= 250_000_000);
    assert_eq!(report["constraints"]["pss_budget_respected"], true);

    let output = run_binary(
        &[
            "plan".to_string(),
            "--graph".to_string(),
            dir.join("graph.json").display().to_string(),
            "--measurements".to_string(),
            dir.join("measurements.json").display().to_string(),
            "--sessions".to_string(),
            "1".to_string(),
            "--budget-bytes".to_string(),
            "1000000000".to_string(),
            "--pss-budget-bytes".to_string(),
            "100000000".to_string(),
        ],
        None,
    );
    assert_eq!(error_code(&output), "infeasible_budget");
}

#[test]
fn rejects_stale_measurements_and_unsafe_representations() {
    let (graph, measurements) = read_real_graph_and_measurements();

    let mut stale_hash = measurements.clone();
    stale_hash["graph_sha256"] = json!("0".repeat(64));
    let error = plan_from_values(
        &graph,
        &stale_hash,
        PlanParams {
            sessions: 1,
            budget_bytes: 300_000_000,
            pss_budget_bytes: None,
        },
    )
    .unwrap_err();
    assert_eq!(error.code, "stale_measurements");

    let mut stale_turn = measurements.clone();
    stale_turn["measured_turn"] = json!(649);
    let error = plan_from_values(
        &graph,
        &stale_turn,
        PlanParams {
            sessions: 1,
            budget_bytes: 300_000_000,
            pss_budget_bytes: None,
        },
    )
    .unwrap_err();
    assert_eq!(error.code, "stale_measurements");

    let mut stale_flag = measurements.clone();
    stale_flag["stale"] = json!(true);
    let error = plan_from_values(
        &graph,
        &stale_flag,
        PlanParams {
            sessions: 1,
            budget_bytes: 300_000_000,
            pss_budget_bytes: None,
        },
    )
    .unwrap_err();
    assert_eq!(error.code, "stale_measurements");

    let mut missing_node = measurements.clone();
    missing_node["nodes"].as_array_mut().unwrap().pop();
    let error = plan_from_values(
        &graph,
        &missing_node,
        PlanParams {
            sessions: 1,
            budget_bytes: 300_000_000,
            pss_budget_bytes: None,
        },
    )
    .unwrap_err();
    assert_eq!(error.code, "stale_measurements");

    let mut extra_node = measurements.clone();
    let mut extra = extra_node["nodes"][0].clone();
    extra["id"] = json!("extra.node");
    extra_node["nodes"].as_array_mut().unwrap().push(extra);
    let error = plan_from_values(
        &graph,
        &extra_node,
        PlanParams {
            sessions: 1,
            budget_bytes: 300_000_000,
            pss_budget_bytes: None,
        },
    )
    .unwrap_err();
    assert_eq!(error.code, "stale_measurements");

    let mut duplicate_node = measurements.clone();
    let duplicate = duplicate_node["nodes"][0].clone();
    duplicate_node["nodes"]
        .as_array_mut()
        .unwrap()
        .push(duplicate);
    let error = plan_from_values(
        &graph,
        &duplicate_node,
        PlanParams {
            sessions: 1,
            budget_bytes: 300_000_000,
            pss_budget_bytes: None,
        },
    )
    .unwrap_err();
    assert_eq!(error.code, "invalid_measurements");

    let mut unknown_measurement_schema = measurements.clone();
    unknown_measurement_schema["schema"] = json!("unknown/measurements");
    let error = plan_from_values(
        &graph,
        &unknown_measurement_schema,
        PlanParams {
            sessions: 1,
            budget_bytes: 300_000_000,
            pss_budget_bytes: None,
        },
    )
    .unwrap_err();
    assert_eq!(error.code, "unknown_schema");

    let mut credential_alternative = measurements.clone();
    let credential_measurement = credential_alternative["nodes"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|node| node["id"] == "session.credential_token")
        .unwrap();
    credential_measurement["alternatives"] = json!([{
        "kind": "compressed",
        "resident_bytes": 1,
        "pss_bytes": 1,
        "latency_ms": 1.0
    }]);
    let error = plan_from_values(
        &graph,
        &credential_alternative,
        PlanParams {
            sessions: 1,
            budget_bytes: 300_000_000,
            pss_budget_bytes: None,
        },
    )
    .unwrap_err();
    assert_eq!(error.code, "unsafe_representation");

    let mut unsafe_shared = measurements.clone();
    let private_measurement = unsafe_shared["nodes"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|node| node["id"] == "turn.working_buffer")
        .unwrap();
    private_measurement["alternatives"] = json!([{
        "kind": "shared",
        "resident_bytes": 10,
        "pss_bytes": 10,
        "latency_ms": 1.0
    }]);
    let error = plan_from_values(
        &graph,
        &unsafe_shared,
        PlanParams {
            sessions: 1,
            budget_bytes: 300_000_000,
            pss_budget_bytes: None,
        },
    )
    .unwrap_err();
    assert_eq!(error.code, "unsafe_representation");

    // A changed graph with the old measurement digest is stale.
    let mut changed_graph = graph.clone();
    changed_graph["session"]["turns"] = json!(651);
    let mut renamed = measurements.clone();
    renamed["measured_turn"] = json!(651);
    let error = plan_from_values(
        &changed_graph,
        &renamed,
        PlanParams {
            sessions: 1,
            budget_bytes: 300_000_000,
            pss_budget_bytes: None,
        },
    )
    .unwrap_err();
    assert_eq!(error.code, "stale_measurements");

    // Combined plan_request works and rejects stale data over the CLI too.
    let request = json!({
        "schema": PLAN_REQUEST_SCHEMA,
        "sessions": 1,
        "budget_bytes": 300_000_000,
        "graph": graph,
        "measurements": stale_hash
    });
    let request_bytes = serde_json::to_vec(&request).unwrap();
    let error = plan_from_request_json_bytes(&request_bytes).unwrap_err();
    assert_eq!(error.code, "stale_measurements");

    let temp = TempJson::new("request", &request);
    let output = run_binary(
        &args(&["plan", "--request", &temp.path().display().to_string()]),
        None,
    );
    assert_eq!(error_code(&output), "stale_measurements");

    let valid_request = json!({
        "schema": PLAN_REQUEST_SCHEMA,
        "sessions": 4,
        "budget_bytes": 500_000_000,
        "graph": graph,
        "measurements": measurements
    });
    let temp = TempJson::new("valid-request", &valid_request);
    let output = run_binary(
        &args(&["plan", "--request", &temp.path().display().to_string()]),
        None,
    );
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["sessions"], 4);
    assert_eq!(
        report["constraints"]["protected_nodes_never_recomputed"],
        true
    );
}

#[test]
fn library_rejects_directly_and_usage_errors_exit_two() {
    let output = run_binary(&args(&["--help"]), None);
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("ownership validate"));

    let output = run_binary(&args(&["unknown-command"]), None);
    assert_eq!(output.status.code(), Some(2));

    let output = run_binary(&args(&["plan", "--graph", "missing"]), None);
    assert_eq!(output.status.code(), Some(2));

    let output = run_binary(
        &args(&[
            "plan",
            "--graph",
            "g",
            "--measurements",
            "m",
            "--sessions",
            "1",
        ]),
        None,
    );
    assert_eq!(output.status.code(), Some(2));

    let graph = base_graph();
    let bytes = serde_json::to_vec(&graph).unwrap();
    let report = classify_json(&bytes).expect("classify library");
    assert_eq!(report.schema, CLASSIFICATION_SCHEMA);
    let digest = claude_bench_acquire_ownership::canonical_digest(&graph).unwrap();
    let measurements = json!({
        "schema": MEASUREMENTS_SCHEMA,
        "graph_sha256": digest,
        "measured_turn": 650,
        "stale": false,
        "nodes": [
            {
                "id": "durable.log", "resident_bytes": 1000, "pss_bytes": 900,
                "latency_ms": 10.0, "alternatives": []
            },
            {
                "id": "derived.view", "resident_bytes": 2000, "pss_bytes": 1800,
                "latency_ms": 25.0, "alternatives": []
            }
        ]
    });
    let graph_bytes = serde_json::to_vec(&graph).unwrap();
    let measurement_bytes = serde_json::to_vec(&measurements).unwrap();
    let plan = plan_from_json_bytes(
        &graph_bytes,
        &measurement_bytes,
        PlanParams {
            sessions: 1,
            budget_bytes: 1001,
            pss_budget_bytes: None,
        },
    )
    .expect("plan library");
    assert!(plan.plan.resident_bytes_total <= 1001);
    let recomputed: Vec<&str> = plan
        .nodes
        .iter()
        .filter(|node| node.representation == "recompute")
        .map(|node| node.id.as_str())
        .collect();
    assert_eq!(recomputed, vec!["derived.view"]);
    assert_eq!(plan.plan.resident_bytes_total, 1000);
}
