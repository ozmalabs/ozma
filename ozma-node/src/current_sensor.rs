// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Opt-in INA219 compatibility API backed by the generic device-IR sensor.
//!
//! Register access, decoding, scaling, and shunt calibration live in the
//! versioned `examples/device/ina219.device.json` program. This module keeps
//! the legacy `/current` shape, one-second sampler, and bounded history while
//! adapting named IR outputs to that API.

use crate::device_ir_sensor::DeviceIrSensor;
use serde::Serialize;
use serde_json::Value;
use std::sync::Arc;
use tokio::time::{self, Duration};
use tokio_util::sync::CancellationToken;

pub const HISTORY_CAPACITY: usize = 300;
pub const MIN_SHUNT_OHMS: f64 = 0.001;
pub const MAX_SHUNT_OHMS: f64 = 10.0;
pub const MIN_I2C_ADDRESS: u16 = 0x08;
pub const MAX_I2C_ADDRESS: u16 = 0x77;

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

/// Generic boundary between the compatibility API and an IR-backed sensor.
pub trait CurrentProvider: Send + Sync {
    fn sample(&self) -> Result<(), String>;
    fn latest_json(&self) -> Option<Value>;
    fn history_json(&self) -> Vec<Value>;
}

impl CurrentProvider for DeviceIrSensor {
    fn sample(&self) -> Result<(), String> {
        crate::expansion_sensors::ExpansionSensor::sample(self)
    }

    fn latest_json(&self) -> Option<Value> {
        crate::expansion_sensors::ExpansionSensor::latest_json(self)
    }

    fn history_json(&self) -> Vec<Value> {
        crate::expansion_sensors::ExpansionSensor::history_json(self)
    }
}

#[derive(Clone)]
pub struct CurrentSensor {
    provider: Arc<dyn CurrentProvider>,
}

impl CurrentSensor {
    pub fn from_ir(provider: Arc<DeviceIrSensor>) -> Self {
        Self { provider }
    }

    pub fn from_provider(provider: Arc<dyn CurrentProvider>) -> Self {
        Self { provider }
    }

    pub fn sample(&self) -> Result<CurrentReading, String> {
        self.provider.sample()?;
        self.latest()
            .ok_or_else(|| "INA219 IR provider produced no reading".to_owned())
    }

    pub fn latest(&self) -> Option<CurrentReading> {
        self.provider
            .latest_json()
            .and_then(|value| reading_from_json(&value).ok())
    }

    pub fn history(&self) -> CurrentHistory {
        let mut samples: Vec<[f64; 2]> = self
            .provider
            .history_json()
            .iter()
            .filter_map(history_sample_from_json)
            .collect();
        if samples.len() > HISTORY_CAPACITY {
            let keep_from = samples.len() - HISTORY_CAPACITY;
            samples.drain(..keep_from);
        }
        CurrentHistory {
            samples,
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

pub fn shunt_microohms(shunt_ohms: f64) -> Result<i64, String> {
    validate_shunt(shunt_ohms)?;
    let microohms = (shunt_ohms * 1_000_000.0).round();
    if !microohms.is_finite() || !(1_000.0..=10_000_000.0).contains(&microohms) {
        return Err("shunt resistance cannot be represented in microohms".to_owned());
    }
    Ok(microohms as i64)
}

pub fn validate_address(address: u16) -> Result<u8, String> {
    if !(MIN_I2C_ADDRESS..=MAX_I2C_ADDRESS).contains(&address) {
        return Err(format!(
            "I²C address 0x{address:02x} is reserved or out of range"
        ));
    }
    u8::try_from(address).map_err(|_| "I²C address does not fit 7-bit form".to_owned())
}

fn reading_from_json(value: &Value) -> Result<CurrentReading, String> {
    let values = value
        .get("values")
        .and_then(Value::as_object)
        .ok_or_else(|| "INA219 IR reading has no values object".to_owned())?;
    let number = |name: &str| {
        values
            .get(name)
            .and_then(Value::as_f64)
            .filter(|value| value.is_finite())
            .ok_or_else(|| format!("INA219 IR reading has no finite `{name}` value"))
    };
    Ok(CurrentReading {
        current_ma: number("current_ma")?,
        power_mw: number("power_mw")?,
        voltage_v: number("voltage_v")?,
        available: true,
    })
}

fn history_sample_from_json(value: &Value) -> Option<[f64; 2]> {
    let timestamp = value.get("timestamp")?.as_f64()? * 1_000.0;
    let current = value.get("values")?.get("current_ma")?.as_f64()?;
    timestamp
        .is_finite()
        .then_some([timestamp, current])
        .filter(|sample| sample[1].is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct FakeProvider {
        latest: Mutex<Value>,
    }

    impl CurrentProvider for FakeProvider {
        fn sample(&self) -> Result<(), String> {
            Ok(())
        }

        fn latest_json(&self) -> Option<Value> {
            Some(self.latest.lock().unwrap().clone())
        }

        fn history_json(&self) -> Vec<Value> {
            vec![self.latest_json().unwrap()]
        }
    }

    fn provider() -> Arc<dyn CurrentProvider> {
        Arc::new(FakeProvider {
            latest: Mutex::new(serde_json::json!({
                "timestamp": 12.5,
                "values": {"current_ma": -10.0, "power_mw": 97.656, "voltage_v": 4.0}
            })),
        })
    }

    #[test]
    fn validates_bounds_and_converts_shunt_to_typed_parameter() {
        assert!(validate_shunt(0.0).is_err());
        assert!(validate_shunt(f64::NAN).is_err());
        assert_eq!(shunt_microohms(0.1).unwrap(), 100_000);
        assert_eq!(shunt_microohms(0.001).unwrap(), 1_000);
    }

    #[test]
    fn adapts_named_ir_values_and_history_without_register_logic() {
        let sensor = CurrentSensor::from_provider(provider());
        sensor.sample().unwrap();
        let reading = sensor.latest().unwrap();
        assert_eq!(reading.current_ma, -10.0);
        assert_eq!(reading.power_mw, 97.656);
        assert_eq!(reading.voltage_v, 4.0);
        assert_eq!(sensor.history().samples.len(), 1);
        assert_eq!(sensor.history().samples[0], [12_500.0, -10.0]);
    }

    #[test]
    fn history_is_bounded_at_three_hundred_samples() {
        let mut values = Vec::new();
        for index in 0..(HISTORY_CAPACITY + 1) {
            values.push(serde_json::json!({
                "timestamp": index,
                "values": {"current_ma": index, "power_mw": 0, "voltage_v": 0}
            }));
        }
        struct HistoryProvider(Vec<Value>);
        impl CurrentProvider for HistoryProvider {
            fn sample(&self) -> Result<(), String> {
                Ok(())
            }
            fn latest_json(&self) -> Option<Value> {
                self.0.last().cloned()
            }
            fn history_json(&self) -> Vec<Value> {
                self.0.clone()
            }
        }
        let sensor = CurrentSensor::from_provider(Arc::new(HistoryProvider(values)));
        assert_eq!(sensor.history().samples.len(), HISTORY_CAPACITY);
        assert_eq!(sensor.history().samples[0][0], 1_000.0);
    }
}
