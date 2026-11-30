//! `ozflow` — shared n8n-class workflow engine core for `ozma` and `ozagia`.

pub mod cron;
pub mod error;
pub mod executor;
pub mod host;
pub mod interpolation;
pub mod model;
pub mod node;
pub mod nodes;
pub mod routes;
pub mod validation;

pub use cron::CronExpr;
pub use error::{OzflowError, Result};
pub use executor::{ExecutorConfig, WorkflowExecutor};
pub use host::{
    AllowAllSsrfGuard, CodeRunner, DefaultSsrfGuard, EventBus, EventTrigger, Host, HttpMounter,
    InMemoryEventBus, InMemoryStore, Notifier, RecordedEvent, SsrfGuard, Store,
};
pub use model::{
    EdgeDef, ExecutionRecord, ExecutionStatus, Item, Items, NodeDef, NodeExecutionRecord,
    NodeResult, NodeStatus, Workflow,
};
pub use node::{NodeContext, NodeType, ParamField, ParamSchema, ParamType, Trigger};
pub use nodes::common_node_registry;
pub use routes::{cap_workflow_peer, RouteTemplate, API_ROUTES, CAP_WORKFLOW};
pub use validation::{validate_workflow, ValidatedWorkflow};
