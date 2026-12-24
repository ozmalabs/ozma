// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Single-block native delivery for the private discovery fixture only.
use super::super::super::{authenticated, HttpRequest, HttpResponse, Method};
use super::*;
use crate::shadow::{authorize_delivery_offer, ShadowViewerBinding};
use std::ops::Range;

#[derive(PartialEq)]
struct Binding {
    item: String,
    grant: String,
    fingerprint: String,
    content: String,
    path: String,
}

fn authorize(worker: &Writer, cx: &Cx, port: u16, id: &str) -> Result<Option<Binding>> {
    store::fence(worker, cx)?;
    let mut db = Connection::open_with_flags(
        INDEX,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(Duration::from_millis(100))?;
    let tx = db.transaction()?;
    let viewer = ShadowViewerBinding {
        principal_scope: ALICE_SCOPE.into(),
        principal_user_id: "fixture-user-1".into(),
    };
    let live = crate::shadow::sqlite::authorization::load_discovery(
        &tx,
        &viewer,
        port,
        playback_time(&tx)?,
    )?;
    let Some((offer, grant)) = authorize_delivery_offer(&live, ALICE_SCOPE, id, live.now_ms) else {
        return Ok(None);
    };
    if offer.provider != "jellyfin" || offer.rendition_id != "jellyfin-source:source1" {
        return Ok(None);
    }
    Ok(Some(Binding {
        item: offer.provider_item_id.clone(),
        grant: grant.grant_id.clone(),
        fingerprint: offer.offer_fingerprint.clone(),
        content: offer.evidence_content_sha256.clone().ok_or(InvalidQuery)?,
        path: offer
            .evidence_destination_path_sha256
            .clone()
            .ok_or(InvalidQuery)?,
    }))
}

async fn verified(worker: &Writer, port: u16, binding: &Binding) -> Option<Vec<u8>> {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    reader::verify_viewer(addr, Viewer::Alice).await.ok()?;
    let target = format!("/Items/{}?UserId=alice&Fields=Path", binding.item);
    let item = reader::get(addr, Viewer::Alice, &target, MIB).await.ok()?;
    if item["Id"] != binding.item {
        return None;
    }
    let path = local(&worker.root.join("sources"), &binding.item, &item["Path"])?;
    if digest(path.as_os_str().as_encoded_bytes()) != binding.path {
        return None;
    }
    // Deliver only the exact bounded buffer that was hashed. Never reopen it.
    let data = stable_bytes(&path, 64 * 1024)?;
    (digest(&data) == binding.content).then_some(data)
}

fn tag_matches(request: &HttpRequest, key: &str, etag: &str, weak: bool) -> Option<bool> {
    let fields: Vec<_> = request
        .headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.as_str())
        .collect();
    if fields.is_empty() {
        return None;
    }
    let value = fields.join(",");
    let mut rest = value.trim();
    if rest == "*" {
        return Some(true);
    }
    let mut matched = false;
    while !rest.is_empty() {
        if let Some(next) = rest.strip_prefix(',') {
            rest = next.trim_start();
            continue;
        }
        let tag = rest.strip_prefix("W/").unwrap_or(rest);
        let Some(quoted) = tag.strip_prefix('"') else {
            return Some(false);
        };
        let Some((opaque, tail)) = quoted.split_once('"') else {
            return Some(false);
        };
        if opaque.bytes().any(|b| b < 33 || b == 127) {
            return Some(false);
        }
        matched |= (weak || tag == rest) && &tag[..opaque.len() + 2] == etag;
        rest = tail.trim_start();
        if !rest.is_empty() && !rest.starts_with(',') {
            return Some(false);
        }
    }
    Some(matched)
}

fn byte_range(field: &str, size: usize) -> Option<Range<usize>> {
    let (unit, range) = field.trim().split_once('=')?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (left, right) = range.split_once('-')?;
    let number = |s: &str| {
        if s.len() > 20 || !s.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        Some(s.parse::<u128>().ok()?.min(size as u128) as usize)
    };
    let (start, end) = if left.is_empty() {
        (size - number(right)?, size)
    } else {
        (
            number(left)?,
            if right.is_empty() {
                size
            } else {
                (number(right)? + 1).min(size)
            },
        )
    };
    (start < end).then_some(start..end)
}

fn response(request: &HttpRequest, data: Vec<u8>, hash: &str) -> HttpResponse {
    let etag = format!("\"{hash}\"");
    let validators = |reply: HttpResponse| {
        reply
            .header("etag", &etag)
            .header("cache-control", "private, no-store")
    };
    if tag_matches(request, "if-match", &etag, false) == Some(false) {
        return validators(HttpResponse::new(412, Vec::new()));
    }
    if tag_matches(request, "if-none-match", &etag, true) == Some(true) {
        return validators(HttpResponse::new(304, Vec::new()));
    }
    let size = data.len();
    let range = request.header("range").filter(|v| {
        !v.is_empty()
            && request.method == Method::Get
            && request.header("if-range").is_none_or(|v| v == etag)
    });
    let reply = if let Some(field) = range {
        let Some(span) = byte_range(field, size) else {
            return HttpResponse::json(
                416,
                &json!({"detail":"Requested byte range is not satisfiable"}),
            )
            .header("content-range", &format!("bytes */{size}"))
            .header("accept-ranges", "bytes");
        };
        HttpResponse::new(206, data[span.clone()].to_vec())
            .header("content-length", &span.len().to_string())
            .header(
                "content-range",
                &format!("bytes {}-{}/{size}", span.start, span.end - 1),
            )
    } else {
        HttpResponse::new(
            200,
            if request.method == Method::Head {
                Vec::new()
            } else {
                data
            },
        )
        .header("content-length", &size.to_string())
    };
    validators(reply)
        .header("accept-ranges", "bytes")
        .header("content-type", "video/mp4")
        .header("x-content-type-options", "nosniff")
}

pub(in super::super::super) async fn serve(
    worker: &Writer,
    request: HttpRequest,
    cx: &Cx,
) -> HttpResponse {
    let auth = authenticated(&request);
    let missing = || HttpResponse::json(404, &json!({"detail":"Media offer is unavailable"}));
    let unavailable = || {
        HttpResponse::json(
            503,
            &json!({"detail":"Media offer authorization is unavailable"}),
        )
    };
    if auth.auth_method != "jwt"
        || auth.principal_kind != "user"
        || auth.principal_id != "fixture-user-1"
        || !auth.scopes.iter().any(|s| s == "read" || s == "admin")
    {
        return HttpResponse::json(
            403,
            &json!({"detail":"Media offer is not bound to this authenticated user"}),
        );
    }
    let Some(&port) = worker.discovery_port.get() else {
        return missing();
    };
    let Some(key) = request
        .path
        .strip_prefix("/api/v1/media/offers/")
        .and_then(|s| s.strip_suffix("/content"))
    else {
        return missing();
    };
    let id = key.replace("%3A", ":").replace("%3a", ":");
    if !id
        .strip_prefix("jellyfin:")
        .is_some_and(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return missing();
    }
    let binding = match authorize(worker, cx, port, &id) {
        Ok(Some(b)) => b,
        Ok(None) => return missing(),
        Err(_) => return unavailable(),
    };
    let Some(data) = verified(worker, port, &binding).await else {
        return HttpResponse::json(404, &json!({"detail":"Media offer bytes are unavailable"}));
    };
    match authorize(worker, cx, port, &id) {
        Ok(Some(current)) if current == binding => response(&request, data, &binding.content),
        Ok(_) => missing(),
        Err(_) => unavailable(),
    }
}

#[path = "content_test.rs"]
mod tests;
