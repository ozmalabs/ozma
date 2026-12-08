//! Reference composition core for target HALs and feature modules.
//!
//! Device IR describes hardware and feature behavior. A target HAL implements
//! the declared capabilities. This core validates the composition before
//! initialization and gives each module a capability-filtered HAL view.
//! Target discovery, physical bus access, firmware building, and programming
//! are deliberately outside this crate.
//!
//! CAN-send v1 accepts both SDK dev.12 requests without `extended` and newer
//! requests with an explicit boolean. Legacy requests retain their byte shape
//! when reserialized. A missing flag implies standard through `0x7ff` and
//! extended above it; legacy requests cannot specify a low-ID extended frame.
//! Device IR sends use the bus binding's explicit format; receives use the
//! filter's format, which constrains both filter ID and mask to 11 or 29 bits.
//! New explicit requests require a decoder that knows the field (the dev.12
//! schema rejects it).

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

mod ozma_ir;
pub use ozma_ir::{OzmaIrFeatureModule, OzmaIrModuleError, MAX_DEVICE_IR_SPEC_BYTES};
mod signing;
pub use signing::{
    canonical_firmware_manifest, firmware_manifest_signing_message, sign_firmware_manifest,
    verify_firmware_manifest_signature, FirmwareManifestSignature, ManifestSignatureError,
    FIRMWARE_MANIFEST_SIGNATURE_DOMAIN,
};

pub const MAX_FEATURE_MODULES: usize = 64;
pub const MAX_MODULE_ID_BYTES: usize = 128;
pub const MAX_CAPABILITIES: usize = 128;
pub const MAX_MANIFEST_BYTES: usize = 1024 * 1024;
pub const MAX_COMPOSITION_PAYLOAD_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_HAL_OPERATION_BYTES: usize = 64 * 1024;
pub const MAX_HAL_ID_BYTES: usize = 128;
pub const MAX_HAL_TIMEOUT_MS: u32 = 10_000;
pub const MAX_CONTROL_PARAMS: usize = 64;
pub const MAX_CONTROL_ID_BYTES: usize = 128;
pub const MAX_CONTROL_VALUE_BYTES: usize = MAX_HAL_OPERATION_BYTES;
const CAN_STANDARD_ID_MAX: u32 = 0x7ff;
const CAN_EXTENDED_ID_MAX: u32 = 0x1fff_ffff;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub family: String,
    pub model: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HalError(pub String);

/// Typed, versioned request passed from a feature module to its target HAL.
/// The HAL resolves `binding_id` using operator-provisioned mappings; this
/// request never names a physical path or grants access by itself.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DeviceHalRequestV1 {
    pub abi_version: u32,
    pub binding_id: String,
    pub capability: String,
    pub deadline_ms: u32,
    pub operation: DeviceHalOperationV1,
}

/// Initial portable operation set for the Device HAL ABI v1.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "kind")]
pub enum DeviceHalOperationV1 {
    #[serde(rename = "i2c_write")]
    I2cWrite { address: u16, data: Vec<u8> },
    #[serde(rename = "i2c_read")]
    I2cRead { address: u16, length: u32 },
    #[serde(rename = "i2c_write_read")]
    I2cWriteRead {
        address: u16,
        write: Vec<u8>,
        read_length: u32,
    },
    #[serde(rename = "spi_transfer")]
    SpiTransfer {
        write: Vec<u8>,
        read_length: u32,
        mode: u8,
        speed_hz: u32,
    },
    #[serde(rename = "uart_write")]
    UartWrite { data: Vec<u8> },
    #[serde(rename = "uart_read")]
    UartRead { length: u32 },
    #[serde(rename = "uart_read_frame")]
    UartReadFrame {
        sync_prefix: Vec<u8>,
        frame_length: u32,
        max_scan_bytes: u32,
    },
    #[serde(rename = "gpio_write")]
    GpioWrite { value: bool },
    #[serde(rename = "gpio_read")]
    GpioRead,
    #[serde(rename = "gpio_pulse")]
    GpioPulse { value: bool, duration_ms: u32 },
    #[serde(rename = "adc_read")]
    AdcRead { samples: u16 },
    #[serde(rename = "pwm_write")]
    PwmWrite {
        frequency_hz: u32,
        duty_permille: u16,
    },
    #[serde(rename = "can_send")]
    CanSend {
        identifier: u32,
        /// `None` is legacy wire input: infer extended only above `0x7ff`.
        /// An extended frame with a low identifier requires `Some(true)`.
        #[serde(skip_serializing_if = "Option::is_none")]
        extended: Option<bool>,
        data: Vec<u8>,
        fd: bool,
        brs: bool,
    },
    #[serde(rename = "can_receive")]
    CanReceive {
        id: u32,
        mask: u32,
        extended: bool,
        length: u32,
        fd: bool,
    },
    #[serde(rename = "onewire_read_temperature")]
    OneWireReadTemperature { rom_id: String },
    #[serde(rename = "typec_read")]
    TypecRead { field: String },
    #[serde(rename = "delay")]
    Delay { duration_ms: u32 },
}

#[derive(Deserialize)]
#[serde(tag = "kind")]
enum DeviceHalOperationV1Raw {
    #[serde(rename = "i2c_write")]
    I2cWrite { address: u16, data: Vec<u8> },
    #[serde(rename = "i2c_read")]
    I2cRead { address: u16, length: u32 },
    #[serde(rename = "i2c_write_read")]
    I2cWriteRead {
        address: u16,
        write: Vec<u8>,
        read_length: u32,
    },
    #[serde(rename = "spi_transfer")]
    SpiTransfer {
        write: Vec<u8>,
        read_length: u32,
        mode: u8,
        speed_hz: u32,
    },
    #[serde(rename = "uart_write")]
    UartWrite { data: Vec<u8> },
    #[serde(rename = "uart_read")]
    UartRead { length: u32 },
    #[serde(rename = "uart_read_frame")]
    UartReadFrame {
        sync_prefix: Vec<u8>,
        frame_length: u32,
        max_scan_bytes: u32,
    },
    #[serde(rename = "gpio_write")]
    GpioWrite { value: bool },
    #[serde(rename = "gpio_read")]
    GpioRead,
    #[serde(rename = "gpio_pulse")]
    GpioPulse { value: bool, duration_ms: u32 },
    #[serde(rename = "adc_read")]
    AdcRead { samples: u16 },
    #[serde(rename = "pwm_write")]
    PwmWrite {
        frequency_hz: u32,
        duty_permille: u16,
    },
    #[serde(rename = "can_send")]
    CanSend {
        identifier: u32,
        #[serde(default)]
        extended: Option<bool>,
        data: Vec<u8>,
        fd: bool,
        brs: bool,
    },
    #[serde(rename = "can_receive")]
    CanReceive {
        id: u32,
        mask: u32,
        extended: bool,
        length: u32,
        fd: bool,
    },
    #[serde(rename = "onewire_read_temperature")]
    OneWireReadTemperature { rom_id: String },
    #[serde(rename = "typec_read")]
    TypecRead { field: String },
    #[serde(rename = "delay")]
    Delay { duration_ms: u32 },
}

impl<'de> Deserialize<'de> for DeviceHalOperationV1 {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        use serde::de::Error as _;
        let value = serde_json::Value::deserialize(deserializer)?;
        let object = value
            .as_object()
            .ok_or_else(|| D::Error::custom("Device HAL operation must be an object"))?;
        let kind = object
            .get("kind")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| D::Error::custom("Device HAL operation kind is required"))?;
        let fields: &[&str] = match kind {
            "i2c_write" => &["kind", "address", "data"],
            "i2c_read" => &["kind", "address", "length"],
            "i2c_write_read" => &["kind", "address", "write", "read_length"],
            "spi_transfer" => &["kind", "write", "read_length", "mode", "speed_hz"],
            "uart_write" => &["kind", "data"],
            "uart_read" => &["kind", "length"],
            "uart_read_frame" => &["kind", "sync_prefix", "frame_length", "max_scan_bytes"],
            "gpio_write" => &["kind", "value"],
            "gpio_read" => &["kind"],
            "gpio_pulse" => &["kind", "value", "duration_ms"],
            "adc_read" => &["kind", "samples"],
            "pwm_write" => &["kind", "frequency_hz", "duty_permille"],
            "can_send" => &["kind", "identifier", "extended", "data", "fd", "brs"],
            "can_receive" => &["kind", "id", "mask", "extended", "length", "fd"],
            "onewire_read_temperature" => &["kind", "rom_id"],
            "typec_read" => &["kind", "field"],
            "delay" => &["kind", "duration_ms"],
            _ => return Err(D::Error::custom("unknown Device HAL operation kind")),
        };
        if object.keys().any(|field| !fields.contains(&field.as_str())) {
            return Err(D::Error::custom("unknown Device HAL operation field"));
        }
        if kind == "can_send"
            && object
                .get("extended")
                .is_some_and(|value| !value.is_boolean())
        {
            return Err(D::Error::custom("CAN send extended must be a boolean"));
        }
        let raw: DeviceHalOperationV1Raw =
            serde_json::from_value(value).map_err(D::Error::custom)?;
        Ok(match raw {
            DeviceHalOperationV1Raw::I2cWrite { address, data } => Self::I2cWrite { address, data },
            DeviceHalOperationV1Raw::I2cRead { address, length } => {
                Self::I2cRead { address, length }
            }
            DeviceHalOperationV1Raw::I2cWriteRead {
                address,
                write,
                read_length,
            } => Self::I2cWriteRead {
                address,
                write,
                read_length,
            },
            DeviceHalOperationV1Raw::SpiTransfer {
                write,
                read_length,
                mode,
                speed_hz,
            } => Self::SpiTransfer {
                write,
                read_length,
                mode,
                speed_hz,
            },
            DeviceHalOperationV1Raw::UartWrite { data } => Self::UartWrite { data },
            DeviceHalOperationV1Raw::UartRead { length } => Self::UartRead { length },
            DeviceHalOperationV1Raw::UartReadFrame {
                sync_prefix,
                frame_length,
                max_scan_bytes,
            } => Self::UartReadFrame {
                sync_prefix,
                frame_length,
                max_scan_bytes,
            },
            DeviceHalOperationV1Raw::GpioWrite { value } => Self::GpioWrite { value },
            DeviceHalOperationV1Raw::GpioRead => Self::GpioRead,
            DeviceHalOperationV1Raw::GpioPulse { value, duration_ms } => {
                Self::GpioPulse { value, duration_ms }
            }
            DeviceHalOperationV1Raw::AdcRead { samples } => Self::AdcRead { samples },
            DeviceHalOperationV1Raw::PwmWrite {
                frequency_hz,
                duty_permille,
            } => Self::PwmWrite {
                frequency_hz,
                duty_permille,
            },
            DeviceHalOperationV1Raw::CanSend {
                identifier,
                extended,
                data,
                fd,
                brs,
            } => Self::CanSend {
                identifier,
                extended,
                data,
                fd,
                brs,
            },
            DeviceHalOperationV1Raw::CanReceive {
                id,
                mask,
                extended,
                length,
                fd,
            } => Self::CanReceive {
                id,
                mask,
                extended,
                length,
                fd,
            },
            DeviceHalOperationV1Raw::OneWireReadTemperature { rom_id } => {
                Self::OneWireReadTemperature { rom_id }
            }
            DeviceHalOperationV1Raw::TypecRead { field } => Self::TypecRead { field },
            DeviceHalOperationV1Raw::Delay { duration_ms } => Self::Delay { duration_ms },
        })
    }
}

/// Typed HAL result. Byte results are bounded by `MAX_HAL_OPERATION_BYTES`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", content = "value", deny_unknown_fields)]
pub enum DeviceHalResultV1 {
    #[serde(rename = "unit")]
    Unit,
    #[serde(rename = "boolean")]
    Boolean(bool),
    #[serde(rename = "integer")]
    Integer(i64),
    #[serde(rename = "bytes")]
    Bytes(Vec<u8>),
}

/// Typed parameters and outputs at the Core feature-control boundary.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", content = "value", deny_unknown_fields)]
pub enum FeatureValue {
    #[serde(rename = "integer")]
    Integer(i64),
    #[serde(rename = "boolean")]
    Boolean(bool),
    #[serde(rename = "bytes")]
    Bytes(Vec<u8>),
}

impl DeviceHalRequestV1 {
    fn validate(&self) -> Result<(), HalError> {
        if self.abi_version != 1
            || !valid_manifest_id(&self.binding_id)
            || self.binding_id.len() > MAX_HAL_ID_BYTES
            || !valid_manifest_id(&self.capability)
            || self.capability.len() > MAX_HAL_ID_BYTES
            || self.deadline_ms == 0
            || self.deadline_ms > MAX_HAL_TIMEOUT_MS
        {
            return Err(HalError("invalid Device HAL v1 request envelope".into()));
        }
        let required = self.operation.required_capability();
        if required != self.capability {
            return Err(HalError(
                "operation does not match requested capability".into(),
            ));
        }
        let valid_len = |len: usize| len <= MAX_HAL_OPERATION_BYTES;
        let valid_address = |address: u16| address <= 0x3ff;
        let valid_timeout = |timeout: u32| timeout > 0 && timeout <= self.deadline_ms;
        let valid = match &self.operation {
            DeviceHalOperationV1::I2cWrite { address, data } => {
                valid_address(*address) && !data.is_empty() && valid_len(data.len())
            }
            DeviceHalOperationV1::I2cRead { address, length } => {
                valid_address(*address)
                    && *length > 0
                    && *length as usize <= MAX_HAL_OPERATION_BYTES
            }
            DeviceHalOperationV1::I2cWriteRead {
                address,
                write,
                read_length,
            } => {
                valid_address(*address)
                    && !write.is_empty()
                    && valid_len(write.len())
                    && *read_length > 0
                    && *read_length as usize <= MAX_HAL_OPERATION_BYTES
            }
            DeviceHalOperationV1::SpiTransfer {
                write,
                read_length,
                mode,
                speed_hz,
            } => {
                !write.is_empty()
                    && valid_len(write.len())
                    && *read_length as usize <= MAX_HAL_OPERATION_BYTES
                    && *mode <= 3
                    && *speed_hz > 0
            }
            DeviceHalOperationV1::UartWrite { data } => !data.is_empty() && valid_len(data.len()),
            DeviceHalOperationV1::UartRead { length } => {
                *length > 0 && *length as usize <= MAX_HAL_OPERATION_BYTES
            }
            DeviceHalOperationV1::UartReadFrame {
                sync_prefix,
                frame_length,
                max_scan_bytes,
            } => {
                !sync_prefix.is_empty()
                    && sync_prefix.len() <= 64
                    && *frame_length > 0
                    && sync_prefix.len() <= *frame_length as usize
                    && *max_scan_bytes > 0
                    && *max_scan_bytes <= 65_536
                    && (*frame_length as usize).saturating_add(*max_scan_bytes as usize)
                        <= MAX_HAL_OPERATION_BYTES
            }
            DeviceHalOperationV1::GpioWrite { .. } | DeviceHalOperationV1::GpioRead => true,
            DeviceHalOperationV1::GpioPulse { duration_ms, .. } => valid_timeout(*duration_ms),
            DeviceHalOperationV1::AdcRead { samples } => *samples > 0,
            DeviceHalOperationV1::PwmWrite {
                frequency_hz,
                duty_permille,
            } => *frequency_hz > 0 && *duty_permille <= 1000,
            DeviceHalOperationV1::CanSend {
                identifier,
                extended,
                data,
                fd,
                brs,
            } => {
                *identifier <= can_id_limit(extended.unwrap_or(*identifier > CAN_STANDARD_ID_MAX))
                    && can_payload_length_valid(data.len(), *fd)
                    && (!*brs || *fd)
            }
            DeviceHalOperationV1::CanReceive {
                id,
                mask,
                extended,
                length,
                fd,
            } => {
                let limit = can_id_limit(*extended);
                *id <= limit
                    && *mask <= limit
                    && can_payload_length_valid(*length as usize, *fd)
                    && valid_timeout(self.deadline_ms)
            }
            DeviceHalOperationV1::OneWireReadTemperature { rom_id } => {
                rom_id.len() <= MAX_HAL_ID_BYTES && !rom_id.is_empty()
            }
            DeviceHalOperationV1::TypecRead { field } => {
                valid_manifest_id(field) && field.len() <= MAX_HAL_ID_BYTES
            }
            DeviceHalOperationV1::Delay { duration_ms } => valid_timeout(*duration_ms),
        };
        if valid {
            Ok(())
        } else {
            Err(HalError(
                "Device HAL v1 operation exceeds or violates bounds".into(),
            ))
        }
    }
}

fn can_id_limit(extended: bool) -> u32 {
    if extended {
        CAN_EXTENDED_ID_MAX
    } else {
        CAN_STANDARD_ID_MAX
    }
}

impl DeviceHalOperationV1 {
    pub fn required_capability(&self) -> &'static str {
        match self {
            Self::I2cWrite { .. } => "i2c.write",
            Self::I2cRead { .. } => "i2c.read",
            Self::I2cWriteRead { .. } => "i2c.transfer",
            Self::SpiTransfer { .. } => "spi.transfer",
            Self::UartWrite { .. } => "uart.write",
            Self::UartRead { .. } => "uart.read",
            Self::UartReadFrame { .. } => "uart.read",
            Self::GpioWrite { .. } => "gpio.write",
            Self::GpioRead => "gpio.read",
            Self::GpioPulse { .. } => "gpio.pulse",
            Self::AdcRead { .. } => "adc.read",
            Self::PwmWrite { .. } => "pwm.write",
            Self::CanSend { .. } => "can.send",
            Self::CanReceive { .. } => "can.receive",
            Self::OneWireReadTemperature { .. } => "onewire.temperature.read",
            Self::TypecRead { .. } => "typec.read",
            Self::Delay { .. } => "time.delay",
        }
    }
}

impl DeviceHalResultV1 {
    fn validate(&self) -> Result<(), HalError> {
        if matches!(self, Self::Bytes(bytes) if bytes.len() > MAX_HAL_OPERATION_BYTES) {
            return Err(HalError("Device HAL v1 result exceeds bounds".into()));
        }
        Ok(())
    }

    fn matches_operation(&self, operation: &DeviceHalOperationV1) -> bool {
        match operation {
            DeviceHalOperationV1::I2cRead { .. }
            | DeviceHalOperationV1::I2cWriteRead { .. }
            | DeviceHalOperationV1::SpiTransfer { .. }
            | DeviceHalOperationV1::UartRead { .. } => matches!(self, Self::Bytes(_)),
            DeviceHalOperationV1::UartReadFrame { .. }
            | DeviceHalOperationV1::CanReceive { .. } => matches!(self, Self::Bytes(_)),
            DeviceHalOperationV1::GpioRead => matches!(self, Self::Boolean(_)),
            DeviceHalOperationV1::AdcRead { .. }
            | DeviceHalOperationV1::OneWireReadTemperature { .. } => {
                matches!(self, Self::Integer(_))
            }
            DeviceHalOperationV1::I2cWrite { .. }
            | DeviceHalOperationV1::UartWrite { .. }
            | DeviceHalOperationV1::GpioWrite { .. }
            | DeviceHalOperationV1::GpioPulse { .. }
            | DeviceHalOperationV1::PwmWrite { .. }
            | DeviceHalOperationV1::CanSend { .. }
            | DeviceHalOperationV1::Delay { .. } => matches!(self, Self::Unit),
            // Type-C exposes multiple typed status fields; its result may be
            // bool, integer, or bytes according to the selected field.
            DeviceHalOperationV1::TypecRead { .. } => true,
        }
    }
}

fn can_payload_length_valid(length: usize, fd: bool) -> bool {
    if fd {
        length <= 8 || matches!(length, 12 | 16 | 20 | 24 | 32 | 48 | 64)
    } else {
        length <= 8
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModuleStage {
    Initialize,
    Step,
    Control,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CoreError {
    #[error("target family/model does not match the selected HAL")]
    TargetMismatch,
    #[error("Core ABI is not supported")]
    CoreAbiMismatch,
    #[error("HAL ABI is not supported")]
    HalAbiMismatch,
    #[error("module {0} declares an unsupported runtime ABI")]
    ModuleAbiMismatch(String),
    #[error("feature module ID is duplicated: {0}")]
    DuplicateModule(String),
    #[error("feature module count exceeds the Core limit")]
    TooManyModules,
    #[error("feature module ID has invalid characters or length: {0}")]
    InvalidModuleId(String),
    #[error("capability identifier has invalid characters or length: {0}")]
    InvalidCapability(String),
    #[error("capability count exceeds the Core limit")]
    TooManyCapabilities,
    #[error("module {module_id} requests capability not declared by HAL: {capability}")]
    MissingHalCapability {
        module_id: String,
        capability: String,
    },
    #[error(
        "module {module_id} requests capability not granted to this composition: {capability}"
    )]
    MissingGrantedCapability {
        module_id: String,
        capability: String,
    },
    #[error("module {module_id} failed during {stage:?}: {message}")]
    ModuleFailure {
        module_id: String,
        stage: ModuleStage,
        message: String,
    },
    #[error("Core is already initialized")]
    AlreadyStarted,
    #[error("Core must be initialized before stepping")]
    NotStarted,
    #[error("feature module was not found: {0}")]
    ModuleNotFound(String),
    #[error("feature control request is invalid or exceeds its bounds")]
    InvalidControlRequest,
    #[error("feature control result exceeds its bounds")]
    InvalidControlResult,
    #[error("Core initialization previously failed; construct a fresh Core after recovery")]
    Failed,
    #[error("firmware manifest is malformed or unsupported")]
    InvalidManifest,
    #[error("firmware manifest exceeds the input limit")]
    ManifestTooLarge,
    #[error("firmware composition payloads exceed the input limit")]
    PayloadsTooLarge,
    #[error("firmware manifest payload digest does not match: {0}")]
    PayloadDigestMismatch(String),
    #[error("firmware manifest payload is missing or unexpected: {0}")]
    PayloadSetMismatch(String),
    #[error("firmware manifest and registered executable modules do not match")]
    ModuleRegistrationMismatch,
}

/// Canonical SDK `firmware-manifest-v1` document. Payload bytes are supplied
/// separately and checked against these digests before a Core is constructed.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FirmwareManifestV1 {
    pub format_version: u32,
    pub target: Target,
    pub core: CoreManifestEntry,
    pub hal: HalManifestEntry,
    pub modules: Vec<ModuleManifestEntry>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CoreManifestEntry {
    pub id: String,
    pub version: String,
    pub core_abi: u32,
    pub artifact_sha256: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HalManifestEntry {
    pub id: String,
    pub version: String,
    pub hal_abi: u32,
    pub target: Target,
    pub capabilities: Vec<String>,
    pub artifact_sha256: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "format", deny_unknown_fields)]
pub enum ModuleManifestEntry {
    #[serde(rename = "ozma_ir")]
    OzmaIr {
        id: String,
        version: String,
        required_capabilities: Vec<String>,
        artifact_sha256: String,
        device_ir_abi: u32,
    },
    #[serde(rename = "native_lowering")]
    NativeLowering {
        id: String,
        version: String,
        required_capabilities: Vec<String>,
        artifact_sha256: String,
        source_ir_sha256: String,
        compiler: CompilerManifestEntry,
        target: Target,
        runtime_abi: u32,
    },
}

impl ModuleManifestEntry {
    fn id(&self) -> &str {
        match self {
            Self::OzmaIr { id, .. } | Self::NativeLowering { id, .. } => id,
        }
    }

    fn required_capabilities(&self) -> &[String] {
        match self {
            Self::OzmaIr {
                required_capabilities,
                ..
            }
            | Self::NativeLowering {
                required_capabilities,
                ..
            } => required_capabilities,
        }
    }

    fn artifact_digest(&self) -> &str {
        match self {
            Self::OzmaIr {
                artifact_sha256, ..
            }
            | Self::NativeLowering {
                artifact_sha256, ..
            } => artifact_sha256,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CompilerManifestEntry {
    pub id: String,
    pub version: String,
}

/// Byte payloads corresponding to manifest entries. Native lowering also
/// carries the canonical source IR bytes so their provenance can be checked.
#[derive(Clone, Debug, Default)]
pub struct FirmwarePayloads {
    pub core: Vec<u8>,
    pub hal: Vec<u8>,
    pub modules: BTreeMap<String, ModulePayload>,
}

#[derive(Clone, Debug)]
pub struct ModulePayload {
    pub artifact: Vec<u8>,
    pub source_ir: Option<Vec<u8>>,
}

/// Target HAL boundary. Implementations own physical mappings and their
/// safety/allowlist enforcement; module code receives a filtered view.
pub trait FirmwareHal {
    fn target(&self) -> &Target;
    fn abi(&self) -> u32;
    fn capabilities(&self) -> &BTreeSet<String>;
    fn invoke(&mut self, request: &DeviceHalRequestV1) -> Result<DeviceHalResultV1, HalError>;
}

/// Executable feature module. An Ozma IR interpreter or a statically linked
/// native lowering can implement this same boundary.
pub trait FeatureModule {
    fn id(&self) -> &str;
    fn runtime_abi(&self) -> u32;
    fn required_capabilities(&self) -> &[String];
    fn initialize(&mut self, hal: &mut dyn FirmwareHal) -> Result<(), String>;
    fn step(&mut self, hal: &mut dyn FirmwareHal) -> Result<(), String>;
    fn control(
        &mut self,
        _name: &str,
        _params: &BTreeMap<String, FeatureValue>,
        _hal: &mut dyn FirmwareHal,
    ) -> Result<BTreeMap<String, FeatureValue>, String> {
        Err("feature module does not support controls".into())
    }
}

struct CapabilityView<'a> {
    hal: &'a mut dyn FirmwareHal,
    allowed: BTreeSet<String>,
}

impl FirmwareHal for CapabilityView<'_> {
    fn target(&self) -> &Target {
        self.hal.target()
    }

    fn abi(&self) -> u32 {
        self.hal.abi()
    }

    fn capabilities(&self) -> &BTreeSet<String> {
        &self.allowed
    }

    fn invoke(&mut self, request: &DeviceHalRequestV1) -> Result<DeviceHalResultV1, HalError> {
        request.validate()?;
        if !self.allowed.contains(&request.capability) {
            return Err(HalError("capability is not granted to this module".into()));
        }
        let result = self.hal.invoke(request)?;
        result.validate()?;
        if !result.matches_operation(&request.operation) {
            return Err(HalError(
                "Device HAL v1 result type does not match operation".into(),
            ));
        }
        Ok(result)
    }
}

/// Reference Core for one target and a fixed module composition.
pub struct FirmwareCore<'a> {
    target: Target,
    core_abi: u32,
    hal: &'a mut dyn FirmwareHal,
    modules: Vec<Box<dyn FeatureModule>>,
    state: CoreState,
}

#[derive(Clone, Debug)]
pub struct CompositionPolicy {
    pub target: Target,
    pub core_abi: u32,
    pub supported_core_abis: BTreeSet<u32>,
    pub supported_hal_abis: BTreeSet<u32>,
    pub supported_module_abis: BTreeSet<u32>,
    pub supported_device_ir_abis: BTreeSet<u32>,
    pub granted_capabilities: BTreeSet<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CoreState {
    Ready,
    Starting,
    Started,
    Failed,
}

fn valid_module_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_MODULE_ID_BYTES
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn valid_manifest_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_MODULE_ID_BYTES
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn validate_digest(label: &str, expected: &str, bytes: &[u8]) -> Result<(), CoreError> {
    if expected.len() != 64
        || !expected
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        || sha256_hex(bytes) != expected
    {
        return Err(CoreError::PayloadDigestMismatch(label.into()));
    }
    Ok(())
}

fn validate_capability_list(values: &[String]) -> Result<BTreeSet<String>, CoreError> {
    if values.len() > MAX_CAPABILITIES {
        return Err(CoreError::TooManyCapabilities);
    }
    let mut result = BTreeSet::new();
    for value in values {
        if !valid_manifest_id(value) {
            return Err(CoreError::InvalidCapability(value.clone()));
        }
        if !result.insert(value.clone()) {
            return Err(CoreError::InvalidCapability(value.clone()));
        }
    }
    Ok(result)
}

fn validate_firmware_manifest(
    manifest: &FirmwareManifestV1,
    payloads: &FirmwarePayloads,
    policy: &CompositionPolicy,
    hal: &dyn FirmwareHal,
    executable_modules: &[Box<dyn FeatureModule>],
) -> Result<(), CoreError> {
    if manifest.format_version != 1 {
        return Err(CoreError::InvalidManifest);
    }
    if !valid_manifest_id(&manifest.target.family)
        || !valid_manifest_id(&manifest.target.model)
        || manifest.target != policy.target
        || manifest.target != *hal.target()
    {
        return Err(CoreError::TargetMismatch);
    }
    for (id, version) in [
        (&manifest.core.id, &manifest.core.version),
        (&manifest.hal.id, &manifest.hal.version),
    ] {
        if !valid_manifest_id(id) || version.is_empty() || version.len() > 128 {
            return Err(CoreError::InvalidManifest);
        }
    }
    if manifest.core.core_abi != policy.core_abi
        || !policy.supported_core_abis.contains(&manifest.core.core_abi)
    {
        return Err(CoreError::CoreAbiMismatch);
    }
    if manifest.hal.hal_abi != hal.abi()
        || !policy.supported_hal_abis.contains(&manifest.hal.hal_abi)
    {
        return Err(CoreError::HalAbiMismatch);
    }
    if manifest.hal.target != manifest.target {
        return Err(CoreError::TargetMismatch);
    }
    let declared_hal_capabilities = validate_capability_list(&manifest.hal.capabilities)?;
    if declared_hal_capabilities != *hal.capabilities() {
        return Err(CoreError::HalAbiMismatch);
    }

    let mut total_bytes = payloads.core.len().saturating_add(payloads.hal.len());
    if payloads.core.is_empty() || payloads.hal.is_empty() {
        return Err(CoreError::PayloadSetMismatch("core or hal".into()));
    }
    validate_digest("core", &manifest.core.artifact_sha256, &payloads.core)?;
    validate_digest("hal", &manifest.hal.artifact_sha256, &payloads.hal)?;

    if manifest.modules.len() > MAX_FEATURE_MODULES
        || manifest.modules.len() != payloads.modules.len()
        || manifest.modules.len() != executable_modules.len()
    {
        return Err(CoreError::PayloadSetMismatch("module count".into()));
    }
    let registered: BTreeMap<_, _> = executable_modules
        .iter()
        .map(|module| (module.id(), module.as_ref()))
        .collect();
    if registered.len() != executable_modules.len() {
        return Err(CoreError::ModuleRegistrationMismatch);
    }
    let mut ids = BTreeSet::new();
    for descriptor in &manifest.modules {
        let id = descriptor.id();
        if !valid_manifest_id(id) || !ids.insert(id.to_owned()) {
            return Err(CoreError::InvalidModuleId(id.into()));
        }
        let payload = payloads
            .modules
            .get(id)
            .ok_or_else(|| CoreError::PayloadSetMismatch(id.into()))?;
        if payload.artifact.is_empty() {
            return Err(CoreError::PayloadSetMismatch(id.into()));
        }
        total_bytes = total_bytes.saturating_add(payload.artifact.len());
        validate_digest(id, descriptor.artifact_digest(), &payload.artifact)?;
        let declared = validate_capability_list(descriptor.required_capabilities())?;
        let feature = registered
            .get(id)
            .ok_or(CoreError::ModuleRegistrationMismatch)?;
        let registered_caps: BTreeSet<_> =
            feature.required_capabilities().iter().cloned().collect();
        if registered_caps.len() != feature.required_capabilities().len()
            || registered_caps != declared
        {
            return Err(CoreError::ModuleRegistrationMismatch);
        }
        for capability in &declared {
            if !declared_hal_capabilities.contains(capability) {
                return Err(CoreError::MissingHalCapability {
                    module_id: id.into(),
                    capability: capability.clone(),
                });
            }
            if !policy.granted_capabilities.contains(capability) {
                return Err(CoreError::MissingGrantedCapability {
                    module_id: id.into(),
                    capability: capability.clone(),
                });
            }
        }
        match descriptor {
            ModuleManifestEntry::OzmaIr {
                version,
                device_ir_abi,
                ..
            } => {
                if version.is_empty()
                    || version.len() > 128
                    || !policy.supported_device_ir_abis.contains(device_ir_abi)
                    || payload.source_ir.is_some()
                {
                    return Err(CoreError::ModuleAbiMismatch(id.into()));
                }
            }
            ModuleManifestEntry::NativeLowering {
                version,
                compiler,
                target,
                runtime_abi,
                source_ir_sha256,
                ..
            } => {
                if version.is_empty()
                    || version.len() > 128
                    || !valid_manifest_id(&compiler.id)
                    || compiler.version.is_empty()
                    || compiler.version.len() > 128
                    || target != &manifest.target
                    || !policy.supported_module_abis.contains(runtime_abi)
                {
                    return Err(CoreError::ModuleAbiMismatch(id.into()));
                }
                let source = payload
                    .source_ir
                    .as_deref()
                    .ok_or_else(|| CoreError::PayloadSetMismatch(format!("{id} source IR")))?;
                if source.is_empty() {
                    return Err(CoreError::PayloadSetMismatch(format!("{id} source IR")));
                }
                total_bytes = total_bytes.saturating_add(source.len());
                validate_digest(&format!("{id} source IR"), source_ir_sha256, source)?;
            }
        }
        if !policy
            .supported_module_abis
            .contains(&feature.runtime_abi())
        {
            return Err(CoreError::ModuleAbiMismatch(id.into()));
        }
    }
    if ids.len() != payloads.modules.len() || payloads.modules.keys().any(|id| !ids.contains(id)) {
        return Err(CoreError::PayloadSetMismatch("unexpected module".into()));
    }
    if total_bytes > MAX_COMPOSITION_PAYLOAD_BYTES {
        return Err(CoreError::PayloadsTooLarge);
    }
    Ok(())
}

impl<'a> FirmwareCore<'a> {
    /// Parse and validate a bounded SDK manifest plus its separately supplied
    /// payloads before constructing the executable composition. Module code is
    /// registered by the embedding runtime; this method does not load native
    /// code or interpret Ozma IR itself.
    pub fn from_manifest_json(
        policy: CompositionPolicy,
        hal: &'a mut dyn FirmwareHal,
        manifest_json: &[u8],
        payloads: &FirmwarePayloads,
        modules: Vec<Box<dyn FeatureModule>>,
    ) -> Result<Self, CoreError> {
        if manifest_json.len() > MAX_MANIFEST_BYTES {
            return Err(CoreError::ManifestTooLarge);
        }
        let manifest: FirmwareManifestV1 =
            serde_json::from_slice(manifest_json).map_err(|_| CoreError::InvalidManifest)?;
        validate_firmware_manifest(&manifest, payloads, &policy, hal, &modules)?;
        Self::new(policy, hal, modules)
    }

    pub fn new(
        policy: CompositionPolicy,
        hal: &'a mut dyn FirmwareHal,
        modules: Vec<Box<dyn FeatureModule>>,
    ) -> Result<Self, CoreError> {
        if hal.target() != &policy.target {
            return Err(CoreError::TargetMismatch);
        }
        if !valid_module_id(&policy.target.family) || !valid_module_id(&policy.target.model) {
            return Err(CoreError::TargetMismatch);
        }
        if !policy.supported_core_abis.contains(&policy.core_abi) {
            return Err(CoreError::CoreAbiMismatch);
        }
        if !policy.supported_hal_abis.contains(&hal.abi()) {
            return Err(CoreError::HalAbiMismatch);
        }
        if hal.capabilities().len() > MAX_CAPABILITIES
            || policy.granted_capabilities.len() > MAX_CAPABILITIES
        {
            return Err(CoreError::TooManyCapabilities);
        }
        for capability in hal
            .capabilities()
            .iter()
            .chain(&policy.granted_capabilities)
        {
            if !valid_module_id(capability) {
                return Err(CoreError::InvalidCapability(capability.clone()));
            }
        }
        if modules.len() > MAX_FEATURE_MODULES {
            return Err(CoreError::TooManyModules);
        }

        let mut ids = BTreeSet::new();
        for module in &modules {
            let module_id = module.id();
            if !valid_module_id(module_id) {
                return Err(CoreError::InvalidModuleId(module_id.to_owned()));
            }
            if !ids.insert(module_id.to_owned()) {
                return Err(CoreError::DuplicateModule(module_id.to_owned()));
            }
            if !policy.supported_module_abis.contains(&module.runtime_abi()) {
                return Err(CoreError::ModuleAbiMismatch(module_id.to_owned()));
            }
            if module.required_capabilities().len() > MAX_CAPABILITIES {
                return Err(CoreError::TooManyCapabilities);
            }
            let mut required = BTreeSet::new();
            for capability in module.required_capabilities() {
                if !valid_module_id(capability) {
                    return Err(CoreError::InvalidCapability(capability.clone()));
                }
                if !required.insert(capability) {
                    return Err(CoreError::InvalidCapability(capability.clone()));
                }
                if !hal.capabilities().contains(capability) {
                    return Err(CoreError::MissingHalCapability {
                        module_id: module_id.to_owned(),
                        capability: capability.clone(),
                    });
                }
                if !policy.granted_capabilities.contains(capability) {
                    return Err(CoreError::MissingGrantedCapability {
                        module_id: module_id.to_owned(),
                        capability: capability.clone(),
                    });
                }
            }
        }

        Ok(Self {
            target: policy.target,
            core_abi: policy.core_abi,
            hal,
            modules,
            state: CoreState::Ready,
        })
    }

    pub fn target(&self) -> &Target {
        &self.target
    }

    pub fn core_abi(&self) -> u32 {
        self.core_abi
    }

    pub fn start(&mut self) -> Result<(), CoreError> {
        match self.state {
            CoreState::Ready => {}
            CoreState::Started | CoreState::Starting => return Err(CoreError::AlreadyStarted),
            CoreState::Failed => return Err(CoreError::Failed),
        }
        self.state = CoreState::Starting;
        for module in &mut self.modules {
            let allowed = module.required_capabilities().iter().cloned().collect();
            let mut hal = CapabilityView {
                hal: self.hal,
                allowed,
            };
            if let Err(message) = module.initialize(&mut hal) {
                self.state = CoreState::Failed;
                return Err(CoreError::ModuleFailure {
                    module_id: module.id().to_owned(),
                    stage: ModuleStage::Initialize,
                    message,
                });
            }
        }
        self.state = CoreState::Started;
        Ok(())
    }

    /// Run one deterministic pass through modules in manifest order.
    pub fn step(&mut self) -> Result<(), CoreError> {
        match self.state {
            CoreState::Started => {}
            CoreState::Failed => return Err(CoreError::Failed),
            CoreState::Ready | CoreState::Starting => return Err(CoreError::NotStarted),
        }
        for module in &mut self.modules {
            let allowed = module.required_capabilities().iter().cloned().collect();
            let mut hal = CapabilityView {
                hal: self.hal,
                allowed,
            };
            if let Err(message) = module.step(&mut hal) {
                self.state = CoreState::Failed;
                return Err(CoreError::ModuleFailure {
                    module_id: module.id().to_owned(),
                    stage: ModuleStage::Step,
                    message,
                });
            }
        }
        Ok(())
    }

    /// Execute one named control on a started module. Parameter and result
    /// maps are bounded at this boundary, and the module receives only its
    /// capability-filtered HAL view. An execution error fails the Core closed
    /// because the action may have partially changed hardware.
    pub fn control(
        &mut self,
        module_id: &str,
        control: &str,
        params: &BTreeMap<String, FeatureValue>,
    ) -> Result<BTreeMap<String, FeatureValue>, CoreError> {
        match self.state {
            CoreState::Started => {}
            CoreState::Failed => return Err(CoreError::Failed),
            CoreState::Ready | CoreState::Starting => return Err(CoreError::NotStarted),
        }
        if !valid_module_id(module_id)
            || !valid_module_id(control)
            || module_id.len() > MAX_CONTROL_ID_BYTES
            || control.len() > MAX_CONTROL_ID_BYTES
            || !control_values_within_limits(params)
        {
            return Err(CoreError::InvalidControlRequest);
        }
        let Some(module) = self
            .modules
            .iter_mut()
            .find(|module| module.id() == module_id)
        else {
            return Err(CoreError::ModuleNotFound(module_id.to_owned()));
        };
        let allowed = module.required_capabilities().iter().cloned().collect();
        let mut hal = CapabilityView {
            hal: self.hal,
            allowed,
        };
        match module.control(control, params, &mut hal) {
            Ok(outputs) if control_values_within_limits(&outputs) => Ok(outputs),
            Ok(_) => {
                self.state = CoreState::Failed;
                Err(CoreError::InvalidControlResult)
            }
            Err(message) => {
                self.state = CoreState::Failed;
                Err(CoreError::ModuleFailure {
                    module_id: module_id.to_owned(),
                    stage: ModuleStage::Control,
                    message,
                })
            }
        }
    }
}

fn control_values_within_limits(values: &BTreeMap<String, FeatureValue>) -> bool {
    values.len() <= MAX_CONTROL_PARAMS && values.iter().all(|(name, value)| {
        valid_module_id(name)
            && name.len() <= MAX_CONTROL_ID_BYTES
            && !matches!(value, FeatureValue::Bytes(bytes) if bytes.len() > MAX_CONTROL_VALUE_BYTES)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, rc::Rc};

    struct MockHal {
        target: Target,
        hal_abi: u32,
        capabilities: BTreeSet<String>,
        calls: Rc<RefCell<Vec<(String, String)>>>,
        response: Option<DeviceHalResultV1>,
    }

    impl FirmwareHal for MockHal {
        fn target(&self) -> &Target {
            &self.target
        }
        fn abi(&self) -> u32 {
            self.hal_abi
        }
        fn capabilities(&self) -> &BTreeSet<String> {
            &self.capabilities
        }
        fn invoke(&mut self, request: &DeviceHalRequestV1) -> Result<DeviceHalResultV1, HalError> {
            self.calls.borrow_mut().push((
                request.capability.clone(),
                format!("{:?}", request.operation),
            ));
            Ok(self
                .response
                .clone()
                .unwrap_or_else(|| match &request.operation {
                    DeviceHalOperationV1::I2cRead { .. }
                    | DeviceHalOperationV1::I2cWriteRead { .. }
                    | DeviceHalOperationV1::SpiTransfer { .. }
                    | DeviceHalOperationV1::UartRead { .. } => DeviceHalResultV1::Bytes(vec![0]),
                    DeviceHalOperationV1::GpioRead => DeviceHalResultV1::Boolean(false),
                    DeviceHalOperationV1::AdcRead { .. }
                    | DeviceHalOperationV1::OneWireReadTemperature { .. } => {
                        DeviceHalResultV1::Integer(0)
                    }
                    DeviceHalOperationV1::TypecRead { .. } => DeviceHalResultV1::Integer(0),
                    _ => DeviceHalResultV1::Unit,
                }))
        }
    }

    struct MockModule {
        id: String,
        module_abi: u32,
        capabilities: Vec<String>,
        fail_init: bool,
    }

    impl FeatureModule for MockModule {
        fn id(&self) -> &str {
            &self.id
        }
        fn runtime_abi(&self) -> u32 {
            self.module_abi
        }
        fn required_capabilities(&self) -> &[String] {
            &self.capabilities
        }
        fn initialize(&mut self, hal: &mut dyn FirmwareHal) -> Result<(), String> {
            if self.fail_init {
                return Err("fixture init failure".into());
            }
            let cap = self.capabilities.first().ok_or("no capability")?;
            hal.invoke(&fixture_request(cap)).map_err(|error| error.0)?;
            Ok(())
        }
        fn step(&mut self, hal: &mut dyn FirmwareHal) -> Result<(), String> {
            if let Some(cap) = self.capabilities.first() {
                hal.invoke(&fixture_request(cap)).map_err(|error| error.0)?;
            }
            Ok(())
        }
    }

    fn fixture_request(capability: &str) -> DeviceHalRequestV1 {
        let operation = match capability {
            "gpio.read" => DeviceHalOperationV1::GpioRead,
            "i2c.read" => DeviceHalOperationV1::I2cRead {
                address: 0x40,
                length: 1,
            },
            other => panic!("no operation fixture for {other}"),
        };
        DeviceHalRequestV1 {
            abi_version: 1,
            binding_id: "fixture.bus".into(),
            capability: capability.into(),
            deadline_ms: 100,
            operation,
        }
    }

    fn target() -> Target {
        Target {
            family: "sample-mcu".into(),
            model: "sample-board-rev-a".into(),
        }
    }

    fn make_hal() -> MockHal {
        MockHal {
            target: target(),
            hal_abi: 1,
            capabilities: BTreeSet::from(["gpio.read".into(), "i2c.read".into()]),
            calls: Rc::new(RefCell::new(Vec::new())),
            response: None,
        }
    }

    fn policy(core_abi: u32, granted_capabilities: BTreeSet<String>) -> CompositionPolicy {
        CompositionPolicy {
            target: target(),
            core_abi,
            supported_core_abis: BTreeSet::from([1]),
            supported_hal_abis: BTreeSet::from([1]),
            supported_module_abis: BTreeSet::from([1]),
            supported_device_ir_abis: BTreeSet::from([1]),
            granted_capabilities,
        }
    }

    fn module(id: &str, capability: &str) -> Box<dyn FeatureModule> {
        Box::new(MockModule {
            id: id.into(),
            module_abi: 1,
            capabilities: vec![capability.into()],
            fail_init: false,
        })
    }

    fn portable_manifest_fixture() -> (Vec<u8>, FirmwarePayloads) {
        let core = b"core payload".to_vec();
        let hal_payload = b"hal payload".to_vec();
        let ir = b"portable IR module".to_vec();
        let manifest = FirmwareManifestV1 {
            format_version: 1,
            target: target(),
            core: CoreManifestEntry {
                id: "ozma.core.reference".into(),
                version: "0.1.0".into(),
                core_abi: 1,
                artifact_sha256: sha256_hex(&core),
            },
            hal: HalManifestEntry {
                id: "ozma.hal.fixture".into(),
                version: "0.1.0".into(),
                hal_abi: 1,
                target: target(),
                capabilities: vec!["gpio.read".into(), "i2c.read".into()],
                artifact_sha256: sha256_hex(&hal_payload),
            },
            modules: vec![ModuleManifestEntry::OzmaIr {
                id: "sensor.environment".into(),
                version: "1.0.0".into(),
                required_capabilities: vec!["i2c.read".into()],
                artifact_sha256: sha256_hex(&ir),
                device_ir_abi: 1,
            }],
        };
        let payloads = FirmwarePayloads {
            core,
            hal: hal_payload,
            modules: BTreeMap::from([(
                "sensor.environment".into(),
                ModulePayload {
                    artifact: ir,
                    source_ir: None,
                },
            )]),
        };
        (serde_json::to_vec(&manifest).unwrap(), payloads)
    }

    #[test]
    fn validates_composition_before_module_initialization_then_steps_in_order() {
        let mut hal = make_hal();
        let calls = hal.calls.clone();
        let granted = BTreeSet::from(["gpio.read".into(), "i2c.read".into()]);
        let mut core = FirmwareCore::new(
            policy(1, granted),
            &mut hal,
            vec![
                module("sensor.env", "i2c.read"),
                module("input.button", "gpio.read"),
            ],
        )
        .unwrap();
        assert_eq!(calls.borrow().len(), 0);
        assert_eq!(core.target(), &target());
        assert_eq!(core.core_abi(), 1);
        core.start().unwrap();
        core.step().unwrap();
        assert_eq!(
            calls.borrow().as_slice(),
            [
                (
                    "i2c.read".into(),
                    "I2cRead { address: 64, length: 1 }".into()
                ),
                ("gpio.read".into(), "GpioRead".into()),
                (
                    "i2c.read".into(),
                    "I2cRead { address: 64, length: 1 }".into()
                ),
                ("gpio.read".into(), "GpioRead".into()),
            ]
        );
    }

    #[test]
    fn loads_sdk_manifest_and_checks_payloads_before_composition() {
        let (manifest, payloads) = portable_manifest_fixture();
        let mut hal = make_hal();
        let calls = hal.calls.clone();
        let grants = BTreeSet::from(["i2c.read".into()]);
        let mut core = FirmwareCore::from_manifest_json(
            policy(1, grants),
            &mut hal,
            &manifest,
            &payloads,
            vec![module("sensor.environment", "i2c.read")],
        )
        .unwrap();
        assert!(calls.borrow().is_empty());
        assert_eq!(core.target(), &target());
        core.start().unwrap();
        core.step().unwrap();
        assert_eq!(calls.borrow().len(), 2);

        let mut bad_payloads = payloads;
        bad_payloads
            .modules
            .get_mut("sensor.environment")
            .unwrap()
            .artifact = b"tampered".to_vec();
        let mut hal = make_hal();
        assert!(matches!(
            FirmwareCore::from_manifest_json(
                policy(1, BTreeSet::from(["i2c.read".into()])),
                &mut hal,
                &manifest,
                &bad_payloads,
                vec![module("sensor.environment", "i2c.read")],
            ),
            Err(CoreError::PayloadDigestMismatch(id)) if id == "sensor.environment"
        ));
    }

    #[test]
    fn rejects_manifest_target_capability_unknown_fields_and_size_before_calls() {
        let (manifest, payloads) = portable_manifest_fixture();
        let mut hal = make_hal();
        let mut target_mismatch: FirmwareManifestV1 = serde_json::from_slice(&manifest).unwrap();
        target_mismatch.target.model = "other-board".into();
        let target_json = serde_json::to_vec(&target_mismatch).unwrap();
        assert_eq!(
            FirmwareCore::from_manifest_json(
                policy(1, BTreeSet::from(["i2c.read".into()])),
                &mut hal,
                &target_json,
                &payloads,
                vec![module("sensor.environment", "i2c.read")],
            )
            .err(),
            Some(CoreError::TargetMismatch)
        );

        let mut ungranted = policy(1, BTreeSet::new());
        let mut hal = make_hal();
        assert!(matches!(
            FirmwareCore::from_manifest_json(
                ungranted.clone(),
                &mut hal,
                &manifest,
                &payloads,
                vec![module("sensor.environment", "i2c.read")],
            ),
            Err(CoreError::MissingGrantedCapability { .. })
        ));
        ungranted.granted_capabilities.insert("i2c.read".into());

        let unknown_field = String::from_utf8(manifest.clone()).unwrap().replace(
            "\"format_version\":1",
            "\"format_version\":1,\"unexpected\":true",
        );
        let mut hal = make_hal();
        assert_eq!(
            FirmwareCore::from_manifest_json(
                policy(1, BTreeSet::from(["i2c.read".into()])),
                &mut hal,
                unknown_field.as_bytes(),
                &payloads,
                vec![module("sensor.environment", "i2c.read")],
            )
            .err(),
            Some(CoreError::InvalidManifest)
        );

        let mut hal = make_hal();
        assert_eq!(
            FirmwareCore::from_manifest_json(
                policy(1, BTreeSet::new()),
                &mut hal,
                &vec![b' '; MAX_MANIFEST_BYTES + 1],
                &payloads,
                vec![],
            )
            .err(),
            Some(CoreError::ManifestTooLarge)
        );
    }

    #[test]
    fn accepts_native_lowering_only_with_matching_source_provenance() {
        let (json, payloads) = portable_manifest_fixture();
        let mut manifest: FirmwareManifestV1 = serde_json::from_slice(&json).unwrap();
        let native = b"statically linked native module".to_vec();
        let source_ir = b"canonical source IR".to_vec();
        manifest.modules = vec![ModuleManifestEntry::NativeLowering {
            id: "sensor.environment".into(),
            version: "1.0.0".into(),
            required_capabilities: vec!["i2c.read".into()],
            artifact_sha256: sha256_hex(&native),
            source_ir_sha256: sha256_hex(&source_ir),
            compiler: CompilerManifestEntry {
                id: "ozma-ir-compiler".into(),
                version: "0.2.0".into(),
            },
            target: target(),
            runtime_abi: 1,
        }];
        let manifest = serde_json::to_vec(&manifest).unwrap();
        let mut payloads = payloads;
        payloads.modules.insert(
            "sensor.environment".into(),
            ModulePayload {
                artifact: native,
                source_ir: Some(source_ir),
            },
        );
        let mut hal = make_hal();
        assert!(FirmwareCore::from_manifest_json(
            policy(1, BTreeSet::from(["i2c.read".into()])),
            &mut hal,
            &manifest,
            &payloads,
            vec![module("sensor.environment", "i2c.read")],
        )
        .is_ok());

        let mut tampered = payloads;
        tampered
            .modules
            .get_mut("sensor.environment")
            .unwrap()
            .source_ir = Some(b"different source".to_vec());
        let mut hal = make_hal();
        assert!(matches!(
            FirmwareCore::from_manifest_json(
                policy(1, BTreeSet::from(["i2c.read".into()])),
                &mut hal,
                &manifest,
                &tampered,
                vec![module("sensor.environment", "i2c.read")],
            ),
            Err(CoreError::PayloadDigestMismatch(id)) if id == "sensor.environment source IR"
        ));
    }

    #[test]
    fn parser_accepts_the_sdk_golden_manifest_shape() {
        let vectors: serde_json::Value = serde_json::from_str(include_str!(
            "../../sdk/conformance/golden/device-firmware-manifest-v1.json"
        ))
        .unwrap();
        let manifest: FirmwareManifestV1 =
            serde_json::from_value(vectors["cases"][0]["manifest"].clone()).unwrap();
        assert_eq!(manifest.format_version, 1);
        assert_eq!(manifest.modules.len(), 2);
        assert_eq!(manifest.target.model, "sample-board-rev-a");
    }

    #[test]
    fn rejects_target_abi_duplicate_and_missing_capabilities_before_hal_calls() {
        let granted = BTreeSet::from(["i2c.read".into()]);
        let mut wrong_hal = make_hal();
        wrong_hal.target.model = "different-board".into();
        assert_eq!(
            FirmwareCore::new(policy(1, granted.clone()), &mut wrong_hal, vec![]).err(),
            Some(CoreError::TargetMismatch)
        );

        let mut hal = make_hal();
        let calls = hal.calls.clone();
        hal.hal_abi = 2;
        assert_eq!(
            FirmwareCore::new(policy(1, granted.clone()), &mut hal, vec![]).err(),
            Some(CoreError::HalAbiMismatch)
        );
        hal.hal_abi = 1;
        assert_eq!(
            FirmwareCore::new(policy(2, granted.clone()), &mut hal, vec![]).err(),
            Some(CoreError::CoreAbiMismatch)
        );
        assert_eq!(
            FirmwareCore::new(
                policy(1, granted.clone()),
                &mut hal,
                vec![module("same", "i2c.read"), module("same", "i2c.read")]
            )
            .err(),
            Some(CoreError::DuplicateModule("same".into()))
        );
        let wrong_module_abi = MockModule {
            id: "future.module".into(),
            module_abi: 2,
            capabilities: vec!["i2c.read".into()],
            fail_init: false,
        };
        assert_eq!(
            FirmwareCore::new(
                policy(1, granted.clone()),
                &mut hal,
                vec![Box::new(wrong_module_abi)]
            )
            .err(),
            Some(CoreError::ModuleAbiMismatch("future.module".into()))
        );
        assert_eq!(
            FirmwareCore::new(
                policy(1, granted.clone()),
                &mut hal,
                vec![module("gpio", "gpio.read")]
            )
            .err(),
            Some(CoreError::MissingGrantedCapability {
                module_id: "gpio".into(),
                capability: "gpio.read".into(),
            })
        );
        assert!(calls.borrow().is_empty());
    }

    #[test]
    fn failed_module_initialization_cannot_be_retried_in_place() {
        let mut hal = make_hal();
        let granted = BTreeSet::from(["i2c.read".into()]);
        let failing = MockModule {
            id: "sensor.env".into(),
            module_abi: 1,
            capabilities: vec!["i2c.read".into()],
            fail_init: true,
        };
        let mut core = FirmwareCore::new(
            policy(1, granted.clone()),
            &mut hal,
            vec![Box::new(failing)],
        )
        .unwrap();
        assert_eq!(
            core.start(),
            Err(CoreError::ModuleFailure {
                module_id: "sensor.env".into(),
                stage: ModuleStage::Initialize,
                message: "fixture init failure".into(),
            })
        );
        assert_eq!(core.start(), Err(CoreError::Failed));
        assert_eq!(core.step(), Err(CoreError::Failed));
    }

    #[test]
    fn module_cannot_invoke_a_capability_outside_its_filtered_view() {
        let mut hal = make_hal();
        let calls = hal.calls.clone();
        let granted = BTreeSet::from(["i2c.read".into(), "gpio.read".into()]);
        let mut core = FirmwareCore::new(
            policy(1, granted.clone()),
            &mut hal,
            vec![module("sensor.env", "i2c.read")],
        )
        .unwrap();
        core.start().unwrap();
        let mut view = CapabilityView {
            hal: core.hal,
            allowed: BTreeSet::from(["i2c.read".into()]),
        };
        assert_eq!(
            view.invoke(&fixture_request("gpio.read")),
            Err(HalError("capability is not granted to this module".into()))
        );
        assert_eq!(calls.borrow().len(), 1);
    }

    #[test]
    fn typed_hal_rejects_mismatched_or_oversized_requests_before_dispatch() {
        let mut hal = make_hal();
        let calls = hal.calls.clone();
        let mut view = CapabilityView {
            hal: &mut hal,
            allowed: BTreeSet::from(["i2c.read".into()]),
        };

        let mut mismatched = fixture_request("i2c.read");
        mismatched.operation = DeviceHalOperationV1::GpioRead;
        assert!(view.invoke(&mismatched).is_err());

        let mut oversized = fixture_request("i2c.read");
        oversized.operation = DeviceHalOperationV1::I2cWrite {
            address: 0x40,
            data: vec![0; MAX_HAL_OPERATION_BYTES + 1],
        };
        oversized.capability = "i2c.write".into();
        assert!(view.invoke(&oversized).is_err());
        assert!(calls.borrow().is_empty());

        let unknown_field = r#"{
            "abi_version": 1,
            "binding_id": "fixture.bus",
            "capability": "gpio.read",
            "deadline_ms": 100,
            "operation": {"kind":"gpio_read","unexpected":true}
        }"#;
        assert!(serde_json::from_str::<DeviceHalRequestV1>(unknown_field).is_err());
    }

    #[test]
    fn typed_hal_bounds_results_after_dispatch() {
        let mut hal = make_hal();
        let calls = hal.calls.clone();
        hal.response = Some(DeviceHalResultV1::Bytes(vec![
            0;
            MAX_HAL_OPERATION_BYTES + 1
        ]));
        let mut view = CapabilityView {
            hal: &mut hal,
            allowed: BTreeSet::from(["gpio.read".into()]),
        };
        assert_eq!(
            view.invoke(&fixture_request("gpio.read")),
            Err(HalError("Device HAL v1 result exceeds bounds".into()))
        );
        assert_eq!(calls.borrow().len(), 1);
    }

    #[test]
    fn typed_hal_enforces_operation_specific_result_kinds() {
        let mut hal = make_hal();
        let calls = hal.calls.clone();
        hal.response = Some(DeviceHalResultV1::Boolean(true));
        let mut view = CapabilityView {
            hal: &mut hal,
            allowed: BTreeSet::from(["i2c.read".into()]),
        };
        assert_eq!(
            view.invoke(&fixture_request("i2c.read")),
            Err(HalError(
                "Device HAL v1 result type does not match operation".into()
            ))
        );
        assert_eq!(calls.borrow().len(), 1);
    }

    #[test]
    fn can_send_preserves_legacy_bytes_and_explicit_frame_format() {
        for (identifier, extended, valid) in [
            (0x123, None, true),
            (CAN_EXTENDED_ID_MAX, None, true),
            (CAN_EXTENDED_ID_MAX + 1, None, false),
            (CAN_STANDARD_ID_MAX, Some(false), true),
            (CAN_STANDARD_ID_MAX + 1, Some(false), false),
            (0x123, Some(true), true),
            (CAN_EXTENDED_ID_MAX, Some(true), true),
            (CAN_EXTENDED_ID_MAX + 1, Some(true), false),
        ] {
            let format = extended.map_or(String::new(), |flag| format!(",\"extended\":{flag}"));
            let json = format!(
                r#"{{"abi_version":1,"binding_id":"can","capability":"can.send","deadline_ms":1,"operation":{{"kind":"can_send","identifier":{identifier}{format},"data":[],"fd":false,"brs":false}}}}"#
            );
            let parsed: DeviceHalRequestV1 = serde_json::from_str(&json).unwrap();
            assert!(matches!(
                parsed.operation,
                DeviceHalOperationV1::CanSend { extended: flag, .. } if extended == flag
            ));
            assert_eq!(parsed.validate().is_ok(), valid, "{json}");
            assert_eq!(serde_json::to_string(&parsed).unwrap(), json);
        }

        for invalid in ["null", "0", "\"false\""] {
            let json = format!(
                r#"{{"kind":"can_send","identifier":1,"extended":{invalid},"data":[],"fd":false,"brs":false}}"#
            );
            assert!(serde_json::from_str::<DeviceHalOperationV1>(&json).is_err());
        }
    }

    #[test]
    fn can_receive_bounds_identifier_and_mask_by_filter_format() {
        for extended in [false, true] {
            let limit = if extended {
                CAN_EXTENDED_ID_MAX
            } else {
                CAN_STANDARD_ID_MAX
            };
            for (id, mask, valid) in [
                (0, 0, true),
                (limit, limit, true),
                (limit + 1, limit, false),
                (limit, limit + 1, false),
            ] {
                let request = DeviceHalRequestV1 {
                    abi_version: 1,
                    binding_id: "can".into(),
                    capability: "can.receive".into(),
                    deadline_ms: 1,
                    operation: DeviceHalOperationV1::CanReceive {
                        id,
                        mask,
                        extended,
                        length: 1,
                        fd: false,
                    },
                };
                assert_eq!(request.validate().is_ok(), valid, "{request:?}");
            }
        }
    }

    #[test]
    fn typed_hal_accepts_and_rejects_the_sdk_golden_vectors() {
        let suite: serde_json::Value = serde_json::from_str(include_str!(
            "../../sdk/conformance/golden/device-hal-request-v1.json"
        ))
        .unwrap();
        for case in suite["cases"].as_array().unwrap() {
            let request = case["request"].clone();
            let parsed = serde_json::from_value::<DeviceHalRequestV1>(request);
            if case["expected"] == "accept" {
                let request = parsed.unwrap();
                assert!(request.validate().is_ok(), "{}", case["id"]);
                let result =
                    serde_json::from_value::<DeviceHalResultV1>(case["result"].clone()).unwrap();
                assert!(result.validate().is_ok(), "{}", case["id"]);
            } else if case["id"] == "unknown-operation-field" {
                assert!(parsed.is_err(), "{}", case["id"]);
            } else {
                assert!(parsed.unwrap().validate().is_err(), "{}", case["id"]);
            }
        }
    }
}
