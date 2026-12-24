// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Two fixed CPU profiles for the verified two-second fixture.
use super::*;

pub(super) fn dual(payload: &str) -> Option<bool> {
    let offer: Value = serde_json::from_str(payload).ok()?;
    match (offer["width"].as_u64()?, offer["height"].as_u64()?) {
        (320, 240) => Some(false),
        (640, 360) => Some(true),
        _ => None,
    }
}

pub(super) fn dirs(dual: bool) -> impl Iterator<Item = &'static str> {
    ["", "240p"].into_iter().chain(dual.then_some("360p"))
}
pub(super) fn assets(dual: bool) -> impl Iterator<Item = &'static str> {
    ASSETS
        .into_iter()
        .chain(HIGH.into_iter().filter(move |_| dual))
}
pub(super) fn profiles(dual: bool) -> impl Iterator<Item = (u32, u32, u32)> {
    dual.then_some((360, 800000, 96000))
        .into_iter()
        .chain([(240, 400000, 64000)])
}
pub(super) fn master(dual: bool) -> &'static str {
    if !dual {
        return MASTER;
    }
    concat!("#EXTM3U\n#EXT-X-VERSION:6\n",
        "#EXT-X-STREAM-INF:BANDWIDTH=985600,RESOLUTION=640x360,CODECS=\"avc1.64001e,mp4a.40.2\"\n360p/index.m3u8\n\n",
        "#EXT-X-STREAM-INF:BANDWIDTH=510400,RESOLUTION=426x240,CODECS=\"avc1.640015,mp4a.40.2\"\n240p/index.m3u8\n\n")
}

pub(super) fn outputs(command: &mut Command, selection: Selection) {
    let burn = if selection.subtitle.is_some() {
        "subtitles=filename=caption-source.mp4:si=0,"
    } else {
        ""
    };
    let scale = "force_original_aspect_ratio=decrease:force_divisible_by=2,setsar=1";
    // Both pipes carry only MPEG-TS. Disable diagnostics on fd 2.
    command.stderr(Stdio::piped()).args(["-loglevel","quiet","-filter_complex_threads","1","-filter_complex"])
        .arg(format!("[0:v:0]{burn}split=2[hi][lo];[hi]scale=-2:360:{scale}[v360];[lo]scale=-2:240:{scale}[v240]"));
    for (height, video, audio) in profiles(true) {
        command
            .arg("-map")
            .arg(format!("[v{height}]"))
            .arg("-map")
            .arg(format!("0:{}", selection.audio()))
            .args([
                "-threads",
                "1",
                "-c:v",
                "libx264",
                "-preset",
                "veryfast",
                "-sc_threshold",
                "0",
                "-pix_fmt",
                "yuv420p",
                "-force_key_frames",
                "expr:gte(t,n_forced*4)",
            ])
            .arg("-b:v")
            .arg(video.to_string())
            .arg("-maxrate:v")
            .arg((video * 108 / 100).to_string())
            .arg("-bufsize:v")
            .arg((video * 2).to_string())
            .arg("-b:a")
            .arg(audio.to_string())
            .args([
                "-c:a",
                "aac",
                "-ar",
                "48000",
                "-ac",
                "2",
                "-f",
                "mpegts",
                "-flush_packets",
                "1",
                if height == 360 { "pipe:2" } else { "pipe:1" },
            ]);
    }
}
