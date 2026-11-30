use crate::error::{OzflowError, Result};
use crate::model::Workflow;
use crate::node::NodeType;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::sync::Arc;

/// Well-known optional peer node types that may be absent from the registry
/// when the peer product is not installed (R6).
pub const PEER_NODE_TYPES: &[&str] = &["peer.ozma", "peer.ozagia"];

/// Built-in trigger type names.
pub const BUILTIN_TRIGGER_TYPES: &[&str] = &["webhook", "schedule", "manual"];

/// Result of validating a workflow DAG.
#[derive(Debug, Clone)]
pub struct ValidatedWorkflow {
    pub trigger_node_id: String,
    /// Node IDs in deterministic topological execution order.
    pub topo_order: Vec<String>,
}

fn is_trigger_node(node_type_name: &str, registry: &HashMap<String, Arc<dyn NodeType>>) -> bool {
    if let Some(nt) = registry.get(node_type_name) {
        nt.is_trigger()
    } else {
        BUILTIN_TRIGGER_TYPES.contains(&node_type_name)
    }
}

/// Validate workflow structure, trigger count, node schemas, and DAG acyclicity.
pub fn validate_workflow(
    workflow: &Workflow,
    registry: &HashMap<String, Arc<dyn NodeType>>,
) -> Result<ValidatedWorkflow> {
    if workflow.id.trim().is_empty() {
        return Err(OzflowError::Validation(
            "workflow id must not be empty".to_string(),
        ));
    }
    if workflow.name.trim().is_empty() {
        return Err(OzflowError::Validation(
            "workflow name must not be empty".to_string(),
        ));
    }

    // Index nodes and check for duplicates.
    let mut node_index: HashMap<&str, usize> = HashMap::with_capacity(workflow.nodes.len());
    for (idx, node) in workflow.nodes.iter().enumerate() {
        if node.id.trim().is_empty() {
            return Err(OzflowError::Validation(
                "node id must not be empty".to_string(),
            ));
        }
        if node_index.insert(node.id.as_str(), idx).is_some() {
            return Err(OzflowError::Validation(format!(
                "duplicate node id '{}'",
                node.id
            )));
        }
    }

    // Single trigger enforcement and per-type schema validation.
    let mut trigger_ids = Vec::new();
    for node in &workflow.nodes {
        if is_trigger_node(&node.node_type, registry) {
            trigger_ids.push(node.id.clone());
        }
        if let Some(nt) = registry.get(&node.node_type) {
            nt.params_schema().validate(&node.id, &node.params)?;
        } else if !PEER_NODE_TYPES.contains(&node.node_type.as_str()) {
            return Err(OzflowError::UnknownNodeType(node.node_type.clone()));
        }
    }

    if trigger_ids.len() != 1 {
        return Err(OzflowError::TriggerCount {
            found: trigger_ids.len(),
        });
    }
    let trigger_node_id = trigger_ids.into_iter().next().unwrap();

    // Validate edges and build adjacency for Kahn's algorithm.
    let n = workflow.nodes.len();
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut in_degree: Vec<usize> = vec![0; n];

    for edge in &workflow.edges {
        let &from_idx = node_index.get(edge.from.as_str()).ok_or_else(|| {
            OzflowError::Validation(format!(
                "edge references unknown source node '{}'",
                edge.from
            ))
        })?;
        let &to_idx = node_index.get(edge.to.as_str()).ok_or_else(|| {
            OzflowError::Validation(format!(
                "edge references unknown target node '{}'",
                edge.to
            ))
        })?;
        if from_idx == to_idx {
            return Err(OzflowError::CycleDetected(format!(
                "self-loop on node '{}'",
                edge.from
            )));
        }
        adj[from_idx].push(to_idx);
        in_degree[to_idx] += 1;
    }

    // Kahn's topological sort with deterministic tie-breaking by original node order.
    let mut heap: BinaryHeap<Reverse<usize>> = BinaryHeap::new();
    for (idx, &deg) in in_degree.iter().enumerate() {
        if deg == 0 {
            heap.push(Reverse(idx));
        }
    }

    let mut topo_order = Vec::with_capacity(n);
    while let Some(Reverse(u)) = heap.pop() {
        topo_order.push(workflow.nodes[u].id.clone());
        for &v in &adj[u] {
            in_degree[v] -= 1;
            if in_degree[v] == 0 {
                heap.push(Reverse(v));
            }
        }
    }

    if topo_order.len() != n {
        let cyclic_nodes: Vec<&str> = in_degree
            .iter()
            .enumerate()
            .filter(|(_, &deg)| deg > 0)
            .map(|(i, _)| workflow.nodes[i].id.as_str())
            .collect();
        return Err(OzflowError::CycleDetected(format!(
            "nodes involved in cycle: {}",
            cyclic_nodes.join(", ")
        )));
    }

    Ok(ValidatedWorkflow {
        trigger_node_id,
        topo_order,
    })
}
