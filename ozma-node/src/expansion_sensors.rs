// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Generic, bounded expansion-sensor lifecycle and route contract.

use std::sync::Arc;

use serde_json::Value;
use tokio::time::{self, Duration};
use tokio_util::sync::CancellationToken;

pub const HISTORY_CAPACITY: usize = 300;
pub const SAMPLE_INTERVAL: Duration = Duration::from_secs(2);
pub const SHT31_DEFAULT_ADDRESS: u16 = 0x44;
pub const SHT31_ALT_ADDRESS: u16 = 0x45;
pub const STUSB4500_I2C_ADDRESSES: [u16; 4] = [0x28, 0x29, 0x2a, 0x2b];
pub const INA226_I2C_ADDRESSES: [u16; 16] = [
    0x40, 0x41, 0x42, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x4b, 0x4c, 0x4d,
    0x4e, 0x4f,
];

/// Convert a human-unit decimal setting to a bounded integer IR parameter.
pub fn scale_decimal_parameter(
    value: f64,
    scale: f64,
    minimum: i64,
    maximum: i64,
    name: &str,
) -> Result<i64, String> {
    if !value.is_finite() || !scale.is_finite() || scale <= 0.0 {
        return Err(format!("{name} must be a finite number"));
    }
    let scaled = (value * scale).round();
    if !scaled.is_finite() || scaled < minimum as f64 || scaled > maximum as f64 {
        return Err(format!(
            "{name} must map to an integer in {minimum}..={maximum} at scale {scale}"
        ));
    }
    Ok(scaled as i64)
}

/// Common object-safe interface used by the node's sensor routes and sampler.
pub trait ExpansionSensor: Send + Sync {
    fn address(&self) -> u8;
    /// I²C address when this sensor is attached over I²C. Non-I²C providers
    /// return `None` so compatibility JSON does not invent an address.
    fn i2c_address(&self) -> Option<u8> {
        Some(self.address())
    }
    /// Stable public identity for this physical sensor instance.
    fn sensor_id(&self) -> String {
        format!("{}-{:02x}", self.sensor_type(), self.address())
    }
    fn sensor_type(&self) -> &str;
    fn sampling_interval(&self) -> Duration {
        SAMPLE_INTERVAL
    }
    fn sample(&self) -> Result<(), String>;
    fn latest_json(&self) -> Option<Value>;
    /// Provider and binding evidence, when the adapter can describe it.
    fn provider_evidence(&self) -> Option<&Value> {
        None
    }
    fn history_json(&self) -> Vec<Value>;
    fn metrics_json(&self) -> Option<Value>;
}

pub async fn run_sampler(sensor: Arc<dyn ExpansionSensor>, shutdown: CancellationToken) {
    let mut ticker = time::interval(sensor.sampling_interval());
    ticker.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => break,
            _ = ticker.tick() => {
                if let Err(error) = sensor.sample() {
                    tracing::debug!(sensor = sensor.sensor_type(), error = %error, "expansion sensor sample unavailable");
                }
                // Sampling is synchronous, so it can take longer than the
                // interval. Start the next period after completion to avoid
                // an immediate catch-up sample when a tick was missed.
                ticker.reset_after(sensor.sampling_interval());
            }
        }
    }
}

#[cfg(test)]
mod sampler_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct SlowFirstSample(AtomicUsize);

    impl ExpansionSensor for SlowFirstSample {
        fn address(&self) -> u8 {
            0x62
        }
        fn sensor_type(&self) -> &str {
            "slow-test"
        }
        fn sampling_interval(&self) -> Duration {
            Duration::from_millis(50)
        }
        fn sample(&self) -> Result<(), String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(100));
            Ok(())
        }
        fn latest_json(&self) -> Option<Value> {
            None
        }
        fn history_json(&self) -> Vec<Value> {
            Vec::new()
        }
        fn metrics_json(&self) -> Option<Value> {
            None
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn delayed_ticks_do_not_burst_after_an_overlong_sample() {
        let sensor = Arc::new(SlowFirstSample(AtomicUsize::new(0)));
        let cancellation = CancellationToken::new();
        let task = tokio::spawn(run_sampler(sensor.clone(), cancellation.clone()));
        tokio::time::sleep(Duration::from_millis(125)).await;
        cancellation.cancel();
        task.await.unwrap();
        assert_eq!(sensor.0.load(Ordering::SeqCst), 1);
    }
}

/// Validate an address against those supported by a declarative device
/// definition. The generic IR adapter separately checks the operator's
/// allowlist for the selected address.
pub fn validate_configured_address(
    address: u16,
    supported: &[u16],
    device_name: &str,
) -> Result<u8, String> {
    if supported.contains(&address) {
        return u8::try_from(address)
            .map_err(|_| format!("{device_name} I²C address must fit 7-bit form"));
    }
    let choices = supported
        .iter()
        .map(|value| format!("0x{value:02x}"))
        .collect::<Vec<_>>()
        .join(" or ");
    Err(format!(
        "{device_name} address must be {choices}, got 0x{address:02x}"
    ))
}

/// SHT31 has two legal 7-bit I²C addresses. Transactions are handled by the
/// generic device IR runner; this validator remains for the legacy CLI option.
pub fn validate_address(address: u16) -> Result<u8, String> {
    validate_configured_address(
        address,
        &[SHT31_DEFAULT_ADDRESS, SHT31_ALT_ADDRESS],
        "SHT31",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_sht31_explicit_address_configuration() {
        assert!(validate_address(0x40).is_err());
        assert!(validate_address(0x44).is_ok());
        assert!(validate_address(0x45).is_ok());
    }

    #[test]
    fn validates_supported_bme280_address_configuration() {
        assert_eq!(
            validate_configured_address(0x76, &[0x76, 0x77], "BME280").unwrap(),
            0x76
        );
        assert_eq!(
            validate_configured_address(0x77, &[0x76, 0x77], "BME280").unwrap(),
            0x77
        );
        assert!(validate_configured_address(0x75, &[0x76, 0x77], "BME280").is_err());
    }

    #[test]
    fn validates_stusb4500_address_pins() {
        for address in STUSB4500_I2C_ADDRESSES {
            assert_eq!(
                validate_configured_address(address, &STUSB4500_I2C_ADDRESSES, "STUSB4500")
                    .unwrap(),
                address as u8
            );
        }
        assert!(validate_configured_address(0x27, &STUSB4500_I2C_ADDRESSES, "STUSB4500").is_err());
        assert!(validate_configured_address(0x2c, &STUSB4500_I2C_ADDRESSES, "STUSB4500").is_err());
    }
}
