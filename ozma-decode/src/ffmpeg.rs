// SPDX-License-Identifier: AGPL-3.0-only
use crate::{
    DecodeError, DecodeMeta, DecodeStats, DecodedVideoFrame, I420Planes, VideoDecoder, VideoFormat,
};
use ozma_avc_ffi::Decoder;

/// Experimental native baseline AVC only. Requires in-band SPS/PPS and IDR
/// at start and after any decode error. No delayed pictures are admitted.
pub struct FfmpegAvc {
    decoder: Option<Decoder>,
    format: VideoFormat,
    stats: DecodeStats,
    ready: bool,
    headers: Vec<u8>,
    tag: i64,
}
impl FfmpegAvc {
    pub fn new() -> Result<Self, DecodeError> {
        Ok(Self {
            decoder: Some(Decoder::open().ok_or_else(|| DecodeError::unavailable("FFmpeg AVC"))?),
            format: VideoFormat::default(),
            stats: DecodeStats::new(),
            ready: false,
            headers: Vec::new(),
            tag: 0,
        })
    }
    fn submit(
        &mut self,
        bytes: &[u8],
        meta: DecodeMeta,
    ) -> Result<Option<DecodedVideoFrame>, DecodeError> {
        if bytes.len() > 8 * 1024 * 1024 - self.headers.len() {
            return Err(DecodeError::malformed("oversized AVC unit"));
        }
        let types = crate::h264::annex_b_nal_types(bytes)?;
        if !types.iter().any(|t| (1..=5).contains(t)) {
            self.headers.extend_from_slice(bytes);
            return Ok(None);
        }
        if !self.ready && !types.contains(&5) {
            return Err(DecodeError::malformed("AVC requires IDR"));
        }
        let mut pending = std::mem::take(&mut self.headers);
        let unit = if pending.is_empty() {
            bytes
        } else {
            pending.extend_from_slice(bytes);
            &pending
        };
        self.tag = self.tag.wrapping_add(1);
        let picture = self
            .decoder
            .as_mut()
            .unwrap()
            .decode(unit, self.tag)
            .ok_or_else(|| DecodeError::malformed("FFmpeg rejected low-delay AVC picture"))?;
        let [y, u, v] = picture.planes;
        let frame = DecodedVideoFrame::new(
            meta,
            picture.width,
            picture.height,
            I420Planes::new(y, u, v),
        )?;
        self.format.width = frame.width;
        self.format.height = frame.height;
        self.ready = true;
        self.stats.record_frame();
        Ok(Some(frame))
    }
}
#[async_trait::async_trait]
impl VideoDecoder for FfmpegAvc {
    fn id(&self) -> &str {
        "ffmpeg-avc-low-delay"
    }
    fn format(&self) -> VideoFormat {
        self.format
    }
    fn stats(&self) -> DecodeStats {
        self.stats
    }
    async fn decode(
        &mut self,
        bytes: &[u8],
        meta: DecodeMeta,
    ) -> Result<Option<DecodedVideoFrame>, DecodeError> {
        if self.decoder.is_none() {
            return Err(DecodeError::closed(self.id()));
        }
        let result = self.submit(bytes, meta);
        if result.is_err() {
            self.stats.record_error();
            self.ready = false;
            self.headers.clear();
            self.decoder = Decoder::open();
        }
        result
    }
    async fn flush(&mut self) -> Result<Vec<DecodedVideoFrame>, DecodeError> {
        if self.decoder.is_none() {
            return Err(DecodeError::closed(self.id()));
        }
        // ozma-play drains after header-only units. Keep SPS/PPS for the IDR.
        Ok(vec![])
    }
    async fn stop(&mut self) -> Result<(), DecodeError> {
        self.decoder = None;
        self.headers = Vec::new();
        Ok(())
    }
}
