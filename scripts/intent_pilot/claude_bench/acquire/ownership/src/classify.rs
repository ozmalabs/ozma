//! Conservative ownership validation and value classification.

use crate::error::OwnershipError;
use crate::model::{
    canonical_digest, parse_graph_value, parse_json_value, GraphInput, Lifetime, Mutability,
    SessionInfo, CLASSIFICATION_SCHEMA,
};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

pub const PRIMARY_CLASSES: [&str; 6] = [
    "durable",
    "resident",
    "visible",
    "reconstructible",
    "shared",
    "private",
];

#[derive(Debug, Clone, Serialize)]
pub struct Summary {
    pub total_nodes: usize,
    pub class_counts: BTreeMap<String, u64>,
    pub shared_nodes: usize,
    pub reconstructible_nodes: usize,
    pub protected_nodes: usize,
    pub evictable_nodes: usize,
    pub alias_edges: usize,
    pub reconstructibility_edges: usize,
    pub shared_alias_components: usize,
    pub validation: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct NodeClassification {
    pub id: String,
    pub kind: String,
    pub owner: String,
    pub lifetime: Lifetime,
    pub mutability: Mutability,
    pub class: String,
    pub durable: bool,
    pub visible: bool,
    pub shared: bool,
    pub private: bool,
    pub reconstructible: bool,
    pub resident: bool,
    pub protected: bool,
    pub credential: bool,
    pub pending_side_effect: bool,
    /// Conservative planner evictability: only safe reconstructible nodes.
    pub evictable: bool,
    pub input_evictable: bool,
    pub reconstructible_from: Vec<String>,
    pub alias_component: Vec<String>,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ClassificationReport {
    pub schema: String,
    pub graph_sha256: String,
    pub session: SessionInfo,
    pub summary: Summary,
    pub nodes: Vec<NodeClassification>,
}

fn is_ambiguous_owner(owner: &str) -> bool {
    let trimmed = owner.trim();
    if trimmed.is_empty() || trimmed != owner {
        return true;
    }
    if owner.chars().any(|ch| ch.is_control()) {
        return true;
    }
    if owner.contains([',', ';', '|']) {
        return true;
    }
    matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "unknown"
            | "ambiguous"
            | "multiple"
            | "unresolved"
            | "none"
            | "null"
            | "nil"
            | "tbd"
            | "n/a"
            | "*"
            | "any"
            | "mixed"
    )
}

struct DisjointSet {
    parent: Vec<usize>,
    rank: Vec<u8>,
}

impl DisjointSet {
    fn new(size: usize) -> Self {
        Self {
            parent: (0..size).collect(),
            rank: vec![0; size],
        }
    }

    fn find(&mut self, index: usize) -> usize {
        if self.parent[index] != index {
            let root = self.find(self.parent[index]);
            self.parent[index] = root;
        }
        self.parent[index]
    }

    fn union(&mut self, left: usize, right: usize) {
        let left_root = self.find(left);
        let right_root = self.find(right);
        if left_root == right_root {
            return;
        }
        match self.rank[left_root].cmp(&self.rank[right_root]) {
            std::cmp::Ordering::Less => self.parent[left_root] = right_root,
            std::cmp::Ordering::Greater => self.parent[right_root] = left_root,
            std::cmp::Ordering::Equal => {
                self.parent[right_root] = left_root;
                self.rank[left_root] += 1;
            }
        }
    }
}

fn detect_reconstructibility_cycle(
    ids: &[String],
    producers: &BTreeMap<String, Vec<String>>,
) -> Option<Vec<String>> {
    fn visit(
        id: &str,
        producers: &BTreeMap<String, Vec<String>>,
        state: &mut BTreeMap<String, u8>,
        stack: &mut Vec<String>,
        found: &mut Option<Vec<String>>,
    ) {
        if found.is_some() {
            return;
        }
        let current = state.get(id).copied().unwrap_or(0);
        if current == 2 {
            return;
        }
        if current == 1 {
            let start = stack.iter().position(|entry| entry == id).unwrap_or(0);
            let mut cycle: Vec<String> = stack[start..].to_vec();
            cycle.push(id.to_string());
            *found = Some(cycle);
            return;
        }
        state.insert(id.to_string(), 1);
        stack.push(id.to_string());
        if let Some(deps) = producers.get(id) {
            for dep in deps {
                visit(dep, producers, state, stack, found);
                if found.is_some() {
                    break;
                }
            }
        }
        stack.pop();
        state.insert(id.to_string(), 2);
    }

    let mut state = BTreeMap::new();
    let mut stack = Vec::new();
    let mut found = None;
    for id in ids {
        if state.get(id).copied().unwrap_or(0) == 0 {
            visit(id, producers, &mut state, &mut stack, &mut found);
            if found.is_some() {
                break;
            }
        }
    }
    found
}

fn node_error(
    code: &str,
    message: impl Into<String>,
    nodes: impl IntoIterator<Item = String>,
) -> OwnershipError {
    OwnershipError::new(code, message).with_nodes(nodes)
}

pub fn classify_input(
    graph: &GraphInput,
    graph_sha256: String,
) -> Result<ClassificationReport, OwnershipError> {
    let session = &graph.session;
    if session.id.trim().is_empty() {
        return Err(OwnershipError::new(
            "invalid_graph",
            "session.id must not be empty",
        ));
    }
    if session.host.trim().is_empty() {
        return Err(OwnershipError::new(
            "invalid_graph",
            "session.host must not be empty",
        ));
    }
    if session.turns == 0 {
        return Err(OwnershipError::new(
            "invalid_graph",
            "session.turns must be at least 1",
        ));
    }
    if session.response_lines == 0 {
        return Err(OwnershipError::new(
            "invalid_graph",
            "session.response_lines must be at least 1",
        ));
    }
    if graph.nodes.is_empty() {
        return Err(OwnershipError::new(
            "invalid_graph",
            "graph must contain at least one node",
        ));
    }

    let mut index_by_id: BTreeMap<String, usize> = BTreeMap::new();
    let mut duplicate_nodes = Vec::new();
    for (index, node) in graph.nodes.iter().enumerate() {
        if node.id.trim().is_empty() {
            return Err(OwnershipError::new(
                "invalid_graph",
                format!("nodes[{index}].id must not be empty"),
            ));
        }
        if node.id != node.id.trim() {
            return Err(OwnershipError::new(
                "invalid_graph",
                format!("nodes[{index}].id has surrounding whitespace"),
            ));
        }
        if node.kind.trim().is_empty() {
            return Err(OwnershipError::new(
                "invalid_graph",
                format!("node {} has an empty kind", node.id),
            ));
        }
        if index_by_id.insert(node.id.clone(), index).is_some() {
            duplicate_nodes.push(node.id.clone());
        }
    }
    if !duplicate_nodes.is_empty() {
        duplicate_nodes.sort();
        duplicate_nodes.dedup();
        return Err(node_error(
            "invalid_graph",
            "duplicate node ids",
            duplicate_nodes,
        ));
    }

    let mut ambiguous_owners = Vec::new();
    let mut owners: BTreeMap<String, String> = BTreeMap::new();
    for node in &graph.nodes {
        match &node.owner {
            None => ambiguous_owners.push(node.id.clone()),
            Some(owner) if is_ambiguous_owner(owner) => ambiguous_owners.push(node.id.clone()),
            Some(owner) => {
                owners.insert(node.id.clone(), owner.clone());
            }
        }
    }
    if !ambiguous_owners.is_empty() {
        ambiguous_owners.sort();
        ambiguous_owners.dedup();
        return Err(node_error(
            "ambiguous_ownership",
            "node owner is missing, sentinel-like, or otherwise ambiguous",
            ambiguous_owners,
        ));
    }

    let mut alias_pairs: BTreeSet<(usize, usize)> = BTreeSet::new();
    let mut alias_owner_conflicts: BTreeSet<String> = BTreeSet::new();
    for (edge_index, edge) in graph.alias_edges.iter().enumerate() {
        let Some(&from_index) = index_by_id.get(&edge.from) else {
            return Err(node_error(
                "unknown_node_reference",
                format!("alias_edges[{edge_index}].from references unknown node"),
                [edge.from.clone()],
            ));
        };
        let Some(&to_index) = index_by_id.get(&edge.to) else {
            return Err(node_error(
                "unknown_node_reference",
                format!("alias_edges[{edge_index}].to references unknown node"),
                [edge.to.clone()],
            ));
        };
        if from_index == to_index {
            return Err(node_error(
                "invalid_graph",
                format!("alias edge from {} to itself is not allowed", edge.from),
                [edge.from.clone()],
            ));
        }
        if owners.get(&edge.from) != owners.get(&edge.to) {
            alias_owner_conflicts.insert(edge.from.clone());
            alias_owner_conflicts.insert(edge.to.clone());
        }
        let pair = if from_index < to_index {
            (from_index, to_index)
        } else {
            (to_index, from_index)
        };
        alias_pairs.insert(pair);
    }
    if !alias_owner_conflicts.is_empty() {
        return Err(node_error(
            "ambiguous_ownership",
            "alias edge connects nodes with different owners",
            alias_owner_conflicts,
        ));
    }

    let mut producers: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for node in &graph.nodes {
        let mut unique = BTreeSet::new();
        for producer in &node.reconstructible_from {
            if !index_by_id.contains_key(producer) {
                return Err(node_error(
                    "unknown_node_reference",
                    format!(
                        "node {} reconstructible_from references unknown node {}",
                        node.id, producer
                    ),
                    [node.id.clone(), producer.clone()],
                ));
            }
            if producer == &node.id {
                producers.insert(node.id.clone(), vec![node.id.clone()]);
                return Err(node_error(
                    "reconstructibility_cycle",
                    format!("node {} is reconstructible from itself", node.id),
                    [node.id.clone(), node.id.clone()],
                ));
            }
            unique.insert(producer.clone());
        }
        producers.insert(node.id.clone(), unique.into_iter().collect());
    }

    let mut pending_evictable: Vec<String> = graph
        .nodes
        .iter()
        .filter(|node| node.pending_side_effect && node.evictable)
        .map(|node| node.id.clone())
        .collect();
    if !pending_evictable.is_empty() {
        pending_evictable.sort();
        pending_evictable.dedup();
        return Err(node_error(
            "pending_side_effect_evictable",
            "pending side-effect state is marked evictable",
            pending_evictable,
        ));
    }

    let mut dsu = DisjointSet::new(graph.nodes.len());
    for &(left, right) in &alias_pairs {
        dsu.union(left, right);
    }
    let mut components: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    for (index, node) in graph.nodes.iter().enumerate() {
        let root = dsu.find(index);
        components.entry(root).or_default().push(node.id.clone());
    }
    for component in components.values_mut() {
        component.sort();
    }
    let mut component_by_id: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut shared_components = 0usize;
    for component in components.values() {
        if component.len() > 1 {
            shared_components += 1;
        }
        for id in component {
            component_by_id.insert(id.clone(), component.clone());
        }
    }

    let mut is_shared: BTreeMap<String, bool> = BTreeMap::new();
    for node in &graph.nodes {
        let component = component_by_id.get(&node.id).map_or(1, Vec::len);
        let shared = component > 1 || node.lifetime == Lifetime::Process;
        is_shared.insert(node.id.clone(), shared);
    }

    let mutation_shared: Vec<String> = graph
        .nodes
        .iter()
        .filter(|node| {
            node.mutability != Mutability::Immutable
                && is_shared.get(&node.id).copied().unwrap_or(false)
        })
        .map(|node| node.id.clone())
        .collect();
    if !mutation_shared.is_empty() {
        let mut sorted = mutation_shared;
        sorted.sort();
        sorted.dedup();
        return Err(node_error(
            "mutation_reaches_shared",
            "mutable or append-only node is aliased or shared across sessions",
            sorted,
        ));
    }

    let all_ids: Vec<String> = graph.nodes.iter().map(|node| node.id.clone()).collect();
    let mut sorted_ids = all_ids.clone();
    sorted_ids.sort();
    if let Some(cycle) = detect_reconstructibility_cycle(&sorted_ids, &producers) {
        return Err(node_error(
            "reconstructibility_cycle",
            format!("reconstructibility cycle detected: {}", cycle.join(" -> ")),
            cycle,
        ));
    }

    let mut nodes = Vec::with_capacity(graph.nodes.len());
    let mut class_counts: BTreeMap<String, u64> = PRIMARY_CLASSES
        .iter()
        .map(|class| ((*class).to_string(), 0))
        .collect();
    let mut shared_nodes = 0usize;
    let mut reconstructible_nodes = 0usize;
    let mut protected_nodes = 0usize;
    let mut evictable_nodes = 0usize;

    for node in &graph.nodes {
        let owner = owners.get(&node.id).cloned().unwrap_or_default();
        let producers_for_node = producers.get(&node.id).cloned().unwrap_or_default();
        let shared = is_shared.get(&node.id).copied().unwrap_or(false);
        let durable = node.lifetime == Lifetime::Persistent;
        let visible = node.visible_current;
        let protected = durable || visible || node.credential || node.pending_side_effect;
        let short_lived = matches!(node.lifetime, Lifetime::Turn | Lifetime::Request);
        let reconstructible =
            !protected && !shared && short_lived && !producers_for_node.is_empty();
        let alias_component = component_by_id
            .get(&node.id)
            .cloned()
            .unwrap_or_else(|| vec![node.id.clone()]);

        let mut reasons: Vec<String> = Vec::new();
        if durable {
            reasons.push("lifetime=persistent".to_string());
        }
        if visible {
            reasons.push("visible_current=true".to_string());
        }
        if node.credential {
            reasons.push("session_credential=true".to_string());
        }
        if node.pending_side_effect {
            reasons.push("pending_side_effect=true".to_string());
        }
        if shared {
            if alias_component.len() > 1 {
                reasons.push(format!("alias_component_size={}", alias_component.len()));
            } else {
                reasons.push("lifetime=process".to_string());
            }
        }
        if reconstructible {
            reasons.push(format!(
                "reconstructible_from=[{}]",
                producers_for_node.join(",")
            ));
        }
        if node.mutability != Mutability::Immutable && !shared {
            reasons.push(format!("mutability={}", node.mutability.as_str()));
        }
        if reasons.is_empty() {
            reasons.push("conservative fallback resident".to_string());
        }

        let class = if durable {
            "durable"
        } else if visible {
            "visible"
        } else if node.credential || node.pending_side_effect {
            "resident"
        } else if shared {
            "shared"
        } else if reconstructible {
            "reconstructible"
        } else if node.mutability == Mutability::Mutable && short_lived {
            "private"
        } else {
            "resident"
        };
        let conservative_evictable = reconstructible && node.evictable && !protected;

        *class_counts.entry(class.to_string()).or_insert(0) += 1;
        if shared {
            shared_nodes += 1;
        }
        if reconstructible {
            reconstructible_nodes += 1;
        }
        if protected {
            protected_nodes += 1;
        }
        if conservative_evictable {
            evictable_nodes += 1;
        }

        nodes.push(NodeClassification {
            id: node.id.clone(),
            kind: node.kind.clone(),
            owner,
            lifetime: node.lifetime,
            mutability: node.mutability,
            class: class.to_string(),
            durable,
            visible,
            shared,
            private: !shared,
            reconstructible,
            resident: class == "resident",
            protected,
            credential: node.credential,
            pending_side_effect: node.pending_side_effect,
            evictable: conservative_evictable,
            input_evictable: node.evictable,
            reconstructible_from: producers_for_node,
            alias_component,
            reason: reasons.join("; "),
        });
    }
    nodes.sort_by(|left, right| left.id.cmp(&right.id));

    let reconstructibility_edges: usize = producers.values().map(Vec::len).sum();
    let summary = Summary {
        total_nodes: nodes.len(),
        class_counts,
        shared_nodes,
        reconstructible_nodes,
        protected_nodes,
        evictable_nodes,
        alias_edges: alias_pairs.len(),
        reconstructibility_edges,
        shared_alias_components: shared_components,
        validation: "passed".to_string(),
    };

    Ok(ClassificationReport {
        schema: CLASSIFICATION_SCHEMA.to_string(),
        graph_sha256,
        session: graph.session.clone(),
        summary,
        nodes,
    })
}

/// Parse, validate and classify a graph from a parsed JSON value.
pub fn classify_value(
    value: &serde_json::Value,
) -> Result<(GraphInput, ClassificationReport), OwnershipError> {
    let graph = parse_graph_value(value)?;
    let digest = canonical_digest(value)?;
    let report = classify_input(&graph, digest)?;
    Ok((graph, report))
}

/// Parse, validate and classify a graph directly from JSON bytes.
pub fn classify_json(bytes: &[u8]) -> Result<ClassificationReport, OwnershipError> {
    let value = parse_json_value(bytes)?;
    let (_, report) = classify_value(&value)?;
    Ok(report)
}
