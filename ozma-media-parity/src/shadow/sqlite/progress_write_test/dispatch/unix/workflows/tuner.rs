// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::*;
use chrono::{DateTime, TimeDelta};

pub(super) fn times(cfg: &Value) -> Result<(String, String)> {
    let start = DateTime::parse_from_rfc3339(cfg["start_utc"].as_str().ok_or(InvalidQuery)?)
        .map_err(|_| InvalidQuery)?;
    if start.offset().local_minus_utc() != 0 || start.timestamp_subsec_nanos() != 0 {
        return Err(InvalidQuery);
    }
    let duration = cfg["duration_seconds"].as_i64().ok_or(InvalidQuery)?;
    let end = start
        .checked_add_signed(TimeDelta::seconds(duration))
        .ok_or(InvalidQuery)?;
    Ok((start.to_rfc3339(), end.to_rfc3339()))
}

pub(super) fn get(tx: &Transaction, owner: &str, id: &str) -> Result<Option<Value>> {
    let sql = "SELECT payload,revision,state,start_utc,end_utc FROM media_tuner_reservations
        WHERE workflow_job_id=? AND principal_scope=?";
    tx.query_row(sql, params![id, owner], |row| {
        let r = parse(&row.get::<_, String>(0)?)?;
        if r["workflow_job_id"] != id
            || r["principal_scope"] != owner
            || r["revision"] != row.get::<_, i64>(1)?
            || r["state"] != row.get::<_, String>(2)?
            || r["tuner_id"] != "synthetic-input"
            || r["start_utc"] != row.get::<_, String>(3)?
            || r["end_utc"] != row.get::<_, String>(4)?
            || r["channel_id"] != "demo"
            || r.as_object().ok_or(InvalidQuery)?.len() != 14
        {
            return Err(InvalidQuery);
        }
        Ok(r)
    })
    .optional()
}

fn overlaps(tx: &Transaction, id: &str, start: &str, end: &str) -> Result<i64> {
    // A physical tuner is shared across scopes. Return only the count.
    tx.query_row("SELECT count(*) FROM media_tuner_reservations WHERE tuner_id='synthetic-input'
        AND workflow_job_id!=? AND state IN ('scheduled','recording') AND start_utc<? AND end_utc>?",params![id,end,start],|r|r.get(0))
}

pub(super) fn reserve(tx: &Transaction, owner: &str, id: &str, cfg: &Value) -> Result<()> {
    let (start, end) = times(cfg)?;
    let count = overlaps(tx, id, &start, &end)?;
    let state = if count == 0 { "scheduled" } else { "conflict" };
    let key = digest(&format!("synthetic-input\0{id}"));
    let rid = &key[..32];
    let r = json!({"reservation_id":rid,"principal_scope":owner,"workflow_job_id":id,"tuner_id":"synthetic-input",
        "channel_id":"demo","start_utc":start,"end_utc":end,"state":state,"conflict_count":count,"revision":0,
        "guide_revision":null,"retention_until":null,"created_at":NOW,"updated_at":NOW});
    tx.execute("INSERT INTO media_tuner_reservations(reservation_id,workflow_job_id,tuner_id,principal_scope,start_utc,end_utc,state,revision,payload)
        VALUES(?,?,'synthetic-input',?,?,?,?,0,?)",params![rid,id,owner,start,end,state,compact(r)])?;
    Ok(())
}

pub(super) fn save(tx: &Transaction, r: &mut Value, state: &str) -> Result<()> {
    let rev = r["revision"].as_i64().ok_or(InvalidQuery)?;
    r["revision"] = json!(rev + 1);
    r["updated_at"] = json!(NOW);
    r["state"] = json!(state);
    let sql = "UPDATE media_tuner_reservations SET state=?,revision=?,payload=?
               WHERE workflow_job_id=? AND principal_scope=? AND revision=?";
    let changed = tx.execute(
        sql,
        params![
            state,
            rev + 1,
            compact(r.clone()),
            r["workflow_job_id"].as_str(),
            r["principal_scope"].as_str(),
            rev
        ],
    )?;
    if changed != 1 {
        return Err(InvalidQuery);
    }
    Ok(())
}

pub(super) fn reconsider(
    tx: &Transaction,
    owner: &str,
    id: &str,
    body: &Value,
) -> Result<HttpResponse> {
    let rev = &body["expected_revision"];
    let expected = rev.as_i64().or_else(|| rev.as_bool().map(i64::from));
    if !body.as_object().is_some_and(|m| m.len() == 1) || expected.is_none() {
        return Ok(detail(422, "expected_revision is required"));
    }
    let Some(mut r) = get(tx, owner, id)?
        .filter(|r| r["state"] == "conflict" && r["revision"].as_i64() == expected)
    else {
        return Ok(detail(404, CHANGED));
    };
    let n = overlaps(
        tx,
        id,
        r["start_utc"].as_str().ok_or(InvalidQuery)?,
        r["end_utc"].as_str().ok_or(InvalidQuery)?,
    )?;
    r["conflict_count"] = json!(n);
    save(tx, &mut r, if n == 0 { "scheduled" } else { "conflict" })?;
    Ok(HttpResponse::json(200, &json!({"reservation":r})))
}

pub(super) fn window(tx: &Transaction, owner: &str, id: &str) -> Result<Option<HttpResponse>> {
    let Some(mut r) = get(tx, owner, id)? else {
        return Ok(Some(detail(409, "Tuner workflow has no reservation")));
    };
    let reason = match r["state"].as_str() {
        Some("conflict") => "Tuner conflict must be reconsidered before dispatch",
        Some("scheduled") if NOW < r["start_utc"].as_str().ok_or(InvalidQuery)? => {
            "Tuner recording cannot start before its scheduled time"
        }
        Some("scheduled") if NOW >= r["end_utc"].as_str().ok_or(InvalidQuery)? => {
            save(tx, &mut r, "missed")?;
            "Tuner recording window elapsed; reservation marked missed"
        }
        Some("scheduled") => return Ok(None),
        _ => "Tuner reservation is not scheduled",
    };
    Ok(Some(detail(409, reason)))
}
