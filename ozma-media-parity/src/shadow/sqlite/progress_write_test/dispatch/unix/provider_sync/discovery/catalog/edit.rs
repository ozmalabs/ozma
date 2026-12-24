// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Explicit catalog edits on disposable movie fixtures only.
use super::*;
mod tests;

pub(super) fn validate(mut overrides: Value) -> std::result::Result<Value, String> {
    let fields = overrides
        .as_object_mut()
        .ok_or("Expected an overrides object")?;
    if fields.keys().any(|k| {
        !matches!(
            k.as_str(),
            "Overview" | "OriginalTitle" | "OfficialRating" | "Genres" | "Tags" | "CommunityRating"
        )
    }) {
        return Err("Manual metadata contains unsupported fields.".into());
    }
    for (key, v) in fields {
        match key.as_str() {
            "CommunityRating" => {
                let n = v
                    .as_f64()
                    .filter(|n| (0.0..=10.0).contains(n))
                    .ok_or("Manual community rating must be between 0 and 10.")?;
                *v = json!(n);
            }
            "Genres" | "Tags" => {
                if !v
                    .as_array()
                    .is_some_and(|a| a.len() <= 100 && a.iter().all(|e| bounded(e, 200)))
                {
                    return Err(format!(
                        "Manual metadata field {key} must be a bounded string list."
                    ));
                }
            }
            _ => {
                let limit = if key == "Overview" { 20000 } else { 500 };
                if !v.as_str().is_some_and(|s| s.chars().count() <= limit) {
                    return Err(format!(
                        "Manual metadata field {key} must be a bounded string."
                    ));
                }
            }
        }
    }
    Ok(overrides)
}

fn bounded(v: &Value, max: usize) -> bool {
    v.as_str()
        .is_some_and(|s| !s.trim().is_empty() && s.chars().count() <= max)
}

pub(super) fn valid_id(ns: &str, id: &str) -> bool {
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    match ns {
        "tmdb" | "tvdb" => (1..=12).contains(&id.len()) && !id.starts_with('0') && digits(id),
        "imdb" => id
            .strip_prefix("tt")
            .is_some_and(|s| (7..=12).contains(&s.len()) && digits(s)),
        _ => false,
    }
}

pub(in super::super::super::super) async fn put(
    worker: &Writer,
    request: HttpRequest,
    cx: &Cx,
) -> HttpResponse {
    let auth = authenticated(&request);
    let review = request.route == IDENTITY;
    if auth.principal_id != "fixture-user-1"
        || auth.principal_kind != "user"
        || auth.auth_method != "jwt"
        || request.context.session.is_some()
        || !auth
            .scopes
            .iter()
            .any(|s| matches!(s.as_str(), "write" | "admin"))
    {
        return detail(
            403,
            if review {
                "Catalog identity is not bound to this authenticated user"
            } else {
                "Catalog is not bound to this authenticated user"
            },
        );
    }
    let Some(path) = request.path.rsplit_once('/').map(|p| p.0) else {
        return detail(422, "Catalog item identity is invalid");
    };
    let Some((provider, id)) = path
        .strip_prefix("/api/v1/media/catalog/items/")
        .and_then(|p| p.split_once('/'))
    else {
        return detail(422, "Catalog item identity is invalid");
    };
    let decode = |s: &str| crate::shadow::percent_decode_query_component(&s.replace('+', "%2B"));
    let (provider, id) = (decode(provider), decode(id));
    let Ok(bytes) = request.body.bytes().await else {
        return detail(422, "Invalid catalog body");
    };
    let Ok(body) = std::str::from_utf8(&bytes)
        .map_err(|_| ())
        .and_then(|s| crate::wire::strict_parse(s).map_err(|_| ()))
    else {
        return detail(422, "Invalid catalog body");
    };
    let size = body.as_object().map_or(0, |o| o.len());
    let revision = &body["expected_source_revision"];
    if review {
        if provider != "ozma-local"
            || id.trim().is_empty()
            || id.chars().count() > 256
            || size != 3
            || !bounded(revision, 256)
            || !bounded(&body["namespace"], 16)
            || !bounded(&body["external_id"], 32)
        {
            return detail(
                422,
                "Identity review requires a native item, source revision, namespace, and ID",
            );
        }
    } else {
        if provider.trim().is_empty() || provider.chars().count() > 64 || id.chars().count() > 256 {
            return detail(422, "Catalog item identity is invalid");
        }
        if size != 2 || !bounded(revision, 256) || !body["overrides"].is_object() {
            return detail(
                422,
                "Metadata update requires a source revision and overrides object",
            );
        }
    }
    let save = || {
        store::fence(worker, cx)?;
        let mut db = Connection::open_with_flags(
            INDEX,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.busy_timeout(Duration::from_millis(100))?;
        db.pragma_update(None, "trusted_schema", false)?;
        db.pragma_update(None, "foreign_keys", true)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        store::fence(worker, cx)?;
        let response = apply(&tx, &provider, &id, path, &body, review)?;
        if response.status != 200 {
            return Ok(response);
        }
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
        store::fence(worker, cx)?;
        if let Err(error) = tx.commit() {
            if error.sqlite_error_code() != Some(rusqlite::ErrorCode::ConstraintViolation) {
                return Err(error);
            }
            return Ok(detail(
                409,
                if review {
                    "Reviewed media identity could not be saved safely."
                } else {
                    "Catalog item is no longer editable"
                },
            ));
        }
        Ok(response)
    };
    save().unwrap_or_else(|_| detail(503, "Media catalog is unavailable"))
}

fn apply(
    tx: &Transaction,
    provider: &str,
    id: &str,
    path: &str,
    body: &Value,
    review: bool,
) -> Result<HttpResponse> {
    let ns = body["namespace"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let value = body["external_id"].as_str().unwrap_or_default().trim();
    if review && !valid_id(&ns, value) {
        return Ok(detail(
            422,
            "Reviewed external ID is malformed or uses an unsupported namespace.",
        ));
    }
    let lookup = format!(
        "SELECT {FIELDS} FROM provider_media_items
        WHERE principal_scope=? AND provider=? AND provider_item_id=? AND freshness='fresh'"
    );
    let Some(old) = tx
        .query_row(&lookup, params![ALICE_SCOPE, provider, id], project)
        .optional()?
    else {
        return Ok(if review {
            detail(
                409,
                "Reviewed identity requires a fresh native catalog item.",
            )
        } else {
            detail(404, "Catalog item is unavailable")
        });
    };
    let stale = old["source_revision"] != body["expected_source_revision"];
    if review {
        if stale {
            return Ok(detail(
                409,
                "Native item changed; reload it before reviewing identity",
            ));
        }
        if ns == "tvdb" {
            return Ok(detail(
                422,
                "External ID namespace is not supported for this media type.",
            ));
        }
        if !relink(tx, &old, &ns, value)? {
            return Ok(detail(409,"Identity review is unavailable while a placement or optimization job references this item."));
        }
    } else {
        let overrides = match validate(body["overrides"].clone()) {
            Ok(v) => v,
            Err(msg) => return Ok(detail(422, &msg)),
        };
        if stale {
            return Ok(detail(
                409,
                "Catalog item changed; reload it before editing metadata",
            ));
        }
        tx.execute(
            "UPDATE provider_media_items SET metadata_overrides=?
             WHERE principal_scope=? AND provider=? AND provider_item_id=?",
            params![cursor::compact(overrides), ALICE_SCOPE, provider, id],
        )?;
    }
    tx.execute(
        "INSERT INTO media_scope_revisions(principal_scope,revision) VALUES (?,1)
         ON CONFLICT(principal_scope) DO UPDATE SET revision=revision+1",
        [ALICE_SCOPE],
    )?;
    item(tx, path)
}

fn relink(tx: &Transaction, old: &Value, ns: &str, value: &str) -> Result<bool> {
    let id = old["provider_item_id"].as_str().ok_or(InvalidQuery)?;
    let edition = old["media_identity"]["edition_id"]
        .as_str()
        .ok_or(InvalidQuery)?;
    let prior = old["media_identity"]["work_id"]
        .as_str()
        .ok_or(InvalidQuery)?;
    let work = format!("movie:{ns}:{value}");
    let mut offers = tx.prepare(
        "SELECT offer_id,payload FROM media_delivery_offers WHERE principal_scope=?
         AND json_extract(payload,'$.provider')='ozma-local'
         AND json_extract(payload,'$.provider_item_id')=?",
    )?;
    let rows = offers
        .query_map(params![ALICE_SCOPE, id], |r| {
            Ok((r.get::<_, String>(0)?, authorization::json(r, 1)?))
        })?
        .collect::<Result<Vec<_>>>()?;
    for (offer, payload) in &rows {
        if payload["offer_id"] != *offer
            || payload["principal_scope"] != ALICE_SCOPE
            || payload["edition_id"] != edition
            || payload["work_id"] != prior
        {
            return Err(InvalidQuery);
        }
        for table in ["media_placement_jobs", "media_optimization_jobs"] {
            let referenced = format!(
                "SELECT EXISTS(SELECT 1 FROM {table}
                WHERE principal_scope=? AND json_extract(payload,'$.source_offer_id')=?)"
            );
            if tx.query_row(&referenced, params![ALICE_SCOPE, offer], |r| {
                r.get::<_, bool>(0)
            })? {
                return Ok(false);
            }
        }
    }
    tx.execute(
        "UPDATE provider_media_items SET identity_review_namespace=?,identity_review_value=?,
         identity_review_source_revision=source_revision,identity_reviewed_by='fixture-user-1',identity_reviewed_at=?
         WHERE provider='ozma-local' AND principal_scope=? AND provider_item_id=?",
        params![ns,value,NOW,ALICE_SCOPE,id],
    )?;
    for (offer, mut payload) in rows {
        payload["work_id"] = json!(work);
        let encoded = cursor::compact(payload);
        tx.execute(
            "UPDATE media_delivery_offers SET work_id=?,payload=? WHERE principal_scope=? AND offer_id=?",
            params![work,encoded,ALICE_SCOPE,offer],
        )?;
        tx.execute(
            "UPDATE media_hls_sessions SET offer_payload=? WHERE principal_scope=? AND offer_id=?",
            params![encoded, ALICE_SCOPE, offer],
        )?;
    }
    if prior != work {
        tx.execute(
            "INSERT INTO media_playback_progress(principal_scope,work_id,edition_id,position_ms,duration_ms,watched,updated_at)
             SELECT principal_scope,?,edition_id,position_ms,duration_ms,watched,updated_at
             FROM media_playback_progress WHERE principal_scope=? AND work_id=? AND edition_id=?
             ON CONFLICT(principal_scope,work_id,edition_id) DO UPDATE SET
             position_ms=excluded.position_ms,duration_ms=excluded.duration_ms,
             watched=excluded.watched,updated_at=excluded.updated_at
             WHERE excluded.updated_at>media_playback_progress.updated_at",
            params![work,ALICE_SCOPE,prior,edition],
        )?;
        tx.execute(
            "DELETE FROM media_playback_progress WHERE principal_scope=? AND work_id=? AND edition_id=?",
            params![ALICE_SCOPE,prior,edition],
        )?;
    }
    Ok(true)
}
