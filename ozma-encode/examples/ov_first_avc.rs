// SPDX-License-Identifier: AGPL-3.0-only
//! Isolate first-picture preparation from actual OpenH264 plane consumption.
use openh264::{decoder::Decoder, encoder::*, formats::YUVSource, OpenH264API};
use serde_json::json;
use std::{cell::OnceCell, time::Instant};

const W: usize = 1920;
const H: usize = 1080;
struct Source {
    y: Vec<u8>,
    uv: Vec<u8>,
    first: OnceCell<Instant>,
}
impl YUVSource for Source {
    fn dimensions(&self) -> (usize, usize) {
        (W, H)
    }
    fn strides(&self) -> (usize, usize, usize) {
        (W, W / 2, W / 2)
    }
    fn y(&self) -> &[u8] {
        self.first.get_or_init(Instant::now);
        &self.y
    }
    fn u(&self) -> &[u8] {
        &self.uv
    }
    fn v(&self) -> &[u8] {
        &self.uv
    }
}

fn main() {
    let mut source = Source {
        y: vec![235; W * H],
        uv: vec![128; W * H / 4],
        first: OnceCell::new(),
    };
    let mut rows = Vec::new();
    for i in 0..100 {
        // Matched high-contrast windows with a moving stripe and fine strokes.
        for (p, v) in source.y.iter_mut().enumerate() {
            let (x, y) = (p % W, p / W);
            *v = if (i * 17..i * 17 + 96).contains(&x) {
                96
            } else if y % 96 < 3 || x % 320 < 3 || (y % 24 < 12 && x % 9 < 2 && x % 320 < 216) {
                20
            } else {
                235
            };
        }
        for variant in 0..3 {
            let mode = (variant + i) % 3;
            source.first.take();
            let config = EncoderConfig::new()
                .bitrate(BitRate::from_bps(2_000_000))
                .max_frame_rate(FrameRate::from_hz(30.0))
                .rate_control_mode(RateControlMode::Bitrate)
                .usage_type(UsageType::ScreenContentRealTime)
                .profile(Profile::Baseline)
                .sps_pps_strategy(SpsPpsStrategy::ConstantId)
                .skip_frames(true)
                .adaptive_quantization(false)
                .background_detection(false)
                .num_threads(1);
            let config = match mode {
                0 => config,
                1 => config.complexity(Complexity::Low),
                _ => config.max_slice_len(8192).num_threads(4),
            };
            let start = Instant::now();
            let mut encoder = Encoder::with_api_config(OpenH264API::from_source(), config).unwrap();
            let stream = encoder.encode(&source).unwrap();
            assert_eq!(stream.frame_type(), FrameType::IDR);
            let bytes = stream.to_vec();
            let end = Instant::now();
            let first = *source.first.get().unwrap();
            let mut decoder = Decoder::new().unwrap();
            let decoded = decoder
                .decode(&bytes)
                .unwrap()
                .expect("independent picture");
            assert_eq!(decoded.dimensions(), (W, H));
            let error: u64 = decoded
                .y()
                .chunks(decoded.strides().0)
                .take(H)
                .zip(source.y.chunks(W))
                .flat_map(|(a, b)| a.iter().zip(b))
                .map(|(&a, &b)| u64::from(a.abs_diff(b)).pow(2))
                .sum();
            let db = 10.0 * (255.0 * 255.0 * (W * H) as f64 / error.max(1) as f64).log10();
            let name = ["default", "low", "sliced4"][mode];
            rows.push(json!({"mode":name,"attempt":i,
                "setupUs":(first-start).as_micros(),"planesUs":(end-first).as_micros(),
                "totalUs":(end-start).as_micros(),"bytes":bytes.len(),"lumaDb":db}));
        }
    }
    println!("{}", serde_json::to_string_pretty(&rows).unwrap());
}
