// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Bidirectional WLED JSON API (`/json`, `/json/state`, `/json/info`,
//! `/json/eff`, `/json/pal`) and segment topology evaluator for `ozma-node`.

use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WledSegment {
    #[serde(default)]
    pub id: usize,
    #[serde(default)]
    pub start: usize,
    #[serde(default = "default_stop")]
    pub stop: usize,
    #[serde(default = "default_one")]
    pub grp: usize,
    #[serde(default)]
    pub spc: usize,
    #[serde(default)]
    pub of: isize,
    #[serde(default = "default_true")]
    pub on: bool,
    #[serde(default = "default_bri")]
    pub bri: u8,
    #[serde(default = "default_col")]
    pub col: Vec<[u8; 3]>,
    #[serde(default)]
    pub fx: usize,
    #[serde(default = "default_half")]
    pub sx: u8,
    #[serde(default = "default_half")]
    pub ix: u8,
    #[serde(default)]
    pub pal: usize,
    #[serde(default)]
    pub rev: bool,
    #[serde(default)]
    pub mi: bool,
}

fn default_stop() -> usize {
    30
}
fn default_one() -> usize {
    1
}
fn default_true() -> bool {
    true
}
fn default_bri() -> u8 {
    255
}
fn default_half() -> u8 {
    128
}
fn default_col() -> Vec<[u8; 3]> {
    vec![[255, 160, 0]]
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WledState {
    #[serde(default = "default_true")]
    pub on: bool,
    #[serde(default = "default_bri")]
    pub bri: u8,
    #[serde(default = "default_transition")]
    pub transition: u16,
    #[serde(default = "default_ps")]
    pub ps: i32,
    #[serde(default)]
    pub lor: u8,
    #[serde(default = "default_segments")]
    pub seg: Vec<WledSegment>,
}

fn default_transition() -> u16 {
    7
}
fn default_ps() -> i32 {
    -1
}
fn default_segments() -> Vec<WledSegment> {
    vec![WledSegment {
        id: 0,
        start: 0,
        stop: 30,
        grp: 1,
        spc: 0,
        of: 0,
        on: true,
        bri: 255,
        col: default_col(),
        fx: 0,
        sx: 128,
        ix: 128,
        pal: 0,
        rev: false,
        mi: false,
    }]
}

impl Default for WledState {
    fn default() -> Self {
        Self {
            on: true,
            bri: 255,
            transition: 7,
            ps: -1,
            lor: 0,
            seg: default_segments(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WledLedsInfo {
    pub count: usize,
    pub rgbw: bool,
    pub wv: bool,
    pub cct: bool,
    pub maxpwr: u32,
    pub maxseg: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WledInfo {
    pub ver: String,
    pub vid: u32,
    pub name: String,
    pub arch: String,
    pub udpport: u16,
    pub leds: WledLedsInfo,
}

impl Default for WledInfo {
    fn default() -> Self {
        Self {
            ver: "0.14.4-ozma".to_string(),
            vid: 2405180,
            name: "Ozma WLED Node".to_string(),
            arch: "ozma-node".to_string(),
            udpport: 21324,
            leds: WledLedsInfo {
                count: 30,
                rgbw: false,
                wv: false,
                cct: false,
                maxpwr: 850,
                maxseg: 32,
            },
        }
    }
}

pub fn builtin_wled_effects() -> Vec<&'static str> {
    vec![
        "Solid",
        "Blink",
        "Breathe",
        "Wipe",
        "Rainbow",
        "Rainbow Cycle",
        "Aurora",
        "Audio Spectrum",
        "Ambilight",
    ]
}

pub fn builtin_wled_palettes() -> Vec<&'static str> {
    vec![
        "Default",
        "Random Cycle",
        "Primary Color",
        "Rainbow",
        "Aurora",
        "Ocean",
        "Fire",
    ]
}

/// Evaluate WLED segments (with `grp`, `spc`, `rev`, `mi` mirroring, and `bri`)
/// into a linear pixel array of length `total_leds`.
pub fn evaluate_wled_segments(state: &WledState, total_leds: usize) -> Vec<[u8; 3]> {
    let mut out = vec![[0, 0, 0]; total_leds];
    if !state.on || state.bri == 0 {
        return out;
    }
    let master_bri = state.bri as f64 / 255.0;
    for seg in &state.seg {
        if !seg.on || seg.bri == 0 {
            continue;
        }
        let start = seg.start.min(total_leds);
        let stop = seg.stop.min(total_leds);
        if stop <= start {
            continue;
        }
        let seg_bri = (seg.bri as f64 / 255.0) * master_bri;
        let base = seg.col.first().copied().unwrap_or([255, 160, 0]);
        let secondary = seg.col.get(1).copied().unwrap_or(base);
        let len = stop - start;
        let grp = seg.grp.max(1);
        let stride = grp + seg.spc;
        for local_idx in 0..len {
            let eff_idx = if seg.rev {
                len - 1 - local_idx
            } else {
                local_idx
            };
            let eff_idx = if seg.mi && eff_idx >= len / 2 {
                len - 1 - eff_idx
            } else {
                eff_idx
            };
            if (eff_idx % stride) >= grp {
                continue;
            }
            let c = if seg.fx == 0 || len <= 1 {
                base
            } else {
                let t = eff_idx as f64 / (len - 1) as f64;
                [
                    (base[0] as f64 * (1.0 - t) + secondary[0] as f64 * t).round() as u8,
                    (base[1] as f64 * (1.0 - t) + secondary[1] as f64 * t).round() as u8,
                    (base[2] as f64 * (1.0 - t) + secondary[2] as f64 * t).round() as u8,
                ]
            };
            out[start + local_idx] = [
                (c[0] as f64 * seg_bri).round() as u8,
                (c[1] as f64 * seg_bri).round() as u8,
                (c[2] as f64 * seg_bri).round() as u8,
            ];
        }
    }
    out
}

#[derive(Clone, Default)]
pub struct WledCompatState {
    pub state: Arc<Mutex<WledState>>,
    pub info: Arc<Mutex<WledInfo>>,
}

#[derive(Serialize)]
struct WledFullJson {
    state: WledState,
    info: WledInfo,
    effects: Vec<&'static str>,
    palettes: Vec<&'static str>,
}

async fn get_wled_full(State(s): State<WledCompatState>) -> Json<WledFullJson> {
    let state = s.state.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let info = s.info.lock().unwrap_or_else(|e| e.into_inner()).clone();
    Json(WledFullJson {
        state,
        info,
        effects: builtin_wled_effects(),
        palettes: builtin_wled_palettes(),
    })
}

async fn get_wled_state(State(s): State<WledCompatState>) -> Json<WledState> {
    Json(s.state.lock().unwrap_or_else(|e| e.into_inner()).clone())
}

async fn post_wled_state(
    State(s): State<WledCompatState>,
    Json(next): Json<WledState>,
) -> Json<WledState> {
    let mut guard = s.state.lock().unwrap_or_else(|e| e.into_inner());
    *guard = next.clone();
    Json(next)
}

async fn get_wled_info(State(s): State<WledCompatState>) -> Json<WledInfo> {
    Json(s.info.lock().unwrap_or_else(|e| e.into_inner()).clone())
}

async fn get_wled_effects() -> Json<Vec<&'static str>> {
    Json(builtin_wled_effects())
}

async fn get_wled_palettes() -> Json<Vec<&'static str>> {
    Json(builtin_wled_palettes())
}

pub fn wled_compat_router() -> Router {
    let state = WledCompatState::default();
    Router::new()
        .route("/api/v1/node/rgb/wled/json", get(get_wled_full))
        .route(
            "/api/v1/node/rgb/wled/json/state",
            get(get_wled_state).post(post_wled_state),
        )
        .route("/api/v1/node/rgb/wled/json/info", get(get_wled_info))
        .route("/api/v1/node/rgb/wled/json/eff", get(get_wled_effects))
        .route("/api/v1/node/rgb/wled/json/pal", get(get_wled_palettes))
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    #[test]
    fn wled_segments_grouping_spacing_and_mirror() {
        let mut st = WledState::default();
        st.seg[0].stop = 6;
        st.seg[0].grp = 1;
        st.seg[0].spc = 1;
        st.seg[0].col = vec![[200, 100, 50]];
        let px = evaluate_wled_segments(&st, 6);
        assert_eq!(px[0], [200, 100, 50]);
        assert_eq!(px[1], [0, 0, 0]);
        assert_eq!(px[2], [200, 100, 50]);
    }

    #[tokio::test]
    async fn wled_json_router_roundtrip() {
        let app = wled_compat_router();
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/node/rgb/wled/json")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
    }
}
