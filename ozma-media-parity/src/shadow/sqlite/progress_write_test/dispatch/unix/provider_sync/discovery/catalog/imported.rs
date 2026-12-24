// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Viewer-scoped migration inventory and identity lookups on the leased index.
use super::*;
mod tests;

fn component(s: &str) -> String {
    crate::shadow::percent_decode_query_component(&s.replace('+', "%2B"))
}

fn integer(query: &str, key: &str, default: i64) -> Option<i64> {
    query_values(query, key)
        .pop()
        .map_or(Some(default), |v| v.trim().parse().ok())
}

const COLLECTION_SQL:&str="SELECT c.collection_id,c.title,c.source_revision,c.raw_reference,
    c.state,c.migration_id,c.observed_at,(SELECT count(*) FROM media_migration_collection_items m
    WHERE m.provider=c.provider AND m.principal_scope=c.principal_scope AND m.collection_id=c.collection_id)
    FROM media_migration_collections c WHERE c.provider='jellyfin' AND c.principal_scope=?1";

fn collection(row: &Row<'_>) -> Result<Value> {
    let metadata = authorization::json(row, 3)?;
    // Only public scalar collection metadata is supported by this fixture.
    if !metadata.as_object().is_some_and(|fields| {
        fields.iter().all(|(k, v)| {
            matches!(k.as_str(), "Id" | "Name" | "Overview" | "Type") && v.is_string()
        })
    }) {
        return Err(InvalidQuery);
    }
    Ok(json!({"provider":"jellyfin","principal_scope":ALICE_SCOPE,
        "collection_id":row.get::<_,String>(0)?,"title":row.get::<_,String>(1)?,
        "source_revision":row.get::<_,String>(2)?,"metadata":metadata,"state":row.get::<_,String>(4)?,
        "migration_id":row.get::<_,String>(5)?,"observed_at":row.get::<_,String>(6)?,
        "member_count":row.get::<_,u64>(7)?}))
}

pub(super) fn collections(tx: &Transaction, query: &str) -> Result<HttpResponse> {
    let Some(limit) = integer(query, "limit", 100) else {
        return Ok(detail(422, "limit must be an integer"));
    };
    if !(1..=1000).contains(&limit) {
        return Ok(detail(422, "limit must be between 1 and 1000"));
    }
    let stale = match query_values(query, "include_stale")
        .pop()
        .unwrap_or_else(|| "false".into())
        .to_ascii_lowercase()
        .as_str()
    {
        "true" => true,
        "false" => false,
        _ => return Ok(detail(422, "include_stale must be true or false")),
    };
    let mut stmt=tx.prepare(&format!("{COLLECTION_SQL} AND (?2 OR c.state='current') ORDER BY c.title COLLATE NOCASE,c.collection_id LIMIT ?3"))?;
    let rows = stmt
        .query_map(params![ALICE_SCOPE, stale, limit + 1], collection)?
        .collect::<Result<Vec<_>>>()?;
    if rows.len() > limit as usize {
        return Ok(detail(
            422,
            "Migration collection inventory exceeds the configured bound.",
        ));
    }
    Ok(HttpResponse::json(
        200,
        &json!({"principal_scope":ALICE_SCOPE,"collections":rows}),
    ))
}

pub(super) fn members(tx: &Transaction, path: &str, query: &str) -> Result<HttpResponse> {
    let (Some(offset), Some(limit)) = (integer(query, "offset", 0), integer(query, "limit", 100))
    else {
        return Ok(detail(422, "offset and limit must be integers"));
    };
    if offset < 0 || !(1..=1000).contains(&limit) {
        return Ok(detail(422, "offset or limit is outside its allowed range"));
    }
    let id = component(
        path.strip_prefix("/api/v1/media/catalog/collections/")
            .and_then(|s| s.strip_suffix("/members"))
            .ok_or(InvalidQuery)?,
    );
    if id.trim().is_empty() || id.chars().count() > 256 {
        return Ok(detail(422, "collection_id is invalid"));
    }
    let Some(mut page) = tx
        .query_row(
            &format!("{COLLECTION_SQL} AND c.collection_id=?2 AND c.state='current'"),
            params![ALICE_SCOPE, id],
            collection,
        )
        .optional()?
    else {
        return Ok(detail(404, "Collection is unavailable"));
    };
    let mut stmt=tx.prepare("SELECT provider_item_id FROM media_migration_collection_items
        WHERE provider='jellyfin' AND principal_scope=? AND collection_id=? ORDER BY position LIMIT ? OFFSET ?")?;
    let ids = stmt
        .query_map(params![ALICE_SCOPE, id, limit, offset], |r| {
            r.get::<_, String>(0)
        })?
        .collect::<Result<Vec<_>>>()?;
    // Preserve membership order, including stale rows and missing-item stubs.
    let mut lookup = tx.prepare(&format!(
        "SELECT {},release_year,observed_at FROM provider_media_items
        WHERE principal_scope=? AND provider='jellyfin' AND provider_item_id=?",
        authorization::CATALOG_COLUMNS
    ))?;
    let mut items = Vec::new();
    for member in &ids {
        let Some(mut item) = lookup
            .query_row(params![ALICE_SCOPE, member], project)
            .optional()?
        else {
            items.push(json!({"provider_item_id":member}));
            continue;
        };
        // Python get_migration_collection_page passes (membership ID, provider)
        // to _row_to_item in that order. Mirror it only after scoped lookup.
        item["provider"] = json!(member);
        item["provider_item_id"] = json!("jellyfin");
        item["media_identity"]["edition_id"] =
            json!(format!("{}:jellyfin", member.to_ascii_lowercase()));
        items.push(item);
    }
    page["offset"] = json!(offset);
    page["limit"] = json!(limit);
    page["member_provider_item_ids"] = json!(ids);
    page["member_items"] = Value::Array(items);
    Ok(HttpResponse::json(
        200,
        &json!({"principal_scope":ALICE_SCOPE,"collection":page}),
    ))
}

pub(super) fn library(tx: &Transaction) -> Result<HttpResponse> {
    let access=tx.query_row("SELECT enable_all_folders,policy_json,migration_id,observed_at FROM media_migration_library_access
        WHERE provider='jellyfin' AND principal_scope=? AND state='current'",[ALICE_SCOPE],|r|{
        let all:bool=r.get(0)?;
        let policy=authorization::json(r,1)?;
        let ids=policy["enabled_folder_ids"].as_array().ok_or(InvalidQuery)?;
        if policy["enable_all_folders"]!=all || ids.len()>10000 || !ids.iter().all(Value::is_string){return Err(InvalidQuery);}
        Ok(json!({"provider":"jellyfin","principal_scope":ALICE_SCOPE,"enable_all_folders":all,
            "enabled_folder_ids":ids,"state":"current","migration_id":r.get::<_,String>(2)?,"observed_at":r.get::<_,String>(3)?}))
    }).optional()?;
    Ok(match access {
        Some(value) => {
            HttpResponse::json(200, &json!({"principal_scope":ALICE_SCOPE,"access":value}))
        }
        None => detail(404, "Imported library access is unavailable"),
    })
}

fn priority(kind: &str) -> &'static [&'static str] {
    match kind {
        "movie" => &["tmdb", "imdb"],
        "series" => &["tvdb", "tmdb"],
        "episode" => &["tvdb"],
        _ => &[],
    }
}

fn quote(s: &str) -> String {
    use std::fmt::Write;
    let mut result = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            result.push(b as char);
        } else {
            write!(result, "%{b:02X}").unwrap();
        }
    }
    result
}

fn candidate(r: &Row<'_>) -> Result<Value> {
    let provider: String = r.get(0)?;
    let id: String = r.get(1)?;
    let kind: String = r.get(3)?;
    let revision: String = r.get(5)?;
    let review: Option<String> = r.get(7)?;
    let mut reviewed = Value::Null;
    let mut identity = Value::Null;
    let edition = format!("{}:{}", provider.to_ascii_lowercase(), quote(&id));
    if let Some(ns) = review {
        reviewed = json!({"namespace":ns,"external_id":r.get::<_,String>(8)?,"source_revision":revision,
            "reviewed_by":r.get::<_,String>(9)?,"reviewed_at":r.get::<_,String>(10)?});
    }
    if provider == "ozma-local" {
        let ns = reviewed["namespace"]
            .as_str()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let value = reviewed["external_id"].as_str().unwrap_or_default().trim();
        identity = if priority(&kind).contains(&ns.as_str()) && !value.is_empty() {
            json!({"work_id":format!("{kind}:{ns}:{}",quote(value)),"edition_id":edition,"identity_namespace":ns,"identity_value":value,"identity_source":"reviewed"})
        } else {
            json!({"work_id":format!("asset:{edition}"),"edition_id":edition,"identity_namespace":"ozma-asset","identity_value":id})
        };
    } else {
        let ids = authorization::json(r, 6)?;
        let mut by_name = std::collections::BTreeMap::new();
        let mut conflict = false;
        for (key, v) in ids.as_object().ok_or(InvalidQuery)? {
            if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                conflict |= by_name
                    .insert(key.to_ascii_lowercase(), s)
                    .is_some_and(|old| old != s);
            }
        }
        if !conflict {
            for &ns in priority(&kind) {
                if let Some(value) = by_name.get(ns) {
                    identity = json!({"work_id":format!("{kind}:{ns}:{}",quote(value)),"edition_id":edition,"identity_namespace":ns,"identity_value":value});
                    break;
                }
            }
        }
    }
    Ok(
        json!({"provider":provider,"provider_item_id":id,"title":r.get::<_,String>(2)?,"media_type":kind,
        "release_year":r.get::<_,Option<i64>>(4)?,"source_revision":revision,"freshness":"fresh",
        "media_identity":identity,"reviewed_identity":reviewed}),
    )
}

pub(super) fn candidates(tx: &Transaction, path: &str) -> Result<HttpResponse> {
    let parts = path
        .strip_prefix("/api/v1/media/catalog/identity-candidates/")
        .ok_or(InvalidQuery)?
        .split('/')
        .map(component)
        .collect::<Vec<_>>();
    let [kind, ns, value] = parts.as_slice() else {
        return Err(InvalidQuery);
    };
    if kind.chars().count() > 16 || ns.chars().count() > 16 || value.chars().count() > 128 {
        return Ok(detail(422, "Catalog identity candidate query is too long"));
    }
    let kind = kind.to_ascii_lowercase();
    let ns = ns.to_ascii_lowercase();
    let value = value.trim();
    if !priority(&kind).contains(&ns.as_str()) {
        return Ok(detail(
            422,
            "Catalog identity lookup requires a supported scoped media identity.",
        ));
    }
    if value.is_empty() {
        return Ok(detail(
            422,
            "Catalog identity lookup value or result limit is invalid.",
        ));
    }
    let mut stmt=tx.prepare("SELECT provider,provider_item_id,title,media_type,release_year,source_revision,provider_ids,
        CASE WHEN identity_review_source_revision=source_revision AND identity_review_namespace<>'' AND identity_review_value<>'' AND identity_reviewed_by<>'' AND identity_reviewed_at<>'' THEN identity_review_namespace END,
        identity_review_value,identity_reviewed_by,identity_reviewed_at FROM provider_media_items AS item
        WHERE principal_scope=?1 AND media_type=?2 AND freshness='fresh' AND
        (EXISTS(SELECT 1 FROM json_each(item.provider_ids) AS j WHERE lower(j.key)=?3 AND CAST(j.value AS TEXT)=?4)
        OR (identity_review_namespace=?3 AND identity_review_value=?4 AND identity_review_source_revision=source_revision))
        ORDER BY provider,provider_item_id LIMIT 51")?;
    let mut rows = stmt.query(params![ALICE_SCOPE, kind, ns, value])?;
    let mut items = Vec::new();
    let mut truncated = false;
    while let Some(row) = rows.next()? {
        if items.len() == 50 {
            truncated = true;
            break;
        }
        items.push(candidate(row)?);
    }
    Ok(HttpResponse::json(
        200,
        &json!({"principal_scope":ALICE_SCOPE,"items":items,"truncated":truncated}),
    ))
}
