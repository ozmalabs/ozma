// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Opt-in WS2812/SK6812 RGB output over SPI.

use std::sync::{Arc, Mutex};

use serde::Serialize;

pub const MAX_LED_COUNT: usize = 512;
pub const MIN_LED_COUNT: usize = 1;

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

#[derive(Clone)]
pub struct RgbController {
    led_count: usize,
    writer: Arc<dyn RgbWriter>,
    state: Arc<Mutex<RgbState>>,
}

impl RgbController {
    pub fn new(led_count: usize, writer: Arc<dyn RgbWriter>) -> Result<Self, String> {
        validate_led_count(led_count)?;
        Ok(Self {
            led_count,
            writer,
            state: Arc::new(Mutex::new(RgbState {
                led_count,
                color: [0; 3],
                effect: "off".to_owned(),
                available: true,
            })),
        })
    }

    pub fn state(&self) -> RgbState {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn set_solid(&self, color: [u8; 3]) -> Result<RgbState, String> {
        let bytes = encode_ws2812(self.led_count, color)?;
        self.writer.write(&bytes)?;
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.color = color;
        state.effect = "solid".to_owned();
        Ok(state.clone())
    }

    pub fn off(&self) -> Result<RgbState, String> {
        let bytes = encode_ws2812(self.led_count, [0; 3])?;
        self.writer.write(&bytes)?;
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.color = [0; 3];
        state.effect = "off".to_owned();
        Ok(state.clone())
    }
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
    validate_led_count(led_count)?;
    let size = led_count
        .checked_mul(24)
        .and_then(|size| size.checked_add(20))
        .ok_or_else(|| "RGB output size overflow".to_owned())?;
    let mut output = Vec::with_capacity(size);
    let [r, g, b] = color;
    for _ in 0..led_count {
        for value in [g, r, b] {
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
    fn controller_updates_fake_state() {
        let writer = Arc::new(FakeWriter::default());
        let controller = RgbController::new(2, writer.clone()).unwrap();
        controller.set_solid([1, 2, 3]).unwrap();
        assert_eq!(controller.state().color, [1, 2, 3]);
        controller.off().unwrap();
        assert_eq!(writer.0.lock().unwrap().len(), 2);
    }
}
