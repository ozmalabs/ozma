// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use crate::*;
use std::collections::BTreeMap;
use std::fmt;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Integer(i64),
    Boolean(bool),
    Bytes(Vec<u8>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum BusAction {
    Write(Vec<u8>),
    Read {
        length: u32,
    },
    WriteRead {
        write: Vec<u8>,
        read_length: u32,
    },
    SpiTransfer {
        tx: Vec<u8>,
        rx_length: u32,
    },
    CanSend {
        id: u32,
        data: Vec<u8>,
        fd: bool,
        brs: bool,
    },
    CanReceive {
        filter: CanFilter,
        length: u32,
        timeout_ms: u32,
        fd: bool,
    },
    UartWrite(Vec<u8>),
    UartRead {
        length: u32,
        timeout_ms: u32,
    },
    UartReadFrame {
        sync_prefix: Vec<u8>,
        frame_length: u32,
        max_scan_bytes: u32,
        timeout_ms: u32,
    },
    GpioSet(bool),
    GpioPulse {
        value: bool,
        duration_ms: u32,
    },
    GpioRead,
    AdcRead {
        samples: u16,
    },
    PwmSet {
        frequency_hz: u32,
        duty_permille: u16,
    },
    OneWireReadTemperature {
        rom_id: String,
    },
    TypecRead {
        field: TypecField,
    },
}

/// Hardware boundary for the interpreter. Implementations must apply the
/// platform's configured allowlists and timeouts before touching a device.
pub trait DeviceIo {
    fn perform(&mut self, binding: &BusBinding, action: BusAction)
    -> Result<Option<Value>, String>;
    fn delay_ms(&mut self, milliseconds: u32) -> Result<(), String>;
}

#[derive(Clone, Debug, PartialEq)]
pub struct ExecutionResult {
    pub values: BTreeMap<String, Value>,
}

/// Stateful program instance. Values written during initialization remain
/// available to later samples and controls, which supports devices that load
/// calibration coefficients once and reuse them for each measurement.
pub struct DeviceInstance {
    spec: DeviceSpec,
    vars: BTreeMap<String, Value>,
    values: BTreeMap<String, Value>,
    initialized: bool,
}

impl DeviceInstance {
    pub fn new(spec: &DeviceSpec) -> Result<Self, ExecutionError> {
        validate(spec, ValidationLimits::default()).map_err(|diagnostics| ExecutionError {
            path: "spec".into(),
            message: diagnostics
                .into_iter()
                .map(|d| format!("{}: {}", d.path, d.message))
                .collect::<Vec<_>>()
                .join("; "),
        })?;
        Ok(Self {
            spec: spec.clone(),
            vars: BTreeMap::new(),
            values: BTreeMap::new(),
            initialized: false,
        })
    }

    pub fn initialize(
        &mut self,
        io: &mut impl DeviceIo,
    ) -> Result<ExecutionResult, ExecutionError> {
        if self.initialized {
            return Err(ExecutionError {
                path: "program.init".into(),
                message: "device instance is already initialized".into(),
            });
        }
        run_steps(
            &self.spec,
            &self.spec.program.init,
            "program.init",
            io,
            &mut self.vars,
            &mut self.values,
        )?;
        self.initialized = true;
        Ok(ExecutionResult {
            values: self.values.clone(),
        })
    }

    pub fn sample(&mut self, io: &mut impl DeviceIo) -> Result<ExecutionResult, ExecutionError> {
        self.ensure_initialized()?;
        run_steps(
            &self.spec,
            &self.spec.program.sample,
            "program.sample",
            io,
            &mut self.vars,
            &mut self.values,
        )?;
        Ok(ExecutionResult {
            values: self.values.clone(),
        })
    }

    pub fn control(
        &mut self,
        name: &str,
        io: &mut impl DeviceIo,
    ) -> Result<ExecutionResult, ExecutionError> {
        self.control_with_params(name, &BTreeMap::new(), io)
    }

    pub fn control_with_params(
        &mut self,
        name: &str,
        params: &BTreeMap<String, Value>,
        io: &mut impl DeviceIo,
    ) -> Result<ExecutionResult, ExecutionError> {
        self.ensure_initialized()?;
        let control = self
            .spec
            .program
            .controls
            .get(name)
            .ok_or_else(|| ExecutionError {
                path: format!("program.controls.{name}"),
                message: "unknown control".into(),
            })?;
        let mut control_vars = self.vars.clone();
        for (parameter, declaration) in control.parameters() {
            let owned_default = declaration.default.as_ref().map(parameter_value_ref);
            let value = if declaration.required {
                params.get(parameter)
            } else {
                params.get(parameter).or(owned_default.as_ref())
            };
            let Some(value) = value else {
                if declaration.required {
                    return Err(ExecutionError {
                        path: format!("program.controls.{name}.parameters.{parameter}"),
                        message: "required parameter is missing".into(),
                    });
                }
                continue;
            };
            validate_parameter(parameter, declaration, value).map_err(|message| {
                ExecutionError {
                    path: format!("program.controls.{name}.parameters.{parameter}"),
                    message,
                }
            })?;
            control_vars.insert(parameter.clone(), value.clone());
        }
        for parameter in params.keys() {
            if !control.parameters().contains_key(parameter) {
                return Err(ExecutionError {
                    path: format!("program.controls.{name}.parameters.{parameter}"),
                    message: "unknown parameter".into(),
                });
            }
        }
        run_steps(
            &self.spec,
            control.steps(),
            &format!("program.controls.{name}"),
            io,
            &mut control_vars,
            &mut self.values,
        )?;
        // A successful typed control may configure state that the sample
        // program needs later (for example a shunt value used to scale a
        // current reading). Persist only the declared parameters, and only
        // after all control I/O and assertions have succeeded.
        for parameter in control.parameters().keys() {
            if let Some(value) = control_vars.get(parameter) {
                self.vars.insert(parameter.clone(), value.clone());
            }
        }
        Ok(ExecutionResult {
            values: self.values.clone(),
        })
    }

    pub fn values(&self) -> &BTreeMap<String, Value> {
        &self.values
    }

    fn ensure_initialized(&self) -> Result<(), ExecutionError> {
        if self.initialized {
            Ok(())
        } else {
            Err(ExecutionError {
                path: "program".into(),
                message: "initialize the device instance before sampling or control".into(),
            })
        }
    }
}

fn parameter_value_ref(value: &crate::ParameterValue) -> Value {
    match value {
        crate::ParameterValue::Integer(v) => Value::Integer(*v),
        crate::ParameterValue::Boolean(v) => Value::Boolean(*v),
        crate::ParameterValue::Bytes(v) => Value::Bytes(v.clone()),
    }
}

fn validate_parameter(
    name: &str,
    declaration: &crate::ControlParameter,
    value: &Value,
) -> Result<(), String> {
    let type_ok = matches!(
        (&declaration.ty, value),
        (crate::ParameterType::Integer, Value::Integer(_))
            | (crate::ParameterType::Boolean, Value::Boolean(_))
            | (crate::ParameterType::Bytes, Value::Bytes(_))
    );
    if !type_ok {
        return Err(format!("parameter `{name}` has the wrong type"));
    }
    if let Value::Integer(v) = value {
        if declaration.min.is_some_and(|min| *v < min)
            || declaration.max.is_some_and(|max| *v > max)
        {
            return Err(format!("parameter `{name}` is outside its declared range"));
        }
    }
    if let Value::Bytes(bytes) = value {
        if declaration
            .max_bytes
            .is_some_and(|max| bytes.len() > max as usize)
        {
            return Err(format!(
                "parameter `{name}` exceeds its declared byte length"
            ));
        }
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecutionError {
    pub path: String,
    pub message: String,
}

impl fmt::Display for ExecutionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path, self.message)
    }
}
impl std::error::Error for ExecutionError {}

pub fn execute_init(
    spec: &DeviceSpec,
    io: &mut impl DeviceIo,
) -> Result<ExecutionResult, ExecutionError> {
    execute_steps(spec, &spec.program.init, "program.init", io)
}

pub fn execute_sample(
    spec: &DeviceSpec,
    io: &mut impl DeviceIo,
) -> Result<ExecutionResult, ExecutionError> {
    execute_steps(spec, &spec.program.sample, "program.sample", io)
}

pub fn execute_control(
    spec: &DeviceSpec,
    name: &str,
    io: &mut impl DeviceIo,
) -> Result<ExecutionResult, ExecutionError> {
    let control = spec
        .program
        .controls
        .get(name)
        .ok_or_else(|| ExecutionError {
            path: format!("program.controls.{name}"),
            message: "unknown control".into(),
        })?;
    execute_steps(
        spec,
        control.steps(),
        &format!("program.controls.{name}"),
        io,
    )
}

fn execute_steps(
    spec: &DeviceSpec,
    steps: &[Step],
    path: &str,
    io: &mut impl DeviceIo,
) -> Result<ExecutionResult, ExecutionError> {
    let mut vars = BTreeMap::new();
    let mut values = BTreeMap::new();
    run_steps(spec, steps, path, io, &mut vars, &mut values)?;
    Ok(ExecutionResult { values })
}

fn run_steps(
    spec: &DeviceSpec,
    steps: &[Step],
    path: &str,
    io: &mut impl DeviceIo,
    vars: &mut BTreeMap<String, Value>,
    values: &mut BTreeMap<String, Value>,
) -> Result<(), ExecutionError> {
    let mut runtime = Runtime {
        spec,
        io,
        vars,
        values,
    };
    runtime.run(steps, path)
}

struct Runtime<'a, I> {
    spec: &'a DeviceSpec,
    io: &'a mut I,
    vars: &'a mut BTreeMap<String, Value>,
    values: &'a mut BTreeMap<String, Value>,
}

impl<I: DeviceIo> Runtime<'_, I> {
    fn run(&mut self, steps: &[Step], path: &str) -> Result<(), ExecutionError> {
        for (index, step) in steps.iter().enumerate() {
            let p = format!("{path}[{index}]");
            let io_err = |message: String| ExecutionError {
                path: p.clone(),
                message,
            };
            match step {
                Step::Write { bus, data } => {
                    self.perform(bus, BusAction::Write(data.clone()), &p)?;
                }
                Step::WriteExpr {
                    bus,
                    data,
                    max_length,
                } => {
                    let bytes = bytes(self.eval(data, &p)?).map_err(io_err)?;
                    if bytes.len() > *max_length as usize {
                        return Err(ExecutionError {
                            path: p,
                            message: format!(
                                "dynamic write payload exceeds declared maximum {max_length} bytes"
                            ),
                        });
                    }
                    self.perform(bus, BusAction::Write(bytes), &p)?;
                }
                Step::SpiWriteExpr {
                    bus,
                    data,
                    max_length,
                } => {
                    let tx = bytes(self.eval(data, &p)?).map_err(io_err)?;
                    if tx.is_empty() || tx.len() > *max_length as usize {
                        return Err(ExecutionError {
                            path: p,
                            message: format!(
                                "dynamic SPI payload length must be in 1..={max_length} bytes"
                            ),
                        });
                    }
                    self.perform(bus, BusAction::SpiTransfer { tx, rx_length: 0 }, &p)?;
                }
                Step::Read { bus, length, into } => {
                    self.capture(bus, BusAction::Read { length: *length }, into, &p)?
                }
                Step::WriteRead {
                    bus,
                    write,
                    read_length,
                    into,
                } => self.capture(
                    bus,
                    BusAction::WriteRead {
                        write: write.clone(),
                        read_length: *read_length,
                    },
                    into,
                    &p,
                )?,
                Step::SpiTransfer {
                    bus,
                    tx,
                    rx_length,
                    into,
                } => self.capture(
                    bus,
                    BusAction::SpiTransfer {
                        tx: tx.clone(),
                        rx_length: *rx_length,
                    },
                    into,
                    &p,
                )?,
                Step::CanSend {
                    bus,
                    id,
                    data,
                    fd,
                    brs,
                } => {
                    self.perform(
                        bus,
                        BusAction::CanSend {
                            id: *id,
                            data: data.clone(),
                            fd: *fd,
                            brs: *brs,
                        },
                        &p,
                    )?;
                }
                Step::CanReceive {
                    bus,
                    filter,
                    length,
                    timeout_ms,
                    into,
                    fd,
                } => self.capture(
                    bus,
                    BusAction::CanReceive {
                        filter: filter.clone(),
                        length: *length,
                        timeout_ms: *timeout_ms,
                        fd: *fd,
                    },
                    into,
                    &p,
                )?,
                Step::UartWrite { bus, data } => {
                    self.perform(bus, BusAction::UartWrite(data.clone()), &p)?;
                }
                Step::UartRead {
                    bus,
                    length,
                    timeout_ms,
                    into,
                } => self.capture(
                    bus,
                    BusAction::UartRead {
                        length: *length,
                        timeout_ms: *timeout_ms,
                    },
                    into,
                    &p,
                )?,
                Step::UartReadFrame {
                    bus,
                    sync_prefix,
                    frame_length,
                    max_scan_bytes,
                    timeout_ms,
                    into,
                } => self.capture(
                    bus,
                    BusAction::UartReadFrame {
                        sync_prefix: sync_prefix.clone(),
                        frame_length: *frame_length,
                        max_scan_bytes: *max_scan_bytes,
                        timeout_ms: *timeout_ms,
                    },
                    into,
                    &p,
                )?,
                Step::GpioSet { bus, value } => {
                    self.perform(bus, BusAction::GpioSet(*value), &p)?;
                }
                Step::GpioPulse {
                    bus,
                    value,
                    duration_ms,
                } => {
                    self.perform(
                        bus,
                        BusAction::GpioPulse {
                            value: *value,
                            duration_ms: *duration_ms,
                        },
                        &p,
                    )?;
                }
                Step::GpioRead { bus, into } => self.capture(bus, BusAction::GpioRead, into, &p)?,
                Step::AdcRead { bus, samples, into } => {
                    self.capture(bus, BusAction::AdcRead { samples: *samples }, into, &p)?
                }
                Step::PwmSet {
                    bus,
                    frequency_hz,
                    duty_permille,
                } => {
                    self.perform(
                        bus,
                        BusAction::PwmSet {
                            frequency_hz: *frequency_hz,
                            duty_permille: *duty_permille,
                        },
                        &p,
                    )?;
                }
                Step::OneWireReadTemperature { bus, rom_id, into } => self.capture(
                    bus,
                    BusAction::OneWireReadTemperature {
                        rom_id: rom_id.clone(),
                    },
                    into,
                    &p,
                )?,
                Step::TypecRead { bus, field, into } => self.capture(
                    bus,
                    BusAction::TypecRead { field: *field },
                    into,
                    &p,
                )?,
                Step::Delay { milliseconds } => self.io.delay_ms(*milliseconds).map_err(io_err)?,
                Step::Let { name, value } => {
                    self.vars.insert(name.clone(), self.eval(value, &p)?);
                }
                Step::Assert { condition, code } => {
                    if !truthy(self.eval(condition, &p)?).map_err(io_err)? {
                        return Err(ExecutionError {
                            path: p,
                            message: format!("assertion failed: {code}"),
                        });
                    }
                }
                Step::Emit { output, value } => {
                    self.values.insert(output.clone(), self.eval(value, &p)?);
                }
                Step::Repeat { count, steps } => {
                    for n in 0..*count {
                        self.run(steps, &format!("{p}.steps[{n}]"))?;
                    }
                }
            }
        }
        Ok(())
    }

    fn perform(
        &mut self,
        bus: &str,
        action: BusAction,
        path: &str,
    ) -> Result<Option<Value>, ExecutionError> {
        let binding = self
            .spec
            .buses
            .iter()
            .find(|b| b.id == bus)
            .ok_or_else(|| ExecutionError {
                path: path.into(),
                message: format!("unknown bus `{bus}`"),
            })?;
        self.io
            .perform(binding, action)
            .map_err(|message| ExecutionError {
                path: path.into(),
                message,
            })
    }

    fn capture(
        &mut self,
        bus: &str,
        action: BusAction,
        name: &str,
        path: &str,
    ) -> Result<(), ExecutionError> {
        let value = self
            .perform(bus, action, path)?
            .ok_or_else(|| ExecutionError {
                path: path.into(),
                message: "bus operation returned no value".into(),
            })?;
        self.vars.insert(name.into(), value);
        Ok(())
    }

    fn eval(&self, expr: &Expr, path: &str) -> Result<Value, ExecutionError> {
        let err = |message: String| ExecutionError {
            path: path.into(),
            message,
        };
        match expr {
            Expr::Const { value } => Ok(Value::Integer(*value)),
            Expr::Bool { value } => Ok(Value::Boolean(*value)),
            Expr::Var { name } => self
                .vars
                .get(name)
                .cloned()
                .ok_or_else(|| err(format!("undefined variable `{name}`"))),
            Expr::BytesConcat { values } => {
                let mut result = Vec::new();
                for value in values {
                    result.extend(bytes(self.eval(value, path)?).map_err(&err)?);
                }
                Ok(Value::Bytes(result))
            }
            Expr::IntegerToBytes {
                value,
                width,
                endian,
                signed,
            } => {
                let integer = integer(self.eval(value, path)?).map_err(&err)?;
                let width = usize::from(*width);
                if width == 0 || width > 8 {
                    return Err(err("integer byte width must be 1..=8".into()));
                }
                let bits = width * 8;
                let raw = if *signed {
                    let min = if bits == 64 {
                        i64::MIN
                    } else {
                        -(1i64 << (bits - 1))
                    };
                    let max = if bits == 64 {
                        i64::MAX
                    } else {
                        (1i64 << (bits - 1)) - 1
                    };
                    if integer < min || integer > max {
                        return Err(err(
                            "signed integer does not fit requested byte width".into()
                        ));
                    }
                    integer as u64
                } else {
                    if integer < 0 || (bits < 64 && integer as u64 > (1u64 << bits) - 1) {
                        return Err(err(
                            "unsigned integer does not fit requested byte width".into()
                        ));
                    }
                    integer as u64
                };
                let mut out = vec![0u8; width];
                for (index, byte) in out.iter_mut().enumerate() {
                    let shift = match endian {
                        Endian::Big => 8 * (width - index - 1),
                        Endian::Little => 8 * index,
                    };
                    *byte = (raw >> shift) as u8;
                }
                Ok(Value::Bytes(out))
            }
            Expr::Slice {
                value,
                offset,
                width,
                signed,
            } => {
                let raw = integer(self.eval(value, path)?).map_err(err)? as u64;
                let mask = if *width == 64 {
                    u64::MAX
                } else {
                    (1_u64 << width) - 1
                };
                let part = (raw >> offset) & mask;
                Ok(Value::Integer(
                    if *signed && part & (1_u64 << (width - 1)) != 0 {
                        (part | !mask) as i64
                    } else {
                        part as i64
                    },
                ))
            }
            Expr::BytesInt {
                value,
                offset,
                width,
                endian,
                signed,
            } => {
                let bytes = bytes(self.eval(value, path)?).map_err(err)?;
                let start = *offset as usize;
                let end = start.saturating_add(usize::from(*width));
                let chunk = bytes
                    .get(start..end)
                    .ok_or_else(|| err("byte integer range is outside input".into()))?;
                let mut raw = 0_u64;
                match endian {
                    Endian::Big => {
                        for b in chunk {
                            raw = (raw << 8) | u64::from(*b);
                        }
                    }
                    Endian::Little => {
                        for (i, b) in chunk.iter().enumerate() {
                            raw |= u64::from(*b) << (8 * i);
                        }
                    }
                }
                let bits = u32::from(*width) * 8;
                let val = if *signed && bits < 64 && raw & (1_u64 << (bits - 1)) != 0 {
                    (raw | (!0_u64 << bits)) as i64
                } else {
                    raw as i64
                };
                Ok(Value::Integer(val))
            }
            Expr::BytesSlice {
                value,
                offset,
                length,
            } => {
                let bytes = bytes(self.eval(value, path)?).map_err(err)?;
                let start = *offset as usize;
                let end = start.saturating_add(*length as usize);
                Ok(Value::Bytes(
                    bytes
                        .get(start..end)
                        .ok_or_else(|| err("byte slice range is outside input".into()))?
                        .to_vec(),
                ))
            }
            Expr::BytesEncodeSymbols {
                value,
                group_size,
                byte_order,
                bit_order,
                zero_symbol,
                one_symbol,
                suffix_byte,
                suffix_length,
                max_input_bytes,
            } => {
                let input = bytes(self.eval(value, path)?).map_err(err)?;
                let group_size = usize::from(*group_size);
                if input.len() > *max_input_bytes as usize {
                    return Err(err(format!(
                        "symbol encoder input exceeds declared maximum {max_input_bytes} bytes"
                    )));
                }
                if group_size == 0 || input.len() % group_size != 0 {
                    return Err(err(format!(
                        "symbol encoder input must contain complete groups of {group_size} bytes"
                    )));
                }
                let indexes: std::collections::BTreeSet<u8> = byte_order.iter().copied().collect();
                if byte_order.len() != group_size
                    || indexes.len() != group_size
                    || byte_order
                        .iter()
                        .any(|index| usize::from(*index) >= group_size)
                {
                    return Err(err("symbol encoder byte order is invalid".into()));
                }
                let symbol_count = input
                    .len()
                    .checked_mul(8)
                    .and_then(|count| count.checked_add(*suffix_length as usize))
                    .ok_or_else(|| err("symbol encoder output length overflow".into()))?;
                let mut output = Vec::with_capacity(symbol_count);
                for group in input.chunks_exact(group_size) {
                    for source_index in byte_order {
                        let byte = group[usize::from(*source_index)];
                        for bit_index in 0..8 {
                            let shift = match bit_order {
                                BitOrder::MsbFirst => 7 - bit_index,
                                BitOrder::LsbFirst => bit_index,
                            };
                            output.push(if byte & (1 << shift) != 0 {
                                *one_symbol
                            } else {
                                *zero_symbol
                            });
                        }
                    }
                }
                output.resize(symbol_count, *suffix_byte);
                Ok(Value::Bytes(output))
            }
            Expr::Unary { op, value } => match (op, self.eval(value, path)?) {
                (UnaryOp::Not, Value::Boolean(b)) => Ok(Value::Boolean(!b)),
                (UnaryOp::Negate, Value::Integer(n)) => n
                    .checked_neg()
                    .map(Value::Integer)
                    .ok_or_else(|| err("integer negation overflow".into())),
                _ => Err(err("unary operation received an incompatible value".into())),
            },
            Expr::Binary { op, left, right } => {
                eval_binary(*op, self.eval(left, path)?, self.eval(right, path)?).map_err(err)
            }
            Expr::Select { condition, yes, no } => {
                if truthy(self.eval(condition, path)?).map_err(err)? {
                    self.eval(yes, path)
                } else {
                    self.eval(no, path)
                }
            }
            Expr::Crc { algorithm, value } => {
                let input = bytes(self.eval(value, path)?).map_err(err)?;
                Ok(Value::Integer(crc(*algorithm, &input) as i64))
            }
        }
    }
}

fn integer(value: Value) -> Result<i64, String> {
    if let Value::Integer(v) = value {
        Ok(v)
    } else {
        Err("expected integer".into())
    }
}
fn bytes(value: Value) -> Result<Vec<u8>, String> {
    if let Value::Bytes(v) = value {
        Ok(v)
    } else {
        Err("expected bytes".into())
    }
}
fn truthy(value: Value) -> Result<bool, String> {
    match value {
        Value::Boolean(v) => Ok(v),
        Value::Integer(v) => Ok(v != 0),
        _ => Err("expected boolean or integer condition".into()),
    }
}

fn eval_binary(op: BinaryOp, left: Value, right: Value) -> Result<Value, String> {
    use BinaryOp::*;
    if matches!(op, Equal | NotEqual) {
        let equal = left == right;
        return Ok(Value::Boolean(if op == Equal { equal } else { !equal }));
    }
    let (a, b) = (integer(left)?, integer(right)?);
    let n = match op {
        Add => a.checked_add(b),
        Subtract => a.checked_sub(b),
        Multiply => a.checked_mul(b),
        Divide => {
            if b == 0 {
                None
            } else {
                a.checked_div(b)
            }
        }
        Modulo => {
            if b == 0 {
                None
            } else {
                a.checked_rem(b)
            }
        }
        And => Some(a & b),
        Or => Some(a | b),
        Xor => Some(a ^ b),
        ShiftLeft => u32::try_from(b)
            .ok()
            .filter(|v| *v < 64)
            .and_then(|v| a.checked_shl(v)),
        ShiftRight => u32::try_from(b).ok().filter(|v| *v < 64).map(|v| a >> v),
        Less => return Ok(Value::Boolean(a < b)),
        LessEqual => return Ok(Value::Boolean(a <= b)),
        Greater => return Ok(Value::Boolean(a > b)),
        GreaterEqual => return Ok(Value::Boolean(a >= b)),
        Equal | NotEqual => unreachable!(),
    };
    n.map(Value::Integer)
        .ok_or_else(|| "integer arithmetic overflow or invalid divisor/shift".into())
}

fn crc(algorithm: CrcAlgorithm, bytes: &[u8]) -> u16 {
    match algorithm {
        CrcAlgorithm::Crc8Smbus | CrcAlgorithm::Crc8Sensirion | CrcAlgorithm::Crc8Si7021 => {
            let (poly, mut crc) = match algorithm {
                CrcAlgorithm::Crc8Smbus => (0x07_u8, 0_u8),
                CrcAlgorithm::Crc8Sensirion => (0x31_u8, 0xff_u8),
                CrcAlgorithm::Crc8Si7021 => (0x31_u8, 0x00_u8),
                _ => unreachable!(),
            };
            for byte in bytes {
                crc ^= byte;
                for _ in 0..8 {
                    crc = if crc & 0x80 != 0 {
                        (crc << 1) ^ poly
                    } else {
                        crc << 1
                    };
                }
            }
            u16::from(crc)
        }
        CrcAlgorithm::Crc16Modbus => {
            let mut crc = 0xffff_u16;
            for b in bytes {
                crc ^= u16::from(*b);
                for _ in 0..8 {
                    crc = if crc & 1 != 0 {
                        (crc >> 1) ^ 0xa001
                    } else {
                        crc >> 1
                    };
                }
            }
            crc
        }
        CrcAlgorithm::Crc16Ccitt => {
            let mut crc = 0xffff_u16;
            for b in bytes {
                crc ^= u16::from(*b) << 8;
                for _ in 0..8 {
                    crc = if crc & 0x8000 != 0 {
                        (crc << 1) ^ 0x1021
                    } else {
                        crc << 1
                    };
                }
            }
            crc
        }
    }
}
