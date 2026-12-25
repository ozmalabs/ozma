// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! One synthetic VOD preparation at a time per leased worker. No caller paths.
use super::*;
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OpenFlags, Transaction, TransactionBehavior};
use std::process::Stdio;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    sync::{oneshot, watch},
};

pub(in super::super) mod discovery;
pub(in super::super) mod jobs;
mod ladder;
mod publication;
pub(super) use ladder::assets;
use ladder::dirs;
pub(super) const HIGH: [&str; 2] = ["360p/index.m3u8", "360p/segment_00000.ts"];
mod tests;
mod tracks;
pub(in super::super) mod transcode;
use tracks::Selection;
pub(in super::super) fn recover(worker: &Writer, cx: &Cx) -> Result<(), u16> {
    if worker.root.join("private/hls-preparation").is_file() {
        fence(worker, cx)?;
        publication::recover(worker, cx, &mut database(&worker.root)?)?;
        if worker.root.join("private/connection/transcode").is_file() {
            transcode::recovery::recover(worker, cx)?;
        }
    }
    Ok(())
}
pub(super) const OFFER: &str = "offer:fixture:fx-zero";
const POST: &str = "/api/v1/media/offers/offer%3Afixture%3Afx-zero/hls";
const SOURCE: &str = "compat/source/prepare.mp4";
const MAX: usize = 1024 * 1024;
const MASTER: &str = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=464000\n240p/index.m3u8\n";
const RUNNING: &str = "private/encode.sock";
const STAGED: &str = "private/staged.sock";
const BETWEEN: &str = "private/between-renditions.sock";
const ACTIVE: &str = "private/active.sock";
const CAPTION: &str = "240p/caption-source.mp4";
// The synthetic source is exactly two seconds, with one independent TS segment.
const INDEX:&str="#EXTM3U\n#EXT-X-VERSION:6\n#EXT-X-TARGETDURATION:2\n#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXT-X-INDEPENDENT-SEGMENTS\n#EXTINF:2.000000,\nsegment_00000.ts\n#EXT-X-ENDLIST\n";

pub(super) fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub(super) fn pins(root: &Path, session: &str) -> Option<Value> {
    let db = stores::read(&root.join("index/native.sqlite")).ok()?;
    let (raw,payload): (String,String) = db
        .query_row(
            "SELECT pins,offer_payload FROM fixture_hls_pins JOIN media_hls_sessions USING(session_id)
        WHERE session_id=? AND state='ready' AND principal_scope=? AND offer_id=?
        AND selected_audio=audio_stream_index AND selected_subtitle IS subtitle_stream_index",
            params![session, SCOPE, OFFER],
            |r| Ok((r.get(0)?,r.get(1)?)),
        )
        .ok()?;
    let pins: Value = serde_json::from_str(&raw).ok()?;
    let dual = ladder::dual(&payload)?;
    (pins.as_object()?.len() == assets(dual).count() && assets(dual).all(|a| pins[a].is_array()))
        .then_some(pins)
}

fn error(code: u16) -> HttpResponse {
    let detail = match code {
        403 => "Media offers are not bound to this authenticated user",
        404 => "Ready media offer is unavailable",
        409 => "HLS session capacity or authorization is unavailable",
        422 => "HLS session options are invalid",
        _ => "HLS package could not be safely prepared",
    };
    HttpResponse::json(code, &json!({"detail":detail}))
}

pub(in super::super) async fn post(worker: &Writer, request: HttpRequest, cx: Cx) -> HttpResponse {
    let auth = authenticated(&request);
    assert!(request.header("cookie").is_none());
    if auth.auth_method != "jwt"
        || auth.principal_kind != "user"
        || auth.principal_id != "fixture-user-1"
        || request.context.session.is_some()
        || !auth
            .scopes
            .iter()
            .any(|s| matches!(s.as_str(), "write" | "admin"))
    {
        return error(403);
    }
    if request.path != POST || !worker.root.join("private/hls-preparation").is_file() {
        return error(404);
    }
    let asynchronous = request
        .headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("prefer"))
        .flat_map(|(_, v)| v.split(','))
        .any(|item| {
            item.split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .eq_ignore_ascii_case("respond-async")
        });
    let mut selection = Selection::default();
    use ozma_capability::capability::Body as Input;
    match request.body {
        Input::Empty => (),
        Input::Inline(bytes) if bytes.is_empty() => (),
        Input::Inline(bytes) if bytes.len() <= 1024 => {
            let Ok(Value::Object(options)) =
                crate::wire::strict_parse(std::str::from_utf8(&bytes).unwrap_or_default())
            else {
                return error(422);
            };
            let Some(parsed) = Selection::parse(&options) else {
                return error(422);
            };
            selection = parsed;
        }
        _ => return error(422),
    }
    if asynchronous {
        return jobs::submit(worker, cx, selection).await;
    }
    let Ok(slot) = worker.preparing.clone().try_lock_owned() else {
        return error(409);
    };
    if let Ok(mut attempts) = fs::OpenOptions::new()
        .append(true)
        .open(worker.root.join("private/hls-attempts"))
    {
        attempts.write_all(b"P").unwrap();
    }
    let (mut tx, rx) = oneshot::channel();
    let owner = worker.clone();
    worker.streams.spawn(move |stop| async move {
        let result = prepare(&owner, &cx, stop, Consumer::Request(&mut tx), selection).await;
        drop(slot);
        let _ = tx.send(result.unwrap_or_else(|code| {
            if code == 422 {
                HttpResponse::json(422, &json!({"detail":selection.unavailable()}))
            } else {
                error(code)
            }
        }));
    });
    rx.await.unwrap_or_else(|_| error(503))
}

#[derive(PartialEq)]
struct Source {
    identity: (u64, u64, i64, i64),
    dual: bool,
    payload: String,
    revision: String,
    grant: String,
    hash: String,
    until: Option<i64>,
}

fn fence(worker: &Writer, cx: &Cx) -> Result<(), u16> {
    worker.verified(cx).map_err(|_| 503u16)?;
    worker
        .progress
        .get()
        .ok_or(503u16)?
        .check_files("index/native.sqlite")
        .map_err(|_| 503u16)
}

fn source(tx: &Transaction, root: &Path) -> Result<(Source, Vec<u8>), u16> {
    snapshot(tx, root).map_err(|failure| match failure {
        SourceFailure::Offer => 404,
        _ => 503,
    })
}

enum SourceFailure {
    Offer,
    File,
    Storage,
}

fn snapshot(tx: &Transaction, root: &Path) -> Result<(Source, Vec<u8>), SourceFailure> {
    let viewer = ShadowViewerBinding {
        principal_scope: SCOPE.into(),
        principal_user_id: "fixture-user-1".into(),
    };
    let live = crate::shadow::sqlite::authorization::load(tx, &viewer)
        .map_err(|_| SourceFailure::Storage)?;
    let at = transcode::clock(root)
        .map_err(|_| SourceFailure::Storage)?
        .map_or(live.now_ms, |t| t.timestamp_millis());
    let (offer, grant) = crate::shadow::authorize_delivery_offer(&live, SCOPE, OFFER, at)
        .ok_or(SourceFailure::Offer)?;
    let path = root.join(SOURCE);
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
        .map_err(|_| SourceFailure::File)?;
    let meta = file.metadata().map_err(|_| SourceFailure::File)?;
    if !meta.is_file()
        || meta.nlink() != 1
        || meta.mode() & 0o077 != 0
        || !(1..=MAX as u64).contains(&meta.len())
        || path.canonicalize().ok() != Some(path.clone())
    {
        return Err(SourceFailure::File);
    }
    let mut bytes = Vec::new();
    file.take(MAX as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| SourceFailure::File)?;
    let hash = format!("{:x}", Sha256::digest(&bytes));
    let name = format!("{:x}", Sha256::digest(path.as_os_str().as_encoded_bytes()));
    if bytes.len() as u64 != meta.len()
        || offer.evidence_content_sha256.as_ref() != Some(&hash)
        || offer.evidence_destination_path_sha256.as_ref() != Some(&name)
    {
        return Err(SourceFailure::File);
    }
    let payload: String = tx
        .query_row(
            "SELECT payload FROM media_delivery_offers WHERE principal_scope=? AND offer_id=?",
            [SCOPE, OFFER],
            |r| r.get(0),
        )
        .map_err(|_| SourceFailure::Storage)?;
    Ok((
        Source {
            identity: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
            dual: ladder::dual(&payload).ok_or(SourceFailure::Storage)?,
            payload,
            revision: offer.source_revision.clone(),
            grant: grant.grant_id.clone(),
            hash,
            until: grant.valid_until_ms,
        },
        bytes,
    ))
}

fn reply(
    status: u16,
    id: &str,
    expires: &str,
    revision: &str,
    selection: Selection,
    dual: bool,
) -> HttpResponse {
    let variants: Vec<_> = ladder::profiles(dual)
        .map(|(height, video, audio)| {
            json!({
                "name":format!("{height}p"), "height":height,
                "video_bitrate":video, "audio_bitrate":audio,
                "playlist_url":format!("{HLS}{id}/{height}p/index.m3u8"),
                "segment_count":if dual {3}else{1}
            })
        })
        .collect();
    HttpResponse::json(
        status,
        &json!({"session_id":id,"master_url":format!("{HLS}{id}/master.m3u8"),"expires_at":expires,"source_revision":revision,
        "audio_stream_index":selection.audio(),"audio_language":selection.language(),"subtitle_stream_index":selection.subtitle,"subtitle_language":selection.subtitle.map(|_|"spa"),"subtitle_kind":selection.subtitle.map(|_|"text"),
        "variants":variants}),
    )
}

fn inspect(dir: &Path) -> Option<(u64, Value)> {
    inspect_profile(dir, false)
}
fn inspect_profile(dir: &Path, compatibility: bool) -> Option<(u64, Value)> {
    let mut total = 0;
    let mut pins = json!({});
    if !dir.symlink_metadata().ok()?.is_dir() {
        return None;
    }
    let dual = match dir.join("360p").symlink_metadata() {
        Ok(m) if m.is_dir() => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        _ => return None,
    };
    let master = if compatibility && !dual {
        transcode::MASTER
    } else {
        ladder::master(dual)
    };
    for name in dirs(dual) {
        let path = if name.is_empty() {
            dir.to_owned()
        } else {
            dir.join(name)
        };
        let count = if !dual {
            2
        } else if name.is_empty() {
            3
        } else {
            4
        };
        let m = path.symlink_metadata().ok()?;
        if !m.is_dir() || m.mode() & 0o077 != 0 || path.read_dir().ok()?.count() != count {
            return None;
        }
    }
    for asset in assets(dual) {
        let file = File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(dir.join(asset))
            .ok()?;
        let m = file.metadata().ok()?;
        if !m.is_file() || m.nlink() != 1 || m.mode() & 0o077 != 0 || m.len() == 0 {
            return None;
        }
        total += m.len();
        if total > MAX as u64 {
            return None;
        }
        let mut bytes = Vec::new();
        file.take(MAX as u64 + 1).read_to_end(&mut bytes).ok()?;
        if bytes.len() as u64 != m.len() {
            return None;
        }
        match asset {
            "master.m3u8" if bytes != master.as_bytes() => return None,
            "240p/index.m3u8" | "360p/index.m3u8" if bytes != ladder::playlist(dual).as_bytes() => {
                return None
            }
            _ if asset.ends_with(".ts")
                && (!bytes.len().is_multiple_of(188)
                    || bytes.chunks(188).any(|p| p[0] != 0x47)) =>
            {
                return None
            }
            _ => (),
        }
        pins[asset] = json!(bytes
            .chunks(BLOCK)
            .map(|b| format!("{:x}", Sha256::digest(b)))
            .collect::<Vec<_>>());
    }
    Some((total, pins))
}

async fn gate(root: &Path, name: &str, id: &str, pid: u32) -> Result<(), u16> {
    let path = root.join(name);
    if path.exists() {
        let mut stream = UnixStream::connect(path).await.map_err(|_| 503u16)?;
        stream.write_all(id.as_bytes()).await.map_err(|_| 503u16)?;
        stream.write_u32(pid).await.map_err(|_| 503u16)?;
        if stream.read_u8().await.ok() != Some(1) {
            return Err(503);
        }
    }
    Ok(())
}

fn database(root: &Path) -> Result<Connection, u16> {
    let db = Connection::open_with_flags(
        root.join("index/native.sqlite"),
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|_| 503u16)?;
    db.busy_timeout(Duration::from_millis(50))
        .map_err(|_| 503u16)?;
    db.pragma_update(None, "synchronous", "FULL")
        .map_err(|_| 503u16)?;
    Ok(db)
}

enum Consumer<'a> {
    Request(&'a mut oneshot::Sender<HttpResponse>),
    Compatibility(&'a mut oneshot::Sender<HttpResponse>),
    Job(&'a jobs::Job),
}

impl Consumer<'_> {
    fn stopped(&self) -> bool {
        match self {
            Self::Request(tx) | Self::Compatibility(tx) => tx.is_closed(),
            Self::Job(job) => job.stopped(),
        }
    }
    async fn cancelled(&mut self) {
        match self {
            Self::Request(tx) | Self::Compatibility(tx) => tx.closed().await,
            Self::Job(job) => job.cancelled().await,
        }
    }
}

async fn prepare(
    worker: &Writer,
    cx: &Cx,
    mut stop: watch::Receiver<bool>,
    mut consumer: Consumer<'_>,
    selection: Selection,
) -> Result<HttpResponse, u16> {
    let compatibility = matches!(consumer, Consumer::Compatibility(_));
    let job = match consumer {
        Consumer::Job(job) => Some(job),
        Consumer::Request(_) | Consumer::Compatibility(_) => None,
    };
    fence(worker, cx)?;
    let root = &worker.root;
    let mut db = database(root)?;
    publication::recover(worker, cx, &mut db)?;
    let (original, file) = {
        let tx = db.transaction().map_err(|_| 503u16)?;
        let (src, file) = source(&tx, root)?;
        if job.is_some_and(|j| !j.matches(&src)) {
            return Err(404);
        }
        if selection.unavailable().is_some() {
            return Err(422);
        }
        // MediaIndex looks up the nullable request, but publishes the
        // resolved stream. Several default encodes can therefore match 1.
        let ready = tx
            .query_row(
                "SELECT session_id,expires_at,total_bytes,pins FROM media_hls_sessions
             JOIN fixture_hls_pins USING(session_id)
             WHERE principal_scope=? AND offer_id=? AND grant_id=? AND offer_payload=?
               AND selected_audio=audio_stream_index AND selected_subtitle IS subtitle_stream_index
               AND source_sha256=? AND source_revision=? AND audio_stream_index IS ? AND audio_language=?
               AND subtitle_stream_index IS ? AND subtitle_language IS ? AND subtitle_kind IS ? AND state='ready'
               AND expires_at > ? ORDER BY created_at DESC,session_id DESC LIMIT 1",
                params![SCOPE, OFFER, src.grant, src.payload, src.hash, src.revision,
                    selection.audio,selection.language(),selection.subtitle,selection.subtitle.map(|_|"spa"),
                    selection.subtitle.map(|_|"text"),Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros,false)],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, u64>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()
            .map_err(|_| 503u16)?;
        if let Some((id, expires, size, raw)) = ready {
            let stored: Value = serde_json::from_str(&raw).map_err(|_| 503u16)?;
            if !valid_id(&id)
                || stored.get(HIGH[1]).is_some() != src.dual
                || inspect(&root.join("hls").join(&id)) != Some((size, stored))
            {
                return Err(503);
            }
            drop(tx);
            fence(worker, cx)?;
            authorize(root, &id)
                .map_err(|_| 503u16)?
                .map_err(|_| 404u16)?;
            return Ok(reply(
                200,
                &id,
                &expires,
                &src.revision,
                selection,
                src.dual,
            ));
        }
        (src, file)
    };
    let id = ozma_capability::session::secret_token(16).map_err(|_| 503u16)?;
    let reserved = transcode::clock(root)
        .map_err(|_| 503u16)?
        .unwrap_or_else(Utc::now);
    let stage = root.join("hls").join(format!(".{id}.building"));
    let dest = root.join("hls").join(&id);
    let variant = stage.join("240p");
    let dual = original.dual;
    if compatibility && selection != Selection::default() {
        return Err(503);
    }
    let intent = publication::begin(worker, cx, &mut db, &id, &stage, dual, compatibility)?;
    let encode = async {
        let mut files = publication::initial::create(
            worker,
            cx,
            &mut db,
            &id,
            &stage,
            intent,
            selection.subtitle.map(|_| file.as_slice()),
        )?;
        // Only the worker can write the package. FFmpeg receives the verified
        // snapshot on stdin and returns one bounded transport stream on stdout.
        let mut command = Command::new("/usr/bin/ffmpeg");
        command
            .env_clear()
            .current_dir(&variant)
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .args(root.join(ACTIVE).exists().then_some("-re"))
            .args([
                "-nostdin",
                "-v",
                "error",
                "-xerror",
                "-threads",
                "1",
                "-protocol_whitelist",
                "pipe",
                "-f",
                "mov",
                "-i",
                "pipe:0",
            ]);
        if dual {
            ladder::outputs(&mut command, selection);
        } else if compatibility {
            transcode::output(&mut command);
        } else {
            command.args([
                "-t",
                "2",
                "-map",
                "0:v:0",
                "-map",
                if selection.audio() == 1 { "0:1" } else { "0:2" },
                "-vf",
                if selection.subtitle.is_some() {
                    "subtitles=filename=caption-source.mp4:si=0"
                } else {
                    "null"
                },
                "-threads",
                "1",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-b:v",
                "400000",
                "-c:a",
                "aac",
                "-b:a",
                "64000",
                "-f",
                "mpegts",
                "-flush_packets",
                "1",
                "pipe:1",
            ]);
        }
        let owner = std::process::id() as libc::pid_t;
        // SAFETY: only async-signal-safe syscalls between fork and exec.
        unsafe {
            command.pre_exec(move || {
                // Check the parent after arming the signal to cover fork-to-prctl loss.
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0
                    || libc::getppid() != owner
                {
                    return Err(std::io::Error::from_raw_os_error(libc::ECHILD));
                }
                libc::umask(0o077);
                let limit = libc::rlimit {
                    rlim_cur: MAX as _,
                    rlim_max: MAX as _,
                };
                if libc::setrlimit(libc::RLIMIT_FSIZE, &limit) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = command.spawn().map_err(|_| 503u16)?;
        let pid = child.id().ok_or(503u16)?;
        let transcode = async {
            gate(root, RUNNING, &id, pid).await?;
            let mut input = child.stdin.take().ok_or(503u16)?;
            let mut output = child.stdout.take().ok_or(503u16)?.take(MAX as u64 + 1);
            let feed = async move { input.write_all(&file).await.map_err(|_| 503u16) };
            let collect = async {
                let mut bytes = vec![0; 188];
                output.read_exact(&mut bytes).await.map_err(|_| 503u16)?;
                if bytes[0] != 0x47 {
                    return Err(503u16);
                }
                publication::record_output(worker, cx, &mut db, &id, &bytes, ASSETS[2])?;
                files
                    .get_mut(ASSETS[2])
                    .ok_or(503u16)?
                    .write_all(&bytes)
                    .map_err(|_| 503u16)?;
                gate(root, ACTIVE, &id, pid).await?;
                output.read_to_end(&mut bytes).await.map_err(|_| 503u16)?;
                if bytes.len() > MAX || (!dual && !bytes.len().is_multiple_of(188)) {
                    return Err(503);
                }
                Ok(bytes)
            };
            let upper = async {
                let mut bytes = Vec::new();
                if dual {
                    child
                        .stderr
                        .take()
                        .ok_or(503u16)?
                        .take(MAX as u64 + 1)
                        .read_to_end(&mut bytes)
                        .await
                        .map_err(|_| 503u16)?;
                    if bytes.is_empty() || bytes.len() > MAX {
                        return Err(503u16);
                    }
                }
                Ok(bytes)
            };
            let (_, bytes, upper) = tokio::try_join!(feed, collect, upper)?;
            if !child.wait().await.map_err(|_| 503u16)?.success() {
                return Err(503);
            }
            fence(worker, cx)?;
            if bytes.len() + upper.len() > MAX {
                return Err(503);
            }
            let low = if dual {
                ladder::split(&bytes, 1)?
            } else {
                vec![bytes.as_slice()]
            };
            let high = if dual {
                ladder::split(&upper, 2)?
            } else {
                Vec::new()
            };
            for (name, part) in ladder::LOW_TS
                .into_iter()
                .zip(low)
                .chain(ladder::HIGH_TS.into_iter().zip(high))
            {
                if name == HIGH[1] {
                    publication::checkpoint(root, BETWEEN, &id)?;
                }
                if compatibility {
                    transcode::validate_rendition(part, dual, name.starts_with("360p/"))
                        .await
                        .ok_or(503u16)?;
                }
                publication::record_output(worker, cx, &mut db, &id, part, name)?;
                let start = if name == ASSETS[2] { 188 } else { 0 };
                files
                    .get_mut(name)
                    .ok_or(503u16)?
                    .write_all(&part[start..])
                    .map_err(|_| 503u16)?;
            }
            if selection.subtitle.is_some() {
                publication::remove_caption(worker, cx, &db, &id, &stage)?;
            }
            gate(root, STAGED, &id, pid).await
        };
        let result = tokio::select! {
            biased;
            _ = stop.changed() => Err(503),
            _ = consumer.cancelled() => Err(503),
            _ = tokio::time::sleep(LIMIT) => Err(503),
            result = transcode => result,
        };
        if result.is_err() {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(503);
        }
        let (total, pins) = inspect_profile(&stage, compatibility).ok_or(503u16)?;
        fence(worker, cx)?;
        publication::reserve(worker, cx, &mut db, &id, &stage, &pins)?;
        Ok((total, pins))
    };
    let (total, pins) = match encode.await {
        Ok(output) => output,
        Err(code) => {
            publication::recover(worker, cx, &mut db)?;
            return Err(code);
        }
    };
    let mut publish = || -> Result<HttpResponse, u16> {
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| 503u16)?;
        let (current, _) = source(&tx, root)?;
        if original != current {
            return Err(409);
        }
        let now = if compatibility { reserved } else { Utc::now() };
        let until = if compatibility {
            (reserved + chrono::Duration::hours(4)).timestamp_millis()
        } else {
            (now + chrono::Duration::hours(2))
                .timestamp_millis()
                .min(current.until.unwrap_or(i64::MAX))
        };
        let expires = DateTime::from_timestamp_millis(until)
            .ok_or(503u16)?
            .to_rfc3339_opts(chrono::SecondsFormat::Micros, false);
        let count: i64 = tx
            .query_row(
                "SELECT count(*) FROM media_hls_sessions WHERE principal_scope=?",
                [SCOPE],
                |r| r.get(0),
            )
            .map_err(|_| 503u16)?;
        // One unrelated package is required by the four-store health check.
        // Leave room for two live selections of this synthetic offer.
        if count >= 3 || dest.exists() {
            return Err(409);
        }
        tx.execute("INSERT INTO media_hls_sessions(
        session_id,principal_scope,offer_id,grant_id,offer_payload,package_root,
        source_sha256,source_revision,state,reserved_bytes,total_bytes,created_at,expires_at,audio_stream_index,
        audio_language,subtitle_stream_index,subtitle_language,subtitle_kind)
        VALUES (?,?,?,?,?,?,?,?,'ready',?,?,?,?,?,?,?,?,?)",
        params![id,SCOPE,OFFER,current.grant,current.payload,dest.to_str(),current.hash,current.revision,
                MAX,total,now.to_rfc3339(),expires,selection.audio(),selection.language(),selection.subtitle,
                selection.subtitle.map(|_|"spa"),selection.subtitle.map(|_|"text")]).map_err(|_|503u16)?;
        tx.execute(
            "INSERT INTO fixture_hls_pins VALUES(?,?,?,?)",
            params![id, pins.to_string(), selection.audio(), selection.subtitle],
        )
        .map_err(|_| 503u16)?;
        fence(worker, cx)?;
        if *stop.borrow() || consumer.stopped() {
            return Err(503);
        }
        publication::rename(&stage, &dest)?;
        publication::checkpoint(root, publication::RENAMED, &id)?;
        // GET requires both the ready row and block pins. Until commit, a
        // failure rolls back the transaction and removes the renamed directory.
        fence(worker, cx)?;
        if root.join("private/rollback-hls").exists() || *stop.borrow() || consumer.stopped() {
            return Err(503);
        }
        let _commit = job.map(jobs::Job::commit_guard).transpose()?;
        // Transfer the inspected identities in the same commit as readiness.
        if compatibility
            && tx
                .execute(
                    "INSERT INTO fixture_transcode_owner SELECT slot,session_id,generation,seal,?,?
             FROM fixture_hls_reservation WHERE slot=1 AND session_id=?",
                    params![current.grant, expires, id],
                )
                .map_err(|_| 503u16)?
                != 1
        {
            return Err(503);
        }
        publication::release(&tx, &id)?;
        tx.commit().map_err(|_| 503u16)?;
        if let Some(mut state) = _commit {
            *state = jobs::Phase::Published;
        }
        publication::checkpoint(root, publication::COMMITTED, &id)?;
        Ok(reply(
            201,
            &id,
            &expires,
            &current.revision,
            selection,
            dual,
        ))
    };
    let result = publish();
    if result.is_err() {
        publication::recover(worker, cx, &mut db)?;
    }
    result
}
