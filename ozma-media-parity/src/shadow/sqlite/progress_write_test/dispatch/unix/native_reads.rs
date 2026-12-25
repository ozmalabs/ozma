// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Remaining native reads. The only provider is an inert, private test double.
use super::*;
use crate::shadow::query_values;
use rusqlite::{params, Error::InvalidQuery, OptionalExtension, Result, Transaction};
pub(super) mod artwork;
mod providers;
mod tests;

const USER: &str = "fixture-user-1";
const OWNER: &str = "viewer:fixture-user-1";
const TRACE: &str = "private/read-calls";
const FAKE: &str = "private/read-providers.json";
const ART_ROOT: &str = "index/artwork";

fn detail(code: u16, message: &str) -> HttpResponse {
    HttpResponse::json(code, &json!({"detail":message}))
}
fn param(query: &str, key: &str) -> Option<String> {
    query_values(query, key).pop()
}

pub(super) fn handle(worker: &Writer, request: HttpRequest, cx: &Cx) -> HttpResponse {
    let auth = authenticated(&request);
    let route = request.route.as_str();
    let admin = auth.scopes.iter().any(|s| s == "admin");
    if auth.auth_method != "jwt"
        || auth.principal_kind != "user"
        || auth.principal_id.trim().is_empty()
        || request.context.session.is_some()
        || (!admin && (route == HEALTH || !auth.scopes.iter().any(|s| s == "read")))
    {
        return detail(403, "Named JWT with the required scope is required");
    }
    if auth.principal_id != USER && !matches!(route, HEALTH | ACQUISITIONS) {
        let subject = match route {
            ARTWORK => "Catalog",
            SEERR => "Seerr discovery",
            _ => "Media router",
        };
        return detail(
            403,
            &format!("{subject} is not bound to this authenticated user"),
        );
    }
    let read = || {
        watches::fence(worker, cx)?;
        let index = worker.progress.get().ok_or(InvalidQuery)?;
        let response = match route {
            ACQUISITIONS => {
                index.read_progress(|tx| acquisitions(tx, &auth.principal_id, &request.query))?
            }
            ARTWORK => index.read_progress(|tx| artwork::get(tx, &worker.root, &request.path))?,
            _ => providers::get(worker, route, &request.query)?,
        };
        watches::fence(worker, cx)?;
        Ok::<_, rusqlite::Error>(response)
    };
    read().unwrap_or_else(|_| {
        detail(
            503,
            match route {
                ACQUISITIONS => "Acquisition storage is unavailable",
                ARTWORK => "Media artwork is unavailable",
                SEERR => "Media catalog projection is unavailable",
                _ => "Media router is not configured",
            },
        )
    })
}

fn acquisitions(tx: &Transaction, user: &str, query: &str) -> Result<HttpResponse> {
    let raw = param(query, "limit").unwrap_or_else(|| "100".into());
    let Ok(limit) = raw.trim().parse::<i64>() else {
        return Ok(detail(
            422,
            &format!("invalid literal for int() with base 10: '{raw}'"),
        ));
    };
    if !(1..=1000).contains(&limit) {
        return Ok(detail(422, "Acquisition scope or result limit is invalid."));
    }
    let work = param(query, "work_id");
    if work.as_ref().is_some_and(|s| s.trim().is_empty()) {
        return Ok(detail(422, "Acquisition work identity cannot be empty."));
    }
    let records = watches::movies::records(tx, &format!("user:{user}"), work.as_deref(), limit)?;
    Ok(HttpResponse::json(200, &json!({"acquisitions":records})))
}
