// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Differential checks against the checkout's Python consumers.
use chrono::{TimeDelta, Utc};
use media_probe_consumer::{ExpectedPresentation, Failure};
use ozma_media_probe::{probe_local_file, MediaPresentationFormat, SubtitleFormat, VideoFormat};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::BTreeMap, process::Command, time::Duration};

#[derive(Deserialize)]
struct Case {
    target: Value,
    source: Option<MediaPresentationFormat>,
    accepted: bool,
}

#[derive(Deserialize)]
struct Refusal {
    target: Value,
    python_accepts: bool,
}

#[derive(Deserialize)]
struct Reference {
    scan: Value,
    burn_in: [bool; 2],
    cases: BTreeMap<String, Case>,
    refusals: BTreeMap<String, Refusal>,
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
    let reference: Reference = serde_json::from_slice(&output.stdout).unwrap();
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
    assert_eq!(scan, reference.scan);
    // The executor verifies the first audio track even when the second is default.
    assert_eq!(p.audio_tracks[1].default, Some(true));
    let burn_in = [subrip_burn_in(Some(v), sub), subrip_burn_in(None, sub)];
    assert_eq!(burn_in, [true, false]);
    assert_eq!(burn_in, reference.burn_in);
    let shared = &reference.cases["shared file"];
    assert!(shared.source.is_none() && shared.accepted);
    assert_eq!(
        ExpectedPresentation::from_routing_format(shared.target.clone())
            .unwrap()
            .verify(&p, now + TimeDelta::days(2))
            .unwrap_err()
            .failure,
        Failure::Expired
    );
    for (name, refusal) in reference.refusals {
        assert!(
            ExpectedPresentation::from_routing_format(refusal.target).is_err(),
            "{name} must be refused even when Python accepts: {}",
            refusal.python_accepts
        );
    }
    let audio = &reference.cases["shared audio"].target["audio"];
    for invalid in [
        json!({"media_type":"video", "audio":audio}),
        json!({"media_type":"audio", "audio":audio, "video":shared.target["video"]}),
        json!({"media_type":"video", "video":shared.target["video"], "selected_subtitle_stream_index":3}),
        json!({"media_type":"audio", "audio":{"codec":"aac"}}),
    ] {
        assert!(ExpectedPresentation::from_routing_format(invalid).is_err());
    }
    for (name, case) in reference.cases {
        let target = ExpectedPresentation::from_routing_format(case.target)
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        let result = target.verify(case.source.as_ref().unwrap_or(&p), now);
        assert_eq!(result.is_ok(), case.accepted, "{name}: {result:?}");
        match name.split_whitespace().next().unwrap() {
            "missing" | "unknown" => {
                assert_eq!(result.unwrap_err().failure, Failure::Unknown, "{name}")
            }
            "expired" => assert_eq!(result.unwrap_err().failure, Failure::Expired, "{name}"),
            _ => (),
        }
    }
}
