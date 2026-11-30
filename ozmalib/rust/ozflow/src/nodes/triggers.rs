use crate::cron::CronExpr;
use crate::error::{OzflowError, Result};
use crate::model::{Items, NodeResult};
use crate::node::{NodeContext, NodeType, ParamField, ParamSchema, ParamType, Trigger};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};

/// `webhook` trigger (R3).
pub struct WebhookTrigger;

#[async_trait]
impl Trigger for WebhookTrigger {
    fn trigger_type(&self) -> &str {
        "webhook"
    }

    fn arm(&self, params: &Value) -> Result<()> {
        if let Some(tok) = params.get("path_token").and_then(|v| v.as_str()) {
            if tok.trim().is_empty() {
                return Err(OzflowError::Validation(
                    "webhook path_token must not be empty".to_string(),
                ));
            }
        }
        Ok(())
    }

    fn match_payload(&self, params: &Value, payload: &Value) -> Result<Option<Items>> {
        if let Some(expected_token) = params.get("path_token").and_then(|v| v.as_str()) {
            let actual = payload
                .get("path_token")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if actual != expected_token {
                return Ok(None);
            }
        }
        let body = payload.get("body").cloned().unwrap_or_else(|| payload.clone());
        Ok(Some(payload_to_items(body)))
    }
}

#[async_trait]
impl NodeType for WebhookTrigger {
    fn name(&self) -> &str {
        "webhook"
    }

    fn is_trigger(&self) -> bool {
        true
    }

    fn params_schema(&self) -> ParamSchema {
        ParamSchema::new(vec![
            ParamField::optional("path_token", ParamType::String),
            ParamField::optional("secret", ParamType::String),
        ])
    }

    async fn run(&self, items: Items, ctx: &NodeContext) -> Result<NodeResult> {
        let out = if items.is_empty() {
            payload_to_items(ctx.event.clone())
        } else {
            items
        };
        Ok(NodeResult::new(out))
    }
}

/// `schedule` trigger (R3) backed by pure-Rust 5-field cron matcher.
pub struct ScheduleTrigger;

#[async_trait]
impl Trigger for ScheduleTrigger {
    fn trigger_type(&self) -> &str {
        "schedule"
    }

    fn arm(&self, params: &Value) -> Result<()> {
        let expr = params
            .get("cron")
            .and_then(|v| v.as_str())
            .ok_or_else(|| OzflowError::Validation("schedule trigger missing 'cron'".to_string()))?;
        CronExpr::parse(expr)?;
        Ok(())
    }

    fn match_payload(&self, params: &Value, payload: &Value) -> Result<Option<Items>> {
        let expr = params
            .get("cron")
            .and_then(|v| v.as_str())
            .ok_or_else(|| OzflowError::Validation("schedule trigger missing 'cron'".to_string()))?;
        let cron = CronExpr::parse(expr)?;

        let ts_str = payload
            .get("timestamp")
            .and_then(|v| v.as_str())
            .ok_or_else(|| OzflowError::Validation("schedule payload missing 'timestamp'".to_string()))?;
        let dt = DateTime::parse_from_rfc3339(ts_str)
            .map_err(|e| OzflowError::Validation(format!("invalid schedule timestamp: {e}")))?
            .with_timezone(&Utc);

        if cron.matches(dt) {
            Ok(Some(vec![json!({ "scheduled_at": dt.to_rfc3339() })]))
        } else {
            Ok(None)
        }
    }
}

#[async_trait]
impl NodeType for ScheduleTrigger {
    fn name(&self) -> &str {
        "schedule"
    }

    fn is_trigger(&self) -> bool {
        true
    }

    fn params_schema(&self) -> ParamSchema {
        ParamSchema::new(vec![
            ParamField::required("cron", ParamType::String),
            ParamField::optional("tz", ParamType::String),
        ])
    }

    async fn run(&self, items: Items, ctx: &NodeContext) -> Result<NodeResult> {
        let out = if items.is_empty() {
            payload_to_items(ctx.event.clone())
        } else {
            items
        };
        Ok(NodeResult::new(out))
    }
}

/// `manual` trigger (R3).
pub struct ManualTrigger;

#[async_trait]
impl Trigger for ManualTrigger {
    fn trigger_type(&self) -> &str {
        "manual"
    }

    fn arm(&self, _params: &Value) -> Result<()> {
        Ok(())
    }

    fn match_payload(&self, _params: &Value, payload: &Value) -> Result<Option<Items>> {
        Ok(Some(payload_to_items(payload.clone())))
    }
}

#[async_trait]
impl NodeType for ManualTrigger {
    fn name(&self) -> &str {
        "manual"
    }

    fn is_trigger(&self) -> bool {
        true
    }

    fn params_schema(&self) -> ParamSchema {
        ParamSchema::default()
    }

    async fn run(&self, items: Items, ctx: &NodeContext) -> Result<NodeResult> {
        let out = if items.is_empty() {
            payload_to_items(ctx.event.clone())
        } else {
            items
        };
        Ok(NodeResult::new(out))
    }
}

fn payload_to_items(payload: Value) -> Items {
    match payload {
        Value::Null => vec![json!({})],
        Value::Array(arr) => arr,
        Value::Object(_) => vec![payload],
        other => vec![json!({ "value": other })],
    }
}
