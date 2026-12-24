// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Read Jellyfin TMDB movies and unreviewed local scan assets. No launch-time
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

pub(super) fn json(row: &Row<'_>, column: usize) -> Result<Value> {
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

// Python case-folds provider namespaces. Keep the fixture's single-ID rule
// so that differently cased duplicates cannot select conflicting works.
pub(super) fn tmdb_id(ids: &Value) -> Result<&str> {
    let fields = ids
        .as_object()
        .filter(|v| v.len() == 1)
        .ok_or(InvalidQuery)?;
    let (key, value) = fields.iter().next().ok_or(InvalidQuery)?;
    if !key.eq_ignore_ascii_case("tmdb") {
        return Err(InvalidQuery);
    }
    value
        .as_str()
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .ok_or(InvalidQuery)
}

#[test]
fn tmdb_identity_case_and_conflicts() {
    use serde_json::json;
    for key in ["Tmdb", "tmdb", "TMDB"] {
        assert_eq!(tmdb_id(&json!({(key):"101"})).unwrap(), "101");
    }
    for ids in [
        json!({"tmdb":"101","Tmdb":"102"}),
        json!({"Tmdb":101}),
        json!({"Tmdb":""}),
        json!({"Imdb":"101"}),
    ] {
        assert!(tmdb_id(&ids).is_err());
    }
}

pub(super) const CATALOG_COLUMNS: &str = "provider,provider_item_id,title,media_type,provider_ids,source_revision,freshness,
        raw_reference,identity_review_namespace IS NULL AND identity_review_value IS NULL AND
        identity_review_source_revision IS NULL AND identity_reviewed_by IS NULL AND identity_reviewed_at IS NULL,
        metadata_overrides";

pub(super) fn catalog(row: &Row<'_>, scope: &str) -> Result<ShadowCatalogItem> {
    let provider: String = row.get(0)?;
    let id: String = row.get(1)?;
    let media_type: String = row.get(3)?;
    let ids = json(row, 4)?;
    let source_revision: String = row.get(5)?;
    if media_type != "movie" || !row.get::<_, bool>(8)? || json(row, 9)? != serde_json::json!({}) {
        return Err(InvalidQuery);
    }
    let edition_id = format!("{provider}:{id}");
    let work_id = match provider.as_str() {
        "jellyfin" => {
            let tmdb = tmdb_id(&ids)?;
            if !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.~".contains(&b))
            {
                return Err(InvalidQuery);
            }
            format!("movie:tmdb:{tmdb}")
        }
        "ozma-local" => {
            let reference = json(row, 7)?;
            let root = reference["root_index"].as_u64().ok_or(InvalidQuery)?;
            let relative = text(&reference, "relative_path")?;
            // Match register_local_library without resolving or opening any path.
            let key = Sha256::digest(format!("{root}\0{relative}"));
            if ids != serde_json::json!({})
                || reference.as_object().map(|v| v.len()) != Some(2)
                || relative.contains('\0')
                || relative
                    .split('/')
                    .any(|part| matches!(part, "" | "." | ".."))
                || id != format!("{key:x}")
                || !is_hex_fingerprint(&source_revision)
            {
                return Err(InvalidQuery);
            }
            format!("asset:{edition_id}")
        }
        _ => return Err(InvalidQuery),
    };
    Ok(ShadowCatalogItem {
        work_id,
        edition_id,
        provider,
        provider_item_id: id,
        principal_scope: scope.into(),
        title: row.get(2)?,
        media_type,
        source_revision,
        freshness: row.get(6)?,
        observed_at: None,
        provider_user_data: None,
        provider_runtime_ticks: None,
    })
}

// Only the marked Unix test supplies a trusted origin. Never infer one from
// an offer, resolve a path, or contact the source during authorization.
fn discovery_shape(p: &Value, origin: &str) -> Result<()> {
    let e = &p["verified_readiness_evidence"];
    let id = text(p, "provider_item_id")?;
    let scope = text(p, "principal_scope")?;
    let digest = Sha256::digest(format!("{scope}\0{id}\0source1"));
    let expected = format!("jellyfin:{}", &format!("{digest:x}")[..32]);
    if id.len() != 32
        || !id.bytes().all(|b| b.is_ascii_hexdigit())
        || p["offer_id"] != expected
        || p["edition_id"] != format!("jellyfin:{id}")
        || p["rendition_id"] != "jellyfin-source:source1"
        || e["reference"] != format!("jellyfin:{id}:source1")
        || e["location_id"] != origin
        || !is_hex_fingerprint(&text(p, "source_revision")?)
        || p["audio_track_ids"] != serde_json::json!(["1"])
        || p["subtitle_track_ids"] != serde_json::json!([])
        || p["video_codec"] != "mpeg4"
        || p["width"] != 160
        || p["height"] != 90
        || ["observed_at", "video_codec", "width", "height"]
            .iter()
            .any(|k| p[*k] != e[*k])
    {
        return Err(InvalidQuery);
    }
    Ok(())
}

fn offer(row: &Row<'_>, scope: &str, origin: Option<&str>) -> Result<ShadowDeliveryOffer> {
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
        || e.get("location_id").is_none()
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
    let reference = text(e, "reference")?;
    let provider = text(&p, "provider")?;
    let provider_item_id = text(&p, "provider_item_id")?;
    if text(e, "provider_item_id")? != provider_item_id || p["readiness"] != "ready" {
        return Err(InvalidQuery);
    }
    let discovered = origin.is_some()
        && (offer_id.starts_with("jellyfin:")
            || text(&p, "rendition_id")?.starts_with("jellyfin-source:"));
    if provider == "jellyfin" && discovered {
        discovery_shape(&p, origin.ok_or(InvalidQuery)?)?;
    } else if !e["location_id"].is_null() {
        return Err(InvalidQuery);
    }
    match provider.as_str() {
        "ozma-local" => {
            if !is_hex_fingerprint(&provider_item_id)
                || offer_id != format!("ozma-local:{provider_item_id}")
                || work_id != format!("asset:{offer_id}")
                || p["edition_id"] != offer_id
                || p["rendition_id"] != "source"
                || reference != format!("local-readback:{provider_item_id}")
                || content != source_revision
                || e["observed_at"] != observed
                || ["video_codec", "width", "height"]
                    .iter()
                    .any(|key| p[*key] != e[*key])
            {
                return Err(InvalidQuery);
            }
            let mut streams = std::collections::HashSet::new();
            for key in ["audio_track_ids", "subtitle_track_ids"] {
                for value in p[key].as_array().ok_or(InvalidQuery)? {
                    let id = value.as_str().ok_or(InvalidQuery)?;
                    let index = id.parse::<u32>().map_err(|_| InvalidQuery)?;
                    if index.to_string() != id || !streams.insert(index) {
                        return Err(InvalidQuery);
                    }
                }
            }
        }
        "jellyfin" if discovered => (),
        "jellyfin"
            if p["audio_track_ids"] == serde_json::json!([])
                && p["subtitle_track_ids"] == serde_json::json!([])
                && p["edition_id"] == format!("jellyfin:{provider_item_id}")
                && !offer_id.starts_with("ozma-local:") => {}
        _ => return Err(InvalidQuery),
    }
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
        provider,
        provider_item_id,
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
    load_index(tx, viewer, None)
}

#[cfg(all(test, target_os = "linux"))]
pub(super) fn load_discovery(
    tx: &Transaction<'_>,
    viewer: &ShadowViewerBinding,
    port: u16,
    now_ms: i64,
) -> Result<ShadowSnapshot> {
    if viewer.principal_user_id != "fixture-user-1"
        || viewer.principal_scope != "viewer:fixture-user-1"
        || port < 1024
    {
        return Err(InvalidQuery);
    }
    tx.query_row(
        "SELECT 1 FROM main.ozma_parity_provider_sync WHERE scope=? AND port=?",
        rusqlite::params![viewer.principal_scope, port],
        |_| Ok(()),
    )?;
    let origin = format!("http://127.0.0.1:{port}");
    let mut live = load_index(tx, viewer, Some(&origin))?;
    live.now_ms = now_ms;
    Ok(live)
}

fn load_index(
    tx: &Transaction<'_>,
    viewer: &ShadowViewerBinding,
    origin: Option<&str>,
) -> Result<ShadowSnapshot> {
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
    let catalog_items = tx
        .prepare(&format!(
            "SELECT {CATALOG_COLUMNS}
        FROM main.provider_media_items WHERE principal_scope COLLATE BINARY=?1"
        ))?
        .query_map([scope], |r| catalog(r, scope))?
        .collect::<Result<Vec<_>>>()?;
    let delivery_offers = tx
        .prepare(
            "SELECT offer_id,work_id,observed_at,payload FROM main.media_delivery_offers
        WHERE principal_scope COLLATE BINARY=?1",
        )?
        .query_map([scope], |r| offer(r, scope, origin))?
        .collect::<Result<Vec<_>>>()?;
    let offer_grants = tx.prepare("SELECT grant_id,offer_id,permissions,valid_from,valid_until,revoked_at FROM main.media_offer_grants
        WHERE principal_scope COLLATE BINARY=?1")?.query_map([scope], |r| grant(r,scope))?.collect::<Result<Vec<_>>>()?;
    for offer in delivery_offers
        .iter()
        .filter(|o| origin.is_some() && o.offer_id.starts_with("jellyfin:"))
    {
        if !catalog_items.iter().any(|item| {
            item.provider == "jellyfin"
                && item.provider_item_id == offer.provider_item_id
                && item.work_id == offer.work_id
        }) {
            return Err(InvalidQuery);
        }
        for grant in offer_grants.iter().filter(|g| g.offer_id == offer.offer_id) {
            let start = grant.valid_from_ms.ok_or(InvalidQuery)?;
            let at = DateTime::from_timestamp_millis(start)
                .ok_or(InvalidQuery)?
                .to_rfc3339();
            let digest = Sha256::digest(format!("{scope}\0{}\0{at}", offer.offer_id));
            if grant.grant_id != format!("jellyfin-viewer:{}", &format!("{digest:x}")[..32])
                || grant.permissions != ["playback.read"]
                || grant.valid_until_ms != Some(start + 300_000)
                || (grant.revoked_at_ms.is_none() && start != offer.observed_at_ms)
            {
                return Err(InvalidQuery);
            }
        }
    }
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
