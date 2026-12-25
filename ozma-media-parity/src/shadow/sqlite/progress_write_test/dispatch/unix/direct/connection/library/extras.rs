// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Compatibility responses, token-scoped sessions and bounded synthetic bytes.
use super::*;
use ozma_capability::capability::{Body, ResponseBody};
mod tests;

const LOG: &str = "private/connection/capability-attempts";
const GATE: &str = "private/bitrate.sock";
const BLOCK: usize = 64 * 1024;
const MAX: usize = 5_000_000;

fn current(worker: &Writer, cx: &Cx, t: &str, user: &str) -> bool {
    bound(worker, cx)
        && mutations::user(&worker.root, t).ok().flatten().as_deref() == Some(user)
        && viewer(worker, user).is_some()
}

pub(in super::super) async fn capabilities(
    worker: &Writer,
    cx: &Cx,
    request: HttpRequest,
    user: &str,
) -> HttpResponse {
    let Some(t) = token(&request).map(str::to_owned) else {
        return unauthorized();
    };
    // The controller accepts opaque bytes and discards them. Never accumulate
    // a streamed request or log its contents.
    let size = match request.body {
        Body::Empty => 0,
        Body::Inline(b) => b.len(),
        Body::Stream(mut stream) => {
            let mut size = 0;
            while size <= BLOCK {
                match stream.next().await {
                    Ok(Some(chunk)) => size += chunk.len(),
                    Ok(None) => break,
                    Err(_) => return unavailable(),
                }
            }
            size
        }
    };
    if !current(worker, cx, &t, user) {
        return unauthorized();
    }
    if fs::OpenOptions::new()
        .append(true)
        .open(worker.root.join(LOG))
        .and_then(|mut f| f.write_all(b"C"))
        .is_err()
    {
        return unavailable();
    }
    if size > BLOCK {
        return detail(413, "Session capabilities exceed the supported size");
    }
    mutations::after_commit(worker);
    HttpResponse::new(204, Vec::new())
}

pub(super) fn standalone(
    worker: &Writer,
    cx: &Cx,
    request: &HttpRequest,
    user: &str,
    path: &[&str],
    q: &Query,
) -> Option<HttpResponse> {
    Some(match path {
        ["DisplayPreferences", id] => {
            if q.last("userId") != Some(user) {
                return Some(wrong_user());
            }
            if *id != "usersettings"
                || !q
                    .last("client")
                    .is_some_and(|s| (1..=64).contains(&s.chars().count()))
            {
                return Some(detail(404, "Display preferences are unavailable"));
            }
            response(
                200,
                json!({"Id":id,"SortBy":"SortName","IndexBy":"SortName","RememberIndexing":false,
                "PrimaryImageWidth":250,"PrimaryImageHeight":250,"CustomPrefs":{}}),
            )
        }
        ["Shows", "NextUp"] if q.last("userId") != Some(user) => wrong_user(),
        ["Shows", "NextUp"] | ["SyncPlay", "List"] => response(200, json!([])),
        ["Playback", "BitrateTest"] => {
            let Ok(n) = q.last("Size").unwrap_or("500000").trim().parse::<i128>() else {
                return Some(detail(400, "Requested bitrate test size is invalid"));
            };
            if !(1..=MAX as i128).contains(&n) {
                return Some(detail(
                    400,
                    "Requested bitrate test size is outside its bound",
                ));
            }
            bitrate(worker, cx, token(request)?, user, n as usize)
        }
        _ => return None,
    })
}

fn bitrate(worker: &Writer, cx: &Cx, t: &str, user: &str, mut left: usize) -> HttpResponse {
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    let mut reply = HttpResponse::new(200, Vec::new())
        .header("content-type", "application/octet-stream")
        .header("content-length", &left.to_string())
        .header("cache-control", "no-store");
    reply.body = ResponseBody::Stream(rx);
    let (owner, cx, t, user) = (worker.clone(), cx.clone(), t.to_owned(), user.to_owned());
    if !worker.streams.spawn(move |mut stop| async move {
        let mut first = true;
        let deliver = async {
            while left > 0 {
                let Ok(slot) = tx.reserve().await else { return };
                if !current(&owner, &cx, &t, &user) {
                    return;
                }
                let n = left.min(BLOCK);
                slot.send(vec![0; n].into());
                left -= n;
                if first && owner.root.join(GATE).exists() {
                    let Ok(mut gate) = tokio::net::UnixStream::connect(owner.root.join(GATE)).await
                    else {
                        return;
                    };
                    if !matches!(timeout(LIMIT, gate.read_u8()).await, Ok(Ok(1))) {
                        return;
                    }
                }
                first = false;
            }
        };
        tokio::select! {biased; _=stop.changed()=>(),_=tx.closed()=>(),_=deliver=>()}
    }) {
        return unavailable();
    }
    reply
}

impl Library<'_> {
    pub(super) fn related(&self, id: &str, kind: &str) -> Result<HttpResponse> {
        let missing = || detail(404, "Item not found");
        let Some(key) = self.resolve(id)? else {
            return Ok(missing());
        };
        let mut live = self.live()?;
        let Some(item) = self.item(&key, live.as_mut())? else {
            return Ok(missing());
        };
        if item["Id"] != id {
            return Err(InvalidQuery);
        }
        let empty = json!({"Items":[],"TotalRecordCount":0});
        let body = match kind {
            "Ancestors" => match item["Type"].as_str() {
                Some("Movie") => json!([self.view("movie")?]),
                Some("Series") => json!([self.view("series")?]),
                _ => json!([]),
            },
            "Collections" => json!([]),
            "Similar" => empty,
            "ThemeMedia" => json!({"ThemeSongsResult":empty,"ThemeVideosResult":empty}),
            "Intros" => json!({"Items":[]}),
            _ => return Err(InvalidQuery),
        };
        Ok(response(200, body))
    }

    pub(super) fn sessions(&self, t: &str, clock: Option<i64>) -> Result<HttpResponse> {
        let now = clock.unwrap_or_else(|| chrono::Utc::now().timestamp());
        self.mapping.execute(
            "UPDATE compat_sessions SET state='stopped',stopped_at=?1,updated_at=?1
            WHERE user_id=?2 AND state!='stopped' AND updated_at<?1-43200",
            rusqlite::params![now, OWNER],
        )?;
        self.mapping.execute(
            "DELETE FROM compat_sessions WHERE user_id=? AND state='stopped' AND stopped_at<?",
            rusqlite::params![OWNER, now - 30 * 86400],
        )?;
        let Some(mut live) = self.live()? else {
            return Ok(response(200, json!([])));
        };
        if clock.is_some() {
            live.now_ms = now * 1000;
        }
        let mut stmt=self.mapping.prepare("SELECT session_id,item_id,offer_id,grant_id,device_id,device_name,position_ticks,is_paused
            FROM compat_sessions WHERE user_id=? AND token_hash=? AND state='playing' ORDER BY started_at DESC LIMIT 32")?;
        let mut rows = stmt.query([OWNER, &format!("{:x}", Sha256::digest(t))])?;
        let mut result = Vec::new();
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let item: String = row.get(1)?;
            let Some(key) = self.resolve(&item)? else {
                continue;
            };
            let Some((offer, grant)) =
                authorize_delivery_offer(&live, self.scope, &row.get::<_, String>(2)?, live.now_ms)
            else {
                continue;
            };
            if grant.grant_id != row.get::<_, String>(3)?
                || offer.provider != "jellyfin"
                || offer.provider_item_id != key
            {
                continue;
            }
            let Some(doc) = self.item(&key, Some(&mut live))? else {
                continue;
            };
            if doc["Id"] != item {
                return Err(InvalidQuery);
            }
            result.push(json!({"Id":id,"PlaySessionId":id,"UserId":OWNER,"DeviceId":row.get::<_,String>(4)?,
                "DeviceName":row.get::<_,String>(5)?,"NowPlayingItem":doc,"PlayState":{
                "PositionTicks":row.get::<_,i64>(6)?,"IsPaused":row.get::<_,bool>(7)?,"CanSeek":true}}));
        }
        Ok(response(200, json!(result)))
    }
}
