// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Bounded, movie-only test client. Only the parent listener supplies an address.
use super::*;
use chrono::{DateTime, TimeDelta};
use ozma_media_parity::shadow::{
    project_progress, ShadowCallAuth, ShadowCatalogItem, ShadowProgress, ShadowProviderUserData,
    ShadowSnapshot, ShadowViewerBinding,
};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    net::{IpAddr, Ipv4Addr, SocketAddr},
};
use tokio::{io::AsyncReadExt, net::TcpStream};

#[derive(Clone, Copy)]
enum Failure {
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

fn convert(viewer: Viewer, item: &Value) -> Result<ShadowCatalogItem> {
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

type Items = BTreeMap<String, ShadowCatalogItem>;

async fn fetch(addr: SocketAddr, viewer: Viewer, since: Option<String>) -> Result<(Items, String)> {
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
    let mut items = Items::new();
    let mut watermark = DateTime::parse_from_rfc3339(NOW).unwrap();
    let mut total = None;
    loop {
        let path = format!("{target}&StartIndex={}&Limit=1", items.len());
        let page = get(addr, viewer, &path, 4 * 1024 * 1024).await?;
        let count = page["TotalRecordCount"]
            .as_u64()
            .filter(|n| *n <= 4)
            .ok_or(Unavailable)? as usize;
        let rows = page["Items"].as_array().ok_or(Unavailable)?;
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
            if items.insert(item.provider_item_id.clone(), item).is_some() {
                return Err(Unavailable);
            }
        }
        if items.len() == count {
            return Ok((items, watermark.to_rfc3339()));
        }
    }
}

#[derive(Default)]
struct Catalog {
    items: Items,
    cursor: Option<String>,
    revision: u64,
    error: Option<Failure>,
}

impl Catalog {
    async fn poll(&mut self, addr: SocketAddr, viewer: Viewer, force_full: bool) -> Value {
        let since = self
            .cursor
            .as_deref()
            .filter(|_| !force_full && self.error.is_none())
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|t| (t - TimeDelta::seconds(300)).to_rfc3339());
        let full = since.is_none();
        match fetch(addr, viewer, since).await {
            Err(error) => {
                self.error = Some(error);
                self.revision += 1;
                for row in self.items.values_mut().filter(|r| r.freshness == "fresh") {
                    row.freshness = "unknown".into();
                }
                Value::Null
            }
            Ok((batch, cursor)) => {
                let mut stale = 0;
                if full {
                    for (id, row) in &mut self.items {
                        if !batch.contains_key(id) && row.freshness != "stale" {
                            row.freshness = "stale".into();
                            stale += 1;
                        }
                    }
                }
                if full
                    || batch
                        .iter()
                        .any(|(id, row)| self.items.get(id) != Some(row))
                {
                    self.revision += 1;
                }
                let received = batch.len();
                self.items.extend(batch);
                self.cursor = Some(cursor);
                self.error = None;
                json!([full, received, stale])
            }
        }
    }

    fn observe(&self, viewer: Viewer) -> Value {
        let (state, error) = match self.error {
            Some(Revoked) => ("revoked", Some("credential_revoked")),
            Some(Unavailable) => ("unavailable", Some("provider_unavailable")),
            None => ("complete", None),
        };
        let state = self.cursor.as_ref().map(|cursor| {
            json!({"cursor":cursor,"state":state,"error":error,"snapshot_revision":self.revision,
            "checked_at":NOW,"completed_at":NOW,"last_full_scan_at":NOW})
        });
        let snapshot = ShadowSnapshot {
            viewer: ShadowViewerBinding {
                principal_scope: viewer.scope(),
                principal_user_id: viewer.name().into(),
            },
            now_ms: 0,
            catalog_items: self.items.values().cloned().collect(),
            delivery_offers: vec![],
            offer_grants: vec![],
            playback_sessions: vec![],
            progress: if viewer == Viewer::Alice {
                vec![ShadowProgress {
                    principal_scope: viewer.scope(),
                    work_id: "movie:tmdb:101".into(),
                    edition_id: "jellyfin:a".into(),
                    position_ms: 899,
                    duration_ms: 1000,
                    watched: false,
                    updated_at: NOW.into(),
                    updated_at_ms: 0,
                }]
            } else {
                vec![]
            },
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
        let rows: Vec<_> = self
            .items
            .iter()
            .map(|(id, item)| {
                let user = item.provider_user_data.as_ref().unwrap();
                json!([
                    id,
                    item.freshness,
                    item.source_revision,
                    {"Played": user.played, "PlaybackPositionTicks": user.position_ticks},
                    read(&item.work_id, id)["provider_progress"]
                ])
            })
            .collect();
        json!({"state":state,"items":rows,"native":read("movie:tmdb:101","a")["progress"]})
    }
}

#[derive(Default)]
pub struct Sync {
    alice: Catalog,
    bob: Catalog,
}
impl Sync {
    pub async fn run(&mut self, addr: SocketAddr, viewer: Viewer, full: bool) -> Value {
        let catalog = match viewer {
            Viewer::Alice => &mut self.alice,
            Viewer::Bob => &mut self.bob,
        };
        let result = catalog.poll(addr, viewer, full).await;
        json!({"result":result,"alice":self.alice.observe(Viewer::Alice),"bob":self.bob.observe(Viewer::Bob)})
    }
}
