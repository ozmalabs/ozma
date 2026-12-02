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

/// Common object-safe interface used by the node's sensor routes and sampler.
pub trait ExpansionSensor: Send + Sync {
    fn address(&self) -> u8;
    fn sensor_type(&self) -> &str;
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
}
