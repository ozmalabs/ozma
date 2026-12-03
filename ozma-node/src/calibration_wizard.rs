// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Calibration Configuration Set Emitter, Camera Auto-Setup Analyzer, and
//! Guided No-Camera Q&A Wizard ("can you see any green?", "what colours do you
//! see and where are they?").

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use crate::rgb_graph::ColorOrder;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChannelProbeBand {
    pub channel: usize,
    pub start: usize,
    pub count: usize,
    pub color: [u8; 3],
    pub color_name: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CalibrationProbeSet {
    pub probe_id: String,
    pub bands: Vec<ChannelProbeBand>,
    pub channel_pixels: BTreeMap<usize, Vec<[u8; 3]>>,
}

/// Generate a multi-channel, multi-length color-coded configuration set so a
/// camera or human can identify active channels, LED counts, and color order.
pub fn generate_calibration_probe(channels: usize, max_len: usize) -> CalibrationProbeSet {
    let palette = [
        ([255, 0, 0], "red"),
        ([0, 255, 0], "green"),
        ([0, 0, 255], "blue"),
        ([255, 255, 0], "yellow"),
    ];
    let boundaries = [0usize, 30, 60, 120, max_len.max(120)];
    let mut bands = Vec::new();
    let mut channel_pixels = BTreeMap::new();

    for ch in 0..channels.max(1) {
        let mut pixels = vec![[0, 0, 0]; max_len.max(1)];
        for (b_idx, win) in boundaries.windows(2).enumerate() {
            if win[0] >= max_len {
                break;
            }
            let stop = win[1].min(max_len);
            let (col, cname) = palette[(ch + b_idx) % palette.len()];
            bands.push(ChannelProbeBand {
                channel: ch,
                start: win[0],
                count: stop - win[0],
                color: col,
                color_name: cname.to_string(),
            });
            for px in &mut pixels[win[0]..stop] {
                *px = col;
            }
        }
        channel_pixels.insert(ch, pixels);
    }

    CalibrationProbeSet {
        probe_id: format!("probe-{channels}ch-{max_len}"),
        bands,
        channel_pixels,
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CameraProbeObservation {
    pub channel: usize,
    pub expected_rgb: [u8; 3],
    pub observed_rgb: [u8; 3],
    pub detected_centroids: Vec<[f64; 3]>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AutoCalibrationResult {
    pub detected_channels: Vec<usize>,
    pub estimated_led_count: usize,
    pub color_order: ColorOrder,
    pub points_3d: Vec<[f64; 3]>,
}

/// Infer channel mapping, LED count, color order (`RGB`/`GRB`/`BGR`), and 3D
/// spatial coordinates from camera observations of calibration probes.
pub fn analyze_camera_calibration_frames(
    observations: &[CameraProbeObservation],
) -> AutoCalibrationResult {
    let mut detected_channels = Vec::new();
    let mut points_3d = Vec::new();
    let mut color_order = ColorOrder::Rgb;

    for obs in observations {
        if !obs.detected_centroids.is_empty() && !detected_channels.contains(&obs.channel) {
            detected_channels.push(obs.channel);
        }
        points_3d.extend(obs.detected_centroids.iter().copied());
        // If we sent pure red [255,0,0] and camera saw green [0,255,0], order is GRB.
        if obs.expected_rgb[0] > 200 && obs.expected_rgb[1] < 30 && obs.expected_rgb[2] < 30 {
            if obs.observed_rgb[1] > obs.observed_rgb[0]
                && obs.observed_rgb[1] > obs.observed_rgb[2]
            {
                color_order = ColorOrder::Grb;
            } else if obs.observed_rgb[2] > obs.observed_rgb[0]
                && obs.observed_rgb[2] > obs.observed_rgb[1]
            {
                color_order = ColorOrder::Bgr;
            }
        }
    }

    AutoCalibrationResult {
        detected_channels,
        estimated_led_count: points_3d.len(),
        color_order,
        points_3d,
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WizardStep {
    AskColorOrderGreen,
    AskVisibleZoneColors,
    Completed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuidedCalibrationSession {
    pub session_id: String,
    pub step: WizardStep,
    pub channel: usize,
    pub probe_length: usize,
    pub color_order: ColorOrder,
    pub estimated_led_count: usize,
    pub prompt: String,
}

impl GuidedCalibrationSession {
    pub fn start(session_id: String, channel: usize) -> Self {
        Self {
            session_id,
            step: WizardStep::AskColorOrderGreen,
            channel,
            probe_length: 60,
            color_order: ColorOrder::Rgb,
            estimated_led_count: 60,
            prompt: format!(
                "Sending pure Red on channel {channel} (60 LEDs). Can you see any green?"
            ),
        }
    }

    pub fn submit_answer(&mut self, answer: &str) {
        let norm = answer.trim().to_ascii_lowercase();
        match self.step {
            WizardStep::AskColorOrderGreen => {
                if norm.starts_with('y') || norm.contains("green") {
                    self.color_order = ColorOrder::Grb;
                }
                self.step = WizardStep::AskVisibleZoneColors;
                self.prompt = format!(
                    "Sending banded probe on channel {} (0..30 Red, 30..60 Green, 60..120 Blue). What colours do you see and where are they?",
                    self.channel
                );
            }
            WizardStep::AskVisibleZoneColors => {
                if norm.contains("blue") {
                    self.estimated_led_count = 120;
                } else if norm.contains("green") {
                    self.estimated_led_count = 60;
                } else {
                    self.estimated_led_count = 30;
                }
                self.step = WizardStep::Completed;
                self.prompt = format!(
                    "Calibration complete: channel {}, {} LEDs, color_order={:?}.",
                    self.channel, self.estimated_led_count, self.color_order
                );
            }
            WizardStep::Completed => {}
        }
    }
}

#[derive(Clone, Default)]
pub struct CalibrationWizardState {
    pub sessions: Arc<Mutex<BTreeMap<String, GuidedCalibrationSession>>>,
}

#[derive(Deserialize)]
struct StartRequest {
    session_id: String,
    #[serde(default)]
    channel: usize,
}

#[derive(Deserialize)]
struct AnswerRequest {
    session_id: String,
    answer: String,
}

#[derive(Deserialize)]
struct CameraRequest {
    observations: Vec<CameraProbeObservation>,
}

async fn start_wizard(
    State(state): State<CalibrationWizardState>,
    Json(req): Json<StartRequest>,
) -> Json<GuidedCalibrationSession> {
    let session = GuidedCalibrationSession::start(req.session_id.clone(), req.channel);
    let mut guard = state.sessions.lock().unwrap_or_else(|e| e.into_inner());
    guard.insert(req.session_id, session.clone());
    Json(session)
}

async fn answer_wizard(
    State(state): State<CalibrationWizardState>,
    Json(req): Json<AnswerRequest>,
) -> Json<GuidedCalibrationSession> {
    let mut guard = state.sessions.lock().unwrap_or_else(|e| e.into_inner());
    let session = guard
        .entry(req.session_id.clone())
        .or_insert_with(|| GuidedCalibrationSession::start(req.session_id, 0));
    session.submit_answer(&req.answer);
    Json(session.clone())
}

async fn camera_calibrate(Json(req): Json<CameraRequest>) -> Json<AutoCalibrationResult> {
    Json(analyze_camera_calibration_frames(&req.observations))
}

pub fn calibration_wizard_router() -> Router {
    let state = CalibrationWizardState::default();
    Router::new()
        .route(
            "/api/v1/node/display-drivers/calibrate/start",
            post(start_wizard),
        )
        .route(
            "/api/v1/node/display-drivers/calibrate/answer",
            post(answer_wizard),
        )
        .route(
            "/api/v1/node/display-drivers/calibrate/camera",
            post(camera_calibrate),
        )
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calibration_probe_camera_and_guided_wizard() {
        let probe = generate_calibration_probe(2, 120);
        assert_eq!(probe.channel_pixels.len(), 2);
        assert_eq!(probe.channel_pixels[&0][0], [255, 0, 0]);
        assert_eq!(probe.channel_pixels[&0][35], [0, 255, 0]);
        assert_eq!(probe.channel_pixels[&0][80], [0, 0, 255]);

        let cam = analyze_camera_calibration_frames(&[CameraProbeObservation {
            channel: 0,
            expected_rgb: [255, 0, 0],
            observed_rgb: [0, 255, 0],
            detected_centroids: vec![[10.0, 20.0, 0.0], [20.0, 20.0, 0.0]],
        }]);
        assert_eq!(cam.color_order, ColorOrder::Grb);
        assert_eq!(cam.estimated_led_count, 2);

        let mut wiz = GuidedCalibrationSession::start("s1".into(), 0);
        assert!(wiz.prompt.contains("Can you see any green?"));
        wiz.submit_answer("yes");
        assert_eq!(wiz.color_order, ColorOrder::Grb);
        assert!(wiz.prompt.contains("What colours do you see"));
        wiz.submit_answer("red, green, and blue at the end");
        assert_eq!(wiz.step, WizardStep::Completed);
        assert_eq!(wiz.estimated_led_count, 120);
    }
}
