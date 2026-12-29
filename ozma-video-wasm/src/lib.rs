// SPDX-License-Identifier: AGPL-3.0-only
//! Bidirectional video framing for one authorized track and publication epoch.
#![forbid(unsafe_code)]
#[allow(dead_code)]
#[path = "../../ozma-video/src/progressive.rs"]
mod progressive;
pub mod reconstruct;
pub mod temporal;
// The shared native codec's test benchmark compares against the tiled encoder.
#[cfg(test)]
#[path = "../../ozma-video/src/live.rs"]
mod live;
#[cfg(test)]
#[path = "../../ozma-video/src/tiles.rs"]
mod tiles;
use ozma_client_core::{VideoAssembler, VideoFrame};
use ozma_protocol::media::{VideoFragmentHeader, VIDEO_FRAGMENT_HEADER_LEN};
use wasm_bindgen::prelude::*;

/// One authenticated progressive picture. The caller binds the tolerance at
/// admission; omitting it requires exact reconstruction.
#[wasm_bindgen]
pub struct ProgressiveReceiver {
    decoder: Startup,
    authority: progressive::Authority,
}

enum Startup {
    Plan(progressive::Decoder),
    Stream(progressive::StreamDecoder),
}

#[wasm_bindgen]
impl ProgressiveReceiver {
    #[wasm_bindgen(constructor)]
    pub fn new(manifest: &[u8], budget: u32, tolerance: Option<u8>) -> Result<Self, String> {
        let decoder = match manifest.len() {
            progressive::STREAM_HEADER_BYTES => {
                progressive::StreamDecoder::new(manifest.try_into().unwrap(), budget as usize)
                    .map(Startup::Stream)
            }
            progressive::MANIFEST_BYTES => {
                progressive::Decoder::new(manifest.try_into().unwrap(), budget as usize)
                    .map(Startup::Plan)
            }
            _ => return Err("manifest size".into()),
        }
        .map_err(|e| format!("{e:?}"))?;
        let authority = match tolerance {
            Some(max_abs_error) => progressive::Authority::Preview { max_abs_error },
            None => progressive::Authority::Exact,
        };
        Ok(Self { decoder, authority })
    }
    pub fn apply(&mut self, operation: &[u8]) -> Result<Option<Vec<u8>>, String> {
        let pixels = match &mut self.decoder {
            Startup::Plan(d) => d
                .apply(operation, operation.len())
                .map(|_| d.frame(self.authority)),
            Startup::Stream(d) => d
                .apply(operation, operation.len())
                .map(|_| d.frame(self.authority)),
        }
        .map_err(|e| format!("{e:?}"))?;
        Ok(pixels.map(<[u8]>::to_vec))
    }
}

const CHUNK: usize = 1100;
const MAX: usize = CHUNK * 4096;

#[wasm_bindgen]
pub struct Picture(VideoFrame);
#[wasm_bindgen]
impl Picture {
    #[wasm_bindgen(getter)]
    pub fn key(&self) -> bool {
        self.0.keyframe
    }
    #[wasm_bindgen(getter)]
    pub fn sequence(&self) -> u64 {
        self.0.sequence
    }
    pub fn take(self) -> Vec<u8> {
        self.0.data
    }
}

#[wasm_bindgen]
pub struct Track {
    id: u8,
    tx: u64,
    rx: VideoAssembler,
    last: Option<u64>,
    waiting: bool,
    missing: bool,
}

fn fragments(id: u8, seq: u64, key: bool, data: &[u8]) -> impl Iterator<Item = Vec<u8>> + '_ {
    let count = data.len().div_ceil(CHUNK) as u16;
    data.chunks(CHUNK).enumerate().map(move |(index, chunk)| {
        VideoFragmentHeader::new(key, id, seq, index as u16, count).encode_into(chunk)
    })
}

#[wasm_bindgen]
impl Track {
    #[wasm_bindgen(constructor)]
    pub fn new(id: u8) -> Self {
        Self {
            id,
            tx: 0,
            rx: VideoAssembler::new(MAX, 4),
            last: None,
            waiting: true,
            missing: false,
        }
    }
    pub fn packetize(&mut self, key: bool, data: &[u8]) -> Result<js_sys::Array, JsError> {
        if data.is_empty() || data.len() > MAX || (self.tx == 0 && !key) {
            return Err(JsError::new(
                "invalid picture size or missing initial keyframe",
            ));
        }
        let seq = self.tx;
        self.tx = seq
            .checked_add(1)
            .ok_or_else(|| JsError::new("publication epoch exhausted"))?;
        let out = js_sys::Array::new();
        for packet in fragments(self.id, seq, key, data) {
            out.push(&js_sys::Uint8Array::from(packet.as_slice()));
        }
        Ok(out)
    }
    pub fn receive(&mut self, data: &[u8]) -> Result<Option<Picture>, JsError> {
        self.ingest(data).map_err(JsError::new)
    }
    #[wasm_bindgen(getter)]
    pub fn waiting(&self) -> bool {
        self.waiting
    }
    #[wasm_bindgen(getter)]
    pub fn missing(&self) -> bool {
        self.missing
    }
    pub fn invalidate(&mut self) {
        self.waiting = true;
        self.rx = VideoAssembler::new(MAX, 4);
    }
}

impl Track {
    fn ingest(&mut self, data: &[u8]) -> Result<Option<Picture>, &'static str> {
        self.missing = false;
        let (h, payload) = VideoFragmentHeader::parse(data).ok_or("invalid Ozma fragment")?;
        if h.track_id != self.id
            || payload.is_empty()
            || data.len() > VIDEO_FRAGMENT_HEADER_LEN + CHUNK
        {
            return Err("wrong track or invalid payload");
        }
        if self.last.is_some_and(|seq| h.frame_sequence <= seq) {
            return Ok(None);
        }
        let frame = match self.rx.push(data) {
            Ok(Some(frame)) => frame,
            Ok(None) => return Ok(None),
            Err(_) => {
                self.invalidate();
                return Err("inconsistent fragments");
            }
        };
        if !frame.keyframe
            && (self.waiting || self.last.and_then(|n| n.checked_add(1)) != Some(frame.sequence))
        {
            self.waiting = true;
            self.missing = true;
            return Ok(None);
        }
        self.last = Some(frame.sequence);
        self.waiting = false;
        Ok(Some(Picture(frame)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reorder_loss_and_refresh() {
        let mut track = Track::new(3);
        let bytes = vec![5; 3001];
        let p = fragments(3, 0, true, &bytes).collect::<Vec<_>>();
        for i in [2, 0, 0] {
            assert!(track.ingest(&p[i]).unwrap().is_none());
        }
        assert_eq!(track.ingest(&p[1]).unwrap().unwrap().take(), bytes);
        let packet = |seq, key| VideoFragmentHeader::new(key, 3, seq, 0, 1).encode_into(&[4]);
        assert!(track.ingest(&packet(2, false)).unwrap().is_none());
        assert!(track.waiting());
        assert!(track.ingest(&packet(3, true)).unwrap().is_some());
        track.invalidate();
        assert!(track.ingest(&packet(3, true)).unwrap().is_none());
        assert!(track.ingest(&packet(4, false)).unwrap().is_none());
    }
    #[test]
    fn reject_cross_track_and_mixed_key_flags() {
        let mut t = Track::new(0);
        let p = |id, key, i| VideoFragmentHeader::new(key, id, 0, i, 2).encode_into(&[1]);
        assert!(t.ingest(&p(1, true, 0)).is_err());
        assert!(t.ingest(&p(0, true, 0)).unwrap().is_none());
        assert!(t.ingest(&p(0, false, 1)).is_err());
        assert!(t.waiting());
    }
}
