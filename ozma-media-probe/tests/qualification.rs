// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use chrono::{Duration, TimeZone, Utc};
use serde_json::{json, Value};
use std::{path::Path, process::Command, time::Duration as Timeout};

#[test]
fn media_library_record_names_public_rust_exports() {
    // Resolve every name as an external consumer, including generic functions.
    macro_rules! exports {
        ($($name:ident),+) => {{
            #[allow(unused_imports)]
            use ozma_media_probe::{$($name),+};
            [$(stringify!($name)),+]
        }};
    }
    let overrides: Value =
        serde_json::from_str(include_str!("../../capabilities/media/overrides.json")).unwrap();
    let record = overrides["libraries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|lib| lib["name"] == "ozma-media-probe")
        .unwrap();
    assert_eq!(
        record["api"],
        json!({
            "routing.probe": exports!(ProbeError, run_bounded_output, probe_av1_rfc6381_codec, probe_local_file),
            "routing.ffmpeg_provider": exports!(FfmpegDiscoveryError, FfmpegBuildInventory, discover_ffmpeg_build),
            "routing.formats": exports!(EvidenceBasis, EvidenceFreshness, PropertyEvidence, VideoFormat, AudioFormat, SubtitleFormat, MediaPresentationFormat),
            "gpu_order": exports!(uses_nvenc, ffmpeg_command_uses_nvenc, needs_pci_order, nvenc_child_environment)
        })
    );
}

fn reference(case: &str, dir: &Path) -> Value {
    let python = std::env::var_os("PYTHON").unwrap_or_else(|| "python3".into());
    let result = Command::new(python)
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap())
        .args(["-B", "-c", include_str!("reference.py"), case])
        .arg(dir)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    serde_json::from_slice(&result.stdout).unwrap()
}

#[test]
#[ignore = "requires checkout Python reference and local FFmpeg"]
fn full_inventory_matches_python() {
    let expected = reference("inventory", Path::new("."));
    let actual = ozma_media_probe::discover_ffmpeg_build(
        Some("ffmpeg"),
        Some("ffprobe"),
        Timeout::from_secs(10),
    )
    .unwrap()
    .to_dict();
    assert_eq!(actual, expected);
}

#[test]
#[ignore = "requires checkout Python reference, ffprobe and software FFmpeg encoders"]
fn avc_and_extra_tracks_match_python() {
    let dir = tempfile::tempdir().unwrap();
    for case in ["avc", "extra"] {
        let expected = reference(case, dir.path());
        let actual = ozma_media_probe::probe_local_file(
            dir.path().join(format!("{case}.mkv")),
            Some(Path::new("ffprobe")),
            Timeout::from_secs(10),
            Duration::hours(24),
            Some(Utc.with_ymd_and_hms(2026, 12, 15, 0, 0, 0).unwrap()),
        )
        .unwrap()
        .to_dict();
        assert_eq!(actual, expected, "{case}");
        assert_eq!(actual["video"]["codec"], "h264");
        assert_eq!(actual["audio_tracks"][0]["codec"], "aac");
        assert_eq!(actual["subtitle_tracks"][0]["forced"], true);
        if case == "extra" {
            assert_eq!(actual["audio_tracks"][1]["codec"], "flac");
            assert_eq!(actual["audio_tracks"][1]["default"], true);
            assert_eq!(actual["subtitle_tracks"][1]["language"], "fra");
            assert_eq!(actual["subtitle_tracks"][1]["hearing_impaired"], true);
        }
    }
}
