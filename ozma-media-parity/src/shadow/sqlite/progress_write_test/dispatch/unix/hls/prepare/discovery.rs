// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Read-only discovery over the same verified private MP4 used by preparation.
use super::*;

pub(super) const PATH_TRACKS: &str = "/api/v1/media/offers/offer%3Afixture%3Afx-zero/tracks";
pub(super) const PROBED: &str = "private/probed.sock";
const UNAVAILABLE: &str = "Verified media tracks are unavailable";
const MISSING: &str = "Ready media offer is unavailable";
const STORAGE: &str = "Media track discovery is unavailable";

pub(super) fn read(worker: &Writer, cx: &Cx) -> Result<(Source, Vec<u8>), (u16, &'static str)> {
    worker
        .progress
        .get()
        .ok_or((503, STORAGE))?
        .check_files("index/native.sqlite")
        .map_err(|_| (503, STORAGE))?;
    fence(worker, cx).map_err(|_| (503, STORAGE))?;
    let mut db =
        stores::read(&worker.root.join("index/native.sqlite")).map_err(|_| (503, STORAGE))?;
    let tx = db.transaction().map_err(|_| (503, STORAGE))?;
    snapshot(&tx, &worker.root).map_err(|failure| match failure {
        SourceFailure::Offer => (404, MISSING),
        SourceFailure::File => (404, UNAVAILABLE),
        SourceFailure::Storage => (503, STORAGE),
    })
}

pub(super) async fn probe(bytes: &[u8]) -> Option<Value> {
    let fields = concat!(
        "format=format_name,duration:stream=index,codec_name,codec_type,profile,channels,channel_layout,",
        "width,height,color_transfer,color_primaries,color_space:stream_tags=language:",
        "stream_disposition=default,forced,hearing_impaired"
    );
    probe_format(bytes, "mov", fields).await
}

pub(super) async fn probe_format(bytes: &[u8], format: &str, fields: &str) -> Option<Value> {
    let mut child = Command::new("/usr/bin/ffprobe")
        .env_clear()
        .kill_on_drop(true)
        .args([
            "-v",
            "error",
            "-protocol_whitelist",
            "pipe",
            "-f",
            format,
            "-show_data",
            "-show_entries",
            fields,
            "-of",
            "json",
            "pipe:0",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let result = timeout(Duration::from_secs(5), async {
        let mut input = child.stdin.take()?;
        let mut output = child.stdout.take()?.take(32769);
        let mut raw = Vec::new();
        tokio::try_join!(
            async move {
                // A fast-start MP4 can supply every requested field before EOF.
                // Still require successful probe exit and a valid projection.
                match input.write_all(bytes).await {
                    Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe && format == "mov" => {
                        Ok(())
                    }
                    result => result,
                }
            },
            output.read_to_end(&mut raw)
        )
        .ok()?;
        if raw.len() > 32768 || !child.wait().await.ok()?.success() {
            return None;
        }
        serde_json::from_slice(&raw).ok()
    })
    .await
    .ok()
    .flatten();
    if result.is_none() {
        let _ = child.kill().await;
        let _ = child.wait().await;
    }
    result
}

pub(super) fn project(src: &Source, doc: &Value) -> Option<Value> {
    let [video, first, second, sub] = doc["streams"].as_array()?.as_slice() else {
        return None;
    };
    let (w, h) = if src.dual { (640, 360) } else { (320, 240) };
    if video["index"] != 0
        || video["codec_type"] != "video"
        || video["codec_name"] != "h264"
        || video["width"] != w
        || video["height"] != h
        || ["color_transfer", "color_primaries", "color_space"]
            .iter()
            .any(|k| video[*k] != "bt709")
        || sub["index"] != 3
        || sub["codec_type"] != "subtitle"
        || sub["codec_name"] != "mov_text"
        || sub["tags"]["language"] != "spa"
    {
        return None;
    }
    let default = if second["disposition"]["default"] == 1 && first["disposition"]["default"] != 1 {
        2
    } else {
        1
    };
    let mut audio = Vec::new();
    for (track, index, language) in [(first, 1, "eng"), (second, 2, "fra")] {
        if track["index"] != index
            || track["codec_type"] != "audio"
            || track["codec_name"] != "aac"
            || track["profile"] != "LC"
            || track["tags"]["language"] != language
        {
            return None;
        }
        audio.push(json!({"stream_index":index,"codec":track["codec_name"],"codec_string":"mp4a.40.2",
            "language":language,"channels":track["channels"].as_u64()?,"channel_layout":track["channel_layout"].as_str()?,"default":index==default}));
    }
    let forced = sub["disposition"]["forced"].as_u64()? == 1;
    let impaired = sub["disposition"]["hearing_impaired"].as_u64()? == 1;
    let role = if forced {
        Some("forced")
    } else if impaired {
        Some("SDH")
    } else {
        None
    };
    Some(
        json!({"offer_id":OFFER,"source_revision":src.revision,"container":doc["format"]["format_name"].as_str()?,
        "video_codec":video["codec_name"],"video_codec_string":null,"audio_tracks":audio,
        "subtitle_tracks":[{"stream_index":sub["index"],"codec":sub["codec_name"],"kind":"text","language":sub["tags"]["language"],
        "role":role,"forced":forced,"hearing_impaired":impaired,"hls_burn_in_supported":true,"hls_burn_in_reason":null}]}),
    )
}

async fn discover(
    worker: &Writer,
    request: &HttpRequest,
    cx: &Cx,
) -> Result<Value, (u16, &'static str)> {
    let auth = authenticated(request);
    if auth.auth_method != "jwt"
        || auth.principal_kind != "user"
        || auth.principal_id != "fixture-user-1"
        || request.context.session.is_some()
        || !auth
            .scopes
            .iter()
            .any(|s| matches!(s.as_str(), "read" | "admin"))
    {
        return Err((403, "Media tracks are not bound to this authenticated user"));
    }
    let offer = request
        .path
        .strip_prefix("/api/v1/media/offers/")
        .and_then(|p| p.strip_suffix("/tracks"));
    if !offer.is_some_and(|id| id.replace("%3A", ":").replace("%3a", ":") == OFFER)
        || !worker.root.join("private/hls-preparation").is_file()
    {
        return Err((404, MISSING));
    }
    let _slot = worker.probing.try_lock().map_err(|_| (503, STORAGE))?;
    let (src, bytes) = read(worker, cx)?;
    let payload = probe(&bytes)
        .await
        .and_then(|doc| project(&src, &doc))
        .ok_or((404, UNAVAILABLE))?;
    if worker.root.join(PROBED).exists() {
        timeout(
            LIMIT,
            gate(&worker.root, PROBED, &src.hash[..32], std::process::id()),
        )
        .await
        .map_err(|_| (503, STORAGE))?
        .map_err(|_| (503, STORAGE))?;
    }
    let (current, _) = read(worker, cx)?;
    if src.identity != current.identity {
        return Err((404, UNAVAILABLE));
    }
    if src != current {
        return Err((404, MISSING));
    }
    Ok(payload)
}

pub(in super::super::super) async fn get(
    worker: &Writer,
    request: HttpRequest,
    cx: &Cx,
) -> HttpResponse {
    match discover(worker, &request, cx).await {
        Ok(value) => HttpResponse::json(200, &value),
        Err((code, detail)) => HttpResponse::json(code, &json!({"detail":detail})),
    }
}
