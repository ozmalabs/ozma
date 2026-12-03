// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Execute one compiled device-IR artifact without starting the node daemon.
//!
//! This is intentionally a small distribution-side runner.  It never discovers
//! buses or serial devices: every physical resource comes from an explicit
//! allowlist and every logical IR binding comes from an explicit map.

use clap::Parser;
use ozma_device_ir::{Bus, CompiledArtifact, Value};
use ozma_node::buses::{BusConfig, DEFAULT_MAX_CAN_FRAMES};
use ozma_node::device_ir_runtime::{DeviceIrRuntime, DeviceIrValues};
use ozma_node::device_registry::{load_artifact_file_with_policy, DeviceTrustPolicy};
use ozma_node::serial::{SerialConfig, SerialFlowControl, SerialParity, SerialService};
use serde_json::{json, Value as JsonValue};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Parser)]
#[command(
    name = "ozma-device-run",
    about = "Run one compiled Ozma device-IR artifact through explicitly allowlisted resources"
)]
struct Args {
    /// Compiled artifact JSON. May also be supplied as the final positional argument.
    #[arg(long = "artifact", alias = "device-ir-artifact", value_name = "PATH")]
    artifact: Option<PathBuf>,

    /// Compiled artifact JSON (positional form).
    #[arg(value_name = "ARTIFACT")]
    artifact_positional: Option<PathBuf>,

    /// Exact I²C BUS:ADDR allowlist (repeatable or comma-separated).
    #[arg(long, value_name = "BUS:ADDR", value_delimiter = ',')]
    i2c_allow: Vec<String>,

    /// Trusted device IR signing key
    /// (KEY_ID=64-hex-public-key[@not-before[@not-after]], repeatable).
    #[arg(long = "device-ir-trusted-key", value_name = "KEY_ID=HEX")]
    device_ir_trusted_keys: Vec<String>,

    /// Revoke a device IR signer key id even if it is still trusted (repeatable).
    #[arg(long = "device-ir-revoked-key", value_name = "KEY_ID")]
    device_ir_revoked_keys: Vec<String>,

    /// Revoke one 128-hex device IR signature (repeatable).
    #[arg(long = "device-ir-revoked-signature", value_name = "HEX")]
    device_ir_revoked_signatures: Vec<String>,

    /// Reject unsigned device IR artifacts.
    #[arg(long = "device-ir-require-signature")]
    device_ir_require_signature: bool,

    /// Exact SPI /dev/spidevX.Y allowlist (repeatable or comma-separated).
    #[arg(long, value_name = "/dev/spidevX.Y", value_delimiter = ',')]
    spi_allow: Vec<String>,

    /// Bind an IR I²C ID to a physical bus number (ID:BUS).
    #[arg(
        long = "i2c-map",
        alias = "i2c-bind",
        value_name = "ID:BUS",
        value_delimiter = ','
    )]
    i2c_map: Vec<String>,

    /// Bind an IR SPI ID to an explicitly allowlisted device node (ID:PATH).
    #[arg(
        long = "spi-map",
        alias = "spi-bind",
        value_name = "ID:PATH",
        value_delimiter = ','
    )]
    spi_map: Vec<String>,

    /// Exact GPIO CHIP:LINE[:input|output] allowlist.
    #[arg(long, value_name = "CHIP:LINE", value_delimiter = ',')]
    gpio_allow: Vec<String>,

    /// Exact CAN interface allowlist.
    #[arg(long, value_name = "IFACE", value_delimiter = ',')]
    can_allow: Vec<String>,

    /// CAN interfaces allowed to send (each must also be in --can-allow).
    #[arg(long, value_name = "IFACE", value_delimiter = ',')]
    can_send_allow: Vec<String>,

    /// Exact IIO DEVICE:CHANNEL allowlist.
    #[arg(long, value_name = "DEVICE:CHANNEL", value_delimiter = ',')]
    iio_allow: Vec<String>,

    /// Optional IIO sysfs root for staging/tests.
    #[arg(long, value_name = "PATH")]
    iio_root: Option<String>,

    /// Exact PWM CHIP:CHANNEL[:export] allowlist.
    #[arg(long, value_name = "CHIP:CHANNEL", value_delimiter = ',')]
    pwm_allow: Vec<String>,

    /// Optional PWM sysfs root for staging/tests.
    #[arg(long, value_name = "PATH")]
    pwm_root: Option<String>,

    /// Exact DDC BUS:ADDR allowlist (also requires the I²C allowlist entry).
    #[arg(long, value_name = "BUS:ADDR", value_delimiter = ',')]
    ddc_allow: Vec<String>,

    /// Enable SMBus PEC for I²C transactions.
    #[arg(long)]
    i2c_pec: bool,

    /// Read-only 1-Wire sysfs root. Supplying the flag without a value uses
    /// the kernel default root.
    #[arg(long, value_name = "ROOT", num_args = 0..=1, default_missing_value = "true")]
    onewire: Option<String>,

    /// Maximum transfer size passed to BusConfig::from_cli_all.
    #[arg(long, default_value_t = 4096)]
    bus_max_transfer_bytes: usize,

    /// Maximum SMBus block size passed to BusConfig::from_cli_all.
    #[arg(long, default_value_t = 32)]
    bus_max_block_bytes: usize,

    /// Maximum allowlisted resources passed to BusConfig::from_cli_all.
    #[arg(long, default_value_t = 64)]
    bus_max_devices: usize,

    /// Maximum retained CAN frames per interface.
    #[arg(long, default_value_t = DEFAULT_MAX_CAN_FRAMES)]
    can_max_frames: usize,

    /// Bind an IR UART ID to an operator-owned serial path (ID:PATH).
    #[arg(
        long = "uart-map",
        alias = "uart-bind",
        value_name = "ID:PATH",
        value_delimiter = ','
    )]
    uart_map: Vec<String>,

    /// Operator-owned serial path for an artifact with exactly one UART
    /// binding. Use --uart-map when the artifact has multiple UARTs.
    #[arg(long, value_name = "PATH")]
    serial_device: Option<PathBuf>,

    /// UART read timeout used when constructing mapped SerialService instances.
    #[arg(long, default_value_t = 100)]
    uart_timeout_ms: u64,

    /// UART flow control: none, rtscts, or xonxoff.
    #[arg(long, default_value = "none")]
    uart_flow_control: String,

    /// Run `sample`, or a named control phase. `control:NAME` is accepted too.
    #[arg(long, default_value = "sample", value_name = "PHASE")]
    phase: String,

    /// Alternate spelling for `--phase NAME` when invoking a named control.
    #[arg(long, value_name = "NAME", conflicts_with = "phase")]
    control: Option<String>,

    /// JSON object of control parameters (integer/bool values; byte values as hex strings).
    #[arg(long, value_name = "JSON", default_value = "{}")]
    control_params: String,
}

fn main() {
    if let Err(error) = run() {
        eprintln!("ozma-device-run: {error}");
        std::process::exit(2);
    }
}

fn run() -> Result<(), String> {
    let args = Args::parse();
    let artifact_path = args
        .artifact
        .clone()
        .or(args.artifact_positional.clone())
        .ok_or_else(|| "missing artifact; pass --artifact PATH or ARTIFACT".to_owned())?;
    let trust_policy = if args.device_ir_trusted_keys.is_empty()
        && args.device_ir_revoked_keys.is_empty()
        && args.device_ir_revoked_signatures.is_empty()
        && !args.device_ir_require_signature
    {
        DeviceTrustPolicy::from_env()
            .map_err(|error| format!("invalid device IR trust configuration: {error}"))?
    } else {
        DeviceTrustPolicy::from_cli(
            &args.device_ir_trusted_keys,
            &args.device_ir_revoked_keys,
            &args.device_ir_revoked_signatures,
            args.device_ir_require_signature,
        )?
    };
    let artifact = load_artifact_file_with_policy(&artifact_path, &trust_policy)?;

    let bus_config = BusConfig::from_cli_all(
        args.onewire.as_deref(),
        &args.i2c_allow,
        &args.spi_allow,
        &args.gpio_allow,
        &args.can_allow,
        &args.can_send_allow,
        &args.iio_allow,
        args.iio_root.as_deref(),
        &args.pwm_allow,
        args.pwm_root.as_deref(),
        &args.ddc_allow,
        args.i2c_pec,
        args.bus_max_transfer_bytes,
        args.bus_max_block_bytes,
        args.bus_max_devices,
        args.can_max_frames,
    )
    .map_err(|error| format!("invalid bus configuration: {error}"))?;

    let i2c_map = parse_i2c_maps(&args.i2c_map)?;
    let spi_map = parse_spi_maps(&args.spi_map)?;
    let uart_map = effective_uart_maps(&artifact, &args)?;
    validate_maps(&artifact, &bus_config, &i2c_map, &spi_map, &uart_map)?;
    let bus_state = ozma_node::buses::BusState::new(bus_config)
        .map_err(|error| format!("failed to construct bus state: {error}"))?;

    let (serial_services, serial_paths) = build_uart_services(&artifact, &args, &uart_map)?;
    let runtime = DeviceIrRuntime::new(&artifact, bus_state, i2c_map, spi_map)
        .map_err(|error| error.to_string())?
        .with_serial_services(serial_services);

    let phase = args
        .control
        .map(|name| format!("control:{name}"))
        .unwrap_or(args.phase);
    let control_params = parse_control_params(&args.control_params)?;
    let execution = execute_phase(&runtime, &artifact, &phase, control_params);

    // SerialService has an explicit stop operation and does not rely on a
    // destructor to join its reader thread. Keep the services alive through
    // the execution above, then stop each one before returning.
    for service in serial_paths {
        service.stop();
    }
    let (phase_name, values) = execution?;
    let output = render_outputs(&artifact, &values, &phase_name);
    println!(
        "{}",
        serde_json::to_string_pretty(&output).map_err(|error| error.to_string())?
    );
    Ok(())
}

fn parse_i2c_maps(entries: &[String]) -> Result<BTreeMap<String, u16>, String> {
    let mut mappings = BTreeMap::new();
    for raw in entries {
        let (id, bus) = raw
            .split_once(':')
            .ok_or_else(|| format!("invalid --i2c-map {raw:?}; expected ID:BUS"))?;
        if id.trim().is_empty() {
            return Err(format!("invalid --i2c-map {raw:?}; logical ID is empty"));
        }
        let bus = bus.trim().parse::<u16>().map_err(|_| {
            format!("invalid --i2c-map {raw:?}; bus must be an unsigned 16-bit number")
        })?;
        if mappings.insert(id.trim().to_owned(), bus).is_some() {
            return Err(format!(
                "duplicate --i2c-map for logical ID `{}`",
                id.trim()
            ));
        }
    }
    Ok(mappings)
}

fn parse_spi_maps(entries: &[String]) -> Result<BTreeMap<String, String>, String> {
    let mut mappings = BTreeMap::new();
    for raw in entries {
        let (id, path) = raw
            .split_once(':')
            .ok_or_else(|| format!("invalid --spi-map {raw:?}; expected ID:PATH"))?;
        let id = id.trim();
        let path = path.trim();
        if id.is_empty() || path.is_empty() {
            return Err(format!(
                "invalid --spi-map {raw:?}; ID and PATH are required"
            ));
        }
        if mappings.insert(id.to_owned(), path.to_owned()).is_some() {
            return Err(format!("duplicate --spi-map for logical ID `{id}`"));
        }
    }
    Ok(mappings)
}

fn effective_uart_maps(artifact: &CompiledArtifact, args: &Args) -> Result<Vec<String>, String> {
    if args.serial_device.is_some() && !args.uart_map.is_empty() {
        return Err("--serial-device and --uart-map are mutually exclusive".to_owned());
    }
    if !args.uart_map.is_empty() {
        return Ok(args.uart_map.clone());
    }
    let Some(path) = &args.serial_device else {
        return Ok(Vec::new());
    };
    let uart_ids = artifact
        .spec
        .buses
        .iter()
        .filter(|binding| matches!(binding.bus, Bus::Uart { .. }))
        .map(|binding| binding.id.as_str())
        .collect::<Vec<_>>();
    if uart_ids.len() != 1 {
        return Err(format!(
            "--serial-device requires exactly one UART binding; artifact declares {} (use --uart-map ID:PATH)",
            uart_ids.len()
        ));
    }
    Ok(vec![format!("{}:{}", uart_ids[0], path.display())])
}

fn validate_maps(
    artifact: &CompiledArtifact,
    config: &BusConfig,
    i2c_map: &BTreeMap<String, u16>,
    spi_map: &BTreeMap<String, String>,
    uart_map: &[String],
) -> Result<(), String> {
    let mut expected_i2c = BTreeSet::new();
    let mut expected_spi = BTreeSet::new();
    let mut expected_uart = BTreeSet::new();
    for binding in &artifact.spec.buses {
        match &binding.bus {
            Bus::I2c { address, ten_bit } => {
                let bus = *i2c_map.get(&binding.id).ok_or_else(|| {
                    format!(
                        "missing I²C map for logical ID `{}`; pass --i2c-map {}:BUS",
                        binding.id, binding.id
                    )
                })?;
                if !config.i2c.allows_target(bus, *address, *ten_bit) {
                    return Err(format!(
                        "I²C binding `{}` resolves to {bus}:0x{address:x}, which is not in --i2c-allow",
                        binding.id
                    ));
                }
                expected_i2c.insert(binding.id.as_str());
            }
            Bus::Spi { .. } => {
                let path = spi_map.get(&binding.id).ok_or_else(|| {
                    format!(
                        "missing SPI map for logical ID `{}`; pass --spi-map {}:PATH",
                        binding.id, binding.id
                    )
                })?;
                if !config.spi.allows(Path::new(path)) {
                    return Err(format!(
                        "SPI binding `{}` resolves to `{path}`, which is not in --spi-allow",
                        binding.id
                    ));
                }
                expected_spi.insert(binding.id.as_str());
            }
            Bus::Uart { .. } => {
                expected_uart.insert(binding.id.as_str());
            }
            _ => {}
        }
    }
    reject_unknown_maps(i2c_map.keys(), &expected_i2c, "I²C")?;
    reject_unknown_maps(spi_map.keys(), &expected_spi, "SPI")?;
    let mut uart_ids = BTreeSet::new();
    for entry in uart_map {
        let (id, path) = entry
            .split_once(':')
            .ok_or_else(|| "invalid --uart-map; expected ID:PATH".to_owned())?;
        if id.trim().is_empty() || path.trim().is_empty() {
            return Err(format!(
                "invalid --uart-map {entry:?}; ID and PATH are required"
            ));
        }
        if !uart_ids.insert(id.trim().to_owned()) {
            return Err(format!(
                "duplicate --uart-map for logical ID `{}`",
                id.trim()
            ));
        }
    }
    reject_unknown_maps(uart_ids.iter(), &expected_uart, "UART")?;
    for id in &expected_uart {
        if !uart_ids.contains(*id) {
            return Err(format!(
                "missing UART map for logical ID `{id}`; pass --uart-map {id}:PATH"
            ));
        }
    }
    Ok(())
}

fn reject_unknown_maps<'a, I>(keys: I, expected: &BTreeSet<&str>, kind: &str) -> Result<(), String>
where
    I: IntoIterator<Item = &'a String>,
{
    for key in keys {
        if !expected.contains(key.as_str()) {
            return Err(format!(
                "{kind} map refers to unknown artifact binding `{key}`"
            ));
        }
    }
    Ok(())
}

fn build_uart_services(
    artifact: &CompiledArtifact,
    args: &Args,
    uart_map: &[String],
) -> Result<(BTreeMap<String, SerialService>, Vec<SerialService>), String> {
    if uart_map.is_empty() {
        return Ok((BTreeMap::new(), Vec::new()));
    }
    let flow_control = args
        .uart_flow_control
        .parse::<SerialFlowControl>()
        .map_err(|error| format!("invalid --uart-flow-control: {error}"))?;
    let mut services = BTreeMap::new();
    let mut owned = Vec::new();
    for raw in uart_map {
        let (id, path) = raw
            .split_once(':')
            .ok_or_else(|| format!("invalid --uart-map {raw:?}; expected ID:PATH"))?;
        let id = id.trim();
        let path = PathBuf::from(path.trim());
        let binding = artifact
            .spec
            .buses
            .iter()
            .find(|binding| binding.id == id)
            .ok_or_else(|| format!("UART map refers to unknown artifact binding `{id}`"))?;
        let Bus::Uart {
            baud,
            data_bits,
            parity,
            stop_bits,
            ..
        } = binding.bus
        else {
            return Err(format!("artifact binding `{id}` is not UART"));
        };
        let parity = match parity {
            ozma_device_ir::Parity::None => SerialParity::None,
            ozma_device_ir::Parity::Even => SerialParity::Even,
            ozma_device_ir::Parity::Odd => SerialParity::Odd,
        };
        let mut config = SerialConfig::new(
            path,
            baud,
            data_bits,
            parity,
            stop_bits,
            Duration::from_millis(args.uart_timeout_ms),
        )
        .map_err(|error| format!("invalid UART configuration for `{id}`: {error}"))?;
        config.flow_control = flow_control;
        config.validate().map_err(|error| error.to_string())?;
        let service = SerialService::new(config);
        service
            .start()
            .map_err(|error| format!("failed to open UART `{id}`: {error}"))?;
        services.insert(id.to_owned(), service.clone());
        owned.push(service);
    }
    Ok((services, owned))
}

fn execute_phase(
    runtime: &DeviceIrRuntime,
    artifact: &CompiledArtifact,
    phase: &str,
    control_params: BTreeMap<String, Value>,
) -> Result<(String, DeviceIrValues), String> {
    runtime
        .initialize()
        .map_err(|error| format!("initialize phase failed: {error}"))?;
    if phase == "sample" {
        return runtime
            .sample()
            .map(|values| (phase.to_owned(), values))
            .map_err(|error| format!("sample phase failed: {error}"));
    }
    let name = phase.strip_prefix("control:").unwrap_or(phase);
    if name.is_empty() {
        return Err("control phase name is empty".to_owned());
    }
    if !artifact.spec.program.controls.contains_key(name) {
        return Err(format!(
            "control phase `{name}` is not declared in the artifact"
        ));
    }
    runtime
        .control_with_params(name, control_params)
        .map(|values| (format!("control:{name}"), values))
        .map_err(|error| format!("control phase `{name}` failed: {error}"))
}

fn parse_control_params(raw: &str) -> Result<BTreeMap<String, Value>, String> {
    let object: serde_json::Map<String, JsonValue> = serde_json::from_str(raw)
        .map_err(|error| format!("invalid --control-params JSON: {error}"))?;
    object
        .into_iter()
        .map(|(key, value)| {
            let value = match value {
                JsonValue::Bool(value) => Value::Boolean(value),
                JsonValue::Number(value) => Value::Integer(
                    value
                        .as_i64()
                        .ok_or_else(|| format!("parameter `{key}` must be an integer"))?,
                ),
                JsonValue::String(value) => Value::Bytes(
                    decode_hex(&value)
                        .ok_or_else(|| format!("parameter `{key}` must be hex bytes"))?,
                ),
                _ => {
                    return Err(format!(
                        "parameter `{key}` must be boolean, integer, or hex bytes"
                    ))
                }
            };
            Ok((key, value))
        })
        .collect()
}

fn decode_hex(value: &str) -> Option<Vec<u8>> {
    if !value.len().is_multiple_of(2) {
        return None;
    }
    (0..value.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&value[index..index + 2], 16).ok())
        .collect()
}

fn render_outputs(artifact: &CompiledArtifact, values: &DeviceIrValues, phase: &str) -> JsonValue {
    let outputs = values
        .iter()
        .filter_map(|(id, value)| {
            let declared = artifact
                .spec
                .outputs
                .iter()
                .find(|output| output.id == *id)?;
            Some((
                id.clone(),
                json!({
                    "kind": output_kind_name(&declared.kind),
                    "unit": declared.unit,
                    "type": value_type(value),
                    "value": json_value(value),
                    "decimal_places": declared.decimal_places,
                    "range": declared.range,
                }),
            ))
        })
        .collect::<serde_json::Map<_, _>>();
    json!({
        "device_id": artifact.device_id,
        "phase": phase,
        "outputs": outputs,
    })
}

fn output_kind_name(kind: &ozma_device_ir::OutputKind) -> &'static str {
    match kind {
        ozma_device_ir::OutputKind::Sensor => "sensor",
        ozma_device_ir::OutputKind::BinarySensor => "binary_sensor",
        ozma_device_ir::OutputKind::AnalogInput => "analog_input",
        ozma_device_ir::OutputKind::DigitalOutput => "digital_output",
        ozma_device_ir::OutputKind::PwmOutput => "pwm_output",
        ozma_device_ir::OutputKind::Led => "led",
        ozma_device_ir::OutputKind::Actuator => "actuator",
        ozma_device_ir::OutputKind::CanSignal => "can_signal",
        ozma_device_ir::OutputKind::State => "state",
    }
}

fn value_type(value: &Value) -> &'static str {
    match value {
        Value::Integer(_) => "integer",
        Value::Boolean(_) => "boolean",
        Value::Bytes(_) => "bytes",
    }
}

fn json_value(value: &Value) -> JsonValue {
    match value {
        Value::Integer(value) => json!(value),
        Value::Boolean(value) => json!(value),
        Value::Bytes(value) => json!(value
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()),
    }
}
