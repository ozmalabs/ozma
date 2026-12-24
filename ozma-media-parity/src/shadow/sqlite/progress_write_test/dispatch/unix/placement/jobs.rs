// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::*;
use crate::shadow::query_values;
use sha2::{Digest, Sha256};

const SELECT: &str = "SELECT job_id,state,payload,idempotency_key,work_id
    FROM media_placement_jobs WHERE principal_scope=?";

fn job(row: &rusqlite::Row<'_>) -> Result<Value> {
    let j = parse(&row.get::<_, String>(2)?)?;
    let id = row.get::<_, String>(0)?;
    let key = row.get::<_, String>(3)?;
    if j["principal_scope"] != OWNER
        || j["job_id"] != id
        || j["state"] != row.get::<_, String>(1)?
        || j["work_id"] != row.get::<_, String>(4)?
        || j["idempotency_key"] != key
        || key.len() != 64
        || id.len() != 32
        || !key.starts_with(&id)
        || !key.bytes().all(|b| b.is_ascii_hexdigit())
        || !j["attempts"].is_u64()
        || !j["expected_size_bytes"].is_u64()
    {
        return Err(InvalidQuery);
    }
    let retained = matches!(
        j["state"].as_str(),
        Some("copied" | "verified" | "evicting" | "evicted")
    );
    if retained != j["copy_receipt"].is_object()
        || (retained && j["state"] != "copied") != j["readback_evidence"].is_object()
    {
        return Err(InvalidQuery);
    }
    Ok(j)
}

pub(super) fn list(tx: &Transaction, query: &str) -> Result<HttpResponse> {
    let mut page = [50i64, 0];
    for (slot, key) in page.iter_mut().zip(["limit", "offset"]) {
        if let Some(raw) = query_values(query, key).pop() {
            match raw.trim().parse::<i64>() {
                Ok(n) => *slot = n,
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
    if !(1..=100).contains(&limit) || !(0..=1_000_000).contains(&offset) {
        return Ok(detail(422, "Placement job page limits are invalid."));
    }
    let mut stmt = tx.prepare(&format!(
        "{SELECT} ORDER BY updated_at DESC,job_id LIMIT ? OFFSET ?"
    ))?;
    let mut jobs = Vec::new();
    for row in stmt.query_map(params![OWNER, limit, offset], job)? {
        let j = row?;
        let mut item = json!({"playable":j["state"]=="verified","copy_completed_at":j["copy_receipt"]["completed_at"]});
        for k in [
            "job_id",
            "work_id",
            "source_offer_id",
            "source_revision",
            "state",
            "attempts",
            "expected_size_bytes",
            "error",
            "created_at",
            "updated_at",
        ] {
            item[k] = j.get(k).ok_or(InvalidQuery)?.clone();
        }
        jobs.push(item);
    }
    Ok(HttpResponse::json(
        200,
        &json!({"jobs":jobs,"principal_scope":OWNER,"limit":limit,"offset":offset}),
    ))
}

// Dangling links count as entries. Check each parent before inspecting a child.
fn occupied(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(InvalidQuery),
    }
}

fn conflict(root: &Path, id: &str, j: &Value) -> Result<Option<&'static str>> {
    let dest = root.join("destination");
    let stage = root.join("staging");
    let name = j["relative_destination"].as_str().ok_or(InvalidQuery)?;
    if !directory(root)?
        || j["destination_root"] != json!(dest)
        || j["staging_root"] != json!(stage)
        || name.contains('\\')
        || name.split('/').any(|part| matches!(part, "" | "." | ".."))
    {
        return Err(InvalidQuery);
    }
    match directory(&dest) {
        Ok(true) => (),
        Ok(false) => {
            return Ok(Some(
                "Placement destination root is unavailable; reservation cannot be released.",
            ))
        }
        Err(_) => {
            return Ok(Some(
                "Placement destination root is unsafe; reservation cannot be released.",
            ))
        }
    }
    let Ok(staging) = directory(&stage) else {
        return Ok(Some(
            "Placement staging root is unsafe; reservation cannot be released.",
        ));
    };
    let mut target = dest;
    let mut parts = name.split('/').peekable();
    let mut missing = false;
    while let Some(part) = parts.next() {
        target.push(part);
        if !missing && parts.peek().is_some() {
            match directory(&target) {
                Ok(true) => (),
                Ok(false) => missing = true,
                Err(_) => {
                    return Ok(Some(
                        "Placement destination path is unsafe; reservation cannot be released.",
                    ))
                }
            }
        }
    }
    if !missing && occupied(&target)? {
        return Ok(Some("Placement destination has bytes or a conflicting entry; reservation cannot be released."));
    }
    if staging {
        let digest = format!(
            "{:x}",
            Sha256::digest(format!("{id}\0{}", target.display()))
        );
        for suffix in ["part", "staged"] {
            if occupied(&stage.join(format!(".{}.{suffix}", &digest[..32])))? {
                return Ok(Some(
                    "Placement staging artifact exists; reservation cannot be released.",
                ));
            }
        }
    }
    Ok(None)
}

pub(super) fn cancel(tx: &Transaction, root: &Path, id: &str) -> Result<HttpResponse> {
    let Some(mut j) = tx
        .query_row(&format!("{SELECT} AND job_id=?"), params![OWNER, id], job)
        .optional()?
    else {
        return Ok(detail(404, "Placement job is unavailable"));
    };
    if j["state"] != "cancelled" {
        if !((j["state"] == "planned" && j["attempts"] == 0) || j["state"] == "failed")
            || !j["copy_receipt"].is_null()
            || !j["readback_evidence"].is_null()
        {
            return Ok(detail(
                409,
                "Only unstarted or failed placement work can be cancelled.",
            ));
        }
        if let Some(reason) = conflict(root, id, &j)? {
            return Ok(detail(409, reason));
        }
        j["state"] = json!("cancelled");
        j["error"] = json!("cancelled by viewer");
        j["updated_at"] = json!(NOW);
        let changed = tx.execute(
            "UPDATE media_placement_jobs SET state='cancelled',updated_at=?,payload=?
             WHERE principal_scope=? AND job_id=?",
            params![NOW, compact(j), OWNER, id],
        )?;
        if changed != 1 {
            return Err(InvalidQuery);
        }
        tx.execute(
            "DELETE FROM media_placement_reservations WHERE job_id=?",
            [id],
        )?;
    }
    Ok(HttpResponse::json(
        200,
        &json!({"job_id":id,"state":"cancelled","principal_scope":OWNER}),
    ))
}
