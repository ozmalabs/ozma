// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Opt-in INA219 USB power/current monitoring.
//!
//! The provider is opt-in and samples once per second while the node runs,
//! retaining a bounded history. No I²C device is opened unless the operator
//! supplies the explicit CLI bus option.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tokio::time::{self, Duration};
use tokio_util::sync::CancellationToken;

pub const HISTORY_CAPACITY: usize = 300;
pub const MIN_SHUNT_OHMS: f64 = 0.001;
pub const MAX_SHUNT_OHMS: f64 = 10.0;
pub const MIN_I2C_ADDRESS: u16 = 0x08;
pub const MAX_I2C_ADDRESS: u16 = 0x77;
const CURRENT_LSB_A: f64 = 3.2 / 32_768.0;
const INA219_CONFIG: u16 = 0x399f;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CurrentReading {
    #[serde(rename = "mA")]
    pub current_ma: f64,
    #[serde(rename = "mW")]
    pub power_mw: f64,
    #[serde(rename = "V")]
    pub voltage_v: f64,
    pub available: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CurrentHistory {
    pub samples: Vec<[f64; 2]>,
    pub interval_ms: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RawIna219 {
    pub shunt_raw: i16,
    pub bus_raw: u16,
    pub power_raw: u16,
}

pub trait CurrentReader: Send + Sync {
    fn configure(&self, shunt_ohms: f64) -> Result<(), String> {
        calibration_value(shunt_ohms).map(|_| ())
    }

    fn read_registers(&self) -> Result<RawIna219, String>;
}

#[derive(Clone)]
pub struct CurrentSensor {
    reader: Arc<dyn CurrentReader>,
    shunt_ohms: f64,
    state: Arc<Mutex<SensorState>>,
}

#[derive(Default)]
struct SensorState {
    latest: Option<CurrentReading>,
    samples: VecDeque<[f64; 2]>,
}

impl CurrentSensor {
    pub fn new(reader: Arc<dyn CurrentReader>, shunt_ohms: f64) -> Result<Self, String> {
        validate_shunt(shunt_ohms)?;
        reader.configure(shunt_ohms)?;
        Ok(Self {
            reader,
            shunt_ohms,
            state: Arc::new(Mutex::new(SensorState::default())),
        })
    }

    pub fn sample(&self) -> Result<CurrentReading, String> {
        let raw = self.reader.read_registers()?;
        let reading = convert_reading(raw, self.shunt_ohms)?;
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| "system clock is before UNIX epoch".to_owned())?
            .as_secs_f64()
            * 1000.0;
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.samples.push_back([timestamp, reading.current_ma]);
        while state.samples.len() > HISTORY_CAPACITY {
            state.samples.pop_front();
        }
        state.latest = Some(reading.clone());
        Ok(reading)
    }

    pub fn latest(&self) -> Option<CurrentReading> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .latest
            .clone()
    }

    pub fn history(&self) -> CurrentHistory {
        CurrentHistory {
            samples: self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .samples
                .iter()
                .copied()
                .collect(),
            interval_ms: 1_000,
        }
    }

    /// Sample immediately, then continue at the compatibility history's
    /// advertised one-second cadence until the node requests shutdown.
    pub async fn run_sampler(&self, shutdown: CancellationToken) {
        self.run_sampler_at(shutdown, Duration::from_secs(1)).await;
    }

    async fn run_sampler_at(&self, shutdown: CancellationToken, interval: Duration) {
        let mut ticker = time::interval(interval);
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = ticker.tick() => {
                    if let Err(error) = self.sample() {
                        tracing::debug!(error = %error, "INA219 current sample unavailable");
                    }
                }
            }
        }
    }
}

pub fn validate_shunt(shunt_ohms: f64) -> Result<(), String> {
    if !shunt_ohms.is_finite() || !(MIN_SHUNT_OHMS..=MAX_SHUNT_OHMS).contains(&shunt_ohms) {
        return Err(format!(
            "shunt resistance must be finite and between {MIN_SHUNT_OHMS} and {MAX_SHUNT_OHMS} ohms"
        ));
    }
    Ok(())
}

pub fn validate_address(address: u16) -> Result<u8, String> {
    if !(MIN_I2C_ADDRESS..=MAX_I2C_ADDRESS).contains(&address) {
        return Err(format!(
            "I²C address 0x{address:02x} is reserved or out of range"
        ));
    }
    u8::try_from(address).map_err(|_| "I²C address does not fit 7-bit form".to_owned())
}

pub fn convert_reading(raw: RawIna219, shunt_ohms: f64) -> Result<CurrentReading, String> {
    validate_shunt(shunt_ohms)?;
    calibration_value(shunt_ohms)?;
    let voltage_v = f64::from(raw.bus_raw >> 3) * 0.004;
    let current_a = f64::from(raw.shunt_raw) * 10e-6 / shunt_ohms;
    let current_ma = current_a * 1_000.0;
    let power_mw = f64::from(raw.power_raw) * CURRENT_LSB_A * 20.0 * 1_000.0;
    if !voltage_v.is_finite() || !current_ma.is_finite() || !power_mw.is_finite() {
        return Err("INA219 produced a non-finite reading".to_owned());
    }
    Ok(CurrentReading {
        current_ma,
        power_mw,
        voltage_v,
        available: true,
    })
}

fn calibration_value(shunt_ohms: f64) -> Result<u16, String> {
    validate_shunt(shunt_ohms)?;
    let value = (0.04096 / (CURRENT_LSB_A * shunt_ohms)).round();
    if !value.is_finite() || !(1.0..=f64::from(u16::MAX)).contains(&value) {
        return Err("shunt resistance cannot be represented by INA219 calibration".to_owned());
    }
    Ok(value as u16)
}

#[cfg(target_os = "linux")]
pub struct I2cCurrentReader {
    device: String,
    address: u8,
}

#[cfg(target_os = "linux")]
impl I2cCurrentReader {
    pub fn new(bus: u16, address: u16) -> Result<Self, String> {
        let address = validate_address(address)?;
        Ok(Self {
            device: format!("/dev/i2c-{bus}"),
            address,
        })
    }
}

#[cfg(target_os = "linux")]
impl CurrentReader for I2cCurrentReader {
    fn configure(&self, shunt_ohms: f64) -> Result<(), String> {
        let calibration = calibration_value(shunt_ohms)?;
        use i2cdev::core::I2CDevice;
        use i2cdev::linux::LinuxI2CDevice;
        let mut device = LinuxI2CDevice::new(&self.device, u16::from(self.address))
            .map_err(|error| format!("open {}: {error}", self.device))?;
        device
            .smbus_write_word_data(0x05, calibration.swap_bytes())
            .map_err(|error| format!("write INA219 calibration register: {error}"))?;
        device
            .smbus_write_word_data(0x00, INA219_CONFIG.swap_bytes())
            .map_err(|error| format!("write INA219 configuration register: {error}"))
    }

    fn read_registers(&self) -> Result<RawIna219, String> {
        use i2cdev::core::I2CDevice;
        use i2cdev::linux::LinuxI2CDevice;
        let mut device = LinuxI2CDevice::new(&self.device, u16::from(self.address))
            .map_err(|error| format!("open {}: {error}", self.device))?;
        let shunt = device
            .smbus_read_word_data(0x01)
            .map(u16::swap_bytes)
            .map_err(|error| format!("read INA219 shunt register: {error}"))?
            as i16;
        let bus = device
            .smbus_read_word_data(0x02)
            .map(u16::swap_bytes)
            .map_err(|error| format!("read INA219 bus register: {error}"))?;
        let power = device
            .smbus_read_word_data(0x03)
            .map(u16::swap_bytes)
            .map_err(|error| format!("read INA219 power register: {error}"))?;
        Ok(RawIna219 {
            shunt_raw: shunt,
            bus_raw: bus,
            power_raw: power,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Fake(RawIna219);
    impl CurrentReader for Fake {
        fn read_registers(&self) -> Result<RawIna219, String> {
            Ok(self.0.clone())
        }
    }

    struct CountingFake {
        reads: AtomicUsize,
    }

    impl CurrentReader for CountingFake {
        fn read_registers(&self) -> Result<RawIna219, String> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            Ok(RawIna219 {
                shunt_raw: 1,
                bus_raw: 1,
                power_raw: 1,
            })
        }
    }

    #[test]
    fn converts_ina219_registers() {
        let reading = convert_reading(
            RawIna219 {
                shunt_raw: 100,
                bus_raw: 1000 << 3,
                power_raw: 50,
            },
            0.1,
        )
        .unwrap();
        assert!((reading.voltage_v - 4.0).abs() < 0.001);
        assert!((reading.current_ma - 10.0).abs() < 0.001);
        assert!((reading.power_mw - 97.65625).abs() < 0.001);
    }

    #[test]
    fn validates_sensor_configuration() {
        assert!(validate_shunt(0.0).is_err());
        assert!(validate_shunt(f64::NAN).is_err());
        assert!(validate_address(0x00).is_err());
        assert!(validate_address(0x40).is_ok());
        assert!(calibration_value(0.001).is_err());
    }

    #[test]
    fn history_is_bounded() {
        let sensor = CurrentSensor::new(
            Arc::new(Fake(RawIna219 {
                shunt_raw: 1,
                bus_raw: 1,
                power_raw: 1,
            })),
            0.1,
        )
        .unwrap();
        for _ in 0..(HISTORY_CAPACITY + 10) {
            sensor.sample().unwrap();
        }
        assert_eq!(sensor.history().samples.len(), HISTORY_CAPACITY);
    }

    #[tokio::test]
    async fn sampler_records_immediately_and_at_interval() {
        let reader = Arc::new(CountingFake {
            reads: AtomicUsize::new(0),
        });
        let sensor = CurrentSensor::new(reader.clone(), 0.1).unwrap();
        let shutdown = CancellationToken::new();
        let task_sensor = sensor.clone();
        let task_shutdown = shutdown.clone();
        let task = tokio::spawn(async move {
            task_sensor
                .run_sampler_at(task_shutdown, Duration::from_millis(5))
                .await;
        });
        tokio::time::sleep(Duration::from_millis(18)).await;
        assert!(sensor.latest().is_some());
        assert!(sensor.history().samples.len() >= 3);
        assert!(reader.reads.load(Ordering::Relaxed) >= 3);
        shutdown.cancel();
        task.await.unwrap();
    }

    #[tokio::test]
    async fn sampler_cancellation_stops_reads() {
        let reader = Arc::new(CountingFake {
            reads: AtomicUsize::new(0),
        });
        let sensor = CurrentSensor::new(reader.clone(), 0.1).unwrap();
        let shutdown = CancellationToken::new();
        let task_sensor = sensor.clone();
        let task_shutdown = shutdown.clone();
        let task = tokio::spawn(async move {
            task_sensor
                .run_sampler_at(task_shutdown, Duration::from_millis(5))
                .await;
        });
        tokio::time::sleep(Duration::from_millis(8)).await;
        shutdown.cancel();
        task.await.unwrap();
        let reads = reader.reads.load(Ordering::Relaxed);
        tokio::time::sleep(Duration::from_millis(15)).await;
        assert_eq!(reader.reads.load(Ordering::Relaxed), reads);
    }
}
