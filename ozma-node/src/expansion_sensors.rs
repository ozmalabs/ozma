// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Bounded, opt-in SHT31 expansion-sensor support.
//!
//! The legacy expansion manager scans an I²C bus and supports several sensor
//! families.  The Rust node deliberately implements only an explicitly
//! configured SHT31 at address 0x44 or 0x45.  No bus is opened, and no scan is
//! performed, unless the operator supplies `--expansion-sensor-i2c-bus`.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::{Value, json};
use tokio::time::{self, Duration};
use tokio_util::sync::CancellationToken;

pub const HISTORY_CAPACITY: usize = 300;
pub const SAMPLE_INTERVAL: Duration = Duration::from_secs(2);
pub const SHT31_DEFAULT_ADDRESS: u16 = 0x44;
pub const SHT31_ALT_ADDRESS: u16 = 0x45;
const MEASURE_COMMAND: [u8; 2] = [0x24, 0x00];

/// Common object-safe interface used by the node's sensor routes and sampler.
pub trait ExpansionSensor: Send + Sync {
    fn address(&self) -> u8;
    fn sensor_type(&self) -> &'static str;
    fn sample(&self) -> Result<(), String>;
    fn latest_json(&self) -> Option<Value>;
    fn history_json(&self) -> Vec<Value>;
    fn metrics_json(&self) -> Option<Value>;
}

pub async fn run_sampler(sensor: Arc<dyn ExpansionSensor>, shutdown: CancellationToken) {
    let mut ticker = time::interval(SAMPLE_INTERVAL);
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => break,
            _ = ticker.tick() => {
                if let Err(error) = sensor.sample() {
                    tracing::debug!(sensor = sensor.sensor_type(), error = %error, "expansion sensor sample unavailable");
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Sht31Values {
    pub temperature: f64,
    pub humidity: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Sht31Reading {
    #[serde(rename = "type")]
    pub sensor_type: &'static str,
    pub values: Sht31Values,
    pub units: [&'static str; 2],
    pub timestamp: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Sht31History {
    pub samples: Vec<Sht31Reading>,
    pub interval_ms: u64,
}

pub trait Sht31Reader: Send + Sync {
    fn read_bytes(&self) -> Result<[u8; 6], String>;
}

#[derive(Clone)]
pub struct Sht31Sensor {
    reader: Arc<dyn Sht31Reader>,
    address: u8,
    state: Arc<Mutex<SensorState>>,
}

#[derive(Default)]
struct SensorState {
    latest: Option<Sht31Reading>,
    samples: VecDeque<Sht31Reading>,
}

impl Sht31Sensor {
    pub fn new(reader: Arc<dyn Sht31Reader>, address: u16) -> Result<Self, String> {
        Ok(Self {
            reader,
            address: validate_address(address)?,
            state: Arc::new(Mutex::new(SensorState::default())),
        })
    }

    pub fn address(&self) -> u8 {
        self.address
    }

    pub fn sample(&self) -> Result<Sht31Reading, String> {
        let reading = convert_reading(self.reader.read_bytes()?)?;
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.samples.push_back(reading.clone());
        while state.samples.len() > HISTORY_CAPACITY {
            state.samples.pop_front();
        }
        state.latest = Some(reading.clone());
        Ok(reading)
    }

    pub fn latest(&self) -> Option<Sht31Reading> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .latest
            .clone()
    }

    pub fn history(&self) -> Sht31History {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Sht31History {
            samples: state.samples.iter().cloned().collect(),
            interval_ms: SAMPLE_INTERVAL.as_millis() as u64,
        }
    }

    /// Sample immediately, then continue at the legacy two-second cadence.
    pub async fn run_sampler(&self, shutdown: CancellationToken) {
        let mut ticker = time::interval(SAMPLE_INTERVAL);
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = ticker.tick() => {
                    if let Err(error) = self.sample() {
                        tracing::debug!(error = %error, "SHT31 sample unavailable");
                    }
                }
            }
        }
    }
}

impl ExpansionSensor for Sht31Sensor {
    fn address(&self) -> u8 {
        self.address()
    }

    fn sensor_type(&self) -> &'static str {
        "sht31"
    }

    fn sample(&self) -> Result<(), String> {
        Sht31Sensor::sample(self).map(|_| ())
    }

    fn latest_json(&self) -> Option<Value> {
        self.latest().map(|reading| {
            json!({
                "values": reading.values,
                "units": {"temperature": "°C", "humidity": "%"},
                "timestamp": reading.timestamp,
            })
        })
    }

    fn history_json(&self) -> Vec<Value> {
        self.history()
            .samples
            .into_iter()
            .map(|reading| json!(reading))
            .collect()
    }

    fn metrics_json(&self) -> Option<Value> {
        self.latest().map(|reading| {
            json!({
                "sensor.sht31.temperature": reading.values.temperature,
                "sensor.sht31.humidity": reading.values.humidity,
            })
        })
    }
}

pub fn validate_address(address: u16) -> Result<u8, String> {
    match address {
        SHT31_DEFAULT_ADDRESS | SHT31_ALT_ADDRESS => Ok(address as u8),
        _ => Err(format!(
            "SHT31 address must be 0x44 or 0x45, got 0x{address:02x}"
        )),
    }
}

pub fn validate_bus(bus: u16) -> Result<(), String> {
    if bus > 255 {
        return Err(format!("I²C bus number {bus} is out of range (0..=255)"));
    }
    Ok(())
}

pub fn convert_reading(bytes: [u8; 6]) -> Result<Sht31Reading, String> {
    if crc8(&bytes[0..2]) != bytes[2] {
        return Err("SHT31 temperature CRC mismatch".to_owned());
    }
    if crc8(&bytes[3..5]) != bytes[5] {
        return Err("SHT31 humidity CRC mismatch".to_owned());
    }
    let raw_temperature = u16::from_be_bytes([bytes[0], bytes[1]]);
    let raw_humidity = u16::from_be_bytes([bytes[3], bytes[4]]);
    let temperature = -45.0 + 175.0 * f64::from(raw_temperature) / 65_535.0;
    let humidity = 100.0 * f64::from(raw_humidity) / 65_535.0;
    if !temperature.is_finite() || !humidity.is_finite() {
        return Err("SHT31 produced a non-finite reading".to_owned());
    }
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "system clock is before UNIX epoch".to_owned())?
        .as_secs_f64();
    Ok(Sht31Reading {
        sensor_type: "sht31",
        values: Sht31Values {
            temperature,
            humidity,
        },
        units: ["°C", "%"],
        timestamp,
    })
}

/// SHT31 CRC-8: polynomial 0x31, initial value 0xff.
pub fn crc8(bytes: &[u8]) -> u8 {
    let mut crc = 0xff;
    for byte in bytes {
        crc ^= byte;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 {
                (crc << 1) ^ 0x31
            } else {
                crc << 1
            };
        }
    }
    crc
}

#[cfg(target_os = "linux")]
pub struct I2cSht31Reader {
    device: String,
    address: u8,
}

#[cfg(target_os = "linux")]
impl I2cSht31Reader {
    pub fn new(bus: u16, address: u16) -> Result<Self, String> {
        validate_bus(bus)?;
        Ok(Self {
            device: format!("/dev/i2c-{bus}"),
            address: validate_address(address)?,
        })
    }
}

#[cfg(target_os = "linux")]
impl Sht31Reader for I2cSht31Reader {
    fn read_bytes(&self) -> Result<[u8; 6], String> {
        use i2cdev::core::I2CDevice;
        use i2cdev::linux::LinuxI2CDevice;
        let mut device = LinuxI2CDevice::new(&self.device, u16::from(self.address))
            .map_err(|error| format!("open {}: {error}", self.device))?;
        device
            .write(&MEASURE_COMMAND)
            .map_err(|error| format!("start SHT31 measurement: {error}"))?;
        std::thread::sleep(Duration::from_millis(20));
        let mut bytes = [0_u8; 6];
        device
            .read(&mut bytes)
            .map_err(|error| format!("read SHT31 measurement: {error}"))?;
        Ok(bytes)
    }
}

#[cfg(not(target_os = "linux"))]
pub struct I2cSht31Reader;

#[cfg(not(target_os = "linux"))]
impl I2cSht31Reader {
    pub fn new(_bus: u16, _address: u16) -> Result<Self, String> {
        Err("SHT31 I²C support is available only on Linux".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(temperature: u16, humidity: u16) -> [u8; 6] {
        [
            temperature.to_be_bytes()[0],
            temperature.to_be_bytes()[1],
            crc8(&temperature.to_be_bytes()),
            humidity.to_be_bytes()[0],
            humidity.to_be_bytes()[1],
            crc8(&humidity.to_be_bytes()),
        ]
    }

    struct Fake([u8; 6]);
    impl Sht31Reader for Fake {
        fn read_bytes(&self) -> Result<[u8; 6], String> {
            Ok(self.0)
        }
    }

    #[test]
    fn converts_and_validates_both_words() {
        let reading = convert_reading(frame(32_768, 32_768)).unwrap();
        assert!((reading.values.temperature - 42.5).abs() < 0.01);
        assert!((reading.values.humidity - 50.0).abs() < 0.001);

        let mut bad_temperature = frame(32_768, 32_768);
        bad_temperature[2] ^= 1;
        assert!(convert_reading(bad_temperature).is_err());
        let mut bad_humidity = frame(32_768, 32_768);
        bad_humidity[5] ^= 1;
        assert!(convert_reading(bad_humidity).is_err());
    }

    #[test]
    fn history_is_bounded() {
        let sensor = Sht31Sensor::new(Arc::new(Fake(frame(0, 0))), 0x44).unwrap();
        for _ in 0..(HISTORY_CAPACITY + 10) {
            sensor.sample().unwrap();
        }
        assert_eq!(sensor.history().samples.len(), HISTORY_CAPACITY);
    }

    #[test]
    fn validates_explicit_configuration() {
        assert!(validate_address(0x40).is_err());
        assert!(validate_address(0x44).is_ok());
        assert!(validate_address(0x45).is_ok());
        assert!(validate_bus(256).is_err());
    }
}
