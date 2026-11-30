pub mod common;
pub mod peer;
pub mod triggers;

use crate::node::NodeType;
use common::{
    CodeNode, DelayNode, HttpRequestNode, IfNode, NotifyNode, SetVariableNode, SwitchNode,
};
use std::collections::HashMap;
use std::sync::Arc;
use triggers::{ManualTrigger, ScheduleTrigger, WebhookTrigger};

/// Build a node registry populated with all common nodes and built-in triggers (R3).
pub fn common_node_registry() -> HashMap<String, Arc<dyn NodeType>> {
    let mut map: HashMap<String, Arc<dyn NodeType>> = HashMap::new();
    register_common_nodes(&mut map);
    map
}

/// Register all common nodes and built-in triggers into an existing registry.
pub fn register_common_nodes(map: &mut HashMap<String, Arc<dyn NodeType>>) {
    let nodes: Vec<Arc<dyn NodeType>> = vec![
        Arc::new(HttpRequestNode::new()),
        Arc::new(IfNode),
        Arc::new(SwitchNode),
        Arc::new(SetVariableNode),
        Arc::new(DelayNode),
        Arc::new(NotifyNode),
        Arc::new(CodeNode),
        Arc::new(WebhookTrigger),
        Arc::new(ScheduleTrigger),
        Arc::new(ManualTrigger),
    ];
    for node in nodes {
        map.insert(node.name().to_string(), node);
    }
}
