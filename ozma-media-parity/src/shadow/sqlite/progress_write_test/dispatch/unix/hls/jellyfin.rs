// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Compatibility tickets bind an existing private VOD package to a login and play session.
use super::*;
use ozma_capability::manifest::CredentialIn;
mod tests;

pub(super) const USER: &str = "11111111-1111-4111-8111-111111111111";
const AUTH: &str = "Authentication required";
const PLAYBACK: &str = "Playback session is unavailable";
const FOREIGN: &str = "Media catalog is not bound to this user";

pub(super) struct Playback {
    session: String,
    item: String,
    play: String,
    hash: String,
    login: String,
    user: String,
    offer: String,
    grant: String,
}
impl Playback {
    fn lookup(worker: &Writer, item: &str, play: &str, hash: &str) -> Result<Self, &'static str> {
        let db = stores::read(&worker.root.join("compat/compat.sqlite")).map_err(|_| STORAGE)?;
        let sql = "SELECT t.token_hash,t.user_id,t.offer_id,t.grant_id FROM compat_stream_tickets t
          JOIN compat_tokens a ON a.token_hash=t.token_hash AND a.user_id=t.user_id
          WHERE t.ticket_hash=? AND t.item_id=? AND t.expires_at>?3 AND t.revoked_at IS NULL
          AND a.expires_at>?3 AND a.revoked_at IS NULL";
        let now = prepare::transcode::now(&worker.root).map_err(|_| STORAGE)?;
        let mut binding = db
            .query_row(sql, rusqlite::params![hash, item, now], |r| {
                Ok(Self {
                    session: String::new(),
                    item: item.into(),
                    play: play.into(),
                    hash: hash.into(),
                    login: r.get(0)?,
                    user: r.get(1)?,
                    offer: r.get(2)?,
                    grant: r.get(3)?,
                })
            })
            .optional()
            .map_err(|_| STORAGE)?
            .ok_or(AUTH)?;
        if direct::connection::viewer(worker, &binding.user).is_none() {
            return Err(AUTH);
        }
        let sql="SELECT h.hls_session_id FROM compat_sessions s LEFT JOIN compat_session_hls h ON h.play_session_id=s.session_id
          WHERE s.session_id=? AND s.item_id=? AND s.token_hash=? AND s.user_id=? AND s.offer_id=? AND s.grant_id=? AND s.state!='stopped'";
        let hls: Option<String> = db
            .query_row(
                sql,
                rusqlite::params![
                    play,
                    item,
                    binding.login,
                    binding.user,
                    binding.offer,
                    binding.grant
                ],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()
            .map_err(|_| STORAGE)?
            .ok_or(PLAYBACK)?;
        binding.session = hls.ok_or(MISSING)?;
        if binding.session != SESSION
            && !(prepare::valid_id(&binding.session)
                && binding.offer == prepare::OFFER
                && worker.root.join("private/connection/transcode").is_file())
        {
            return Err(MISSING);
        }
        if binding.user != USER {
            return Err(FOREIGN);
        }
        if fs::read_to_string(worker.root.join("private/connection/library-scope"))
            .as_deref()
            .ok()
            != Some(SCOPE)
        {
            return Err(FOREIGN);
        }
        Ok(binding)
    }
    pub(super) fn check(
        &self,
        worker: &Writer,
        live: &ticket::Binding,
    ) -> Result<(), &'static str> {
        let current = Self::lookup(worker, &self.item, &self.play, &self.hash)?;
        if self.session != current.session
            || self.session != live.session
            || self.login != current.login
            || self.offer != current.offer
            || self.grant != current.grant
            || live.offer != self.offer
            || live.grant != self.grant
        {
            return Err(GRANT);
        }
        Ok(())
    }
}

fn error(msg: &str) -> HttpResponse {
    if msg == AUTH {
        return HttpResponse::json(401, &json!({"error":AUTH}));
    }
    let status = match msg {
        FOREIGN => 403,
        STORAGE => 503,
        _ => 404,
    };
    HttpResponse::json(status, &json!({"detail":msg}))
}

pub(in super::super) fn dispatch(worker: &Writer, request: HttpRequest, cx: &Cx) -> HttpResponse {
    assert_eq!(request.method, Method::Get);
    assert!(
        request.context.principal.is_none()
            && request.header("authorization").is_none()
            && request.header("cookie").is_none()
    );
    let [credential] = request.context.credentials.as_deref().unwrap_or_default() else {
        return error(AUTH);
    };
    assert_eq!(credential.in_, CredentialIn::Query);
    assert_eq!(credential.name, "api_key");
    assert_eq!(credential.kind, "jellyfin_stream");
    assert!(crate::shadow::query_values(&request.query, "api_key").is_empty());
    let t = &credential.value;
    if t.len() != 43
        || !t
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return error(AUTH);
    }
    let path = request.path.strip_prefix("/emby").unwrap_or(&request.path);
    let parts = path
        .trim_start_matches('/')
        .splitn(6, '/')
        .collect::<Vec<_>>();
    let ["Videos", item, "hls", play, session, asset] = parts.as_slice() else {
        return error(ASSET);
    };
    if ![*item, *play]
        .iter()
        .all(|s| s.len() == 36 && s.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'))
    {
        return error(ASSET);
    }
    if worker.verified(cx).is_err() {
        return error(STORAGE);
    }
    let binding = match Playback::lookup(worker, item, play, &format!("{:x}", Sha256::digest(t))) {
        Ok(b) => b,
        Err(msg) => return error(msg),
    };
    if *session != binding.session {
        return error(MISSING);
    }
    let dual = *session != SESSION
        && prepare::pins(&worker.root, session).is_some_and(|p| p.get(prepare::HIGH[0]).is_some());
    if !prepare::assets(dual).any(|name| name == *asset) {
        return error(ASSET);
    }
    let Some(mut transfer) = Transfer::open(worker, cx, session, asset, None) else {
        return error(ASSET);
    };
    // Pin the original session fingerprint too: even a coordinated replacement
    // of the offer and session rows must not substitute a new source mid-body.
    let live = match authorize(&worker.root, session) {
        Ok(Ok(live)) => live,
        Ok(Err(msg)) => return error(msg),
        Err(_) => return error(STORAGE),
    };
    transfer.binding = Some(live.digest());
    transfer.compat = Some(binding);
    let length = transfer.stamp.len() as usize;
    let first = match transfer.next() {
        Ok(b) => b,
        Err(msg) => return error(msg),
    };
    let reply = if asset.ends_with(".ts") {
        let (tx, rx) = mpsc::channel(1);
        tx.try_send(first).unwrap();
        let mut reply = HttpResponse::new(200, Bytes::new())
            .header("content-type", "video/mp2t")
            .header("content-length", &length.to_string());
        reply.body = ResponseBody::Stream(rx);
        worker.streams.start(transfer, tx);
        reply
    } else {
        if first.len() != length {
            return error(ASSET);
        }
        let Ok(text) = std::str::from_utf8(&first) else {
            return error(ASSET);
        };
        let mut out = String::new();
        for line in text.lines() {
            let uri = line.trim();
            if uri.starts_with('#') || uri.is_empty() {
                if uri.contains("URI=") {
                    return error(ASSET);
                }
                out.push_str(line);
            } else {
                let Some(child) = prepare::assets(dual).find(|name| {
                    if *asset == ASSETS[0] {
                        return name.ends_with("/index.m3u8") && *name == uri;
                    }
                    name.ends_with(".ts")
                        && name.rsplit_once('/').is_some_and(|(dir, file)| {
                            file == uri
                                && asset
                                    .split_once('/')
                                    .is_some_and(|(parent, _)| parent == dir)
                        })
                }) else {
                    return error(ASSET);
                };
                out.push_str(&format!(
                    "/Videos/{item}/hls/{play}/{session}/{child}?api_key={t}&PlaySessionId={play}"
                ));
            }
            out.push('\n');
        }
        HttpResponse::new(200, out).header("content-type", "application/vnd.apple.mpegurl")
    };
    reply.header("cache-control", "private, no-store")
}
