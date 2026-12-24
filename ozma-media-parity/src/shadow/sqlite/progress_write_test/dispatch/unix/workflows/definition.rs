// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Only the fixture's five-step graph and inert bindings are admitted.
use super::*;

fn normalize(owner: &str, flow: &Value) -> std::result::Result<Value, &'static str> {
    if flow["principal_scope"] != owner {
        return Err("Workflow owner must match the authenticated viewer.");
    }
    if flow.get("version").is_some_and(|v| v != 1) {
        return Err("Unsupported media workflow definition version.");
    }
    let id = flow["workflow_id"].as_str().unwrap_or_default();
    if id.len() > 128
        || !id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Err("Media workflow ID is invalid.");
    }
    if flow["revision"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .is_empty()
    {
        return Err("Media workflow revision and principal scope are required.");
    }
    let unsupported = "Unsupported synthetic workflow definition.";
    let steps = flow["steps"].as_array().ok_or(unsupported)?;
    if steps.is_empty() || steps.len() > 64 {
        return Err("A media workflow must contain 1 to 64 steps.");
    }
    if steps.iter().filter(|s| s["kind"] == "capture").count() != 1 {
        return Err("A capture workflow must contain exactly one capture step.");
    }
    if !steps.iter().any(|s| s["kind"] == "process") {
        return Err("Capture workflows require a distinct processing step.");
    }
    if steps.len() != 5 {
        return Err(unsupported);
    }
    let tuner = match flow["capture_kind"].as_str() {
        Some("tuner_record") => true,
        Some("provider_capture") => false,
        _ => return Err(unsupported),
    };
    let provider = if tuner { "tuner" } else { "fixture" };
    let bindings = json!([{"binding_id":"input","provider":provider,"resource_id":"synthetic-input","scopes":["capture"],"credential_ref":null},
        {"binding_id":"processor","provider":"fixture","resource_id":"synthetic-processor","scopes":["process"],"credential_ref":null}]);
    let mut normalized = flow.clone();
    normalized["version"] = json!(1);
    let supplied = normalized["bindings"].as_array_mut().ok_or(unsupported)?;
    for b in supplied {
        if b.get("credential_ref").is_none() {
            b["credential_ref"] = Value::Null;
        }
    }
    if normalized["bindings"] != bindings || normalized.as_object().ok_or(unsupported)?.len() != 7 {
        return Err(unsupported);
    }
    let mut canonical = Vec::new();
    let mut previous = None;
    for (i, kind) in ["capture", "process", "index", "sharing", "serve"]
        .iter()
        .copied()
        .enumerate()
    {
        let step = &steps[i];
        let action = if i == 0 && tuner {
            "tuner_record"
        } else {
            kind
        };
        let binding = match i {
            0 => Some("input"),
            1 => Some("processor"),
            _ => None,
        };
        let scopes = if i < 2 { vec![kind] } else { vec![] };
        let input: Vec<&str> = previous.into_iter().collect();
        previous = Some(kind);
        let policy = (i == 3).then_some("policy://fixture");
        let mut expected = json!({"step_id":kind,"kind":kind,"action":action,"input_step_ids":input,
            "binding_id":binding,"required_scopes":scopes,"sharing_policy_ref":policy,"config":{},
            "max_input_bytes":0,"max_output_bytes":0,"max_runtime_seconds":0});
        if i < 2 {
            for field in ["max_input_bytes", "max_output_bytes", "max_runtime_seconds"] {
                let n = step
                    .get(field)
                    .map_or(Some(0), Value::as_i64)
                    .ok_or(unsupported)?;
                if n < 0 {
                    return Err("Media workflow resource limits cannot be negative.");
                }
                if n == 0 && field != "max_input_bytes" {
                    return Err("Capture and processing steps require output and runtime limits.");
                }
                expected[field] = json!(n);
            }
            if i == 1 && expected["max_input_bytes"] == 0 {
                return Err("Processing steps require a bounded input size.");
            }
            if step["required_scopes"] != expected["required_scopes"] {
                return Err("A workflow step requests authority beyond its binding.");
            }
        }
        if i == 0 && tuner {
            let cfg = &step["config"];
            if cfg.get("recurrence").is_some() {
                return Err("This tuner profile supports one-off recordings only.");
            }
            if !cfg["duration_seconds"]
                .as_u64()
                .is_some_and(|s| (1..=86400).contains(&s))
            {
                return Err("Tuner recording duration must be from 1 to 86400 seconds.");
            }
            if cfg["channel_id"] != "demo"
                || cfg.as_object().ok_or(unsupported)?.len() != 3
                || tuner::times(cfg).is_err()
            {
                return Err(unsupported);
            }
            expected["config"] = cfg.clone();
        }
        if step["config"].get("token").is_some() {
            return Err("Workflow configuration cannot contain credential material.");
        }
        let mut actual = json!({"input_step_ids":[],"binding_id":null,"required_scopes":[],"sharing_policy_ref":null,"config":{},"max_input_bytes":0,"max_output_bytes":0,"max_runtime_seconds":0});
        actual
            .as_object_mut()
            .unwrap()
            .extend(step.as_object().ok_or(unsupported)?.clone());
        if actual != expected {
            return Err(unsupported);
        }
        canonical.push(expected);
    }
    normalized["steps"] = Value::Array(canonical);
    Ok(normalized)
}

fn key(flow: &Value, trigger: &str) -> String {
    digest(&compact(
        json!({"workflow_id":flow["workflow_id"],"revision":flow["revision"],"principal_scope":flow["principal_scope"],"trigger_key":trigger}),
    ))
}

pub(super) fn verify(job: &Value) -> Result<()> {
    let owner = job["principal_scope"].as_str().ok_or(InvalidQuery)?;
    let flow = normalize(owner, &job["workflow"]).map_err(|_| InvalidQuery)?;
    let key = key(&flow, job["trigger_key"].as_str().ok_or(InvalidQuery)?);
    if job.as_object().ok_or(InvalidQuery)?.len() != 13
        || !job["cancel_requested"].is_boolean()
        || !job["error"].is_null()
        || job["workflow"] != flow
        || job["idempotency_key"] != key
        || job["job_id"] != key[..32]
        || job["checkpoints"] != json!([])
        || job["next_step"] != 0
    {
        return Err(InvalidQuery);
    }
    Ok(())
}

pub(super) fn submit(tx: &Transaction, owner: &str, body: &Value) -> Result<HttpResponse> {
    if !body.as_object().is_some_and(|o| o.len() == 2)
        || !body["workflow"].is_object()
        || !body["trigger_key"].is_string()
    {
        // The controller raises before importing its local CatalogError.
        return Ok(HttpResponse::new(500, b"Internal Server Error".to_vec())
            .header("content-type", "text/plain; charset=utf-8"));
    }
    let flow = match normalize(owner, &body["workflow"]) {
        Ok(v) => v,
        Err(msg) => return Ok(detail(422, msg)),
    };
    let trigger = body["trigger_key"].as_str().ok_or(InvalidQuery)?;
    if trigger.trim().is_empty() || trigger.chars().count() > 256 {
        return Ok(detail(422, "Workflow trigger key is required and bounded."));
    }
    let key = key(&flow, trigger);
    let id = &key[..32];
    let job = if let Some(old) = get(tx, owner, id)? {
        if old["workflow"] != flow || old["trigger_key"] != trigger {
            return Ok(detail(409, "Media workflow conflicts with existing state"));
        }
        old
    } else {
        let job = json!({"job_id":id,"idempotency_key":key,"principal_scope":owner,"workflow":flow,"trigger_key":trigger,
            "state":"planned","next_step":0,"checkpoints":[],"cancel_requested":false,"revision":0,"error":null,"created_at":NOW,"updated_at":NOW});
        tx.execute("INSERT INTO media_workflow_jobs(job_id,idempotency_key,principal_scope,state,revision,updated_at,payload)
            VALUES(?,?,?,'planned',0,?,?)",params![id,key,owner,NOW,compact(job.clone())])?;
        job
    };
    if flow["capture_kind"] == "tuner_record" && tuner::get(tx, owner, id)?.is_none() {
        if job["state"] != "planned" {
            return Ok(detail(409, "Media workflow conflicts with existing state"));
        }
        tuner::reserve(tx, owner, id, &flow["steps"][0]["config"])?;
    }
    Ok(HttpResponse::json(202, &pair(tx, owner, job)?))
}
