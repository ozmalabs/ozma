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
    pub controls: BTreeMap<String, Vec<Step>>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Step {
    Write {
        bus: String,
        data: Vec<u8>,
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
    CanSend {
        bus: String,
        id: u32,
        data: Vec<u8>,
    },
    CanReceive {
        bus: String,
        filter: CanFilter,
        length: u32,
        timeout_ms: u32,
        into: String,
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
    GpioSet {
        bus: String,
        value: bool,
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

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ProgramLimits {
    pub max_steps: u32,
    pub max_total_delay_ms: u32,
    pub max_transfer_bytes: u32,
    pub max_repeat_count: u16,
    pub max_variables: u16,
}

impl Default for ProgramLimits {
    fn default() -> Self {
        Self {
            max_steps: 256,
            max_total_delay_ms: 10_000,
            max_transfer_bytes: 4096,
            max_repeat_count: 1024,
            max_variables: 128,
        }
    }
}
