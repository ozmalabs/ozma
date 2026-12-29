// SPDX-License-Identifier: AGPL-3.0-only
//! Read the offline fixture's numeric CSV, grouped by scene.
use ozma_video::receiver::{Receiver, Representation::*, Sample};
use std::collections::BTreeMap;

fn main() {
    let input = std::fs::read_to_string(std::env::args().nth(1).expect("CSV path")).unwrap();
    let mut scenes = BTreeMap::new();
    for line in input.lines().skip(1) {
        let fields: Vec<_> = line.split(',').collect();
        let kind = match fields[1] {
            "baseline" => Baseline,
            "high" => High,
            "hevc" => Hevc,
            "av1" => Av1,
            "elv1" => Elv1,
            "elv1-g1" => Elv1Sequential,
            "delta" => Delta,
            _ => panic!("unknown representation"),
        };
        let times: Vec<u64> = fields[10..34].iter().map(|x| x.parse().unwrap()).collect();
        scenes
            .entry(fields[0])
            .or_insert_with(Vec::new)
            .push((kind, fields, times));
    }
    for (scene, rows) in scenes {
        let choices: Vec<_> = rows
            .iter()
            .map(|(kind, f, times)| Sample {
                kind: *kind,
                bytes: f[2].parse().unwrap(),
                restart_bytes: 0,
                rss_kib: f[5].parse().unwrap(),
                peak_error: f[6].parse().unwrap(),
                mse_millionths: (f[7].parse::<f64>().unwrap() * 1e6).round() as u64,
                ready_us: times,
            })
            .collect();
        let full = [Baseline, High, Hevc, Av1, Elv1, Elv1Sequential, Delta];
        let mut r = Receiver {
            supported: &full,
            frames: 24,
            max_error: 48,
            max_rss_kib: 100_000,
            max_bytes: 4_000_000,
            deadline_us: 100_000,
            period_us: 41_667,
            queue_frames: 3,
            weights: [1, 0, 0, 0],
        };
        let bandwidth = r.choose(&choices);
        r.weights = [1000, 2000, 10, 1];
        let balanced = r.choose(&choices);
        r.supported = &[Elv1Sequential, Delta];
        r.max_rss_kib = 8192;
        r.deadline_us = 16_667;
        let limited = r.choose(&choices);
        r.max_error = 0;
        let exact = r.choose(&choices);
        println!("{scene}: bytes={bandwidth:?} balanced={balanced:?} constrained={limited:?} constrained_exact={exact:?}");
    }
}
