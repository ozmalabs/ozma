// SPDX-License-Identifier: AGPL-3.0-only
//! Local all-intra experiment. Requires GNU timeout and FFmpeg with libx264,
//! libx265 and libaom-av1. Each packet includes its own initialization data.
use anyhow::{ensure, Context, Result};
use ozma_video::incumbent::{Candidate, Controller, Limits, Measurement};
use serde_json::json;
use std::{
    io::{Read, Write},
    process::{Command, Stdio},
    time::Instant,
};

const W: usize = 128;
const H: usize = 96;
const SIZE: usize = W * H * 3;
const NAMES: [&str; 4] = ["AVC", "HEVC", "AV1", "raw"];
const FORMATS: [&str; 3] = ["h264", "hevc", "ivf"];
const RAW: usize = 3;

struct Worker(Option<std::process::Child>);
impl Worker {
    fn new() -> Result<Self> {
        let Some(python) = std::env::var_os("OV_PYAV") else {
            return Ok(Self(None));
        };
        let child = Command::new("timeout")
            .args(["-k", "1", "60"])
            .arg(python)
            .arg("-B")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../ozma-video/interop/regional/intra_worker.py"
            ))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        Ok(Self(Some(child)))
    }
    fn call(&mut self, op: u8, id: usize, data: &[u8]) -> Result<Vec<u8>> {
        let Some(child) = &mut self.0 else {
            return if op == 0 {
                encode(id, data)
            } else {
                decode(id, data)
            };
        };
        if id == RAW {
            return Ok(data.to_vec());
        }
        let input = child.stdin.as_mut().unwrap();
        input.write_all(&[op, id as u8])?;
        input.write_all(&(data.len() as u32).to_be_bytes())?;
        input.write_all(data)?;
        let output = child.stdout.as_mut().unwrap();
        let mut n = [0; 4];
        output.read_exact(&mut n)?;
        let length = u32::from_be_bytes(n) as usize;
        ensure!(length > 0 && length <= 1024 * 1024 && (op == 0 || length == SIZE));
        let mut result = vec![0; length];
        output.read_exact(&mut result)?;
        Ok(result)
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            drop(child.stdin.take());
            let _ = child.wait();
        }
    }
}
const LIMITS: Limits = Limits {
    max_error: 16,
    bytes: SIZE as u64,
    latency_us: 35_000_000,
    scratch_bytes: SIZE as u64 * 3,
    probe_every: 2,
    probe_headroom_us: 10_000_000,
};

fn picture(t: usize) -> Vec<u8> {
    let mut state = 17 + t as u32;
    (0..SIZE)
        .map(|i| {
            let (x, y, p) = (i % W, i / W % H, i / (W * H));
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            match t / 4 {
                0 => (36 + (x + y + 23 * p + t) / 2) as u8,
                1 => {
                    if ((x + t * 3) / 9 + y / 7 + p).is_multiple_of(2) {
                        32
                    } else {
                        218
                    }
                }
                2 => (state >> 24) as u8,
                _ => {
                    if (x + t * 2) % W < 42 && y < 70 {
                        65 + p as u8 * 50
                    } else {
                        128
                    }
                }
            }
        })
        .collect()
}

fn ffmpeg(args: &[&str], input: &[u8]) -> Result<Vec<u8>> {
    let mut child = Command::new("timeout")
        .args([
            "-k", "1", "3", "ffmpeg", "-v", "error", "-xerror", "-threads", "1",
        ])
        .args(args)
        .arg("pipe:1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().unwrap();
    std::thread::scope(|scope| {
        let writer = scope.spawn(move || stdin.write_all(input));
        let out = child.wait_with_output()?;
        ensure!(
            out.status.success() && !out.stdout.is_empty(),
            "ffmpeg {:?}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        writer.join().unwrap()?;
        Ok(out.stdout)
    })
}

fn encode(id: usize, src: &[u8]) -> Result<Vec<u8>> {
    let size = format!("{W}x{H}");
    let mut args = vec![
        "-f",
        "rawvideo",
        "-pix_fmt",
        "yuv444p",
        "-s",
        &size,
        "-i",
        "pipe:0",
        "-frames:v",
        "1",
        "-threads",
        "1",
        "-g",
        "1",
        "-crf",
        "18",
        "-c:v",
    ];
    match id {
        0 => args.extend(["libx264", "-preset", "veryfast"]),
        1 => args.extend([
            "libx265",
            "-preset",
            "veryfast",
            "-x265-params",
            "pools=none:frame-threads=1:log-level=error:info=0",
        ]),
        2 => args.extend([
            "libaom-av1",
            "-cpu-used",
            "8",
            "-b:v",
            "0",
            "-still-picture",
            "1",
        ]),
        RAW => return Ok(src.to_vec()),
        _ => unreachable!(),
    }
    args.extend(["-f", FORMATS[id]]);
    ffmpeg(&args, src)
}

fn decode(id: usize, packet: &[u8]) -> Result<Vec<u8>> {
    let pixels = if id == RAW {
        packet.to_vec()
    } else {
        ffmpeg(
            &[
                "-f",
                FORMATS[id],
                "-i",
                "pipe:0",
                "-threads",
                "1",
                "-pix_fmt",
                "yuv444p",
                "-f",
                "rawvideo",
            ],
            packet,
        )?
    };
    ensure!(pixels.len() == SIZE);
    Ok(pixels)
}

fn us(start: Instant) -> u64 {
    start.elapsed().as_micros() as u64
}

struct Trial {
    id: usize,
    packet: Vec<u8>,
    pixels: Vec<u8>,
    measured: Measurement,
    encode_us: u64,
    total_us: u64,
}
impl Trial {
    fn run(worker: &mut Worker, id: usize, src: &[u8]) -> Result<Self> {
        let start = Instant::now();
        let packet = worker.call(0, id, src)?;
        let encode_us = us(start);
        let decoding = Instant::now();
        let pixels = worker.call(1, id, &packet)?;
        let delivery_us = us(decoding);
        let max_error = src
            .iter()
            .zip(&pixels)
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap();
        let measured = Measurement {
            bytes: packet.len() as u64,
            max_error,
            delivery_us,
        };
        let total_us = us(start);
        ensure!(total_us <= candidate(id).trial_us);
        Ok(Self {
            id,
            packet,
            pixels,
            measured,
            encode_us,
            total_us,
        })
    }
    fn passes(&self) -> bool {
        self.measured.max_error <= LIMITS.max_error && self.measured.bytes <= LIMITS.bytes
    }
    fn report(&self) -> serde_json::Value {
        json!({"codec":NAMES[self.id],"bytes":self.measured.bytes,"max_error":self.measured.max_error,
            "passes":self.passes(),"encode_us":self.encode_us,"decode_us":self.measured.delivery_us,"trial_us":self.total_us})
    }
}

fn candidate(id: usize) -> Candidate {
    Candidate {
        id: id as u64,
        authorized: true,
        compatible: true,
        history_ready: true,
        trial_us: 10_000_000,
        scratch_bytes: SIZE as u64 * 3,
    }
}

#[derive(Default, serde::Serialize)]
struct Totals {
    bytes: u64,
    trials: usize,
    selection_us: u64,
    verify_us: u64,
    switches: usize,
    raw_frames: usize,
}

fn main() -> Result<()> {
    let mut worker = Worker::new()?;
    let mut baseline = Worker::new()?;
    let persistent = worker.0.is_some();
    let menu = [0, 1, 2].map(candidate);
    let mut ctl = Controller::default();
    let mut bounded = Totals::default();
    let mut exhaustive = Totals::default();
    let mut previous = [None; 2];
    let mut frames = Vec::new();
    for t in 0..16 {
        let src = picture(t);
        let mut trials = Vec::new();
        let mut failure = None;
        let start = Instant::now();
        let choice = ctl.choose(&menu, Some(candidate(RAW)), LIMITS, |c| {
            match Trial::run(&mut worker, c.id as usize, &src) {
                Ok(trial) => {
                    let m = trial.measured;
                    trials.push(trial);
                    Some(m)
                }
                Err(err) => {
                    failure = Some(err);
                    None
                }
            }
        });
        let bounded_us = us(start);
        if let Some(err) = failure {
            return Err(err);
        }
        let choice = choice.context("no bounded choice")?;
        let pick = trials.iter().find(|r| r.id as u64 == choice.id).unwrap();
        ensure!(pick.passes() && trials.len() <= 3);

        let start = Instant::now();
        let mut all = (0..RAW)
            .map(|id| Trial::run(&mut baseline, id, &src))
            .collect::<Result<Vec<_>>>()?;
        if !all.iter().any(Trial::passes) {
            all.push(Trial::run(&mut baseline, RAW, &src)?);
        }
        let best = all
            .iter()
            .filter(|r| r.passes())
            .min_by_key(|r| r.measured.bytes)
            .unwrap();
        let exhaustive_us = us(start);
        for r in &trials {
            if !persistent && r.id != RAW {
                ensure!(r.packet == all[r.id].packet, "non-repeatable encode");
            }
        }
        let mut results = Vec::new();
        for (index, (stats, selected, attempts, elapsed)) in [
            (&mut bounded, pick, &trials, bounded_us),
            (&mut exhaustive, best, &all, exhaustive_us),
        ]
        .into_iter()
        .enumerate()
        {
            let start = Instant::now();
            ensure!(worker.call(2, selected.id, &selected.packet)? == selected.pixels);
            let verify_us = us(start);
            let switched = previous[index]
                .replace(selected.id)
                .is_some_and(|old| old != selected.id);
            stats.switches += usize::from(switched);
            stats.bytes += selected.measured.bytes;
            stats.raw_frames += usize::from(selected.id == RAW);
            stats.trials += attempts.len();
            stats.selection_us += elapsed;
            stats.verify_us += verify_us;
            results.push(json!({"selected":NAMES[selected.id],"switched":switched,"selection_us":elapsed,"verified_us":verify_us,
                "trials":attempts.iter().map(Trial::report).collect::<Vec<_>>() }));
        }
        frames.push(json!({"frame":t,"bounded":results[0],"exhaustive":results[1]}));
    }
    ensure!(
        (persistent || bounded.switches > 0)
            && bounded.trials < exhaustive.trials
            && (persistent || bounded.bytes >= exhaustive.bytes)
    );
    // Exercise every directed codec transition independent of which wins on this host.
    let mut sequence = Vec::new();
    for (t, id) in [0, 1, 2, 0, 2, 1, 0].into_iter().enumerate() {
        let trial = Trial::run(&mut worker, id, &picture(t % 4))?;
        ensure!(trial.passes() && worker.call(2, id, &trial.packet)? == trial.pixels);
        sequence.push(trial.report());
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "method":if persistent {"Separate persistent PyAV all-intra contexts per policy; local pipe IPC; fresh independent verification"} else {"Independent FFmpeg processes per picture, including startup; payload bytes including headers; local decode only; scratch estimate excludes FFmpeg and retained trials"},
            "source":"128x96 YUV444p; four each gradient, checker, noise, moving rectangle",
            "crf":18,"max_sample_error":LIMITS.max_error,"byte_limit":LIMITS.bytes,"probe_every":LIMITS.probe_every,
            "bounded":bounded,"exhaustive":exhaustive,"extra_bytes":bounded.bytes as i64-exhaustive.bytes as i64,
            "verified_switch_sequence":sequence,"frames":frames
        }))?
    );
    Ok(())
}
