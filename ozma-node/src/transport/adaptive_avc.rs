// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Bounded opt-in CPU startup and one measured GPU promotion per shared encoder.
use async_trait::async_trait;
use ozma_decode::{DecodeMeta, H264Decoder};
use ozma_encode::{SelectedEncoder, VaapiH264Encoder};
use ozma_media::{EncodedFrame, Encoder, Frame, FrameFormat, MediaError};
use ozma_protocol::MediaFormat;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot, Semaphore};

/// Nonblocking local observations, without pixels or session identifiers.
#[derive(Debug)]
pub enum ProviderEvent {
    Probe(Vec<[u64; 7]>),
    Fault(u64),
    Published(u64),
    Output(u64, &'static str, bool, u64),
    Decision(&'static str, u64, u64),
}

// Bound simultaneous speculative and retained allocations per device in this
// process. Explicit providers are managed separately by their callers.
static SLOTS: [Semaphore; 2] = [Semaphore::const_new(1), Semaphore::const_new(1)];
impl super::SessionBackend {
    /// Qualification barrier after the last viewer leaves. Includes native
    /// device release, which can outlive the final encoded graph output.
    pub async fn wait_for_adaptive_release(&self) -> Result<(), ozma_protocol::ApiError> {
        if let Some((index, _)) = self.shared_avc.as_ref().and_then(|p| p.auto.as_ref()) {
            if let Some(slot) = SLOTS.get(*index as usize) {
                let _permit = tokio::time::timeout(Duration::from_secs(4), slot.acquire())
                    .await
                    .map_err(|_| {
                        ozma_protocol::ApiError::internal("GPU release deadline".to_owned())
                    })?
                    .map_err(|_| ozma_protocol::ApiError::internal("GPU slot closed".to_owned()))?;
            }
        }
        Ok(())
    }
}
struct Ready {
    gpu: SelectedEncoder,
    cost: u64,
    rows: Vec<[u64; 7]>,
}
fn micros(start: Instant) -> u64 {
    (start.elapsed().as_micros() as u64).max(1)
}
fn prefer(cpu: u64, gpu: u64) -> bool {
    gpu > 0 && gpu <= 12_000 && gpu.saturating_mul(10) < cpu.saturating_mul(9)
}

fn acceptable(rows: &[[u64; 7]]) -> bool {
    // 9 frames at 2 Mbps / 60 Hz, plus one frame of burst allowance.
    let bytes: u64 = rows.iter().map(|r| r[4]).sum();
    rows.len() == 9
        && bytes <= 41_667
        && rows[8][2] <= 16_667
        && rows
            .iter()
            .all(|r| r[6] <= r[5] + 1920 * 1080 && r[6] <= 4 * 1920 * 1080)
}

async fn sample(
    encoder: &mut SelectedEncoder,
    decoder: &mut H264Decoder,
    frame: Frame,
) -> Option<[u64; 3]> {
    let seq = frame.sequence();
    let start = Instant::now();
    if seq == 8 {
        encoder.request_keyframe().await.ok()?;
    }
    let unit = encoder.encode(frame).await.ok()?;
    let elapsed = micros(start);
    if unit.sequence() != seq || unit.is_keyframe() != matches!(seq, 0 | 8) {
        return None;
    }
    if unit.is_keyframe() {
        *decoder = H264Decoder::new().ok()?;
    }
    let picture = decoder
        .decode_low_delay(unit.data(), DecodeMeta::new(0, seq, unit.is_keyframe()))
        .await
        .ok()?;
    let x = seq as usize * 64;
    if (picture.width, picture.height) != (1920, 1080)
        || picture.yuv.y[x + 64] < 180
        || picture.yuv.y[1919] > 80
    {
        return None;
    }
    let mut sse = 0u64;
    for row in picture.yuv.y.as_chunks::<1920>().0 {
        for (i, &y) in row.iter().enumerate() {
            let target = if (x..x + 128).contains(&i) { 235 } else { 16 };
            sse += u64::from(y.abs_diff(target)).pow(2);
        }
    }
    Some([elapsed, unit.data().len() as u64, sse])
}

async fn prepare(index: u8, input: FrameFormat, format: MediaFormat) -> Option<Ready> {
    let permit = SLOTS.get(index as usize)?.try_acquire().ok()?;
    let mut cpu = ozma_encode::registry::AvcProvider::Software
        .build(input, format.clone())
        .ok()?;
    let mut gpu = SelectedEncoder::Nvenc(
        VaapiH264Encoder::resident_with_slot(index, input, format, Some(permit)).ok()?,
    );
    // All trial pictures are synthetic. No trial output enters the media graph.
    let mut cpu_decoder = H264Decoder::new().ok()?;
    let mut gpu_decoder = H264Decoder::new().ok()?;
    let mut rows = Vec::new();
    let mut costs = Vec::new();
    for seq in 0..9 {
        let mut raster = vec![0u8; 1920 * 1080 * 3];
        let x = seq as usize * 64;
        for row in raster.as_chunks_mut::<5760>().0 {
            row[3 * x..3 * (x + 128)].fill(255);
        }
        let frame = Frame::with_data(input, seq * 16667, seq, false, raster).ok()?;
        let a = sample(&mut cpu, &mut cpu_decoder, frame.clone()).await?;
        let b = sample(&mut gpu, &mut gpu_decoder, frame).await?;
        rows.push([seq, a[0], b[0], a[1], b[1], a[2], b[2]]);
        if (1..8).contains(&seq) {
            costs.push(b[0]);
        }
        tokio::time::sleep(Duration::from_millis(12)).await;
    }
    costs.sort_unstable();
    Some(Ready {
        gpu,
        cost: costs[3],
        rows,
    })
}

pub(super) struct Adaptive {
    cpu: SelectedEncoder,
    index: Option<u8>,
    pending: Option<oneshot::Receiver<Option<Ready>>>,
    ready: Option<Ready>,
    cpu_cost: Vec<u64>,
    events: mpsc::Sender<ProviderEvent>,
    force: bool,
    slow: u8,
    pub(super) fault: Option<u32>,
}
impl Adaptive {
    pub(super) fn new(
        cpu: SelectedEncoder,
        index: u8,
        events: mpsc::Sender<ProviderEvent>,
    ) -> Self {
        Self {
            cpu,
            index: Some(index),
            pending: None,
            ready: None,
            cpu_cost: Vec::new(),
            events,
            force: false,
            slow: 0,
            fault: None,
        }
    }
    fn trial(&mut self) {
        let Some(index) = self.index.take() else {
            return;
        };
        let (tx, rx) = oneshot::channel();
        self.pending = Some(rx);
        let input = self.input_format();
        let format = self.output_format();
        // Software encoding and full-frame error accumulation are synchronous.
        // Keep them off the executor that publishes live pictures. Include
        // blocking-pool queue time in the trial budget.
        let runtime = tokio::runtime::Handle::current();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        tokio::task::spawn_blocking(move || {
            runtime.block_on(async move {
                let mut tx = tx;
                tokio::select! {
                    biased;
                    _ = tx.closed() => {},
                    _ = tokio::time::sleep_until(deadline) => {},
                    result = prepare(index, input, format) => {
                        if tokio::time::Instant::now() < deadline {
                            let _ = tx.send(result);
                        }
                    }
                }
            });
        });
    }
    fn choose(&mut self) {
        if self.cpu_cost.len() < 15 {
            return;
        }
        let Some(rx) = &mut self.pending else { return };
        let result = match rx.try_recv() {
            Ok(v) => v,
            Err(oneshot::error::TryRecvError::Empty) => return,
            Err(_) => None,
        };
        self.pending = None;
        self.cpu_cost.sort_unstable();
        let mut cpu = self.cpu_cost[7];
        let gpu = result.as_ref().map_or(0, |r| r.cost);
        let mut eligible = false;
        if let Some(candidate) = &result {
            let mut paired: Vec<_> = candidate.rows[1..8].iter().map(|r| r[1]).collect();
            paired.sort_unstable();
            cpu = cpu.min(paired[3]);
            eligible = acceptable(&candidate.rows);
            let _ = self
                .events
                .try_send(ProviderEvent::Probe(candidate.rows.clone()));
        }
        let reason = if eligible && prefer(cpu, gpu) {
            self.ready = result;
            self.force = true;
            "promote"
        } else if gpu == 0 {
            "unavailable"
        } else if !eligible {
            "constraints"
        } else {
            "retain"
        };
        let _ = self
            .events
            .try_send(ProviderEvent::Decision(reason, cpu, gpu));
    }
}

#[async_trait]
impl Encoder for Adaptive {
    fn id(&self) -> &str {
        "adaptive-avc"
    }
    fn input_format(&self) -> FrameFormat {
        self.cpu.input_format()
    }
    fn output_format(&self) -> MediaFormat {
        self.cpu.output_format()
    }
    async fn request_keyframe(&mut self) -> Result<(), MediaError> {
        self.force = true;
        Ok(())
    }
    async fn encode(&mut self, frame: Frame) -> Result<EncodedFrame, MediaError> {
        self.choose();
        let start = Instant::now();
        if self.slow >= 3 && self.ready.take().is_some() {
            self.force = true;
            let _ = self.events.try_send(ProviderEvent::Decision("slow", 0, 0));
        }
        if let Some(r) = &mut self.ready {
            let attempt = async {
                if self.fault == Some(0) {
                    let _ = self.events.try_send(ProviderEvent::Fault(frame.sequence()));
                    return Err(MediaError::encode(
                        "adaptive-avc",
                        "injected provider failure",
                    ));
                }
                if self.force {
                    r.gpu.request_keyframe().await?;
                }
                r.gpu.encode(frame.clone()).await
            };
            if let Ok(Ok(unit)) = tokio::time::timeout(Duration::from_millis(25), attempt).await {
                if !self.force || unit.is_keyframe() {
                    self.force = false;
                    if let Some(left) = &mut self.fault {
                        *left -= 1;
                    }
                    let elapsed = micros(start);
                    self.slow = if elapsed > 16667 { self.slow + 1 } else { 0 };
                    let _ = self.events.try_send(ProviderEvent::Output(
                        unit.sequence(),
                        "gpu",
                        unit.is_keyframe(),
                        elapsed,
                    ));
                    return Ok(unit);
                }
            }
            self.ready = None;
            self.force = true;
            let _ = self
                .events
                .try_send(ProviderEvent::Decision("fallback", 0, 0));
        }
        if self.force {
            self.cpu.request_keyframe().await?;
        }
        let unit = self.cpu.encode(frame).await?;
        if self.force && !unit.is_keyframe() {
            return Err(MediaError::encode(self.id(), "missing CPU refresh"));
        }
        self.force = false;
        let elapsed = micros(start);
        if !unit.is_keyframe() && self.cpu_cost.len() < 15 {
            self.cpu_cost.push(elapsed);
        }
        let _ = self.events.try_send(ProviderEvent::Output(
            unit.sequence(),
            "cpu",
            unit.is_keyframe(),
            elapsed,
        ));
        self.trial();
        Ok(unit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compare_quality_and_cost_on_every_picture() {
        let mut rows = [[0, 6000, 3000, 600, 4166, 0, 0]; 9];
        assert!(acceptable(&rows));
        assert!(!acceptable(&rows[..8]));
        rows[8][2] = 16_668;
        assert!(!acceptable(&rows));
        rows[8][2] = 16_667;
        rows[0][4] += 4_173;
        assert!(acceptable(&rows));
        rows[0][4] += 1;
        assert!(!acceptable(&rows));
        rows[0][4] = 4166;
        rows[3][6] = 1920 * 1080 + 1;
        assert!(!acceptable(&rows));
        rows[3][5] = 1;
        assert!(acceptable(&rows));
        rows[3][5] = 4 * 1920 * 1080;
        rows[3][6] = rows[3][5] + 1;
        assert!(!acceptable(&rows));
    }

    #[tokio::test]
    async fn occupied_device_does_not_wait_or_probe() {
        let _slot = SLOTS[0].try_acquire().unwrap();
        assert!(prepare(
            0,
            FrameFormat::rgb24(1920, 1080),
            MediaFormat::new(ozma_protocol::Codec::H264, 1920, 1080, 60, 2000)
        )
        .await
        .is_none());
    }

    #[tokio::test]
    async fn rejected_gpu_frame_reencodes_same_input_as_cpu_key() {
        use ozma_encode::registry::AvcProvider;
        let format = FrameFormat::rgb24(64, 64);
        let cpu = AvcProvider::Software
            .build(
                format,
                MediaFormat::new(ozma_protocol::Codec::H264, 64, 64, 60, 2000),
            )
            .unwrap();
        let (tx, mut rx) = mpsc::channel(10);
        let mut encoder = Adaptive::new(cpu, 255, tx);
        let picture =
            |n| Frame::with_data(format, n * 16667, n, false, vec![80; 64 * 64 * 3]).unwrap();
        assert!(encoder.encode(picture(0)).await.unwrap().is_keyframe());
        // Wrong geometry forces a deterministic provider failure without hardware.
        encoder.ready = Some(Ready {
            gpu: AvcProvider::Software
                .build(
                    FrameFormat::rgb24(128, 64),
                    MediaFormat::new(ozma_protocol::Codec::H264, 128, 64, 60, 2000),
                )
                .unwrap(),
            cost: 1,
            rows: Vec::new(),
        });
        let output = encoder.encode(picture(1)).await.unwrap();
        assert!(output.is_keyframe());
        assert_eq!((output.sequence(), output.pts_micros()), (1, 16667));
        assert!(encoder.ready.is_none());
        assert!(matches!(
            rx.try_recv(),
            Ok(ProviderEvent::Output(0, "cpu", true, _))
        ));
        assert!(matches!(
            rx.try_recv(),
            Ok(ProviderEvent::Decision("fallback", _, _))
        ));
        assert!(matches!(
            rx.try_recv(),
            Ok(ProviderEvent::Output(1, "cpu", true, _))
        ));
    }
    #[test]
    fn require_headroom_and_positive_evidence() {
        assert!(super::prefer(10000, 8999));
        assert!(!super::prefer(10000, 9000));
        assert!(!super::prefer(10000, 0));
        assert!(!super::prefer(20000, 12001));
    }
}
