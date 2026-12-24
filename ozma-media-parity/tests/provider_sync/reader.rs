// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Bounded, movie-only test client. Only the parent listener supplies an address.
use super::*;
use chrono::DateTime;
use ozma_media_parity::shadow::{ShadowCatalogItem, ShadowProviderUserData};
use sha2::{Digest, Sha256};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use tokio::{io::AsyncReadExt, net::TcpStream};

#[derive(Clone, Copy, Debug)]
pub(super) enum Failure {
    Revoked,
    Unavailable,
}
use Failure::*;
type Result<T> = std::result::Result<T, Failure>;

async fn get(addr: SocketAddr, viewer: Viewer, target: &str, limit: usize) -> Result<Value> {
    assert_eq!(addr.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
    let request=format!("GET {target} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nAuthorization: MediaBrowser Client=\"Ozma\", Device=\"Ozma Controller\", DeviceId=\"ozma-controller\", Version=\"1.0.0\", Token=\"{}\"\r\n\r\n",viewer.token());
    let mut bytes = Vec::new();
    timeout(Duration::from_millis(500), async {
        let mut socket = TcpStream::connect(addr).await?;
        socket.write_all(request.as_bytes()).await?;
        socket
            .take((limit + 8193) as u64)
            .read_to_end(&mut bytes)
            .await
    })
    .await
    .map_err(|_| Unavailable)?
    .map_err(|_| Unavailable)?;
    let end = bytes
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .filter(|&n| n < 8192)
        .ok_or(Unavailable)?;
    let head = std::str::from_utf8(&bytes[..end]).map_err(|_| Unavailable)?;
    let body = &bytes[end + 4..];
    match head.split_whitespace().nth(1) {
        Some("401" | "403") => return Err(Revoked),
        Some("200") if body.len() <= limit => (),
        _ => return Err(Unavailable),
    }
    // The loopback peer serves only fixed-length JSON. Reject truncation.
    if !head
        .lines()
        .any(|line| line.eq_ignore_ascii_case(&format!("content-length: {}", body.len())))
    {
        return Err(Unavailable);
    }
    serde_json::from_slice(body).map_err(|_| Unavailable)
}

pub(super) fn convert(viewer: Viewer, item: &Value) -> Result<ShadowCatalogItem> {
    let text = |v: &Value| {
        v.as_str()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
            .ok_or(Unavailable)
    };
    let id = text(&item["Id"])?;
    let title = text(&item["Name"])?;
    let tmdb = text(&item["ProviderIds"]["Tmdb"])?;
    if item["Type"] != "Movie" || !tmdb.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Unavailable);
    }
    let revision = if let Some(saved) = item["DateLastSaved"].as_str() {
        saved.into()
    } else {
        // Python fingerprints the projected metadata, excluding viewer state.
        let mut stable = json!({});
        for key in ["Id", "Type", "Name", "ProviderIds", "RunTimeTicks"] {
            if let Some(value) = item.get(key) {
                stable[key] = value.clone();
            }
        }
        stable.sort_all_objects();
        format!("{:x}", Sha256::digest(stable.to_string()))
    };
    let data = &item["UserData"];
    Ok(ShadowCatalogItem {
        provider: "jellyfin".into(),
        principal_scope: viewer.scope(),
        work_id: format!("movie:tmdb:{tmdb}"),
        edition_id: format!("jellyfin:{id}"),
        provider_item_id: id,
        title,
        media_type: "movie".into(),
        source_revision: revision,
        freshness: "fresh".into(),
        observed_at: Some(NOW.into()),
        provider_runtime_ticks: item["RunTimeTicks"].as_i64(),
        provider_user_data: data["Played"]
            .as_bool()
            .map(|played| ShadowProviderUserData {
                played,
                position_ticks: data["PlaybackPositionTicks"].as_i64(),
            }),
    })
}

/// Independently project committed rows after Python has reopened the index.
pub(super) fn check_projection(db: &rusqlite::Connection, viewer: Viewer, observed: &Value) {
    use ozma_media_parity::shadow::{
        project_progress, ShadowCallAuth, ShadowProgress, ShadowSnapshot, ShadowViewerBinding,
    };
    use rusqlite::OptionalExtension;
    let scope = viewer.scope();
    let mut stmt=db.prepare("SELECT raw_reference, freshness, observed_at, source_revision
        FROM provider_media_items WHERE provider='jellyfin' AND principal_scope=? ORDER BY provider_item_id").unwrap();
    let items = stmt
        .query_map([&scope], |r| {
            let raw: String = r.get(0)?;
            let mut item = convert(viewer, &serde_json::from_str(&raw).unwrap()).unwrap();
            item.freshness = r.get(1)?;
            item.observed_at = Some(r.get(2)?);
            assert_eq!(item.source_revision, r.get::<_, String>(3)?);
            Ok(item)
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    let native = db
        .query_row(
            "SELECT work_id,edition_id,position_ms,duration_ms,watched,updated_at
        FROM media_playback_progress WHERE principal_scope=?",
            [&scope],
            |r| {
                Ok(ShadowProgress {
                    principal_scope: scope.clone(),
                    work_id: r.get(0)?,
                    edition_id: r.get(1)?,
                    position_ms: r.get(2)?,
                    duration_ms: r.get(3)?,
                    watched: r.get(4)?,
                    updated_at: r.get(5)?,
                    updated_at_ms: 0,
                })
            },
        )
        .optional()
        .unwrap();
    let snapshot = ShadowSnapshot {
        viewer: ShadowViewerBinding {
            principal_scope: scope,
            principal_user_id: viewer.name().into(),
        },
        now_ms: 0,
        catalog_items: items,
        delivery_offers: vec![],
        offer_grants: vec![],
        playback_sessions: vec![],
        progress: native.into_iter().collect(),
    };
    let auth = ShadowCallAuth {
        authenticated: true,
        principal_kind: Some("user".into()),
        principal_id: Some(viewer.name().into()),
        auth_method: Some("jwt".into()),
        scopes: vec!["read".into()],
    };
    let read = |work: &str, id: &str| {
        let response = project_progress(
            &snapshot,
            &auth,
            &format!("work_id={work}&edition_id=jellyfin:{id}&provider_item_id={id}"),
        );
        assert_eq!(response.status, 200);
        response.body
    };
    assert_eq!(read("movie:tmdb:101", "a")["progress"], observed["native"]);
    for (i, item) in snapshot.catalog_items.iter().enumerate() {
        assert_eq!(
            read(&item.work_id, &item.provider_item_id)["provider_progress"],
            observed["items"][i][4]
        );
    }
}

pub(super) async fn fetch(
    addr: SocketAddr,
    viewer: Viewer,
    since: Option<String>,
    stage: &mut store::Stage<'_>,
) -> Result<String> {
    let me = get(addr, viewer, "/Users/Me", 1024 * 1024).await?;
    if me["Id"] != viewer.name() {
        return Err(Unavailable);
    }
    let mut target = format!(
        "/Items?UserId={}&Recursive=true&IncludeItemTypes=Movie,Series,Episode&Fields={FIELDS}",
        viewer.name()
    );
    if let Some(since) = since {
        target.push_str(&format!("&MinDateLastSaved={}", since.replace('+', "%2B")));
    }
    let mut received = 0;
    let mut watermark = DateTime::parse_from_rfc3339(NOW).unwrap();
    let mut total = None;
    loop {
        let path = format!("{target}&StartIndex={received}&Limit=1");
        let page = get(addr, viewer, &path, 4 * 1024 * 1024).await?;
        let count = page["TotalRecordCount"]
            .as_u64()
            .filter(|n| *n <= 4)
            .ok_or(Unavailable)? as usize;
        let rows = page["Items"].as_array().ok_or(Unavailable)?;
        if total.is_none() {
            stage.begin(count).unwrap();
        }
        if total.replace(count).is_some_and(|old| old != count)
            || rows.len() != usize::from(count > 0)
        {
            return Err(Unavailable);
        }
        for row in rows {
            let item = convert(viewer, row)?;
            if let Some(saved) = row["DateLastSaved"]
                .as_str()
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            {
                watermark = watermark.max(saved);
            }
            stage.push(&item, row["DateLastSaved"].as_str()).unwrap();
            received += 1;
        }
        if received == count {
            return Ok(watermark.to_rfc3339());
        }
    }
}
