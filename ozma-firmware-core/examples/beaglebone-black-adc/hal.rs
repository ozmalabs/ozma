// SPDX-License-Identifier: AGPL-3.0-only
use ozma_firmware_core::{
    DeviceHalOperationV1, DeviceHalRequestV1, DeviceHalResultV1, FirmwareHal, HalError, Target,
    MAX_HAL_TIMEOUT_MS,
};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const CAPABILITY: &str = "adc.read";

pub fn target() -> Target {
    Target {
        family: "ti-am335x".into(),
        model: "beaglebone-black-rev-c".into(),
    }
}

pub struct BoneBlackAdc {
    target: Target,
    capabilities: BTreeSet<String>,
    channel: Option<PathBuf>,
}

impl BoneBlackAdc {
    pub fn discover(sys: &Path) -> io::Result<Self> {
        let compatible = fs::read(sys.join("firmware/devicetree/base/compatible"))?;
        if !compatible
            .split(|byte| *byte == 0)
            .any(|name| name == b"ti,am335x-bone-black")
        {
            return Err(io::Error::other("expected a BeagleBone Black device tree"));
        }

        // The kernel assigns iio:deviceN dynamically. Match the platform
        // parent's DT compatible and then allowlist only its raw AIN0 channel.
        let mut channel = None;
        let devices = match sys.join("bus/iio/devices").read_dir() {
            Ok(devices) => Some(devices),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        for entry in devices.into_iter().flatten() {
            let entry = entry?;
            if !entry
                .file_name()
                .as_encoded_bytes()
                .starts_with(b"iio:device")
            {
                continue;
            }
            let device = entry.path().canonicalize()?;
            let Some(parent) = device.parent() else {
                continue;
            };
            let compatible = match fs::read(parent.join("of_node/compatible")) {
                Ok(compatible) => compatible,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            if !compatible
                .split(|byte| *byte == 0)
                .any(|name| name == b"ti,am3359-adc")
            {
                continue;
            }
            let raw = device.join("in_voltage0_raw");
            if raw.is_file() && channel.replace(raw).is_some() {
                return Err(io::Error::other("ambiguous AM335x AIN0 binding"));
            }
        }
        let capabilities = channel.iter().map(|_| CAPABILITY.into()).collect();
        Ok(Self {
            target: target(),
            capabilities,
            channel,
        })
    }
}

impl FirmwareHal for BoneBlackAdc {
    fn target(&self) -> &Target {
        &self.target
    }

    fn abi(&self) -> u32 {
        1
    }

    fn capabilities(&self) -> &BTreeSet<String> {
        &self.capabilities
    }

    fn invoke(&mut self, request: &DeviceHalRequestV1) -> Result<DeviceHalResultV1, HalError> {
        if request.abi_version != self.abi()
            || request.binding_id != "adc"
            || request.capability != CAPABILITY
            || !matches!(
                request.operation,
                DeviceHalOperationV1::AdcRead { samples: 4 }
            )
        {
            return Err(HalError(
                "AM335x HAL denies operation outside the AIN0 profile".into(),
            ));
        }
        if !(1..=MAX_HAL_TIMEOUT_MS).contains(&request.deadline_ms) {
            return Err(HalError("invalid AIN0 deadline".into()));
        }
        let deadline = Instant::now() + Duration::from_millis(u64::from(request.deadline_ms));
        let channel = self
            .channel
            .as_ref()
            .ok_or_else(|| HalError("AM335x AIN0 unavailable".into()))?;
        let mut total = 0;
        for _ in 0..4 {
            if Instant::now() >= deadline {
                return Err(HalError("AM335x AIN0 deadline elapsed".into()));
            }
            total +=
                read_raw(channel).map_err(|error| HalError(format!("AM335x AIN0: {error}")))?;
        }
        if Instant::now() >= deadline {
            return Err(HalError("AM335x AIN0 deadline elapsed".into()));
        }
        Ok(DeviceHalResultV1::Integer(total / 4))
    }
}

fn read_raw(channel: &Path) -> io::Result<i64> {
    let mut text = String::new();
    File::open(channel)?.take(32).read_to_string(&mut text)?;
    text.trim()
        .parse::<i64>()
        .ok()
        .filter(|value| text.len() < 32 && (0..=4095).contains(value))
        .ok_or_else(|| io::Error::other("expected a 12-bit unsigned raw value"))
}
