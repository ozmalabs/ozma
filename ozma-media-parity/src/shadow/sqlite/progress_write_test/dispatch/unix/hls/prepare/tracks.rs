// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Global stream indices checked by the controller probe in source.py.
use super::*;

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) struct Selection {
    pub(super) audio: Option<u32>,
    pub(super) subtitle: Option<u32>,
}

impl Selection {
    pub(super) fn parse(options: &serde_json::Map<String, Value>) -> Option<Self> {
        let mut result = Self::default();
        for (key, value) in options {
            let index = if value.is_null() {
                None
            } else {
                Some(value.as_u64().filter(|i| *i <= 100_000)? as u32)
            };
            match key.as_str() {
                "audio_stream_index" => result.audio = index,
                "subtitle_stream_index" => result.subtitle = index,
                _ => return None,
            }
        }
        Some(result)
    }

    pub(super) fn unavailable(self) -> Option<&'static str> {
        if !matches!(self.audio(), 1 | 2) {
            Some("Selected audio track is unavailable")
        } else if !matches!(self.subtitle, None | Some(3)) {
            Some("Selected subtitle track is unavailable or unsupported")
        } else {
            None
        }
    }

    pub(super) fn audio(self) -> u32 {
        self.audio.unwrap_or(1)
    }
    pub(super) fn language(self) -> &'static str {
        if self.audio() == 1 {
            "eng"
        } else {
            "fra"
        }
    }

    pub(super) fn live(self, root: &Path, id: &str) -> bool {
        stores::read(&root.join("index/native.sqlite")).and_then(|db|db.query_row(
            "SELECT EXISTS(SELECT 1 FROM media_hls_sessions JOIN fixture_hls_pins USING(session_id)
             WHERE session_id=? AND principal_scope=? AND offer_id=?
             AND selected_audio=audio_stream_index AND selected_subtitle IS subtitle_stream_index
             AND audio_stream_index=? AND audio_language=? AND subtitle_stream_index IS ? AND subtitle_language IS ? AND subtitle_kind IS ?)",
            params![id,SCOPE,OFFER,self.audio(),self.language(),self.subtitle,self.subtitle.map(|_|"spa"),self.subtitle.map(|_|"text")],|r|r.get(0))).unwrap_or(false)
    }
}
