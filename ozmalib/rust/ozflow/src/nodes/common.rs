use crate::error::{OzflowError, Result};
use crate::interpolation::resolve_path;
use crate::model::{Items, NodeResult};
use crate::node::{NodeContext, NodeType, ParamField, ParamSchema, ParamType};
use async_trait::async_trait;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::time::Duration;

const MAX_CODE_BUDGET_MS: u64 = 5000;

/// `http_request` common node (R3).
pub struct HttpRequestNode {
    client: reqwest::Client,
}

impl HttpRequestNode {
    pub fn new() -> Self {
        Self {
            client: reqwest::Client::new(),
        }
    }
}

impl Default for HttpRequestNode {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl NodeType for HttpRequestNode {
    fn name(&self) -> &str {
        "http_request"
    }

    fn params_schema(&self) -> ParamSchema {
        ParamSchema::new(vec![
            ParamField::required("url", ParamType::String),
            ParamField::optional("method", ParamType::String),
            ParamField::optional("headers", ParamType::Object),
            ParamField::optional("body", ParamType::Any),
            ParamField::optional("timeout_ms", ParamType::Integer),
        ])
    }

    async fn run(&self, items: Items, ctx: &NodeContext) -> Result<NodeResult> {
        let url_tmpl = ctx
            .params
            .get("url")
            .and_then(|v| v.as_str())
            .ok_or_else(|| OzflowError::SchemaMismatch {
                node_id: ctx.node_id.clone(),
                message: "missing 'url'".to_string(),
            })?;
        let method_str = ctx
            .params
            .get("method")
            .and_then(|v| v.as_str())
            .unwrap_or("GET")
            .to_ascii_uppercase();
        let timeout_ms = ctx
            .params
            .get("timeout_ms")
            .and_then(|v| v.as_u64())
            .unwrap_or(10_000);

        let method = reqwest::Method::from_bytes(method_str.as_bytes()).map_err(|e| {
            OzflowError::NodeExecution {
                node_id: ctx.node_id.clone(),
                message: format!("invalid HTTP method '{method_str}': {e}"),
            }
        })?;

        let input_items = if items.is_empty() {
            vec![json!({})]
        } else {
            items
        };

        let mut out = Vec::with_capacity(input_items.len());
        for item in &input_items {
            let url = ctx.interpolate_str(url_tmpl, item).await;
            ctx.ssrf_guard.check_url(&url)?;

            let mut req = self
                .client
                .request(method.clone(), &url)
                .timeout(Duration::from_millis(timeout_ms));

            if let Some(headers) = ctx.params.get("headers").and_then(|v| v.as_object()) {
                for (k, v) in headers {
                    if let Some(s) = v.as_str() {
                        let resolved = ctx.interpolate_str(s, item).await;
                        req = req.header(k.as_str(), resolved);
                    }
                }
            }

            if let Some(body_tmpl) = ctx.params.get("body") {
                if !body_tmpl.is_null() {
                    let body = ctx.interpolate_value(body_tmpl, item).await;
                    req = req.json(&body);
                }
            }

            let resp = req.send().await.map_err(|e| OzflowError::NodeExecution {
                node_id: ctx.node_id.clone(),
                message: format!("http_request failed: {e}"),
            })?;

            let status = resp.status().as_u16();
            let text = resp.text().await.map_err(|e| OzflowError::NodeExecution {
                node_id: ctx.node_id.clone(),
                message: format!("failed reading response body: {e}"),
            })?;
            let parsed_body: Value =
                serde_json::from_str(&text).unwrap_or_else(|_| Value::String(text));

            let mut obj = item.as_object().cloned().unwrap_or_default();
            obj.insert("status".to_string(), json!(status));
            obj.insert("body".to_string(), parsed_body);
            out.push(Value::Object(obj));
        }

        Ok(NodeResult::new(out))
    }
}

/// `if` conditional branching node (R3).
pub struct IfNode;

#[async_trait]
impl NodeType for IfNode {
    fn name(&self) -> &str {
        "if"
    }

    fn params_schema(&self) -> ParamSchema {
        ParamSchema::new(vec![
            ParamField::required("field", ParamType::String),
            ParamField::optional("op", ParamType::String),
            ParamField::optional("value", ParamType::Any),
        ])
    }

    async fn run(&self, items: Items, ctx: &NodeContext) -> Result<NodeResult> {
        let field = ctx
            .params
            .get("field")
            .and_then(|v| v.as_str())
            .ok_or_else(|| OzflowError::SchemaMismatch {
                node_id: ctx.node_id.clone(),
                message: "missing 'field'".to_string(),
            })?;
        let op = ctx
            .params
            .get("op")
            .and_then(|v| v.as_str())
            .unwrap_or("eq");
        let expected_tmpl = ctx.params.get("value").cloned().unwrap_or(Value::Null);

        let mut true_items = Vec::new();
        let mut false_items = Vec::new();

        for item in items {
            let lhs = eval_field(&item, field, ctx).await;
            let rhs = ctx.interpolate_value(&expected_tmpl, &item).await;
            if compare_values(lhs.as_ref(), op, &rhs) {
                true_items.push(item);
            } else {
                false_items.push(item);
            }
        }

        let mut outputs = HashMap::new();
        outputs.insert("true".to_string(), true_items);
        outputs.insert("false".to_string(), false_items);
        Ok(NodeResult::with_outputs(outputs))
    }
}

/// `switch` multi-branch routing node (R3).
pub struct SwitchNode;

#[async_trait]
impl NodeType for SwitchNode {
    fn name(&self) -> &str {
        "switch"
    }

    fn params_schema(&self) -> ParamSchema {
        ParamSchema::new(vec![
            ParamField::required("field", ParamType::String),
            ParamField::required("cases", ParamType::Object),
            ParamField::optional("default", ParamType::String),
        ])
    }

    async fn run(&self, items: Items, ctx: &NodeContext) -> Result<NodeResult> {
        let field = ctx
            .params
            .get("field")
            .and_then(|v| v.as_str())
            .ok_or_else(|| OzflowError::SchemaMismatch {
                node_id: ctx.node_id.clone(),
                message: "missing 'field'".to_string(),
            })?;
        let cases = ctx
            .params
            .get("cases")
            .and_then(|v| v.as_object())
            .ok_or_else(|| OzflowError::SchemaMismatch {
                node_id: ctx.node_id.clone(),
                message: "missing 'cases' object".to_string(),
            })?;
        let default_branch = ctx
            .params
            .get("default")
            .and_then(|v| v.as_str())
            .unwrap_or("default");

        let mut outputs: HashMap<String, Items> = HashMap::new();
        for branch_name in cases.keys() {
            outputs.insert(branch_name.clone(), Vec::new());
        }
        outputs.entry(default_branch.to_string()).or_default();

        for item in items {
            let lhs = eval_field(&item, field, ctx).await;
            let mut matched_branch: Option<String> = None;
            for (branch_name, case_val) in cases {
                let resolved_case = ctx.interpolate_value(case_val, &item).await;
                if lhs.as_ref() == Some(&resolved_case) {
                    matched_branch = Some(branch_name.clone());
                    break;
                }
            }
            let target = matched_branch.unwrap_or_else(|| default_branch.to_string());
            outputs.entry(target).or_default().push(item);
        }

        Ok(NodeResult::with_outputs(outputs))
    }
}

/// `set_variable` node (R3).
pub struct SetVariableNode;

#[async_trait]
impl NodeType for SetVariableNode {
    fn name(&self) -> &str {
        "set_variable"
    }

    fn params_schema(&self) -> ParamSchema {
        ParamSchema::new(vec![
            ParamField::required("name", ParamType::String),
            ParamField::required("value", ParamType::Any),
        ])
    }

    async fn run(&self, items: Items, ctx: &NodeContext) -> Result<NodeResult> {
        let name = ctx
            .params
            .get("name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| OzflowError::SchemaMismatch {
                node_id: ctx.node_id.clone(),
                message: "missing 'name'".to_string(),
            })?;
        let val_tmpl = ctx
            .params
            .get("value")
            .cloned()
            .ok_or_else(|| OzflowError::SchemaMismatch {
                node_id: ctx.node_id.clone(),
                message: "missing 'value'".to_string(),
            })?;

        let input_items = if items.is_empty() {
            vec![json!({})]
        } else {
            items
        };

        let mut out = Vec::with_capacity(input_items.len());
        for item in input_items {
            let resolved = ctx.interpolate_value(&val_tmpl, &item).await;
            ctx.vars
                .write()
                .await
                .insert(name.to_string(), resolved.clone());

            let mut obj = item.as_object().cloned().unwrap_or_default();
            obj.insert(name.to_string(), resolved);
            out.push(Value::Object(obj));
        }

        Ok(NodeResult::new(out))
    }
}

/// `delay` node (R3) with cancellation awareness.
pub struct DelayNode;

#[async_trait]
impl NodeType for DelayNode {
    fn name(&self) -> &str {
        "delay"
    }

    fn params_schema(&self) -> ParamSchema {
        ParamSchema::new(vec![
            ParamField::optional("ms", ParamType::Integer),
            ParamField::optional("seconds", ParamType::Number),
        ])
    }

    async fn run(&self, items: Items, ctx: &NodeContext) -> Result<NodeResult> {
        let ms = if let Some(ms) = ctx.params.get("ms").and_then(|v| v.as_u64()) {
            ms
        } else if let Some(secs) = ctx.params.get("seconds").and_then(|v| v.as_f64()) {
            (secs.max(0.0) * 1000.0) as u64
        } else {
            0
        };

        if ms > 0 {
            let mut cancel_rx = ctx.cancel_rx.clone();
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(ms)) => {}
                _ = cancel_rx.changed() => {
                    if *cancel_rx.borrow() {
                        return Err(OzflowError::Cancelled);
                    }
                }
            }
        }

        Ok(NodeResult::new(items))
    }
}

/// `notify` node (R3) delegating to host `Notifier`.
pub struct NotifyNode;

#[async_trait]
impl NodeType for NotifyNode {
    fn name(&self) -> &str {
        "notify"
    }

    fn params_schema(&self) -> ParamSchema {
        ParamSchema::new(vec![
            ParamField::required("destination", ParamType::String),
            ParamField::required("message", ParamType::String),
            ParamField::optional("payload", ParamType::Any),
        ])
    }

    async fn run(&self, items: Items, ctx: &NodeContext) -> Result<NodeResult> {
        let notifier = ctx.notifier.as_ref().ok_or_else(|| {
            OzflowError::Host("notify node requires a host Notifier".to_string())
        })?;
        let dest_tmpl = ctx
            .params
            .get("destination")
            .and_then(|v| v.as_str())
            .ok_or_else(|| OzflowError::SchemaMismatch {
                node_id: ctx.node_id.clone(),
                message: "missing 'destination'".to_string(),
            })?;
        let msg_tmpl = ctx
            .params
            .get("message")
            .and_then(|v| v.as_str())
            .ok_or_else(|| OzflowError::SchemaMismatch {
                node_id: ctx.node_id.clone(),
                message: "missing 'message'".to_string(),
            })?;
        let payload_tmpl = ctx
            .params
            .get("payload")
            .cloned()
            .unwrap_or_else(|| Value::Object(Map::new()));

        let input_items = if items.is_empty() {
            vec![json!({})]
        } else {
            items
        };

        let mut out = Vec::with_capacity(input_items.len());
        for item in input_items {
            let dest = ctx.interpolate_str(dest_tmpl, &item).await;
            let msg = ctx.interpolate_str(msg_tmpl, &item).await;
            let payload = ctx.interpolate_value(&payload_tmpl, &item).await;
            let receipt = notifier.notify(&dest, &msg, payload).await?;

            let mut obj = item.as_object().cloned().unwrap_or_default();
            obj.insert("notify_receipt".to_string(), receipt);
            out.push(Value::Object(obj));
        }

        Ok(NodeResult::new(out))
    }
}

/// `code` node (R3) delegating to host `CodeRunner` with a 5s CPU/wall budget.
pub struct CodeNode;

#[async_trait]
impl NodeType for CodeNode {
    fn name(&self) -> &str {
        "code"
    }

    fn params_schema(&self) -> ParamSchema {
        ParamSchema::new(vec![
            ParamField::required("code", ParamType::String),
            ParamField::optional("timeout_ms", ParamType::Integer),
        ])
    }

    async fn run(&self, items: Items, ctx: &NodeContext) -> Result<NodeResult> {
        let runner = ctx.code_runner.as_ref().ok_or_else(|| {
            OzflowError::Host("code node requires a host CodeRunner".to_string())
        })?;
        let code = ctx
            .params
            .get("code")
            .and_then(|v| v.as_str())
            .ok_or_else(|| OzflowError::SchemaMismatch {
                node_id: ctx.node_id.clone(),
                message: "missing 'code'".to_string(),
            })?;
        let requested_ms = ctx
            .params
            .get("timeout_ms")
            .and_then(|v| v.as_u64())
            .unwrap_or(MAX_CODE_BUDGET_MS);
        let budget_ms = requested_ms.min(MAX_CODE_BUDGET_MS);

        let result_items = tokio::time::timeout(
            Duration::from_millis(budget_ms),
            runner.run_code(code, items, budget_ms),
        )
        .await
        .map_err(|_| OzflowError::NodeExecution {
            node_id: ctx.node_id.clone(),
            message: format!("code execution exceeded {budget_ms}ms budget"),
        })??;

        Ok(NodeResult::new(result_items))
    }
}

async fn eval_field(item: &Value, field: &str, ctx: &NodeContext) -> Option<Value> {
    if let Some(path) = field.strip_prefix("$json.") {
        return resolve_path(item, path).cloned();
    }
    if let Some(path) = field.strip_prefix("$event.") {
        return resolve_path(&ctx.event, path).cloned();
    }
    if let Some(wf_field) = field.strip_prefix("$workflow.") {
        return match wf_field {
            "id" => Some(Value::String(ctx.workflow_id.clone())),
            "name" => Some(Value::String(ctx.workflow_name.clone())),
            "enabled" => Some(Value::Bool(ctx.workflow_enabled)),
            _ => None,
        };
    }
    if let Some(v) = resolve_path(item, field) {
        return Some(v.clone());
    }
    ctx.vars.read().await.get(field).cloned()
}

fn compare_values(lhs: Option<&Value>, op: &str, rhs: &Value) -> bool {
    match op {
        "exists" => matches!(lhs, Some(v) if !v.is_null()),
        "eq" => lhs == Some(rhs),
        "neq" => lhs != Some(rhs),
        "gt" => numeric_cmp(lhs, rhs).map(|o| o.is_gt()).unwrap_or(false),
        "gte" => numeric_cmp(lhs, rhs).map(|o| o.is_ge()).unwrap_or(false),
        "lt" => numeric_cmp(lhs, rhs).map(|o| o.is_lt()).unwrap_or(false),
        "lte" => numeric_cmp(lhs, rhs).map(|o| o.is_le()).unwrap_or(false),
        "contains" => match (lhs, rhs) {
            (Some(Value::String(a)), Value::String(b)) => a.contains(b.as_str()),
            (Some(Value::Array(arr)), needle) => arr.contains(needle),
            _ => false,
        },
        _ => false,
    }
}

fn numeric_cmp(lhs: Option<&Value>, rhs: &Value) -> Option<std::cmp::Ordering> {
    let a = lhs?.as_f64()?;
    let b = rhs.as_f64()?;
    a.partial_cmp(&b)
}
