// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::*;
use crate::jellyfin::mutations::{FixtureWriter, NewSession};
use direct::mutations::error as reject;
use jellyfin::USER;
mod periodic;
pub(super) mod recovery;
pub(in super::super::super) use periodic::start;
pub(in super::super::super) mod tests;

const ORIGIN: &str = "private/connection/origin";
const FAILED: &str = "HLS transcoding could not be prepared";

// The master is staged before FFmpeg runs. Publish only when the encoded
// streams actually support this single, fixed CPU rendition.
pub(super) const MASTER: &str = concat!(
    "#EXTM3U\n#EXT-X-VERSION:6\n",
    "#EXT-X-STREAM-INF:BANDWIDTH=510400,RESOLUTION=320x240,CODECS=\"avc1.64000d,mp4a.40.2\"\n",
    "240p/index.m3u8\n\n"
);

fn inspect(dir: &Path) -> Option<(u64, Value)> {
    inspect_profile(dir, true)
}

pub(super) fn output(command: &mut Command) {
    let (height, video, audio) = ladder::LOW;
    command
        .args(["-t", "2", "-map", "0:v:0", "-map", "0:1", "-vf"])
        .arg(format!(
            "scale=-2:{height}:force_original_aspect_ratio=decrease:force_divisible_by=2,setsar=1"
        ));
    ladder::cpu(command, video, audio);
    command.args(["-f", "mpegts", "-flush_packets", "1", "pipe:1"]);
}

pub(super) async fn validate_segment(bytes: &[u8]) -> Option<()> {
    validate_rendition(bytes, false, false).await
}
pub(super) async fn validate_rendition(bytes: &[u8], dual: bool, high: bool) -> Option<()> {
    if bytes.is_empty() || bytes.len() > MAX {
        return None;
    }
    let doc=discovery::probe_format(bytes,"mpegts","stream=codec_type,codec_name,profile,level,width,height,pix_fmt,extradata,channels,sample_rate").await?;
    validate_profile(&doc, dual, high)
}

fn validate_profile(doc: &Value, dual: bool, high: bool) -> Option<()> {
    let [video, audio] = doc["streams"].as_array()?.as_slice() else {
        return None;
    };
    // RFC 6381 uses all three SPS bytes, including compatibility flags which
    // are absent from FFprobe's human-readable profile and level fields.
    let line = video["extradata"]
        .as_str()?
        .lines()
        .find_map(|line| line.strip_prefix("00000000: "))?;
    let hex = line.split_once("  ")?.0.replace(' ', "");
    let sps = hex
        .strip_prefix("00000167")
        .or_else(|| hex.strip_prefix("0000000167"))?;
    let codec = sps.get(..6)?;
    let (master, width, height, level) = match (dual, high) {
        (false, false) => (MASTER, 320, 240, 13),
        (true, false) => (ladder::master(true), 426, 240, 21),
        (true, true) => (ladder::master(true), 640, 360, 30),
        _ => return None,
    };
    let (_, video_rate, audio_rate) = ladder::profiles(dual).find(|p| p.0 == height)?;
    let bandwidth = (video_rate + audio_rate) * 110 / 100;
    let dimensions = format!("{}x{}", video["width"].as_u64()?, video["height"].as_u64()?);
    let tag=format!("#EXT-X-STREAM-INF:BANDWIDTH={bandwidth},RESOLUTION={dimensions},CODECS=\"avc1.{codec},mp4a.40.2\"");
    (master.contains(&format!("\n{tag}\n{height}p/index.m3u8\n"))
        && video["codec_type"] == "video"
        && video["codec_name"] == "h264"
        && video["profile"] == "High"
        && video["level"] == level
        && video["width"] == width
        && video["height"] == height
        && video["pix_fmt"] == "yuv420p"
        && audio["codec_type"] == "audio"
        && audio["codec_name"] == "aac"
        && audio["profile"] == "LC"
        && audio["channels"] == 2
        && audio["sample_rate"] == "48000")
        .then_some(())
}

// No request field controls time. Only the disposable expiry workspace has
// this file; malformed clock data must never authorize a destructive sweep.
pub(in super::super::super) fn clock(root: &Path) -> rusqlite::Result<Option<DateTime<Utc>>> {
    let path = root.join("private/connection/clock");
    match fs::read_to_string(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Ok(s) => s
            .parse::<i64>()
            .ok()
            .filter(|n| (2_051_222_400..=2_051_222_400 + 32 * 86400).contains(n))
            .and_then(|n| DateTime::from_timestamp(n, 0))
            .map(Some)
            .ok_or(rusqlite::Error::InvalidQuery),
        _ => Err(rusqlite::Error::InvalidQuery),
    }
}
pub(in super::super::super) fn now(root: &Path) -> rusqlite::Result<i64> {
    Ok(clock(root)?.unwrap_or_else(Utc::now).timestamp())
}

fn supported(body: &Value) -> bool {
    if body.get("EnableTranscoding").is_some_and(|v| v != true) {
        return false;
    }
    body["DeviceProfile"]["TranscodingProfiles"]
        .as_array()
        .is_some_and(|profiles| {
            profiles.iter().take(64).any(|p| {
                let has = |key: &str, codec: &str| {
                    p[key]
                        .as_str()
                        .is_some_and(|s| s.split(',').any(|v| v.trim().eq_ignore_ascii_case(codec)))
                };
                p["Type"]
                    .as_str()
                    .is_some_and(|s| s.eq_ignore_ascii_case("video"))
                    && has("Protocol", "hls")
                    && has("VideoCodec", "h264")
                    && has("AudioCodec", "aac")
            })
        })
}

fn tracks(src: &Source, raw: &Value) -> Option<Value> {
    let info = discovery::project(src, raw)?;
    if raw["format"]["duration"].as_str()?.parse::<f64>().ok()? != if src.dual { 10.0 } else { 2.0 }
    {
        return None;
    }
    let mut streams = vec![
        json!({"Type":"Video","Index":0,"Codec":info["video_codec"],"Width":raw["streams"][0]["width"],"Height":raw["streams"][0]["height"],"IsDefault":true}),
    ];
    for a in info["audio_tracks"].as_array()? {
        streams.push(json!({"Type":"Audio","Index":a["stream_index"],"Codec":a["codec"],"Language":a["language"],
            "DisplayTitle":format!("{} - aac",a["language"].as_str()?),"Channels":a["channels"],"IsDefault":a["default"]}));
    }
    let sub = &info["subtitle_tracks"][0];
    streams.push(json!({"Type":"Subtitle","Index":sub["stream_index"],"Codec":sub["codec"],"Language":sub["language"],
        "DisplayTitle":"spa - mov_text","IsExternal":false,"IsDefault":raw["streams"][3]["disposition"]["default"]==1,
        "IsForced":sub["forced"],"IsHearingImpaired":sub["hearing_impaired"]}));
    Some(json!(streams))
}

fn compat(root: &Path) -> rusqlite::Result<Connection> {
    Connection::open_with_flags(
        root.join("compat/compat.sqlite"),
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
}

fn report(
    worker: &Writer,
    cx: &Cx,
    token: &str,
    body: &Value,
    stop: bool,
) -> Result<HttpResponse, u16> {
    let play = body["PlaySessionId"].as_str().ok_or(422u16)?;
    let item = body["ItemId"].as_str().ok_or(422u16)?;
    let mut db = compat(&worker.root).map_err(|_| 503u16)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| 503u16)?;
    let at = now(&worker.root).map_err(|_| 503u16)?;
    let sql="SELECT h.hls_session_id,s.updated_at,s.grant_id FROM compat_sessions s LEFT JOIN compat_session_hls h ON h.play_session_id=s.session_id
        JOIN compat_tokens t ON t.token_hash=s.token_hash AND t.user_id=s.user_id
        WHERE s.session_id=? AND s.user_id=? AND s.token_hash=? AND s.item_id=? AND s.offer_id=? AND s.state!='stopped'
        AND t.revoked_at IS NULL AND t.expires_at>?";
    let session: Option<(Option<String>, i64, String)> = tx
        .query_row(
            sql,
            params![
                play,
                USER,
                format!("{:x}", Sha256::digest(token)),
                item,
                OFFER,
                at
            ],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(|_| 503u16)?;
    let Some((id, updated, grant)) = session else {
        return Ok(reject(404, "Playback session is unavailable"));
    };
    let idle = updated < at - 43200;
    let success =
        || HttpResponse::new(204, Vec::new()).header("x-ozma-progress-mode", "provider-read-only");
    if !stop && !idle {
        if !discovery::read(worker, cx).is_ok_and(|(src, _)| src.grant == grant) {
            return Ok(reject(403, "Playback session grant is no longer active"));
        }
        let position = body["PositionTicks"].as_i64();
        let paused = body["IsPaused"].as_bool();
        if (!body["PositionTicks"].is_null()
            && !position.is_some_and(|p| (0..=100_000_000_000_000).contains(&p)))
            || (!body["IsPaused"].is_null() && paused.is_none())
        {
            return Ok(reject(422, "Invalid session event"));
        }
        tx.execute("UPDATE compat_sessions SET state='playing',updated_at=?,position_ticks=min(duration_ticks,coalesce(?,position_ticks)),is_paused=coalesce(?,is_paused) WHERE session_id=?",params![at,position,paused,play]).map_err(|_|503u16)?;
        fence(worker, cx)?;
        tx.commit().map_err(|_| 503u16)?;
        return Ok(success());
    }
    tx.execute("UPDATE compat_sessions SET state='stopped',updated_at=?1,stopped_at=?1 WHERE session_id=?2",params![at,play]).map_err(|_|503u16)?;
    if idle || id.is_none() {
        fence(worker, cx)?;
        tx.commit().map_err(|_| 503u16)?;
        return Ok(if idle {
            reject(404, "Playback session is unavailable")
        } else {
            success()
        });
    }
    let id = id.ok_or(503u16)?;
    if pins(&worker.root, &id).is_none() {
        return Err(503);
    }
    tx.execute(
        "DELETE FROM compat_session_hls WHERE play_session_id=?",
        [play],
    )
    .map_err(|_| 503u16)?;
    if tx.execute("UPDATE fixture_transcode_link SET phase='stopped' WHERE phase='bound' AND play=? AND hls=? AND item=? AND login=?",
        params![play,id,item,format!("{:x}",Sha256::digest(token))]).map_err(|_|503u16)?!=1{return Err(503);}
    publication::checkpoint(&worker.root, "private/jf-stopping.sock", &id)?;
    fence(worker, cx)?;
    tx.commit().map_err(|_| 503u16)?;
    publication::checkpoint(&worker.root, "private/jf-stopped.sock", &id)?;
    recovery::recover(worker, cx)?;
    Ok(success())
}

pub(in super::super::super) async fn dispatch(
    worker: &Writer,
    cx: &Cx,
    user: &str,
    token: &str,
    item: Option<&str>,
    event: Option<usize>,
    bytes: &[u8],
) -> HttpResponse {
    let Ok(body) = crate::wire::strict_parse(std::str::from_utf8(bytes).unwrap_or_default()) else {
        return reject(422, "Invalid request");
    };
    if body.get("UserId").is_some_and(|u| u != user) {
        return reject(404, "User not found");
    }
    if user != USER
        || direct::connection::viewer(worker, user).is_none()
        || fs::read_to_string(worker.root.join("private/connection/library-scope"))
            .ok()
            .as_deref()
            != Some(SCOPE)
    {
        return reject(403, "Media catalog is not bound to this user");
    }
    let Ok(slot) = worker.preparing.clone().try_lock_owned() else {
        return reject(503, FAILED);
    };
    if let Some(operation) = event {
        return report(worker, cx, token, &body, operation == 2)
            .unwrap_or_else(|_| reject(503, "Playback cleanup failed"));
    }
    let Some(item) = item else {
        return reject(404, "Playback session is unavailable");
    };
    if body.get("MediaSourceId").is_some_and(|v| v != item) {
        return reject(404, "Media source is unavailable");
    }
    if !body["DeviceProfile"].is_object() || body["EnableDirectPlay"] != false {
        return reject(422, "Unsupported fixture profile");
    }
    let origin = fs::read_to_string(worker.root.join(ORIGIN)).unwrap_or_default();
    if !origin
        .strip_prefix("http://127.0.0.1:")
        .is_some_and(|s| s.parse::<u16>().is_ok())
    {
        return reject(503, FAILED);
    }
    let Ok(db) = compat(&worker.root) else {
        return reject(503, FAILED);
    };
    let mapped = db.query_row(
        "SELECT 1 FROM compat_item_ids WHERE compat_id=? AND user_id=?
        AND principal_scope=? AND provider='jellyfin' AND provider_item_id='fx-zero'",
        [item, user, SCOPE],
        |_| Ok(()),
    );
    if mapped.is_err() {
        return reject(404, "Item not found");
    }
    let Ok((src, file)) = discovery::read(worker, cx) else {
        return reject(404, "No ready direct-play offer is available");
    };
    let Some(streams) = discovery::probe(&file)
        .await
        .and_then(|raw| tracks(&src, &raw))
    else {
        return reject(404, "Verified media format is unavailable");
    };
    if !supported(&body) {
        let Ok(hex) = ozma_capability::session::secret_token(16) else {
            return reject(503, FAILED);
        };
        let id = format!(
            "{}-{}-4{}-8{}-{}",
            &hex[..8],
            &hex[8..12],
            &hex[13..16],
            &hex[17..20],
            &hex[20..]
        );
        return HttpResponse::json(
            200,
            &json!({"MediaSources":[],"PlaySessionId":id,"ErrorCode":"NoCompatibleStream"}),
        );
    }
    if recovery::recover(worker, cx).is_err() {
        return reject(503, FAILED);
    }
    let Ok(0) = stores::read(&worker.root.join("index/native.sqlite")).and_then(|db| {
        db.query_row(
            "SELECT count(*) FROM media_hls_sessions WHERE principal_scope=? AND offer_id=?",
            [SCOPE, OFFER],
            |r| r.get::<_, i64>(0),
        )
    }) else {
        return reject(503, FAILED);
    };
    let (mut sender, receiver) = oneshot::channel();
    let owner = worker.clone();
    let context = cx.clone();
    let login = token.to_owned();
    let key = item.to_owned();
    worker.streams.spawn(move |stop| async move {
        let result = prepare(
            &owner,
            &context,
            stop,
            Consumer::Compatibility(&mut sender),
            Selection::default(),
        )
        .await;
        let response = match result {
            Ok(reply) if reply.status == 201 => {
                publish(&owner, &context, &login, &key, src, streams, reply)
            }
            _ => reject(503, FAILED),
        };
        drop(slot);
        let _ = sender.send(response);
    });
    receiver.await.unwrap_or_else(|_| reject(503, FAILED))
}

fn publish(
    worker: &Writer,
    cx: &Cx,
    token: &str,
    item: &str,
    src: Source,
    streams: Value,
    reply: HttpResponse,
) -> HttpResponse {
    let ResponseBody::Full(data) = reply.body else {
        return reject(503, FAILED);
    };
    let doc: Value = serde_json::from_slice(&data).expect("native preparation JSON");
    let id = doc["session_id"].as_str().expect("prepared session");
    let user = USER;
    let duration = if src.dual { 100000000 } else { 20000000 };
    let origin = fs::read_to_string(worker.root.join(ORIGIN)).unwrap_or_default();
    let issue = || -> Option<(String, String, String)> {
        let mut db = compat(&worker.root).ok()?;
        origin
            .strip_prefix("http://127.0.0.1:")?
            .parse::<u16>()
            .ok()?;
        direct::connection::viewer(worker, user)?;
        fence(worker, cx).ok()?;
        let bound = authorize(&worker.root, id).ok()?.ok()?;
        let title:String=stores::read(&worker.root.join("index/native.sqlite")).ok()?.query_row(
            "SELECT title FROM provider_media_items WHERE provider='jellyfin' AND provider_item_id='fx-zero'
             AND principal_scope=? AND source_revision=? AND freshness='fresh'",[SCOPE,&src.revision],|r|r.get(0)).ok()?;
        if bound.offer != OFFER
            || bound.grant != src.grant
            || bound.fingerprint != format!("{:x}", Sha256::digest(&src.payload))
        {
            return None;
        }
        let run = format!(
            "{:x}",
            Sha256::digest(worker.root.as_os_str().as_encoded_bytes())
        );
        let mut writer = FixtureWriter::open(&worker.root.join("compat"), &run, user).ok()?;
        let spec = NewSession {
            item,
            offer: OFFER,
            grant: &src.grant,
            device_id: "",
            device_name: "",
            duration_ticks: Some(duration),
        };
        fence(worker, cx).ok()?;
        let issued = clock(&worker.root).ok()?.map(|t| t.timestamp());
        db.execute(
            "INSERT INTO fixture_transcode_link(slot,hls,viewer,item,offer,grant_id,login,phase,issued_at)
            VALUES(1,?,?,?,?,?,?,'pending',?)",
            params![
                id,
                user,
                item,
                OFFER,
                src.grant,
                format!("{:x}", Sha256::digest(token)),issued
            ],
        )
        .ok()?;
        publication::checkpoint(&worker.root, "private/jf-pending.sock", id).ok()?;
        fence(worker, cx).ok()?;
        let (ticket, play) = writer.playback_info(token, spec, 14400).ok()?;
        publication::checkpoint(&worker.root, "private/jf-issued.sock", id).ok()?;
        fence(worker, cx).ok()?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .ok()?;
        if tx.execute("UPDATE fixture_transcode_link SET phase='bound' WHERE phase='issued' AND hls=? AND play=? AND ticket=?",
            params![id,play,format!("{:x}",Sha256::digest(&ticket))]).ok()?!=1{return None;}
        tx.execute(
            "INSERT INTO compat_session_hls(play_session_id,hls_session_id) VALUES(?,?)",
            [play.as_str(), id],
        )
        .ok()?;
        publication::checkpoint(&worker.root, "private/jf-binding.sock", id).ok()?;
        fence(worker, cx).ok()?;
        tx.commit().ok()?;
        publication::checkpoint(&worker.root, "private/jf-bound.sock", id).ok()?;
        Some((ticket, play, title))
    };
    let Some((ticket, play, title)) = issue() else {
        let _ = recovery::recover(worker, cx);
        return reject(503, FAILED);
    };
    let relative =
        format!("/Videos/{item}/hls/{play}/{id}/master.m3u8?PlaySessionId={play}&api_key={ticket}");
    let url = format!("{origin}{relative}");
    HttpResponse::json(200,&json!({"PlaySessionId":play,"ErrorCode":null,"MediaSources":[{
        "Id":item,"Name":title,"Container":"mp4","Protocol":"Http","RequiredHttpHeaders":[],
        "Path":url,"StreamUrl":url,"DirectStreamUrl":relative,"Type":"Default","IsRemote":false,
        "SupportsDirectPlay":false,"SupportsDirectStream":false,"SupportsTranscoding":true,"RequiresOpening":false,
        "MediaStreams":streams,"RunTimeTicks":duration}]})).header("cache-control","private, no-store")
}
