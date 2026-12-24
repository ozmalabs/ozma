// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! One synchronous synthetic VOD job per leased worker. No caller paths.
use super::*;
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OpenFlags, Transaction, TransactionBehavior};
use std::{fs::Permissions, os::unix::fs::PermissionsExt, process::Stdio};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    sync::{oneshot, watch},
};

pub(in super::super) mod jobs;
mod publication;
mod tests;
pub(in super::super) fn recover(worker: &Writer, cx: &Cx) -> Result<(), u16> {
    if worker.root.join("private/hls-preparation").is_file() {
        fence(worker, cx)?;
        publication::recover(worker, cx, &mut database(&worker.root)?)?;
    }
    Ok(())
}
const OFFER: &str = "offer:fixture:fx-zero";
const POST: &str = "/api/v1/media/offers/offer%3Afixture%3Afx-zero/hls";
const SOURCE: &str = "compat/source/prepare.mp4";
const MAX: usize = 1024 * 1024;
const MASTER: &str = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=464000\n240p/index.m3u8\n";
const RUNNING: &str = "private/encode.sock";
const STAGED: &str = "private/staged.sock";

pub(super) fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub(super) fn pins(root: &Path, session: &str) -> Option<Value> {
    let db = stores::read(&root.join("index/native.sqlite")).ok()?;
    let raw:String=db.query_row("SELECT pins FROM fixture_hls_pins JOIN media_hls_sessions USING(session_id) WHERE session_id=? AND state='ready' AND principal_scope=? AND offer_id=?",params![session,SCOPE,OFFER],|r|r.get(0)).ok()?;
    serde_json::from_str(&raw).ok()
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
    let mut explicit_audio = false;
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
            if !options.iter().all(|(k, v)| match k.as_str() {
                "audio_stream_index" => v.is_null() || v.as_u64() == Some(1),
                "subtitle_stream_index" => v.is_null(),
                _ => false,
            }) {
                return error(422);
            }
            explicit_audio = options
                .get("audio_stream_index")
                .is_some_and(|v| !v.is_null());
        }
        _ => return error(422),
    }
    if asynchronous {
        return jobs::submit(worker, cx, explicit_audio).await;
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
        let result = prepare(&owner, &cx, stop, Consumer::Request(&mut tx)).await;
        drop(slot);
        let _ = tx.send(result.unwrap_or_else(error));
    });
    rx.await.unwrap_or_else(|_| error(503))
}

#[derive(PartialEq)]
struct Source {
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
    let viewer = ShadowViewerBinding {
        principal_scope: SCOPE.into(),
        principal_user_id: "fixture-user-1".into(),
    };
    let live = crate::shadow::sqlite::authorization::load(tx, &viewer).map_err(|_| 503u16)?;
    let (offer, grant) =
        crate::shadow::authorize_delivery_offer(&live, SCOPE, OFFER, live.now_ms).ok_or(404u16)?;
    let path = root.join(SOURCE);
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
        .map_err(|_| 503u16)?;
    let meta = file.metadata().map_err(|_| 503u16)?;
    if !meta.is_file()
        || meta.nlink() != 1
        || meta.mode() & 0o077 != 0
        || !(1..=MAX as u64).contains(&meta.len())
        || path.canonicalize().ok() != Some(path.clone())
    {
        return Err(503);
    }
    let mut bytes = Vec::new();
    file.take(MAX as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| 503u16)?;
    let hash = format!("{:x}", Sha256::digest(&bytes));
    let name = format!("{:x}", Sha256::digest(path.as_os_str().as_encoded_bytes()));
    if bytes.len() as u64 != meta.len()
        || offer.evidence_content_sha256.as_ref() != Some(&hash)
        || offer.evidence_destination_path_sha256.as_ref() != Some(&name)
    {
        return Err(503);
    }
    let payload = tx
        .query_row(
            "SELECT payload FROM media_delivery_offers WHERE principal_scope=? AND offer_id=?",
            [SCOPE, OFFER],
            |r| r.get(0),
        )
        .map_err(|_| 503u16)?;
    Ok((
        Source {
            payload,
            revision: offer.source_revision.clone(),
            grant: grant.grant_id.clone(),
            hash,
            until: grant.valid_until_ms,
        },
        bytes,
    ))
}

fn reply(status: u16, id: &str, expires: &str, revision: &str) -> HttpResponse {
    HttpResponse::json(
        status,
        &json!({"session_id":id,"master_url":format!("{HLS}{id}/master.m3u8"),"expires_at":expires,"source_revision":revision,
        "audio_stream_index":1,"audio_language":null,"subtitle_stream_index":null,"subtitle_language":null,"subtitle_kind":null,
        "variants":[{"name":"240p","height":240,"video_bitrate":400000,"audio_bitrate":64000,"playlist_url":format!("{HLS}{id}/240p/index.m3u8"),"segment_count":1}]}),
    )
}

fn inspect(dir: &Path) -> Option<(u64, Value)> {
    let mut total = 0;
    let mut pins = json!({});
    for (path, count) in [(dir.to_owned(), 2), (dir.join("240p"), 2)] {
        let m = path.symlink_metadata().ok()?;
        if !m.is_dir() || m.mode() & 0o077 != 0 || path.read_dir().ok()?.count() != count {
            return None;
        }
    }
    for asset in ASSETS {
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
            "master.m3u8" if bytes != MASTER.as_bytes() => return None,
            "240p/index.m3u8" => {
                let text = std::str::from_utf8(&bytes).ok()?;
                if !text.starts_with("#EXTM3U\n")
                    || !text.ends_with("#EXT-X-ENDLIST\n")
                    || text.contains("URI=")
                    || text
                        .lines()
                        .filter(|l| !l.starts_with('#'))
                        .collect::<Vec<_>>()
                        != ["segment_00000.ts"]
                {
                    return None;
                }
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

struct Pending(Option<PathBuf>);
impl Drop for Pending {
    fn drop(&mut self) {
        if let Some(dir) = &self.0 {
            let _ = fs::remove_dir_all(dir);
        }
    }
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
    Job(&'a jobs::Job),
}

impl Consumer<'_> {
    fn stopped(&self) -> bool {
        match self {
            Self::Request(tx) => tx.is_closed(),
            Self::Job(job) => job.stopped(),
        }
    }
    async fn cancelled(&mut self) {
        match self {
            Self::Request(tx) => tx.closed().await,
            Self::Job(job) => job.cancelled().await,
        }
    }
}

async fn prepare(
    worker: &Writer,
    cx: &Cx,
    mut stop: watch::Receiver<bool>,
    mut consumer: Consumer<'_>,
) -> Result<HttpResponse, u16> {
    let job = match consumer {
        Consumer::Job(job) => Some(job),
        Consumer::Request(_) => None,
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
        let ready = tx
            .query_row(
                "SELECT session_id,expires_at,total_bytes,pins FROM media_hls_sessions
             JOIN fixture_hls_pins USING(session_id)
             WHERE principal_scope=? AND offer_id=? AND grant_id=? AND offer_payload=?
               AND source_sha256=? AND source_revision=? AND audio_stream_index=1
               AND subtitle_stream_index IS NULL AND state='ready'",
                params![SCOPE, OFFER, src.grant, src.payload, src.hash, src.revision],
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
            if !valid_id(&id)
                || inspect(&root.join("hls").join(&id))
                    != Some((size, serde_json::from_str(&raw).map_err(|_| 503u16)?))
            {
                return Err(503);
            }
            drop(tx);
            fence(worker, cx)?;
            authorize(root, &id)
                .map_err(|_| 503u16)?
                .map_err(|_| 404u16)?;
            return Ok(reply(200, &id, &expires, &src.revision));
        }
        (src, file)
    };
    let id = ozma_capability::session::secret_token(16).map_err(|_| 503u16)?;
    let stage = root.join("hls").join(format!(".{id}.building"));
    let dest = root.join("hls").join(&id);
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&stage)
        .map_err(|_| 503u16)?;
    let mut pending = Pending(Some(stage.clone()));
    let variant = stage.join("240p");
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&variant)
        .map_err(|_| 503u16)?;
    // Feed only the verified snapshot to the fixed two-second transcode.
    let mut command = Command::new("/usr/bin/ffmpeg");
    command
        .env_clear()
        .current_dir(&variant)
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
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
            "-t",
            "2",
            "-map",
            "0:v:0",
            "-map",
            "0:1",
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
            "hls",
            "-hls_time",
            "4",
            "-hls_playlist_type",
            "vod",
            "-hls_flags",
            "independent_segments",
            "-hls_segment_filename",
            "segment_%05d.ts",
            "index.m3u8",
        ]);
    // SAFETY: only async-signal-safe syscalls between fork and exec.
    unsafe {
        command.pre_exec(|| {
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
    let result = tokio::select! {
        biased;
        _=stop.changed()=>Err(503),
        _=consumer.cancelled()=>Err(503),
        _=tokio::time::sleep(LIMIT)=>Err(503),
        result=async {
            gate(root,RUNNING,&id,pid).await?;
            child.stdin.take().ok_or(503u16)?.write_all(&file).await.map_err(|_|503u16)?;
            if !child.wait().await.map_err(|_|503u16)?.success(){return Err(503);}
            gate(root,STAGED,&id,pid).await
        }=>result,
    };
    if result.is_err() {
        let _ = child.kill().await;
        let _ = child.wait().await;
        return Err(503);
    }
    let master = stage.join(ASSETS[0]);
    fs::write(&master, MASTER).map_err(|_| 503u16)?;
    fs::set_permissions(master, Permissions::from_mode(0o600)).map_err(|_| 503u16)?;
    let (total, pins) = inspect(&stage).ok_or(503u16)?;
    fence(worker, cx)?;
    publication::reserve(worker, cx, &mut db, &id, &stage, &pins)?;
    // From here on, cleanup must use the durable identity record. A commit
    // error can have an uncertain outcome; never delete based on it alone.
    pending.0 = None;
    let mut publish = || -> Result<HttpResponse, u16> {
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| 503u16)?;
        let (current, _) = source(&tx, root)?;
        if original != current {
            return Err(409);
        }
        let now = Utc::now();
        let until = (now + chrono::Duration::hours(2))
            .timestamp_millis()
            .min(current.until.unwrap_or(i64::MAX));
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
        if count >= 2 || dest.exists() {
            return Err(409);
        }
        tx.execute("INSERT INTO media_hls_sessions(
        session_id,principal_scope,offer_id,grant_id,offer_payload,package_root,
        source_sha256,source_revision,state,reserved_bytes,total_bytes,created_at,expires_at,audio_stream_index)
        VALUES (?,?,?,?,?,?,?,?,'ready',?,?,?,?,1)",
        params![id,SCOPE,OFFER,current.grant,current.payload,dest.to_str(),current.hash,current.revision,
                MAX,total,now.to_rfc3339(),expires]).map_err(|_|503u16)?;
        tx.execute(
            "INSERT INTO fixture_hls_pins VALUES(?,?)",
            params![id, pins.to_string()],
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
        publication::release(&tx, &id)?;
        tx.commit().map_err(|_| 503u16)?;
        if let Some(mut state) = _commit {
            *state = jobs::Phase::Published;
        }
        publication::checkpoint(root, publication::COMMITTED, &id)?;
        Ok(reply(201, &id, &expires, &current.revision))
    };
    let result = publish();
    if result.is_err() {
        publication::recover(worker, cx, &mut db)?;
    }
    result
}
