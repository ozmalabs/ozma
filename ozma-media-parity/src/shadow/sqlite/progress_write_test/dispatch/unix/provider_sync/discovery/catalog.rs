// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Bound catalog projections and edits on the disposable leased index.
use super::super::super::{
    authenticated, HttpRequest, HttpResponse, CANDIDATES, COLLECTIONS, IDENTITY, ITEM, LIBRARY,
    MEMBERS, SEARCH, SELECT,
};
use super::*;
use crate::shadow::{query_values, sqlite::authorization, ShadowViewerBinding};
use rusqlite::{Row, Transaction};
mod cursor;
pub(in super::super::super) use cursor::compact;
mod edit;
pub(in super::super::super) use edit::put;
mod imported;
mod tests;

fn detail(code: u16, message: &str) -> HttpResponse {
    HttpResponse::json(code, &json!({"detail":message}))
}

pub(in super::super::super) fn get(worker: &Writer, request: HttpRequest, cx: &Cx) -> HttpResponse {
    let auth = authenticated(&request);
    let selecting = request.route == SELECT;
    if auth.auth_method != "jwt"
        || auth.principal_kind != "user"
        || auth.principal_id != "fixture-user-1"
        || request.context.session.is_some()
        || !auth
            .scopes
            .iter()
            .any(|s| matches!(s.as_str(), "read" | "admin"))
    {
        return detail(
            403,
            if selecting {
                "Media offers are not bound to this authenticated user"
            } else {
                "Catalog is not bound to this authenticated user"
            },
        );
    }
    let read = || {
        store::fence(worker, cx)?;
        let response =
            worker
                .progress
                .get()
                .ok_or(InvalidQuery)?
                .read_progress(|tx| match request.route.as_str() {
                    SELECT => select(tx, &request.query, worker.discovery_port.get().copied()),
                    SEARCH => search(tx, &request.query),
                    ITEM => item(tx, &request.path),
                    COLLECTIONS => imported::collections(tx, &request.query),
                    MEMBERS => imported::members(tx, &request.path, &request.query),
                    LIBRARY => imported::library(tx),
                    CANDIDATES => imported::candidates(tx, &request.path),
                    _ => Err(InvalidQuery),
                })?;
        store::fence(worker, cx)?;
        Ok::<_, rusqlite::Error>(response)
    };
    read().unwrap_or_else(|_| {
        detail(
            503,
            if selecting {
                "Media offer selection is unavailable"
            } else {
                "Media catalog is unavailable"
            },
        )
    })
}

// Validate the original provider facts independently of the viewer edits.
// Playback authorization continues to use its own unmodified column list.
const FIELDS: &str = "provider,provider_item_id,title,media_type,provider_ids,source_revision,freshness,
    raw_reference,1,'{}',release_year,observed_at,title_key,metadata_overrides,
    identity_review_namespace,identity_review_value,identity_review_source_revision,identity_reviewed_by,identity_reviewed_at";

fn project(row: &Row<'_>) -> Result<Value> {
    let mut item = original(row)?;
    let overrides = edit::validate(authorization::json(row, 13)?).map_err(|_| InvalidQuery)?;
    item["metadata"]
        .as_object_mut()
        .ok_or(InvalidQuery)?
        .extend(overrides.as_object().ok_or(InvalidQuery)?.clone());
    item["metadata_overrides"] = overrides;
    let review = (14..19)
        .map(|i| row.get::<_, Option<String>>(i))
        .collect::<Result<Vec<_>>>()?;
    if review.iter().any(Option::is_some) {
        if item["provider"] != "ozma-local" {
            return Err(InvalidQuery);
        }
        let [Some(ns), Some(value), Some(rev), Some(by), Some(at)] = review.as_slice() else {
            return Err(InvalidQuery);
        };
        if item["source_revision"] == *rev {
            if !edit::valid_id(ns, value)
                || ns == "tvdb"
                || by != "fixture-user-1"
                || DateTime::parse_from_rfc3339(at).is_err()
            {
                return Err(InvalidQuery);
            }
            item["reviewed_identity"] = json!({"namespace":ns,"external_id":value,
                "source_revision":rev,"reviewed_by":by,"reviewed_at":at});
            item["media_identity"] = json!({"work_id":format!("movie:{ns}:{value}"),
                "edition_id":item["media_identity"]["edition_id"],"identity_namespace":ns,
                "identity_value":value,"identity_source":"reviewed"});
        }
    }
    Ok(item)
}

// The sync stage stores a larger reference than the browse fixture. Admit
// only the exact public movie fields, including this viewer's progress.
fn original(row: &Row<'_>) -> Result<Value> {
    let c = authorization::catalog(row, ALICE_SCOPE)?;
    let ids = authorization::json(row, 4)?;
    let raw = authorization::json(row, 7)?;
    let observed: String = row.get(11)?;
    let year: Option<i64> = row.get(10)?;
    if c.provider_item_id.is_empty()
        || c.title.trim().is_empty()
        || c.source_revision.is_empty()
        || !matches!(c.freshness.as_str(), "fresh" | "stale")
        || DateTime::parse_from_rfc3339(&observed).is_err()
    {
        return Err(InvalidQuery);
    }
    if c.provider == "ozma-local" {
        let mut metadata = raw.clone();
        metadata["Name"] = json!(c.title);
        return Ok(
            json!({"provider":c.provider,"provider_item_id":c.provider_item_id,"principal_scope":ALICE_SCOPE,
          "title":c.title,"media_type":c.media_type,"release_year":year,"provider_ids":ids,"raw_reference":raw,
          "metadata":metadata,"source_revision":c.source_revision,"observed_at":observed,"freshness":c.freshness,
          "reviewed_identity":null,"media_identity":{"work_id":c.work_id,"edition_id":c.edition_id,
          "identity_namespace":"ozma-asset","identity_value":c.provider_item_id}}),
        );
    }
    let mut safe = json!({"Id":c.provider_item_id});
    if raw.get("Name").is_some() {
        safe["Name"] = json!(c.title);
        safe["Type"] = json!("Movie");
        safe["ProviderIds"] = ids.clone();
    }
    if let Some(saved) = raw.get("DateLastSaved") {
        DateTime::parse_from_rfc3339(saved.as_str().ok_or(InvalidQuery)?)
            .map_err(|_| InvalidQuery)?;
        safe["DateLastSaved"] = saved.clone();
    }
    if let Some(ticks) = raw.get("RunTimeTicks") {
        safe["RunTimeTicks"] = json!(ticks.as_i64().filter(|v| *v > 0).ok_or(InvalidQuery)?);
    }
    if let Some(data) = raw.get("UserData") {
        safe["UserData"] = json!({"Played":data["Played"].as_bool().ok_or(InvalidQuery)?});
        if let Some(ticks) = data.get("PlaybackPositionTicks") {
            safe["UserData"]["PlaybackPositionTicks"] =
                json!(ticks.as_u64().ok_or(InvalidQuery)?);
        }
    }
    if raw != safe {
        return Err(InvalidQuery);
    }
    let mut metadata = safe.clone();
    metadata["Name"] = json!(c.title);
    Ok(
        json!({"provider":c.provider,"provider_item_id":c.provider_item_id,"principal_scope":ALICE_SCOPE,
        "title":c.title,"media_type":c.media_type,"release_year":year,"provider_ids":ids,"raw_reference":safe,
        "metadata_overrides":{},"metadata":metadata,"source_revision":c.source_revision,"observed_at":observed,
        "freshness":c.freshness,"reviewed_identity":null,"media_identity":{"work_id":c.work_id,"edition_id":c.edition_id,
        "identity_namespace":"tmdb","identity_value":authorization::tmdb_id(&ids)?}}),
    )
}

fn item(tx: &Transaction, path: &str) -> Result<HttpResponse> {
    let (provider, id) = path
        .strip_prefix("/api/v1/media/catalog/items/")
        .and_then(|p| p.split_once('/'))
        .ok_or(InvalidQuery)?;
    let component = |s: &str| crate::shadow::percent_decode_query_component(&s.replace('+', "%2B"));
    let sql = format!(
        "SELECT {FIELDS} FROM main.provider_media_items
        WHERE principal_scope=? AND provider=? AND provider_item_id=? AND freshness='fresh'"
    );
    let found = tx
        .query_row(
            &sql,
            params![ALICE_SCOPE, component(provider), component(id)],
            project,
        )
        .optional()?;
    Ok(match found {
        Some(item) => HttpResponse::json(200, &json!({"item":item,"principal_scope":ALICE_SCOPE})),
        None => detail(404, "Catalog item is unavailable"),
    })
}

fn search(tx: &Transaction, query: &str) -> Result<HttpResponse> {
    let last = |k| query_values(query, k).pop();
    let q = last("q").unwrap_or_default();
    let q = q.trim();
    if !(1..=200).contains(&q.chars().count()) {
        return Ok(detail(422, "q must contain 1 to 200 characters"));
    }
    let Ok(limit) = last("limit")
        .unwrap_or_else(|| "50".into())
        .trim()
        .parse::<i64>()
    else {
        return Ok(detail(422, "limit must be an integer"));
    };
    if !(1..=100).contains(&limit) {
        return Ok(detail(422, "limit must be between 1 and 100"));
    }
    let mode = last("mode").unwrap_or_else(|| "prefix".into());
    if !matches!(mode.as_str(), "prefix" | "substring") {
        return Ok(detail(422, "mode must be 'prefix' or 'substring'"));
    }
    let provider = last("provider");
    if provider
        .as_ref()
        .is_some_and(|s| s.is_empty() || s.chars().count() > 64)
    {
        return Ok(detail(422, "provider filter is invalid"));
    }
    let stale = match last("include_stale")
        .unwrap_or_else(|| "false".into())
        .to_ascii_lowercase()
        .as_str()
    {
        "true" => true,
        "false" => false,
        _ => return Ok(detail(422, "include_stale must be true or false")),
    };
    let key = q.to_lowercase();
    let mut payload = json!({"v":1,"scope":ALICE_SCOPE,"query":key,"provider":provider,"include_stale":stale,"mode":mode,"limit":limit});
    let revision: u64 = tx
        .query_row(
            "SELECT revision FROM media_scope_revisions WHERE principal_scope=?",
            [ALICE_SCOPE],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0);
    let signer = cursor::signer(tx)?;
    let position = match last("cursor")
        .map(|s| cursor::decode(&s, signer.clone(), &payload))
        .transpose()
    {
        Err(msg) => return Ok(detail(400, msg)),
        Ok(Some((rev, _))) if rev != revision => {
            return Ok(detail(409, "Catalog changed after this cursor's snapshot."))
        }
        Ok(p) => p.map(|(_, keys)| keys),
    };
    let after = |i: usize| position.as_ref().map(|k| &k[i]);
    let needle = key
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    let pattern = format!("{}{needle}%", if mode == "substring" { "%" } else { "" });
    let mut stmt=tx.prepare(&format!("SELECT {FIELDS} FROM main.provider_media_items
        WHERE principal_scope=?1 AND title_key LIKE ?2 ESCAPE '\\' AND (?3 IS NULL OR provider=?3)
        AND (?4 OR freshness='fresh') AND (?5 IS NULL OR (title_key COLLATE NOCASE,provider,provider_item_id)>(?5,?6,?7))
        ORDER BY title_key COLLATE NOCASE,provider,provider_item_id LIMIT ?8"))?;
    let mut rows = stmt.query(params![
        ALICE_SCOPE,
        pattern,
        provider,
        stale,
        after(0),
        after(1),
        after(2),
        limit + 1
    ])?;
    let mut items = Vec::new();
    let mut next = None;
    while let Some(row) = rows.next()? {
        items.push(project(row)?);
        if items.len() == limit as usize {
            let keys = [row.get::<_, String>(12)?, row.get(0)?, row.get(1)?];
            if rows.next()?.is_some() {
                payload["after"] = json!(keys);
                payload["revision"] = json!(revision);
                next = Some(cursor::encode(payload, signer));
            }
            break;
        }
    }
    Ok(HttpResponse::json(
        200,
        &json!({"principal_scope":ALICE_SCOPE,"items":items,"snapshot_revision":revision,"next_cursor":next}),
    ))
}

fn select(tx: &Transaction, query: &str, port: Option<u16>) -> Result<HttpResponse> {
    let last = |k| query_values(query, k).pop().map(|v| v.trim().to_owned());
    let work = last("work_id").unwrap_or_default();
    if !(1..=256).contains(&work.chars().count()) {
        return Ok(detail(422, "work_id must contain 1 to 256 characters"));
    }
    let edition = last("edition_id");
    if edition
        .as_ref()
        .is_some_and(|v| !(1..=256).contains(&v.chars().count()))
    {
        return Ok(detail(
            422,
            "edition_id must contain 1 to 256 characters when supplied",
        ));
    }
    let mut dims = [None; 4];
    for (i, name) in [
        "min_width",
        "min_height",
        "preferred_width",
        "preferred_height",
    ]
    .into_iter()
    .enumerate()
    {
        if let Some(s) = last(name) {
            let Ok(n) = s.parse::<i64>() else {
                return Ok(detail(422, &format!("{name} must be a positive integer")));
            };
            if !(1..=16384).contains(&n) {
                return Ok(detail(422, &format!("{name} must be between 1 and 16384")));
            }
            dims[i] = Some(n);
        }
    }
    if dims[2].is_some() != dims[3].is_some() {
        return Ok(detail(
            422,
            "preferred_width and preferred_height must be supplied together",
        ));
    }
    let audio = query_values(query, "audio_track");
    let subtitles = query_values(query, "subtitle_track");
    if audio.len() > 32
        || subtitles.len() > 32
        || audio
            .iter()
            .chain(&subtitles)
            .any(|v| v.is_empty() || v.chars().count() > 128)
    {
        return Ok(detail(422, "Required media track IDs are invalid"));
    }
    let missing = || detail(404, "No ready authorized media offer matches this request");
    let Some(port) = port else {
        return Ok(missing());
    };
    let viewer = ShadowViewerBinding {
        principal_scope: ALICE_SCOPE.into(),
        principal_user_id: "fixture-user-1".into(),
    };
    let live = authorization::load_discovery(tx, &viewer, port, playback_time(tx)?)?;
    let mut best = None;
    for o in &live.delivery_offers {
        if o.work_id != work
            || o.rendition_id != "jellyfin-source:source1"
            || edition.as_ref().is_some_and(|id| id != &o.edition_id)
            || crate::shadow::authorize_delivery_offer(&live, ALICE_SCOPE, &o.offer_id, live.now_ms)
                .is_none()
        {
            continue;
        }
        let payload = tx.query_row(
            "SELECT payload FROM media_delivery_offers WHERE principal_scope=? AND offer_id=?",
            params![ALICE_SCOPE, o.offer_id],
            |r| authorization::json(r, 0),
        )?;
        let w = payload["width"].as_i64().ok_or(InvalidQuery)?;
        let h = payload["height"].as_i64().ok_or(InvalidQuery)?;
        let has = |field: &str, required: &[String]| {
            payload[field].as_array().is_some_and(|tracks| {
                required
                    .iter()
                    .all(|id| tracks.iter().any(|v| v == id.as_str()))
            })
        };
        if w < dims[0].unwrap_or(1)
            || h < dims[1].unwrap_or(1)
            || !has("audio_track_ids", &audio)
            || !has("subtitle_track_ids", &subtitles)
        {
            continue;
        }
        let preferred = dims[2].zip(dims[3]).is_some_and(|(x, y)| w >= x && h >= y);
        let rank = (
            preferred,
            w.checked_mul(h).ok_or(InvalidQuery)?,
            w,
            h,
            &o.offer_id,
        );
        if best.as_ref().is_none_or(|(previous, _)| rank > *previous) {
            best = Some((rank, payload));
        }
    }
    let Some(((_, _, _, _, id), payload)) = best else {
        return Ok(missing());
    };
    let url = format!("/api/v1/media/offers/{}/content", id.replace(':', "%3A"));
    Ok(HttpResponse::json(
        200,
        &json!({"offer":payload,"content_url":url,"readiness":"ready","expected_wait_ms":0}),
    ))
}
