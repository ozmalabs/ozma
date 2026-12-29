// SPDX-License-Identifier: AGPL-3.0-only
//! Presentation and capture counters shared by the media loop, decoders,
//! canvas, WebCodecs encoders, and Web Audio.
//!
//! wasm32 is single-threaded, so plain `Cell`s are enough and avoid atomics on
//! the hot path.

use std::cell::Cell;
use std::rc::Rc;

use wasm_bindgen::{JsCast, JsValue};

// Ordered as in encodeMic. Each stage counts only packets reaching its end.
const MIC_STAGES: [&str; 7] = [
    "micCapture",            // first sample to completed PCM block
    "micPcmQueue",           // block ready to encoder Worker receipt
    "micEncode",             // Worker receipt to Opus output
    "micPacketQueue",        // Opus output to dispatch or queued expiry
    "micTransportAdmission", // dispatch to deadline check after writer.ready
    "micTransportWrite",     // admission to successful local write
    "micCaptureToComplete",  // first sample to successful local write
];

#[derive(Debug, Default)]
struct Stage {
    samples: Cell<u64>,
    total: Cell<f64>,
    max: Cell<f64>,
}

#[derive(Debug, Default)]
pub struct Stats {
    // Presentation (node -> browser).
    pub video_frames: Cell<u64>,
    pub video_dropped: Cell<u64>,
    pub video_errors: Cell<u64>,
    pub audio_frames: Cell<u64>,
    pub audio_dropped: Cell<u64>,
    pub audio_errors: Cell<u64>,
    pub bytes_in: Cell<u64>,
    pub width: Cell<u32>,
    pub height: Cell<u32>,

    // Uplink (browser -> node).
    pub camera_frames: Cell<u64>,
    pub camera_encoded: Cell<u64>,
    pub camera_sent: Cell<u64>,
    pub camera_bytes: Cell<u64>,
    pub camera_dropped: Cell<u64>,
    pub camera_audio_deferrals: Cell<u64>,
    pub camera_queue_high_water: Cell<u32>,
    pub camera_errors: Cell<u64>,
    pub camera_width: Cell<u32>,
    pub camera_height: Cell<u32>,
    pub mic_packets: Cell<u64>,
    pub mic_worker_packets: Cell<u64>,
    pub mic_direct_packets: Cell<u64>,
    pub mic_worklet_packets: Cell<u64>,
    pub mic_bytes: Cell<u64>,
    pub mic_errors: Cell<u64>,
    pub mic_send_errors: Cell<u64>,
    pub mic_queue_drops: Cell<u64>,
    pub mic_pcm_drops: Cell<u64>,
    pub mic_packet_drops: Cell<u64>,
    pub mic_deadline_drops: Cell<u64>,
    pub mic_send_drops: Cell<u64>,
    pub mic_worker_drops: Cell<u64>,
    pub mic_worker_errors: Cell<u64>,
    pub mic_encode_errors: Cell<u64>,
    pub mic_input_errors: Cell<u64>,
    pub mic_packet_high_water: Cell<u32>,
    pub mic_latency_samples: Cell<u64>,
    pub mic_latency_total_ms: Cell<f64>,
    pub mic_latency_max_ms: Cell<f64>,
    mic_stages: [Stage; MIC_STAGES.len()],
    pub mic_worklet_pressure: Cell<u64>,
    pub mic_worker_pressure: Cell<u64>,
    pub mic_pressure_max_ms: Cell<f64>,
    pub mic_encode_high_water: Cell<u32>,
    pub mic_send_high_water: Cell<u32>,
    pub mic_sending: Cell<u32>,
    pub audio_priority: Cell<bool>,
    pub camera_backoff_ticks: Cell<u32>,
    pub camera_skipped_ticks: Cell<u32>,

    // Timing observation. Both clocks are `performance.now()` seconds so a
    // drift can be reported without claiming lip-sync. `audio_clock` is the
    // scheduled playout end of the most recent decoded buffer; `video_presented`
    // is when the canvas last drew a frame.
    pub audio_level: Cell<f64>,
    pub audio_clock: Cell<f64>,
    pub video_presented: Cell<f64>,
}

impl Stats {
    pub fn new() -> Rc<Self> {
        Rc::new(Self::default())
    }

    pub fn add_bytes(&self, bytes: usize) {
        self.bytes_in
            .set(self.bytes_in.get().saturating_add(bytes as u64));
    }

    pub fn add_camera_bytes(&self, bytes: usize) {
        self.camera_bytes
            .set(self.camera_bytes.get().saturating_add(bytes as u64));
    }

    pub fn observe_mic_latency(&self, count: u32, total: f64, max: f64) {
        if count == 0 || !total.is_finite() || !max.is_finite() || max < 0.0 || total < max {
            return;
        }
        self.mic_latency_samples
            .set(self.mic_latency_samples.get().saturating_add(count.into()));
        self.mic_latency_total_ms
            .set(self.mic_latency_total_ms.get() + total);
        self.mic_latency_max_ms
            .set(self.mic_latency_max_ms.get().max(max));
    }

    pub fn observe_mic_stages(&self, value: JsValue) {
        let Some(batch) = value.dyn_ref::<js_sys::Float64Array>() else {
            return;
        };
        let mut values = [0.0; MIC_STAGES.len() * 3];
        if batch.length() as usize != values.len() {
            return;
        }
        batch.copy_to(&mut values);
        for (stage, triple) in self.mic_stages.iter().zip(values.as_chunks::<3>().0) {
            let (count, total, max) = (triple[0], triple[1], triple[2]);
            if count < 1.0
                || count.fract() != 0.0
                || !total.is_finite()
                || !max.is_finite()
                || max < 0.0
                || total < max
            {
                continue;
            }
            stage
                .samples
                .set(stage.samples.get().saturating_add(count as u64));
            stage.total.set(stage.total.get() + total);
            stage.max.set(stage.max.get().max(max));
        }
    }

    pub fn add_mic_bytes(&self, bytes: usize) {
        self.mic_bytes
            .set(self.mic_bytes.get().saturating_add(bytes as u64));
    }

    pub fn increment(cell: &Cell<u64>) {
        cell.set(cell.get().saturating_add(1));
    }

    pub fn to_js(&self) -> JsValue {
        let object = js_sys::Object::new();
        let set = |key: &str, value: JsValue| {
            let _ = js_sys::Reflect::set(&object, &JsValue::from_str(key), &value);
        };
        let number = |value: u64| JsValue::from_f64(value as f64);
        set("videoFrames", number(self.video_frames.get()));
        set("videoDropped", number(self.video_dropped.get()));
        set("videoErrors", number(self.video_errors.get()));
        set("audioFrames", number(self.audio_frames.get()));
        set("audioDropped", number(self.audio_dropped.get()));
        set("audioErrors", number(self.audio_errors.get()));
        set("width", JsValue::from_f64(self.width.get() as f64));
        set("height", JsValue::from_f64(self.height.get() as f64));
        set("bytesIn", number(self.bytes_in.get()));

        set("cameraFrames", number(self.camera_frames.get()));
        set("cameraEncoded", number(self.camera_encoded.get()));
        set("cameraSent", number(self.camera_sent.get()));
        set("cameraBytes", number(self.camera_bytes.get()));
        set("cameraDropped", number(self.camera_dropped.get()));
        set(
            "cameraAudioDeferrals",
            number(self.camera_audio_deferrals.get()),
        );
        set(
            "cameraQueueHighWater",
            self.camera_queue_high_water.get().into(),
        );
        set("cameraErrors", number(self.camera_errors.get()));
        set(
            "cameraWidth",
            JsValue::from_f64(self.camera_width.get() as f64),
        );
        set(
            "cameraHeight",
            JsValue::from_f64(self.camera_height.get() as f64),
        );
        set("micPackets", number(self.mic_packets.get()));
        set("micWorkerPackets", number(self.mic_worker_packets.get()));
        set("micDirectPackets", number(self.mic_direct_packets.get()));
        set("micWorkletPackets", number(self.mic_worklet_packets.get()));
        set("micBytes", number(self.mic_bytes.get()));
        set("micErrors", number(self.mic_errors.get()));
        set("micSendErrors", number(self.mic_send_errors.get()));
        set("micQueueDrops", number(self.mic_queue_drops.get()));
        set("micPcmDrops", number(self.mic_pcm_drops.get()));
        set("micPacketDrops", number(self.mic_packet_drops.get()));
        set("micDeadlineDrops", number(self.mic_deadline_drops.get()));
        set("micSendDrops", number(self.mic_send_drops.get()));
        set("micWorkerDrops", number(self.mic_worker_drops.get()));
        set("micWorkerErrors", number(self.mic_worker_errors.get()));
        set("micEncodeErrors", number(self.mic_encode_errors.get()));
        set("micInputErrors", number(self.mic_input_errors.get()));
        set(
            "micPacketHighWater",
            self.mic_packet_high_water.get().into(),
        );
        for (name, stage) in MIC_STAGES.iter().zip(&self.mic_stages) {
            let samples = stage.samples.get();
            set(&format!("{name}Samples"), number(samples));
            set(&format!("{name}TotalMs"), stage.total.get().into());
            set(&format!("{name}MaxMs"), stage.max.get().into());
            set(
                &format!("{name}MeanMs"),
                (stage.total.get() / samples.max(1) as f64).into(),
            );
        }
        // Legacy latency includes expired packets; isolated capture ends at admission.
        let samples = self.mic_latency_samples.get();
        set("micLatencySamples", number(samples));
        set("micLatencyTotalMs", self.mic_latency_total_ms.get().into());
        set("micLatencyMaxMs", self.mic_latency_max_ms.get().into());
        set(
            "micWorkletPressure",
            number(self.mic_worklet_pressure.get()),
        );
        set("micWorkerPressure", number(self.mic_worker_pressure.get()));
        set("micPressureMaxMs", self.mic_pressure_max_ms.get().into());
        set(
            "micLatencyMeanMs",
            (self.mic_latency_total_ms.get() / samples.max(1) as f64).into(),
        );
        set(
            "micEncodeHighWater",
            self.mic_encode_high_water.get().into(),
        );
        set("micSendHighWater", self.mic_send_high_water.get().into());

        let level = self.audio_level.get();
        set(
            "audioLevel",
            JsValue::from_f64(if level.is_finite() { level } else { 0.0 }),
        );

        let presented = self.video_presented.get();
        let clock = self.audio_clock.get();
        let drift_ms = if presented > 0.0 && clock > 0.0 {
            (presented - clock) * 1000.0
        } else {
            0.0
        };
        set(
            "avDriftMs",
            JsValue::from_f64(if drift_ms.is_finite() { drift_ms } else { 0.0 }),
        );

        object.into()
    }
}
