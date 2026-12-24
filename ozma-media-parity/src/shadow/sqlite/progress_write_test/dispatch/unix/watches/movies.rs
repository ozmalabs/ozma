// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! The synthetic VoiceConfig is an identity tuple only. No provider clients.
use super::*;
use std::collections::HashMap;

const CONFIG: &str =
    r#"["http://127.0.0.1:5055", 7, "http://127.0.0.1:8096", "jf-7", "private/unconnected.sock"]"#;
const ACTIVE: &str = "status NOT IN ('done','expired','cancelled','rejected')";

pub(in super::super) fn records(
    tx: &Transaction,
    scope: &str,
    work: Option<&str>,
    limit: i64,
) -> Result<Vec<Value>> {
    let mut records = Vec::new();
    let mut stmt = tx.prepare(
        "SELECT acquisition_id,payload,work_id FROM media_acquisition_records
        WHERE principal_scope=?1 AND (?2 IS NULL OR work_id=?2) ORDER BY updated_at DESC,acquisition_id LIMIT ?3",
    )?;
    let mut rows = stmt.query(params![scope, work, limit])?;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let record =
            crate::wire::strict_parse(&row.get::<_, String>(1)?).map_err(|_| InvalidQuery)?;
        let time = |key: &str| {
            chrono::DateTime::parse_from_rfc3339(record[key].as_str().ok_or(InvalidQuery)?)
                .map_err(|_| InvalidQuery)
        };
        let request = &record["provider_request_id"];
        if record["principal_scope"] != scope
            || record["acquisition_id"] != id
            || record["work_id"] != row.get::<_, String>(2)?
            || record["provider"] != "seerr"
            || !matches!(
                record["state"].as_str(),
                Some(
                    "submitting"
                        | "accepted"
                        | "queued"
                        | "imported"
                        | "playable"
                        | "unknown"
                        | "rejected"
                )
            )
            || time("created_at")? > time("updated_at")?
            || (!request.is_null()
                && !request
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty() && s.chars().count() <= 128))
        {
            return Err(InvalidQuery);
        }
        records.push(json!({"acquisition_id":id,"work_id":record["work_id"],"created_at":record["created_at"],
            "state":record["state"],"provider":record["provider"],"provider_request_id":request,"updated_at":record["updated_at"]}));
    }
    Ok(records)
}

fn movie(row: &Row<'_>) -> Result<Value> {
    let id: String = row.get(0)?;
    let data = crate::wire::strict_parse(&row.get::<_, String>(1)?).map_err(|_| InvalidQuery)?;
    let status: String = row.get(2)?;
    if data["occurrence"] != id || !data["title"].is_string() || !data["year"].is_string() {
        return Err(InvalidQuery);
    }
    let tmdb = data["id"].as_u64().ok_or(InvalidQuery)?;
    Ok(
        json!({"watch_id":id,"work_id":format!("movie:tmdb:{tmdb}"),"title":data["title"],"year":data["year"],
        "status":status,"cancellable":matches!(status.as_str(),"watching"|"ready"|"decision"|"approved")}),
    )
}

pub(super) fn list(tx: &Transaction, scope: &str) -> Result<HttpResponse> {
    let mut attached = HashMap::new();
    for record in records(tx, scope, None, 100)? {
        attached.insert(record["acquisition_id"].as_str().ok_or(InvalidQuery)?.to_owned(),
            json!({"state":record["state"],"provider":record["provider"],"provider_request_id":record["provider_request_id"],"updated_at":record["updated_at"]}));
    }
    let mut stmt = tx.prepare(&format!(
        "SELECT occurrence,data,status FROM movie_occurrences
        WHERE scope=? AND {ACTIVE} ORDER BY occurrence"
    ))?;
    let mut watches = Vec::new();
    for row in stmt.query_map([CONFIG], movie)? {
        let mut watch = row?;
        watch["acquisition"] = attached
            .remove(watch["watch_id"].as_str().ok_or(InvalidQuery)?)
            .unwrap_or(Value::Null);
        watches.push(watch);
    }
    Ok(HttpResponse::json(200, &json!({"watches":watches})))
}

pub(super) fn cancel(tx: &Transaction, path: &str) -> Result<HttpResponse> {
    let segment = path
        .strip_prefix(MOVIES)
        .and_then(|p| p.strip_prefix('/'))
        .and_then(|p| p.strip_suffix("/cancel"))
        .ok_or(InvalidQuery)?;
    let id = crate::shadow::percent_decode_query_component(&segment.replace('+', "%2B"));
    if id.is_empty() || id.chars().count() > 128 {
        return Ok(detail(422, "watch_id is invalid"));
    }
    if id.trim().is_empty() {
        return Err(InvalidQuery);
    }
    let sql = format!(
        "SELECT occurrence,data,status FROM movie_occurrences
        WHERE scope=? AND occurrence=? AND {ACTIVE}"
    );
    let Some(watch) = tx.query_row(&sql, params![CONFIG, id], movie).optional()? else {
        return Ok(detail(409, "No active movie watch matches that ID."));
    };
    let title = watch["title"].as_str().ok_or(InvalidQuery)?;
    let changed = tx.execute(
        "UPDATE movie_occurrences SET status='cancelled',result=NULL
        WHERE scope=? AND occurrence=? AND status IN ('watching','ready','decision','approved')",
        params![CONFIG, id],
    )?;
    if changed != 1 {
        return Ok(detail(
            409,
            &format!("The watch for {title} is already being delivered or has finished."),
        ));
    }
    Ok(HttpResponse::json(
        200,
        &json!({"cancelled":true,"message":format!("Canceled the watch for {title}.")}),
    ))
}
