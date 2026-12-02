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

/// SHT31 has two legal 7-bit I²C addresses. Transactions are handled by the
/// generic device IR runner; this validator remains for the legacy CLI option.
pub fn validate_address(address: u16) -> Result<u8, String> {
    match address {
        SHT31_DEFAULT_ADDRESS | SHT31_ALT_ADDRESS => Ok(address as u8),
        _ => Err(format!(
            "SHT31 address must be 0x44 or 0x45, got 0x{address:02x}"
        )),
    }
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
}
