// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const IR_VERSION: u32 = 1;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct DeviceSpec {
    pub ir_version: u32,
    pub id: String,
    pub name: String,
    pub provenance: Provenance,
    pub buses: Vec<BusBinding>,
    pub program: Program,
    /// Non-executable physical, thermal, electrical, and power references for
    /// deployment planning; these fields never authorize hardware access.
    #[serde(default)]
    pub planning: PlanningReference,
    /// Known firmware and ways to reach other builds. Descriptive only; it
    /// does not authorize flashing or execute an update method.
    #[serde(default)]
    pub firmware: FirmwareReference,
    #[serde(default)]
    pub evidence: Vec<Evidence>,
    #[serde(default)]
    pub outputs: Vec<Output>,
    #[serde(default)]
    pub limits: ProgramLimits,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Provenance {
    pub source: String,
    #[serde(default)]
    pub revision: Option<String>,
    #[serde(default)]
    pub references: Vec<SourceRef>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SourceRef {
    pub locator: String,
    #[serde(default)]
    pub confidence: Confidence,
}

/// Source citations attached to a stable JSON Pointer in the device spec.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    pub target: String,
    pub references: Vec<SourceRef>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct PlanningReference {
    pub physical: Option<PhysicalReference>,
    pub electrical: Option<ElectricalReference>,
    pub thermal: Option<ThermalReference>,
    pub power: Option<PowerReference>,
}

/// Firmware provenance and update-path knowledge for this device.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct FirmwareReference {
    pub flash_methods: Vec<FlashMethod>,
    pub builds: Vec<FirmwareBuild>,
    pub transitions: Vec<FirmwareTransition>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FlashMethod {
    pub id: String,
    pub kind: FlashMethodKindValue,
    pub description: String,
    #[serde(default)]
    pub access: Vec<FlashAccess>,
    #[serde(default)]
    pub identity: Option<FlashIdentity>,
    /// Free-form, bounded operator guidance; citations describe evidence.
    #[serde(default)]
    pub recovery: Option<String>,
    #[serde(default)]
    pub references: Vec<SourceRef>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FlashMethodKind {
    UsbDfu,
    SerialBootloader,
    NetworkOta,
    VendorOta,
    RemovableMedia,
    UartConsole,
    InCircuitSpi,
    InCircuitSwdJtag,
    EmmcIsp,
    ChipOff,
    ChipReplace,
    Other,
}

impl Serialize for FlashMethodKindValue {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Known(kind) => kind.serialize(serializer),
            Self::Custom(kind) => serializer.serialize_str(kind),
        }
    }
}

impl<'de> Deserialize<'de> for FlashMethodKindValue {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        let known = match value.as_str() {
            "usb_dfu" => Some(FlashMethodKind::UsbDfu),
            "serial_bootloader" => Some(FlashMethodKind::SerialBootloader),
            "network_ota" => Some(FlashMethodKind::NetworkOta),
            "vendor_ota" => Some(FlashMethodKind::VendorOta),
            "removable_media" => Some(FlashMethodKind::RemovableMedia),
            "uart_console" => Some(FlashMethodKind::UartConsole),
            "in_circuit_spi" => Some(FlashMethodKind::InCircuitSpi),
            "in_circuit_swd_jtag" => Some(FlashMethodKind::InCircuitSwdJtag),
            "emmc_isp" => Some(FlashMethodKind::EmmcIsp),
            "chip_off" => Some(FlashMethodKind::ChipOff),
            "chip_replace" => Some(FlashMethodKind::ChipReplace),
            "other" => Some(FlashMethodKind::Other),
            _ => None,
        };
        Ok(known.map_or_else(|| Self::Custom(value), Self::Known))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FlashMethodKindValue {
    Known(FlashMethodKind),
    Custom(String),
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum FlashAccess {
    Remote,
    LocalNetwork { ports: Vec<u16> },
    Physical { actions: Vec<PhysicalAction> },
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PhysicalAction {
    OpenCase,
    Clip,
    Solder,
    Desolder,
    RemoveChip,
    ReplaceChip,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FlashIdentity {
    HardwareMeasured,
    OperatorAttested,
    SoftwareReported,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FirmwareBuild {
    pub id: String,
    pub version: String,
    pub publisher: FirmwarePublisher,
    #[serde(default)]
    pub publisher_name: Option<String>,
    #[serde(default)]
    pub digests: Vec<FirmwareDigest>,
    #[serde(default)]
    pub security_notes: Vec<String>,
    #[serde(default)]
    pub advisories: Vec<String>,
    /// Methods that can install this build.
    #[serde(default)]
    pub writable_by: Vec<String>,
    /// Methods exposed by this build to install a later build.
    #[serde(default)]
    pub update_methods: Vec<String>,
    /// Required only for Ozma builds.
    #[serde(default)]
    pub signing: Option<OzmaFirmwareSigning>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FirmwarePublisher {
    Vendor,
    Ozma,
    Other,
    Unknown,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FirmwareDigest {
    pub algorithm: String,
    pub value: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct OzmaFirmwareSigning {
    pub key_id: String,
    pub release_id: String,
    pub manifest_sha256: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FirmwareTransition {
    pub from: String,
    pub to: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present_method"
    )]
    pub method: Option<String>,
    pub status: TransitionStatus,
    pub notes: Vec<String>,
    #[serde(default)]
    pub references: Vec<SourceRef>,
}

// A missing method is valid; an explicitly supplied method must be a string.
fn present_method<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TransitionStatus {
    Supported,
    Blocked,
    Unknown,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PhysicalReference {
    pub package: String,
    pub dimensions_mm: Option<DimensionsMm>,
    pub terminal_pitch_mm: Option<f64>,
    pub mounting: Option<String>,
    pub pinout: Vec<PinReference>,
    pub layout_notes: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct DimensionsMm {
    pub length: NumericRange,
    pub width: NumericRange,
    pub height: NumericRange,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct NumericRange {
    pub min: f64,
    pub typical: Option<f64>,
    pub max: f64,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PinReference {
    pub number: String,
    pub name: String,
    pub function: String,
    pub position: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ElectricalReference {
    pub supply_voltage_v: Option<NumericRange>,
    pub logic_high_min_vdd_ratio: Option<f64>,
    pub logic_low_max_vdd_ratio: Option<f64>,
    pub interfaces: Vec<String>,
    pub max_bus_frequency_hz: Option<u32>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ThermalReference {
    pub operating_temperature_c: Vec<NamedRange>,
    pub storage_temperature_c: Option<NumericRange>,
    pub max_reflow_temperature_c: Option<f64>,
    pub junction_to_ambient_c_per_w: Option<f64>,
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct NamedRange {
    pub variant: String,
    pub range: NumericRange,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PowerReference {
    pub current_profiles: Vec<CurrentProfile>,
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CurrentProfile {
    pub mode: String,
    pub unit: String,
    pub typical: Option<f64>,
    pub max: Option<f64>,
    pub condition: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    Datasheet,
    #[default]
    Inferred,
    Unknown,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct BusBinding {
    pub id: String,
    #[serde(flatten)]
    pub bus: Bus,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Bus {
    I2c {
        address: u16,
        #[serde(default)]
        ten_bit: bool,
    },
    Spi {
        chip_select: String,
        mode: u8,
        max_hz: u32,
    },
    Can {
        interface: String,
        bitrate: u32,
        extended: bool,
        /// Optional CAN-FD data phase bitrate. When absent, the binding is
        /// classic CAN only; the host interface must already be configured
        /// for this bitrate before execution.
        #[serde(default)]
        data_bitrate: Option<u32>,
    },
    Uart {
        interface: String,
        baud: u32,
        data_bits: u8,
        parity: Parity,
        stop_bits: u8,
    },
    Gpio {
        chip: String,
        line: u32,
    },
    Adc {
        device: String,
        channel: String,
        max_samples_per_second: u32,
    },
    Pwm {
        device: String,
        channel: String,
        max_hz: u32,
    },
    OneWire {
        bus: String,
    },
    /// Fixed, read-only Linux Type-C class ABI. The operator supplies one
    /// explicit portN binding at runtime; specs cannot name sysfs paths.
    Typec {},
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TypecField {
    Connected,
    PowerRole,
    DataRole,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Parity {
    None,
    Even,
    Odd,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Program {
    pub init: Vec<Step>,
    pub sample: Vec<Step>,
    #[serde(default)]
    pub controls: BTreeMap<String, Control>,
}

/// A named control with optional typed, bounded inputs. The custom
/// deserializer keeps the original `"name": [steps]` form valid.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(untagged)]
pub enum Control {
    Steps(Vec<Step>),
    Definition {
        #[serde(default)]
        parameters: BTreeMap<String, ControlParameter>,
        steps: Vec<Step>,
    },
}

impl Control {
    pub fn steps(&self) -> &[Step] {
        match self {
            Self::Steps(steps) => steps,
            Self::Definition { steps, .. } => steps,
        }
    }
    pub fn parameters(&self) -> &BTreeMap<String, ControlParameter> {
        static EMPTY: std::sync::OnceLock<BTreeMap<String, ControlParameter>> =
            std::sync::OnceLock::new();
        match self {
            Self::Steps(_) => EMPTY.get_or_init(BTreeMap::new),
            Self::Definition { parameters, .. } => parameters,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ControlParameter {
    #[serde(rename = "type")]
    pub ty: ParameterType,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub default: Option<ParameterValue>,
    #[serde(default)]
    pub min: Option<i64>,
    #[serde(default)]
    pub max: Option<i64>,
    /// Maximum byte length for `bytes` parameters, bounded by the validator.
    #[serde(default)]
    pub max_bytes: Option<u32>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ParameterType {
    Integer,
    Boolean,
    Bytes,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(untagged)]
pub enum ParameterValue {
    Integer(i64),
    Boolean(bool),
    Bytes(Vec<u8>),
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Step {
    Write {
        bus: String,
        data: Vec<u8>,
    },
    /// Evaluate a bounded byte expression and write it to the selected bus.
    WriteExpr {
        bus: String,
        data: Expr,
        max_length: u32,
    },
    Read {
        bus: String,
        length: u32,
        into: String,
    },
    WriteRead {
        bus: String,
        write: Vec<u8>,
        read_length: u32,
        into: String,
    },
    SpiTransfer {
        bus: String,
        tx: Vec<u8>,
        rx_length: u32,
        into: String,
    },
    /// Evaluate a bounded byte expression and transmit it on the selected SPI
    /// binding without capturing a response. The binding supplies mode and
    /// clock rate; the node supplies the operator-allowlisted device path.
    SpiWriteExpr {
        bus: String,
        data: Expr,
        max_length: u32,
    },
    CanSend {
        bus: String,
        id: u32,
        data: Vec<u8>,
        #[serde(default)]
        fd: bool,
        #[serde(default)]
        brs: bool,
    },
    CanReceive {
        bus: String,
        filter: CanFilter,
        length: u32,
        timeout_ms: u32,
        into: String,
        #[serde(default)]
        fd: bool,
    },
    UartWrite {
        bus: String,
        data: Vec<u8>,
    },
    UartRead {
        bus: String,
        length: u32,
        timeout_ms: u32,
        into: String,
    },
    UartReadFrame {
        bus: String,
        sync_prefix: Vec<u8>,
        frame_length: u32,
        max_scan_bytes: u32,
        timeout_ms: u32,
        into: String,
    },
    GpioSet {
        bus: String,
        value: bool,
    },
    /// Drive an allowlisted GPIO output for a bounded pulse, restoring its
    /// prior value when the pulse completes.
    GpioPulse {
        bus: String,
        value: bool,
        duration_ms: u32,
    },
    GpioRead {
        bus: String,
        into: String,
    },
    AdcRead {
        bus: String,
        samples: u16,
        into: String,
    },
    PwmSet {
        bus: String,
        frequency_hz: u32,
        duty_permille: u16,
    },
    OneWireReadTemperature {
        bus: String,
        rom_id: String,
        into: String,
    },
    /// Read one field from the fixed, read-only Linux Type-C class ABI.
    TypecRead {
        bus: String,
        field: TypecField,
        into: String,
    },
    Delay {
        milliseconds: u32,
    },
    Let {
        name: String,
        value: Expr,
    },
    Assert {
        condition: Expr,
        code: String,
    },
    Emit {
        output: String,
        value: Expr,
    },
    Repeat {
        count: u16,
        steps: Vec<Step>,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CanFilter {
    pub id: u32,
    pub mask: u32,
    pub extended: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(tag = "fn", rename_all = "snake_case", deny_unknown_fields)]
pub enum Expr {
    Const {
        value: i64,
    },
    Bool {
        value: bool,
    },
    Var {
        name: String,
    },
    BytesConcat {
        values: Vec<Expr>,
    },
    IntegerToBytes {
        value: Box<Expr>,
        width: u8,
        endian: Endian,
        signed: bool,
    },
    Slice {
        value: Box<Expr>,
        offset: u8,
        width: u8,
        signed: bool,
    },
    BytesInt {
        value: Box<Expr>,
        offset: u32,
        width: u8,
        endian: Endian,
        signed: bool,
    },
    BytesSlice {
        value: Box<Expr>,
        offset: u32,
        length: u32,
    },
    /// Encode grouped bytes as one SPI symbol byte per input bit. `byte_order`
    /// is a permutation of source-byte indexes within each group. The input
    /// must contain complete groups and is bounded by `max_input_bytes`.
    BytesEncodeSymbols {
        value: Box<Expr>,
        group_size: u8,
        byte_order: Vec<u8>,
        bit_order: BitOrder,
        zero_symbol: u8,
        one_symbol: u8,
        suffix_byte: u8,
        suffix_length: u32,
        max_input_bytes: u32,
    },
    Unary {
        op: UnaryOp,
        value: Box<Expr>,
    },
    Binary {
        op: BinaryOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Select {
        condition: Box<Expr>,
        yes: Box<Expr>,
        no: Box<Expr>,
    },
    Crc {
        algorithm: CrcAlgorithm,
        value: Box<Expr>,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BitOrder {
    MsbFirst,
    LsbFirst,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Endian {
    Big,
    Little,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UnaryOp {
    Not,
    Negate,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BinaryOp {
    Add,
    Subtract,
    Multiply,
    Divide,
    Modulo,
    And,
    Or,
    Xor,
    ShiftLeft,
    ShiftRight,
    Equal,
    NotEqual,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CrcAlgorithm {
    Crc8Smbus,
    Crc8Sensirion,
    Crc8Si7021,
    Crc16Modbus,
    Crc16Ccitt,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Output {
    pub id: String,
    pub kind: OutputKind,
    pub unit: String,
    #[serde(default)]
    pub decimal_places: u8,
    #[serde(default)]
    pub range: Option<(f64, f64)>,
    pub provenance: Provenance,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OutputKind {
    Sensor,
    BinarySensor,
    AnalogInput,
    DigitalOutput,
    PwmOutput,
    Led,
    Actuator,
    CanSignal,
    State,
}

/// Absolute implementation ceilings for executable device programs.
///
/// These mirror the hard bounds enforced by the `ozma-node` bus and serial
/// backends. They are independent of any artifact's self-declared
/// [`ProgramLimits`]: a spec may request a tighter budget, but never a wider
/// one. Per-bus transfer ceilings are applied to each operation, while
/// [`MAX_TRANSFER_BYTES`] is the widest ceiling any supported bus allows.
pub const MAX_PROGRAM_STEPS: u32 = 4_096;
/// Longest worst-case expanded delay across init, sample, and control programs.
pub const MAX_TOTAL_DELAY_MS: u32 = 60_000;
/// Widest single-transfer ceiling (SPI and UART hard cap).
pub const MAX_TRANSFER_BYTES: u32 = 65_536;
/// SMBus block ceiling (`ozma-node` `buses::MAX_BLOCK_BYTES`).
pub const MAX_I2C_TRANSFER_BYTES: u32 = 32;
/// SPI hard transfer ceiling (`ozma-node` `buses::MAX_TRANSFER_BYTES`); the
/// node's default (and CLI default) is 4 KiB.
pub const MAX_SPI_TRANSFER_BYTES: u32 = 65_536;
/// Serial read/write hard ceiling (`ozma-node` `serial::{MAX_READ_BYTES,
/// MAX_WRITE_BYTES}`).
pub const MAX_UART_TRANSFER_BYTES: u32 = 65_536;
/// CAN-FD payload ceiling; classic CAN is separately limited to 8 bytes.
pub const MAX_CAN_TRANSFER_BYTES: u32 = 64;
/// Maximum distinct variables produced across all programs.
pub const MAX_VARIABLES: u16 = 128;
/// Maximum expression nesting depth accepted by validation.
pub const MAX_EXPRESSION_DEPTH: usize = 32;
/// Maximum count of one bounded repeat step.
pub const MAX_REPEAT_COUNT: u16 = 1_024;
/// Maximum declared outputs in one device spec.
pub const MAX_OUTPUTS: usize = 64;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ProgramLimits {
    pub max_steps: u32,
    pub max_total_delay_ms: u32,
    pub max_transfer_bytes: u32,
    pub max_repeat_count: u16,
    pub max_variables: u16,
    /// Minimum polling interval requested by the device definition. `None`
    /// keeps the node's established two-second default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum_sampling_interval_ms: Option<u32>,
}

impl Default for ProgramLimits {
    fn default() -> Self {
        Self {
            max_steps: 256,
            max_total_delay_ms: 10_000,
            max_transfer_bytes: 4096,
            max_repeat_count: 1024,
            max_variables: 128,
            minimum_sampling_interval_ms: None,
        }
    }
}
