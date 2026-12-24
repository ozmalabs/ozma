// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::{ExpectedAudio, ExpectedPresentation, ExpectedVideo};
use ozma_media_probe::{AudioFormat, VideoFormat};
use serde::{de::Error, Deserialize};
use serde_json::Value;

// In particular, never silently discard a subtitle_tracks key (even []).
#[derive(Deserialize)]
#[serde(tag = "media_type", rename_all = "lowercase", deny_unknown_fields)]
enum Target {
    Video { video: Box<VideoFormat> },
    Audio { audio: Box<AudioFormat> },
}

impl ExpectedPresentation {
    /// Project one Python routing `Format.to_dict()` onto the executor's
    /// required fields plus its separate container check. Target metadata
    /// (including evidence and audio stream index) never supplies observations.
    pub fn from_routing_format(value: Value) -> serde_json::Result<Self> {
        match serde_json::from_value(value)? {
            Target::Video { video } => {
                let v = *video;
                if v.schema_version != 3 {
                    return Err(serde_json::Error::custom("expected video schema 3"));
                }
                Ok(Self {
                    container: v.container,
                    audio: None,
                    video: Some(ExpectedVideo {
                        codec: v.codec,
                        bit_depth: v.bit_depth,
                        width: v.width,
                        height: v.height,
                        framerate: v.framerate,
                        profile: v.profile,
                        level: v.level,
                        pixel_format: v.pixel_format,
                        color_primaries: v.color_primaries,
                        transfer_characteristics: v.transfer_characteristics,
                        matrix_coefficients: v.matrix_coefficients,
                        color_range: v.color_range,
                        hdr: v.hdr,
                        hdr_format: v.hdr_format,
                        dolby_vision_profile: v.dolby_vision_profile,
                        mastering_display: v.mastering_display,
                        content_light: v.content_light,
                        chroma_subsampling: v.chroma_subsampling,
                    }),
                })
            }
            Target::Audio { audio } => {
                let a = *audio;
                if a.schema_version != 2 {
                    return Err(serde_json::Error::custom("expected audio schema 2"));
                }
                Ok(Self {
                    container: a.container,
                    video: None,
                    audio: Some(ExpectedAudio {
                        codec: a.codec,
                        channels: a.channels,
                        sample_rate: a.sample_rate,
                        bit_depth: a.bit_depth,
                        profile: a.profile,
                        channel_layout: a.channel_layout,
                    }),
                })
            }
        }
    }
}
