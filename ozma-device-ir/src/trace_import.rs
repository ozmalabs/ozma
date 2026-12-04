// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Bounded importer for behaviour traces captured from vendor firmware.
//!
//! A behaviour trace records what a vendor program did to the hardware while
//! it ran: I²C transactions, GPIO and PWM changes, memory-mapped register
//! access, and operator-placed markers such as "switched to night mode". The
//! importer turns that record into candidate Device IR bus bindings and steps
//! so a reviewer can author a `DeviceSpec` that reproduces the behaviour
//! without the vendor code.
//!
//! A trace shows one run, not the rules behind it. It cannot say which writes
//! were required, which values depend on calibration or state, or how errors
//! were handled. The report therefore always has `executable: false` and has
//! no conversion to [`crate::DeviceSpec`].

use crate::model::{
    Bus, BusBinding, Step, MAX_I2C_TRANSFER_BYTES, MAX_PROGRAM_STEPS, MAX_TOTAL_DELAY_MS,
    MAX_VARIABLES,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use thiserror::Error;

pub const TRACE_FORMAT: &str = "ozma-behaviour-trace";
pub const PARTIAL_IMPORT_FORMAT: &str = "ozma-device-partial-import";
pub const TRACE_FORMAT_VERSION: u32 = 1;
pub const TRACE_IMPORT_VERSION: u32 = 1;
pub const MAX_TRACE_BYTES: usize = 8 * 1024 * 1024;
const MAX_EVENTS: usize = 200_000;
const MAX_TRACE_DURATION_US: u64 = 24 * 60 * 60 * 1_000_000;
const MAX_IMPORTED_STEPS: usize = MAX_PROGRAM_STEPS as usize;
const MAX_IMPORTED_READS: usize = MAX_VARIABLES as usize;
const MAX_LABEL_BYTES: usize = 64;
const MAX_TEXT_BYTES: usize = 512;
const MAX_NAME_BYTES: usize = 64;
/// Gaps shorter than this are treated as tracer and scheduling noise.
const MIN_DELAY_US: u64 = 1_000;

/// Input document written by a capture tool.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BehaviourTrace {
    pub format: String,
    pub format_version: u32,
    pub capture: CaptureInfo,
    pub events: Vec<TraceEvent>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CaptureInfo {
    /// Device database entry or other stable model identifier.
    pub target: String,
    /// Vendor firmware version that produced the behaviour.
    pub firmware: Option<String>,
    /// How events were collected, e.g. `i2c-dev-shim` or `devmem-watch`.
    pub method: String,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TraceEvent {
    /// Raw analog sample from an ADC channel.
    Adc {
        t_us: u64,
        device: String,
        channel: String,
        value: i64,
    },
    I2c {
        t_us: u64,
        /// Host adapter number as seen by the capture tool.
        adapter: u32,
        address: u16,
        #[serde(default)]
        write: Vec<u8>,
        /// Bytes the device returned during this run.
        #[serde(default)]
        read: Vec<u8>,
        #[serde(default)]
        clock_hz: Option<u32>,
    },
    Gpio {
        t_us: u64,
        chip: String,
        line: u32,
        op: GpioOp,
        value: bool,
    },
    Pwm {
        t_us: u64,
        device: String,
        channel: String,
        period_ns: u64,
        duty_ns: u64,
    },
    Spi {
        t_us: u64,
        controller: String,
        chip_select: String,
        mode: u8,
        clock_hz: u32,
        tx: Vec<u8>,
        #[serde(default)]
        rx: Vec<u8>,
    },
    /// Memory-mapped register access. Device IR has no MMIO bus, so these are
    /// reported for review only.
    Mmio {
        t_us: u64,
        address: u64,
        width_bits: u8,
        op: MmioOp,
        value: u64,
    },
    /// Operator or capture-tool annotation that starts a new phase.
    Marker { t_us: u64, label: String },
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GpioOp {
    Set,
    Read,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MmioOp {
    Read,
    Write,
}

impl TraceEvent {
    fn t_us(&self) -> u64 {
        match self {
            Self::I2c { t_us, .. }
            | Self::Gpio { t_us, .. }
            | Self::Pwm { t_us, .. }
            | Self::Spi { t_us, .. }
            | Self::Mmio { t_us, .. }
            | Self::Marker { t_us, .. } => *t_us,
            Self::Adc { t_us, .. } => *t_us,
        }
    }
}

/// A reviewable, non-executable behaviour import report.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PartialTraceImport {
    pub format: String,
    pub format_version: u32,
    pub status: ImportStatus,
    pub source: TraceSource,
    pub device: TraceDevice,
    pub completeness: Completeness,
    pub semantic_loss: Vec<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ImportStatus {
    Partial,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TraceSource {
    pub format: String,
    pub locator: String,
    pub target: String,
    #[serde(default)]
    pub firmware: Option<String>,
    pub method: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Completeness {
    /// Always false: one observed run is not a reviewed device program.
    pub executable: bool,
    pub imported: Vec<String>,
    pub required_for_execution: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct TraceDevice {
    /// Candidate bindings, one per distinct observed resource.
    pub bindings: Vec<ObservedBinding>,
    /// Event sequence split at markers. The first phase is labelled `start`.
    pub phases: Vec<TracePhase>,
    /// Register accesses that Device IR cannot express.
    pub unmapped_mmio: Vec<MmioSummary>,
    pub observations: Vec<TraceObservation>,
}

/// Per-event evidence retained alongside candidate executable Device IR steps.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TraceObservation {
    pub t_us: u64,
    pub kind: String,
    pub resource: String,
    pub operation: String,
    pub value: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ObservedBinding {
    pub binding: BusBinding,
    /// Host adapter number for I²C. The operator binds the logical ID to a
    /// physical bus; the number is evidence, not authorization.
    pub observed_adapter: Option<u32>,
    pub event_count: u32,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct TracePhase {
    pub label: String,
    pub start_t_us: u64,
    /// Candidate Device IR steps in observed order.
    pub steps: Vec<Step>,
    /// Bytes the device returned once during capture, keyed by candidate step
    /// variable. These are observations, not assertions or expected values.
    pub observed_reads: BTreeMap<String, Vec<u8>>,
    pub mmio_events: u32,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct MmioSummary {
    pub address: u64,
    pub width_bits: u8,
    pub reads: u32,
    pub writes: u32,
    /// Distinct written values, capped at 16 entries.
    pub written_values: Vec<u64>,
}

#[derive(Debug, Error)]
pub enum TraceImportError {
    #[error("trace input exceeds {MAX_TRACE_BYTES} bytes")]
    TooLarge,
    #[error("trace is not valid JSON for {TRACE_FORMAT} v{TRACE_FORMAT_VERSION}: {0}")]
    Json(String),
    #[error("invalid trace at events[{index}]: {message}")]
    Invalid { index: usize, message: String },
    #[error("invalid trace header: {0}")]
    Header(String),
}

const MAX_MMIO_VALUES: usize = 16;

fn step_into(step: &Step) -> Option<&str> {
    match step {
        Step::Read { into, .. }
        | Step::WriteRead { into, .. }
        | Step::SpiTransfer { into, .. }
        | Step::CanReceive { into, .. }
        | Step::UartRead { into, .. }
        | Step::UartReadFrame { into, .. }
        | Step::GpioRead { into, .. }
        | Step::AdcRead { into, .. }
        | Step::OneWireReadTemperature { into, .. }
        | Step::TypecRead { into, .. } => Some(into),
        _ => None,
    }
}

fn raw_observation(event: &TraceEvent) -> TraceObservation {
    match event {
        TraceEvent::I2c {
            t_us,
            adapter,
            address,
            write,
            read,
            ..
        } => TraceObservation {
            t_us: *t_us,
            kind: "i2c".into(),
            resource: format!("adapter{adapter}:{address:#04x}"),
            operation: "raw_after_lowering_limit".into(),
            value: format!("write={},read={}", hex_bytes(write), hex_bytes(read)),
        },
        TraceEvent::Gpio {
            t_us,
            chip,
            line,
            op,
            value,
        } => TraceObservation {
            t_us: *t_us,
            kind: "gpio".into(),
            resource: format!("{chip}:{line}"),
            operation: format!("{op:?}").to_ascii_lowercase(),
            value: value.to_string(),
        },
        TraceEvent::Pwm {
            t_us,
            device,
            channel,
            period_ns,
            duty_ns,
        } => TraceObservation {
            t_us: *t_us,
            kind: "pwm".into(),
            resource: format!("{device}:{channel}"),
            operation: "set_raw_after_lowering_limit".into(),
            value: format!("period_ns={period_ns},duty_ns={duty_ns}"),
        },
        TraceEvent::Spi {
            t_us,
            controller,
            chip_select,
            mode,
            clock_hz,
            tx,
            rx,
        } => TraceObservation {
            t_us: *t_us,
            kind: "spi".into(),
            resource: format!("{controller}:{chip_select}"),
            operation: format!("raw_after_lowering_limit,mode={mode},clock_hz={clock_hz}"),
            value: format!("tx={},rx={}", hex_bytes(tx), hex_bytes(rx)),
        },
        TraceEvent::Adc {
            t_us,
            device,
            channel,
            value,
        } => TraceObservation {
            t_us: *t_us,
            kind: "adc".into(),
            resource: format!("{device}:{channel}"),
            operation: "raw_after_lowering_limit".into(),
            value: value.to_string(),
        },
        TraceEvent::Mmio {
            t_us,
            address,
            width_bits,
            op,
            value,
        } => TraceObservation {
            t_us: *t_us,
            kind: "mmio".into(),
            resource: format!("{address:#x}/{width_bits}"),
            operation: format!("{op:?}").to_ascii_lowercase(),
            value: format!("{value:#x}"),
        },
        TraceEvent::Marker { t_us, label } => TraceObservation {
            t_us: *t_us,
            kind: "marker".into(),
            resource: String::new(),
            operation: "phase".into(),
            value: label.clone(),
        },
    }
}

fn validate_event(event: &TraceEvent, index: usize) -> Result<(), TraceImportError> {
    match event {
        TraceEvent::Adc {
            device, channel, ..
        } => {
            check_name(device, index, "device")?;
            check_name(channel, index, "channel")?;
        }
        TraceEvent::I2c {
            address,
            write,
            read,
            clock_hz,
            ..
        } => {
            if *address > 0x7f || write.is_empty() && read.is_empty() {
                return Err(invalid(index, "invalid I²C address or empty transfer"));
            }
            if clock_hz.is_some_and(|hz| hz == 0 || hz > 1_000_000) {
                return Err(invalid(index, "I²C clock_hz must be within 1..=1000000"));
            }
        }
        TraceEvent::Gpio { chip, .. } => check_name(chip, index, "chip")?,
        TraceEvent::Pwm {
            device,
            channel,
            period_ns,
            duty_ns,
            ..
        } => {
            check_name(device, index, "device")?;
            check_name(channel, index, "channel")?;
            if *period_ns == 0 || duty_ns > period_ns {
                return Err(invalid(
                    index,
                    "PWM period must be positive and duty must not exceed it",
                ));
            }
        }
        TraceEvent::Spi {
            controller,
            chip_select,
            mode,
            clock_hz,
            tx,
            rx,
            ..
        } => {
            check_name(controller, index, "controller")?;
            check_name(chip_select, index, "chip_select")?;
            if *mode > 3
                || *clock_hz == 0
                || *clock_hz > 50_000_000
                || tx.is_empty() && rx.is_empty()
                || tx.len() > MAX_I2C_TRANSFER_BYTES as usize
                || rx.len() > MAX_I2C_TRANSFER_BYTES as usize
            {
                return Err(invalid(index, "invalid SPI mode, clock, or transfer size"));
            }
        }
        TraceEvent::Mmio { width_bits, .. } if !matches!(width_bits, 8 | 16 | 32 | 64) => {
            return Err(invalid(index, "MMIO width must be 8, 16, 32, or 64 bits"));
        }
        TraceEvent::Marker { label, .. }
            if label.is_empty()
                || label.len() > MAX_LABEL_BYTES
                || !label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') =>
        {
            return Err(invalid(
                index,
                "marker label must be 1-64 ASCII letters, digits, `_` or `-`",
            ));
        }
        _ => {}
    }
    Ok(())
}

impl PartialTraceImport {
    /// Parse a bounded behaviour trace into a reviewable, non-runnable report.
    /// No `DeviceSpec` is produced by this API.
    pub fn parse(input: &[u8], locator: impl Into<String>) -> Result<Self, TraceImportError> {
        if input.len() > MAX_TRACE_BYTES {
            return Err(TraceImportError::TooLarge);
        }
        let trace: BehaviourTrace =
            serde_json::from_slice(input).map_err(|e| TraceImportError::Json(e.to_string()))?;
        Self::from_trace(trace, locator)
    }

    pub fn from_trace(
        trace: BehaviourTrace,
        locator: impl Into<String>,
    ) -> Result<Self, TraceImportError> {
        check_header(&trace)?;
        if trace.events.is_empty() {
            return Err(TraceImportError::Header("trace contains no events".into()));
        }
        if trace.events.len() > MAX_EVENTS {
            return Err(TraceImportError::Header(format!(
                "trace exceeds {MAX_EVENTS} events"
            )));
        }
        let start_t = trace.events[0].t_us();
        let end_t = trace.events.last().expect("nonempty trace").t_us();
        if end_t.saturating_sub(start_t) > MAX_TRACE_DURATION_US {
            return Err(TraceImportError::Header(format!(
                "trace duration exceeds {MAX_TRACE_DURATION_US} microseconds"
            )));
        }

        let mut semantic_loss = vec![
            "A trace records one run. It does not show which writes were required, which values depend on calibration, state, or the environment, or how the vendor code handled errors and retries.".to_owned(),
            "Delays are measured gaps between traced events and include tracer and scheduler overhead; they are upper bounds, not datasheet timing.".to_owned(),
            "Repeated polling and loops are listed as they occurred; they are not folded into bounded repeat steps.".to_owned(),
            "Observed adapter numbers, GPIO chips, and PWM devices describe the capture host. They do not authorize any physical binding on another system.".to_owned(),
        ];
        let mut bindings: BTreeMap<String, ObservedBinding> = BTreeMap::new();
        let mut phases = vec![TracePhase {
            label: "start".into(),
            start_t_us: trace.events[0].t_us(),
            steps: Vec::new(),
            observed_reads: BTreeMap::new(),
            mmio_events: 0,
        }];
        let mut mmio: BTreeMap<(u64, u8), MmioSummary> = BTreeMap::new();
        let mut observations = Vec::new();
        let mut last_t = trace.events[0].t_us();
        let mut read_index = 0u32;
        let mut oversize_i2c = false;
        let mut capped_delay = false;
        let mut step_cap_reached = false;
        let mut variable_cap_reached = false;
        let mut lowering_stopped = false;
        let mut imported_steps = 0usize;
        let mut imported_variables = 0usize;
        let mut phase_count = 1usize;

        for (index, event) in trace.events.iter().enumerate() {
            let t = event.t_us();
            if t < last_t {
                return Err(invalid(index, "timestamps must not decrease"));
            }
            let gap = t - last_t;
            last_t = t;
            if lowering_stopped {
                validate_event(event, index)?;
                observations.push(raw_observation(event));
                continue;
            }
            if let TraceEvent::Marker { label, .. } = event {
                if label.is_empty()
                    || label.len() > MAX_LABEL_BYTES
                    || !label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                {
                    return Err(invalid(
                        index,
                        "marker label must be 1-64 ASCII letters, digits, `_` or `-`",
                    ));
                }
                if phase_count >= MAX_IMPORTED_STEPS {
                    observations.push(raw_observation(event));
                    lowering_stopped = true;
                    step_cap_reached = true;
                    continue;
                }
                phases.push(TracePhase {
                    label: label.clone(),
                    start_t_us: t,
                    steps: Vec::new(),
                    observed_reads: BTreeMap::new(),
                    mmio_events: 0,
                });
                phase_count += 1;
                continue;
            }
            let phase = phases.last_mut().expect("at least one phase");
            let phase_steps_before_event = phase.steps.len();
            let steps_before_event = imported_steps;
            let variables_before_event = imported_variables;
            let maps_to_step =
                !matches!(event, TraceEvent::Marker { .. } | TraceEvent::Mmio { .. });
            if maps_to_step && gap >= MIN_DELAY_US && !phase.steps.is_empty() {
                let mut ms = gap.div_ceil(1_000);
                if ms > u64::from(MAX_TOTAL_DELAY_MS) {
                    ms = u64::from(MAX_TOTAL_DELAY_MS);
                    capped_delay = true;
                }
                phase.steps.push(Step::Delay {
                    milliseconds: ms as u32,
                });
            }
            match event {
                TraceEvent::Adc {
                    device,
                    channel,
                    value,
                    ..
                } => {
                    check_name(device, index, "device")?;
                    check_name(channel, index, "channel")?;
                    read_index += 1;
                    let name = format!("r{read_index}");
                    phase
                        .observed_reads
                        .insert(name.clone(), value.to_le_bytes().to_vec());
                    phase.steps.push(Step::AdcRead {
                        bus: format!("adc-{}-{}", slug(device), slug(channel)),
                        samples: 1,
                        into: name,
                    });
                    record(
                        &mut bindings,
                        &format!("adc-{}-{}", slug(device), slug(channel)),
                        Bus::Adc {
                            device: device.clone(),
                            channel: channel.clone(),
                            max_samples_per_second: 1,
                        },
                        None,
                    );
                    observations.push(TraceObservation {
                        t_us: t,
                        kind: "adc".into(),
                        resource: format!("{device}:{channel}"),
                        operation: "read".into(),
                        value: value.to_string(),
                    });
                }
                TraceEvent::I2c {
                    adapter,
                    address,
                    write,
                    read,
                    clock_hz,
                    ..
                } => {
                    if *address > 0x7f {
                        return Err(invalid(index, "only 7-bit I²C addresses are supported"));
                    }
                    if write.is_empty() && read.is_empty() {
                        return Err(invalid(index, "I²C event has neither write nor read bytes"));
                    }
                    if clock_hz.is_some_and(|hz| hz == 0) {
                        return Err(invalid(
                            index,
                            "I²C clock_hz must be positive when provided",
                        ));
                    }
                    if clock_hz.is_some_and(|hz| hz > 1_000_000) {
                        return Err(invalid(
                            index,
                            "I²C clock_hz exceeds importer ceiling of 1 MHz",
                        ));
                    }
                    observations.push(TraceObservation {
                        t_us: t,
                        kind: "i2c".into(),
                        resource: format!("adapter{adapter}:{address:#04x}"),
                        operation: if write.is_empty() {
                            "read"
                        } else if read.is_empty() {
                            "write"
                        } else {
                            "write_read"
                        }
                        .into(),
                        value: format!("write={},read={}", hex_bytes(write), hex_bytes(read)),
                    });
                    if write.len() > MAX_I2C_TRANSFER_BYTES as usize
                        || read.len() > MAX_I2C_TRANSFER_BYTES as usize
                    {
                        oversize_i2c = true;
                    }
                    let id = format!("i2c{adapter}-{address:02x}");
                    record(
                        &mut bindings,
                        &id,
                        Bus::I2c {
                            address: *address,
                            ten_bit: false,
                        },
                        Some(*adapter),
                    );
                    let mut into = || {
                        read_index += 1;
                        format!("r{read_index}")
                    };
                    match (write.is_empty(), read.is_empty()) {
                        (false, true) if write.len() <= MAX_I2C_TRANSFER_BYTES as usize => {
                            phase.steps.push(Step::Write {
                                bus: id,
                                data: write
                                    .iter()
                                    .copied()
                                    .take(MAX_I2C_TRANSFER_BYTES as usize)
                                    .collect(),
                            })
                        }
                        (true, false) if read.len() <= MAX_I2C_TRANSFER_BYTES as usize => {
                            let name = into();
                            phase.observed_reads.insert(name.clone(), read.clone());
                            phase.steps.push(Step::Read {
                                bus: id,
                                length: read.len().min(MAX_I2C_TRANSFER_BYTES as usize) as u32,
                                into: name,
                            });
                        }
                        (false, false)
                            if write.len() <= MAX_I2C_TRANSFER_BYTES as usize
                                && read.len() <= MAX_I2C_TRANSFER_BYTES as usize =>
                        {
                            let name = into();
                            phase.observed_reads.insert(name.clone(), read.clone());
                            phase.steps.push(Step::WriteRead {
                                bus: id,
                                write: write
                                    .iter()
                                    .copied()
                                    .take(MAX_I2C_TRANSFER_BYTES as usize)
                                    .collect(),
                                read_length: read.len().min(MAX_I2C_TRANSFER_BYTES as usize) as u32,
                                into: name,
                            });
                        }
                        _ => {}
                    }
                }
                TraceEvent::Gpio {
                    chip,
                    line,
                    op,
                    value,
                    ..
                } => {
                    check_name(chip, index, "chip")?;
                    let id = format!("gpio-{}-{line}", slug(chip));
                    record(
                        &mut bindings,
                        &id,
                        Bus::Gpio {
                            chip: chip.clone(),
                            line: *line,
                        },
                        None,
                    );
                    observations.push(TraceObservation {
                        t_us: t,
                        kind: "gpio".into(),
                        resource: format!("{chip}:{line}"),
                        operation: format!("{op:?}").to_ascii_lowercase(),
                        value: value.to_string(),
                    });
                    match op {
                        GpioOp::Set => phase.steps.push(Step::GpioSet {
                            bus: id,
                            value: *value,
                        }),
                        GpioOp::Read => {
                            read_index += 1;
                            let name = format!("r{read_index}");
                            phase
                                .observed_reads
                                .insert(name.clone(), vec![u8::from(*value)]);
                            phase.steps.push(Step::GpioRead {
                                bus: id,
                                into: name,
                            });
                        }
                    }
                }
                TraceEvent::Pwm {
                    device,
                    channel,
                    period_ns,
                    duty_ns,
                    ..
                } => {
                    check_name(device, index, "device")?;
                    check_name(channel, index, "channel")?;
                    if *period_ns == 0 || duty_ns > period_ns {
                        return Err(invalid(
                            index,
                            "PWM period must be positive and duty must not exceed it",
                        ));
                    }
                    let frequency_hz = (1_000_000_000 / period_ns).max(1);
                    let frequency_hz = u32::try_from(frequency_hz)
                        .map_err(|_| invalid(index, "PWM frequency exceeds u32"))?;
                    let duty_permille = ((u128::from(*duty_ns) * 1000 + u128::from(*period_ns) / 2)
                        / u128::from(*period_ns)) as u16;
                    let id = format!("pwm-{}-{}", slug(device), slug(channel));
                    observations.push(TraceObservation {
                        t_us: t,
                        kind: "pwm".into(),
                        resource: format!("{device}:{channel}"),
                        operation: "set".into(),
                        value: format!("period_ns={period_ns},duty_ns={duty_ns}"),
                    });
                    let entry = record(
                        &mut bindings,
                        &id,
                        Bus::Pwm {
                            device: device.clone(),
                            channel: channel.clone(),
                            max_hz: frequency_hz,
                        },
                        None,
                    );
                    if let Bus::Pwm { max_hz, .. } = &mut entry.binding.bus {
                        *max_hz = (*max_hz).max(frequency_hz);
                    }
                    phase.steps.push(Step::PwmSet {
                        bus: id,
                        frequency_hz,
                        duty_permille,
                    });
                }
                TraceEvent::Spi {
                    controller,
                    chip_select,
                    mode,
                    clock_hz,
                    tx,
                    rx,
                    ..
                } => {
                    check_name(controller, index, "controller")?;
                    check_name(chip_select, index, "chip_select")?;
                    if *mode > 3
                        || *clock_hz == 0
                        || *clock_hz > 50_000_000
                        || tx.is_empty() && rx.is_empty()
                        || tx.len() > MAX_I2C_TRANSFER_BYTES as usize
                        || rx.len() > MAX_I2C_TRANSFER_BYTES as usize
                    {
                        return Err(invalid(
                            index,
                            "SPI mode must be 0..=3, clock must be 1..=50 MHz, and transfers must be nonempty and within the 32-byte Device IR ceiling",
                        ));
                    }
                    let id = format!("spi-{}-{}", slug(controller), slug(chip_select));
                    record(
                        &mut bindings,
                        &id,
                        Bus::Spi {
                            chip_select: chip_select.clone(),
                            mode: *mode,
                            max_hz: *clock_hz,
                        },
                        None,
                    );
                    if rx.is_empty() {
                        phase.steps.push(Step::Write {
                            bus: id.clone(),
                            data: tx.clone(),
                        });
                    } else {
                        let name = format!("r{}", read_index + 1);
                        read_index += 1;
                        phase.observed_reads.insert(name.clone(), rx.clone());
                        phase.steps.push(Step::SpiTransfer {
                            bus: id.clone(),
                            tx: tx.clone(),
                            rx_length: rx.len() as u32,
                            into: name,
                        });
                    }
                    observations.push(TraceObservation {
                        t_us: t,
                        kind: "spi".into(),
                        resource: format!("{controller}:{chip_select}"),
                        operation: format!("mode={mode},clock_hz={clock_hz}"),
                        value: format!("tx={},rx={}", hex_bytes(tx), hex_bytes(rx)),
                    });
                }
                TraceEvent::Mmio {
                    address,
                    width_bits,
                    op,
                    value,
                    ..
                } => {
                    if !matches!(width_bits, 8 | 16 | 32 | 64) {
                        return Err(invalid(index, "MMIO width must be 8, 16, 32, or 64 bits"));
                    }
                    phase.mmio_events += 1;
                    let _raw_value = *value;
                    observations.push(TraceObservation {
                        t_us: t,
                        kind: "mmio".into(),
                        resource: format!("{address:#x}/{width_bits}"),
                        operation: format!("{op:?}").to_ascii_lowercase(),
                        value: format!("{value:#x}"),
                    });
                    let summary = mmio.entry((*address, *width_bits)).or_insert(MmioSummary {
                        address: *address,
                        width_bits: *width_bits,
                        reads: 0,
                        writes: 0,
                        written_values: Vec::new(),
                    });
                    match op {
                        MmioOp::Read => summary.reads += 1,
                        MmioOp::Write => {
                            summary.writes += 1;
                            if !summary.written_values.contains(value)
                                && summary.written_values.len() < MAX_MMIO_VALUES
                            {
                                summary.written_values.push(*value);
                            }
                        }
                    }
                }
                TraceEvent::Marker { .. } => {
                    unreachable!("markers are handled before borrowing the active phase")
                }
            }
            if !lowering_stopped && phase.steps.len() > phase_steps_before_event {
                let added_steps = phase.steps.len() - phase_steps_before_event;
                let added_variables = phase.steps[phase_steps_before_event..]
                    .iter()
                    .filter(|step| step_into(step).is_some())
                    .count();
                imported_steps += added_steps;
                imported_variables += added_variables;
                if imported_steps > MAX_IMPORTED_STEPS {
                    phase.steps.truncate(phase_steps_before_event);
                    phase.observed_reads.retain(|name, _| {
                        phase
                            .steps
                            .iter()
                            .any(|step| step_into(step) == Some(name.as_str()))
                    });
                    imported_steps = steps_before_event;
                    imported_variables = variables_before_event;
                    step_cap_reached = true;
                    lowering_stopped = true;
                } else if imported_variables > MAX_IMPORTED_READS {
                    phase.steps.truncate(phase_steps_before_event);
                    phase.observed_reads.retain(|name, _| {
                        phase
                            .steps
                            .iter()
                            .any(|step| step_into(step) == Some(name.as_str()))
                    });
                    imported_steps = steps_before_event;
                    imported_variables = variables_before_event;
                    variable_cap_reached = true;
                    lowering_stopped = true;
                }
            }
        }

        if !mmio.is_empty() {
            semantic_loss.push("Memory-mapped register accesses have no Device IR bus. They are preserved in `observations`, summarised in `unmapped_mmio`, and need a reviewed SoC driver or new bus kind before they can run.".into());
        }
        if oversize_i2c {
            semantic_loss.push(format!("Some I²C transfers exceed the {MAX_I2C_TRANSFER_BYTES}-byte Device IR ceiling and must be split or handled by a reviewed driver."));
        }
        if capped_delay {
            semantic_loss.push(format!("Some gaps exceeded {MAX_TOTAL_DELAY_MS} ms and were capped; long idle periods are probably not required delays."));
        }
        if step_cap_reached || variable_cap_reached {
            semantic_loss.push("Candidate lowering stopped at a resource ceiling; every remaining input event is preserved only as raw observation data.".into());
        }
        if step_cap_reached {
            semantic_loss.push(format!("Candidate lowering stopped at the Device IR ceiling of {MAX_IMPORTED_STEPS} steps."));
        }
        if variable_cap_reached {
            semantic_loss.push(format!("Candidate lowering stopped at the Device IR ceiling of {MAX_IMPORTED_READS} read variables."));
        }

        let capture = trace.capture;
        Ok(Self {
            format: PARTIAL_IMPORT_FORMAT.into(),
            format_version: TRACE_IMPORT_VERSION,
            status: ImportStatus::Partial,
            source: TraceSource {
                format: TRACE_FORMAT.into(),
                locator: locator.into(),
                target: capture.target,
                firmware: capture.firmware,
                method: capture.method,
            },
            device: TraceDevice {
                bindings: bindings.into_values().collect(),
                phases,
                unmapped_mmio: mmio.into_values().collect(),
                observations,
            },
            completeness: Completeness {
                executable: false,
                imported: vec![
                    "distinct I²C addresses, GPIO lines, PWM channels, ADC channels, and SPI chip selects touched by the vendor program".into(),
                    "observed I²C, GPIO, PWM, ADC, and SPI operations lowered to candidate steps in order, split at markers".into(),
                    "measured gaps between events as candidate delays".into(),
                    "bytes returned by the device during the captured run".into(),
                    "per-event raw trace evidence, including MMIO events".into(),
                    "memory-mapped register access summary".into(),
                ],
                required_for_execution: vec![
                    "review of which observed steps are required, and which values are calibration, state, or environment dependent".into(),
                    "device datasheet or repeated captures confirming timing, ordering, and read validation".into(),
                    "assertions on read values, error handling, retries, and safe failure behaviour".into(),
                    "operator-approved physical bus bindings and limits on the deployment host".into(),
                    "a reviewed driver or bus kind for any required memory-mapped register access".into(),
                    "an approved output and control schema with provenance".into(),
                ],
            },
            semantic_loss,
        })
    }
}

fn check_header(trace: &BehaviourTrace) -> Result<(), TraceImportError> {
    if trace.format != TRACE_FORMAT {
        return Err(TraceImportError::Header(format!(
            "format must be {TRACE_FORMAT:?}"
        )));
    }
    if trace.format_version != TRACE_FORMAT_VERSION {
        return Err(TraceImportError::Header(format!(
            "unsupported format_version {}",
            trace.format_version
        )));
    }
    let c = &trace.capture;
    for (name, value) in [("target", &c.target), ("method", &c.method)] {
        if value.trim().is_empty() || value.len() > MAX_TEXT_BYTES {
            return Err(TraceImportError::Header(format!(
                "capture.{name} must be 1-{MAX_TEXT_BYTES} bytes"
            )));
        }
    }
    for (name, value) in [("firmware", &c.firmware), ("note", &c.note)] {
        if value.as_ref().is_some_and(|v| v.len() > MAX_TEXT_BYTES) {
            return Err(TraceImportError::Header(format!(
                "capture.{name} exceeds {MAX_TEXT_BYTES} bytes"
            )));
        }
    }
    Ok(())
}

fn record<'a>(
    bindings: &'a mut BTreeMap<String, ObservedBinding>,
    id: &str,
    bus: Bus,
    adapter: Option<u32>,
) -> &'a mut ObservedBinding {
    let entry = bindings
        .entry(id.to_owned())
        .or_insert_with(|| ObservedBinding {
            binding: BusBinding {
                id: id.to_owned(),
                bus,
            },
            observed_adapter: adapter,
            event_count: 0,
        });
    entry.event_count = entry.event_count.saturating_add(1);
    entry
}

fn check_name(value: &str, index: usize, field: &str) -> Result<(), TraceImportError> {
    if value.is_empty()
        || value.len() > MAX_NAME_BYTES
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
    {
        return Err(invalid(
            index,
            format!("{field} must be 1-{MAX_NAME_BYTES} ASCII letters, digits, `_`, `-` or `.`"),
        ));
    }
    Ok(())
}

/// Binding IDs must be Device IR identifiers; `.` is not allowed there.
fn slug(value: &str) -> String {
    value.replace('.', "_")
}

fn invalid(index: usize, message: impl Into<String>) -> TraceImportError {
    TraceImportError::Invalid {
        index,
        message: message.into(),
    }
}

fn hex_bytes(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
