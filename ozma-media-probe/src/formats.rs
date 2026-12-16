// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ProbeError {
    #[error("Subprocess could not be started.")]
    Spawn(#[source] std::io::Error),
    #[error("Subprocess exceeded its time limit.")]
    Timeout,
    #[error("Subprocess response exceeded the size limit.")]
    OutputLimit,
    #[error("ffprobe could not inspect the media source.")]
    NonzeroExit,
    #[error("Media source is not accessible.")]
    SourceUnavailable,
    #[error("Media source is not a regular file.")]
    NotRegularFile,
    #[error("ffprobe returned invalid JSON.")]
    InvalidJson(#[source] serde_json::Error),
    #[error("ffprobe response must be a JSON object.")]
    InvalidDocument,
    #[error("ffprobe response has no stream list")]
    MissingStreams,
    #[error("Media source changed during probing; probe it again for a stable revision.")]
    SourceChanged,
    #[error("Probe timeout and evidence lifetime must be positive.")]
    InvalidDuration,
    #[error("Probe observation time must include a timezone.")]
    InvalidObservationTime,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EvidenceBasis {
    Declared,
    Probed,
    Measured,
    Inferred,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EvidenceFreshness {
    Unknown,
    Fresh,
    Stale,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PropertyEvidence {
    pub basis: EvidenceBasis,
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}

impl PropertyEvidence {
    pub fn new(
        basis: EvidenceBasis,
        source: impl Into<String>,
        confidence: Option<f64>,
        observed_at: Option<String>,
        expires_at: Option<String>,
    ) -> Result<Self, String> {
        let value = Self {
            basis,
            source: source.into(),
            confidence,
            observed_at,
            expires_at,
        };
        value.validate()?;
        Ok(value)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.source.trim().is_empty() {
            return Err("Evidence source cannot be empty.".into());
        }
        if self.confidence.is_some_and(|v| !(0.0..=1.0).contains(&v)) {
            return Err("Evidence confidence must be between 0 and 1.".into());
        }
        let observed = self.observed_at.as_deref().map(parse_time).transpose()?;
        let expires = self.expires_at.as_deref().map(parse_time).transpose()?;
        if observed.zip(expires).is_some_and(|(a, b)| b <= a) {
            return Err("Evidence expiry must be later than its observation.".into());
        }
        Ok(())
    }

    pub fn freshness(&self, at: DateTime<Utc>) -> Result<EvidenceFreshness, String> {
        let Some(observed) = self.observed_at.as_deref().map(parse_time).transpose()? else {
            return Ok(EvidenceFreshness::Unknown);
        };
        if at < observed {
            return Ok(EvidenceFreshness::Unknown);
        }
        if let Some(expires) = self.expires_at.as_deref().map(parse_time).transpose()? {
            if at >= expires {
                return Ok(EvidenceFreshness::Stale);
            }
        }
        Ok(EvidenceFreshness::Fresh)
    }

    pub fn to_dict(&self) -> Value {
        serde_json::to_value(self).expect("property evidence is serializable")
    }
}

fn parse_time(s: &str) -> Result<DateTime<Utc>, String> {
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .map_err(|_| "Evidence timestamps must be valid timezone-aware ISO 8601 values.".into())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VideoFormat {
    pub codec: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
    pub width: u32,
    pub height: u32,
    pub framerate: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color_space: Option<String>,
    pub bit_depth: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hdr: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chroma_subsampling: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bitrate_bps: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keyframe_interval: Option<u64>,
    pub lossy: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pixel_format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color_primaries: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transfer_characteristics: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matrix_coefficients: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color_range: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hdr_format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dolby_vision_profile: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dolby_vision_level: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dolby_vision_compatibility_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dolby_vision_rpu_present: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dolby_vision_base_layer_present: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dolby_vision_enhancement_layer_present: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mastering_display: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_light: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interlaced: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frame_rate_mode: Option<String>,
    pub schema_version: u32,
    #[serde(default)]
    pub evidence: BTreeMap<String, PropertyEvidence>,
}

impl VideoFormat {
    pub fn bandwidth_bps(&self) -> u64 {
        self.bitrate_bps.unwrap_or_else(|| {
            (self.width as f64 * self.height as f64 * self.bit_depth as f64 * 3.0 * self.framerate)
                .max(0.0) as u64
        })
    }
    pub fn to_dict(&self) -> Value {
        let mut v = serde_json::to_value(self).unwrap();
        if self.evidence.is_empty() {
            v.as_object_mut().unwrap().remove("evidence");
        }
        v
    }
}
impl Default for VideoFormat {
    fn default() -> Self {
        Self {
            codec: "raw".into(),
            container: None,
            width: 0,
            height: 0,
            framerate: 0.0,
            color_space: None,
            bit_depth: 8,
            hdr: None,
            chroma_subsampling: None,
            bitrate_bps: None,
            profile: None,
            level: None,
            keyframe_interval: None,
            lossy: false,
            pixel_format: None,
            color_primaries: None,
            transfer_characteristics: None,
            matrix_coefficients: None,
            color_range: None,
            hdr_format: None,
            dolby_vision_profile: None,
            dolby_vision_level: None,
            dolby_vision_compatibility_id: None,
            dolby_vision_rpu_present: None,
            dolby_vision_base_layer_present: None,
            dolby_vision_enhancement_layer_present: None,
            mastering_display: None,
            content_light: None,
            interlaced: None,
            frame_rate_mode: None,
            schema_version: 3,
            evidence: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AudioFormat {
    pub codec: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
    pub sample_rate: u32,
    pub channels: u32,
    pub bit_depth: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sample_format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bitrate_bps: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frame_size: Option<u64>,
    pub lossy: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel_layout: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub channel_map: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub loudness_lufs: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream_index: Option<u64>,
    pub schema_version: u32,
    #[serde(default)]
    pub evidence: BTreeMap<String, PropertyEvidence>,
}
impl AudioFormat {
    pub fn bandwidth_bps(&self) -> u64 {
        self.bitrate_bps
            .unwrap_or(self.sample_rate as u64 * self.channels as u64 * self.bit_depth as u64)
    }
    pub fn to_dict(&self) -> Value {
        let mut v = serde_json::to_value(self).unwrap();
        if self.evidence.is_empty() {
            v.as_object_mut().unwrap().remove("evidence");
        }
        v
    }
}
impl Default for AudioFormat {
    fn default() -> Self {
        Self {
            codec: "pcm".into(),
            container: None,
            sample_rate: 48000,
            channels: 2,
            bit_depth: 16,
            sample_format: None,
            bitrate_bps: None,
            frame_size: None,
            lossy: false,
            channel_layout: None,
            channel_map: vec![],
            profile: None,
            language: None,
            role: None,
            loudness_lufs: None,
            default: None,
            stream_index: None,
            schema_version: 2,
            evidence: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SubtitleFormat {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codec: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forced: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hearing_impaired: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requires_burn_in: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream_index: Option<u64>,
    pub schema_version: u32,
    #[serde(default)]
    pub evidence: BTreeMap<String, PropertyEvidence>,
}
impl SubtitleFormat {
    pub fn to_dict(&self) -> Value {
        let mut v = serde_json::to_value(self).unwrap();
        if self.evidence.is_empty() {
            v.as_object_mut().unwrap().remove("evidence");
        }
        v
    }
}
impl Default for SubtitleFormat {
    fn default() -> Self {
        Self {
            codec: None,
            kind: None,
            language: None,
            role: None,
            forced: None,
            hearing_impaired: None,
            default: None,
            requires_burn_in: None,
            stream_index: None,
            schema_version: 1,
            evidence: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MediaPresentationFormat {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video: Option<VideoFormat>,
    #[serde(default)]
    pub audio_tracks: Vec<AudioFormat>,
    #[serde(default)]
    pub subtitle_tracks: Vec<SubtitleFormat>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    pub schema_version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_revision: Option<String>,
    #[serde(default)]
    pub evidence: BTreeMap<String, PropertyEvidence>,
}
impl MediaPresentationFormat {
    pub fn to_dict(&self) -> Value {
        let mut map = Map::new();
        map.insert("schema_version".into(), self.schema_version.into());
        map.insert(
            "audio_tracks".into(),
            Value::Array(self.audio_tracks.iter().map(AudioFormat::to_dict).collect()),
        );
        map.insert(
            "subtitle_tracks".into(),
            Value::Array(
                self.subtitle_tracks
                    .iter()
                    .map(SubtitleFormat::to_dict)
                    .collect(),
            ),
        );
        if let Some(v) = &self.container {
            map.insert("container".into(), v.clone().into());
        }
        if let Some(v) = &self.video {
            map.insert("video".into(), v.to_dict());
        }
        if let Some(v) = self.duration_ms {
            map.insert("duration_ms".into(), v.into());
        }
        if let Some(v) = &self.source_revision {
            map.insert("source_revision".into(), v.clone().into());
        }
        if !self.evidence.is_empty() {
            map.insert(
                "evidence".into(),
                serde_json::to_value(&self.evidence).unwrap(),
            );
        }
        Value::Object(map)
    }
}
impl Default for MediaPresentationFormat {
    fn default() -> Self {
        Self {
            container: None,
            video: None,
            audio_tracks: vec![],
            subtitle_tracks: vec![],
            duration_ms: None,
            schema_version: 1,
            source_revision: None,
            evidence: BTreeMap::new(),
        }
    }
}

pub(crate) fn evidence_map(
    values: &Map<String, Value>,
    inferred: &[&str],
    observed: &str,
    expires: &str,
) -> BTreeMap<String, PropertyEvidence> {
    values
        .iter()
        .filter(|(_, v)| !v.is_null())
        .map(|(k, _)| {
            (
                k.clone(),
                PropertyEvidence {
                    basis: if inferred.contains(&k.as_str()) {
                        EvidenceBasis::Inferred
                    } else {
                        EvidenceBasis::Probed
                    },
                    source: "ffprobe".into(),
                    confidence: None,
                    observed_at: Some(observed.into()),
                    expires_at: Some(expires.into()),
                },
            )
        })
        .collect()
}

pub(crate) fn field_map(pairs: impl IntoIterator<Item = (String, Value)>) -> Map<String, Value> {
    pairs.into_iter().collect()
}
