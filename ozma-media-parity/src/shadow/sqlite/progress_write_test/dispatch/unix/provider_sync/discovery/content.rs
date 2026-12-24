// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Bounded native delivery for the private discovery fixture only.
use super::super::super::{authenticated, HttpRequest, HttpResponse, Method};
use super::*;
use crate::shadow::{authorize_delivery_offer, ShadowViewerBinding};
use ozma_capability::capability::ResponseBody;
use std::ops::Range;
use std::{io::Write, os::unix::fs::FileExt};
use tokio::{net::UnixStream, sync::mpsc};

const GATE: &str = "private/content.sock";
const LOG: &str = "private/content-blocks";

pub(in super::super::super) fn issue(
    worker: &Writer,
    request: HttpRequest,
    cx: &Cx,
) -> HttpResponse {
    use ozma_controller_auth::jwt;
    let auth = authenticated(&request);
    assert!(request.header("cookie").is_none());
    let missing = || HttpResponse::json(404, &json!({"detail":"Media offer is unavailable"}));
    let unavailable = || {
        HttpResponse::json(
            503,
            &json!({"detail":"Media content ticket signing is unavailable"}),
        )
    };
    if auth.auth_method != "jwt"
        || auth.principal_kind != "user"
        || auth.principal_id != "fixture-user-1"
        || request.context.session.is_some()
        || !auth.scopes.iter().any(|s| s == "read" || s == "admin")
    {
        return HttpResponse::json(
            403,
            &json!({"detail":"Media content is not bound to this authenticated user"}),
        );
    }
    let (Some(ring), Some(&port)) = (&worker.issuer, worker.discovery_port.get()) else {
        return unavailable();
    };
    let Some(path) = request.path.strip_suffix("-ticket") else {
        return missing();
    };
    let Some(hex) = path
        .strip_prefix("/api/v1/media/offers/jellyfin%3A")
        .and_then(|s| s.strip_suffix("/content"))
        .filter(|s| {
            s.len() == 32
                && s.bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        })
    else {
        return missing();
    };
    let id = format!("jellyfin:{hex}");
    let binding = match authorize(worker, cx, port, &id) {
        Ok(Some(b)) => b,
        Ok(None) => return missing(),
        Err(_) => return unavailable(),
    };
    let now = jwt::now_secs() as i64;
    let payload = json!({"sub":auth.principal_id,"scopes":["read"],"iat":now,"exp":now+300,
        "aud":jwt::MEDIA_CONTENT_AUDIENCE,"offer_id":id,"grant_id":binding.grant,
        "source_revision":binding.revision,"principal_scope":ALICE_SCOPE});
    let Ok(ticket) = ring.sign_token(&jwt::b64url(payload.to_string().as_bytes()), false) else {
        return unavailable();
    };
    match authorize(worker, cx, port, &id) {
        Ok(Some(current)) if current == binding => (),
        Ok(_) => return missing(),
        Err(_) => return unavailable(),
    }
    // Negative fixture: the real Host must drop a broader worker cookie.
    let cookie_path = if worker.root.join("private/bad-cookie-path").exists() {
        "/api/v1/media/offers/"
    } else {
        path
    };
    // Only private fixture configuration selects TLS, never forwarded headers.
    let secure = if worker
        .root
        .join(super::super::super::tickets::HTTPS)
        .exists()
        && !worker.root.join("private/omit-secure").exists()
    {
        "; Secure"
    } else {
        ""
    };
    let cookie = format!(
        "ozma_media_content={ticket}; HttpOnly; Max-Age=300; Path={cookie_path}; SameSite=strict{secure}"
    );
    HttpResponse::json(200, &json!({"content_url":path,"expires_in":300}))
        .header("cache-control", "no-store")
        .header("set-cookie", &cookie)
}

struct Transfer {
    worker: Writer,
    cx: Cx,
    port: u16,
    id: String,
    binding: Binding,
    source: VerifiedFile,
    span: Range<usize>,
}

impl Transfer {
    fn next(&mut self) -> Option<Vec<u8>> {
        if authorize(&self.worker, &self.cx, self.port, &self.id).ok()?? != self.binding
            || !self.source.unchanged()
        {
            return None;
        }
        let n = BLOCK.min(self.span.len());
        let mut block = vec![0; n];
        self.source
            .file
            .read_exact_at(&mut block, self.span.start as u64)
            .ok()?;
        if !self.source.unchanged() || store::fence(&self.worker, &self.cx).is_err() {
            return None;
        }
        self.span.start += n;
        Some(block)
    }

    fn stream(mut self, worker: &Writer, mut reply: HttpResponse) -> HttpResponse {
        let (tx, rx) = mpsc::channel(1);
        reply.body = ResponseBody::Stream(rx);
        worker.streams.spawn(move |stop| async move {
            let mut gate = None;
            let path = self.worker.root.join(GATE);
            let mut log = fs::OpenOptions::new()
                .append(true)
                .open(self.worker.root.join(LOG))
                .ok();
            let reason = pump(&tx, stop, &mut gate, &path, &mut log, || {
                if self.span.is_empty() {
                    Ok(None)
                } else {
                    self.next().map(Some).ok_or(())
                }
            })
            .await;
            drop(self);
            drop(tx);
            if let Some(mut gate) = gate {
                let _ = gate.write_u8(reason).await;
            }
        });
        reply
    }
}

// A private rendezvous can pause the producer immediately after block one.
// Neither HTTP input nor provider data can enable it.
async fn pump(
    tx: &mpsc::Sender<axum::body::Bytes>,
    mut stop: tokio::sync::watch::Receiver<bool>,
    gate: &mut Option<UnixStream>,
    path: &Path,
    log: &mut Option<fs::File>,
    mut next: impl FnMut() -> std::result::Result<Option<Vec<u8>>, ()>,
) -> u8 {
    let send = async {
        let mut first = true;
        loop {
            // Never read ahead of the one-slot response channel.
            let Ok(slot) = tx.reserve().await else {
                return b'C';
            };
            let block = match next() {
                Ok(Some(block)) => block,
                Ok(None) => return b'D',
                Err(()) => return b'R',
            };
            slot.send(block.into());
            if let Some(log) = log {
                log.write_all(b".").unwrap();
            }
            if first && path.exists() {
                *gate = Some(UnixStream::connect(path).await.unwrap());
                if !matches!(
                    timeout(LIMIT, gate.as_mut().unwrap().read_u8()).await,
                    Ok(Ok(1))
                ) {
                    return b'T';
                }
            }
            first = false;
        }
    };
    tokio::select! {
        biased;
        _ = stop.changed() => b'S',
        _ = tx.closed() => b'C',
        reason = send => reason,
    }
}

#[derive(PartialEq)]
struct Binding {
    item: String,
    revision: String,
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
        revision: offer.source_revision.clone(),
        grant: grant.grant_id.clone(),
        fingerprint: offer.offer_fingerprint.clone(),
        content: offer.evidence_content_sha256.clone().ok_or(InvalidQuery)?,
        path: offer
            .evidence_destination_path_sha256
            .clone()
            .ok_or(InvalidQuery)?,
    }))
}

async fn verified(worker: &Writer, port: u16, binding: &Binding) -> Option<VerifiedFile> {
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
    let source = VerifiedFile::open(&path, 10 * MIB)?;
    (source.hash == binding.content).then_some(source)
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

fn response(request: &HttpRequest, size: usize, hash: &str) -> (HttpResponse, Range<usize>) {
    let etag = format!("\"{hash}\"");
    let validators = |reply: HttpResponse| {
        reply
            .header("etag", &etag)
            .header("cache-control", "private, no-store")
    };
    if tag_matches(request, "if-match", &etag, false) == Some(false) {
        return (validators(HttpResponse::new(412, Vec::new())), 0..0);
    }
    if tag_matches(request, "if-none-match", &etag, true) == Some(true) {
        return (validators(HttpResponse::new(304, Vec::new())), 0..0);
    }

    let range = request.header("range").filter(|v| {
        !v.is_empty()
            && request.method == Method::Get
            && request.header("if-range").is_none_or(|v| v == etag)
    });
    let (reply, span) = if let Some(field) = range {
        let Some(span) = byte_range(field, size) else {
            return (
                HttpResponse::json(
                    416,
                    &json!({"detail":"Requested byte range is not satisfiable"}),
                )
                .header("content-range", &format!("bytes */{size}"))
                .header("accept-ranges", "bytes"),
                0..0,
            );
        };
        (
            HttpResponse::new(206, Vec::new())
                .header("content-length", &span.len().to_string())
                .header(
                    "content-range",
                    &format!("bytes {}-{}/{size}", span.start, span.end - 1),
                ),
            span,
        )
    } else {
        (
            HttpResponse::new(200, Vec::new()).header("content-length", &size.to_string()),
            if request.method == Method::Head {
                0..0
            } else {
                0..size
            },
        )
    };
    (
        validators(reply)
            .header("accept-ranges", "bytes")
            .header("content-type", "video/mp4")
            .header("x-content-type-options", "nosniff"),
        span,
    )
}

pub(in super::super::super) async fn serve(
    worker: &Writer,
    request: HttpRequest,
    cx: &Cx,
) -> HttpResponse {
    let auth = authenticated(&request);
    assert!(request.header("cookie").is_none());
    assert!(request
        .headers
        .iter()
        .all(|(_, v)| !v.contains("ozma_media_content") && !v.contains("private-cookie")));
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
    if let Some(session) = &request.context.session {
        let expected = super::super::super::tickets::binding(
            &auth.principal_id,
            ALICE_SCOPE,
            &id,
            &binding.grant,
            &binding.revision,
        );
        if session != &expected {
            return missing();
        }
    }
    let Some(source) = verified(worker, port, &binding).await else {
        return HttpResponse::json(404, &json!({"detail":"Media offer bytes are unavailable"}));
    };
    match authorize(worker, cx, port, &id) {
        Ok(Some(current)) if current == binding => {
            let (reply, span) = response(&request, source.stamp.len() as usize, &binding.content);
            if span.is_empty() {
                return reply;
            }
            let mut transfer = Transfer {
                worker: worker.clone(),
                cx: cx.clone(),
                port,
                id,
                binding,
                source,
                span,
            };
            if transfer.span.len() <= BLOCK {
                let Some(bytes) = transfer.next() else {
                    return missing();
                };
                let mut small = HttpResponse::new(reply.status, bytes);
                small.headers = reply.headers;
                return small;
            }
            transfer.stream(worker, reply)
        }
        Ok(_) => missing(),
        Err(_) => unavailable(),
    }
}

#[path = "content_test.rs"]
mod tests;
