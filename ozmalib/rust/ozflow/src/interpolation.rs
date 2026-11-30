use serde_json::{Map, Value};
use std::collections::HashMap;

/// Workflow metadata exposed to `$workflow.<field>` interpolation.
#[derive(Debug, Clone)]
pub struct WorkflowMeta<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub enabled: bool,
}

/// Evaluation context for template interpolation.
#[derive(Debug, Clone)]
pub struct InterpolationContext<'a> {
    pub json: &'a Value,
    pub event: &'a Value,
    pub workflow: WorkflowMeta<'a>,
    pub vars: &'a HashMap<String, Value>,
}

/// Resolve a dot-separated path (e.g. `user.profile.name` or `items.0.id`) against a JSON value.
pub fn resolve_path<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    if path.is_empty() {
        return Some(root);
    }
    let mut cur = root;
    for segment in path.split('.') {
        match cur {
            Value::Object(map) => {
                cur = map.get(segment)?;
            }
            Value::Array(arr) => {
                let idx: usize = segment.parse().ok()?;
                cur = arr.get(idx)?;
            }
            _ => return None,
        }
    }
    Some(cur)
}

fn value_to_string(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn lookup_token(token: &str, ctx: &InterpolationContext<'_>) -> Option<Value> {
    if let Some(path) = token.strip_prefix("$json.") {
        return resolve_path(ctx.json, path).cloned();
    }
    if token == "$json" {
        return Some(ctx.json.clone());
    }
    if let Some(path) = token.strip_prefix("$event.") {
        return resolve_path(ctx.event, path).cloned();
    }
    if token == "$event" {
        return Some(ctx.event.clone());
    }
    if let Some(field) = token.strip_prefix("$workflow.") {
        return match field {
            "id" => Some(Value::String(ctx.workflow.id.to_string())),
            "name" => Some(Value::String(ctx.workflow.name.to_string())),
            "enabled" => Some(Value::Bool(ctx.workflow.enabled)),
            _ => None,
        };
    }
    if let Some(var_val) = ctx.vars.get(token) {
        return Some(var_val.clone());
    }
    resolve_path(ctx.json, token).cloned()
}

fn is_path_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-'
}

/// Interpolate `{var}`, `$json.<path>`, `$event.<path>`, and `$workflow.<field>` inside a string.
pub fn interpolate_string(template: &str, ctx: &InterpolationContext<'_>) -> String {
    let mut out = String::with_capacity(template.len());
    let chars: Vec<char> = template.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        if chars[i] == '{' {
            if let Some(close_rel) = chars[i + 1..].iter().position(|&c| c == '}') {
                let inner: String = chars[i + 1..i + 1 + close_rel].iter().collect();
                let trimmed = inner.trim();
                if !trimmed.is_empty() && !trimmed.contains('{') {
                    if let Some(val) = lookup_token(trimmed, ctx) {
                        out.push_str(&value_to_string(&val));
                    }
                    i += close_rel + 2;
                    continue;
                }
            }
        } else if chars[i] == '$' {
            let rest: String = chars[i..].iter().collect();
            if rest.starts_with("$json.")
                || rest.starts_with("$event.")
                || rest.starts_with("$workflow.")
            {
                let mut end = i + 1;
                while end < chars.len() && is_path_char(chars[end]) {
                    end += 1;
                }
                // Trim trailing dot if followed by sentence punctuation.
                while end > i + 1 && chars[end - 1] == '.' {
                    end -= 1;
                }
                let token: String = chars[i..end].iter().collect();
                if let Some(val) = lookup_token(&token, ctx) {
                    out.push_str(&value_to_string(&val));
                }
                i = end;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }

    out
}

fn is_exact_token(s: &str) -> Option<&str> {
    let trimmed = s.trim();
    if trimmed.starts_with('{') && trimmed.ends_with('}') && !trimmed[1..trimmed.len() - 1].contains('}') {
        let inner = trimmed[1..trimmed.len() - 1].trim();
        if !inner.is_empty() && !inner.contains('{') {
            return Some(inner);
        }
    }
    if (trimmed.starts_with("$json.")
        || trimmed.starts_with("$event.")
        || trimmed.starts_with("$workflow."))
        && trimmed[1..].chars().all(is_path_char)
        && !trimmed.ends_with('.')
    {
        return Some(trimmed);
    }
    None
}

/// Recursively interpolate a `serde_json::Value`.
/// If a string is an exact single expression (e.g. `"$json.count"` or `"{flag}"`),
/// its native JSON type is preserved.
pub fn interpolate_value(val: &Value, ctx: &InterpolationContext<'_>) -> Value {
    match val {
        Value::String(s) => {
            if let Some(token) = is_exact_token(s) {
                lookup_token(token, ctx).unwrap_or(Value::Null)
            } else {
                Value::String(interpolate_string(s, ctx))
            }
        }
        Value::Array(arr) => {
            Value::Array(arr.iter().map(|v| interpolate_value(v, ctx)).collect())
        }
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(k.clone(), interpolate_value(v, ctx));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}
