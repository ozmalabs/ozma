// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Native workflow control plane. The test queue never executes an adapter.
use super::provider_sync::discovery::catalog::compact;
use super::*;
use crate::shadow::query_values;
use rusqlite::{
    params, Error::InvalidQuery, OptionalExtension, Result, Transaction, TransactionBehavior,
};
use sha2::{Digest, Sha256};
mod definition;
mod tests;
mod tuner;

const BASE: &str = "/api/v1/media/workflows/jobs";
const NOW: &str = "2026-01-01T12:00:00+00:00";
const UNTIL: &str = "2026-01-01T12:01:00+00:00";
const MISSING: &str = "Media workflow job not found";
const CHANGED: &str = "Tuner conflict unavailable or changed";
const ATTEMPTS: &str = "private/workflow-attempts";
const QUEUE: &str = "private/workflow-queue";

fn detail(code: u16, message: &str) -> HttpResponse {
    HttpResponse::json(code, &json!({"detail":message}))
}
fn parse(s: &str) -> Result<Value> {
    crate::wire::strict_parse(s).map_err(|_| InvalidQuery)
}
fn digest(s: &str) -> String {
    format!("{:x}", Sha256::digest(s.as_bytes()))
}
fn trace(worker: &Writer, file: &str, line: &str) -> Result<()> {
    let mut out = fs::OpenOptions::new()
        .append(true)
        .open(worker.root.join(file))
        .map_err(|_| InvalidQuery)?;
    out.write_all(format!("{line}\n").as_bytes())
        .map_err(|_| InvalidQuery)
}

pub(super) async fn handle(worker: &Writer, request: HttpRequest, cx: &Cx) -> HttpResponse {
    let auth = authenticated(&request);
    let read = request.method == Method::Get;
    let needed = if read { "read" } else { "write" };
    if auth.auth_method != "jwt"
        || auth.principal_kind != "user"
        || auth.principal_id.trim().is_empty()
        || request.context.session.is_some()
        || !auth.scopes.iter().any(|s| s == needed || s == "admin")
    {
        return detail(
            403,
            "A named viewer identity is required for media workflows",
        );
    }
    let owner = format!("user:{}", auth.principal_id);
    let route = request.route.as_str();
    let segment = request
        .path
        .strip_prefix(BASE)
        .unwrap_or_default()
        .trim_start_matches('/')
        .split('/')
        .next()
        .unwrap_or_default();
    let id = crate::shadow::percent_decode_query_component(&segment.replace('+', "%2B"));
    let unavailable = || detail(503, "Media workflow storage is unavailable");
    if read {
        let load = || {
            watches::fence(worker, cx)?;
            let response = worker
                .progress
                .get()
                .ok_or(InvalidQuery)?
                .read_progress(|tx| {
                    if route == WF_LIST {
                        return list(tx, &owner, &request.query);
                    }
                    Ok(match get(tx, &owner, &id)? {
                        Some(job) => HttpResponse::json(200, &pair(tx, &owner, job)?),
                        None => detail(404, MISSING),
                    })
                })?;
            watches::fence(worker, cx)?;
            Ok::<_, rusqlite::Error>(response)
        };
        return load().unwrap_or_else(|_| unavailable());
    }
    let Ok(bytes) = request.body.bytes().await else {
        return unavailable();
    };
    let body = if matches!(route, WF_SUBMIT | WF_RECONSIDER) {
        let Ok(v) = parse(std::str::from_utf8(&bytes).unwrap_or_default()) else {
            return detail(422, "Invalid workflow body");
        };
        v
    } else {
        Value::Null
    };
    let save = || {
        watches::fence(worker, cx)?;
        trace(worker, ATTEMPTS, route)?;
        let mut db = watches::writable_index()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        watches::fence(worker, cx)?;
        let mut queued = false;
        let response = match route {
            WF_SUBMIT => definition::submit(&tx, &owner, &body)?,
            WF_CANCEL => cancel(&tx, &owner, &id)?,
            WF_RECONSIDER => tuner::reconsider(&tx, &owner, &id, &body)?,
            WF_DISPATCH | WF_RESUME => {
                if !worker.root.join(QUEUE).is_file() {
                    return Ok(detail(503, "Media workflow execution is not configured"));
                }
                let response = execution(&tx, &owner, &id, worker.generation, route == WF_RESUME)?;
                queued = response.status == 202;
                response
            }
            _ => return Err(InvalidQuery),
        };
        // A missed window is a committed change even though dispatch returns 409.
        watches::commit(worker, cx, tx)?;
        if queued {
            trace(worker, QUEUE, &id)?;
        }
        if worker.root.join("lose-response").exists() {
            std::process::exit(LOST);
        }
        Ok(response)
    };
    save().unwrap_or_else(|_| unavailable())
}

fn get(tx: &Transaction, owner: &str, id: &str) -> Result<Option<Value>> {
    let sql = "SELECT payload,revision,idempotency_key,state FROM media_workflow_jobs
               WHERE principal_scope=? AND job_id=?";
    tx.query_row(sql, params![owner, id], |r| {
        let job = parse(&r.get::<_, String>(0)?)?;
        let indexed: String = r.get(3)?;
        if job["principal_scope"] != owner
            || job["workflow"]["principal_scope"] != owner
            || job["job_id"] != id
            || job["revision"] != r.get::<_, i64>(1)?
            || job["idempotency_key"] != r.get::<_, String>(2)?
            || (job["state"] != indexed && job["state"] != "cancelled")
        {
            return Err(InvalidQuery);
        }
        definition::verify(&job)?;
        Ok(job)
    })
    .optional()
}

fn pair(tx: &Transaction, owner: &str, job: Value) -> Result<Value> {
    let reservation = tuner::get(tx, owner, job["job_id"].as_str().ok_or(InvalidQuery)?)?;
    Ok(json!({"job":job,"reservation":reservation}))
}

fn list(tx: &Transaction, owner: &str, query: &str) -> Result<HttpResponse> {
    let state = query_values(query, "state").pop();
    let limit = query_values(query, "limit")
        .pop()
        .unwrap_or_else(|| "100".into());
    let Ok(limit) = limit.trim().parse::<i64>() else {
        return Ok(HttpResponse::json(
            422,
            &json!({"detail":[{"type":"int_parsing","loc":["query","limit"],"msg":"Input should be a valid integer, unable to parse string as an integer","input":limit}]}),
        ));
    };
    if let Some(s) = &state {
        if !matches!(
            s.as_str(),
            "planned" | "running" | "partial" | "failed" | "cancelled" | "completed"
        ) {
            return Ok(detail(
                422,
                &format!("'{s}' is not a valid MediaWorkflowJobState"),
            ));
        }
    }
    if !(1..=500).contains(&limit) {
        return Ok(detail(
            422,
            "Workflow owner and a limit from 1 to 500 are required.",
        ));
    }
    let mut stmt = tx.prepare(
        "SELECT job_id FROM media_workflow_jobs WHERE principal_scope=?1
         AND (?2 IS NULL OR state=?2) ORDER BY updated_at DESC,job_id LIMIT ?3",
    )?;
    let mut jobs = Vec::new();
    for id in stmt.query_map(params![owner, state, limit], |r| r.get::<_, String>(0))? {
        jobs.push(pair(tx, owner, get(tx, owner, &id?)?.ok_or(InvalidQuery)?)?);
    }
    Ok(HttpResponse::json(200, &json!({"jobs":jobs,"limit":limit})))
}

fn cancel(tx: &Transaction, owner: &str, id: &str) -> Result<HttpResponse> {
    let Some(mut job) = get(tx, owner, id)? else {
        return Ok(detail(404, MISSING));
    };
    if job["state"] != "completed" && job["state"] != "cancelled" {
        let rev = job["revision"].as_i64().ok_or(InvalidQuery)?;
        let running = job["state"] == "running";
        if !running {
            job["state"] = json!("cancelled");
        }
        job["cancel_requested"] = json!(true);
        job["updated_at"] = json!(NOW);
        job["revision"] = json!(rev + 1);
        // Python request_media_workflow_cancel leaves the indexed state untouched.
        if tx.execute(
            "UPDATE media_workflow_jobs SET revision=?,updated_at=?,payload=?
             WHERE job_id=? AND principal_scope=? AND revision=?",
            params![rev + 1, NOW, compact(job.clone()), id, owner, rev],
        )? != 1
        {
            return Err(InvalidQuery);
        }
        if let Some(mut r) = tuner::get(tx, owner, id)? {
            if matches!(r["state"].as_str(), Some("scheduled" | "conflict"))
                || (!running && r["state"] == "recording")
            {
                tuner::save(tx, &mut r, "cancelled")?;
            }
        }
    }
    Ok(HttpResponse::json(200, &json!({"job":job})))
}

fn execution(
    tx: &Transaction,
    owner: &str,
    id: &str,
    generation: u64,
    resume: bool,
) -> Result<HttpResponse> {
    let worker = format!("fixture-{generation}");
    let job = get(tx, owner, id)?;
    if !resume {
        let Some(job) = job.as_ref().filter(|j| j["state"] == "planned") else {
            return Ok(detail(404, "Planned media workflow job not found"));
        };
        if job["workflow"]["capture_kind"] == "tuner_record" {
            if let Some(error) = tuner::window(tx, owner, id)? {
                return Ok(error);
            }
        }
    }
    let lease = tx
        .query_row(
            "SELECT owner_id,lease_until FROM media_workflow_worker_leases WHERE job_id=?",
            [id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?;
    let local = lease.as_ref().is_some_and(|(who, _)| who == &worker);
    let busy = lease
        .as_ref()
        .is_some_and(|(_, until)| until.as_str() > NOW);
    if resume {
        // The controller's lease accepts planned/running; resume requires failed/partial.
        // An unsuccessful temporary claim is released before returning.
        if local {
            return Ok(detail(409, "Media workflow already has a local worker"));
        }
        let runnable:bool=tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM media_workflow_jobs WHERE job_id=? AND state IN ('planned','running'))",
            [id],|r|r.get(0),
        )?;
        if busy || !runnable {
            return Ok(detail(409, "Media workflow is leased by another worker"));
        }
        if job.is_some() {
            claim(tx, id, &worker)?;
            tx.execute(
                "DELETE FROM media_workflow_worker_leases WHERE job_id=? AND owner_id=?",
                [id, &worker],
            )?;
        }
        return Ok(detail(
            404,
            "Media workflow job unavailable or not resumable",
        ));
    }
    if local || busy {
        return Ok(detail(409, "Media workflow is already queued or leased"));
    }
    claim(tx, id, &worker)?;
    Ok(HttpResponse::json(
        202,
        &json!({"job":job,"dispatch":"queued"}),
    ))
}

fn claim(tx: &Transaction, id: &str, worker: &str) -> Result<()> {
    tx.execute(
        "INSERT INTO media_workflow_worker_leases(job_id,owner_id,lease_until,revision) VALUES(?,?,?,0)
         ON CONFLICT(job_id) DO UPDATE SET owner_id=excluded.owner_id,
         lease_until=excluded.lease_until,revision=revision+1",
        params![id,worker,UNTIL],
    )?;
    Ok(())
}
