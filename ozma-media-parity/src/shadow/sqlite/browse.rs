// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Complete first pages only. Never read the controller's cursor signing secret.
use super::{authorization, SyntheticIndex};
use crate::shadow::{
    authorize_bound_viewer, percent_decode_query_component, query_values, ShadowCallAuth,
    ShadowProjectedResponse as Response, ShadowSnapshot,
};
use rusqlite::{params, Error::InvalidQuery, OptionalExtension, Result, Row};
use serde_json::{json, Value};

fn item(row: &Row<'_>, scope: &str) -> Result<Value> {
    let c = authorization::catalog(row, scope)?;
    let ids = authorization::json(row, 4)?;
    let raw = authorization::json(row, 7)?;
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
        if raw != json!({"Id":c.provider_item_id}) {
            return Err(InvalidQuery);
        }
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
                    "provider" | "media_type" | "limit" | "include_stale" | "principal_scope"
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
                    = 'principal_scope'", [], |r| r.get(0))?;
            if !schema {
                return Err(InvalidQuery);
            }
            let revision: Option<u64> = tx.query_row(
                "SELECT revision FROM main.media_scope_revisions WHERE principal_scope COLLATE BINARY=?1",
                [scope], |r| r.get(0),
            ).optional()?;
            let mut stmt = tx.prepare(&format!("SELECT {},release_year,observed_at FROM main.provider_media_items
                WHERE principal_scope COLLATE BINARY=?1 AND (?2 IS NULL OR provider=?2)
                AND (?3 IS NULL OR media_type=?3) AND (?4 OR freshness='fresh')
                ORDER BY title_key COLLATE NOCASE,provider,provider_item_id LIMIT ?5",
                authorization::CATALOG_COLUMNS))?;
            let mut rows = stmt.query(params![scope, provider, media_type, stale, limit + 1])?;
            let mut items = Vec::new();
            while let Some(row) = rows.next()? {
                if items.len() == limit as usize {
                    return Ok(Response::detail(422, "Shadow catalog pagination is unsupported"));
                }
                items.push(item(row, scope)?);
            }
            if !items.is_empty() && revision.is_none() {
                return Err(InvalidQuery);
            }
            Ok(Response {
                status: 200,
                cache_control: None,
                body: json!({"items": items, "next_cursor": null,
                    "snapshot_revision": revision.unwrap_or(0), "principal_scope": scope}),
            })
        }).unwrap_or_else(|_| Response::detail(503, "Media catalog is unavailable"))
    }
}
