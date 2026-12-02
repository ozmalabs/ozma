// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Opt-in RGB frame generation. The embedded device IR artifact owns wire
//! framing and the generic bus runner owns SPI access.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::buses::{BusState, device_ir::DeviceRunner};
use ozma_device_ir::{CompiledArtifact, Expr, Step, Value as IrValue};
use serde::Serialize;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

pub const MAX_LED_COUNT: usize = 512;
pub const MIN_LED_COUNT: usize = 1;
const EFFECT_FRAME: Duration = Duration::from_millis(33);
const CHASE_FRAME: Duration = Duration::from_millis(50);

pub trait RgbWriter: Send + Sync {
    fn write(&self, pixels: &[[u8; 3]]) -> Result<(), String>;
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RgbState {
    pub led_count: usize,
    pub color: [u8; 3],
    pub effect: String,
    pub available: bool,
}

struct EffectTask {
    cancel: CancellationToken,
    handle: JoinHandle<()>,
}

#[derive(Clone)]
pub struct RgbController {
    led_count: usize,
    writer: Arc<dyn RgbWriter>,
    write_lock: Arc<Mutex<()>>,
    state: Arc<Mutex<RgbState>>,
    effect_task: Arc<Mutex<Option<EffectTask>>>,
    operation_lock: Arc<tokio::sync::Mutex<()>>,
}

impl RgbController {
    pub fn new(led_count: usize, writer: Arc<dyn RgbWriter>) -> Result<Self, String> {
        validate_led_count(led_count)?;
        Ok(Self {
            led_count,
            writer,
            write_lock: Arc::new(Mutex::new(())),
            state: Arc::new(Mutex::new(RgbState {
                led_count,
                color: [0; 3],
                effect: "off".to_owned(),
                available: true,
            })),
            effect_task: Arc::new(Mutex::new(None)),
            operation_lock: Arc::new(tokio::sync::Mutex::new(())),
        })
    }

    pub fn state(&self) -> RgbState {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub async fn set_solid(&self, color: [u8; 3]) -> Result<RgbState, String> {
        self.set_effect(color, "solid").await
    }

    pub async fn off(&self) -> Result<RgbState, String> {
        self.set_effect([0; 3], "off").await
    }

    /// Select a supported effect and wait until any previous effect has stopped.
    pub async fn set_effect(&self, color: [u8; 3], effect: &str) -> Result<RgbState, String> {
        if !supported_effect(effect) {
            return Err(format!("unsupported RGB effect: {effect}"));
        }
        let _operation = self.operation_lock.lock().await;
        self.stop_effect().await;

        if effect == "solid" || effect == "off" {
            let frame = vec![if effect == "off" { [0; 3] } else { color }; self.led_count];
            self.write(&frame)?;
        }

        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.color = if effect == "off" { [0; 3] } else { color };
            state.effect = effect.to_owned();
        }

        if matches!(effect, "breathe" | "chase" | "wave") {
            let cancel = CancellationToken::new();
            let task_cancel = cancel.clone();
            let controller = self.clone();
            let effect_name = effect.to_owned();
            let handle = tokio::spawn(async move {
                run_effect(controller, color, &effect_name, task_cancel).await;
            });
            self.effect_task
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .replace(EffectTask { cancel, handle });
        }
        Ok(self.state())
    }

    /// Cancel a running animation and turn the strip off during node shutdown.
    pub async fn shutdown(&self) -> Result<RgbState, String> {
        let _operation = self.operation_lock.lock().await;
        self.stop_effect().await;
        let frame = vec![[0; 3]; self.led_count];
        self.write(&frame)?;
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.color = [0; 3];
        state.effect = "off".to_owned();
        Ok(state.clone())
    }

    async fn stop_effect(&self) {
        let task = self
            .effect_task
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(EffectTask { cancel, mut handle }) = task {
            cancel.cancel();
            let _ = (&mut handle).await;
        }
    }

    fn write(&self, pixels: &[[u8; 3]]) -> Result<(), String> {
        let _guard = self
            .write_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.writer.write(pixels)
    }
}

fn supported_effect(effect: &str) -> bool {
    matches!(effect, "solid" | "off" | "breathe" | "chase" | "wave")
}

async fn run_effect(
    controller: RgbController,
    color: [u8; 3],
    effect: &str,
    cancel: CancellationToken,
) {
    let mut phase = 0.0_f64;
    let mut position = 0_usize;
    loop {
        let pixels = match effect {
            "breathe" => breathe_frame(controller.led_count, color, phase),
            "chase" => chase_frame(controller.led_count, color, position),
            "wave" => wave_frame(controller.led_count, color, phase),
            _ => return,
        };
        let _ = controller.write(&pixels);
        let delay = if effect == "chase" {
            CHASE_FRAME
        } else {
            EFFECT_FRAME
        };
        tokio::select! {
            _ = cancel.cancelled() => return,
            _ = tokio::time::sleep(delay) => {}
        }
        if effect == "chase" {
            position = (position + 1) % controller.led_count;
        } else if effect == "breathe" {
            phase += 1.0 / 30.0;
        } else {
            phase += 0.02;
        }
    }
}

fn breathe_frame(led_count: usize, color: [u8; 3], phase: f64) -> Vec<[u8; 3]> {
    let brightness = (phase.mul_add(2.0, 0.0).sin() + 1.0) / 2.0;
    let scaled = scale_color(color, brightness);
    vec![scaled; led_count]
}

fn chase_frame(led_count: usize, color: [u8; 3], position: usize) -> Vec<[u8; 3]> {
    let mut pixels = vec![[0; 3]; led_count];
    for offset in [-1_isize, 0, 1] {
        let index = (position as isize + offset).rem_euclid(led_count as isize) as usize;
        pixels[index] = scale_color(color, if offset == 0 { 1.0 } else { 0.3 });
    }
    pixels
}

fn wave_frame(led_count: usize, color: [u8; 3], phase: f64) -> Vec<[u8; 3]> {
    (0..led_count)
        .map(|index| {
            let position = index as f64 / led_count as f64;
            let brightness = ((position + phase) * std::f64::consts::TAU).sin() / 2.0 + 0.5;
            scale_color(color, brightness)
        })
        .collect()
}

fn scale_color(color: [u8; 3], brightness: f64) -> [u8; 3] {
    color.map(|component| (component as f64 * brightness) as u8)
}

pub fn validate_led_count(count: usize) -> Result<(), String> {
    if !(MIN_LED_COUNT..=MAX_LED_COUNT).contains(&count) {
        return Err(format!(
            "LED count must be between {MIN_LED_COUNT} and {MAX_LED_COUNT}"
        ));
    }
    Ok(())
}

/// Bridges high-level RGB frames to the embedded WS2812B timing profile.
/// All symbols and reset framing are generated by the generic device IR VM;
/// every physical SPI transaction passes through the shared allowlisted bus.
pub struct DeviceIrRgbWriter {
    led_count: usize,
    runner: Mutex<DeviceRunner>,
}

impl DeviceIrRgbWriter {
    pub fn new(
        artifact: &CompiledArtifact,
        bus_state: BusState,
        led_count: usize,
        bus: u16,
        chip: u16,
    ) -> Result<Self, String> {
        validate_led_count(led_count)?;
        let speed_hz = match artifact
            .spec
            .buses
            .iter()
            .find_map(|binding| match &binding.bus {
                ozma_device_ir::Bus::Spi { max_hz, .. } => Some(*max_hz),
                _ => None,
            }) {
            Some(speed) => speed,
            None => return Err("WS2812 artifact has no SPI binding".into()),
        };
        if speed_hz != 6_400_000 {
            return Err(format!(
                "WS2812 artifact requires 6400000 Hz, found {speed_hz}"
            ));
        }
        let path = format!("/dev/spidev{bus}.{chip}");
        if !bus_state.config().spi.allows(std::path::Path::new(&path)) {
            return Err(format!(
                "RGB SPI device {path} is not allowlisted; add --spi-allow {path}"
            ));
        }
        let raw_size = led_count
            .checked_mul(3)
            .ok_or_else(|| "RGB input frame size overflow".to_owned())?;
        let transform = artifact
            .spec
            .program
            .controls
            .get("write_pixels")
            .and_then(|control| match control {
                ozma_device_ir::Control::Definition { steps, .. } => {
                    steps.iter().find_map(|step| match step {
                        Step::SpiWriteExpr {
                            data:
                                Expr::BytesEncodeSymbols {
                                    max_input_bytes,
                                    suffix_length,
                                    ..
                                },
                            ..
                        } => Some((*max_input_bytes, *suffix_length)),
                        _ => None,
                    })
                }
                _ => None,
            })
            .ok_or_else(|| "WS2812 artifact lacks a bounded symbol encoding control".to_owned())?;
        if raw_size > transform.0 as usize {
            return Err(format!(
                "RGB frame has {raw_size} input bytes; artifact allows at most {}",
                transform.0
            ));
        }
        let transfer_size = raw_size
            .checked_mul(8)
            .and_then(|size| size.checked_add(transform.1 as usize))
            .ok_or_else(|| "RGB encoded frame size overflow".to_owned())?;
        let max_transfer = bus_state.limits().max_transfer_bytes;
        if transfer_size > max_transfer {
            return Err(format!(
                "RGB frame requires {transfer_size} SPI bytes, above the configured bus transfer limit {max_transfer}; increase --bus-max-transfer-bytes"
            ));
        }
        let spi_ids: Vec<_> = artifact
            .spec
            .buses
            .iter()
            .filter_map(|binding| {
                matches!(&binding.bus, ozma_device_ir::Bus::Spi { .. })
                    .then_some(binding.id.clone())
            })
            .collect();
        if spi_ids.len() != 1 {
            return Err("WS2812 artifact must declare exactly one SPI binding".into());
        }
        let runner = DeviceRunner::new(artifact, bus_state, BTreeMap::new())
            .map_err(|error| error.to_string())?
            .with_spi_device_paths(BTreeMap::from([(spi_ids[0].clone(), path)]));
        let mut runner = runner;
        runner.initialize().map_err(|error| error.to_string())?;
        Ok(Self {
            led_count,
            runner: Mutex::new(runner),
        })
    }
}

impl RgbWriter for DeviceIrRgbWriter {
    fn write(&self, pixels: &[[u8; 3]]) -> Result<(), String> {
        if pixels.len() != self.led_count {
            return Err(format!(
                "RGB frame has {} pixels; expected {}",
                pixels.len(),
                self.led_count
            ));
        }
        let raw: Vec<u8> = pixels
            .iter()
            .flat_map(|pixel| pixel.iter().copied())
            .collect();
        self.runner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .control_with_params(
                "write_pixels",
                &BTreeMap::from([("pixels".to_owned(), IrValue::Bytes(raw))]),
            )
            .map(|_| ())
            .map_err(|error| error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buses::{BusConfig, spi};
    use std::path::Path;

    #[derive(Default)]
    struct FakeWriter(Mutex<Vec<Vec<[u8; 3]>>>);

    impl RgbWriter for FakeWriter {
        fn write(&self, pixels: &[[u8; 3]]) -> Result<(), String> {
            self.0.lock().unwrap().push(pixels.to_vec());
            Ok(())
        }
    }

    #[test]
    fn bounds_led_count() {
        assert!(validate_led_count(0).is_err());
        assert!(validate_led_count(MAX_LED_COUNT + 1).is_err());
        assert!(validate_led_count(MAX_LED_COUNT).is_ok());
    }

    #[test]
    fn frame_generators_are_deterministic_and_bounded() {
        assert_eq!(breathe_frame(2, [100, 50, 0], 0.0), vec![[50, 25, 0]; 2]);
        assert_eq!(chase_frame(5, [100, 50, 0], 0)[4], [30, 15, 0]);
        let wave = wave_frame(4, [100, 50, 0], 0.0);
        assert_eq!(wave[0], [50, 25, 0]);
        assert!(wave.iter().all(|pixel| pixel[0] <= 100));
        assert_eq!(wave, wave_frame(4, [100, 50, 0], 0.0));
    }

    #[tokio::test]
    async fn effect_switch_cancels_previous_and_shutdown_turns_off() {
        let writer = Arc::new(FakeWriter::default());
        let controller = RgbController::new(2, writer.clone()).unwrap();
        controller
            .set_effect([20, 30, 40], "breathe")
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;
        controller.set_effect([1, 2, 3], "chase").await.unwrap();
        assert_eq!(controller.state().effect, "chase");
        controller.shutdown().await.unwrap();
        assert_eq!(controller.state().effect, "off");
        assert!(writer.0.lock().unwrap().len() >= 3);
        let last = writer.0.lock().unwrap().last().unwrap().clone();
        assert_eq!(last, vec![[0; 3]; 2]);
    }

    struct RgbFakeSpi(Arc<Mutex<Vec<(String, spi::SpiTransferOp)>>>);

    impl spi::SpiBackend for RgbFakeSpi {
        fn transfer(
            &self,
            device: &Path,
            op: &spi::SpiTransferOp,
        ) -> Result<Vec<u8>, crate::buses::BusError> {
            self.0
                .lock()
                .unwrap()
                .push((device.display().to_string(), op.clone()));
            Ok(vec![0; op.tx.len()])
        }
    }

    fn ws2812_artifact() -> CompiledArtifact {
        let spec: ozma_device_ir::DeviceSpec =
            serde_json::from_str(include_str!("../../examples/device/ws2812.device.json")).unwrap();
        ozma_device_ir::decode_artifact(&ozma_device_ir::compile(&spec).unwrap()).unwrap()
    }

    #[test]
    fn ir_rgb_writer_routes_profile_transfer_through_exact_spi_allowlist() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let config = BusConfig::new()
            .with_spi_allow(&["/dev/spidev3.1".to_owned()])
            .unwrap();
        let state = BusState::with_backends(
            config,
            Arc::new(crate::buses::i2c::RealI2cBackend),
            Arc::new(RgbFakeSpi(calls.clone())),
        )
        .unwrap();
        let writer = DeviceIrRgbWriter::new(&ws2812_artifact(), state, 1, 3, 1).unwrap();
        writer.write(&[[0x80, 0, 1]]).unwrap();
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "/dev/spidev3.1");
        assert_eq!(calls[0].1.mode, 0);
        assert_eq!(calls[0].1.speed_hz, 6_400_000);
        assert_eq!(calls[0].1.tx.len(), 249);
        assert_eq!(&calls[0].1.tx[..8], &[0xc0; 8]);
        assert_eq!(calls[0].1.tx[8], 0xf0);
        assert!(calls[0].1.tx[24..].iter().all(|byte| *byte == 0));
    }

    #[test]
    fn ir_rgb_writer_rejects_unallowlisted_path_and_insufficient_transfer_bound() {
        let config = BusConfig::new()
            .with_spi_allow(&["/dev/spidev0.0".to_owned()])
            .unwrap();
        let state = BusState::new(config).unwrap();
        let error = DeviceIrRgbWriter::new(&ws2812_artifact(), state, 1, 1, 0)
            .err()
            .unwrap();
        assert!(error.contains("not allowlisted"));

        let config = BusConfig::new()
            .with_spi_allow(&["/dev/spidev0.0".to_owned()])
            .unwrap()
            .with_limits(248, 32, 16);
        let state = BusState::new(config).unwrap();
        let error = DeviceIrRgbWriter::new(&ws2812_artifact(), state, 1, 0, 0)
            .err()
            .unwrap();
        assert!(error.contains("requires 249 SPI bytes"));
    }
}
