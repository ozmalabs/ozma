// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Limited consumer policies for the fixture's declared targets only.
use chrono::{DateTime, TimeDelta, Utc};
use ozma_media_probe::{
    probe_local_file, EvidenceFreshness, PropertyEvidence, SubtitleFormat, VideoFormat,
};
use serde_json::{json, Value};
use std::{collections::BTreeMap, process::Command, time::Duration};

fn fresh(evidence: &BTreeMap<String, PropertyEvidence>, keys: &[&str], at: DateTime<Utc>) -> bool {
    keys.iter().all(|key| {
        evidence
            .get(*key)
            .is_some_and(|e| e.freshness(at) == Ok(EvidenceFreshness::Fresh))
    })
}

fn accepts_video(v: &VideoFormat, fps: f64, at: DateTime<Utc>) -> bool {
    v.codec.eq_ignore_ascii_case("h264")
        && (v.width, v.height, v.bit_depth) == (96, 64, 8)
        && (v.framerate - fps).abs() <= 0.05
        && fresh(
            &v.evidence,
            &["codec", "width", "height", "bit_depth", "framerate"],
            at,
        )
}

fn subrip_burn_in(video: Option<&VideoFormat>, sub: &SubtitleFormat) -> bool {
    video.and_then(|v| v.hdr) == Some(false)
        && sub.kind.as_deref() == Some("text")
        && sub.codec.as_deref() == Some("subrip")
}

#[test]
fn scan_and_verify_shared_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fixture.mkv");
    let output = Command::new("python3")
        .args(["-B", "tests/reference.py"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let reference: Value = serde_json::from_slice(&output.stdout).unwrap();
    let now = Utc::now();
    let p = probe_local_file(
        &path,
        None,
        Duration::from_secs(15),
        TimeDelta::hours(24),
        Some(now),
    )
    .unwrap();
    let v = p.video.as_ref().unwrap();
    let sub = &p.subtitle_tracks[0];
    let scan = json!({
        "video": [path.metadata().unwrap().len(), v.codec, v.width, v.height, v.pixel_format],
        "audio": p.audio_tracks.iter().map(|a| json!([a.codec, a.language, a.channels, a.sample_rate])).collect::<Vec<_>>(),
        "subtitles": p.subtitle_tracks.iter().map(|s| json!([s.codec, s.forced, s.hearing_impaired])).collect::<Vec<_>>(),
    });
    assert_eq!(scan, reference["scan"]);
    // The executor verifies the first audio track even when the second is default.
    assert_eq!(p.audio_tracks[1].default, Some(true));
    let a = &p.audio_tracks[0];
    let audio = ["aac", "flac"].map(|codec| {
        a.codec.eq_ignore_ascii_case(codec)
            && a.channels == 1
            && a.sample_rate == 48000
            && fresh(&a.evidence, &["codec", "channels", "sample_rate"], now)
            && (codec != "flac" || (a.bit_depth == 16 && fresh(&a.evidence, &["bit_depth"], now)))
    });
    let container = [&["matroska"][..], &["mp4", "mov"]].map(|aliases| {
        fresh(&p.evidence, &["container"], now)
            && p.container.as_ref().is_some_and(|name| {
                aliases
                    .iter()
                    .any(|alias| name.to_ascii_lowercase().contains(alias))
            })
    });
    let video = [
        accepts_video(v, 10.04, now),
        accepts_video(v, 10.06, now),
        accepts_video(v, 10., now + TimeDelta::days(2)),
    ];
    let burn_in = [subrip_burn_in(Some(v), sub), subrip_burn_in(None, sub)];
    assert_eq!(audio, [true, false]);
    assert_eq!(container, [true, false]);
    assert_eq!(video, [true, false, false]);
    assert_eq!(burn_in, [true, false]);
    assert_eq!(
        reference,
        json!({"scan":scan,"audio":audio,"container":container,"video":video,"burn_in":burn_in})
    );
}
