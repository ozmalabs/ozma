// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Viewer-bound policy and cancellation operations on a private leased index.
use super::provider_sync::discovery::catalog::compact;
use super::*;
use rusqlite::{
    params, Error::InvalidQuery, OptionalExtension, Result, Transaction, TransactionBehavior,
};
mod jobs;
mod policy;
mod tests;

const OWNER: &str = "viewer:fixture-user-1";
const NOW: &str = "2026-01-01T12:00:00+00:00";
const TRACE: &str = "private/placement-attempts";
const STORAGE: &str = "index/placement";

fn detail(code: u16, message: &str) -> HttpResponse {
    HttpResponse::json(code, &json!({"detail":message}))
}
fn parse(s: &str) -> Result<Value> {
    crate::wire::strict_parse(s).map_err(|_| InvalidQuery)
}
fn decode(s: &str) -> String {
    crate::shadow::percent_decode_query_component(&s.replace('+', "%2B"))
}

pub(super) async fn handle(worker: &Writer, request: HttpRequest, cx: &Cx) -> HttpResponse {
    let auth = authenticated(&request);
    let route = request.route.as_str();
    let opt = matches!(route, OPT_LIST | OPT_PUT);
    let jobs = matches!(route, PLACE_JOBS | PLACE_CANCEL);
    let read = request.method == Method::Get;
    let needed = if read { "read" } else { "write" };
    if auth.auth_method != "jwt"
        || auth.principal_kind != "user"
        || auth.principal_id != "fixture-user-1"
        || request.context.session.is_some()
        || !auth.scopes.iter().any(|s| s == needed || s == "admin")
    {
        let subject = if jobs {
            "Placement jobs"
        } else if opt {
            "Optimization policies"
        } else {
            "Placement policies"
        };
        return detail(
            403,
            &format!("{subject} are not bound to this authenticated user"),
        );
    }
    let unavailable = || detail(503, "Media placement storage is unavailable");
    if read {
        let load = || {
            watches::fence(worker, cx)?;
            let response = worker
                .progress
                .get()
                .ok_or(InvalidQuery)?
                .read_progress(|tx| {
                    if jobs {
                        jobs::list(tx, &request.query)
                    } else {
                        policy::list(tx, opt)
                    }
                })?;
            watches::fence(worker, cx)?;
            Ok::<_, rusqlite::Error>(response)
        };
        return load().unwrap_or_else(|_| unavailable());
    }
    let Ok(bytes) = request.body.bytes().await else {
        return unavailable();
    };
    let save = || -> Result<HttpResponse> {
        watches::fence(worker, cx)?;
        let mut trace = fs::OpenOptions::new()
            .append(true)
            .open(worker.root.join(TRACE))
            .map_err(|_| InvalidQuery)?;
        trace
            .write_all(format!("{route}\n").as_bytes())
            .map_err(|_| InvalidQuery)?;
        let mut db = watches::writable_index()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        watches::fence(worker, cx)?;
        let root = worker.root.join(STORAGE);
        let id = decode(
            request
                .path
                .rsplit('/')
                .nth(usize::from(jobs))
                .ok_or(InvalidQuery)?,
        );
        let response = if jobs {
            jobs::cancel(&tx, &root, &id)?
        } else {
            policy::put(&tx, &root, opt, &id, &bytes)?
        };
        // Python refreshes capacity even when the revision comparison fails.
        watches::commit(worker, cx, tx)?;
        if worker.root.join("lose-response").exists() {
            std::process::exit(LOST);
        }
        Ok(response)
    };
    save().unwrap_or_else(|_| unavailable())
}

fn directory(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(info) if info.is_dir() => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        _ => Err(InvalidQuery),
    }
}
