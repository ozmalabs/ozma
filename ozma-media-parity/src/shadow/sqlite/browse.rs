// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Keyset pages signed exclusively with the private fixture index's key.
use super::{authorization, SyntheticIndex};
use crate::shadow::{
    authorize_bound_viewer, percent_decode_query_component, query_values, ShadowCallAuth,
    ShadowProjectedResponse as Response, ShadowSnapshot,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use hmac::{Hmac, Mac};
use rusqlite::{params, Error::InvalidQuery, OptionalExtension, Result, Row, Transaction};
use serde_json::{json, Value};
use sha2::Sha256;
use std::fmt::Write;

type Signer = Hmac<Sha256>;

fn signer(tx: &Transaction<'_>) -> Result<Signer> {
    let hex: String = tx.query_row(
        "SELECT value FROM main.media_index_meta WHERE key='cursor_secret'",
        [],
        |r| r.get(0),
    )?;
    if hex.len() != 64 || !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(InvalidQuery);
    }
    let mut key = [0; 32];
    for (i, byte) in key.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).map_err(|_| InvalidQuery)?;
    }
    Signer::new_from_slice(&key).map_err(|_| InvalidQuery)
}

fn encode(mut payload: Value, mut mac: Signer) -> String {
    // Python json.dumps(sort_keys=True, separators=(",", ":"), ensure_ascii=True).
    payload.sort_all_objects();
    let mut body = String::new();
    for unit in payload.to_string().encode_utf16() {
        if unit < 127 {
            body.push(unit as u8 as char);
        } else {
            write!(body, "\\u{unit:04x}").unwrap();
        }
    }
    mac.update(body.as_bytes());
    format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(body),
        URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
    )
}

fn decode(
    cursor: &str,
    mut mac: Signer,
    expected: &Value,
) -> std::result::Result<(u64, [String; 3]), &'static str> {
    const BAD: &str = "Catalog cursor is malformed.";
    if cursor.len() > 8192 || cursor.matches('.').count() != 1 {
        return Err(BAD);
    }
    let (body, tag) = cursor.split_once('.').ok_or(BAD)?;
    let bytes = |s: &str| {
        URL_SAFE_NO_PAD
            .decode(s.trim_end_matches('='))
            .map_err(|_| BAD)
    };
    let body = bytes(body)?;
    let tag = bytes(tag)?;
    let payload: Value = serde_json::from_slice(&body).map_err(|_| BAD)?;
    mac.update(&body);
    if mac.verify_slice(&tag).is_err() || !payload.is_object() {
        return Err("Catalog cursor signature is invalid.");
    }
    for (key, value) in expected.as_object().ok_or(BAD)? {
        if payload[key] != *value {
            return Err("Catalog cursor does not match the requested scope or filters.");
        }
    }
    Ok((
        payload["revision"].as_u64().ok_or(BAD)?,
        serde_json::from_value(payload["after"].clone()).map_err(|_| BAD)?,
    ))
}

// Python exposes the reference twice (raw_reference and merged metadata).
// Reconstruct only the supported fields; never copy an arbitrary provider map.
fn jellyfin_reference(raw: &Value, id: &str) -> Result<Value> {
    let fields = raw.as_object().ok_or(InvalidQuery)?;
    if raw["Id"].as_str() != Some(id) {
        return Err(InvalidQuery);
    }
    let mut safe = json!({"Id": id});
    if let Some(runtime) = fields.get("RunTimeTicks") {
        safe["RunTimeTicks"] = json!(runtime.as_i64().filter(|n| *n > 0).ok_or(InvalidQuery)?);
    }
    if let Some(data) = fields.get("UserData") {
        let user = data.as_object().ok_or(InvalidQuery)?;
        let mut progress = json!({"Played": data["Played"].as_bool().ok_or(InvalidQuery)?});
        if let Some(position) = user.get("PlaybackPositionTicks") {
            progress["PlaybackPositionTicks"] =
                json!(position.as_i64().filter(|n| *n >= 0).ok_or(InvalidQuery)?);
        }
        safe["UserData"] = progress;
    }
    if safe != *raw {
        return Err(InvalidQuery);
    }
    Ok(safe)
}

fn item(row: &Row<'_>, scope: &str) -> Result<Value> {
    let c = authorization::catalog(row, scope)?;
    let ids = authorization::json(row, 4)?;
    let mut raw = authorization::json(row, 7)?;
    let year: Option<i64> = row.get(10)?;
    let observed: String = row.get(11)?;
    if c.provider_item_id.is_empty()
        || c.title.trim().is_empty()
        || c.source_revision.trim().is_empty()
        || !matches!(c.freshness.as_str(), "fresh" | "stale")
        || chrono::DateTime::parse_from_rfc3339(&observed).is_err()
    {
        return Err(InvalidQuery);
    }
    let (namespace, value) = if c.provider == "jellyfin" {
        raw = jellyfin_reference(&raw, &c.provider_item_id)?;
        ("tmdb", ids["tmdb"].as_str().ok_or(InvalidQuery)?)
    } else {
        ("ozma-asset", c.provider_item_id.as_str())
    };
    let mut metadata = json!({"Name": c.title});
    metadata
        .as_object_mut()
        .ok_or(InvalidQuery)?
        .extend(raw.as_object().ok_or(InvalidQuery)?.clone());
    Ok(json!({
        "provider":c.provider,"provider_item_id":c.provider_item_id,"principal_scope":scope,
        "title":c.title,"media_type":c.media_type,"release_year":year,"provider_ids":ids,
        "raw_reference":raw,"metadata_overrides":{},"metadata":metadata,
        "source_revision":c.source_revision,"observed_at":observed,"freshness":c.freshness,
        "reviewed_identity":null,"media_identity":{
            "work_id":c.work_id,"edition_id":c.edition_id,"identity_namespace":namespace,"identity_value":value
        }
    }))
}

impl SyntheticIndex {
    pub fn project_browse(
        &self,
        snapshot: &ShadowSnapshot,
        auth: &ShadowCallAuth,
        query: &str,
    ) -> Response {
        if let Err(denial) = authorize_bound_viewer(
            snapshot,
            auth,
            "Catalog is not bound to this authenticated user",
        ) {
            return denial;
        }
        let last = |key| query_values(query, key).pop();
        let limit = last("limit").unwrap_or_else(|| "50".into());
        let Ok(limit) = limit.trim().parse::<i64>() else {
            return Response::detail(422, "limit must be an integer");
        };
        if !(1..=100).contains(&limit) {
            return Response::detail(422, "limit must be between 1 and 100");
        }
        let stale = match last("include_stale")
            .unwrap_or_else(|| "false".into())
            .to_ascii_lowercase()
            .as_str()
        {
            "true" => true,
            "false" => false,
            _ => return Response::detail(422, "include_stale must be true or false"),
        };
        let provider = last("provider");
        let media_type = last("media_type");
        if !matches!(provider.as_deref(), None | Some("jellyfin" | "ozma-local"))
            || !matches!(media_type.as_deref(), None | Some("movie"))
            || query.split('&').filter(|p| !p.is_empty()).any(|part| {
                !matches!(
                    percent_decode_query_component(part.split('=').next().unwrap_or_default())
                        .as_str(),
                    "provider"
                        | "media_type"
                        | "limit"
                        | "include_stale"
                        | "principal_scope"
                        | "cursor"
                )
            })
        {
            return Response::detail(422, "Unsupported shadow catalog query");
        }
        let scope = &snapshot.viewer.principal_scope;
        self.read_progress(|tx| {
            let schema: bool = tx.query_row("SELECT
                (SELECT group_concat(name, ',' ORDER BY pk) FROM pragma_table_xinfo('provider_media_items') WHERE pk>0)
                    = 'provider,principal_scope,provider_item_id' AND
                (SELECT group_concat(name, ',' ORDER BY pk) FROM pragma_table_xinfo('media_scope_revisions') WHERE pk>0)
                    = 'principal_scope' AND
                (SELECT group_concat(name, ',' ORDER BY pk) FROM pragma_table_xinfo('media_index_meta') WHERE pk>0)
                    = 'key'", [], |r| r.get(0))?;
            if !schema {
                return Err(InvalidQuery);
            }
            let mac = signer(tx)?;
            let mut payload = json!({"v":1,"scope":scope,"query":"","provider":provider,
                "media_type":media_type,"include_stale":stale,"mode":"browse","limit":limit});
            let position = match last("cursor").map(|s| decode(&s, mac.clone(), &payload)).transpose() {
                Ok(position) => position,
                Err(message) => return Ok(Response::detail(400, message)),
            };
            let revision: Option<u64> = tx.query_row(
                "SELECT revision FROM main.media_scope_revisions WHERE principal_scope COLLATE BINARY=?1",
                [scope], |r| r.get(0),
            ).optional()?;
            if position.as_ref().is_some_and(|(rev, _)| *rev != revision.unwrap_or(0)) {
                return Ok(Response::detail(409, "Catalog changed after this cursor's snapshot."));
            }
            let after = |i: usize| position.as_ref().map(|(_, keys)| &keys[i]);
            let mut stmt = tx.prepare(&format!("SELECT {},release_year,observed_at,title_key FROM main.provider_media_items
                WHERE principal_scope COLLATE BINARY=?1 AND (?2 IS NULL OR provider=?2)
                AND (?3 IS NULL OR media_type=?3) AND (?4 OR freshness='fresh')
                AND (?6 IS NULL OR (title_key COLLATE NOCASE,provider,provider_item_id) > (?6,?7,?8))
                ORDER BY title_key COLLATE NOCASE,provider,provider_item_id LIMIT ?5",
                authorization::CATALOG_COLUMNS))?;
            let mut rows = stmt.query(params![scope, provider, media_type, stale, limit + 1, after(0), after(1), after(2)])?;
            let mut items = Vec::new();
            let mut next_cursor = None;
            while let Some(row) = rows.next()? {
                items.push(item(row, scope)?);
                if items.len() == limit as usize {
                    let key = [row.get::<_, String>(12)?, row.get(0)?, row.get(1)?];
                    if rows.next()?.is_some() {
                        payload["after"] = json!(key);
                        payload["revision"] = json!(revision);
                        next_cursor = Some(encode(payload, mac));
                    }
                    break;
                }
            }
            if !items.is_empty() && revision.is_none() {
                return Err(InvalidQuery);
            }
            Ok(Response {
                status: 200,
                cache_control: None,
                body: json!({"items": items, "next_cursor": next_cursor,
                    "snapshot_revision": revision.unwrap_or(0), "principal_scope": scope}),
            })
        }).unwrap_or_else(|_| Response::detail(503, "Media catalog is unavailable"))
    }
}
