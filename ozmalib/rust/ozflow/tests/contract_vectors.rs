use async_trait::async_trait;
use ozflow::{
    common_node_registry, validate_workflow, EventBus, Host, InMemoryEventBus, InMemoryStore,
    NodeType, Store, Workflow, WorkflowExecutor,
};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Debug, Deserialize)]
struct ContractVector {
    name: String,
    #[allow(dead_code)]
    description: String,
    workflow: Workflow,
    #[serde(default)]
    event: Value,
    #[serde(default)]
    initial_items: Vec<Value>,
    expect: VectorExpect,
}

#[derive(Debug, Deserialize)]
struct VectorExpect {
    #[serde(default)]
    validation_error_code: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    error_contains: Option<String>,
    #[serde(default)]
    nodes: Vec<NodeExpect>,
}

#[derive(Debug, Deserialize)]
struct NodeExpect {
    node_id: String,
    status: String,
    #[serde(default)]
    truncated: Option<bool>,
    #[serde(default)]
    output_items_contains: Vec<Value>,
    #[serde(default)]
    error_contains: Option<String>,
}

struct ContractTestHost {
    store: Arc<InMemoryStore>,
    events: Arc<InMemoryEventBus>,
}

impl ContractTestHost {
    fn new() -> Self {
        Self {
            store: Arc::new(InMemoryStore::new()),
            events: Arc::new(InMemoryEventBus::new()),
        }
    }
}

#[async_trait]
impl Host for ContractTestHost {
    fn name(&self) -> &str {
        "contract-test-host"
    }

    fn node_types(&self) -> HashMap<String, Arc<dyn NodeType>> {
        common_node_registry()
    }

    fn store(&self) -> Arc<dyn Store> {
        self.store.clone()
    }

    fn events(&self) -> Arc<dyn EventBus> {
        self.events.clone()
    }
}

fn value_contains_subset(actual: &Value, expected_subset: &Value) -> bool {
    match (actual, expected_subset) {
        (Value::Object(a), Value::Object(e)) => e.iter().all(|(k, ev)| {
            a.get(k)
                .map(|av| value_contains_subset(av, ev))
                .unwrap_or(false)
        }),
        (a, e) => a == e,
    }
}

fn contract_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("contract")
}

async fn run_vector(path: &PathBuf) {
    let raw = fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    let vec: ContractVector = serde_json::from_str(&raw)
        .unwrap_or_else(|e| panic!("failed to parse {}: {e}", path.display()));

    let host = Arc::new(ContractTestHost::new());
    let registry = host.node_types();

    if let Some(expected_code) = &vec.expect.validation_error_code {
        let err = validate_workflow(&vec.workflow, &registry).expect_err(&format!(
            "[{}] expected validation error '{expected_code}', but validation succeeded",
            vec.name
        ));
        assert_eq!(
            err.code(),
            expected_code,
            "[{}] unexpected validation error code: {err}",
            vec.name
        );
        return;
    }

    let executor = WorkflowExecutor::new(host);
    let record = executor
        .execute(&vec.workflow, vec.event.clone(), vec.initial_items.clone())
        .await
        .unwrap_or_else(|e| panic!("[{}] execution returned Err: {e}", vec.name));

    if let Some(expected_status) = &vec.expect.status {
        let actual_status = serde_json::to_value(record.status)
            .unwrap()
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(
            &actual_status, expected_status,
            "[{}] status mismatch (error={:?})",
            vec.name, record.error
        );
    }

    if let Some(needle) = &vec.expect.error_contains {
        let err_str = record.error.as_deref().unwrap_or("");
        assert!(
            err_str.contains(needle),
            "[{}] expected error containing '{needle}', got '{err_str}'",
            vec.name
        );
    }

    for node_exp in &vec.expect.nodes {
        let node_rec = record
            .nodes
            .iter()
            .find(|n| n.node_id == node_exp.node_id)
            .unwrap_or_else(|| {
                panic!(
                    "[{}] missing node record for '{}'",
                    vec.name, node_exp.node_id
                )
            });

        let actual_node_status = serde_json::to_value(node_rec.status)
            .unwrap()
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(
            actual_node_status, node_exp.status,
            "[{}] node '{}' status mismatch",
            vec.name, node_exp.node_id
        );

        if let Some(expected_trunc) = node_exp.truncated {
            assert_eq!(
                node_rec.truncated, expected_trunc,
                "[{}] node '{}' truncated flag mismatch",
                vec.name, node_exp.node_id
            );
            if expected_trunc {
                let serialized_len = serde_json::to_vec(&node_rec.output_items).unwrap().len();
                assert!(
                    serialized_len <= ozflow::model::MAX_NODE_OUTPUT_BYTES,
                    "[{}] truncated output still exceeds 64KB: {serialized_len}",
                    vec.name
                );
            }
        }

        if let Some(needle) = &node_exp.error_contains {
            let err_str = node_rec.error.as_deref().unwrap_or("");
            assert!(
                err_str.contains(needle),
                "[{}] node '{}' expected error containing '{needle}', got '{err_str}'",
                vec.name,
                node_exp.node_id
            );
        }

        for expected_item in &node_exp.output_items_contains {
            assert!(
                node_rec
                    .output_items
                    .iter()
                    .any(|actual| value_contains_subset(actual, expected_item)),
                "[{}] node '{}' output_items {:?} did not contain subset {:?}",
                vec.name,
                node_exp.node_id,
                node_rec.output_items,
                expected_item
            );
        }
    }
}

#[tokio::test]
async fn all_contract_vectors_pass() {
    let dir = contract_dir();
    let mut paths: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("failed to read contract dir {}: {e}", dir.display()))
        .filter_map(|e| e.ok().map(|ent| ent.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("json"))
        .collect();
    paths.sort();

    assert!(
        paths.len() >= 9,
        "expected at least 9 contract vectors, found {}",
        paths.len()
    );

    for path in &paths {
        run_vector(path).await;
    }
}
