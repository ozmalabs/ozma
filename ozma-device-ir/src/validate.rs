// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use crate::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub path: String,
    pub message: String,
}

#[derive(Clone, Copy, Debug)]
pub struct ValidationLimits {
    pub max_expression_depth: usize,
    pub max_spec_bytes: usize,
}

impl Default for ValidationLimits {
    fn default() -> Self {
        Self {
            max_expression_depth: 32,
            max_spec_bytes: 1_048_576,
        }
    }
}

pub fn validate(spec: &DeviceSpec, limits: ValidationLimits) -> Result<(), Vec<Diagnostic>> {
    let mut errors = Vec::new();
    let fail = |errors: &mut Vec<Diagnostic>, path: String, message: String| {
        errors.push(Diagnostic { path, message })
    };
    if spec.ir_version != IR_VERSION {
        fail(
            &mut errors,
            "ir_version".into(),
            format!(
                "unsupported IR version {}; expected {IR_VERSION}",
                spec.ir_version
            ),
        );
    }
    check_id(&spec.id, "id", &mut errors);
    if spec.name.trim().is_empty() {
        fail(&mut errors, "name".into(), "must not be empty".into());
    }
    if spec.provenance.source.trim().is_empty() {
        fail(
            &mut errors,
            "provenance.source".into(),
            "must not be empty".into(),
        );
    }
    if spec.buses.is_empty() {
        fail(
            &mut errors,
            "buses".into(),
            "at least one bus binding is required".into(),
        );
    }
    let mut buses = BTreeMap::new();
    for (i, binding) in spec.buses.iter().enumerate() {
        let path = format!("buses[{i}]");
        check_id(&binding.id, &format!("{path}.id"), &mut errors);
        if buses.insert(binding.id.as_str(), &binding.bus).is_some() {
            fail(&mut errors, format!("{path}.id"), "duplicate bus id".into());
        }
        match &binding.bus {
            Bus::I2c { address, ten_bit }
                if (*ten_bit && *address > 0x3ff) || (!*ten_bit && *address > 0x7f) =>
            {
                fail(
                    &mut errors,
                    format!("{path}.address"),
                    "address is outside the selected I²C address width".into(),
                )
            }
            Bus::Spi { mode, max_hz, .. } if *mode > 3 || *max_hz == 0 => fail(
                &mut errors,
                path,
                "SPI mode must be 0..=3 and max_hz must be positive".into(),
            ),
            Bus::Can { bitrate, .. } if *bitrate == 0 => fail(
                &mut errors,
                format!("{path}.bitrate"),
                "must be positive".into(),
            ),
            Bus::Uart {
                baud,
                data_bits,
                stop_bits,
                ..
            } if *baud == 0 || !(5..=9).contains(data_bits) || !(1..=2).contains(stop_bits) => {
                fail(
                    &mut errors,
                    path,
                    "invalid UART baud, data bits, or stop bits".into(),
                )
            }
            Bus::Adc {
                max_samples_per_second,
                ..
            } if *max_samples_per_second == 0 => fail(
                &mut errors,
                format!("{path}.max_samples_per_second"),
                "must be positive".into(),
            ),
            Bus::Pwm { max_hz, .. } if *max_hz == 0 => fail(
                &mut errors,
                format!("{path}.max_hz"),
                "must be positive".into(),
            ),
            _ => {}
        }
    }
    let mut outputs = BTreeSet::new();
    for (i, output) in spec.outputs.iter().enumerate() {
        let path = format!("outputs[{i}]");
        check_id(&output.id, &format!("{path}.id"), &mut errors);
        if !outputs.insert(output.id.as_str()) {
            fail(
                &mut errors,
                format!("{path}.id"),
                "duplicate output id".into(),
            );
        }
        if output.unit.trim().is_empty() {
            fail(
                &mut errors,
                format!("{path}.unit"),
                "must not be empty".into(),
            );
        }
        if let Some((min, max)) = output.range {
            if !min.is_finite() || !max.is_finite() || min > max {
                fail(
                    &mut errors,
                    format!("{path}.range"),
                    "must be finite and ordered".into(),
                );
            }
        }
        if output.provenance.references.is_empty() {
            fail(
                &mut errors,
                format!("{path}.provenance.references"),
                "output provenance must cite at least one source location".into(),
            );
        }
    }
    if spec.program.init.is_empty()
        && spec.program.sample.is_empty()
        && spec.program.controls.is_empty()
    {
        fail(
            &mut errors,
            "program".into(),
            "program must contain at least one operation".into(),
        );
    }
    let mut steps = 0_u64;
    let mut delay = 0_u64;
    let mut variables = BTreeSet::new();
    for (name, program) in [
        ("init", &spec.program.init),
        ("sample", &spec.program.sample),
    ] {
        walk_steps(
            program,
            &format!("program.{name}"),
            1,
            &mut steps,
            &mut delay,
            &mut variables,
            spec,
            &buses,
            &outputs,
            limits,
            &mut errors,
        );
    }
    for (name, program) in &spec.program.controls {
        check_id(name, &format!("program.controls.{name}"), &mut errors);
        walk_steps(
            program,
            &format!("program.controls.{name}"),
            1,
            &mut steps,
            &mut delay,
            &mut variables,
            spec,
            &buses,
            &outputs,
            limits,
            &mut errors,
        );
    }
    if steps > u64::from(spec.limits.max_steps) {
        fail(
            &mut errors,
            "limits.max_steps".into(),
            format!(
                "worst-case expanded step count {steps} exceeds limit {}",
                spec.limits.max_steps
            ),
        );
    }
    if delay > u64::from(spec.limits.max_total_delay_ms) {
        fail(
            &mut errors,
            "limits.max_total_delay_ms".into(),
            format!(
                "worst-case delay {delay}ms exceeds limit {}ms",
                spec.limits.max_total_delay_ms
            ),
        );
    }
    if variables.len() > usize::from(spec.limits.max_variables) {
        fail(
            &mut errors,
            "limits.max_variables".into(),
            format!(
                "program declares {} variables; limit is {}",
                variables.len(),
                spec.limits.max_variables
            ),
        );
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

fn walk_steps(
    steps: &[Step],
    path: &str,
    multiplier: u64,
    count: &mut u64,
    delay: &mut u64,
    vars: &mut BTreeSet<String>,
    spec: &DeviceSpec,
    buses: &BTreeMap<&str, &Bus>,
    outputs: &BTreeSet<&str>,
    limits: ValidationLimits,
    errors: &mut Vec<Diagnostic>,
) {
    for (i, step) in steps.iter().enumerate() {
        let p = format!("{path}[{i}]");
        *count = count.saturating_add(multiplier);
        let bus_ref = match step {
            Step::Write { bus, .. }
            | Step::Read { bus, .. }
            | Step::WriteRead { bus, .. }
            | Step::SpiTransfer { bus, .. }
            | Step::CanSend { bus, .. }
            | Step::CanReceive { bus, .. }
            | Step::UartWrite { bus, .. }
            | Step::UartRead { bus, .. }
            | Step::GpioSet { bus, .. }
            | Step::GpioRead { bus, .. }
            | Step::AdcRead { bus, .. }
            | Step::PwmSet { bus, .. } => Some(bus.as_str()),
            _ => None,
        };
        if let Some(id) = bus_ref {
            match buses.get(id) {
                None => errors.push(Diagnostic {
                    path: format!("{p}.bus"),
                    message: format!("unknown bus binding `{id}`"),
                }),
                Some(bus) => {
                    let compatible = matches!(
                        (step, *bus),
                        (
                            Step::Write { .. } | Step::Read { .. } | Step::WriteRead { .. },
                            Bus::I2c { .. }
                        ) | (Step::SpiTransfer { .. }, Bus::Spi { .. })
                            | (
                                Step::CanSend { .. } | Step::CanReceive { .. },
                                Bus::Can { .. }
                            )
                            | (
                                Step::UartWrite { .. } | Step::UartRead { .. },
                                Bus::Uart { .. }
                            )
                            | (
                                Step::GpioSet { .. } | Step::GpioRead { .. },
                                Bus::Gpio { .. }
                            )
                            | (Step::AdcRead { .. }, Bus::Adc { .. })
                            | (Step::PwmSet { .. }, Bus::Pwm { .. })
                    );
                    if !compatible {
                        errors.push(Diagnostic {
                            path: format!("{p}.bus"),
                            message: "operation is incompatible with bus kind".into(),
                        });
                    }
                }
            }
        }
        let max_len = match step {
            Step::Write { data, .. }
            | Step::CanSend { data, .. }
            | Step::UartWrite { data, .. } => Some(data.len() as u64),
            Step::WriteRead {
                write, read_length, ..
            } => Some((write.len() as u64).max(u64::from(*read_length))),
            Step::Read { length, .. }
            | Step::CanReceive { length, .. }
            | Step::UartRead { length, .. } => Some(u64::from(*length)),
            Step::SpiTransfer { tx, rx_length, .. } => {
                Some((tx.len() as u64).max(u64::from(*rx_length)))
            }
            _ => None,
        };
        if max_len.is_some_and(|n| n == 0 || n > u64::from(spec.limits.max_transfer_bytes)) {
            errors.push(Diagnostic {
                path: p.clone(),
                message: format!(
                    "transfer length must be in 1..={}",
                    spec.limits.max_transfer_bytes
                ),
            });
        }
        if let Step::CanSend { id, data, .. } = step {
            if *id > 0x1fff_ffff || data.len() > 64 {
                errors.push(Diagnostic {
                    path: p.clone(),
                    message: "CAN id or payload is out of range".into(),
                });
            }
        }
        if let Step::CanReceive {
            filter,
            length,
            timeout_ms,
            ..
        } = step
        {
            if filter.id > 0x1fff_ffff
                || filter.mask > 0x1fff_ffff
                || *length == 0
                || *length > 64
                || *timeout_ms == 0
            {
                errors.push(Diagnostic {
                    path: p.clone(),
                    message: "invalid CAN filter, length, or timeout".into(),
                });
            }
        }
        if let Step::UartRead { timeout_ms, .. } | Step::CanReceive { timeout_ms, .. } = step {
            if *timeout_ms == 0 {
                errors.push(Diagnostic {
                    path: p.clone(),
                    message: "timeout must be positive".into(),
                });
            }
        }
        if let Step::AdcRead { samples, .. } = step {
            if *samples == 0 {
                errors.push(Diagnostic {
                    path: p.clone(),
                    message: "sample count must be positive".into(),
                });
            }
        }
        if let Step::PwmSet {
            frequency_hz,
            duty_permille,
            ..
        } = step
        {
            if *frequency_hz == 0 || *duty_permille > 1000 {
                errors.push(Diagnostic {
                    path: p.clone(),
                    message: "PWM frequency must be positive and duty must be 0..=1000".into(),
                });
            }
        }
        if let Step::Delay { milliseconds } = step {
            *delay = delay.saturating_add(u64::from(*milliseconds).saturating_mul(multiplier));
        }
        if let Step::Repeat {
            count: n,
            steps: children,
        } = step
        {
            if *n == 0 || *n > spec.limits.max_repeat_count {
                errors.push(Diagnostic {
                    path: format!("{p}.count"),
                    message: format!(
                        "repeat count must be in 1..={}",
                        spec.limits.max_repeat_count
                    ),
                });
            }
            walk_steps(
                children,
                &format!("{p}.steps"),
                multiplier.saturating_mul(u64::from(*n)),
                count,
                delay,
                vars,
                spec,
                buses,
                outputs,
                limits,
                errors,
            );
        }
        match step {
            Step::Read { into, .. }
            | Step::WriteRead { into, .. }
            | Step::SpiTransfer { into, .. }
            | Step::CanReceive { into, .. }
            | Step::UartRead { into, .. }
            | Step::GpioRead { into, .. }
            | Step::AdcRead { into, .. } => {
                check_id(into, &format!("{p}.into"), errors);
                vars.insert(into.clone());
            }
            Step::Let { name, value } => {
                check_id(name, &format!("{p}.name"), errors);
                validate_expr(
                    value,
                    &format!("{p}.value"),
                    1,
                    limits.max_expression_depth,
                    errors,
                );
                vars.insert(name.clone());
            }
            Step::Assert { condition, code } => {
                validate_expr(
                    condition,
                    &format!("{p}.condition"),
                    1,
                    limits.max_expression_depth,
                    errors,
                );
                if code.trim().is_empty() {
                    errors.push(Diagnostic {
                        path: format!("{p}.code"),
                        message: "assertion error code must not be empty".into(),
                    });
                }
            }
            Step::Emit { output, value } => {
                if !outputs.contains(output.as_str()) {
                    errors.push(Diagnostic {
                        path: format!("{p}.output"),
                        message: format!("unknown output `{output}`"),
                    });
                }
                validate_expr(
                    value,
                    &format!("{p}.value"),
                    1,
                    limits.max_expression_depth,
                    errors,
                );
            }
            _ => {}
        }
    }
}

fn validate_expr(
    expr: &Expr,
    path: &str,
    depth: usize,
    max_depth: usize,
    errors: &mut Vec<Diagnostic>,
) {
    if depth > max_depth {
        errors.push(Diagnostic {
            path: path.into(),
            message: format!("expression depth exceeds {max_depth}"),
        });
        return;
    }
    match expr {
        Expr::Var { name } => check_id(name, &format!("{path}.name"), errors),
        Expr::Slice {
            value,
            offset,
            width,
            ..
        } => {
            if *width == 0 || u16::from(*offset) + u16::from(*width) > 64 {
                errors.push(Diagnostic {
                    path: path.into(),
                    message: "slice must fit within 64 bits".into(),
                });
            }
            validate_expr(value, path, depth + 1, max_depth, errors);
        }
        Expr::BytesInt { value, width, .. } => {
            if ![1, 2, 3, 4, 8].contains(width) {
                errors.push(Diagnostic {
                    path: path.into(),
                    message: "byte integer width must be 1, 2, 3, 4, or 8".into(),
                });
            }
            validate_expr(value, path, depth + 1, max_depth, errors);
        }
        Expr::BytesSlice {
            value,
            offset,
            length,
        } => {
            if *length == 0 || offset.saturating_add(*length) > 4096 {
                errors.push(Diagnostic { path: path.into(), message: "byte slice must have positive length and stay within the 4096-byte IR transfer ceiling".into() });
            }
            validate_expr(value, path, depth + 1, max_depth, errors);
        }
        Expr::Unary { value, .. } | Expr::Crc { value, .. } => {
            validate_expr(value, path, depth + 1, max_depth, errors)
        }
        Expr::Binary { left, right, .. } => {
            validate_expr(left, path, depth + 1, max_depth, errors);
            validate_expr(right, path, depth + 1, max_depth, errors);
        }
        Expr::Select { condition, yes, no } => {
            validate_expr(condition, path, depth + 1, max_depth, errors);
            validate_expr(yes, path, depth + 1, max_depth, errors);
            validate_expr(no, path, depth + 1, max_depth, errors);
        }
        Expr::Const { .. } => {}
    }
}

fn check_id(value: &str, path: &str, errors: &mut Vec<Diagnostic>) {
    let mut chars = value.chars();
    if !chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        errors.push(Diagnostic {
            path: path.into(),
            message: "must be a non-empty identifier using letters, digits, `_` or `-`".into(),
        });
    }
}
