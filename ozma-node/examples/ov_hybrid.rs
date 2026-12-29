// SPDX-License-Identifier: AGPL-3.0-only
//! Read the local hybrid benchmark's JSON and apply receiver budgets.
use ozma_video::hybrid::{Limits, Measurement};
use serde::Deserialize;

#[derive(Deserialize)]
struct Sample {
    mode: String,
    payload_bytes: u64,
    encode_ms: f64,
    decode_ms: f64,
    max_abs: u8,
}
#[derive(Deserialize)]
struct Region {
    region: String,
    candidates: Vec<Sample>,
}
#[derive(Deserialize)]
struct Report {
    max_abs_rgba: u8,
    regions: Vec<Region>,
}

fn main() -> anyhow::Result<()> {
    let report: Report = serde_json::from_reader(std::io::stdin().lock())?;
    for region in report.regions {
        let mut candidates = Vec::new();
        for s in &region.candidates {
            anyhow::ensure!(s.encode_ms >= 0.0 && s.decode_ms >= 0.0);
            candidates.push(Measurement {
                bytes: s.payload_bytes,
                encode_us: (s.encode_ms * 1000.).ceil() as u64,
                decode_us: (s.decode_ms * 1000.).ceil() as u64,
                max_error: s.max_abs,
                compatible: true,
                reference_confirmed: true,
            });
        }
        for max_error in [0, report.max_abs_rgba] {
            for latency_us in [16667, 1_000_000] {
                let limits = Limits {
                    max_error,
                    latency_us,
                    bytes: 65535,
                    link_bps: 100_000_000,
                };
                let winner = limits
                    .choose(&candidates)
                    .map(|i| &region.candidates[i].mode);
                println!(
                    "{}",
                    serde_json::json!({"region":region.region,"error":max_error,"deadline_us":latency_us,"winner":winner})
                );
            }
        }
    }
    Ok(())
}
