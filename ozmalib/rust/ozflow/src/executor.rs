use crate::error::{OzflowError, Result};
use crate::host::Host;
use crate::model::{
    truncate_items, truncate_outputs, ExecutionRecord, ExecutionStatus, Items, NodeExecutionRecord,
    NodeResult, NodeStatus, Workflow, DEFAULT_CONCURRENCY, DEFAULT_MAX_DURATION_SECS,
    DEFAULT_MAX_NODES, DEFAULT_QUEUE_SIZE, MAX_NODE_OUTPUT_BYTES,
};
use crate::node::{NodeContext, NodeType};
use crate::validation::{validate_workflow, ValidatedWorkflow, PEER_NODE_TYPES};
use chrono::Utc;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{watch, RwLock, Semaphore};
use uuid::Uuid;

/// Runtime guard configuration for `WorkflowExecutor` (R3).
#[derive(Debug, Clone)]
pub struct ExecutorConfig {
    pub max_duration_secs: u64,
    pub max_nodes: usize,
    pub concurrency: usize,
    pub queue_size: usize,
    pub max_node_output_bytes: usize,
}

impl Default for ExecutorConfig {
    fn default() -> Self {
        Self {
            max_duration_secs: DEFAULT_MAX_DURATION_SECS,
            max_nodes: DEFAULT_MAX_NODES,
            concurrency: DEFAULT_CONCURRENCY,
            queue_size: DEFAULT_QUEUE_SIZE,
            max_node_output_bytes: MAX_NODE_OUTPUT_BYTES,
        }
    }
}

struct WorkflowSlot {
    semaphore: Arc<Semaphore>,
    waiting: AtomicUsize,
}

/// Topological async workflow executor (R3).
pub struct WorkflowExecutor {
    host: Arc<dyn Host>,
    config: ExecutorConfig,
    slots: RwLock<HashMap<String, Arc<WorkflowSlot>>>,
    cancellations: RwLock<HashMap<String, watch::Sender<bool>>>,
}

impl WorkflowExecutor {
    pub fn new(host: Arc<dyn Host>) -> Self {
        Self::with_config(host, ExecutorConfig::default())
    }

    pub fn with_config(host: Arc<dyn Host>, config: ExecutorConfig) -> Self {
        Self {
            host,
            config,
            slots: RwLock::new(HashMap::new()),
            cancellations: RwLock::new(HashMap::new()),
        }
    }

    /// Cancel an active execution by ID. Returns `true` if the execution was active.
    pub async fn cancel(&self, execution_id: &str) -> bool {
        let guard = self.cancellations.read().await;
        if let Some(tx) = guard.get(execution_id) {
            let _ = tx.send(true);
            true
        } else {
            false
        }
    }

    async fn get_slot(&self, workflow_id: &str) -> Arc<WorkflowSlot> {
        {
            let guard = self.slots.read().await;
            if let Some(slot) = guard.get(workflow_id) {
                return Arc::clone(slot);
            }
        }
        let mut guard = self.slots.write().await;
        Arc::clone(guard.entry(workflow_id.to_string()).or_insert_with(|| {
            Arc::new(WorkflowSlot {
                semaphore: Arc::new(Semaphore::new(self.config.concurrency.max(1))),
                waiting: AtomicUsize::new(0),
            })
        }))
    }

    /// Validate and execute a workflow with the given trigger event payload and initial items.
    pub async fn execute(
        &self,
        workflow: &Workflow,
        event: Value,
        initial_items: Items,
    ) -> Result<ExecutionRecord> {
        let registry = self.host.node_types();
        let validated = validate_workflow(workflow, &registry)?;

        let slot = self.get_slot(&workflow.id).await;
        let permit = match slot.semaphore.clone().try_acquire_owned() {
            Ok(p) => p,
            Err(_) => {
                let prev_waiting = slot.waiting.fetch_add(1, Ordering::SeqCst);
                if prev_waiting >= self.config.queue_size {
                    slot.waiting.fetch_sub(1, Ordering::SeqCst);
                    self.host
                        .events()
                        .emit(
                            "workflow.exec_dropped",
                            json!({
                                "workflow_id": workflow.id,
                                "workflow_name": workflow.name,
                                "reason": "queue_full",
                            }),
                        )
                        .await;
                    return Err(OzflowError::QueueFull {
                        workflow_id: workflow.id.clone(),
                    });
                }
                let acquired = slot.semaphore.clone().acquire_owned().await;
                slot.waiting.fetch_sub(1, Ordering::SeqCst);
                acquired.map_err(|_| OzflowError::Cancelled)?
            }
        };

        let exec_id = Uuid::new_v4().to_string();
        let (cancel_tx, cancel_rx) = watch::channel(false);
        self.cancellations
            .write()
            .await
            .insert(exec_id.clone(), cancel_tx);

        let record = self
            .run_validated(
                &exec_id,
                workflow,
                &validated,
                &registry,
                event,
                initial_items,
                cancel_rx,
            )
            .await;

        self.cancellations.write().await.remove(&exec_id);
        drop(permit);

        self.host.store().save_execution(record.clone()).await?;
        Ok(record)
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_validated(
        &self,
        exec_id: &str,
        workflow: &Workflow,
        validated: &ValidatedWorkflow,
        registry: &HashMap<String, Arc<dyn NodeType>>,
        event: Value,
        initial_items: Items,
        cancel_rx: watch::Receiver<bool>,
    ) -> ExecutionRecord {
        let started_at = Utc::now().to_rfc3339();
        let trigger_type = workflow
            .nodes
            .iter()
            .find(|n| n.id == validated.trigger_node_id)
            .map(|n| n.node_type.clone())
            .unwrap_or_else(|| "unknown".to_string());

        self.host
            .events()
            .emit(
                "workflow.started",
                json!({
                    "execution_id": exec_id,
                    "workflow_id": workflow.id,
                    "workflow_name": workflow.name,
                    "trigger": trigger_type,
                }),
            )
            .await;

        let vars = Arc::new(RwLock::new(HashMap::new()));
        let mut node_records: Vec<NodeExecutionRecord> = Vec::new();

        let fut = self.execute_nodes(
            workflow,
            validated,
            registry,
            &event,
            initial_items,
            vars,
            cancel_rx,
            &mut node_records,
        );

        let (status, error_msg) = if self.config.max_duration_secs > 0 {
            match tokio::time::timeout(Duration::from_secs(self.config.max_duration_secs), fut)
                .await
            {
                Ok(Ok(())) => (ExecutionStatus::Success, None),
                Ok(Err(OzflowError::Cancelled)) => {
                    (ExecutionStatus::Cancelled, Some("execution cancelled".to_string()))
                }
                Ok(Err(e)) => (ExecutionStatus::Error, Some(e.to_string())),
                Err(_) => (
                    ExecutionStatus::Timeout,
                    Some(
                        OzflowError::ExecutionTimeout {
                            max_secs: self.config.max_duration_secs,
                        }
                        .to_string(),
                    ),
                ),
            }
        } else {
            match fut.await {
                Ok(()) => (ExecutionStatus::Success, None),
                Err(OzflowError::Cancelled) => {
                    (ExecutionStatus::Cancelled, Some("execution cancelled".to_string()))
                }
                Err(e) => (ExecutionStatus::Error, Some(e.to_string())),
            }
        };

        let finished_at = Utc::now().to_rfc3339();
        let event_name = match status {
            ExecutionStatus::Success => "workflow.completed",
            _ => "workflow.failed",
        };

        self.host
            .events()
            .emit(
                event_name,
                json!({
                    "execution_id": exec_id,
                    "workflow_id": workflow.id,
                    "status": status,
                    "error": error_msg,
                }),
            )
            .await;

        ExecutionRecord {
            id: exec_id.to_string(),
            workflow_id: workflow.id.clone(),
            workflow_name: workflow.name.clone(),
            trigger: trigger_type,
            started_at,
            finished_at,
            status,
            nodes: node_records,
            error: error_msg,
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_nodes(
        &self,
        workflow: &Workflow,
        validated: &ValidatedWorkflow,
        registry: &HashMap<String, Arc<dyn NodeType>>,
        event: &Value,
        initial_items: Items,
        vars: Arc<RwLock<HashMap<String, Value>>>,
        cancel_rx: watch::Receiver<bool>,
        node_records: &mut Vec<NodeExecutionRecord>,
    ) -> Result<()> {
        let node_map: HashMap<&str, &crate::model::NodeDef> = workflow
            .nodes
            .iter()
            .map(|n| (n.id.as_str(), n))
            .collect();

        let mut incoming: HashMap<&str, Vec<&crate::model::EdgeDef>> = HashMap::new();
        for edge in &workflow.edges {
            incoming.entry(edge.to.as_str()).or_default().push(edge);
        }

        let mut results: HashMap<String, NodeResult> = HashMap::new();
        let mut executed_nodes = 0usize;

        for node_id in &validated.topo_order {
            if *cancel_rx.borrow() {
                return Err(OzflowError::Cancelled);
            }
            if executed_nodes >= self.config.max_nodes {
                return Err(OzflowError::MaxNodesExceeded {
                    max_nodes: self.config.max_nodes,
                });
            }

            let node_def = node_map[node_id.as_str()];
            let in_edges = incoming.get(node_id.as_str());

            let input_items = if node_id == &validated.trigger_node_id {
                if initial_items.is_empty() {
                    vec![event.clone()]
                } else {
                    initial_items.clone()
                }
            } else if let Some(edges) = in_edges {
                let mut collected = Vec::new();
                for edge in edges {
                    if let Some(prev) = results.get(&edge.from) {
                        if let Some(branch) = &edge.branch {
                            if let Some(branch_items) = prev.outputs.get(branch) {
                                collected.extend(branch_items.iter().cloned());
                            }
                        } else {
                            collected.extend(prev.items.iter().cloned());
                        }
                    }
                }
                if collected.is_empty() {
                    node_records.push(NodeExecutionRecord {
                        node_id: node_def.id.clone(),
                        node_type: node_def.node_type.clone(),
                        status: NodeStatus::Skipped,
                        duration_ms: 0,
                        input_items: Vec::new(),
                        output_items: Vec::new(),
                        outputs: HashMap::new(),
                        truncated: false,
                        error: None,
                        peer_version: None,
                    });
                    continue;
                }
                collected
            } else {
                Vec::new()
            };

            executed_nodes += 1;
            let start = Instant::now();

            let node_impl = match registry.get(&node_def.node_type) {
                Some(nt) => nt,
                None => {
                    let err = if PEER_NODE_TYPES.contains(&node_def.node_type.as_str()) {
                        let peer = node_def
                            .node_type
                            .strip_prefix("peer.")
                            .unwrap_or(&node_def.node_type);
                        OzflowError::PeerUnavailable {
                            peer: peer.to_string(),
                            reason: "peer integration node not registered".to_string(),
                        }
                    } else {
                        OzflowError::UnknownNodeType(node_def.node_type.clone())
                    };
                    node_records.push(NodeExecutionRecord {
                        node_id: node_def.id.clone(),
                        node_type: node_def.node_type.clone(),
                        status: NodeStatus::Error,
                        duration_ms: start.elapsed().as_millis() as u64,
                        input_items,
                        output_items: Vec::new(),
                        outputs: HashMap::new(),
                        truncated: false,
                        error: Some(err.to_string()),
                        peer_version: None,
                    });
                    return Err(err);
                }
            };

            let node_ctx = NodeContext {
                workflow_id: workflow.id.clone(),
                workflow_name: workflow.name.clone(),
                workflow_enabled: workflow.enabled,
                node_id: node_def.id.clone(),
                params: node_def.params.clone(),
                event: event.clone(),
                vars: Arc::clone(&vars),
                host: Arc::clone(&self.host),
                ssrf_guard: self.host.ssrf_guard(),
                code_runner: self.host.code_runner(),
                notifier: self.host.notifier(),
                cancel_rx: cancel_rx.clone(),
            };

            match node_impl.run(input_items.clone(), &node_ctx).await {
                Ok(res) => {
                    let duration_ms = start.elapsed().as_millis() as u64;
                    let peer_version = res
                        .items
                        .iter()
                        .find_map(|item| item.get("_peer_version").and_then(|v| v.as_str()))
                        .map(|s| s.to_string());

                    let (t_items, items_truncated) =
                        truncate_items(&res.items, self.config.max_node_output_bytes);
                    let (t_outputs, outputs_truncated) =
                        truncate_outputs(&res.outputs, self.config.max_node_output_bytes);

                    node_records.push(NodeExecutionRecord {
                        node_id: node_def.id.clone(),
                        node_type: node_def.node_type.clone(),
                        status: NodeStatus::Success,
                        duration_ms,
                        input_items,
                        output_items: t_items,
                        outputs: t_outputs,
                        truncated: items_truncated || outputs_truncated,
                        error: None,
                        peer_version,
                    });
                    results.insert(node_def.id.clone(), res);
                }
                Err(err) => {
                    let duration_ms = start.elapsed().as_millis() as u64;
                    node_records.push(NodeExecutionRecord {
                        node_id: node_def.id.clone(),
                        node_type: node_def.node_type.clone(),
                        status: NodeStatus::Error,
                        duration_ms,
                        input_items,
                        output_items: Vec::new(),
                        outputs: HashMap::new(),
                        truncated: false,
                        error: Some(err.to_string()),
                        peer_version: None,
                    });
                    return Err(err);
                }
            }
        }

        Ok(())
    }
}
