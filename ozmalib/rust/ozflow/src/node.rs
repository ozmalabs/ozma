use crate::error::{OzflowError, Result};
use crate::host::{CodeRunner, Host, Notifier, SsrfGuard};
use crate::interpolation::{
    interpolate_string, interpolate_value, InterpolationContext, WorkflowMeta,
};
use crate::model::{Items, NodeResult};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{watch, RwLock};

/// Expected JSON type for a node parameter.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ParamType {
    String,
    Number,
    Integer,
    Boolean,
    Object,
    Array,
    Any,
}

impl ParamType {
    pub fn matches(&self, v: &Value) -> bool {
        match self {
            Self::String => v.is_string(),
            Self::Number => v.is_number(),
            Self::Integer => v.as_i64().is_some() || v.as_u64().is_some(),
            Self::Boolean => v.is_boolean(),
            Self::Object => v.is_object(),
            Self::Array => v.is_array(),
            Self::Any => true,
        }
    }
}

/// Single parameter field definition in a node's schema.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ParamField {
    pub name: String,
    pub param_type: ParamType,
    pub required: bool,
}

impl ParamField {
    pub fn required(name: impl Into<String>, param_type: ParamType) -> Self {
        Self {
            name: name.into(),
            param_type,
            required: true,
        }
    }

    pub fn optional(name: impl Into<String>, param_type: ParamType) -> Self {
        Self {
            name: name.into(),
            param_type,
            required: false,
        }
    }
}

/// Per-node-type parameter schema.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ParamSchema {
    pub fields: Vec<ParamField>,
}

impl ParamSchema {
    pub fn new(fields: Vec<ParamField>) -> Self {
        Self { fields }
    }

    /// Validate a node's `params` JSON object against this schema.
    pub fn validate(&self, node_id: &str, params: &Value) -> Result<()> {
        let obj = params.as_object().ok_or_else(|| OzflowError::SchemaMismatch {
            node_id: node_id.to_string(),
            message: "params must be a JSON object".to_string(),
        })?;

        for field in &self.fields {
            match obj.get(&field.name) {
                None | Some(Value::Null) => {
                    if field.required {
                        return Err(OzflowError::SchemaMismatch {
                            node_id: node_id.to_string(),
                            message: format!("missing required parameter '{}'", field.name),
                        });
                    }
                }
                Some(val) => {
                    if !field.param_type.matches(val) {
                        return Err(OzflowError::SchemaMismatch {
                            node_id: node_id.to_string(),
                            message: format!(
                                "parameter '{}' expected {:?}, got {}",
                                field.name, field.param_type, val
                            ),
                        });
                    }
                }
            }
        }
        Ok(())
    }
}

/// Execution context passed to each node's `run` method.
pub struct NodeContext {
    pub workflow_id: String,
    pub workflow_name: String,
    pub workflow_enabled: bool,
    pub node_id: String,
    pub params: Value,
    pub event: Value,
    pub vars: Arc<RwLock<HashMap<String, Value>>>,
    pub host: Arc<dyn Host>,
    pub ssrf_guard: Arc<dyn SsrfGuard>,
    pub code_runner: Option<Arc<dyn CodeRunner>>,
    pub notifier: Option<Arc<dyn Notifier>>,
    pub cancel_rx: watch::Receiver<bool>,
}

impl NodeContext {
    /// Check if execution has been cancelled.
    pub fn is_cancelled(&self) -> bool {
        *self.cancel_rx.borrow()
    }

    /// Lookup a secret via the host.
    pub fn secret(&self, name: &str) -> Option<String> {
        self.host.secret(name)
    }

    /// Interpolate a template string against `item`, `$event`, `$workflow`, and `vars`.
    pub async fn interpolate_str(&self, template: &str, item: &Value) -> String {
        let vars_guard = self.vars.read().await;
        let ctx = InterpolationContext {
            json: item,
            event: &self.event,
            workflow: WorkflowMeta {
                id: &self.workflow_id,
                name: &self.workflow_name,
                enabled: self.workflow_enabled,
            },
            vars: &vars_guard,
        };
        interpolate_string(template, &ctx)
    }

    /// Interpolate any JSON value against `item`, `$event`, `$workflow`, and `vars`.
    pub async fn interpolate_value(&self, val: &Value, item: &Value) -> Value {
        let vars_guard = self.vars.read().await;
        let ctx = InterpolationContext {
            json: item,
            event: &self.event,
            workflow: WorkflowMeta {
                id: &self.workflow_id,
                name: &self.workflow_name,
                enabled: self.workflow_enabled,
            },
            vars: &vars_guard,
        };
        interpolate_value(val, &ctx)
    }
}

/// Node execution protocol (R3).
#[async_trait]
pub trait NodeType: Send + Sync {
    fn name(&self) -> &str;
    fn is_trigger(&self) -> bool {
        false
    }
    fn params_schema(&self) -> ParamSchema {
        ParamSchema::default()
    }
    async fn run(&self, items: Items, ctx: &NodeContext) -> Result<NodeResult>;
}

/// Trigger matching protocol (R3).
#[async_trait]
pub trait Trigger: Send + Sync {
    fn trigger_type(&self) -> &str;
    fn arm(&self, params: &Value) -> Result<()>;
    fn match_payload(&self, params: &Value, payload: &Value) -> Result<Option<Items>>;
}
