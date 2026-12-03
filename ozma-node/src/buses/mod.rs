// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Opt-in, bounded 1-Wire, I²C, SPI, GPIO, and SocketCAN bus surfaces.
//!
//! Nothing here is auto-detected or probed by default. Each protocol is only
//! usable after the operator supplies an explicit allowlist or flag:
//!
//! * `--onewire` enables the read-only Linux 1-Wire sysfs surface
//!   (`/sys/bus/w1/devices`), or an explicit sysfs root for containers/tests.
//! * `--i2c-allow BUS:ADDR,...` is the complete set of I²C bus/address pairs the
//!   node may touch. There is no implicit bus 0, no scan of unlisted buses, and
//!   reserved/broadcast addresses are rejected before any `open(2)`.
//! * `--spi-allow /dev/spidevX.Y` is the complete set of SPI device nodes the
//!   node may touch. Paths are validated and compared lexically; no globbing,
//!   auto-detection, or fallback device is used.
//! * `--gpio-allow CHIP:LINE[:input|output]` is the complete set of GPIO lines
//!   the node may touch. Input is the default; writes/pulses need `:output`.
//!   There is no chip-wide operation and no default line probing.
//! * `--can-allow IFACE[:send]` is the complete set of CAN interfaces. Capture
//!   and status are read-only; `:send` (or `--can-send-allow`) opts one exact
//!   interface into transmission. No bus-off/restart operation exists.
//! * `--iio-allow DEVICE:CHANNEL` is a read-only IIO sysfs allowlist.
//! * `--pwm-allow CHIP:CHANNEL[:export]` is the complete PWM sysfs allowlist;
//!   writes are bounded and `:export` is the only way a missing channel is
//!   created. There is no unexport operation.
//! * `--ddc-allow BUS:ADDR[:write]` is the DDC/CI allowlist. Every pair must
//!   already appear in `--i2c-allow`; writes additionally need `:write`.
//! * `GET /buses/pmbus/{bus}/{addr}` is best-effort PMBus identification for an
//!   already-allowlisted I²C address; it never probes another address.
//!
//! Bounds are explicit: one SPI transfer, one I²C/SMBus block, one GPIO pulse,
//! one CAN frame/capture buffer, one PWM period/duty pair, the number of listed
//! devices, and the `i2cdetect`/`ip` deadlines. Every route returns a typed
//! `bus.*` failure instead of an empty success. The router contains no
//! authentication: mount it **behind** the node bearer guard.
//!
//! `BusState` is mounted by `controller_compat::compat_router` via
//! `.merge(crate::buses::router(state.buses.clone()))` and built in `main` with
//! [`BusConfig::from_cli_full`]. `BusState::default()` is a valid, fully
//! unconfigured state: every implemented route answers a typed
//! `bus.not-configured` 503 and no device or socket is opened.

pub mod can;
pub mod ddc;
pub mod device_ir;
pub mod gpio;
pub mod i2c;
pub mod iio;
pub mod modbus_rtu;
pub mod onewire;
pub mod pmbus;
pub mod pwm;
pub mod spi;

use std::path::{Component, Path};
use std::sync::Arc;
use std::time::Duration;

use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;
use serde_json::{json, Value};

use onewire::{OneWire, OneWireConfig};

/// Default upper bound for one SPI transfer or one I²C block-oriented payload.
pub const DEFAULT_MAX_TRANSFER_BYTES: usize = 4096;
/// Hard upper bound for one SPI transfer (or a hex-encoded request body).
pub const MAX_TRANSFER_BYTES: usize = 64 * 1024;
/// SMBus block reads/writes carry at most 32 data bytes.
pub const MAX_BLOCK_BYTES: usize = 32;
/// Default SMBus block bound.
pub const DEFAULT_MAX_BLOCK_BYTES: usize = 32;
/// Default maximum number of devices/buses reported or allowlisted.
pub const DEFAULT_MAX_DEVICES: usize = 64;
/// Hard upper bound for devices/buses in one configuration or response.
pub const MAX_DEVICES: usize = 256;
/// Default number of recent CAN frames kept per allowlisted interface.
pub const DEFAULT_MAX_CAN_FRAMES: usize = 128;
/// Hard upper bound for one interface's CAN capture buffer.
pub const MAX_CAN_FRAMES: usize = 1024;
/// Shortest accepted GPIO pulse.
pub const MIN_GPIO_PULSE_MS: u64 = 1;
/// Longest accepted GPIO pulse.
pub const MAX_GPIO_PULSE_MS: u64 = 5_000;
/// Default 1-Wire sysfs root.
pub const DEFAULT_ONEWIRE_ROOT: &str = "/sys/bus/w1/devices";
/// Request-body ceiling: the largest hex payload plus JSON framing.
pub const MAX_REQUEST_BODY_BYTES: usize = MAX_TRANSFER_BYTES * 2 + 4096;
/// Longest error/detail string copied into a response or log.
pub const MAX_ERROR_DETAIL: usize = 400;

fn bounded(value: impl Into<String>) -> String {
    value.into().chars().take(MAX_ERROR_DETAIL).collect()
}

/// Typed bus failure with a stable `bus.*` code.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum BusError {
    /// No protocol was enabled with `--onewire`, `--i2c-allow`, or `--spi-allow`.
    #[error("no bus protocol is configured on this node")]
    NotConfigured,
    /// The bus/device is configured but absent, unreadable, or no longer present.
    #[error("bus or device unavailable: {detail}")]
    Unavailable { detail: String },
    /// The exact bus/address or device is not in the operator allowlist.
    #[error("not allowed by the node bus allowlist: {detail}")]
    NotAllowed { detail: String },
    /// The kernel denied access to the device (typically a group/ACL issue).
    #[error("permission denied by the kernel for the bus device: {detail}")]
    PermissionDenied { detail: String },
    /// The line, socket, or bus is already claimed by another consumer.
    #[error("bus resource is busy: {detail}")]
    Busy { detail: String },
    /// A malformed id, body, operation, or out-of-range bound.
    #[error("invalid bus request: {detail}")]
    InvalidRequest { detail: String },
    /// The kernel/backend returned an I/O failure after the request was accepted.
    #[error("bus I/O failed: {detail}")]
    IoFailed { detail: String },
    /// This platform/backing tool cannot implement the requested operation.
    #[error("unsupported bus operation: {detail}")]
    Unsupported { detail: String },
    /// A bounded operation deadline expired.
    #[error("bus operation timed out: {detail}")]
    Timeout { detail: String },
}

impl BusError {
    /// Stable machine-readable code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotConfigured => "bus.not-configured",
            Self::Unavailable { .. } => "bus.unavailable",
            Self::NotAllowed { .. } => "bus.not-allowed",
            Self::PermissionDenied { .. } => "bus.permission-denied",
            Self::Busy { .. } => "bus.busy",
            Self::InvalidRequest { .. } => "bus.invalid-request",
            Self::IoFailed { .. } => "bus.io-failed",
            Self::Unsupported { .. } => "bus.unsupported",
            Self::Timeout { .. } => "bus.timeout",
        }
    }

    /// HTTP status for this failure.
    pub fn status(&self) -> StatusCode {
        match self {
            Self::NotConfigured | Self::Unavailable { .. } => StatusCode::SERVICE_UNAVAILABLE,
            Self::NotAllowed { .. } | Self::PermissionDenied { .. } => StatusCode::FORBIDDEN,
            Self::Busy { .. } => StatusCode::CONFLICT,
            Self::InvalidRequest { .. } => StatusCode::BAD_REQUEST,
            Self::IoFailed { .. } => StatusCode::BAD_GATEWAY,
            Self::Unsupported { .. } => StatusCode::NOT_IMPLEMENTED,
            Self::Timeout { .. } => StatusCode::GATEWAY_TIMEOUT,
        }
    }

    /// Operator-facing remediation text.
    pub fn remediation(&self) -> &'static str {
        match self {
            Self::NotConfigured => {
                "Start the node with --onewire, --i2c-allow BUS:ADDR,..., --spi-allow /dev/spidevX.Y, --gpio-allow CHIP:LINE[:input|output], --can-allow IFACE[:send], --iio-allow DEVICE:CHANNEL, --pwm-allow CHIP:CHANNEL[:export], and/or --ddc-allow BUS:ADDR[:write]; nothing is probed without an explicit allowlist."
            }
            Self::Unavailable { .. } => {
                "Check the explicit sysfs root, device node, GPIO chip, PWM channel/export, IIO channel, or CAN interface; the node never falls back to a different bus, chip, or interface."
            }
            Self::NotAllowed { .. } => {
                "Add the exact bus/address pair, /dev/spidevX.Y path, GPIO chip/line, CAN interface, IIO device/channel, PWM chip/channel (plus :export if needed), or DDC pair (plus :write) to the corresponding --*-allow flag. The node never probes unlisted hardware."
            }
            Self::PermissionDenied { .. } => {
                "Grant the node user access to the named /dev/gpiochipN, CAN interface, or bus node (group/ACL), then retry; the exact allowlist entry is already present."
            }
            Self::Busy { .. } => {
                "Another process or request currently owns the GPIO line, CAN socket, or bus target. Retry after it releases the resource."
            }
            Self::InvalidRequest { .. } => {
                "Check the route id, JSON body, operation spelling, and the advertised limits."
            }
            Self::IoFailed { .. } => {
                "Inspect the node log and the underlying kernel driver; the requested bus/address was already allowlisted."
            }
            Self::Unsupported { .. } => {
                "Install i2c-tools (i2cdetect) / iproute2 (`ip`) or run on a platform with Linux i2c-dev, spidev, GPIO chardev, and SocketCAN support."
            }
            Self::Timeout { .. } => {
                "Check the bus wiring and reduce the scan or transfer size; the operation is strictly bounded."
            }
        }
    }

    fn body(&self) -> Value {
        json!({
            "ok": false,
            "supported": !matches!(self, Self::Unsupported { .. }),
            "configured": !matches!(self, Self::NotConfigured),
            "available": false,
            "code": self.code(),
            "error": self.to_string(),
            "remediation": self.remediation(),
        })
    }
}

impl IntoResponse for BusError {
    fn into_response(self) -> Response {
        let status = self.status();
        let mut response = (status, Json(self.body())).into_response();
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
        response
    }
}

fn invalid_request(detail: impl Into<String>) -> BusError {
    BusError::InvalidRequest {
        detail: bounded(detail),
    }
}

fn io_failed(detail: impl Into<String>) -> BusError {
    BusError::IoFailed {
        detail: bounded(detail),
    }
}

fn unavailable(detail: impl Into<String>) -> BusError {
    BusError::Unavailable {
        detail: bounded(detail),
    }
}

/// Validated bus configuration.
///
/// `BusConfig::default()` is valid and enables nothing.
#[derive(Clone, Debug)]
pub struct BusConfig {
    /// Read-only 1-Wire sysfs root, or `None` when `--onewire` was not supplied.
    pub onewire: Option<OneWireConfig>,
    /// Exact I²C bus/address allowlist.
    pub i2c: i2c::I2cConfig,
    /// Exact SPI device-node allowlist.
    pub spi: spi::SpiConfig,
    /// Exact GPIO chip/line allowlist and per-line direction.
    pub gpio: gpio::GpioConfig,
    /// Exact CAN interface allowlist and per-interface send opt-in.
    pub can: can::CanConfig,
    /// Read-only IIO device/channel allowlist.
    pub iio: iio::IioConfig,
    /// Exact PWM chip/channel allowlist and per-channel export opt-in.
    pub pwm: pwm::PwmConfig,
    /// Exact DDC/CI bus/address allowlist and per-pair write opt-in.
    pub ddc: ddc::DdcConfig,
    /// Maximum bytes in one SPI transfer (and the hex payload bound).
    pub max_transfer_bytes: usize,
    /// Maximum SMBus block bytes.
    pub max_block_bytes: usize,
    /// Maximum devices/buses reported or allowlisted.
    pub max_devices: usize,
    /// Per-interface CAN capture buffer bound.
    pub max_can_frames: usize,
}

impl Default for BusConfig {
    fn default() -> Self {
        Self {
            onewire: None,
            i2c: i2c::I2cConfig::default(),
            spi: spi::SpiConfig::default(),
            gpio: gpio::GpioConfig::default(),
            can: can::CanConfig::default(),
            iio: iio::IioConfig::default(),
            pwm: pwm::PwmConfig::default(),
            ddc: ddc::DdcConfig::default(),
            max_transfer_bytes: DEFAULT_MAX_TRANSFER_BYTES,
            max_block_bytes: DEFAULT_MAX_BLOCK_BYTES,
            max_devices: DEFAULT_MAX_DEVICES,
            max_can_frames: DEFAULT_MAX_CAN_FRAMES,
        }
    }
}

impl BusConfig {
    /// An unconfigured configuration with default bounds.
    pub fn new() -> Self {
        Self::default()
    }

    /// Enable the read-only 1-Wire surface at `root`.
    pub fn with_onewire(mut self, root: impl Into<std::path::PathBuf>) -> Result<Self, BusError> {
        self.onewire = Some(OneWireConfig::new(root)?);
        Ok(self)
    }

    /// Replace the I²C allowlist. Each string may contain comma/space separated
    /// `BUS:ADDR` entries.
    pub fn with_i2c_allow(mut self, entries: &[String]) -> Result<Self, BusError> {
        self.i2c = i2c::I2cConfig::from_entries(entries)?;
        Ok(self)
    }

    /// Replace the SPI allowlist. Each string may contain comma/space separated
    /// `/dev/spidevX.Y` paths.
    pub fn with_spi_allow(mut self, entries: &[String]) -> Result<Self, BusError> {
        self.spi = spi::SpiConfig::from_entries(entries)?;
        Ok(self)
    }

    /// Replace the GPIO allowlist. Each string may contain comma/space separated
    /// `CHIP:LINE[:input|output]` entries; the default direction is input.
    pub fn with_gpio_allow(mut self, entries: &[String]) -> Result<Self, BusError> {
        self.gpio = gpio::GpioConfig::from_entries(entries)?;
        Ok(self)
    }

    /// Replace the CAN interface allowlist. `IFACE:send` opts one exact
    /// interface into `POST /buses/can/{iface}/send`.
    pub fn with_can_allow(mut self, entries: &[String]) -> Result<Self, BusError> {
        self.can = can::CanConfig::from_allow_entries(entries, std::iter::empty::<&str>())?;
        Ok(self)
    }

    /// Replace the CAN allowlist with a separate send allowlist. Every name in
    /// `send_entries` must also be present in `entries`.
    pub fn with_can_allow_and_send(
        mut self,
        entries: &[String],
        send_entries: &[String],
    ) -> Result<Self, BusError> {
        self.can = can::CanConfig::from_allow_entries(entries, send_entries)?;
        Ok(self)
    }

    /// Opt in/out of SMBus PEC on every I²C transaction.
    pub fn with_i2c_pec(mut self, pec: bool) -> Self {
        self.i2c = self.i2c.clone().with_pec(pec);
        self
    }

    /// Replace the read-only IIO allowlist. Each string may contain
    /// comma/space separated `DEVICE:CHANNEL` entries.
    pub fn with_iio_allow(mut self, entries: &[String]) -> Result<Self, BusError> {
        let root = self.iio.root().to_path_buf();
        self.iio = iio::IioConfig::from_entries(entries)?.with_root(root)?;
        Ok(self)
    }

    /// Set the IIO sysfs root (default `/sys/bus/iio/devices`).
    pub fn with_iio_root(mut self, root: impl Into<std::path::PathBuf>) -> Result<Self, BusError> {
        let root = root.into();
        self.iio = self.iio.clone().with_root(root)?;
        Ok(self)
    }

    /// Replace the PWM allowlist. Each string may contain comma/space
    /// separated `CHIP:CHANNEL[:export]` entries.
    pub fn with_pwm_allow(mut self, entries: &[String]) -> Result<Self, BusError> {
        let root = self.pwm.root().to_path_buf();
        self.pwm = pwm::PwmConfig::from_entries(entries)?.with_root(root)?;
        Ok(self)
    }

    /// Set the PWM sysfs root (default `/sys/class/pwm`).
    pub fn with_pwm_root(mut self, root: impl Into<std::path::PathBuf>) -> Result<Self, BusError> {
        let root = root.into();
        self.pwm = self.pwm.clone().with_root(root)?;
        Ok(self)
    }

    /// Replace the DDC/CI allowlist. Each entry must also be in the I²C
    /// allowlist; [`BusConfig::validate`] enforces that cross-check.
    pub fn with_ddc_allow(mut self, entries: &[String]) -> Result<Self, BusError> {
        self.ddc = ddc::DdcConfig::from_entries(entries)?;
        Ok(self)
    }

    /// Set the per-interface CAN capture buffer bound.
    pub fn with_max_can_frames(mut self, max_can_frames: usize) -> Self {
        self.max_can_frames = max_can_frames;
        self
    }

    /// Set the transfer/block/device bounds.
    pub fn with_limits(
        mut self,
        max_transfer_bytes: usize,
        max_block_bytes: usize,
        max_devices: usize,
    ) -> Self {
        self.max_transfer_bytes = max_transfer_bytes;
        self.max_block_bytes = max_block_bytes;
        self.max_devices = max_devices;
        self
    }

    /// Build from the planned CLI values with default bounds.
    ///
    /// `onewire` follows clap bool semantics: `None` disables the surface,
    /// `Some("")`/`Some("true")` uses [`DEFAULT_ONEWIRE_ROOT`], and any other
    /// value is an explicit sysfs root.
    pub fn from_cli(
        onewire: Option<&str>,
        i2c_allow: &[String],
        spi_allow: &[String],
    ) -> Result<Self, BusError> {
        Self::from_cli_with_limits(
            onewire,
            i2c_allow,
            spi_allow,
            DEFAULT_MAX_TRANSFER_BYTES,
            DEFAULT_MAX_BLOCK_BYTES,
            DEFAULT_MAX_DEVICES,
        )
    }

    /// Build from the planned CLI values with explicit bounds.
    pub fn from_cli_with_limits(
        onewire: Option<&str>,
        i2c_allow: &[String],
        spi_allow: &[String],
        max_transfer_bytes: usize,
        max_block_bytes: usize,
        max_devices: usize,
    ) -> Result<Self, BusError> {
        let mut config =
            Self::default().with_limits(max_transfer_bytes, max_block_bytes, max_devices);
        if let Some(value) = onewire {
            let value = value.trim();
            let root = match value {
                "" | "true" | "1" => std::path::PathBuf::from(DEFAULT_ONEWIRE_ROOT),
                other => std::path::PathBuf::from(other),
            };
            config.onewire = Some(OneWireConfig::new(root)?);
        }
        config.i2c = i2c::I2cConfig::from_entries(i2c_allow)?;
        config.spi = spi::SpiConfig::from_entries(spi_allow)?;
        config.validate()?;
        Ok(config)
    }

    /// Build from every bus CLI value, including GPIO and CAN.
    ///
    /// This is the node's startup path. `onewire` keeps the clap semantics
    /// documented on [`Self::from_cli`]; `gpio_allow`, `can_allow`, and
    /// `can_send_allow` are the exact repeatable/comma-separated allowlists.
    #[allow(clippy::too_many_arguments)]
    pub fn from_cli_full(
        onewire: Option<&str>,
        i2c_allow: &[String],
        spi_allow: &[String],
        gpio_allow: &[String],
        can_allow: &[String],
        can_send_allow: &[String],
        max_transfer_bytes: usize,
        max_block_bytes: usize,
        max_devices: usize,
        max_can_frames: usize,
    ) -> Result<Self, BusError> {
        Self::from_cli_all(
            onewire,
            i2c_allow,
            spi_allow,
            gpio_allow,
            can_allow,
            can_send_allow,
            &[],
            None,
            &[],
            None,
            &[],
            false,
            max_transfer_bytes,
            max_block_bytes,
            max_devices,
            max_can_frames,
        )
    }

    /// Build from every bus CLI value, including IIO, PWM, PMBus/PEC, and
    /// DDC/CI.
    ///
    /// `iio_root`/`pwm_root` follow the same optional-path convention as the
    /// 1-Wire root: `None` keeps the kernel default, and an explicit absolute
    /// path is used for staging/tests. DDC entries are cross-checked against
    /// the final I²C allowlist in [`Self::validate`].
    #[allow(clippy::too_many_arguments)]
    pub fn from_cli_all(
        onewire: Option<&str>,
        i2c_allow: &[String],
        spi_allow: &[String],
        gpio_allow: &[String],
        can_allow: &[String],
        can_send_allow: &[String],
        iio_allow: &[String],
        iio_root: Option<&str>,
        pwm_allow: &[String],
        pwm_root: Option<&str>,
        ddc_allow: &[String],
        i2c_pec: bool,
        max_transfer_bytes: usize,
        max_block_bytes: usize,
        max_devices: usize,
        max_can_frames: usize,
    ) -> Result<Self, BusError> {
        let mut config = Self::default()
            .with_limits(max_transfer_bytes, max_block_bytes, max_devices)
            .with_max_can_frames(max_can_frames);
        if let Some(value) = onewire {
            let value = value.trim();
            let root = match value {
                "" | "true" | "1" => std::path::PathBuf::from(DEFAULT_ONEWIRE_ROOT),
                other => std::path::PathBuf::from(other),
            };
            config.onewire = Some(OneWireConfig::new(root)?);
        }
        config.i2c = i2c::I2cConfig::from_entries(i2c_allow)?.with_pec(i2c_pec);
        config.spi = spi::SpiConfig::from_entries(spi_allow)?;
        config.gpio = gpio::GpioConfig::from_entries(gpio_allow)?;
        config.can = can::CanConfig::from_allow_entries(can_allow, can_send_allow)?;
        config.iio = iio::IioConfig::from_entries(iio_allow)?;
        if let Some(root) = iio_root.map(str::trim).filter(|root| !root.is_empty()) {
            config.iio = config.iio.with_root(root)?;
        }
        config.pwm = pwm::PwmConfig::from_entries(pwm_allow)?;
        if let Some(root) = pwm_root.map(str::trim).filter(|root| !root.is_empty()) {
            config.pwm = config.pwm.with_root(root)?;
        }
        config.ddc = ddc::DdcConfig::from_entries(ddc_allow)?;
        config.validate()?;
        Ok(config)
    }

    /// Validate every bound and allowlist entry before any device is opened.
    pub fn validate(&self) -> Result<(), BusError> {
        if !(1..=MAX_TRANSFER_BYTES).contains(&self.max_transfer_bytes) {
            return Err(invalid_request(format!(
                "max transfer bytes must be between 1 and {MAX_TRANSFER_BYTES}"
            )));
        }
        if !(1..=MAX_BLOCK_BYTES).contains(&self.max_block_bytes) {
            return Err(invalid_request(format!(
                "max block bytes must be between 1 and {MAX_BLOCK_BYTES}"
            )));
        }
        if !(1..=MAX_DEVICES).contains(&self.max_devices) {
            return Err(invalid_request(format!(
                "max devices must be between 1 and {MAX_DEVICES}"
            )));
        }
        if !(1..=MAX_CAN_FRAMES).contains(&self.max_can_frames) {
            return Err(invalid_request(format!(
                "max CAN frames must be between 1 and {MAX_CAN_FRAMES}"
            )));
        }
        if let Some(onewire) = &self.onewire {
            onewire.validate()?;
        }
        self.i2c.validate()?;
        self.spi.validate()?;
        self.gpio.validate()?;
        self.can.validate()?;
        self.iio.validate()?;
        self.pwm.validate()?;
        self.ddc.validate()?;
        if self.i2c.total_addresses() > self.max_devices {
            return Err(invalid_request(format!(
                "I2C allowlist contains {} addresses, above the max-devices bound of {}",
                self.i2c.total_addresses(),
                self.max_devices
            )));
        }
        if self.spi.len() > self.max_devices {
            return Err(invalid_request(format!(
                "SPI allowlist contains {} devices, above the max-devices bound of {}",
                self.spi.len(),
                self.max_devices
            )));
        }
        if self.gpio.total_lines() > self.max_devices {
            return Err(invalid_request(format!(
                "GPIO allowlist contains {} lines, above the max-devices bound of {}",
                self.gpio.total_lines(),
                self.max_devices
            )));
        }
        if self.can.len() > self.max_devices {
            return Err(invalid_request(format!(
                "CAN allowlist contains {} interfaces, above the max-devices bound of {}",
                self.can.len(),
                self.max_devices
            )));
        }
        if self.iio.total_channels() > self.max_devices {
            return Err(invalid_request(format!(
                "IIO allowlist contains {} channels, above the max-devices bound of {}",
                self.iio.total_channels(),
                self.max_devices
            )));
        }
        if self.pwm.total_channels() > self.max_devices {
            return Err(invalid_request(format!(
                "PWM allowlist contains {} channels, above the max-devices bound of {}",
                self.pwm.total_channels(),
                self.max_devices
            )));
        }
        if self.ddc.total_addresses() > self.max_devices {
            return Err(invalid_request(format!(
                "DDC allowlist contains {} addresses, above the max-devices bound of {}",
                self.ddc.total_addresses(),
                self.max_devices
            )));
        }
        // DDC is a protocol layered on I²C: every DDC pair must already be an
        // exact I²C allowlist entry. This can only narrow, never widen, the I²C
        // surface.
        for bus in self.ddc.bus_numbers() {
            for address in self
                .ddc
                .addresses(bus)
                .into_iter()
                .flatten()
                .map(|(a, _)| *a)
            {
                if !self.i2c.allows(bus, address) {
                    return Err(invalid_request(format!(
                        "DDC bus {bus} address 0x{address:02x} is not present in --i2c-allow; add --i2c-allow {bus}:0x{address:02x} first"
                    )));
                }
            }
        }
        Ok(())
    }
}

/// Advertised bus bounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct BusLimits {
    pub max_transfer_bytes: usize,
    pub max_block_bytes: usize,
    pub max_devices: usize,
    pub max_can_frames: usize,
    pub min_pulse_ms: u64,
    pub max_pulse_ms: u64,
    pub max_pwm_period_ns: u64,
    pub max_pwm_channel: u32,
    pub max_ddc_capabilities_bytes: usize,
}

/// 1-Wire facts in `GET /buses/status`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct OneWireStatus {
    pub configured: bool,
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    /// Number of valid device directories, bounded by `max_devices`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub devices: Option<usize>,
}

/// I²C facts in `GET /buses/status`. This is a configuration/metadata summary;
/// it never scans or probes a bus.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct I2cStatus {
    pub configured: bool,
    pub buses: usize,
    pub addresses: usize,
    pub available_buses: usize,
    /// SMBus PEC was opted into with `--i2c-pec`.
    pub pec: bool,
}

/// SPI facts in `GET /buses/status`. This only stats allowlisted nodes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct SpiStatus {
    pub configured: bool,
    pub devices: usize,
    pub available_devices: usize,
}

/// GPIO facts in `GET /buses/status`. This only stats `/dev/gpiochipN`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct GpioStatus {
    pub configured: bool,
    pub chips: usize,
    pub lines: usize,
    pub output_lines: usize,
    pub available_lines: usize,
}

/// CAN facts in `GET /buses/status`. This only stats `/sys/class/net`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct CanStatusSummary {
    pub configured: bool,
    pub interfaces: usize,
    pub send_interfaces: usize,
    pub available_interfaces: usize,
}

/// IIO facts in `GET /buses/status`. This only stats allowlisted devices.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct IioStatus {
    pub configured: bool,
    pub devices: usize,
    pub channels: usize,
    pub available_devices: usize,
}

/// PWM facts in `GET /buses/status`. This only stats allowlisted chips/channels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct PwmStatus {
    pub configured: bool,
    pub chips: usize,
    pub channels: usize,
    pub export_channels: usize,
    pub exported_channels: usize,
    pub available_chips: usize,
}

/// DDC/CI facts in `GET /buses/status`. This only stats bus device nodes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct DdcStatus {
    pub configured: bool,
    pub addresses: usize,
    pub write_addresses: usize,
    pub available_buses: usize,
}

/// PMBus uses the I²C allowlist; this advertises that identification is
/// available for every allowlisted address.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct PmbusStatus {
    pub configured: bool,
    pub addresses: usize,
    pub pec: bool,
}

/// `GET /buses/status` response.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BusStatus {
    pub ok: bool,
    pub supported: bool,
    /// These routes are mounted behind the node bearer guard.
    pub guarded: bool,
    pub onewire: OneWireStatus,
    pub i2c: I2cStatus,
    pub spi: SpiStatus,
    pub gpio: GpioStatus,
    pub can: CanStatusSummary,
    pub iio: IioStatus,
    pub pwm: PwmStatus,
    pub ddc: DdcStatus,
    pub pmbus: PmbusStatus,
    pub limits: BusLimits,
}

struct BusInner {
    config: BusConfig,
    onewire: Option<OneWire>,
    i2c: Arc<dyn i2c::I2cBackend>,
    spi: Arc<dyn spi::SpiBackend>,
    gpio: Arc<dyn gpio::GpioBackend>,
    can: Arc<dyn can::CanBackend>,
    ddc: Arc<dyn ddc::DdcBackend>,
    /// Per-line mutual exclusion for GPIO writes/pulses.
    gpio_locks: std::sync::Mutex<std::collections::BTreeSet<(String, u32)>>,
    /// Per-interface mutual exclusion for outbound CAN sockets.
    can_send_locks: std::sync::Mutex<std::collections::BTreeSet<String>>,
    modbus_rtu: std::sync::RwLock<Option<modbus_rtu::HttpService>>,
}

/// Shared, opt-in bus service.
///
/// Construct with [`BusState::new`] for the real Linux backends, or
/// [`BusState::with_backends`] to inject fake/deterministic backends in tests.
#[derive(Clone)]
pub struct BusState {
    inner: Arc<BusInner>,
}

impl Default for BusState {
    fn default() -> Self {
        Self::new(BusConfig::default())
            .unwrap_or_else(|error| panic!("default bus configuration must be valid: {error}"))
    }
}

impl BusState {
    /// Build a service over the real Linux backends. No device is opened here.
    pub fn new(config: BusConfig) -> Result<Self, BusError> {
        Self::with_backends(
            config,
            Arc::new(i2c::RealI2cBackend),
            Arc::new(spi::RealSpiBackend),
        )
    }

    /// Build a service with explicit I²C/SPI backends and the real GPIO/CAN
    /// backends. Kept for the existing bus tests and callers.
    pub fn with_backends(
        config: BusConfig,
        i2c: Arc<dyn i2c::I2cBackend>,
        spi: Arc<dyn spi::SpiBackend>,
    ) -> Result<Self, BusError> {
        Self::with_all_backends(
            config,
            i2c,
            spi,
            Arc::new(gpio::RealGpioBackend::default()),
            Arc::new(can::RealCanBackend::default()),
        )
    }

    /// Build a service with explicit backends. No device is opened here.
    pub fn with_all_backends(
        config: BusConfig,
        i2c: Arc<dyn i2c::I2cBackend>,
        spi: Arc<dyn spi::SpiBackend>,
        gpio: Arc<dyn gpio::GpioBackend>,
        can: Arc<dyn can::CanBackend>,
    ) -> Result<Self, BusError> {
        Self::with_all_backends_and_ddc(config, i2c, spi, gpio, can, Arc::new(ddc::RealDdcBackend))
    }

    /// Build a service with every backend explicit, including the DDC/CI
    /// backend used by tests.
    pub fn with_all_backends_and_ddc(
        config: BusConfig,
        i2c: Arc<dyn i2c::I2cBackend>,
        spi: Arc<dyn spi::SpiBackend>,
        gpio: Arc<dyn gpio::GpioBackend>,
        can: Arc<dyn can::CanBackend>,
        ddc: Arc<dyn ddc::DdcBackend>,
    ) -> Result<Self, BusError> {
        config.validate()?;
        let onewire = config.onewire.clone().map(OneWire::new);
        Ok(Self {
            inner: Arc::new(BusInner {
                config,
                onewire,
                i2c,
                spi,
                gpio,
                can,
                ddc,
                gpio_locks: std::sync::Mutex::new(std::collections::BTreeSet::new()),
                can_send_locks: std::sync::Mutex::new(std::collections::BTreeSet::new()),
                modbus_rtu: std::sync::RwLock::new(None),
            }),
        })
    }

    /// Effective validated configuration.
    pub fn config(&self) -> &BusConfig {
        &self.inner.config
    }

    /// Attach one explicitly configured Modbus RTU bus before building the
    /// API router. RTU remains unavailable by default.
    pub fn with_modbus_rtu(self, service: modbus_rtu::HttpService) -> Self {
        *self
            .inner
            .modbus_rtu
            .write()
            .unwrap_or_else(|p| p.into_inner()) = Some(service);
        self
    }

    /// Advertised bounds.
    pub fn limits(&self) -> BusLimits {
        BusLimits {
            max_transfer_bytes: self.inner.config.max_transfer_bytes,
            max_block_bytes: self.inner.config.max_block_bytes,
            max_devices: self.inner.config.max_devices,
            max_can_frames: self.inner.config.max_can_frames,
            min_pulse_ms: MIN_GPIO_PULSE_MS,
            max_pulse_ms: MAX_GPIO_PULSE_MS,
            max_pwm_period_ns: pwm::MAX_PWM_PERIOD_NS,
            max_pwm_channel: pwm::MAX_PWM_CHANNEL,
            max_ddc_capabilities_bytes: ddc::MAX_DDC_CAPABILITIES_BYTES,
        }
    }

    /// Configuration and metadata summary. This performs no I²C/SPI probing.
    pub fn status(&self) -> BusStatus {
        let onewire = match &self.inner.onewire {
            None => OneWireStatus {
                configured: false,
                available: false,
                root: None,
                devices: None,
            },
            Some(service) => {
                let available = service.root().is_dir();
                let devices = if available {
                    service
                        .listing(self.inner.config.max_devices)
                        .ok()
                        .map(|listing| listing.matched)
                } else {
                    None
                };
                OneWireStatus {
                    configured: true,
                    available,
                    root: Some(service.root().display().to_string()),
                    devices,
                }
            }
        };

        let mut buses = 0usize;
        let mut addresses = 0usize;
        let mut available_buses = 0usize;
        for bus in self.inner.config.i2c.bus_numbers() {
            buses += 1;
            addresses += self
                .inner
                .config
                .i2c
                .addresses(bus)
                .map_or(0, |set| set.len());
            if Path::new(&i2c::device_path(bus)).exists() {
                available_buses += 1;
            }
        }

        let devices = self.inner.config.spi.len();
        let available_devices = self
            .inner
            .config
            .spi
            .devices()
            .filter(|path| path.exists())
            .count();

        let gpio_chips: std::collections::BTreeSet<&String> =
            self.inner.config.gpio.chips().collect();
        let mut output_lines = 0usize;
        let mut available_lines = 0usize;
        for chip in self.inner.config.gpio.chips() {
            let device_present = Path::new(&gpio::device_path(chip)).exists();
            for (_, direction) in self.inner.config.gpio.lines(chip).into_iter().flatten() {
                if *direction == gpio::GpioDirection::Output {
                    output_lines += 1;
                }
                if device_present {
                    available_lines += 1;
                }
            }
        }

        let can_interfaces = self.inner.config.can.ifaces().collect::<Vec<_>>();
        let available_interfaces = can_interfaces
            .iter()
            .filter(|iface| can::interface_present(iface))
            .count();

        let iio_devices = self.inner.config.iio.devices().count();
        let iio_available_devices = self
            .inner
            .config
            .iio
            .devices()
            .filter(|device| self.inner.config.iio.root().join(device).is_dir())
            .count();

        let pwm_chips = self.inner.config.pwm.chips().count();
        let pwm_available_chips = self
            .inner
            .config
            .pwm
            .chips()
            .filter(|chip| self.inner.config.pwm.root().join(chip).is_dir())
            .count();
        let mut pwm_exported = 0usize;
        for chip in self.inner.config.pwm.chips() {
            for channel in self
                .inner
                .config
                .pwm
                .channels(chip)
                .into_iter()
                .flatten()
                .map(|(c, _)| *c)
            {
                let dir = self
                    .inner
                    .config
                    .pwm
                    .root()
                    .join(chip)
                    .join(format!("pwm{channel}"));
                if dir.is_dir() {
                    pwm_exported += 1;
                }
            }
        }

        let ddc_available_buses = self
            .inner
            .config
            .ddc
            .bus_numbers()
            .filter(|bus| Path::new(&i2c::device_path(*bus)).exists())
            .count();

        BusStatus {
            ok: true,
            supported: true,
            guarded: true,
            onewire,
            i2c: I2cStatus {
                configured: self.inner.config.i2c.is_configured(),
                buses,
                addresses,
                available_buses,
                pec: self.inner.config.i2c.pec_enabled(),
            },
            spi: SpiStatus {
                configured: self.inner.config.spi.is_configured(),
                devices,
                available_devices,
            },
            gpio: GpioStatus {
                configured: self.inner.config.gpio.is_configured(),
                chips: gpio_chips.len(),
                lines: self.inner.config.gpio.total_lines(),
                output_lines,
                available_lines,
            },
            can: CanStatusSummary {
                configured: self.inner.config.can.is_configured(),
                interfaces: can_interfaces.len(),
                send_interfaces: self.inner.config.can.send_ifaces().count(),
                available_interfaces,
            },
            iio: IioStatus {
                configured: self.inner.config.iio.is_configured(),
                devices: iio_devices,
                channels: self.inner.config.iio.total_channels(),
                available_devices: iio_available_devices,
            },
            pwm: PwmStatus {
                configured: self.inner.config.pwm.is_configured(),
                chips: pwm_chips,
                channels: self.inner.config.pwm.total_channels(),
                export_channels: self.inner.config.pwm.export_channels(),
                exported_channels: pwm_exported,
                available_chips: pwm_available_chips,
            },
            ddc: DdcStatus {
                configured: self.inner.config.ddc.is_configured(),
                addresses: self.inner.config.ddc.total_addresses(),
                write_addresses: self.inner.config.ddc.write_addresses(),
                available_buses: ddc_available_buses,
            },
            pmbus: PmbusStatus {
                configured: self.inner.config.i2c.is_configured(),
                addresses: self.inner.config.i2c.total_addresses(),
                pec: self.inner.config.i2c.pec_enabled(),
            },
            limits: self.limits(),
        }
    }

    /// Mutually exclude two writes/pulses on the same exact GPIO line.
    fn lock_gpio_line(&self, chip: &str, line: u32) -> Result<GpioLineGuard<'_>, BusError> {
        let key = (chip.to_owned(), line);
        let mut locks = self
            .inner
            .gpio_locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !locks.insert(key.clone()) {
            return Err(BusError::Busy {
                detail: format!("{chip} line {line} already has a write/pulse in flight"),
            });
        }
        Ok(GpioLineGuard {
            locks: &self.inner.gpio_locks,
            key,
        })
    }

    /// Bound outbound SocketCAN sockets to one in flight per interface.
    fn lock_can_send(&self, iface: &str) -> Result<CanSendGuard<'_>, BusError> {
        let mut locks = self
            .inner
            .can_send_locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !locks.insert(iface.to_owned()) {
            return Err(BusError::Busy {
                detail: format!("CAN interface {iface} already has a send in flight"),
            });
        }
        Ok(CanSendGuard {
            locks: &self.inner.can_send_locks,
            iface: iface.to_owned(),
        })
    }
}

/// Releases one GPIO write lock on drop, including when a pulse fails midway.
pub(super) struct GpioLineGuard<'a> {
    locks: &'a std::sync::Mutex<std::collections::BTreeSet<(String, u32)>>,
    key: (String, u32),
}

impl Drop for GpioLineGuard<'_> {
    fn drop(&mut self) {
        let mut locks = self
            .locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        locks.remove(&self.key);
    }
}

/// Releases one CAN send lock on drop.
struct CanSendGuard<'a> {
    locks: &'a std::sync::Mutex<std::collections::BTreeSet<String>>,
    iface: String,
}

impl Drop for CanSendGuard<'_> {
    fn drop(&mut self) {
        let mut locks = self
            .locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        locks.remove(&self.iface);
    }
}

/// Router for the opt-in bus surface.
///
/// Mount it **behind** the node bearer guard; it deliberately contains no auth
/// logic of its own. With an unconfigured [`BusState`] every route returns a
/// typed `bus.not-configured` 503.
pub fn router(state: BusState) -> Router {
    let modbus_rtu = state
        .inner
        .modbus_rtu
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    Router::new()
        .route("/buses/status", get(status_handler))
        .with_state(state.clone())
        .merge(onewire::router(state.clone()))
        .merge(i2c::router(state.clone()))
        .merge(spi::router(state.clone()))
        .merge(gpio::router(state.clone()))
        .merge(can::router(state.clone()))
        .merge(iio::router(state.clone()))
        .merge(pwm::router(state.clone()))
        .merge(ddc::router(state.clone()))
        .merge(pmbus::router(state))
        .merge(modbus_rtu::router(modbus_rtu))
}

async fn status_handler(axum::extract::State(state): axum::extract::State<BusState>) -> Response {
    json_response(StatusCode::OK, state.status())
}

pub(crate) fn json_response<T: Serialize>(status: StatusCode, value: T) -> Response {
    let mut response = (status, Json(value)).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    response
}

/// Validate an absolute device/sysfs path: absolute, no `.`/`..`, no empty
/// components. Existence is deliberately not required (the typed route reports
/// that later).
pub(crate) fn validate_absolute_path(path: &Path, what: &str) -> Result<(), BusError> {
    if path.as_os_str().is_empty() {
        return Err(invalid_request(format!("{what} path is empty")));
    }
    if !path.is_absolute() {
        return Err(invalid_request(format!("{what} path must be absolute")));
    }
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir | Component::CurDir))
    {
        return Err(invalid_request(format!(
            "{what} path must not contain '.' or '..' components"
        )));
    }
    if !path
        .components()
        .any(|component| matches!(component, Component::Normal(_)))
    {
        return Err(invalid_request(format!(
            "{what} path must name a filesystem entry"
        )));
    }
    Ok(())
}

/// Parse a bounded hex payload. Whitespace, `:`, `-`, and `_` are separators;
/// an initial `0x` is accepted. Returns at most `max` bytes.
pub(crate) fn parse_hex_bytes(input: &str, max: usize) -> Result<Vec<u8>, BusError> {
    let input = input.trim();
    let input = input
        .strip_prefix("0x")
        .or_else(|| input.strip_prefix("0X"))
        .unwrap_or(input);
    let mut cleaned = String::with_capacity(input.len());
    for character in input.chars() {
        if character.is_ascii_whitespace() || matches!(character, ':' | '-' | '_') {
            continue;
        }
        if !character.is_ascii_hexdigit() {
            return Err(invalid_request(format!(
                "hex payload contains unexpected character {character:?}"
            )));
        }
        cleaned.push(character);
        if cleaned.len() > max.saturating_mul(2) {
            return Err(invalid_request(format!(
                "hex payload exceeds the {max}-byte bound"
            )));
        }
    }
    if !cleaned.len().is_multiple_of(2) {
        return Err(invalid_request(
            "hex payload has an odd number of digits".to_owned(),
        ));
    }
    let mut bytes = Vec::with_capacity(cleaned.len() / 2);
    let raw = cleaned.as_bytes();
    for idx in 0..(raw.len() / 2) {
        let pair = &raw[idx * 2..(idx + 1) * 2];
        let pair = std::str::from_utf8(pair).expect("ASCII hex digits");
        let byte = u8::from_str_radix(pair, 16)
            .map_err(|_| invalid_request("hex payload contains a non-hex pair".to_owned()))?;
        bytes.push(byte);
    }
    Ok(bytes)
}

/// Lower-case hex encoding used by read/transfer responses.
pub(crate) fn encode_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Parse a bounded duration from milliseconds, clamped by `min`/`max`.
pub(crate) fn bounded_timeout(
    millis: u64,
    min: u64,
    max: u64,
    what: &str,
) -> Result<Duration, BusError> {
    if !(min..=max).contains(&millis) {
        return Err(invalid_request(format!(
            "{what} timeout must be between {min} and {max} ms"
        )));
    }
    Ok(Duration::from_millis(millis))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use serde_json::{json, Value};
    use std::path::Path;
    use tower::ServiceExt;

    fn entries(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    async fn get(app: &Router, uri: &str) -> (StatusCode, Value) {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(uri)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, value)
    }

    async fn post(app: &Router, uri: &str, body: Value) -> (StatusCode, Value) {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(uri)
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, value)
    }

    #[test]
    fn default_configuration_is_valid_and_enables_nothing() {
        let config = BusConfig::default();
        config.validate().unwrap();
        assert!(config.onewire.is_none());
        assert!(!config.i2c.is_configured());
        assert!(!config.spi.is_configured());
        assert!(!config.gpio.is_configured());
        assert!(!config.can.is_configured());
        assert!(!config.iio.is_configured());
        assert!(!config.pwm.is_configured());
        assert!(!config.ddc.is_configured());
        assert!(!config.i2c.pec_enabled());
        assert_eq!(config.max_transfer_bytes, DEFAULT_MAX_TRANSFER_BYTES);
        assert_eq!(config.max_block_bytes, DEFAULT_MAX_BLOCK_BYTES);
        assert_eq!(config.max_devices, DEFAULT_MAX_DEVICES);
        assert_eq!(config.max_can_frames, DEFAULT_MAX_CAN_FRAMES);
    }

    #[test]
    fn cli_parsing_enables_explicit_allowlists_only() {
        let i2c = entries(&["1:0x50,2:0x51"]);
        let spi = entries(&["/dev/spidev0.0"]);
        let config = BusConfig::from_cli(Some(""), &i2c, &spi).unwrap();
        assert_eq!(
            config.onewire.as_ref().unwrap().root(),
            Path::new(DEFAULT_ONEWIRE_ROOT)
        );
        assert!(config.i2c.allows(1, 0x50));
        assert!(config.i2c.allows(2, 0x51));
        assert!(config.spi.allows(Path::new("/dev/spidev0.0")));
        assert!(!config.gpio.is_configured());
        assert!(!config.can.is_configured());

        let config = BusConfig::from_cli(None, &[], &[]).unwrap();
        assert!(config.onewire.is_none());
        assert!(!config.i2c.is_configured());
        assert!(!config.spi.is_configured());
        assert!(!config.gpio.is_configured());
        assert!(!config.can.is_configured());
    }

    #[test]
    fn full_cli_parses_gpio_and_can_allowlists() {
        let gpio = entries(&["gpiochip0:3:output, gpiochip0:4", "1:5"]);
        let can = entries(&["vcan0:send", "can1"]);
        let send = entries(&["can1"]);
        let config = BusConfig::from_cli_full(
            None,
            &[],
            &[],
            &gpio,
            &can,
            &send,
            DEFAULT_MAX_TRANSFER_BYTES,
            DEFAULT_MAX_BLOCK_BYTES,
            DEFAULT_MAX_DEVICES,
            32,
        )
        .unwrap();
        assert_eq!(
            config.gpio.direction("gpiochip0", 3),
            Some(gpio::GpioDirection::Output)
        );
        assert_eq!(
            config.gpio.direction("gpiochip0", 4),
            Some(gpio::GpioDirection::Input)
        );
        assert!(config.gpio.allows("gpiochip1", 5));
        assert!(config.can.send_allowed("vcan0"));
        assert!(config.can.send_allowed("can1"));
        assert_eq!(config.max_can_frames, 32);
    }

    #[test]
    fn full_cli_parses_iio_pwm_ddc_and_pec() {
        let config = BusConfig::from_cli_all(
            None,
            &entries(&["1:0x37"]),
            &[],
            &[],
            &[],
            &[],
            &entries(&["iio:device0:voltage0"]),
            Some("/tmp/ozma-iio"),
            &entries(&["pwmchip0:0:export"]),
            Some("/tmp/ozma-pwm"),
            &entries(&["1:0x37:write"]),
            true,
            DEFAULT_MAX_TRANSFER_BYTES,
            DEFAULT_MAX_BLOCK_BYTES,
            DEFAULT_MAX_DEVICES,
            32,
        )
        .unwrap();
        assert!(config.i2c.pec_enabled());
        assert!(config.iio.allows("iio:device0", "voltage0"));
        assert_eq!(config.iio.root(), Path::new("/tmp/ozma-iio"));
        assert!(config.pwm.allows("pwmchip0", 0));
        assert!(config.pwm.export_allowed("pwmchip0", 0));
        assert_eq!(config.pwm.root(), Path::new("/tmp/ozma-pwm"));
        assert!(config.ddc.write_allowed(1, 0x37));
        assert_eq!(config.ddc.total_addresses(), 1);
    }

    #[test]
    fn ddc_cannot_widen_the_i2c_allowlist() {
        let entries = entries(&["1:0x37"]);
        let config = BusConfig::from_cli_all(
            None,
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            None,
            &[],
            None,
            &entries,
            false,
            DEFAULT_MAX_TRANSFER_BYTES,
            DEFAULT_MAX_BLOCK_BYTES,
            DEFAULT_MAX_DEVICES,
            32,
        );
        assert!(matches!(config, Err(BusError::InvalidRequest { .. })));
    }

    #[test]
    fn bounds_and_allowlist_size_are_enforced() {
        for config in [
            BusConfig::new().with_limits(0, 32, 64),
            BusConfig::new().with_limits(MAX_TRANSFER_BYTES + 1, 32, 64),
            BusConfig::new().with_limits(4096, 0, 64),
            BusConfig::new().with_limits(4096, MAX_BLOCK_BYTES + 1, 64),
            BusConfig::new().with_limits(4096, 32, 0),
            BusConfig::new().with_limits(4096, 32, MAX_DEVICES + 1),
            BusConfig::new().with_max_can_frames(0),
            BusConfig::new().with_max_can_frames(MAX_CAN_FRAMES + 1),
        ] {
            assert!(matches!(
                config.validate(),
                Err(BusError::InvalidRequest { .. })
            ));
        }

        let too_many_i2c = entries(&["1:0x50,1:0x51,1:0x52"]);
        let config = BusConfig::new()
            .with_i2c_allow(&too_many_i2c)
            .unwrap()
            .with_limits(4096, 32, 2);
        assert!(matches!(
            config.validate(),
            Err(BusError::InvalidRequest { .. })
        ));

        let too_many_spi = entries(&["/dev/spidev0.0,/dev/spidev0.1,/dev/spidev0.2"]);
        let config = BusConfig::new()
            .with_spi_allow(&too_many_spi)
            .unwrap()
            .with_limits(4096, 32, 2);
        assert!(matches!(
            config.validate(),
            Err(BusError::InvalidRequest { .. })
        ));

        let too_many_gpio = entries(&["gpiochip0:0,gpiochip0:1,gpiochip0:2"]);
        let config = BusConfig::new()
            .with_gpio_allow(&too_many_gpio)
            .unwrap()
            .with_limits(4096, 32, 2);
        assert!(matches!(
            config.validate(),
            Err(BusError::InvalidRequest { .. })
        ));

        let too_many_can = entries(&["vcan0,can1,can2"]);
        let config = BusConfig::new()
            .with_can_allow(&too_many_can)
            .unwrap()
            .with_limits(4096, 32, 2);
        assert!(matches!(
            config.validate(),
            Err(BusError::InvalidRequest { .. })
        ));
    }

    #[tokio::test]
    async fn status_reports_configured_iio_pwm_ddc_and_pmbus() {
        let temp = tempfile::TempDir::new().unwrap();
        let iio_root = temp.path().join("iio");
        std::fs::create_dir_all(iio_root.join("iio:device0")).unwrap();
        let pwm_root = temp.path().join("pwm");
        std::fs::create_dir_all(pwm_root.join("pwmchip0/pwm0")).unwrap();
        std::fs::write(pwm_root.join("pwmchip0/pwm0/period"), "1000\n").unwrap();
        std::fs::write(pwm_root.join("pwmchip0/pwm0/duty_cycle"), "500\n").unwrap();
        std::fs::write(pwm_root.join("pwmchip0/pwm0/enable"), "0\n").unwrap();

        let config = BusConfig::new()
            .with_i2c_allow(&entries(&["1:0x37"]))
            .unwrap()
            .with_i2c_pec(true)
            .with_iio_root(&iio_root)
            .unwrap()
            .with_iio_allow(&entries(&["iio:device0:voltage0"]))
            .unwrap()
            .with_pwm_root(&pwm_root)
            .unwrap()
            .with_pwm_allow(&entries(&["pwmchip0:0:export"]))
            .unwrap()
            .with_ddc_allow(&entries(&["1:0x37:write"]))
            .unwrap();
        let app = router(BusState::new(config).unwrap());
        let (status, body) = get(&app, "/buses/status").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["iio"]["configured"], true);
        assert_eq!(body["iio"]["devices"], 1);
        assert_eq!(body["iio"]["channels"], 1);
        assert_eq!(body["iio"]["available_devices"], 1);
        assert_eq!(body["pwm"]["configured"], true);
        assert_eq!(body["pwm"]["export_channels"], 1);
        assert_eq!(body["pwm"]["exported_channels"], 1);
        assert_eq!(body["ddc"]["configured"], true);
        assert_eq!(body["ddc"]["write_addresses"], 1);
        assert_eq!(body["pmbus"]["configured"], true);
        assert_eq!(body["pmbus"]["pec"], true);
        assert_eq!(body["i2c"]["pec"], true);
    }

    #[tokio::test]
    async fn router_shapes_and_unconfigured_status_are_typed() {
        let app = router(BusState::default());

        let (status, body) = get(&app, "/buses/status").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["ok"], true);
        assert_eq!(body["guarded"], true);
        assert_eq!(body["onewire"]["configured"], false);
        assert_eq!(body["i2c"]["configured"], false);
        assert_eq!(body["spi"]["configured"], false);
        assert_eq!(body["gpio"]["configured"], false);
        assert_eq!(body["can"]["configured"], false);
        assert_eq!(body["iio"]["configured"], false);
        assert_eq!(body["pwm"]["configured"], false);
        assert_eq!(body["ddc"]["configured"], false);
        assert_eq!(body["pmbus"]["configured"], false);
        assert_eq!(body["i2c"]["pec"], false);
        assert_eq!(
            body["limits"]["max_transfer_bytes"],
            DEFAULT_MAX_TRANSFER_BYTES
        );
        assert_eq!(body["limits"]["max_can_frames"], DEFAULT_MAX_CAN_FRAMES);
        assert_eq!(body["limits"]["min_pulse_ms"], MIN_GPIO_PULSE_MS);
        assert_eq!(body["limits"]["max_pulse_ms"], MAX_GPIO_PULSE_MS);

        for uri in [
            "/buses/1wire/devices",
            "/buses/1wire/28-000000000001",
            "/buses/i2c",
            "/buses/i2c/1/detect",
            "/buses/spi",
            "/buses/gpio",
            "/buses/gpio/gpiochip0/0",
            "/buses/can",
            "/buses/can/vcan0/status",
            "/buses/can/vcan0/frames",
            "/buses/iio",
            "/buses/iio/iio:device0",
            "/buses/iio/iio:device0/voltage0",
            "/buses/pwm",
            "/buses/pwm/pwmchip0/0",
            "/buses/ddc",
            "/buses/ddc/1/0x37",
            "/buses/ddc/1/0x37/vcp/0x10",
            "/buses/ddc/1/0x37/capabilities",
            "/buses/pmbus/1/0x50",
        ] {
            let (status, body) = get(&app, uri).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{uri}");
            assert_eq!(body["code"], "bus.not-configured", "{uri}");
        }

        for (uri, body) in [
            ("/buses/i2c/1/0x50/read", json!({"op": "byte"})),
            ("/buses/i2c/1/0x50/write", json!({"op": "byte", "value": 1})),
            ("/buses/spi/spidev0.0/transfer", json!({"tx": "00"})),
            ("/buses/spi/dev/spidev0.0/transfer", json!({"tx": "00"})),
            ("/buses/gpio/gpiochip0/0/set", json!({"value": 1})),
            ("/buses/can/vcan0/send", json!({"id": 1})),
            (
                "/buses/pwm/pwmchip0/0/set",
                json!({"period_ns": 1000, "duty_ns": 500}),
            ),
            ("/buses/ddc/1/0x37/vcp/0x10/set", json!({"value": 1})),
        ] {
            let (status, body) = post(&app, uri, body).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{uri}");
            assert_eq!(body["code"], "bus.not-configured", "{uri}");
        }

        let (status, _) = get(&app, "/buses/unknown").await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/buses/status")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    }
}
