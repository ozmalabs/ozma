use crate::error::{OzflowError, Result};
use crate::model::{ExecutionRecord, Items, Workflow};
use crate::node::NodeType;
use crate::routes::{RouteTemplate, API_ROUTES};
use async_trait::async_trait;
use serde_json::Value;
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;
use tokio::sync::RwLock;

/// Persistence backend for workflows and execution records (R2).
#[async_trait]
pub trait Store: Send + Sync {
    async fn save_workflow(&self, workflow: Workflow) -> Result<()>;
    async fn get_workflow(&self, id: &str) -> Result<Option<Workflow>>;
    async fn list_workflows(&self) -> Result<Vec<Workflow>>;
    async fn delete_workflow(&self, id: &str) -> Result<bool>;
    async fn save_execution(&self, record: ExecutionRecord) -> Result<()>;
    async fn get_execution(&self, id: &str) -> Result<Option<ExecutionRecord>>;
    async fn list_executions(&self, workflow_id: &str) -> Result<Vec<ExecutionRecord>>;
}

/// Event bus for `workflow.*` lifecycle events (R2, R3).
#[async_trait]
pub trait EventBus: Send + Sync {
    async fn emit(&self, event_type: &str, payload: Value);
}

/// Host event bus -> trigger bridge (R2).
#[async_trait]
pub trait EventTrigger: Send + Sync {
    async fn match_event(&self, event_type: &str, payload: &Value) -> Result<Option<Items>>;
}

/// HTTP route mounter supplied by the host (R2, R4).
pub trait HttpMounter: Send + Sync {
    fn route_templates(&self) -> &'static [RouteTemplate] {
        API_ROUTES
    }
    fn mount_prefix(&self) -> &str;
}

/// SSRF policy guard for `http_request` and peer nodes (R3, R5).
pub trait SsrfGuard: Send + Sync {
    fn check_url(&self, url: &str) -> Result<()>;
}

/// Default SSRF guard blocking private, loopback, and link-local IP ranges and `localhost`.
#[derive(Debug, Default, Clone)]
pub struct DefaultSsrfGuard;

impl SsrfGuard for DefaultSsrfGuard {
    fn check_url(&self, raw_url: &str) -> Result<()> {
        let parsed = reqwest::Url::parse(raw_url).map_err(|e| {
            OzflowError::SsrfBlocked(format!("invalid url '{raw_url}': {e}"))
        })?;

        match parsed.scheme() {
            "http" | "https" => {}
            other => {
                return Err(OzflowError::SsrfBlocked(format!(
                    "disallowed URL scheme '{other}'"
                )));
            }
        }

        let host = parsed.host_str().ok_or_else(|| {
            OzflowError::SsrfBlocked(format!("URL missing host: '{raw_url}'"))
        })?;

        let host_lower = host.to_ascii_lowercase();
        if host_lower == "localhost"
            || host_lower.ends_with(".localhost")
            || host_lower == "metadata.google.internal"
        {
            return Err(OzflowError::SsrfBlocked(format!(
                "blocked host '{host}'"
            )));
        }

        if let Ok(ip) = host.trim_matches(|c| c == '[' || c == ']').parse::<IpAddr>() {
            if is_disallowed_ip(ip) {
                return Err(OzflowError::SsrfBlocked(format!(
                    "blocked non-public IP '{ip}'"
                )));
            }
        }

        Ok(())
    }
}

fn is_disallowed_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || (v4.octets()[0] == 100 && (v4.octets()[1] & 0b1100_0000) == 64)
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || ((v6.segments()[0] & 0xfe00) == 0xfc00) // ULA
                || ((v6.segments()[0] & 0xffc0) == 0xfe80) // link-local
        }
    }
}

/// Permissive SSRF guard for local test doubles.
#[derive(Debug, Default, Clone)]
pub struct AllowAllSsrfGuard;

impl SsrfGuard for AllowAllSsrfGuard {
    fn check_url(&self, _url: &str) -> Result<()> {
        Ok(())
    }
}

/// Sandboxed code execution callback supplied by host (R3).
#[async_trait]
pub trait CodeRunner: Send + Sync {
    async fn run_code(&self, code: &str, items: Items, timeout_ms: u64) -> Result<Items>;
}

/// Notification delivery callback supplied by host (R3).
#[async_trait]
pub trait Notifier: Send + Sync {
    async fn notify(&self, destination: &str, message: &str, payload: Value) -> Result<Value>;
}

/// Host adapter interface (R2).
///
/// Every product (`ozma`, `ozagia`, or a Rust test host) embeds `ozflow` by implementing `Host`.
pub trait Host: Send + Sync {
    fn name(&self) -> &str;
    fn node_types(&self) -> HashMap<String, Arc<dyn NodeType>>;
    fn event_trigger(&self) -> Option<Arc<dyn EventTrigger>> {
        None
    }
    fn store(&self) -> Arc<dyn Store>;
    fn events(&self) -> Arc<dyn EventBus>;
    fn http(&self) -> Option<Arc<dyn HttpMounter>> {
        None
    }
    fn secret(&self, _name: &str) -> Option<String> {
        None
    }
    fn ssrf_guard(&self) -> Arc<dyn SsrfGuard> {
        Arc::new(DefaultSsrfGuard)
    }
    fn code_runner(&self) -> Option<Arc<dyn CodeRunner>> {
        None
    }
    fn notifier(&self) -> Option<Arc<dyn Notifier>> {
        None
    }
}

/// In-memory `Store` implementation for tests and embedded use.
#[derive(Debug, Default)]
pub struct InMemoryStore {
    workflows: RwLock<HashMap<String, Workflow>>,
    executions: RwLock<HashMap<String, ExecutionRecord>>,
}

impl InMemoryStore {
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl Store for InMemoryStore {
    async fn save_workflow(&self, workflow: Workflow) -> Result<()> {
        self.workflows.write().await.insert(workflow.id.clone(), workflow);
        Ok(())
    }

    async fn get_workflow(&self, id: &str) -> Result<Option<Workflow>> {
        Ok(self.workflows.read().await.get(id).cloned())
    }

    async fn list_workflows(&self) -> Result<Vec<Workflow>> {
        let guard = self.workflows.read().await;
        let mut list: Vec<Workflow> = guard.values().cloned().collect();
        list.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(list)
    }

    async fn delete_workflow(&self, id: &str) -> Result<bool> {
        Ok(self.workflows.write().await.remove(id).is_some())
    }

    async fn save_execution(&self, record: ExecutionRecord) -> Result<()> {
        self.executions.write().await.insert(record.id.clone(), record);
        Ok(())
    }

    async fn get_execution(&self, id: &str) -> Result<Option<ExecutionRecord>> {
        Ok(self.executions.read().await.get(id).cloned())
    }

    async fn list_executions(&self, workflow_id: &str) -> Result<Vec<ExecutionRecord>> {
        let guard = self.executions.read().await;
        let mut list: Vec<ExecutionRecord> = guard
            .values()
            .filter(|r| r.workflow_id == workflow_id)
            .cloned()
            .collect();
        list.sort_by(|a, b| a.started_at.cmp(&b.started_at));
        Ok(list)
    }
}

/// Captured event in `InMemoryEventBus`.
#[derive(Debug, Clone, PartialEq)]
pub struct RecordedEvent {
    pub event_type: String,
    pub payload: Value,
}

/// In-memory `EventBus` for tests.
#[derive(Debug, Default)]
pub struct InMemoryEventBus {
    events: RwLock<Vec<RecordedEvent>>,
}

impl InMemoryEventBus {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn events(&self) -> Vec<RecordedEvent> {
        self.events.read().await.clone()
    }
}

#[async_trait]
impl EventBus for InMemoryEventBus {
    async fn emit(&self, event_type: &str, payload: Value) {
        self.events.write().await.push(RecordedEvent {
            event_type: event_type.to_string(),
            payload,
        });
    }
}
