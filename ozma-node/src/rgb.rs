// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Opt-in WS2812/SK6812 RGB output over SPI.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

pub const MAX_LED_COUNT: usize = 512;
pub const MIN_LED_COUNT: usize = 1;
const EFFECT_FRAME: Duration = Duration::from_millis(33);
const CHASE_FRAME: Duration = Duration::from_millis(50);

pub trait RgbWriter: Send + Sync {
    fn write(&self, bytes: &[u8]) -> Result<(), String>;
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
            let frame =
                encode_ws2812(self.led_count, if effect == "off" { [0; 3] } else { color })?;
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
        let frame = encode_ws2812(self.led_count, [0; 3])?;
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

    fn write(&self, bytes: &[u8]) -> Result<(), String> {
        let _guard = self
            .write_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.writer.write(bytes)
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
        if let Ok(encoded) = encode_pixels(&pixels) {
            let _ = controller.write(&encoded);
        }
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

fn encode_pixels(pixels: &[[u8; 3]]) -> Result<Vec<u8>, String> {
    validate_led_count(pixels.len())?;
    let size = pixels
        .len()
        .checked_mul(24)
        .and_then(|size| size.checked_add(20))
        .ok_or_else(|| "RGB output size overflow".to_owned())?;
    let mut output = Vec::with_capacity(size);
    for [r, g, b] in pixels {
        for value in [*g, *r, *b] {
            for bit in (0..8).rev() {
                output.push(if value & (1 << bit) != 0 {
                    0b110
                } else {
                    0b100
                });
            }
        }
    }
    output.extend(std::iter::repeat_n(0, 20));
    Ok(output)
}

pub fn validate_led_count(count: usize) -> Result<(), String> {
    if !(MIN_LED_COUNT..=MAX_LED_COUNT).contains(&count) {
        return Err(format!(
            "LED count must be between {MIN_LED_COUNT} and {MAX_LED_COUNT}"
        ));
    }
    Ok(())
}

pub fn encode_ws2812(led_count: usize, color: [u8; 3]) -> Result<Vec<u8>, String> {
    encode_pixels(&vec![color; led_count])
}

#[cfg(target_os = "linux")]
pub struct SpiRgbWriter {
    device: std::sync::Mutex<spidev::Spidev>,
}

#[cfg(target_os = "linux")]
impl SpiRgbWriter {
    pub fn open(bus: u16, chip: u16, speed_hz: u32) -> Result<Self, String> {
        use spidev::{Spidev, SpidevOptions};
        let path = format!("/dev/spidev{bus}.{chip}");
        let mut device = Spidev::open(&path).map_err(|error| format!("open {path}: {error}"))?;
        let mut options = SpidevOptions::new();
        options
            .bits_per_word(8)
            .max_speed_hz(speed_hz)
            .mode(spidev::SpiModeFlags::SPI_MODE_0);
        device
            .configure(&options)
            .map_err(|error| format!("configure {path}: {error}"))?;
        Ok(Self {
            device: std::sync::Mutex::new(device),
        })
    }
}

#[cfg(target_os = "linux")]
impl RgbWriter for SpiRgbWriter {
    fn write(&self, bytes: &[u8]) -> Result<(), String> {
        use std::io::Write;
        self.device
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .write_all(bytes)
            .map_err(|error| format!("write RGB SPI data: {error}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct FakeWriter(Mutex<Vec<Vec<u8>>>);

    impl RgbWriter for FakeWriter {
        fn write(&self, bytes: &[u8]) -> Result<(), String> {
            self.0.lock().unwrap().push(bytes.to_vec());
            Ok(())
        }
    }

    #[test]
    fn encodes_grb_and_reset_tail() {
        let encoded = encode_ws2812(1, [0x80, 0, 1]).unwrap();
        assert_eq!(encoded[8], 0b110);
        assert_eq!(encoded[16], 0b100);
        assert_eq!(encoded[23], 0b110);
        assert!(encoded[24..].iter().all(|byte| *byte == 0));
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
        assert!(last[..48].iter().all(|byte| *byte == 0b100));
        assert!(last[48..].iter().all(|byte| *byte == 0));
    }
}
