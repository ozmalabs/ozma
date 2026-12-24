// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Read the narrow Jellyfin movie/TMDB fixture dialect. No launch-time
//! catalog, offer, permission, or wall-clock value enters this projection.
use crate::shadow::{
    is_hex_fingerprint, validate_snapshot, ShadowCatalogItem, ShadowDeliveryOffer,
    ShadowOfferGrant, ShadowSnapshot, ShadowViewerBinding,
};
use chrono::DateTime;
use rusqlite::{Error::InvalidQuery, Result, Row, Transaction};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::time::SystemTime;

fn timestamp(text: &str) -> Result<i64> {
    let time = DateTime::parse_from_rfc3339(text).map_err(|_| InvalidQuery)?;
    Ok(time.timestamp_millis())
}

// The shared projection uses milliseconds. Never round a future start
// backwards into the current millisecond. End/revocation times round down.
fn valid_from(text: &str) -> Result<i64> {
    let time = DateTime::parse_from_rfc3339(text).map_err(|_| InvalidQuery)?;
    Ok(time.timestamp_millis() + i64::from(time.timestamp_subsec_nanos() % 1_000_000 != 0))
}

fn json(row: &Row<'_>, column: usize) -> Result<Value> {
    let raw: String = row.get(column)?;
    crate::wire::strict_parse(&raw).map_err(|_| InvalidQuery)
}

fn text(value: &Value, key: &str) -> Result<String> {
    value[key]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .ok_or(InvalidQuery)
}

fn catalog(row: &Row<'_>, scope: &str) -> Result<ShadowCatalogItem> {
    let provider: String = row.get(0)?;
    let id: String = row.get(1)?;
    let media_type: String = row.get(3)?;
    let ids = json(row, 4)?;
    let tmdb = text(&ids, "tmdb")?;
    if provider != "jellyfin"
        || media_type != "movie"
        || ids.as_object().map(|v| v.len()) != Some(1)
        || !tmdb.bytes().all(|b| b.is_ascii_digit())
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.~".contains(&b))
    {
        return Err(InvalidQuery);
    }
    Ok(ShadowCatalogItem {
        work_id: format!("movie:tmdb:{tmdb}"),
        edition_id: format!("jellyfin:{id}"),
        provider,
        provider_item_id: id,
        principal_scope: scope.into(),
        title: row.get(2)?,
        media_type,
        source_revision: row.get(5)?,
        freshness: row.get(6)?,
        observed_at: None,
        provider_user_data: None,
        provider_runtime_ticks: None,
    })
}

fn offer(row: &Row<'_>, scope: &str) -> Result<ShadowDeliveryOffer> {
    let raw: String = row.get(3)?;
    let p = crate::wire::strict_parse(&raw).map_err(|_| InvalidQuery)?;
    let e = &p["verified_readiness_evidence"];
    let offer_id = text(&p, "offer_id")?;
    let work_id = text(&p, "work_id")?;
    let observed = text(&p, "observed_at")?;
    let source_revision = text(&p, "source_revision")?;
    let content = text(e, "content_sha256")?;
    let destination = text(e, "destination_path_sha256")?;
    if p.as_object().map(|o| o.len()) != Some(18)
        || e.as_object().map(|o| o.len()) != Some(12)
        || p["audio_track_ids"] != serde_json::json!([])
        || p["subtitle_track_ids"] != serde_json::json!([])
        || e.get("location_id") != Some(&Value::Null)
        || scope != text(&p, "principal_scope")?
        || offer_id != row.get::<_, String>(0)?
        || work_id != row.get::<_, String>(1)?
        || observed != row.get::<_, String>(2)?
        || source_revision != text(e, "source_revision")?
        || !is_hex_fingerprint(&content)
        || !is_hex_fingerprint(&destination)
        || e.get("estimate_ms") != Some(&Value::Null)
        || p.get("activation_estimate_evidence") != Some(&Value::Null)
        || p.get("activation_time_ms") != Some(&Value::Null)
        || text(e, "kind")? != "destination_readback"
    {
        return Err(InvalidQuery);
    }
    text(e, "reference")?;
    for facts in [&p, e] {
        text(facts, "video_codec")?;
        if facts["width"].as_u64().unwrap_or_default() == 0
            || facts["height"].as_u64().unwrap_or_default() == 0
        {
            return Err(InvalidQuery);
        }
    }
    Ok(ShadowDeliveryOffer {
        offer_id,
        work_id,
        edition_id: text(&p, "edition_id")?,
        rendition_id: text(&p, "rendition_id")?,
        provider: text(&p, "provider")?,
        provider_item_id: text(&p, "provider_item_id")?,
        principal_scope: scope.into(),
        source_revision: source_revision.clone(),
        readiness: text(&p, "readiness")?,
        observed_at_ms: timestamp(&observed)?,
        evidence_kind: Some(text(e, "kind")?),
        evidence_source_revision: Some(source_revision),
        evidence_provider_item_id: Some(text(e, "provider_item_id")?),
        evidence_content_sha256: Some(content),
        evidence_destination_path_sha256: Some(destination),
        evidence_observed_at_ms: Some(timestamp(&text(e, "observed_at")?)?),
        offer_fingerprint: format!("{:x}", Sha256::digest(raw.as_bytes())),
    })
}

fn grant(row: &Row<'_>, scope: &str) -> Result<ShadowOfferGrant> {
    let date = |i: usize, parse: fn(&str) -> Result<i64>| {
        row.get::<_, Option<String>>(i)?
            .as_deref()
            .map(parse)
            .transpose()
    };
    let grant_id: String = row.get(0)?;
    if grant_id.trim().is_empty() {
        return Err(InvalidQuery);
    }
    Ok(ShadowOfferGrant {
        principal_scope: scope.into(),
        grant_id,
        offer_id: row.get(1)?,
        permissions: serde_json::from_value(json(row, 2)?).map_err(|_| InvalidQuery)?,
        valid_from_ms: date(3, valid_from)?,
        valid_until_ms: date(4, timestamp)?,
        revoked_at_ms: date(5, timestamp)?,
    })
}

pub(super) fn load(tx: &Transaction<'_>, viewer: &ShadowViewerBinding) -> Result<ShadowSnapshot> {
    let integrity: String = tx.query_row("PRAGMA main.quick_check(1)", [], |row| row.get(0))?;
    if integrity != "ok" {
        return Err(InvalidQuery);
    }
    for (table, key) in [
        (
            "provider_media_items",
            "provider,principal_scope,provider_item_id",
        ),
        ("media_delivery_offers", "principal_scope,offer_id"),
        ("media_offer_grants", "principal_scope,grant_id"),
    ] {
        let actual: String = tx.query_row(
            "SELECT group_concat(name, ',' ORDER BY pk) FROM pragma_table_xinfo(?1)
             WHERE pk>0 AND type='TEXT' AND \"notnull\" AND hidden=0 AND EXISTS
             (SELECT 1 FROM main.sqlite_schema WHERE type='table' AND name=?1)",
            [table],
            |r| r.get(0),
        )?;
        if actual != key {
            return Err(InvalidQuery);
        }
    }
    let scope = viewer.principal_scope.as_str();
    let catalog_items = tx.prepare("SELECT provider,provider_item_id,title,media_type,provider_ids,source_revision,freshness
        FROM main.provider_media_items WHERE principal_scope COLLATE BINARY=?1")?
        .query_map([scope], |r| catalog(r,scope))?.collect::<Result<Vec<_>>>()?;
    let delivery_offers = tx
        .prepare(
            "SELECT offer_id,work_id,observed_at,payload FROM main.media_delivery_offers
        WHERE principal_scope COLLATE BINARY=?1",
        )?
        .query_map([scope], |r| offer(r, scope))?
        .collect::<Result<Vec<_>>>()?;
    let offer_grants = tx.prepare("SELECT grant_id,offer_id,permissions,valid_from,valid_until,revoked_at FROM main.media_offer_grants
        WHERE principal_scope COLLATE BINARY=?1")?.query_map([scope], |r| grant(r,scope))?.collect::<Result<Vec<_>>>()?;
    let now_ms = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(|_| InvalidQuery)?
        .as_millis() as i64;
    let live = ShadowSnapshot {
        viewer: viewer.clone(),
        now_ms,
        catalog_items,
        delivery_offers,
        offer_grants,
        playback_sessions: vec![],
        progress: vec![],
    };
    validate_snapshot(&live).map_err(|_| InvalidQuery)?;
    Ok(live)
}
