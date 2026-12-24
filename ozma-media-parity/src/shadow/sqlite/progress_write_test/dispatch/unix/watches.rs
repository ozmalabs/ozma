// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Private watchlist and pending movie tables in the same leased fixture index.
use super::*;
use crate::shadow::query_values;
use rusqlite::{
    params, Connection, Error::InvalidQuery, OpenFlags, OptionalExtension, Result, Row,
    Transaction, TransactionBehavior,
};
pub(super) mod movies;
mod tests;

const INDEX: &str = "index/native.sqlite";
const NOW: &str = "2026-01-01T12:00:00+00:00";
const USER: &str = "fixture-user-1";

fn detail(status: u16, message: &str) -> HttpResponse {
    HttpResponse::json(status, &json!({"detail":message}))
}

pub(super) fn fence(worker: &Writer, cx: &Cx) -> Result<()> {
    worker
        .progress
        .get()
        .ok_or(InvalidQuery)?
        .check_files(INDEX)?;
    worker.verified(cx).map_err(|_| InvalidQuery)
}

pub(super) async fn handle(worker: &Writer, request: HttpRequest, cx: &Cx) -> HttpResponse {
    let auth = authenticated(&request);
    let movie = matches!(request.route.as_str(), MOVIE_READ | MOVIE_CANCEL);
    let read = request.method == Method::Get;
    let required = if read { "read" } else { "write" };
    if auth.auth_method != "jwt"
        || auth.principal_kind != "user"
        || auth.principal_id.trim().is_empty()
        || request.context.session.is_some()
        || !auth.scopes.iter().any(|s| s == required || s == "admin")
        || (movie && auth.principal_id != USER)
    {
        return detail(
            403,
            if movie {
                "Movie watches are not bound to this authenticated user"
            } else {
                "A named authenticated user is required for the watchlist"
            },
        );
    }
    let scope = format!("user:{}", auth.principal_id);
    let unavailable = || {
        detail(
            503,
            if movie {
                "Movie watch storage is unavailable"
            } else {
                "Media index is unavailable"
            },
        )
    };
    let result = if read {
        let list = || {
            fence(worker, cx)?;
            let response = worker
                .progress
                .get()
                .ok_or(InvalidQuery)?
                .read_progress(|tx| {
                    if movie {
                        movies::list(tx, &scope)
                    } else {
                        entries(tx, &scope, &request.query)
                    }
                })?;
            fence(worker, cx)?;
            Ok::<_, rusqlite::Error>(response)
        };
        list()
    } else {
        let Ok(bytes) = request.body.bytes().await else {
            return unavailable();
        };
        mutate(worker, cx, |tx| {
            if movie {
                movies::cancel(tx, &request.path)
            } else if request.method == Method::Delete {
                remove(tx, &scope, &request.query)
            } else {
                add(tx, &scope, &bytes)
            }
        })
    };
    result.unwrap_or_else(|_| unavailable())
}

fn mutate(
    worker: &Writer,
    cx: &Cx,
    apply: impl FnOnce(&Transaction) -> Result<HttpResponse>,
) -> Result<HttpResponse> {
    fence(worker, cx)?;
    // Count dispatches independently of affected rows: a replay of a duplicate
    // POST or a second cancellation would otherwise be invisible in SQLite.
    let trace = worker.root.join("private/watch-attempts");
    if trace.exists() {
        fs::OpenOptions::new()
            .append(true)
            .open(trace)
            .and_then(|mut f| f.write_all(b"W"))
            .map_err(|_| InvalidQuery)?;
    }
    let mut db = writable_index()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    fence(worker, cx)?;
    let response = apply(&tx)?;
    if !matches!(response.status, 200 | 201) {
        return Ok(response);
    }
    commit(worker, cx, tx)?;
    if worker.root.join("lose-response").exists() {
        std::process::exit(LOST);
    }
    Ok(response)
}

pub(super) fn writable_index() -> Result<Connection> {
    let db = Connection::open_with_flags(
        INDEX,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(Duration::from_secs(1))?;
    db.pragma_update(None, "trusted_schema", false)?;
    db.pragma_update(None, "foreign_keys", true)?;
    Ok(db)
}

pub(super) fn commit(worker: &Writer, cx: &Cx, tx: Transaction) -> Result<()> {
    if let Ok(dir) = fs::read_to_string(worker.root.join("interrupt")) {
        if !STORES.iter().any(|s| s.2 == dir) {
            return Err(InvalidQuery);
        }
        fs::write(
            worker
                .root
                .join(dir)
                .join(ozma_capability::leases::EPOCH_FILE),
            "99",
        )
        .map_err(|_| InvalidQuery)?;
    }
    fence(worker, cx)?;
    tx.commit()
}

fn entry(row: &Row<'_>) -> Result<Value> {
    Ok(
        json!({"entry_id":row.get::<_,String>(0)?,"work_id":row.get::<_,String>(1)?,
        "title":row.get::<_,String>(2)?,"media_type":row.get::<_,Option<String>>(3)?,"created_at":row.get::<_,String>(4)?}),
    )
}
const SELECT_ENTRY: &str = "SELECT entry_id,work_id,title,media_type,created_at
    FROM media_watchlist_entries WHERE principal_scope=?";

fn entries(tx: &Transaction, scope: &str, query: &str) -> Result<HttpResponse> {
    let mut page = [100i64, 0];
    for (slot, key) in page.iter_mut().zip(["limit", "offset"]) {
        if let Some(raw) = query_values(query, key).pop() {
            match raw.trim().parse::<i64>() {
                Ok(v) => *slot = v,
                Err(e)
                    if matches!(
                        e.kind(),
                        std::num::IntErrorKind::PosOverflow | std::num::IntErrorKind::NegOverflow
                    ) =>
                {
                    *slot = -1
                }
                Err(_) => {
                    return Ok(detail(
                        422,
                        &format!("invalid literal for int() with base 10: '{raw}'"),
                    ))
                }
            }
        }
    }
    let [limit, offset] = page;
    if !(1..=200).contains(&limit) || !(0..=1_000_000).contains(&offset) {
        return Ok(detail(422, "Watchlist scope or page bounds are invalid."));
    }
    let mut stmt = tx.prepare(&format!(
        "{SELECT_ENTRY} ORDER BY created_at,entry_id LIMIT ? OFFSET ?"
    ))?;
    let entries = stmt
        .query_map(params![scope, limit, offset], entry)?
        .collect::<Result<Vec<_>>>()?;
    Ok(HttpResponse::json(
        200,
        &json!({"entries":entries,"limit":limit,"offset":offset}),
    ))
}

fn add(tx: &Transaction, scope: &str, raw: &[u8]) -> Result<HttpResponse> {
    let Ok(body) = serde_json::from_slice::<Value>(raw) else {
        return Ok(detail(400, "Request body must be valid JSON"));
    };
    if !body.as_object().is_some_and(|o| {
        o.keys()
            .all(|k| matches!(k.as_str(), "work_id" | "title" | "media_type"))
    }) {
        return Ok(detail(422, "Watchlist entry fields are invalid"));
    }
    let invalid = || detail(422, "work_id, title, and media_type have invalid types");
    let (Some(work), Some(title)) = (body["work_id"].as_str(), body["title"].as_str()) else {
        return Ok(invalid());
    };
    let (work, title, kind) = (work.trim(), title.trim(), body["media_type"].as_str());
    if kind.is_none() && !body["media_type"].is_null() {
        return Ok(invalid());
    }
    if work.is_empty()
        || work.chars().count() > 256
        || title.is_empty()
        || title.chars().count() > 300
        || !matches!(
            kind,
            None | Some(
                "movie" | "series" | "episode" | "album" | "track" | "book" | "video" | "podcast"
            )
        )
    {
        return Ok(detail(
            422,
            "Watchlist scope, stable work identity, title, or media type is invalid.",
        ));
    }
    let lookup = || {
        tx.query_row(
            &format!("{SELECT_ENTRY} AND work_id=?"),
            params![scope, work],
            entry,
        )
    };
    if let Some(existing) = lookup().optional()? {
        return Ok(HttpResponse::json(
            200,
            &json!({"entry":existing,"created":false}),
        ));
    }
    // Test-only deterministic equivalent of the oracle's injected token_hex.
    let serial: i64 = tx.query_row(
        "UPDATE fixture_watch_sequence SET n=n+1 RETURNING n",
        [],
        |r| r.get(0),
    )?;
    tx.execute(
        "INSERT INTO media_watchlist_entries(principal_scope,entry_id,work_id,title,media_type,created_at)
         VALUES(?,?,?,?,?,?)",
        params![scope,format!("{serial:032x}"),work,title,kind,NOW],
    )?;
    Ok(HttpResponse::json(
        201,
        &json!({"entry":lookup()?,"created":true}),
    ))
}

fn remove(tx: &Transaction, scope: &str, query: &str) -> Result<HttpResponse> {
    let id = query_values(query, "entry_id").pop().unwrap_or_default();
    if id.trim().is_empty() || id.chars().count() > 64 {
        return Ok(detail(422, "entry_id is invalid"));
    }
    let changed = tx.execute(
        "DELETE FROM media_watchlist_entries WHERE principal_scope=? AND entry_id=?",
        params![scope, id],
    )?;
    Ok(if changed == 1 {
        HttpResponse::json(200, &json!({"removed":true}))
    } else {
        detail(404, "Watchlist entry is unavailable")
    })
}
