use chrono::{DateTime, Duration, TimeZone, Utc};
use ozma_media_probe::{
    discover_ffmpeg_build, ffmpeg_command_uses_nvenc, needs_pci_order, nvenc_child_environment,
    probe_av1_rfc6381_codec, probe_local_file, uses_nvenc, AudioFormat, EvidenceBasis,
    EvidenceFreshness, FfmpegBuildInventory, MediaPresentationFormat, PropertyEvidence,
    SubtitleFormat, VideoFormat,
};
use serde_json::Value;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::time::Duration as StdDuration;

fn observed() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 12, 10, 0, 0).unwrap()
}

#[test]
fn ffmpeg_revision_is_stable_and_build_bound() {
    let inv = discover_ffmpeg_build(None, None, StdDuration::from_secs(15))
        .expect("FFmpeg is part of the probe qualification environment");
    assert!(
        inv.encoders.contains(&"libaom-av1".into()),
        "hyphenated AV1 encoder should be inventoried"
    );
    assert!(inv.execution_instance_id().contains(&inv.revision()));
    let repeated = discover_ffmpeg_build(None, None, StdDuration::from_secs(15)).unwrap();
    assert_eq!(inv.revision(), repeated.revision());
}

#[test]
fn public_gpu_order_helpers_select_pci_order_for_nvenc() {
    assert!(uses_nvenc(Some("h264_nvenc")));
    assert!(!uses_nvenc(Some("libx264")));
    let command = [
        "ffmpeg".to_owned(),
        "-codec:v".to_owned(),
        "hevc_nvenc".to_owned(),
    ];
    assert!(ffmpeg_command_uses_nvenc(&command));
    assert!(needs_pci_order(None, Some(&command)));
    assert!(!needs_pci_order(Some("libx264"), None));

    let environment = nvenc_child_environment(Some("h264_nvenc"), None, None).unwrap();
    assert_eq!(
        environment.get(std::ffi::OsStr::new("CUDA_DEVICE_ORDER")),
        Some(&std::ffi::OsString::from("PCI_BUS_ID"))
    );
}

#[test]
fn gpu_order_matches_python_m0_vectors() {
    let fixture: Value = serde_json::from_str(include_str!("fixtures/probe.json")).unwrap();
    for case in fixture["gpu_order"]["cases"].as_array().unwrap() {
        let encoder = case["encoder"].as_str();
        let command = case["command"].as_array().map(|args| {
            args.iter()
                .map(|arg| arg.as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        });
        let command_ref = command.as_deref();
        assert_eq!(uses_nvenc(encoder), case["uses_nvenc"], "{}", case["id"]);
        assert_eq!(
            command_ref.is_some_and(ffmpeg_command_uses_nvenc),
            case["command_uses_nvenc"],
            "{}",
            case["id"]
        );
        assert_eq!(
            needs_pci_order(encoder, command_ref),
            case["needs_pci_order"],
            "{}",
            case["id"]
        );

        let source_environment: BTreeMap<OsString, OsString> = case["source_environment"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(key, value)| (OsString::from(key), OsString::from(value.as_str().unwrap())))
            .collect();
        let actual = nvenc_child_environment(encoder, command_ref, Some(&source_environment));
        let actual_json = actual.map(|environment| {
            environment
                .into_iter()
                .map(|(key, value)| {
                    (
                        key.to_string_lossy().into_owned(),
                        value.to_string_lossy().into_owned(),
                    )
                })
                .collect::<BTreeMap<_, _>>()
        });
        assert_eq!(
            serde_json::to_value(actual_json).unwrap(),
            case["child_environment"],
            "{}",
            case["id"]
        );
        assert!(case["parent_environment_unchanged"].as_bool().unwrap());
        assert_eq!(
            source_environment.get(std::ffi::OsStr::new("CUDA_DEVICE_ORDER")),
            Some(&OsString::from("FASTEST_FIRST")),
            "{}",
            case["id"]
        );
    }
}

#[test]
fn ffmpeg_revision_matches_python_sorted_ascii_fingerprint() {
    let inventory = FfmpegBuildInventory {
        ffmpeg_path: "/tmp/ffé".into(),
        ffprobe_path: "/tmp/ffprobe".into(),
        version: "v1".into(),
        configuration: vec!["--enable-foo".into()],
        encoders: vec!["h264_nvenc".into(), "libaom-av1".into()],
        decoders: vec!["hevc".into()],
        filters: vec!["scale".into()],
    };
    assert_eq!(inventory.revision(), "v1+d80bb9106ed9f764");
}

#[test]
fn public_format_types_keep_python_defaults_and_dict_shapes() {
    let video = VideoFormat::default().to_dict();
    assert_eq!(video["codec"], "raw");
    assert_eq!(video["bit_depth"], 8);
    assert_eq!(video["schema_version"], 3);
    assert!(video.get("evidence").is_none());

    let audio = AudioFormat::default().to_dict();
    assert_eq!(audio["codec"], "pcm");
    assert_eq!(audio["sample_rate"], 48000);
    assert_eq!(audio["channels"], 2);
    assert!(audio.get("channel_map").is_none());

    let subtitle = SubtitleFormat::default().to_dict();
    assert_eq!(subtitle["schema_version"], 1);
    assert!(subtitle.get("codec").is_none());

    let presentation = MediaPresentationFormat::default().to_dict();
    assert_eq!(presentation["audio_tracks"], serde_json::json!([]));
    assert_eq!(presentation["subtitle_tracks"], serde_json::json!([]));
    assert!(presentation.get("container").is_none());
}

#[test]
fn evidence_freshness_preserves_unknown_fresh_and_stale_states() {
    let evidence = PropertyEvidence {
        basis: EvidenceBasis::Probed,
        source: "ffprobe".into(),
        confidence: None,
        observed_at: Some("2026-12-12T10:00:00Z".into()),
        expires_at: Some("2026-12-12T11:00:00Z".into()),
    };
    assert_eq!(
        evidence
            .freshness(observed() - Duration::seconds(1))
            .unwrap(),
        EvidenceFreshness::Unknown
    );
    assert_eq!(
        evidence
            .freshness(observed() + Duration::minutes(30))
            .unwrap(),
        EvidenceFreshness::Fresh
    );
    assert_eq!(
        evidence.freshness(observed() + Duration::hours(1)).unwrap(),
        EvidenceFreshness::Stale
    );
}

#[test]
fn local_probe_reports_missing_and_invalid_media_without_exposing_paths() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing.mkv");
    let missing_error = probe_local_file(
        &missing,
        None,
        StdDuration::from_secs(15),
        Duration::hours(24),
        None,
    )
    .unwrap_err();
    assert!(matches!(
        &missing_error,
        ozma_media_probe::ProbeError::SourceUnavailable
    ));
    assert_eq!(missing_error.to_string(), "Media source is not accessible.");
    let invalid = dir.path().join("not-media.bin");
    std::fs::write(&invalid, b"sanitized invalid media fixture\n").unwrap();
    let invalid_error = probe_local_file(
        &invalid,
        None,
        StdDuration::from_secs(15),
        Duration::hours(24),
        None,
    )
    .unwrap_err();
    assert!(matches!(
        &invalid_error,
        ozma_media_probe::ProbeError::NonzeroExit
    ));
    assert_eq!(
        invalid_error.to_string(),
        "ffprobe could not inspect the media source."
    );
}

#[test]
#[ignore = "requires the exact FFmpeg build recorded in M0"]
fn frozen_ffmpeg_inventory() {
    let m0: Value = serde_json::from_str(include_str!("fixtures/probe.json")).unwrap();
    let inventory = discover_ffmpeg_build(None, None, StdDuration::from_secs(15)).unwrap();
    let expected_inventory = &m0["ffmpeg_build_inventory"];
    assert_eq!(inventory.version, expected_inventory["version"]);
    assert_eq!(
        inventory.configuration.len(),
        expected_inventory["configuration_count"]
    );
    assert_eq!(
        inventory.encoders.len(),
        expected_inventory["encoder_count"]
    );
    assert_eq!(
        inventory.decoders.len(),
        expected_inventory["decoder_count"]
    );
    assert_eq!(inventory.filters.len(), expected_inventory["filter_count"]);
}

#[test]
#[ignore = "requires local ffmpeg, ffprobe and the libaom-av1 encoder"]
fn probes_a_real_10_bit_av1_file_and_reads_its_rfc6381_header() {
    let dir = tempfile::tempdir().unwrap();
    let media = dir.path().join("sample.mkv");
    let status = std::process::Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=64x36:rate=2:duration=1",
            "-frames:v",
            "2",
            "-pix_fmt",
            "yuv420p10le",
            "-c:v",
            "libaom-av1",
            "-cpu-used",
            "8",
            "-crf",
            "40",
            "-b:v",
            "0",
            "-threads",
            "1",
            "-y",
        ])
        .arg(&media)
        .status()
        .expect("ffmpeg installed");
    assert!(status.success(), "libaom-av1 generated media sample");
    let fixed_now = Some("2026-12-15T00:00:00Z".parse().unwrap());
    let mut actual = probe_local_file(
        &media,
        None,
        StdDuration::from_secs(15),
        Duration::hours(24),
        fixed_now,
    )
    .unwrap()
    .to_dict();
    actual["source_revision"] = "<source-revision>".into();
    let m0: Value = serde_json::from_str(include_str!("fixtures/probe.json")).unwrap();
    assert_eq!(actual, m0["sample"]["av1_10bit_presentation"]);
    assert_eq!(actual["video"]["codec"], "av1");
    assert_eq!(actual["video"]["bit_depth"], 10);
    assert_eq!(actual["video"]["chroma_subsampling"], "4:2:0");
    assert_eq!(
        probe_av1_rfc6381_codec(&media, StdDuration::from_secs(5)).unwrap(),
        m0["sample"]["av1_10bit_rfc6381_codec"]
    );

    let eight_bit = dir.path().join("sample-8bit.mkv");
    let status = std::process::Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=64x36:rate=2:duration=1",
            "-frames:v",
            "2",
            "-pix_fmt",
            "yuv420p",
            "-c:v",
            "libaom-av1",
            "-cpu-used",
            "8",
            "-crf",
            "40",
            "-b:v",
            "0",
            "-threads",
            "1",
            "-y",
        ])
        .arg(&eight_bit)
        .status()
        .expect("ffmpeg installed");
    assert!(status.success(), "libaom-av1 generated 8-bit sample");
    let codec_8bit = probe_av1_rfc6381_codec(&eight_bit, StdDuration::from_secs(5));
    assert_eq!(codec_8bit.as_deref(), Some("av01.0.00M.08"));
    assert_eq!(
        codec_8bit,
        m0["sample"]["av1_rfc6381_codec"]
            .as_str()
            .map(str::to_owned)
    );
    let eight_bit_actual = probe_local_file(
        &eight_bit,
        None,
        StdDuration::from_secs(15),
        Duration::hours(24),
        fixed_now,
    )
    .unwrap()
    .to_dict();
    assert_eq!(eight_bit_actual["video"]["codec"], "av1");
    assert_eq!(eight_bit_actual["video"]["bit_depth"], 8);

    let subtitles = dir.path().join("synthetic-en.srt");
    std::fs::write(
        &subtitles,
        "1\n00:00:00,000 --> 00:00:00,500\nSynthetic subtitle fixture\n",
    )
    .unwrap();
    let avc = dir.path().join("synthetic-avc-aac.mkv");
    let status = std::process::Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=64x36:rate=2:duration=1",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=1",
            "-i",
        ])
        .arg(&subtitles)
        .args([
            "-map",
            "0:v:0",
            "-map",
            "1:a:0",
            "-map",
            "2:s:0",
            "-shortest",
            "-c:v",
            "libx264",
            "-threads",
            "1",
            "-preset",
            "ultrafast",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-metadata:s:a:0",
            "language=eng",
            "-c:s",
            "srt",
            "-metadata:s:s:0",
            "language=eng",
            "-disposition:s:0",
            "forced",
            "-y",
        ])
        .arg(&avc)
        .status()
        .expect("ffmpeg installed");
    assert!(
        status.success(),
        "FFmpeg generated the M0 AVC/AAC/subtitle sample"
    );
    let mut avc_actual = probe_local_file(
        &avc,
        None,
        StdDuration::from_secs(15),
        Duration::hours(24),
        fixed_now,
    )
    .unwrap()
    .to_dict();
    avc_actual["source_revision"] = "<source-revision>".into();
    assert_eq!(avc_actual, m0["sample"]["avc_aac_presentation"]);
}
