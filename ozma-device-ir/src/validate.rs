// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use crate::*;
use std::collections::{BTreeMap, BTreeSet};

const MIN_GPIO_PULSE_MS: u32 = 1;
const MAX_GPIO_PULSE_MS: u32 = 5_000;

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
    // Callers may choose a stricter expression budget, but never one wider
    // than the implementation ceiling.
    let limits = ValidationLimits {
        max_expression_depth: limits.max_expression_depth.min(MAX_EXPRESSION_DEPTH),
        ..limits
    };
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
    // A control-only artifact may be entirely bus-free.  Any bus operation in
    // such an artifact still fails below when its logical ID is resolved by
    // `walk_steps`; rejecting an empty binding list here would unnecessarily
    // prevent safe software-only controls and distribution-side tests.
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
            Bus::Can {
                bitrate,
                data_bitrate: Some(data_bitrate),
                ..
            } if *data_bitrate == 0 || *data_bitrate < *bitrate => fail(
                &mut errors,
                format!("{path}.data_bitrate"),
                "must be positive and at least the nominal bitrate".into(),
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
            Bus::OneWire { bus } if bus.trim().is_empty() => fail(
                &mut errors,
                format!("{path}.bus"),
                "must not be empty".into(),
            ),
            _ => {}
        }
    }
    let mut outputs = BTreeSet::new();
    if spec.outputs.len() > MAX_OUTPUTS {
        fail(
            &mut errors,
            "outputs".into(),
            format!(
                "declares {} outputs; absolute implementation ceiling MAX_OUTPUTS is {MAX_OUTPUTS}",
                spec.outputs.len()
            ),
        );
    }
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
        if output.decimal_places > 6 {
            fail(
                &mut errors,
                format!("{path}.decimal_places"),
                "decimal_places must be 0..=6".into(),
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
    let mut evidence_targets = BTreeSet::new();
    for (i, evidence) in spec.evidence.iter().enumerate() {
        let path = format!("evidence[{i}]");
        if !evidence.target.starts_with('/') || evidence.target.len() < 2 {
            fail(
                &mut errors,
                format!("{path}.target"),
                "target must be a JSON Pointer into the device definition".into(),
            );
        }
        if !evidence_targets.insert(evidence.target.as_str()) {
            fail(
                &mut errors,
                format!("{path}.target"),
                "duplicate evidence target".into(),
            );
        }
        if evidence.references.is_empty() {
            fail(
                &mut errors,
                format!("{path}.references"),
                "evidence requires at least one source reference".into(),
            );
        }
    }
    for (target, present) in [
        ("/planning/physical", spec.planning.physical.is_some()),
        ("/planning/electrical", spec.planning.electrical.is_some()),
        ("/planning/thermal", spec.planning.thermal.is_some()),
        ("/planning/power", spec.planning.power.is_some()),
    ] {
        if present && !evidence_targets.contains(target) {
            fail(
                &mut errors,
                "evidence".into(),
                format!("planning reference `{target}` needs a datasheet citation"),
            );
        }
    }
    validate_firmware(&spec.firmware, &mut errors);
    validate_planning(&spec.planning, &mut errors);
    if spec
        .limits
        .minimum_sampling_interval_ms
        .is_some_and(|interval| interval == 0 || interval > 60_000)
    {
        fail(
            &mut errors,
            "limits.minimum_sampling_interval_ms".into(),
            "minimum sampling interval must be between 1 and 60000 ms".into(),
        );
    }
    check_declared_limit(
        &mut errors,
        "limits.max_steps",
        "MAX_PROGRAM_STEPS",
        spec.limits.max_steps,
        MAX_PROGRAM_STEPS,
    );
    check_declared_limit(
        &mut errors,
        "limits.max_total_delay_ms",
        "MAX_TOTAL_DELAY_MS",
        spec.limits.max_total_delay_ms,
        MAX_TOTAL_DELAY_MS,
    );
    check_declared_limit(
        &mut errors,
        "limits.max_transfer_bytes",
        "MAX_TRANSFER_BYTES",
        spec.limits.max_transfer_bytes,
        MAX_TRANSFER_BYTES,
    );
    check_declared_limit(
        &mut errors,
        "limits.max_repeat_count",
        "MAX_REPEAT_COUNT",
        spec.limits.max_repeat_count,
        MAX_REPEAT_COUNT,
    );
    check_declared_limit(
        &mut errors,
        "limits.max_variables",
        "MAX_VARIABLES",
        spec.limits.max_variables,
        MAX_VARIABLES,
    );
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
    let state_variables = variables.clone();
    for (name, control) in &spec.program.controls {
        check_id(name, &format!("program.controls.{name}"), &mut errors);
        for (parameter, declaration) in control.parameters() {
            check_id(
                parameter,
                &format!("program.controls.{name}.parameters.{parameter}"),
                &mut errors,
            );
            let parameter_path = format!("program.controls.{name}.parameters.{parameter}");
            if state_variables.contains(parameter) {
                fail(
                    &mut errors,
                    parameter_path.clone(),
                    "parameter name shadows a variable produced by init/sample".into(),
                );
            }
            if declaration.required && declaration.default.is_some() {
                fail(&mut errors, format!("{parameter_path}.default"), "required parameters must be supplied by every invocation and may not declare a default".into());
            }
            if !declaration.required && declaration.default.is_none() {
                fail(&mut errors, parameter_path.clone(), "optional parameters must declare a default; otherwise expressions could be undefined at runtime".into());
            }
            if declaration
                .min
                .zip(declaration.max)
                .is_some_and(|(min, max)| min > max)
            {
                fail(
                    &mut errors,
                    parameter_path.clone(),
                    "minimum exceeds maximum".into(),
                );
            }
            if declaration.max_bytes.is_some_and(|max| max > 4096) {
                fail(
                    &mut errors,
                    format!("{parameter_path}.max_bytes"),
                    "must be at most 4096".into(),
                );
            }
            if !matches!(declaration.ty, crate::ParameterType::Bytes)
                && declaration.max_bytes.is_some()
            {
                fail(
                    &mut errors,
                    format!("{parameter_path}.max_bytes"),
                    "is only valid for bytes parameters".into(),
                );
            }
            if let Some(default) = &declaration.default {
                let value = match default {
                    crate::ParameterValue::Integer(v) => crate::Value::Integer(*v),
                    crate::ParameterValue::Boolean(v) => crate::Value::Boolean(*v),
                    crate::ParameterValue::Bytes(v) => crate::Value::Bytes(v.clone()),
                };
                let ok = matches!(
                    (&declaration.ty, &value),
                    (crate::ParameterType::Integer, crate::Value::Integer(_))
                        | (crate::ParameterType::Boolean, crate::Value::Boolean(_))
                        | (crate::ParameterType::Bytes, crate::Value::Bytes(_))
                );
                if !ok {
                    fail(
                        &mut errors,
                        format!("program.controls.{name}.parameters.{parameter}.default"),
                        "default has the wrong type".into(),
                    );
                }
                if let crate::Value::Integer(v) = value {
                    if declaration.min.is_some_and(|min| v < min)
                        || declaration.max.is_some_and(|max| v > max)
                    {
                        fail(
                            &mut errors,
                            format!("program.controls.{name}.parameters.{parameter}.default"),
                            "default is outside the declared range".into(),
                        );
                    }
                }
                if let crate::Value::Bytes(bytes) = value {
                    if declaration
                        .max_bytes
                        .is_some_and(|max| bytes.len() > max as usize)
                    {
                        fail(
                            &mut errors,
                            format!("program.controls.{name}.parameters.{parameter}.default"),
                            "default exceeds the declared byte length".into(),
                        );
                    }
                }
            }
        }
        walk_steps(
            control.steps(),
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
    let effective_max_steps = spec.limits.max_steps.min(MAX_PROGRAM_STEPS);
    if steps > u64::from(effective_max_steps) {
        fail(
            &mut errors,
            "limits.max_steps".into(),
            format!(
                "worst-case expanded step count {steps} exceeds effective max_steps {effective_max_steps} (declared {}, absolute ceiling {MAX_PROGRAM_STEPS})",
                spec.limits.max_steps
            ),
        );
    }
    let effective_max_delay = spec.limits.max_total_delay_ms.min(MAX_TOTAL_DELAY_MS);
    if delay > u64::from(effective_max_delay) {
        fail(
            &mut errors,
            "limits.max_total_delay_ms".into(),
            format!(
                "worst-case delay {delay}ms exceeds effective max_total_delay_ms {effective_max_delay}ms (declared {}ms, absolute ceiling {MAX_TOTAL_DELAY_MS}ms)",
                spec.limits.max_total_delay_ms
            ),
        );
    }
    let effective_max_variables = spec.limits.max_variables.min(MAX_VARIABLES);
    if variables.len() > usize::from(effective_max_variables) {
        fail(
            &mut errors,
            "limits.max_variables".into(),
            format!(
                "program declares {} variables; effective max_variables is {effective_max_variables} (declared {}, absolute ceiling {MAX_VARIABLES})",
                variables.len(),
                spec.limits.max_variables
            ),
        );
    }
    typecheck(spec, limits.max_expression_depth, &mut errors);
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// Non-fatal guidance for device maintainers; this never rejects a DeviceSpec.
pub fn firmware_warnings(spec: &DeviceSpec) -> Vec<Diagnostic> {
    spec.firmware
        .builds
        .iter()
        .enumerate()
        .filter(|(_, build)| {
            build.publisher == FirmwarePublisher::Ozma && build.update_methods.is_empty()
        })
        .map(|(i, _)| Diagnostic {
            path: format!("firmware.builds[{i}].update_methods"),
            message: "Ozma build has no declared OTA update method".into(),
        })
        .collect()
}

fn check_declared_limit<T: PartialOrd + std::fmt::Display>(
    errors: &mut Vec<Diagnostic>,
    field: &str,
    ceiling_name: &str,
    declared: T,
    ceiling: T,
) {
    if declared > ceiling {
        errors.push(Diagnostic {
            path: field.into(),
            message: format!(
                "declared {field} = {declared} exceeds absolute implementation ceiling {ceiling_name} = {ceiling}"
            ),
        });
    }
}

fn validate_firmware(firmware: &FirmwareReference, errors: &mut Vec<Diagnostic>) {
    let fail = |path: String, message: String, errors: &mut Vec<Diagnostic>| {
        errors.push(Diagnostic { path, message })
    };
    let mut methods = BTreeSet::new();
    for (i, method) in firmware.flash_methods.iter().enumerate() {
        let path = format!("firmware.flash_methods[{i}]");
        check_id(&method.id, &format!("{path}.id"), errors);
        if let FlashMethodKindValue::Custom(kind) = &method.kind {
            if kind.is_empty()
                || kind.len() > 64
                || !kind.bytes().enumerate().all(|(i, b)| {
                    if i == 0 {
                        b.is_ascii_lowercase()
                    } else {
                        b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'
                    }
                })
            {
                fail(format!("{path}.kind"), "custom method kind must be 1-64 lowercase ASCII letters, digits, or underscores, beginning with a letter".into(), errors);
            }
        }
        if !methods.insert(method.id.as_str()) {
            fail(
                format!("{path}.id"),
                "duplicate flash method id".into(),
                errors,
            );
        }
        if method.description.trim().is_empty() {
            fail(
                format!("{path}.description"),
                "must not be empty".into(),
                errors,
            );
        }
        if let Some(identity) = method.identity {
            if identity == FlashIdentity::SoftwareReported
                && matches!(
                    &method.kind,
                    FlashMethodKindValue::Known(FlashMethodKind::InCircuitSpi)
                        | FlashMethodKindValue::Known(FlashMethodKind::InCircuitSwdJtag)
                        | FlashMethodKindValue::Known(FlashMethodKind::EmmcIsp)
                        | FlashMethodKindValue::Known(FlashMethodKind::ChipOff)
                        | FlashMethodKindValue::Known(FlashMethodKind::ChipReplace)
                )
            {
                fail(
                    format!("{path}.identity"),
                    "direct physical flash methods cannot rely only on target-software identity"
                        .into(),
                    errors,
                );
            }
        }
        check_optional_text(
            method.recovery.as_deref(),
            &format!("{path}.recovery"),
            errors,
        );
        for (j, reference) in method.references.iter().enumerate() {
            check_nonempty(
                &reference.locator,
                &format!("{path}.references[{j}].locator"),
                errors,
            );
        }
        for (j, access) in method.access.iter().enumerate() {
            match access {
                FlashAccess::LocalNetwork { ports } if ports.contains(&0) => fail(
                    format!("{path}.access[{j}].ports"),
                    "ports must be 1..=65535".into(),
                    errors,
                ),
                FlashAccess::Physical { actions } if actions.is_empty() => fail(
                    format!("{path}.access[{j}].actions"),
                    "physical access needs at least one action".into(),
                    errors,
                ),
                _ => {}
            }
        }
    }
    let mut builds = BTreeSet::new();
    for (i, build) in firmware.builds.iter().enumerate() {
        let path = format!("firmware.builds[{i}]");
        check_id(&build.id, &format!("{path}.id"), errors);
        if !builds.insert(build.id.as_str()) {
            fail(
                format!("{path}.id"),
                "duplicate firmware build id".into(),
                errors,
            );
        }
        if build.version.trim().is_empty() {
            fail(
                format!("{path}.version"),
                "must not be empty".into(),
                errors,
            );
        }
        for (j, digest) in build.digests.iter().enumerate() {
            if digest.algorithm.trim().is_empty()
                || digest.value.trim().is_empty()
                || (digest.algorithm.eq_ignore_ascii_case("sha256")
                    && (digest.value.len() != 64
                        || !digest
                            .value
                            .bytes()
                            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())))
            {
                fail(
                    format!("{path}.digests[{j}]"),
                    "algorithm and value must not be empty".into(),
                    errors,
                );
            }
        }
        for (field, refs) in [
            ("writable_by", &build.writable_by),
            ("update_methods", &build.update_methods),
        ] {
            for (j, id) in refs.iter().enumerate() {
                if !methods.contains(id.as_str()) {
                    fail(
                        format!("{path}.{field}[{j}]"),
                        format!("unknown flash method `{id}`"),
                        errors,
                    );
                }
            }
        }
        match (build.publisher, &build.signing) {
            (FirmwarePublisher::Ozma, Some(signing)) => {
                if signing.key_id.trim().is_empty()
                    || signing.release_id.trim().is_empty()
                    || signing.manifest_sha256.len() != 64
                    || !signing
                        .manifest_sha256
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                {
                    fail(format!("{path}.signing"), "Ozma signing requires key_id, release_id, and lowercase SHA-256 manifest digest".into(), errors);
                }
                if let Some(digest) = build
                    .digests
                    .iter()
                    .find(|digest| digest.algorithm.eq_ignore_ascii_case("sha256"))
                {
                    if digest.value != signing.manifest_sha256 {
                        fail(format!("{path}.signing.manifest_sha256"), "must match the Ozma build's sha256 digest when that digest is declared".into(), errors);
                    }
                }
            }
            (FirmwarePublisher::Ozma, None) => fail(
                format!("{path}.signing"),
                "Ozma build requires signing metadata".into(),
                errors,
            ),
            (_, Some(_)) => fail(
                format!("{path}.signing"),
                "signing metadata is reserved for Ozma builds".into(),
                errors,
            ),
            _ => {}
        }
    }
    for (i, transition) in firmware.transitions.iter().enumerate() {
        let path = format!("firmware.transitions[{i}]");
        for (field, id) in [
            ("from", transition.from.as_str()),
            ("to", transition.to.as_str()),
        ] {
            if !builds.contains(id) {
                fail(
                    format!("{path}.{field}"),
                    format!("unknown firmware build `{id}`"),
                    errors,
                );
            }
        }
        let method = transition.method.as_ref().and_then(|id| {
            let method = firmware
                .flash_methods
                .iter()
                .find(|method| &method.id == id);
            if method.is_none() {
                fail(
                    format!("{path}.method"),
                    format!("unknown flash method `{id}`"),
                    errors,
                );
            }
            method
        });
        if transition.status == TransitionStatus::Supported && transition.method.is_none() {
            fail(
                format!("{path}.method"),
                "supported transition requires a method".into(),
                errors,
            );
        }
        if let Some(method) = method {
            match transition.status {
                TransitionStatus::Supported
                    if !firmware
                        .builds
                        .iter()
                        .find(|build| build.id == transition.to)
                        .is_some_and(|build| build.writable_by.contains(&method.id)) =>
                {
                    fail(
                        format!("{path}.method"),
                        "supported transition method must be listed in target build writable_by"
                            .into(),
                        errors,
                    );
                }
                TransitionStatus::Supported
                    if method.identity == Some(FlashIdentity::SoftwareReported)
                        && matches!(
                            &method.kind,
                            FlashMethodKindValue::Known(FlashMethodKind::InCircuitSpi)
                                | FlashMethodKindValue::Known(FlashMethodKind::InCircuitSwdJtag)
                                | FlashMethodKindValue::Known(FlashMethodKind::EmmcIsp)
                                | FlashMethodKindValue::Known(FlashMethodKind::ChipOff)
                                | FlashMethodKindValue::Known(FlashMethodKind::ChipReplace)
                        ) =>
                {
                    fail(
                        format!("{path}.method"),
                        "direct physical transition cannot rely only on target-software identity"
                            .into(),
                        errors,
                    );
                }
                _ => {}
            }
        }
        if transition.status == TransitionStatus::Blocked
            && transition.notes.iter().all(|note| note.trim().is_empty())
        {
            fail(
                format!("{path}.notes"),
                "blocked transition needs an explanation".into(),
                errors,
            );
        }
        for (j, reference) in transition.references.iter().enumerate() {
            check_nonempty(
                &reference.locator,
                &format!("{path}.references[{j}].locator"),
                errors,
            );
        }
    }
}

fn check_optional_text(value: Option<&str>, path: &str, errors: &mut Vec<Diagnostic>) {
    if value.is_some_and(|v| v.len() > 4096) {
        errors.push(Diagnostic {
            path: path.into(),
            message: "must not exceed 4096 bytes".into(),
        });
    }
}

fn check_nonempty(value: &str, path: &str, errors: &mut Vec<Diagnostic>) {
    if value.trim().is_empty() {
        errors.push(Diagnostic {
            path: path.into(),
            message: "must not be empty".into(),
        });
    }
}

fn validate_planning(planning: &PlanningReference, errors: &mut Vec<Diagnostic>) {
    let fail = |path: String, message: String, errors: &mut Vec<Diagnostic>| {
        errors.push(Diagnostic { path, message })
    };
    if let Some(physical) = &planning.physical {
        if physical.package.trim().is_empty() {
            fail(
                "planning.physical.package".into(),
                "package must not be empty".into(),
                errors,
            );
        }
        if let Some(dims) = &physical.dimensions_mm {
            for (name, range) in [
                ("length", &dims.length),
                ("width", &dims.width),
                ("height", &dims.height),
            ] {
                check_range(
                    range,
                    &format!("planning.physical.dimensions_mm.{name}"),
                    errors,
                );
            }
        }
        if physical
            .terminal_pitch_mm
            .is_some_and(|v| !v.is_finite() || v <= 0.0)
        {
            fail(
                "planning.physical.terminal_pitch_mm".into(),
                "must be finite and positive".into(),
                errors,
            );
        }
        let mut pins = BTreeSet::new();
        for (i, pin) in physical.pinout.iter().enumerate() {
            if pin.number.trim().is_empty()
                || pin.name.trim().is_empty()
                || pin.function.trim().is_empty()
            {
                fail(
                    format!("planning.physical.pinout[{i}]"),
                    "pin number, name, and function are required".into(),
                    errors,
                );
            }
            if !pins.insert(pin.number.as_str()) {
                fail(
                    format!("planning.physical.pinout[{i}].number"),
                    "duplicate pin number".into(),
                    errors,
                );
            }
        }
    }
    if let Some(electrical) = &planning.electrical {
        if let Some(range) = &electrical.supply_voltage_v {
            check_range(range, "planning.electrical.supply_voltage_v", errors);
        }
        for (path, value) in [
            (
                "logic_high_min_vdd_ratio",
                electrical.logic_high_min_vdd_ratio,
            ),
            (
                "logic_low_max_vdd_ratio",
                electrical.logic_low_max_vdd_ratio,
            ),
        ] {
            if value.is_some_and(|v| !v.is_finite() || !(0.0..=1.0).contains(&v)) {
                fail(
                    format!("planning.electrical.{path}"),
                    "must be a finite ratio in 0..=1".into(),
                    errors,
                );
            }
        }
        if electrical
            .interfaces
            .iter()
            .any(|name| name.trim().is_empty())
        {
            fail(
                "planning.electrical.interfaces".into(),
                "interface names must not be empty".into(),
                errors,
            );
        }
        if electrical.max_bus_frequency_hz == Some(0) {
            fail(
                "planning.electrical.max_bus_frequency_hz".into(),
                "must be positive".into(),
                errors,
            );
        }
    }
    if let Some(thermal) = &planning.thermal {
        for (i, named) in thermal.operating_temperature_c.iter().enumerate() {
            if named.variant.trim().is_empty() {
                fail(
                    format!("planning.thermal.operating_temperature_c[{i}].variant"),
                    "variant label must not be empty".into(),
                    errors,
                );
            }
            check_range(
                &named.range,
                &format!("planning.thermal.operating_temperature_c[{i}].range"),
                errors,
            );
        }
        if let Some(range) = &thermal.storage_temperature_c {
            check_range(range, "planning.thermal.storage_temperature_c", errors);
        }
        for (path, value) in [
            ("max_reflow_temperature_c", thermal.max_reflow_temperature_c),
            (
                "junction_to_ambient_c_per_w",
                thermal.junction_to_ambient_c_per_w,
            ),
        ] {
            if value.is_some_and(|v| !v.is_finite() || v <= 0.0) {
                fail(
                    format!("planning.thermal.{path}"),
                    "must be finite and positive".into(),
                    errors,
                );
            }
        }
    }
    if let Some(power) = &planning.power {
        for (i, profile) in power.current_profiles.iter().enumerate() {
            if profile.mode.trim().is_empty() || profile.unit.trim().is_empty() {
                fail(
                    format!("planning.power.current_profiles[{i}]"),
                    "mode and unit are required".into(),
                    errors,
                );
            }
            for (field, value) in [("typical", profile.typical), ("max", profile.max)] {
                if value.is_some_and(|v| !v.is_finite() || v < 0.0) {
                    fail(
                        format!("planning.power.current_profiles[{i}].{field}"),
                        "must be finite and non-negative".into(),
                        errors,
                    );
                }
            }
            if let (Some(typical), Some(max)) = (profile.typical, profile.max) {
                if typical > max {
                    fail(
                        format!("planning.power.current_profiles[{i}]"),
                        "typical current exceeds maximum".into(),
                        errors,
                    );
                }
            }
        }
    }
}

fn check_range(range: &NumericRange, path: &str, errors: &mut Vec<Diagnostic>) {
    let valid = range.min.is_finite()
        && range.max.is_finite()
        && range.min <= range.max
        && range
            .typical
            .is_none_or(|v| v.is_finite() && range.min <= v && v <= range.max);
    if !valid {
        errors.push(Diagnostic {
            path: path.into(),
            message: "range values must be finite and ordered min <= typical <= max".into(),
        });
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExprType {
    Integer,
    Boolean,
    Bytes,
}

fn typecheck(spec: &DeviceSpec, max_depth: usize, errors: &mut Vec<Diagnostic>) {
    let outputs: BTreeMap<&str, ExprType> = spec
        .outputs
        .iter()
        .map(|o| {
            let ty = match o.kind {
                OutputKind::BinarySensor | OutputKind::DigitalOutput => ExprType::Boolean,
                OutputKind::Sensor
                | OutputKind::AnalogInput
                | OutputKind::PwmOutput
                | OutputKind::Led
                | OutputKind::Actuator
                | OutputKind::CanSignal
                | OutputKind::State => ExprType::Integer,
            };
            (o.id.as_str(), ty)
        })
        .collect();
    let mut init_vars = BTreeMap::new();
    typecheck_steps(
        &spec.program.init,
        "program.init",
        &mut init_vars,
        &outputs,
        max_depth,
        errors,
    );
    let mut sample_vars = init_vars.clone();
    // Successful controls persist their declared typed parameters in the
    // device instance, so sampling programs may use calibration/configuration
    // values established by a startup control.
    for control in spec.program.controls.values() {
        for (parameter, declaration) in control.parameters() {
            sample_vars.insert(
                parameter.clone(),
                match declaration.ty {
                    crate::ParameterType::Integer => ExprType::Integer,
                    crate::ParameterType::Boolean => ExprType::Boolean,
                    crate::ParameterType::Bytes => ExprType::Bytes,
                },
            );
        }
    }
    typecheck_steps(
        &spec.program.sample,
        "program.sample",
        &mut sample_vars,
        &outputs,
        max_depth,
        errors,
    );
    for (name, control) in &spec.program.controls {
        let mut control_vars = init_vars.clone();
        for (parameter, declaration) in control.parameters() {
            control_vars.insert(
                parameter.clone(),
                match declaration.ty {
                    crate::ParameterType::Integer => ExprType::Integer,
                    crate::ParameterType::Boolean => ExprType::Boolean,
                    crate::ParameterType::Bytes => ExprType::Bytes,
                },
            );
        }
        typecheck_steps(
            control.steps(),
            &format!("program.controls.{name}"),
            &mut control_vars,
            &outputs,
            max_depth,
            errors,
        );
    }
}

fn typecheck_steps(
    steps: &[Step],
    path: &str,
    vars: &mut BTreeMap<String, ExprType>,
    outputs: &BTreeMap<&str, ExprType>,
    max_depth: usize,
    errors: &mut Vec<Diagnostic>,
) {
    for (i, step) in steps.iter().enumerate() {
        let p = format!("{path}[{i}]");
        match step {
            Step::WriteExpr { data, .. } | Step::SpiWriteExpr { data, .. } => {
                if let Some(ty) = infer_expr(data, &format!("{p}.data"), vars, max_depth, errors) {
                    if ty != ExprType::Bytes {
                        type_error(
                            errors,
                            format!("{p}.data"),
                            "dynamic bus write data must be bytes",
                        );
                    }
                }
            }
            Step::Read { into, .. }
            | Step::WriteRead { into, .. }
            | Step::SpiTransfer { into, .. }
            | Step::CanReceive { into, .. }
            | Step::UartRead { into, .. }
            | Step::UartReadFrame { into, .. } => {
                vars.insert(into.clone(), ExprType::Bytes);
            }
            Step::GpioRead { into, .. } => {
                vars.insert(into.clone(), ExprType::Boolean);
            }
            Step::AdcRead { into, .. } => {
                vars.insert(into.clone(), ExprType::Integer);
            }
            Step::OneWireReadTemperature { into, .. } => {
                vars.insert(into.clone(), ExprType::Integer);
            }
            Step::TypecRead { field, into, .. } => {
                vars.insert(
                    into.clone(),
                    if *field == crate::TypecField::Connected {
                        ExprType::Boolean
                    } else {
                        ExprType::Integer
                    },
                );
            }
            Step::Let { name, value } => {
                if let Some(ty) = infer_expr(value, &format!("{p}.value"), vars, max_depth, errors)
                {
                    vars.insert(name.clone(), ty);
                }
            }
            Step::Assert { condition, .. } => {
                if let Some(ty) = infer_expr(
                    condition,
                    &format!("{p}.condition"),
                    vars,
                    max_depth,
                    errors,
                ) {
                    if ty != ExprType::Boolean {
                        type_error(
                            errors,
                            format!("{p}.condition"),
                            "assert condition must be boolean",
                        );
                    }
                }
            }
            Step::Emit { output, value } => {
                let actual = infer_expr(value, &format!("{p}.value"), vars, max_depth, errors);
                if let (Some(actual), Some(expected)) = (actual, outputs.get(output.as_str())) {
                    if actual != *expected {
                        type_error(
                            errors,
                            format!("{p}.value"),
                            format!("output `{output}` expects {expected:?}, got {actual:?}"),
                        );
                    }
                }
            }
            Step::Repeat { steps, .. } => typecheck_steps(
                steps,
                &format!("{p}.steps"),
                vars,
                outputs,
                max_depth,
                errors,
            ),
            _ => {}
        }
    }
}

fn infer_expr(
    expr: &Expr,
    path: &str,
    vars: &BTreeMap<String, ExprType>,
    depth: usize,
    errors: &mut Vec<Diagnostic>,
) -> Option<ExprType> {
    if depth == 0 {
        type_error(
            errors,
            path.into(),
            "expression nesting exceeds validation limit",
        );
        return None;
    }
    let child = |e: &Expr, suffix: &str, errors: &mut Vec<Diagnostic>| {
        infer_expr(e, &format!("{path}.{suffix}"), vars, depth - 1, errors)
    };
    match expr {
        Expr::Const { .. } => Some(ExprType::Integer),
        Expr::Bool { .. } => Some(ExprType::Boolean),
        Expr::Var { name } => match vars.get(name) {
            Some(ty) => Some(*ty),
            None => {
                type_error(
                    errors,
                    path.into(),
                    format!("variable `{name}` is undefined at this point"),
                );
                None
            }
        },
        Expr::BytesConcat { values } => {
            for (index, value) in values.iter().enumerate() {
                if child(value, &format!("values[{index}]"), errors) != Some(ExprType::Bytes) {
                    type_error(errors, path.into(), "bytes_concat values must be bytes");
                    return None;
                }
            }
            Some(ExprType::Bytes)
        }
        Expr::IntegerToBytes { value, width, .. } => {
            if *width == 0 || *width > 8 {
                type_error(errors, path.into(), "integer_to_bytes width must be 1..=8");
                return None;
            }
            match child(value, "value", errors) {
                Some(ExprType::Integer) => Some(ExprType::Bytes),
                Some(other) => {
                    type_error(
                        errors,
                        path.into(),
                        format!("integer_to_bytes expects integer, got {other:?}"),
                    );
                    None
                }
                None => None,
            }
        }
        Expr::Slice { value, .. } => match child(value, "value", errors) {
            Some(ExprType::Integer) => Some(ExprType::Integer),
            Some(t) => {
                type_error(
                    errors,
                    path.into(),
                    format!("bit slice expects integer, got {t:?}"),
                );
                None
            }
            None => None,
        },
        Expr::BytesInt { value, .. } => match child(value, "value", errors) {
            Some(ExprType::Bytes) => Some(ExprType::Integer),
            Some(t) => {
                type_error(
                    errors,
                    path.into(),
                    format!("byte decode expects bytes, got {t:?}"),
                );
                None
            }
            None => None,
        },
        Expr::BytesSlice { value, .. } => match child(value, "value", errors) {
            Some(ExprType::Bytes) => Some(ExprType::Bytes),
            Some(t) => {
                type_error(
                    errors,
                    path.into(),
                    format!("byte slice expects bytes, got {t:?}"),
                );
                None
            }
            None => None,
        },
        Expr::BytesEncodeSymbols { value, .. } => match child(value, "value", errors) {
            Some(ExprType::Bytes) => Some(ExprType::Bytes),
            Some(t) => {
                type_error(
                    errors,
                    path.into(),
                    format!("symbol encoder expects bytes, got {t:?}"),
                );
                None
            }
            None => None,
        },
        Expr::Crc { value, .. } => match child(value, "value", errors) {
            Some(ExprType::Bytes) => Some(ExprType::Integer),
            Some(t) => {
                type_error(errors, path.into(), format!("CRC expects bytes, got {t:?}"));
                None
            }
            None => None,
        },
        Expr::Unary { op, value } => {
            let ty = child(value, "value", errors)?;
            let expected = if *op == UnaryOp::Not {
                ExprType::Boolean
            } else {
                ExprType::Integer
            };
            if ty == expected {
                Some(expected)
            } else {
                type_error(
                    errors,
                    path.into(),
                    format!("unary {op:?} expects {expected:?}, got {ty:?}"),
                );
                None
            }
        }
        Expr::Binary { op, left, right } => {
            let l = child(left, "left", errors)?;
            let r = child(right, "right", errors)?;
            use BinaryOp::*;
            if matches!(op, Equal | NotEqual) {
                if l == r {
                    Some(ExprType::Boolean)
                } else {
                    type_error(
                        errors,
                        path.into(),
                        format!("comparison operands differ: {l:?} and {r:?}"),
                    );
                    None
                }
            } else if matches!(op, Less | LessEqual | Greater | GreaterEqual) {
                if l == ExprType::Integer && r == ExprType::Integer {
                    Some(ExprType::Boolean)
                } else {
                    type_error(
                        errors,
                        path.into(),
                        "ordered comparisons require integer operands",
                    );
                    None
                }
            } else if l == ExprType::Integer && r == ExprType::Integer {
                Some(ExprType::Integer)
            } else {
                type_error(
                    errors,
                    path.into(),
                    format!("arithmetic/bitwise operation requires integers, got {l:?} and {r:?}"),
                );
                None
            }
        }
        Expr::Select { condition, yes, no } => {
            let c = child(condition, "condition", errors)?;
            let y = child(yes, "yes", errors)?;
            let n = child(no, "no", errors)?;
            if c != ExprType::Boolean {
                type_error(errors, path.into(), "select condition must be boolean");
                None
            } else if y != n {
                type_error(
                    errors,
                    path.into(),
                    format!("select branches differ: {y:?} and {n:?}"),
                );
                None
            } else {
                Some(y)
            }
        }
    }
}

fn type_error(errors: &mut Vec<Diagnostic>, path: String, message: impl Into<String>) {
    errors.push(Diagnostic {
        path,
        message: message.into(),
    });
}

#[allow(clippy::too_many_arguments)]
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
            | Step::UartReadFrame { bus, .. }
            | Step::GpioSet { bus, .. }
            | Step::GpioPulse { bus, .. }
            | Step::GpioRead { bus, .. }
            | Step::AdcRead { bus, .. }
            | Step::PwmSet { bus, .. } => Some(bus.as_str()),
            Step::OneWireReadTemperature { bus, .. } | Step::TypecRead { bus, .. } => {
                Some(bus.as_str())
            }
            Step::SpiWriteExpr { bus, .. } => Some(bus.as_str()),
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
                            Step::Write { .. }
                                | Step::WriteExpr { .. }
                                | Step::Read { .. }
                                | Step::WriteRead { .. },
                            Bus::I2c { .. }
                        ) | (
                            Step::SpiTransfer { .. } | Step::SpiWriteExpr { .. },
                            Bus::Spi { .. }
                        ) | (
                            Step::CanSend { .. } | Step::CanReceive { .. },
                            Bus::Can { .. }
                        ) | (
                            Step::UartWrite { .. }
                                | Step::UartRead { .. }
                                | Step::UartReadFrame { .. },
                            Bus::Uart { .. }
                        ) | (
                            Step::GpioSet { .. } | Step::GpioPulse { .. } | Step::GpioRead { .. },
                            Bus::Gpio { .. }
                        ) | (Step::AdcRead { .. }, Bus::Adc { .. })
                            | (Step::PwmSet { .. }, Bus::Pwm { .. })
                            | (Step::OneWireReadTemperature { .. }, Bus::OneWire { .. })
                            | (Step::TypecRead { .. }, Bus::Typec { .. })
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
        let bus_ceiling = bus_ref.and_then(|id| buses.get(id).copied()).map_or(
            MAX_TRANSFER_BYTES,
            |bus| match bus {
                Bus::I2c { .. } => MAX_I2C_TRANSFER_BYTES,
                Bus::Spi { .. } => MAX_SPI_TRANSFER_BYTES,
                Bus::Uart { .. } => MAX_UART_TRANSFER_BYTES,
                Bus::Can { .. } => MAX_CAN_TRANSFER_BYTES,
                _ => MAX_TRANSFER_BYTES,
            },
        );
        let max_len = match step {
            Step::Write { data, .. }
            | Step::CanSend { data, .. }
            | Step::UartWrite { data, .. } => Some(data.len() as u64),
            Step::WriteExpr { max_length, .. } | Step::SpiWriteExpr { max_length, .. } => {
                Some(u64::from(*max_length))
            }
            Step::WriteRead {
                write, read_length, ..
            } => Some((write.len() as u64).max(u64::from(*read_length))),
            Step::Read { length, .. }
            | Step::CanReceive { length, .. }
            | Step::UartRead { length, .. } => Some(u64::from(*length)),
            Step::UartReadFrame {
                frame_length,
                max_scan_bytes,
                ..
            } => Some(u64::from(*frame_length).saturating_add(u64::from(*max_scan_bytes))),
            Step::SpiTransfer { tx, rx_length, .. } => {
                Some((tx.len() as u64).saturating_add(u64::from(*rx_length)))
            }
            _ => None,
        };
        if let Some(length) = max_len {
            let declared = u64::from(spec.limits.max_transfer_bytes);
            let effective = declared.min(u64::from(bus_ceiling));
            if length == 0 || length > effective {
                errors.push(Diagnostic {
                    path: p.clone(),
                    message: format!(
                        "transfer length {length} must be in 1..={effective} (declared max_transfer_bytes {declared}, bus ceiling {bus_ceiling})"
                    ),
                });
            }
        }
        if let Step::WriteExpr {
            data, max_length, ..
        }
        | Step::SpiWriteExpr {
            data, max_length, ..
        } = step
        {
            if let Some(bound) = static_bytes_bound(data) {
                if bound > *max_length as usize {
                    errors.push(Diagnostic { path: format!("{p}.data"), message: format!("statically bounded payload is {bound} bytes, exceeding max_length {max_length}") });
                }
            } else {
                errors.push(Diagnostic {
                    path: format!("{p}.data"),
                    message:
                        "dynamic bus write expression must have a statically bounded byte length"
                            .into(),
                });
            }
        }
        if let Step::CanSend {
            bus,
            id,
            data,
            fd,
            brs,
        } = step
        {
            if *id > 0x1fff_ffff || data.len() > 64 {
                errors.push(Diagnostic {
                    path: p.clone(),
                    message: "CAN id or payload is out of range".into(),
                });
            }
            let data_bitrate = buses.get(bus.as_str()).and_then(|binding| match binding {
                Bus::Can { data_bitrate, .. } => *data_bitrate,
                _ => None,
            });
            if *fd && data_bitrate.is_none() {
                errors.push(Diagnostic {
                    path: format!("{p}.fd"),
                    message: "CAN-FD operation requires a bus data_bitrate".into(),
                });
            }
            if !*fd && data.len() > 8 {
                errors.push(Diagnostic {
                    path: format!("{p}.data"),
                    message: "classic CAN payload cannot exceed 8 bytes".into(),
                });
            }
            if *fd && !can_fd_payload_length(data.len()) {
                errors.push(Diagnostic {
                    path: format!("{p}.data"),
                    message: "CAN-FD payload length must be 0..=8 or one of 12, 16, 20, 24, 32, 48, 64 bytes".into(),
                });
            }
            if *brs && !*fd {
                errors.push(Diagnostic {
                    path: format!("{p}.brs"),
                    message: "bit-rate switching requires a CAN-FD send".into(),
                });
            }
        }
        if let Step::CanReceive {
            bus,
            filter,
            length,
            timeout_ms,
            fd,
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
            let data_bitrate = buses.get(bus.as_str()).and_then(|binding| match binding {
                Bus::Can { data_bitrate, .. } => *data_bitrate,
                _ => None,
            });
            if *fd && data_bitrate.is_none() {
                errors.push(Diagnostic {
                    path: format!("{p}.fd"),
                    message: "CAN-FD operation requires a bus data_bitrate".into(),
                });
            }
            if !*fd && *length > 8 {
                errors.push(Diagnostic {
                    path: format!("{p}.length"),
                    message: "classic CAN receive length cannot exceed 8 bytes".into(),
                });
            }
        }
        if let Step::UartRead { timeout_ms, .. }
        | Step::UartReadFrame { timeout_ms, .. }
        | Step::CanReceive { timeout_ms, .. } = step
        {
            if *timeout_ms == 0 {
                errors.push(Diagnostic {
                    path: p.clone(),
                    message: "timeout must be positive".into(),
                });
            }
        }
        if let Step::UartReadFrame {
            sync_prefix,
            frame_length,
            max_scan_bytes,
            ..
        } = step
        {
            if sync_prefix.is_empty() || sync_prefix.len() > 64 {
                errors.push(Diagnostic {
                    path: format!("{p}.sync_prefix"),
                    message: "UART frame sync prefix must contain 1..=64 bytes".into(),
                });
            }
            if *frame_length == 0 || sync_prefix.len() > *frame_length as usize {
                errors.push(Diagnostic {
                    path: format!("{p}.frame_length"),
                    message:
                        "UART frame length must be positive and at least the sync prefix length"
                            .into(),
                });
            }
            if *max_scan_bytes == 0 || *max_scan_bytes > 65_536 {
                errors.push(Diagnostic {
                    path: format!("{p}.max_scan_bytes"),
                    message: "UART frame scan limit must be in 1..=65536 bytes".into(),
                });
            }
            if u64::from(*max_scan_bytes).saturating_add(u64::from(*frame_length)) > 65_536 {
                errors.push(Diagnostic {
                    path: p.clone(),
                    message: "UART scan plus frame length cannot exceed 65536 bytes".into(),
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
        if let Step::OneWireReadTemperature { rom_id, .. } = step {
            if !valid_onewire_rom_id(rom_id) {
                errors.push(Diagnostic {
                    path: format!("{p}.rom_id"),
                    message:
                        "1-Wire ROM id must be exactly FF-IIIIIIIIIIII with hexadecimal digits"
                            .into(),
                });
            }
        }
        match step {
            Step::Delay { milliseconds } => {
                *delay = delay.saturating_add(u64::from(*milliseconds).saturating_mul(multiplier));
            }
            Step::GpioPulse { duration_ms, .. } => {
                if !(MIN_GPIO_PULSE_MS..=MAX_GPIO_PULSE_MS).contains(duration_ms) {
                    errors.push(Diagnostic {
                        path: format!("{p}.duration_ms"),
                        message: format!(
                            "GPIO pulse duration must be in {MIN_GPIO_PULSE_MS}..={MAX_GPIO_PULSE_MS} milliseconds"
                        ),
                    });
                }
                *delay = delay.saturating_add(u64::from(*duration_ms).saturating_mul(multiplier));
            }
            _ => {}
        }
        if let Step::Repeat {
            count: n,
            steps: children,
        } = step
        {
            let effective_max_repeat = spec.limits.max_repeat_count.min(MAX_REPEAT_COUNT);
            if *n == 0 || *n > effective_max_repeat {
                errors.push(Diagnostic {
                    path: format!("{p}.count"),
                    message: format!(
                        "repeat count {n} must be in 1..={effective_max_repeat} (declared max_repeat_count {}, absolute ceiling {MAX_REPEAT_COUNT})",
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
            Step::WriteExpr { data, .. } | Step::SpiWriteExpr { data, .. } => {
                validate_expr(
                    data,
                    &format!("{p}.data"),
                    1,
                    limits.max_expression_depth,
                    errors,
                );
            }
            Step::Read { into, .. }
            | Step::WriteRead { into, .. }
            | Step::SpiTransfer { into, .. }
            | Step::CanReceive { into, .. }
            | Step::UartRead { into, .. }
            | Step::UartReadFrame { into, .. }
            | Step::GpioRead { into, .. }
            | Step::AdcRead { into, .. } => {
                check_id(into, &format!("{p}.into"), errors);
                vars.insert(into.clone());
            }
            Step::OneWireReadTemperature { into, .. } => {
                check_id(into, &format!("{p}.into"), errors);
                vars.insert(into.clone());
            }
            Step::TypecRead { into, .. } => {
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

fn static_bytes_bound(expr: &Expr) -> Option<usize> {
    match expr {
        Expr::IntegerToBytes { width, .. } => Some(*width as usize),
        Expr::BytesEncodeSymbols {
            max_input_bytes,
            suffix_length,
            ..
        } => (*max_input_bytes as usize)
            .checked_mul(8)?
            .checked_add(*suffix_length as usize),
        Expr::BytesConcat { values } => values.iter().try_fold(0usize, |sum, value| {
            sum.checked_add(static_bytes_bound(value)?)
        }),
        _ => None,
    }
}

fn valid_onewire_rom_id(raw: &str) -> bool {
    raw.len() == 15
        && raw.as_bytes()[2] == b'-'
        && raw
            .as_bytes()
            .iter()
            .enumerate()
            .all(|(index, byte)| index == 2 || byte.is_ascii_hexdigit())
}

fn can_fd_payload_length(length: usize) -> bool {
    length <= 8 || matches!(length, 12 | 16 | 20 | 24 | 32 | 48 | 64)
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
        Expr::BytesConcat { values } => {
            for value in values {
                validate_expr(value, path, depth + 1, max_depth, errors);
            }
        }
        Expr::IntegerToBytes { value, width, .. } => {
            if *width == 0 || *width > 8 {
                errors.push(Diagnostic {
                    path: path.into(),
                    message: "integer byte width must be 1..=8".into(),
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
        Expr::BytesEncodeSymbols {
            value,
            group_size,
            byte_order,
            max_input_bytes,
            suffix_length,
            ..
        } => {
            let valid_group = (1..=16).contains(group_size);
            if !valid_group {
                errors.push(Diagnostic {
                    path: path.into(),
                    message: "symbol encoder group_size must be in 1..=16".into(),
                });
            }
            if *max_input_bytes == 0 || *max_input_bytes > 65_536 {
                errors.push(Diagnostic {
                    path: path.into(),
                    message: "symbol encoder max_input_bytes must be in 1..=65536".into(),
                });
            }
            if *suffix_length > 65_536 {
                errors.push(Diagnostic {
                    path: path.into(),
                    message: "symbol encoder suffix_length exceeds 65536".into(),
                });
            }
            if valid_group {
                let expected: BTreeSet<u8> = (0..*group_size).collect();
                let actual: BTreeSet<u8> = byte_order.iter().copied().collect();
                if byte_order.len() != usize::from(*group_size)
                    || actual.len() != byte_order.len()
                    || actual != expected
                {
                    errors.push(Diagnostic {
                        path: path.into(),
                        message: "symbol encoder byte_order must be a unique permutation of 0..group_size".into(),
                    });
                }
                if !max_input_bytes.is_multiple_of(u32::from(*group_size)) {
                    errors.push(Diagnostic {
                        path: path.into(),
                        message: "symbol encoder max_input_bytes must contain complete groups"
                            .into(),
                    });
                }
            }
            if static_bytes_bound(value).is_some_and(|length| length > *max_input_bytes as usize) {
                errors.push(Diagnostic {
                    path: path.into(),
                    message: "symbol encoder input exceeds max_input_bytes".into(),
                });
            }
            if (*max_input_bytes as usize)
                .checked_mul(8)
                .and_then(|length| length.checked_add(*suffix_length as usize))
                .is_none_or(|length| length > 1_048_576)
            {
                errors.push(Diagnostic {
                    path: path.into(),
                    message: "symbol encoder output size exceeds the 1 MiB IR ceiling".into(),
                });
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
        Expr::Const { .. } | Expr::Bool { .. } => {}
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
