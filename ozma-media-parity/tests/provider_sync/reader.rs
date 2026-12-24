// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Bounded, movie-only test client. Only the parent listener supplies an address.
use super::*;
use chrono::DateTime;
use sha2::{Digest, Sha256};
use shadow::{ShadowCatalogItem, ShadowProviderUserData};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use tokio::{io::AsyncReadExt, net::TcpStream};

#[derive(Clone, Copy, Debug)]
pub(super) enum Failure {
    Storage,
    Revoked,
    Unavailable,
}
use Failure::*;
type Result<T> = std::result::Result<T, Failure>;

pub(super) async fn get(
    addr: SocketAddr,
    viewer: Viewer,
    target: &str,
    limit: usize,
) -> Result<Value> {
    let (_, body) = request(addr, viewer, target, limit, false).await?;
    serde_json::from_slice(&body).map_err(|_| Unavailable)
}

pub(super) async fn request(
    addr: SocketAddr,
    viewer: Viewer,
    target: &str,
    limit: usize,
    range: bool,
) -> Result<(String, Vec<u8>)> {
    assert_eq!(addr.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
    let extra = if range { "Range: bytes=0-0\r\n" } else { "" };
    let request=format!("GET {target} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n{extra}Authorization: MediaBrowser Client=\"Ozma\", Device=\"Ozma Controller\", DeviceId=\"ozma-controller\", Version=\"1.0.0\", Token=\"{}\"\r\n\r\n",viewer.token());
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
        Some(code) if code == (if range { "206" } else { "200" }) && body.len() <= limit => (),
        _ => return Err(Unavailable),
    }
    // The loopback peer serves only fixed-length JSON. Reject truncation.
    if !head
        .lines()
        .any(|line| line.eq_ignore_ascii_case(&format!("content-length: {}", body.len())))
    {
        return Err(Unavailable);
    }
    Ok((head.to_owned(), body.to_vec()))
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
    let tmdb = text(&item["ProviderIds"][TMDB])?;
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

pub(super) async fn verify_viewer(addr: SocketAddr, viewer: Viewer) -> Result<()> {
    let me = get(addr, viewer, "/Users/Me", 1024 * 1024).await?;
    if me["Id"] != viewer.name() {
        return Err(Unavailable);
    }
    Ok(())
}

pub(super) async fn fetch(
    addr: SocketAddr,
    viewer: Viewer,
    since: Option<String>,
    stage: &mut store::Stage<'_>,
) -> Result<String> {
    verify_viewer(addr, viewer).await?;
    stage.verify().map_err(|_| Storage)?;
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
            stage.begin(count).map_err(|_| Storage)?;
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
            stage
                .push(
                    &item,
                    row["DateLastSaved"].as_str(),
                    row["ProductionYear"].as_i64(),
                )
                .map_err(|_| Storage)?;
            received += 1;
        }
        if received == count {
            return Ok(watermark.to_rfc3339());
        }
    }
}
