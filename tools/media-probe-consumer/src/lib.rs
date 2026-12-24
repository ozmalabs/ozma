// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Provisional verification of observed properties. No conversion or capability inference.
use chrono::{DateTime, Utc};
use ozma_media_probe::{EvidenceFreshness, MediaPresentationFormat, PropertyEvidence};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;

mod routing;

/// Each supplied component is required. Omit a component to skip its check.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExpectedPresentation {
    pub video: Option<ExpectedVideo>,
    pub audio: Option<ExpectedAudio>,
    pub container: Option<String>,
}

/// Zero dimensions and non-positive frame rates leave those properties unconstrained.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExpectedVideo {
    pub codec: String,
    pub bit_depth: u32,
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    #[serde(default)]
    pub framerate: f64,
    pub profile: Option<String>,
    pub level: Option<i64>,
    pub pixel_format: Option<String>,
    pub color_primaries: Option<String>,
    pub transfer_characteristics: Option<String>,
    pub matrix_coefficients: Option<String>,
    pub color_range: Option<String>,
    pub hdr: Option<bool>,
    pub hdr_format: Option<String>,
    pub dolby_vision_profile: Option<i64>,
    pub mastering_display: Option<Value>,
    pub content_light: Option<Value>,
    pub chroma_subsampling: Option<String>,
}

/// Applies to the first audio track, regardless of default disposition.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExpectedAudio {
    pub codec: String,
    pub channels: u32,
    pub sample_rate: u32,
    /// Checked only for targets named `pcm` or `flac`.
    pub bit_depth: u32,
    pub profile: Option<String>,
    pub channel_layout: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    MissingTrack,
    Unknown,
    Expired,
    Mismatch,
}

#[derive(Debug, PartialEq, Eq)]
pub struct VerificationError {
    pub component: &'static str,
    pub property: &'static str,
    pub failure: Failure,
}

type Check = Result<(), VerificationError>;

struct Properties<'a> {
    component: &'static str,
    evidence: &'a BTreeMap<String, PropertyEvidence>,
    at: DateTime<Utc>,
}

impl Properties<'_> {
    fn check(&self, property: &'static str, matches: Option<bool>) -> Check {
        let freshness = self
            .evidence
            .get(property)
            .and_then(|e| e.freshness(self.at).ok());
        let failure = match (matches, freshness) {
            (None, _) => Failure::Unknown,
            (_, Some(EvidenceFreshness::Stale)) => Failure::Expired,
            (Some(true), Some(EvidenceFreshness::Fresh)) => return Ok(()),
            (Some(false), Some(EvidenceFreshness::Fresh)) => Failure::Mismatch,
            _ => Failure::Unknown,
        };
        Err(VerificationError {
            component: self.component,
            property,
            failure,
        })
    }
}

fn codec_matches(expected: &str, actual: &str) -> bool {
    fn canonical(codec: &str) -> &str {
        match codec {
            "h265" => "hevc",
            "ssa" => "ass",
            other => other,
        }
    }
    let actual = actual.to_ascii_lowercase();
    if expected.eq_ignore_ascii_case("pcm") {
        actual.starts_with("pcm_")
    } else {
        canonical(&expected.to_ascii_lowercase()) == canonical(&actual)
    }
}

// Keep evidence keys tied to the corresponding typed fields.
macro_rules! optional_properties {
    ($props:ident, $target:ident, $actual:ident, $($field:ident),+ $(,)?) => {
        $(if let Some(expected) = &$target.$field {
            $props.check(stringify!($field), $actual.$field.as_ref().map(|v| v == expected))?;
        })+
    };
}

impl ExpectedPresentation {
    /// Check all declared constraints at one instant, returning the first failure.
    pub fn verify(&self, observed: &MediaPresentationFormat, at: DateTime<Utc>) -> Check {
        let missing = |component| VerificationError {
            component,
            property: "track",
            failure: Failure::MissingTrack,
        };
        if let Some(target) = &self.video {
            let actual = observed.video.as_ref().ok_or_else(|| missing("video"))?;
            let props = Properties {
                component: "video",
                evidence: &actual.evidence,
                at,
            };
            props.check("codec", Some(codec_matches(&target.codec, &actual.codec)))?;
            props.check("bit_depth", Some(actual.bit_depth == target.bit_depth))?;
            if target.width > 0 {
                props.check("width", Some(actual.width == target.width))?;
            }
            if target.height > 0 {
                props.check("height", Some(actual.height == target.height))?;
            }
            optional_properties!(
                props,
                target,
                actual,
                profile,
                level,
                pixel_format,
                color_primaries,
                transfer_characteristics,
                matrix_coefficients,
                color_range,
                hdr,
                hdr_format,
                dolby_vision_profile,
                mastering_display,
                content_light,
                chroma_subsampling
            );
            if target.framerate > 0.0 {
                props.check(
                    "framerate",
                    Some((actual.framerate - target.framerate).abs() <= 0.05),
                )?;
            }
        }
        if let Some(target) = &self.audio {
            let actual = observed
                .audio_tracks
                .first()
                .ok_or_else(|| missing("audio"))?;
            let props = Properties {
                component: "audio",
                evidence: &actual.evidence,
                at,
            };
            props.check("codec", Some(codec_matches(&target.codec, &actual.codec)))?;
            props.check("channels", Some(actual.channels == target.channels))?;
            props.check(
                "sample_rate",
                Some(actual.sample_rate == target.sample_rate),
            )?;
            if matches!(target.codec.to_ascii_lowercase().as_str(), "pcm" | "flac") {
                props.check("bit_depth", Some(actual.bit_depth == target.bit_depth))?;
            }
            optional_properties!(props, target, actual, profile, channel_layout);
        }
        if let Some(container) = &self.container {
            let props = Properties {
                component: "presentation",
                evidence: &observed.evidence,
                at,
            };
            props.check(
                "container",
                observed.container.as_ref().map(|name| {
                    let name = name.to_ascii_lowercase();
                    match container.to_ascii_lowercase().as_str() {
                        "mp4" | "m4v" => name.contains("mp4") || name.contains("mov"),
                        "mkv" => name.contains("matroska"),
                        "ts" => name.contains("mpegts"),
                        other => name.contains(other),
                    }
                }),
            )?;
        }
        Ok(())
    }
}
