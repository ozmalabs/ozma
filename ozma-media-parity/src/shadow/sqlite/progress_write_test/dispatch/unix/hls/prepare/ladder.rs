// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Two fixed CPU profiles for the ten-second switching fixture.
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
pub(in super::super) fn assets(dual: bool) -> impl Iterator<Item = &'static str> {
    ASSETS
        .into_iter()
        .chain(HIGH.into_iter().chain(LATER).filter(move |_| dual))
}
pub(super) const LATER: [&str; 4] = [
    "240p/segment_00001.ts",
    "240p/segment_00002.ts",
    "360p/segment_00001.ts",
    "360p/segment_00002.ts",
];
pub(super) const LOW_TS: [&str; 3] = [ASSETS[2], LATER[0], LATER[1]];
pub(super) const HIGH_TS: [&str; 3] = [HIGH[1], LATER[2], LATER[3]];
const HEADER: &str = concat!(
    "#EXTM3U\n#EXT-X-VERSION:6\n#EXT-X-TARGETDURATION:4\n#EXT-X-MEDIA-SEQUENCE:0\n",
    "#EXT-X-PLAYLIST-TYPE:VOD\n#EXT-X-INDEPENDENT-SEGMENTS\n"
);
pub(super) fn playlist(dual: bool) -> String {
    if !dual {
        return INDEX.into();
    }
    let mut text = HEADER.to_owned();
    for (i, duration) in [4, 4, 2].into_iter().enumerate() {
        text.push_str(&format!("#EXTINF:{duration}.000000,\nsegment_{i:05}.ts\n"));
    }
    text + "#EXT-X-ENDLIST\n"
}

// FFmpeg appends its single-file VOD index to the same pipe as its TS data.
// Only accept three contiguous packet-aligned ranges covering the entire data.
pub(super) fn split(bytes: &[u8], fd: u8) -> Result<Vec<&[u8]>, u16> {
    let end = bytes
        .windows(HEADER.len())
        .rposition(|w| w == HEADER.as_bytes())
        .ok_or(503u16)?;
    let text = std::str::from_utf8(&bytes[end + HEADER.len()..]).map_err(|_| 503u16)?;
    let mut lines = text.lines();
    let mut offset = 0;
    let mut parts = Vec::new();
    for duration in [4, 4, 2] {
        if lines.next() != Some(format!("#EXTINF:{duration}.000000,").as_str()) {
            return Err(503);
        }
        let (size, start) = lines
            .next()
            .and_then(|l| l.strip_prefix("#EXT-X-BYTERANGE:"))
            .and_then(|r| r.split_once('@'))
            .ok_or(503u16)?;
        let size = size.parse::<usize>().map_err(|_| 503u16)?;
        if start.parse::<usize>() != Ok(offset)
            || size == 0
            || size > end - offset
            || !size.is_multiple_of(188)
            || lines.next() != Some(format!("pipe:{fd}").as_str())
        {
            return Err(503);
        }
        parts.push(&bytes[offset..offset + size]);
        offset += size;
    }
    if offset != end || lines.next() != Some("#EXT-X-ENDLIST") || lines.next().is_some() {
        return Err(503);
    }
    Ok(parts)
}

#[test]
fn rejects_inconsistent_hls_ranges() {
    let index = format!(
        "{HEADER}{}{}{}#EXT-X-ENDLIST\n",
        "#EXTINF:4.000000,\n#EXT-X-BYTERANGE:188@0\npipe:1\n",
        "#EXTINF:4.000000,\n#EXT-X-BYTERANGE:188@188\npipe:1\n",
        "#EXTINF:2.000000,\n#EXT-X-BYTERANGE:188@376\npipe:1\n"
    );
    let muxed = |text: &str| [[0x47; 564].as_slice(), text.as_bytes()].concat();
    assert_eq!(split(&muxed(&index), 1).unwrap().len(), 3);
    for (old, new) in [
        ("188@188", "188@0"),
        ("188@188", "188@189"),
        ("188@376", "376@376"),
        ("188@376", "187@376"),
        ("pipe:1", "pipe:2"),
        ("2.000000", "4.000000"),
        ("#EXT-X-ENDLIST", ""),
    ] {
        assert_eq!(split(&muxed(&index.replace(old, new)), 1), Err(503));
    }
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
    // Keep both TS streams and their trailing indexes free of diagnostics.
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
                "hls",
                "-hls_time",
                "4",
                "-hls_playlist_type",
                "vod",
                "-hls_flags",
                "independent_segments+single_file",
                "-hls_segment_filename",
                if height == 360 { "pipe:2" } else { "pipe:1" },
                if height == 360 { "pipe:2" } else { "pipe:1" },
            ]);
    }
}
