// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Generic sensor-provider bridge for validated device IR programs.
//!
//! This adapter supports explicit I²C and 1-Wire sensor bindings and
//! sensor-like outputs through the legacy `ExpansionSensor` interface.

use crate::buses::{device_ir::DeviceRunner, BusState};
use crate::expansion_sensors::{ExpansionSensor, HISTORY_CAPACITY};
use crate::serial::{SerialParity, SerialService};
use ozma_device_ir::{Bus, CompiledArtifact, Output, OutputKind, Parity, Value as IrValue};
use serde_json::{Map, Number, Value};
use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAX_EXACT_JSON_INTEGER: i64 = 9_007_199_254_740_991;

#[derive(Clone)]
struct Reading {
    values: Map<String, Value>,
    units: Map<String, Value>,
    timestamp: f64,
}

struct State {
    runner: DeviceRunner,
    initialized: bool,
    startup_control: Option<(String, BTreeMap<String, IrValue>)>,
    startup_control_done: bool,
    latest: Option<Reading>,
    latest_sample_succeeded: bool,
    history: VecDeque<Reading>,
}

/// Runs a compiled IR sensor through Ozma's allowlisted bus service and exposes
/// its declared output names and units through the existing sensor API.
pub struct DeviceIrSensor {
    address: Option<u8>,
    sensor_id: String,
    device_id: String,
    sampling_interval: Duration,
    outputs: BTreeMap<String, Output>,
    provider_evidence: Option<Value>,
    state: Mutex<State>,
}

impl DeviceIrSensor {
    /// Bind one UART artifact to the operator-configured serial service.
    /// The declared line settings must match, and reads retain the existing
    /// serial-buffer and IR timeout/length bounds.
    pub fn on_uart_service(
        artifact: &CompiledArtifact,
        bus_state: BusState,
        binding_id: &str,
        service: SerialService,
    ) -> Result<Self, String> {
        if artifact.spec.buses.len() != 1 {
            return Err("UART sensor provider requires exactly one UART binding".into());
        }
        let binding = &artifact.spec.buses[0];
        let Bus::Uart {
            baud,
            data_bits,
            parity,
            stop_bits,
            ..
        } = &binding.bus
        else {
            return Err("UART sensor provider requires a UART binding".into());
        };
        if binding.id != binding_id {
            return Err(format!(
                "UART sensor binding ID `{binding_id}` does not match artifact binding `{}`",
                binding.id
            ));
        }
        let line = service.status().line;
        let expected_parity = match parity {
            Parity::None => SerialParity::None,
            Parity::Even => SerialParity::Even,
            Parity::Odd => SerialParity::Odd,
        };
        if line.baud_rate != *baud
            || line.data_bits != *data_bits
            || line.parity != expected_parity
            || line.stop_bits != *stop_bits
        {
            return Err(format!(
                "UART binding `{binding_id}` line settings do not match the operator-configured serial service"
            ));
        }
        let runner = DeviceRunner::new(artifact, bus_state, BTreeMap::new())
            .map_err(|error| error.to_string())?
            .with_serial_services(BTreeMap::from([(binding_id.to_owned(), service)]));
        Self::with_runner(
            artifact,
            runner,
            None,
            format!("{}-{binding_id}", artifact.device_id),
        )
    }

    /// Bind an artifact containing exactly one I²C bus and one UART bus to
    /// explicit node services. Both maps, the I²C allowlist, and the serial
    /// line configuration are verified before the persistent runner is built.
    pub fn on_i2c_uart_service(
        artifact: &CompiledArtifact,
        bus_state: BusState,
        i2c_bindings: BTreeMap<String, (u16, Option<u16>)>,
        uart_binding_id: &str,
        service: SerialService,
    ) -> Result<Self, String> {
        if artifact.spec.buses.len() != 2 {
            return Err("mixed I²C/UART sensor requires exactly one I²C and one UART binding".into());
        }
        let mut i2c_binding = None;
        let mut uart_binding = None;
        for binding in &artifact.spec.buses {
            match &binding.bus {
                Bus::I2c { address, ten_bit } if i2c_binding.is_none() => {
                    i2c_binding = Some((binding.id.as_str(), *address, *ten_bit));
                }
                Bus::Uart { .. } if uart_binding.is_none() => {
                    uart_binding = Some(binding);
                }
                _ => {
                    return Err(
                        "mixed I²C/UART sensor requires exactly one I²C and one UART binding".into(),
                    )
                }
            }
        }
        let (i2c_id, declared_address, ten_bit) =
            i2c_binding.ok_or_else(|| "mixed sensor artifact has no I²C binding".to_owned())?;
        let uart_binding =
            uart_binding.ok_or_else(|| "mixed sensor artifact has no UART binding".to_owned())?;
        if i2c_bindings.len() != 1 || !i2c_bindings.contains_key(i2c_id) {
            return Err(format!("I²C map must contain only artifact binding `{i2c_id}`"));
        }
        if uart_binding.id != uart_binding_id {
            return Err(format!(
                "UART map ID `{uart_binding_id}` does not match artifact binding `{}`",
                uart_binding.id
            ));
        }
        let Bus::Uart {
            baud,
            data_bits,
            parity,
            stop_bits,
            ..
        } = &uart_binding.bus
        else {
            return Err("mixed sensor artifact UART binding has an invalid bus kind".into());
        };
        let line = service.status().line;
        let expected_parity = match parity {
            Parity::None => SerialParity::None,
            Parity::Even => SerialParity::Even,
            Parity::Odd => SerialParity::Odd,
        };
        if line.baud_rate != *baud
            || line.data_bits != *data_bits
            || line.parity != expected_parity
            || line.stop_bits != *stop_bits
        {
            return Err(format!(
                "UART binding `{uart_binding_id}` line settings do not match the operator-configured serial service"
            ));
        }

        let (bus_number, address_override) = i2c_bindings[i2c_id];
        let address = address_override.unwrap_or(declared_address);
        if !bus_state
            .config()
            .i2c
            .allows_target(bus_number, address, ten_bit)
        {
            return Err(format!(
                "device IR I²C target 0x{address:x} is not allowlisted on bus {bus_number}; add --i2c-allow {bus_number}:0x{address:x}"
            ));
        }
        let address = u8::try_from(address)
            .map_err(|_| "ExpansionSensor adapter requires an 8-bit I²C address".to_owned())?;
        let i2c_bus_numbers = BTreeMap::from([(i2c_id.to_owned(), bus_number)]);
        let i2c_addresses = address_override
            .map(|address| BTreeMap::from([(i2c_id.to_owned(), address)]))
            .unwrap_or_default();
        let runner = DeviceRunner::new(artifact, bus_state, i2c_bus_numbers)
            .map_err(|error| error.to_string())?
            .with_i2c_addresses(i2c_addresses)
            .with_serial_services(BTreeMap::from([(uart_binding_id.to_owned(), service)]));
        Self::with_runner(
            artifact,
            runner,
            Some(address),
            format!("{}-{address:02x}-{uart_binding_id}", artifact.device_id),
        )
    }

    /// Parse and validate typed parameters for one artifact-declared startup
    /// control. Values use JSON integers, booleans, and byte arrays.
    pub fn parse_startup_control_params(
        artifact: &CompiledArtifact,
        control: &str,
        params_json: &str,
    ) -> Result<BTreeMap<String, IrValue>, String> {
        const MAX_STARTUP_PARAMS_BYTES: usize = 16 * 1024;
        if params_json.len() > MAX_STARTUP_PARAMS_BYTES {
            return Err(format!(
                "--device-ir-startup-params exceeds {MAX_STARTUP_PARAMS_BYTES} bytes"
            ));
        }
        let json: Value = serde_json::from_str(params_json)
            .map_err(|error| format!("--device-ir-startup-params is not valid JSON: {error}"))?;
        let object = json
            .as_object()
            .ok_or_else(|| "--device-ir-startup-params must be a JSON object".to_owned())?;
        let declaration = artifact
            .spec
            .program
            .controls
            .get(control)
            .ok_or_else(|| {
                format!(
                    "device IR artifact `{}` has no control `{control}`",
                    artifact.device_id
                )
            })?;

        let mut params = BTreeMap::new();
        for (name, value) in object {
            let parameter = declaration
                .parameters()
                .get(name)
                .ok_or_else(|| format!("unknown parameter `{name}` for startup control `{control}`"))?;
            let value = match parameter.ty {
                ozma_device_ir::ParameterType::Integer => value
                    .as_i64()
                    .map(IrValue::Integer)
                    .ok_or_else(|| {
                        format!("startup parameter `{name}` must be a signed JSON integer")
                    })?,
                ozma_device_ir::ParameterType::Boolean => value
                    .as_bool()
                    .map(IrValue::Boolean)
                    .ok_or_else(|| format!("startup parameter `{name}` must be a JSON boolean"))?,
                ozma_device_ir::ParameterType::Bytes => {
                    let bytes = value.as_array().ok_or_else(|| {
                        format!("startup parameter `{name}` must be a JSON array of bytes")
                    })?;
                    let bytes = bytes
                        .iter()
                        .map(|byte| {
                            byte.as_u64()
                                .and_then(|byte| u8::try_from(byte).ok())
                                .ok_or_else(|| {
                                    format!("startup parameter `{name}` contains a non-byte value")
                                })
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    IrValue::Bytes(bytes)
                }
            };
            params.insert(name.clone(), value);
        }
        validate_startup_control_params(artifact, control, &params)?;
        Ok(params)
    }

    /// Bind a single-ADC artifact to an explicitly selected IIO channel.
    /// The channel must also be present in BusState's exact IIO allowlist.
    pub fn on_iio_channel(
        artifact: &CompiledArtifact,
        bus_state: BusState,
        binding_id: &str,
        device: &str,
        channel: &str,
    ) -> Result<Self, String> {
        if artifact.spec.buses.len() != 1 {
            return Err("IIO sensor provider requires exactly one ADC binding".into());
        }
        let binding = &artifact.spec.buses[0];
        if binding.id != binding_id || !matches!(binding.bus, ozma_device_ir::Bus::Adc { .. }) {
            return Err("IIO sensor provider requires an ADC binding".into());
        }
        let device = crate::buses::iio::parse_device(device).map_err(|error| error.to_string())?;
        let channel = crate::buses::iio::validate_channel(channel)
            .map_err(|error| error.to_string())?;
        if !bus_state.config().iio.allows(&device, &channel) {
            return Err(format!(
                "IIO channel {device}:{channel} is not allowlisted; add --iio-allow {device}:{channel}"
            ));
        }
        let channels = BTreeMap::from([(binding_id.to_owned(), (device.clone(), channel.clone()))]);
        let runner = DeviceRunner::new(artifact, bus_state, BTreeMap::new())
            .map_err(|error| error.to_string())?
            .with_adc_channels(channels);
        Self::with_runner(
            artifact,
            runner,
            None,
            format!("{}-{device}-{channel}", artifact.device_id),
        )
    }

    /// Bind an artifact containing exactly one I²C bus and one ADC bus.
    /// Both logical-ID maps and both exact allowlists are checked before the
    /// runner can perform any bus operation.
    pub fn on_i2c_adc_channels(
        artifact: &CompiledArtifact,
        bus_state: BusState,
        i2c_bindings: BTreeMap<String, (u16, Option<u16>)>,
        adc_channels: BTreeMap<String, (String, String)>,
    ) -> Result<Self, String> {
        if artifact.spec.buses.len() != 2 {
            return Err("mixed I²C/ADC sensor requires exactly one I²C and one ADC binding".into());
        }
        let mut i2c_binding = None;
        let mut adc_binding = None;
        for binding in &artifact.spec.buses {
            match &binding.bus {
                Bus::I2c { address, ten_bit } if i2c_binding.is_none() => {
                    i2c_binding = Some((binding.id.as_str(), *address, *ten_bit));
                }
                Bus::Adc { .. } if adc_binding.is_none() => {
                    adc_binding = Some(binding.id.as_str());
                }
                _ => {
                    return Err(
                        "mixed I²C/ADC sensor requires exactly one I²C and one ADC binding".into(),
                    )
                }
            }
        }
        let (i2c_id, declared_address, ten_bit) =
            i2c_binding.ok_or_else(|| "mixed sensor artifact has no I²C binding".to_owned())?;
        let adc_id =
            adc_binding.ok_or_else(|| "mixed sensor artifact has no ADC binding".to_owned())?;
        if i2c_bindings.len() != 1 || !i2c_bindings.contains_key(i2c_id) {
            return Err(format!("I²C map must contain only artifact binding `{i2c_id}`"));
        }
        if adc_channels.len() != 1 || !adc_channels.contains_key(adc_id) {
            return Err(format!("IIO map must contain only artifact ADC binding `{adc_id}`"));
        }

        let (bus_number, address_override) = i2c_bindings[i2c_id];
        let address = address_override.unwrap_or(declared_address);
        if !bus_state
            .config()
            .i2c
            .allows_target(bus_number, address, ten_bit)
        {
            return Err(format!(
                "device IR I²C target 0x{address:x} is not allowlisted on bus {bus_number}; add --i2c-allow {bus_number}:0x{address:x}"
            ));
        }
        let address = u8::try_from(address)
            .map_err(|_| "ExpansionSensor adapter requires an 8-bit I²C address".to_owned())?;

        let (device, channel) = adc_channels[adc_id].clone();
        let device = crate::buses::iio::parse_device(&device).map_err(|error| error.to_string())?;
        let channel = crate::buses::iio::validate_channel(&channel)
            .map_err(|error| error.to_string())?;
        if !bus_state.config().iio.allows(&device, &channel) {
            return Err(format!(
                "IIO channel {device}:{channel} is not allowlisted; add --iio-allow {device}:{channel}"
            ));
        }

        let i2c_bus_numbers = BTreeMap::from([(i2c_id.to_owned(), bus_number)]);
        let i2c_addresses = address_override
            .map(|address| BTreeMap::from([(i2c_id.to_owned(), address)]))
            .unwrap_or_default();
        let runner = DeviceRunner::new(artifact, bus_state, i2c_bus_numbers)
            .map_err(|error| error.to_string())?
            .with_i2c_addresses(i2c_addresses)
            .with_adc_channels(BTreeMap::from([(
                adc_id.to_owned(),
                (device.clone(), channel.clone()),
            )]));
        Self::with_runner(
            artifact,
            runner,
            Some(address),
            format!("{}-{address:02x}-{device}-{channel}", artifact.device_id),
        )
    }

    /// Bind a one-wire-only artifact to one operator-selected ROM id. Every
    /// temperature read in the artifact must name that same validated ROM id.
    pub fn on_onewire(
        artifact: &CompiledArtifact,
        bus_state: BusState,
        rom_id: &str,
    ) -> Result<Self, String> {
        if !valid_rom_id(rom_id) {
            return Err("1-Wire ROM id must be canonical lowercase xx-xxxxxxxxxxxx".into());
        }
        if artifact.spec.buses.len() != 1
            || !matches!(
                artifact.spec.buses[0].bus,
                ozma_device_ir::Bus::OneWire { .. }
            )
        {
            return Err("1-Wire sensor provider requires exactly one 1-Wire binding".into());
        }
        let bus_id = artifact.spec.buses[0].id.as_str();
        let mut seen_read = false;
        for steps in std::iter::once(artifact.spec.program.init.as_slice())
            .chain(std::iter::once(artifact.spec.program.sample.as_slice()))
            .chain(
                artifact
                    .spec
                    .program
                    .controls
                    .values()
                    .map(|control| control.steps()),
            )
        {
            validate_onewire_steps(steps, bus_id, rom_id, &mut seen_read)?;
        }
        if !seen_read {
            return Err("1-Wire sensor artifact has no temperature read operation".into());
        }
        let runner = DeviceRunner::new(artifact, bus_state, BTreeMap::new())
            .map_err(|error| error.to_string())?;
        Self::with_runner(
            artifact,
            runner,
            None,
            format!("{}-{rom_id}", artifact.device_id),
        )
    }

    /// Bind a sensor definition's I²C buses to an explicitly configured
    /// physical bus number and validate any declared GPIO inputs against the
    /// exact operator allowlist before sampling. Other bus kinds are rejected
    /// by this compatibility constructor.
    pub fn on_i2c_bus(
        artifact: &CompiledArtifact,
        bus_state: BusState,
        bus_number: u16,
    ) -> Result<Self, String> {
        Self::on_i2c_bus_with_address_override(artifact, bus_state, bus_number, None)
    }

    /// Bind every I²C bus to an operator-selected address. The replacement is
    /// checked against the node allowlist and then applied by the generic IR
    /// bus adapter for all transactions.
    pub fn on_i2c_bus_with_address(
        artifact: &CompiledArtifact,
        bus_state: BusState,
        bus_number: u16,
        address: u16,
    ) -> Result<Self, String> {
        if address > u16::from(u8::MAX) {
            return Err("I²C address override must fit 7-bit form".to_owned());
        }
        Self::on_i2c_bus_with_address_override(artifact, bus_state, bus_number, Some(address))
    }

    fn on_i2c_bus_with_address_override(
        artifact: &CompiledArtifact,
        bus_state: BusState,
        bus_number: u16,
        address_override: Option<u16>,
    ) -> Result<Self, String> {
        let mut i2c_bus_numbers = BTreeMap::new();
        let mut i2c_addresses = BTreeMap::new();
        for binding in &artifact.spec.buses {
            match &binding.bus {
                ozma_device_ir::Bus::I2c { address, ten_bit } => {
                    let target = address_override.unwrap_or(*address);
                    if !bus_state
                        .config()
                        .i2c
                        .allows_target(bus_number, target, *ten_bit)
                    {
                        return Err(format!(
                            "device IR I²C target 0x{target:x} is not allowlisted on bus {bus_number}; add --i2c-allow {bus_number}:0x{target:x}"
                        ));
                    }
                    i2c_bus_numbers.insert(binding.id.clone(), bus_number);
                    if let Some(target) = address_override {
                        i2c_addresses.insert(binding.id.clone(), target);
                    }
                }
                ozma_device_ir::Bus::Gpio { chip, line } => {
                    let config = &bus_state.config().gpio;
                    let chip = crate::buses::gpio::parse_chip(chip)
                        .map_err(|error| error.to_string())?;
                    if !config.allows(&chip, *line) {
                        return Err(format!(
                            "GPIO input {chip}:{line} is not allowlisted; add --gpio-allow {chip}:{line}:input"
                        ));
                    }
                    if config.direction(&chip, *line)
                        != Some(crate::buses::gpio::GpioDirection::Input)
                    {
                        return Err(format!(
                            "GPIO line {chip}:{line} must be allowlisted as input for Device IR sensor sampling"
                        ));
                    }
                }
                other => {
                    return Err(format!(
                        "node sensor provider does not support {other:?} binding `{}` yet",
                        binding.id
                    ));
                }
            }
        }
        Self::new_with_i2c_addresses(
            artifact,
            bus_state,
            i2c_bus_numbers,
            i2c_addresses,
            BTreeMap::new(),
        )
    }

    /// Bind a control that runs once after initialization and before the first
    /// sample. Device-specific setup remains in the declarative artifact.
    pub fn on_i2c_bus_with_startup_control(
        artifact: &CompiledArtifact,
        bus_state: BusState,
        bus_number: u16,
        control: String,
        params: BTreeMap<String, IrValue>,
    ) -> Result<Self, String> {
        validate_startup_control_params(artifact, &control, &params)?;
        let mut sensor = Self::on_i2c_bus(artifact, bus_state, bus_number)?;
        sensor.set_startup_control(control, params);
        Ok(sensor)
    }

    pub fn on_i2c_bus_with_address_and_startup_control(
        artifact: &CompiledArtifact,
        bus_state: BusState,
        bus_number: u16,
        address: u16,
        control: String,
        params: BTreeMap<String, IrValue>,
    ) -> Result<Self, String> {
        validate_startup_control_params(artifact, &control, &params)?;
        let mut sensor = Self::on_i2c_bus_with_address(artifact, bus_state, bus_number, address)?;
        sensor.set_startup_control(control, params);
        Ok(sensor)
    }

    /// Construct from a decoded artifact and explicitly configured node bus
    /// mappings. The artifact must already have passed `decode_artifact`.
    pub fn new(
        artifact: &CompiledArtifact,
        bus_state: BusState,
        i2c_bus_numbers: BTreeMap<String, u16>,
        spi_device_paths: BTreeMap<String, String>,
    ) -> Result<Self, String> {
        Self::new_with_i2c_addresses(
            artifact,
            bus_state,
            i2c_bus_numbers,
            BTreeMap::new(),
            spi_device_paths,
        )
    }

    fn new_with_i2c_addresses(
        artifact: &CompiledArtifact,
        bus_state: BusState,
        i2c_bus_numbers: BTreeMap<String, u16>,
        i2c_addresses: BTreeMap<String, u16>,
        spi_device_paths: BTreeMap<String, String>,
    ) -> Result<Self, String> {
        let (binding_id, declared_address) = artifact
            .spec
            .buses
            .iter()
            .find_map(|binding| match &binding.bus {
                ozma_device_ir::Bus::I2c { address, .. } => Some((&binding.id, *address)),
                _ => None,
            })
            .ok_or_else(|| {
                "ExpansionSensor adapter requires a device definition with an I²C address"
                    .to_owned()
            })?;
        let address = i2c_addresses
            .get(binding_id)
            .copied()
            .unwrap_or(declared_address);
        let address = u8::try_from(address)
            .map_err(|_| "ExpansionSensor adapter requires an 8-bit I²C address".to_owned())?;

        let bindings = artifact
            .spec
            .buses
            .iter()
            .map(|binding| {
                let Bus::I2c { address, ten_bit } = &binding.bus else {
                    return None;
                };
                let bus = i2c_bus_numbers.get(&binding.id)?;
                let address = i2c_addresses.get(&binding.id).unwrap_or(address);
                Some(serde_json::json!({
                    "id": binding.id, "kind": "i2c", "bus": bus,
                    "address": address, "ten_bit": ten_bit,
                }))
            })
            .collect::<Option<Vec<_>>>();
        let runner = DeviceRunner::new(artifact, bus_state, i2c_bus_numbers)
            .map_err(|error| error.to_string())?
            .with_i2c_addresses(i2c_addresses)
            .with_spi_device_paths(spi_device_paths);
        let mut sensor = Self::with_runner(
            artifact,
            runner,
            Some(address),
            format!("{}-{address:02x}", artifact.device_id),
        )?;
        if let Some(bindings) = bindings {
            sensor.provider_evidence = Some(serde_json::json!({
                "id": "device_ir",
                "artifact_id": artifact.device_id,
                "artifact_version": artifact.artifact_version,
                "spec_digest": artifact.spec_digest,
                "provenance": artifact.spec.provenance,
                "bindings": bindings,
            }));
        }
        Ok(sensor)
    }

    fn with_runner(
        artifact: &CompiledArtifact,
        runner: DeviceRunner,
        address: Option<u8>,
        sensor_id: String,
    ) -> Result<Self, String> {
        let mut outputs = BTreeMap::new();
        for output in &artifact.spec.outputs {
            match &output.kind {
                OutputKind::Sensor
                | OutputKind::BinarySensor
                | OutputKind::AnalogInput
                | OutputKind::CanSignal
                | OutputKind::State => {}
                _ => {
                    return Err(format!(
                        "output `{}` has kind {:?}, which is not a sensor output",
                        output.id, output.kind
                    ));
                }
            }
            outputs.insert(output.id.clone(), output.clone());
        }
        if outputs.is_empty() {
            return Err("device definition declares no sensor outputs".into());
        }

        Ok(Self {
            address,
            sensor_id,
            device_id: artifact.device_id.clone(),
            sampling_interval: Duration::from_millis(u64::from(
                artifact
                    .spec
                    .limits
                    .minimum_sampling_interval_ms
                    .unwrap_or(crate::expansion_sensors::SAMPLE_INTERVAL.as_millis() as u32),
            )),
            outputs,
            provider_evidence: None,
            state: Mutex::new(State {
                runner,
                initialized: false,
                startup_control: None,
                startup_control_done: false,
                latest: None,
                latest_sample_succeeded: false,
                history: VecDeque::new(),
            }),
        })
    }

    pub fn set_startup_control(&mut self, control: String, params: BTreeMap<String, IrValue>) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.startup_control = Some((control, params));
        state.startup_control_done = false;
    }

    fn sample_inner(&self) -> Result<(), String> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.latest_sample_succeeded = false;
        if !state.initialized {
            state
                .runner
                .initialize()
                .map_err(|error| error.to_string())?;
            state.initialized = true;
        }
        if !state.startup_control_done {
            if let Some((control, params)) = state.startup_control.clone() {
                state
                    .runner
                    .control_with_params(&control, &params)
                    .map_err(|error| error.to_string())?;
            }
            state.startup_control_done = true;
        }
        let result = state.runner.sample().map_err(|error| error.to_string())?;
        let reading = self.reading_from_values(&result.values)?;
        state.history.push_back(reading.clone());
        while state.history.len() > HISTORY_CAPACITY {
            state.history.pop_front();
        }
        state.latest = Some(reading);
        state.latest_sample_succeeded = true;
        Ok(())
    }

    fn reading_from_values(&self, values: &BTreeMap<String, IrValue>) -> Result<Reading, String> {
        let mut converted = Map::new();
        let mut units = Map::new();
        for (name, value) in values {
            let output = self
                .outputs
                .get(name)
                .ok_or_else(|| format!("IR emitted undeclared sensor output `{name}`"))?;
            converted.insert(name.clone(), convert_output(output, value)?);
            units.insert(name.clone(), Value::String(output.unit.clone()));
        }
        for name in self.outputs.keys() {
            if !converted.contains_key(name) {
                return Err(format!("IR did not emit declared sensor output `{name}`"));
            }
        }
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| "system clock is before UNIX epoch".to_owned())?
            .as_secs_f64();
        Ok(Reading {
            values: converted,
            units,
            timestamp,
        })
    }

    fn reading_json(&self, reading: &Reading) -> Value {
        serde_json::json!({
            "type": self.device_id,
            "values": reading.values,
            "units": reading.units,
            "timestamp": reading.timestamp,
        })
    }
}

impl ExpansionSensor for DeviceIrSensor {
    fn address(&self) -> u8 {
        self.address.unwrap_or_default()
    }

    fn i2c_address(&self) -> Option<u8> {
        self.address
    }

    fn sensor_id(&self) -> String {
        self.sensor_id.clone()
    }

    fn sensor_type(&self) -> &str {
        &self.device_id
    }

    fn sampling_interval(&self) -> Duration {
        self.sampling_interval
    }

    fn sample(&self) -> Result<(), String> {
        self.sample_inner()
    }

    fn latest_json(&self) -> Option<Value> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.latest.as_ref().map(|reading| {
            let mut latest = self.reading_json(reading);
            latest["sample_current"] = Value::Bool(state.latest_sample_succeeded);
            latest
        })
    }

    fn provider_evidence(&self) -> Option<&Value> {
        self.provider_evidence.as_ref()
    }

    fn history_json(&self) -> Vec<Value> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state
            .history
            .iter()
            .map(|reading| self.reading_json(reading))
            .collect()
    }

    fn metrics_json(&self) -> Option<Value> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let latest = state.latest.as_ref()?;
        let mut metrics = Map::new();
        for (name, value) in &latest.values {
            if value.is_number() {
                let metric_name = format!("sensor.{}.{}", self.device_id, name);
                metrics.insert(metric_name, value.clone());
            }
        }
        (!metrics.is_empty()).then_some(Value::Object(metrics))
    }
}

fn valid_rom_id(raw: &str) -> bool {
    raw.len() == 15
        && raw.as_bytes()[2] == b'-'
        && raw
            .as_bytes()
            .iter()
            .enumerate()
            .all(|(index, byte)| {
                index == 2 || byte.is_ascii_digit() || (b'a'..=b'f').contains(byte)
            })
}

fn validate_onewire_steps(
    steps: &[ozma_device_ir::Step],
    expected_bus: &str,
    expected_rom: &str,
    seen_read: &mut bool,
) -> Result<(), String> {
    for step in steps {
        match step {
            ozma_device_ir::Step::OneWireReadTemperature { bus, rom_id, .. } => {
                if bus != expected_bus || rom_id != expected_rom {
                    return Err(format!(
                        "1-Wire sensor artifact must use binding `{expected_bus}` and configured ROM `{expected_rom}`"
                    ));
                }
                *seen_read = true;
            }
            ozma_device_ir::Step::Repeat { steps, .. } => {
                validate_onewire_steps(steps, expected_bus, expected_rom, seen_read)?;
            }
            _ => {}
        }
    }
    Ok(())
}

fn validate_startup_control_params(
    artifact: &CompiledArtifact,
    control: &str,
    params: &BTreeMap<String, IrValue>,
) -> Result<(), String> {
    let declaration = artifact
        .spec
        .program
        .controls
        .get(control)
        .ok_or_else(|| {
            format!(
                "device IR artifact `{}` has no control `{control}`",
                artifact.device_id
            )
        })?;
    for (name, value) in params {
        let parameter = declaration
            .parameters()
            .get(name)
            .ok_or_else(|| format!("unknown parameter `{name}` for startup control `{control}`"))?;
        let type_matches = matches!(
            (&parameter.ty, value),
            (ozma_device_ir::ParameterType::Integer, IrValue::Integer(_))
                | (ozma_device_ir::ParameterType::Boolean, IrValue::Boolean(_))
                | (ozma_device_ir::ParameterType::Bytes, IrValue::Bytes(_))
        );
        if !type_matches {
            return Err(format!("startup parameter `{name}` has the wrong type"));
        }
        if let IrValue::Integer(value) = value {
            if parameter.min.is_some_and(|min| *value < min)
                || parameter.max.is_some_and(|max| *value > max)
            {
                return Err(format!("startup parameter `{name}` is outside its declared range"));
            }
        }
        if let IrValue::Bytes(value) = value {
            if parameter.max_bytes.is_some_and(|max| value.len() > max as usize) {
                return Err(format!("startup parameter `{name}` exceeds its declared byte length"));
            }
        }
    }
    for (name, parameter) in declaration.parameters() {
        if parameter.required && !params.contains_key(name) {
            return Err(format!("required startup parameter `{name}` is missing"));
        }
    }
    Ok(())
}

fn convert_output(output: &Output, value: &IrValue) -> Result<Value, String> {
    match (&output.kind, value) {
        (OutputKind::BinarySensor, IrValue::Boolean(value)) => Ok(Value::Bool(*value)),
        (OutputKind::BinarySensor, _) => Err(format!(
            "binary sensor output `{}` must be boolean",
            output.id
        )),
        (
            OutputKind::Sensor
            | OutputKind::AnalogInput
            | OutputKind::CanSignal
            | OutputKind::State,
            IrValue::Integer(value),
        ) => {
            if value.unsigned_abs() > MAX_EXACT_JSON_INTEGER as u64 {
                return Err(format!(
                    "numeric output `{}` exceeds exact JSON integer precision",
                    output.id
                ));
            }
            if output.decimal_places > 6 {
                return Err(format!(
                    "numeric output `{}` has unsupported decimal_places {}",
                    output.id, output.decimal_places
                ));
            }
            let divisor = 10_f64.powi(i32::from(output.decimal_places));
            let scaled = *value as f64 / divisor;
            if !scaled.is_finite() {
                return Err(format!("numeric output `{}` is not finite", output.id));
            }
            if let Some((min, max)) = output.range {
                if scaled < min || scaled > max {
                    return Err(format!(
                        "numeric output `{}` value {scaled} is outside declared range [{min}, {max}]",
                        output.id
                    ));
                }
            }
            Number::from_f64(scaled).map(Value::Number).ok_or_else(|| {
                format!(
                    "numeric output `{}` cannot be represented as JSON",
                    output.id
                )
            })
        }
        (_, IrValue::Bytes(_)) => Err(format!(
            "output `{}` produced bytes; the sensor provider only supports scalar outputs",
            output.id
        )),
        (_, IrValue::Boolean(_)) => Err(format!(
            "output `{}` produced a boolean but is not a binary sensor",
            output.id
        )),
        _ => Err(format!(
            "output `{}` has an unsupported value for kind {:?}",
            output.id, output.kind
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buses::{can, gpio, i2c, spi, BusConfig, BusError, BusState};
    use std::path::Path;
    use std::sync::Arc;
    use std::time::Duration;

    const ONE_WIRE_ROM: &str = "28-000000000001";

    #[derive(Clone, Default)]
    struct MixedBusCalls {
        i2c: Arc<Mutex<Vec<(u16, u16)>>>,
        i2c_rdwr_kinds: Arc<Mutex<Vec<&'static str>>>,
        gpio: Arc<Mutex<Vec<String>>>,
    }

    struct MixedBusI2c(MixedBusCalls);

    impl i2c::I2cBackend for MixedBusI2c {
        fn detect(&self, _: u16, _: Duration) -> Result<Vec<u8>, BusError> {
            Ok(vec![])
        }

        fn read(&self, _: u16, _: u8, _: &i2c::I2cReadOp, _: bool) -> Result<Vec<u8>, BusError> {
            Ok(vec![0x01, 0x23])
        }

        fn write(
            &self,
            bus: u16,
            address: u8,
            op: &i2c::I2cWriteOp,
            _: bool,
        ) -> Result<(), BusError> {
            let _ = (bus, address, op);
            Ok(())
        }

        fn rdwr(&self, bus: u16, messages: &[i2c::I2cRdwrOp]) -> Result<Vec<Vec<u8>>, BusError> {
            if let Some(message) = messages.first() {
                self.0.i2c.lock().unwrap().push((bus, message.address));
            }
            self.0
                .i2c_rdwr_kinds
                .lock()
                .unwrap()
                .extend(messages.iter().map(|message| match &message.kind {
                    i2c::I2cRdwrOpKind::Read(_) => "read",
                    i2c::I2cRdwrOpKind::Write(_) => "write",
                }));
            Ok(messages
                .iter()
                .map(|message| match &message.kind {
                    i2c::I2cRdwrOpKind::Read(length) => vec![0x01, 0x23][..*length].to_vec(),
                    i2c::I2cRdwrOpKind::Write(_) => vec![],
                })
                .collect())
        }
    }

    struct MixedBusGpio(MixedBusCalls);

    impl gpio::GpioBackend for MixedBusGpio {
        fn info(&self, chip: &str, line: u32) -> Result<gpio::GpioLineInfo, BusError> {
            self.0.gpio.lock().unwrap().push(format!("info:{chip}:{line}"));
            Ok(gpio::GpioLineInfo {
                chip: chip.to_owned(),
                line,
                device: format!("/dev/{chip}"),
                available: true,
                kernel_direction: None,
                kernel_name: Some("ready".into()),
                consumer: None,
                kernel: false,
                active_low: false,
                open_drain: false,
                open_source: false,
                bias: None,
            })
        }

        fn get(&self, chip: &str, line: u32) -> Result<u8, BusError> {
            self.0.gpio.lock().unwrap().push(format!("get:{chip}:{line}"));
            Ok(1)
        }

        fn set(&self, _: &str, _: u32, _: u8) -> Result<gpio::GpioSetOutcome, BusError> {
            Err(BusError::Unsupported { detail: "test input only".into() })
        }

        fn pulse(
            &self,
            _: &str,
            _: u32,
            _: u8,
            _: Duration,
        ) -> Result<gpio::GpioPulseOutcome, BusError> {
            Err(BusError::Unsupported { detail: "test input only".into() })
        }
    }

    fn mixed_i2c_gpio_artifact() -> CompiledArtifact {
        let spec: ozma_device_ir::DeviceSpec = serde_json::from_str(include_str!(
            "../../examples/device/i2c-gpio-ready-sensor.device.json"
        ))
        .unwrap();
        ozma_device_ir::decode_artifact(&ozma_device_ir::compile(&spec).unwrap()).unwrap()
    }

    fn mixed_bus_state(config: BusConfig, calls: MixedBusCalls) -> BusState {
        BusState::with_all_backends(
            config,
            Arc::new(MixedBusI2c(calls.clone())),
            Arc::new(spi::RealSpiBackend),
            Arc::new(MixedBusGpio(calls)),
            Arc::new(can::RealCanBackend::default()),
        )
        .unwrap()
    }

    #[test]
    fn mixed_i2c_gpio_sensor_samples_only_explicitly_allowlisted_buses() {
        let calls = MixedBusCalls::default();
        let config = BusConfig::new()
            .with_i2c_allow(&["1:0x48".into()])
            .unwrap()
            .with_gpio_allow(&["gpiochip0:7:input".into()])
            .unwrap();
        let sensor = DeviceIrSensor::on_i2c_bus(
            &mixed_i2c_gpio_artifact(),
            mixed_bus_state(config, calls.clone()),
            1,
        )
        .unwrap();
        sensor.sample().unwrap();
        let latest = sensor.latest_json().unwrap();
        assert_eq!(latest["values"]["raw"], 291.0);
        assert_eq!(latest["units"]["raw"], "raw");
        assert_eq!(latest["values"]["ready"], true);
        assert_eq!(*calls.i2c.lock().unwrap(), [(1, 0x48)]);
        assert_eq!(
            *calls.gpio.lock().unwrap(),
            ["info:gpiochip0:7", "get:gpiochip0:7"]
        );
    }

    #[test]
    fn mixed_i2c_gpio_sensor_rejects_unallowlisted_ready_line_before_bus_io() {
        let calls = MixedBusCalls::default();
        let config = BusConfig::new()
            .with_i2c_allow(&["1:0x48".into()])
            .unwrap()
            .with_gpio_allow(&["gpiochip0:8:input".into()])
            .unwrap();
        let error = match DeviceIrSensor::on_i2c_bus(
            &mixed_i2c_gpio_artifact(),
            mixed_bus_state(config, calls.clone()),
            1,
        ) {
            Ok(_) => panic!("unallowlisted GPIO input must be rejected"),
            Err(error) => error,
        };
        assert!(error.contains("GPIO input gpiochip0:7 is not allowlisted"));
        assert!(calls.i2c.lock().unwrap().is_empty());
        assert!(calls.gpio.lock().unwrap().is_empty());
    }

    #[test]
    fn mixed_i2c_gpio_sensor_rejects_output_ready_line_before_bus_io() {
        let calls = MixedBusCalls::default();
        let config = BusConfig::new()
            .with_i2c_allow(&["1:0x48".into()])
            .unwrap()
            .with_gpio_allow(&["gpiochip0:7:output".into()])
            .unwrap();
        let error = match DeviceIrSensor::on_i2c_bus(
            &mixed_i2c_gpio_artifact(),
            mixed_bus_state(config, calls.clone()),
            1,
        ) {
            Ok(_) => panic!("output GPIO line must not be accepted as a ready input"),
            Err(error) => error,
        };
        assert!(error.contains("must be allowlisted as input"));
        assert!(calls.i2c.lock().unwrap().is_empty());
        assert!(calls.gpio.lock().unwrap().is_empty());
    }

    fn adc_artifact() -> CompiledArtifact {
        let spec: ozma_device_ir::DeviceSpec = serde_json::from_str(include_str!(
            "../../examples/device/adc-input.device.json"
        ))
        .unwrap();
        ozma_device_ir::decode_artifact(&ozma_device_ir::compile(&spec).unwrap()).unwrap()
    }

    fn i2c_adc_artifact() -> CompiledArtifact {
        let spec: ozma_device_ir::DeviceSpec = serde_json::from_str(include_str!(
            "../../examples/device/i2c-adc-combined-sensor.device.json"
        ))
        .unwrap();
        ozma_device_ir::decode_artifact(&ozma_device_ir::compile(&spec).unwrap()).unwrap()
    }

    #[test]
    fn mixed_i2c_adc_sensor_samples_and_publishes_both_outputs() {
        let temp = tempfile::TempDir::new().unwrap();
        let device = temp.path().join("iio:device7");
        std::fs::create_dir(&device).unwrap();
        std::fs::write(device.join("in_voltage0_raw"), "137\n").unwrap();
        let config = BusConfig::new()
            .with_i2c_allow(&["1:0x49".into()])
            .unwrap()
            .with_iio_root(temp.path())
            .unwrap()
            .with_iio_allow(&["iio:device7:voltage0".into()])
            .unwrap();
        let calls = MixedBusCalls::default();
        let bus_state = mixed_bus_state(config, calls.clone());
        let mut sensor = DeviceIrSensor::on_i2c_adc_channels(
            &i2c_adc_artifact(),
            bus_state,
            BTreeMap::from([("sensor".into(), (1, Some(0x49)))]),
            BTreeMap::from([("adc".into(), ("iio:device7".into(), "voltage0".into()))]),
        )
        .unwrap();
        sensor.set_startup_control("configure".into(), BTreeMap::new());
        ExpansionSensor::sample(&sensor).unwrap();

        let latest = sensor.latest_json().unwrap();
        assert_eq!(latest["values"]["i2c_raw"], 291.0);
        assert_eq!(latest["values"]["adc_raw"], 137.0);
        assert_eq!(latest["units"]["i2c_raw"], "raw");
        assert_eq!(latest["units"]["adc_raw"], "raw");
        assert_eq!(sensor.history_json().len(), 1);
        let metrics = sensor.metrics_json().unwrap();
        assert_eq!(
            metrics["sensor.generic-i2c-adc-combined-sensor.i2c_raw"],
            291.0
        );
        assert_eq!(
            metrics["sensor.generic-i2c-adc-combined-sensor.adc_raw"],
            137.0
        );
        assert_eq!(sensor.i2c_address(), Some(0x49));
        assert_eq!(*calls.i2c.lock().unwrap(), [(1, 0x49), (1, 0x49)]);
        assert_eq!(*calls.i2c_rdwr_kinds.lock().unwrap(), ["write", "read"]);
    }

    #[test]
    fn mixed_i2c_adc_map_errors_and_allowlist_rejections_precede_i2c_io() {
        let artifact = i2c_adc_artifact();
        let temp = tempfile::TempDir::new().unwrap();
        let make_state = |i2c: &str, iio: &str| {
            let config = BusConfig::new()
                .with_i2c_allow(&[i2c.into()])
                .unwrap()
                .with_iio_root(temp.path())
                .unwrap()
                .with_iio_allow(&[iio.into()])
                .unwrap();
            config
        };
        let cases = [
            (BTreeMap::new(), BTreeMap::from([("adc".into(), ("iio:device7".into(), "voltage0".into()))]), "I²C map"),
            (BTreeMap::from([("sensor".into(), (1, None))]), BTreeMap::new(), "IIO map"),
            (BTreeMap::from([("sensor".into(), (1, None))]), BTreeMap::from([("wrong".into(), ("iio:device7".into(), "voltage0".into()))]), "IIO map"),
            (BTreeMap::from([("sensor".into(), (1, None))]), BTreeMap::from([("adc".into(), ("iio:device7".into(), "voltage0".into())), ("extra".into(), ("iio:device7".into(), "voltage1".into()))]), "IIO map"),
            (BTreeMap::from([("sensor".into(), (1, None)), ("extra".into(), (1, None))]), BTreeMap::from([("adc".into(), ("iio:device7".into(), "voltage0".into()))]), "I²C map"),
        ];
        for (i2c_bindings, adc_channels, expected) in cases {
            let calls = MixedBusCalls::default();
            let state = mixed_bus_state(make_state("1:0x48", "iio:device7:voltage0"), calls.clone());
            let error = DeviceIrSensor::on_i2c_adc_channels(&artifact, state, i2c_bindings, adc_channels)
                .err()
                .expect("invalid map must be rejected");
            assert!(error.contains(expected), "{error}");
            assert!(calls.i2c.lock().unwrap().is_empty());
            assert!(calls.i2c_rdwr_kinds.lock().unwrap().is_empty());
        }

        let calls = MixedBusCalls::default();
        let denied_iio = mixed_bus_state(make_state("1:0x48", "iio:device7:voltage1"), calls.clone());
        let error = DeviceIrSensor::on_i2c_adc_channels(
            &artifact,
            denied_iio,
            BTreeMap::from([("sensor".into(), (1, None))]),
            BTreeMap::from([("adc".into(), ("iio:device7".into(), "voltage0".into()))]),
        )
        .err()
        .unwrap();
        assert!(error.contains("--iio-allow iio:device7:voltage0"));
        assert!(calls.i2c.lock().unwrap().is_empty());

        let denied_i2c = mixed_bus_state(make_state("1:0x49", "iio:device7:voltage0"), calls.clone());
        let error = DeviceIrSensor::on_i2c_adc_channels(
            &artifact,
            denied_i2c,
            BTreeMap::from([("sensor".into(), (1, None))]),
            BTreeMap::from([("adc".into(), ("iio:device7".into(), "voltage0".into()))]),
        )
        .err()
        .unwrap();
        assert!(error.contains("--i2c-allow 1:0x48"));
        assert!(calls.i2c.lock().unwrap().is_empty());
    }

    fn uart_artifact(timeout_ms: u32) -> CompiledArtifact {
        let mut value: serde_json::Value =
            serde_json::from_str(include_str!("../../examples/device/adc-input.device.json"))
                .unwrap();
        value["id"] = serde_json::json!("uart-sensor-test");
        value["buses"] = serde_json::json!([{"id":"uart0","kind":"uart","interface":"serial","baud":115200,"data_bits":8,"parity":"none","stop_bits":1}]);
        value["program"]["sample"] = serde_json::json!([
            {"op":"uart_read","bus":"uart0","length":2,"timeout_ms":timeout_ms,"into":"bytes"},
            {"op":"let","name":"raw","value":{"fn":"bytes_int","value":{"fn":"var","name":"bytes"},"offset":0,"width":2,"endian":"big","signed":false}},
            {"op":"emit","output":"raw","value":{"fn":"var","name":"raw"}}
        ]);
        let spec: ozma_device_ir::DeviceSpec = serde_json::from_value(value).unwrap();
        ozma_device_ir::decode_artifact(&ozma_device_ir::compile(&spec).unwrap()).unwrap()
    }

    fn uart_test_service(baud: u32) -> SerialService {
        let config = crate::serial::SerialConfig::new(
            "/dev/ozma-uart-ir-test",
            baud,
            8,
            SerialParity::None,
            1,
            Duration::from_millis(100),
        )
        .unwrap();
        SerialService::fake(config, b"", true)
    }

    fn i2c_uart_artifact() -> CompiledArtifact {
        let spec: ozma_device_ir::DeviceSpec = serde_json::from_str(include_str!(
            "../../examples/device/i2c-uart-combined-sensor.device.json"
        ))
        .unwrap();
        ozma_device_ir::decode_artifact(&ozma_device_ir::compile(&spec).unwrap()).unwrap()
    }

    #[test]
    fn mixed_i2c_uart_sensor_runs_startup_and_sample_on_one_runner() {
        let service = uart_test_service(115_200);
        let injector = service.clone();
        let calls = MixedBusCalls::default();
        let config = BusConfig::new()
            .with_i2c_allow(&["1:0x49".into()])
            .unwrap();
        let mut sensor = DeviceIrSensor::on_i2c_uart_service(
            &i2c_uart_artifact(),
            mixed_bus_state(config, calls.clone()),
            BTreeMap::from([("sensor".into(), (1, Some(0x49)))]),
            "serial0",
            service,
        )
        .unwrap();
        sensor.set_startup_control("configure".into(), BTreeMap::new());
        let sender = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(15));
            injector.push_rx_for_test(&[0x00, 0x42, 0x01, 0x2c]);
        });
        ExpansionSensor::sample(&sensor).unwrap();
        sender.join().unwrap();

        let latest = sensor.latest_json().unwrap();
        assert_eq!(latest["values"]["i2c_raw"], 291.0);
        assert_eq!(latest["values"]["uart_raw"], 300.0);
        assert_eq!(latest["units"]["i2c_raw"], "raw");
        assert_eq!(latest["units"]["uart_raw"], "raw");
        assert_eq!(sensor.history_json().len(), 1);
        let metrics = sensor.metrics_json().unwrap();
        assert_eq!(metrics["sensor.generic-i2c-uart-combined-sensor.i2c_raw"], 291.0);
        assert_eq!(metrics["sensor.generic-i2c-uart-combined-sensor.uart_raw"], 300.0);
        assert_eq!(sensor.i2c_address(), Some(0x49));
        assert_eq!(*calls.i2c.lock().unwrap(), [(1, 0x49), (1, 0x49)]);
        assert_eq!(*calls.i2c_rdwr_kinds.lock().unwrap(), ["write", "read"]);
    }

    #[test]
    fn mixed_i2c_uart_binding_and_line_errors_precede_i2c_io() {
        let artifact = i2c_uart_artifact();
        let service = uart_test_service(115_200);
        let cases = [
            (BTreeMap::new(), "serial0", service.clone(), "I²C map"),
            (
                BTreeMap::from([("extra".into(), (1, None))]),
                "serial0",
                service.clone(),
                "I²C map",
            ),
            (
                BTreeMap::from([("wrong".into(), (1, None))]),
                "serial0",
                service.clone(),
                "I²C map",
            ),
            (
                BTreeMap::from([("sensor".into(), (1, None)), ("extra".into(), (1, None))]),
                "serial0",
                service.clone(),
                "I²C map",
            ),
            (
                BTreeMap::from([("sensor".into(), (1, None))]),
                "wrong",
                service.clone(),
                "UART map ID",
            ),
            (
                BTreeMap::from([("sensor".into(), (1, None))]),
                "serial0",
                uart_test_service(9_600),
                "line settings do not match",
            ),
        ];
        for (i2c_bindings, uart_id, service, expected) in cases {
            let calls = MixedBusCalls::default();
            let config = BusConfig::new()
                .with_i2c_allow(&["1:0x48".into()])
                .unwrap();
            let error = DeviceIrSensor::on_i2c_uart_service(
                &artifact,
                mixed_bus_state(config, calls.clone()),
                i2c_bindings,
                uart_id,
                service,
            )
            .err()
            .expect("invalid binding must be rejected");
            assert!(error.contains(expected), "{error}");
            assert!(calls.i2c.lock().unwrap().is_empty());
            assert!(calls.i2c_rdwr_kinds.lock().unwrap().is_empty());
        }

        let calls = MixedBusCalls::default();
        let config = BusConfig::new()
            .with_i2c_allow(&["1:0x48".into()])
            .unwrap();
        let error = DeviceIrSensor::on_i2c_uart_service(
            &artifact,
            mixed_bus_state(config, calls.clone()),
            BTreeMap::from([("sensor".into(), (1, Some(0x49)))]),
            "serial0",
            service.clone(),
        )
        .err()
        .unwrap();
        assert!(error.contains("--i2c-allow 1:0x49"));
        assert!(calls.i2c.lock().unwrap().is_empty());

        let mut extra_bus = artifact.clone();
        let mut extra = extra_bus.spec.buses[1].clone();
        extra.id = "serial1".into();
        extra_bus.spec.buses.push(extra);
        let calls = MixedBusCalls::default();
        let config = BusConfig::new()
            .with_i2c_allow(&["1:0x48".into()])
            .unwrap();
        let error = DeviceIrSensor::on_i2c_uart_service(
            &extra_bus,
            mixed_bus_state(config, calls.clone()),
            BTreeMap::from([("sensor".into(), (1, None))]),
            "serial0",
            uart_test_service(115_200),
        )
        .err()
        .unwrap();
        assert!(error.contains("exactly one I²C and one UART binding"));
        assert!(calls.i2c.lock().unwrap().is_empty());
    }

    #[test]
    fn uart_device_ir_sensor_samples_using_explicit_service() {
        let service = uart_test_service(115_200);
        let injector = service.clone();
        let sensor = DeviceIrSensor::on_uart_service(
            &uart_artifact(100),
            BusState::new(BusConfig::new()).unwrap(),
            "uart0",
            service,
        )
        .unwrap();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(15));
            injector.push_rx_for_test(&[0x01, 0x2c]);
        });
        ExpansionSensor::sample(&sensor).unwrap();
        let latest = sensor.latest_json().unwrap();
        assert_eq!(latest["values"]["raw"], 300.0);
        assert_eq!(latest["units"]["raw"], "raw");
        assert_eq!(sensor.i2c_address(), None);
    }

    #[test]
    fn pmsa003_artifact_uses_generic_uart_sensor_provider() {
        let spec: ozma_device_ir::DeviceSpec = serde_json::from_str(include_str!("../../examples/device/pmsa003.device.json")).unwrap();
        let artifact = ozma_device_ir::decode_artifact(&ozma_device_ir::compile(&spec).unwrap()).unwrap();
        let service = uart_test_service(9_600);
        let injector = service.clone();
        let sensor = DeviceIrSensor::on_uart_service(
            &artifact,
            BusState::new(BusConfig::new()).unwrap(),
            "uart0",
            service,
        ).unwrap();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(15));
            injector.push_rx_for_test(&[
                0x42, 0x4d, 0x00, 0x1c, 0x00, 0x11, 0x00, 0x22,
                0x00, 0x33, 0x00, 0x44, 0x00, 0x55, 0x00, 0x66,
                0x00, 0x0a, 0x00, 0x09, 0x00, 0x08, 0x00, 0x07,
                0x00, 0x06, 0x00, 0x05, 0x00, 0x00, 0x02, 0x3d,
            ]);
        });
        ExpansionSensor::sample(&sensor).unwrap();
        let latest = sensor.latest_json().unwrap();
        assert_eq!(latest["values"]["pm2_5_atmospheric"], 85.0);
        assert_eq!(latest["values"]["particles_gt_0_3um_per_0_1l"], 10.0);
        assert_eq!(latest["units"]["pm2_5_atmospheric"], "ug/m3");
    }

    #[test]
    fn uart_device_ir_sensor_rejects_wrong_binding_or_serial_line_settings() {
        let artifact = uart_artifact(20);
        let error = DeviceIrSensor::on_uart_service(
            &artifact,
            BusState::new(BusConfig::new()).unwrap(),
            "wrong",
            uart_test_service(115_200),
        )
        .err()
        .unwrap();
        assert!(error.contains("does not match artifact binding"));
        let error = DeviceIrSensor::on_uart_service(
            &artifact,
            BusState::new(BusConfig::new()).unwrap(),
            "uart0",
            uart_test_service(9_600),
        )
        .err()
        .unwrap();
        assert!(error.contains("line settings do not match"));
        let error = DeviceIrSensor::on_uart_service(
            &adc_artifact(),
            BusState::new(BusConfig::new()).unwrap(),
            "adc",
            uart_test_service(115_200),
        )
        .err()
        .unwrap();
        assert!(error.contains("requires a UART binding"));
    }

    #[test]
    fn uart_device_ir_sensor_timeout_is_bounded() {
        let sensor = DeviceIrSensor::on_uart_service(
            &uart_artifact(20),
            BusState::new(BusConfig::new()).unwrap(),
            "uart0",
            uart_test_service(115_200),
        )
        .unwrap();
        let started = std::time::Instant::now();
        let error = ExpansionSensor::sample(&sensor).unwrap_err();
        assert!(error.contains("timed out waiting 20 ms for 2 UART bytes"));
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(sensor.latest_json().is_none());
    }

    #[test]
    fn iio_adc_artifact_samples_allowlisted_raw_channel_and_publishes_metrics_history() {
        let temp = tempfile::TempDir::new().unwrap();
        let device = temp.path().join("iio:device7");
        std::fs::create_dir(&device).unwrap();
        std::fs::write(device.join("in_voltage0_raw"), "137\n").unwrap();
        let config = BusConfig::new()
            .with_iio_root(temp.path())
            .unwrap()
            .with_iio_allow(&["iio:device7:voltage0".into()])
            .unwrap();
        let sensor = DeviceIrSensor::on_iio_channel(
            &adc_artifact(), BusState::new(config).unwrap(), "adc", "iio:device7", "voltage0",
        )
        .unwrap();
        assert_eq!(sensor.i2c_address(), None);
        ExpansionSensor::sample(&sensor).unwrap();
        let latest = sensor.latest_json().unwrap();
        assert_eq!(latest["values"]["raw"], 137.0);
        assert_eq!(latest["units"]["raw"], "raw");
        assert_eq!(sensor.history_json().len(), 1);
        assert_eq!(sensor.metrics_json().unwrap()["sensor.iio-analog-input.raw"], 137.0);
    }

    #[test]
    fn iio_sensor_rejects_channel_without_exact_allowlist_entry_at_construction() {
        let temp = tempfile::TempDir::new().unwrap();
        let config = BusConfig::new()
            .with_iio_root(temp.path())
            .unwrap()
            .with_iio_allow(&["iio:device0:voltage1".into()])
            .unwrap();
        let result = DeviceIrSensor::on_iio_channel(
            &adc_artifact(), BusState::new(config).unwrap(), "adc", "iio:device0", "voltage0",
        );
        assert!(result.err().unwrap().contains("--iio-allow iio:device0:voltage0"));
    }

    #[test]
    fn iio_adc_artifact_does_not_publish_processed_values_as_raw() {
        let temp = tempfile::TempDir::new().unwrap();
        let device = temp.path().join("iio:device0");
        std::fs::create_dir(&device).unwrap();
        std::fs::write(device.join("in_voltage0_input"), "12.5\n").unwrap();
        let config = BusConfig::new()
            .with_iio_root(temp.path())
            .unwrap()
            .with_iio_allow(&["iio:device0:voltage0".into()])
            .unwrap();
        let sensor = DeviceIrSensor::on_iio_channel(
            &adc_artifact(), BusState::new(config).unwrap(), "adc", "iio:device0", "voltage0",
        ).unwrap();
        assert!(ExpansionSensor::sample(&sensor).unwrap_err().contains("raw IIO reading"));
        assert!(sensor.latest_json().is_none());
    }

    fn one_wire_artifact() -> CompiledArtifact {
        let spec: ozma_device_ir::DeviceSpec = serde_json::from_value(serde_json::json!({
            "ir_version": 1,
            "id": "generic-onewire-temperature",
            "name": "Generic 1-Wire temperature sensor",
            "provenance": {"source": "operator-selected 1-Wire device"},
            "buses": [{"id": "w1", "kind": "one_wire", "bus": "sysfs"}],
            "program": {
                "init": [],
                "sample": [
                    {"op": "one_wire_read_temperature", "bus": "w1", "rom_id": ONE_WIRE_ROM, "into": "temperature_mc"},
                    {"op": "emit", "output": "temperature_mc", "value": {"fn": "var", "name": "temperature_mc"}}
                ]
            },
            "outputs": [{
                "id": "temperature_mc", "kind": "sensor", "unit": "mCel", "decimal_places": 0,
                "provenance": {"source": "kernel 1-Wire temperature", "references": [{"locator": "test fixture", "confidence": "inferred"}]}
            }]
        })).unwrap();
        ozma_device_ir::decode_artifact(&ozma_device_ir::compile(&spec).unwrap()).unwrap()
    }

    fn output(kind: OutputKind, decimal_places: u8, range: Option<(f64, f64)>) -> Output {
        Output {
            id: "measurement".into(),
            kind,
            unit: "unit".into(),
            decimal_places,
            range,
            provenance: ozma_device_ir::Provenance {
                source: "test".into(),
                revision: None,
                references: vec![],
            },
        }
    }

    #[test]
    fn numeric_output_uses_declared_fixed_point_scale() {
        assert_eq!(
            convert_output(
                &output(OutputKind::Sensor, 2, Some((-100.0, 100.0))),
                &IrValue::Integer(5650)
            )
            .unwrap(),
            serde_json::json!(56.5)
        );
    }

    #[test]
    fn scalar_conversion_rejects_bytes_and_range_violations() {
        let declared = output(OutputKind::Sensor, 0, Some((0.0, 10.0)));
        assert!(convert_output(&declared, &IrValue::Bytes(vec![1]))
            .unwrap_err()
            .contains("bytes"));
        assert!(convert_output(&declared, &IrValue::Integer(11))
            .unwrap_err()
            .contains("outside declared range"));
    }

    #[test]
    fn boolean_output_is_only_accepted_for_binary_sensor_kind() {
        assert_eq!(
            convert_output(
                &output(OutputKind::BinarySensor, 0, None),
                &IrValue::Boolean(true)
            )
            .unwrap(),
            Value::Bool(true)
        );
        assert!(convert_output(
            &output(OutputKind::Sensor, 0, None),
            &IrValue::Boolean(true)
        )
        .is_err());
    }

    #[test]
    fn one_wire_ir_sensor_publishes_temperature_without_fake_i2c_address() {
        let root = tempfile::tempdir().unwrap();
        let device = root.path().join(ONE_WIRE_ROM);
        std::fs::create_dir_all(&device).unwrap();
        std::fs::write(
            device.join("w1_slave"),
            "50 01 4b 46 7f ff 0c 10 1c : crc=1c YES\n50 01 4b 46 7f ff 0c 10 1c t=21125\n",
        )
        .unwrap();
        let config = BusConfig::new().with_onewire(root.path()).unwrap();
        let state = BusState::new(config).unwrap();
        let artifact = one_wire_artifact();
        let sensor = DeviceIrSensor::on_onewire(&artifact, state, ONE_WIRE_ROM).unwrap();
        assert_eq!(sensor.sensor_type(), "generic-onewire-temperature");
        assert_eq!(
            sensor.sensor_id(),
            format!("generic-onewire-temperature-{ONE_WIRE_ROM}")
        );
        assert_eq!(sensor.i2c_address(), None);
        sensor.sample().unwrap();
        let latest = sensor.latest_json().unwrap();
        assert_eq!(latest["values"]["temperature_mc"].as_f64(), Some(21_125.0));
        assert_eq!(latest["units"]["temperature_mc"], "mCel");
        assert_eq!(sensor.history_json().len(), 1);
    }

    #[test]
    fn one_wire_ir_sensor_rejects_rom_mismatch_before_reading() {
        let root = tempfile::tempdir().unwrap();
        let state = BusState::new(BusConfig::new().with_onewire(root.path()).unwrap()).unwrap();
        let artifact = one_wire_artifact();
        let error = match DeviceIrSensor::on_onewire(&artifact, state, "28-000000000002") {
            Ok(_) => panic!("mismatched ROM must be rejected"),
            Err(error) => error,
        };
        assert!(error.contains("configured ROM"));
    }

    struct Si7021Bus;

    impl i2c::I2cBackend for Si7021Bus {
        fn detect(&self, _: u16, _: Duration) -> Result<Vec<u8>, BusError> {
            Ok(vec![])
        }

        fn read(&self, _: u16, _: u8, _: &i2c::I2cReadOp, _: bool) -> Result<Vec<u8>, BusError> {
            unreachable!()
        }

        fn write(&self, _: u16, _: u8, _: &i2c::I2cWriteOp, _: bool) -> Result<(), BusError> {
            unreachable!()
        }

        fn rdwr(&self, _: u16, messages: &[i2c::I2cRdwrOp]) -> Result<Vec<Vec<u8>>, BusError> {
            use i2c::I2cRdwrOpKind::{Read, Write};
            let data = match messages {
                [i2c::I2cRdwrOp {
                    kind: Write(command),
                    ..
                }, i2c::I2cRdwrOp { kind: Read(8), .. }]
                    if command == &[0xfa, 0x0f] =>
                {
                    let mut response = vec![];
                    for byte in [0x11, 0x22, 0x33, 0x44] {
                        response.extend([byte, si_crc8(&[byte])]);
                    }
                    response
                }
                [i2c::I2cRdwrOp {
                    kind: Write(command),
                    ..
                }, i2c::I2cRdwrOp { kind: Read(6), .. }]
                    if command == &[0xfc, 0xc9] =>
                {
                    let mut response = vec![0x15, 0x62, si_crc8(&[0x15, 0x62])];
                    response.extend([0x33, 0x44, si_crc8(&[0x33, 0x44])]);
                    response
                }
                [i2c::I2cRdwrOp {
                    kind: Write(command),
                    ..
                }, i2c::I2cRdwrOp { kind: Read(3), .. }]
                    if command == &[0xe5] =>
                {
                    vec![0x80, 0x00, si_crc8(&[0x80, 0x00])]
                }
                [i2c::I2cRdwrOp {
                    kind: Write(command),
                    ..
                }, i2c::I2cRdwrOp { kind: Read(2), .. }]
                    if command == &[0xe0] =>
                {
                    vec![0x68, 0x30]
                }
                _ => panic!("unexpected SI7021 transaction: {messages:?}"),
            };
            Ok(vec![vec![], data])
        }
    }

    struct UnusedSpi;
    impl spi::SpiBackend for UnusedSpi {
        fn transfer(&self, _: &Path, _: &spi::SpiTransferOp) -> Result<Vec<u8>, BusError> {
            unreachable!()
        }
    }

    #[derive(Default)]
    struct Sht31Bus {
        bad_crc: std::sync::atomic::AtomicBool,
    }

    impl i2c::I2cBackend for Sht31Bus {
        fn detect(&self, _: u16, _: Duration) -> Result<Vec<u8>, BusError> {
            Ok(vec![])
        }

        fn read(&self, _: u16, _: u8, _: &i2c::I2cReadOp, _: bool) -> Result<Vec<u8>, BusError> {
            unreachable!()
        }

        fn write(&self, _: u16, _: u8, _: &i2c::I2cWriteOp, _: bool) -> Result<(), BusError> {
            unreachable!()
        }

        fn rdwr(&self, _: u16, messages: &[i2c::I2cRdwrOp]) -> Result<Vec<Vec<u8>>, BusError> {
            use i2c::I2cRdwrOpKind::{Read, Write};
            match messages {
                [i2c::I2cRdwrOp {
                    kind: Write(command),
                    ..
                }] if command == &[0x24, 0x00] => Ok(vec![vec![]]),
                [i2c::I2cRdwrOp { kind: Read(6), .. }] => {
                    let bad_crc = self.bad_crc.load(std::sync::atomic::Ordering::Relaxed);
                    Ok(vec![vec![0x66, 0x66, 0x93 ^ u8::from(bad_crc), 0x80, 0x00, 0xa2]])
                }
                _ => panic!("unexpected SHT31 transaction: {messages:?}"),
            }
        }
    }

    struct Bme280Bus {
        reads: Mutex<VecDeque<(Vec<u8>, Vec<u8>)>>,
    }

    impl i2c::I2cBackend for Bme280Bus {
        fn detect(&self, _: u16, _: Duration) -> Result<Vec<u8>, BusError> {
            Ok(vec![])
        }

        fn read(&self, _: u16, _: u8, _: &i2c::I2cReadOp, _: bool) -> Result<Vec<u8>, BusError> {
            unreachable!()
        }

        fn write(&self, _: u16, _: u8, _: &i2c::I2cWriteOp, _: bool) -> Result<(), BusError> {
            unreachable!()
        }

        fn rdwr(
            &self,
            address: u16,
            messages: &[i2c::I2cRdwrOp],
        ) -> Result<Vec<Vec<u8>>, BusError> {
            assert_eq!(address, 1);
            use i2c::I2cRdwrOpKind::{Read, Write};
            match messages {
                [i2c::I2cRdwrOp {
                    kind: Write(data), ..
                }] => {
                    assert!(data == &[0xf2, 1] || data == &[0xf4, 0x49]);
                    Ok(vec![vec![]])
                }
                [i2c::I2cRdwrOp {
                    kind: Write(command),
                    ..
                }, i2c::I2cRdwrOp {
                    kind: Read(length), ..
                }] => {
                    let (expected_command, data) =
                        self.reads.lock().unwrap().pop_front().ok_or_else(|| {
                            BusError::IoFailed {
                                detail: "unexpected BME280 read".into(),
                            }
                        })?;
                    assert_eq!(command, &expected_command);
                    assert_eq!(*length, data.len());
                    Ok(vec![vec![], data])
                }
                _ => panic!("unexpected BME280 transaction: {messages:?}"),
            }
        }
    }

    fn bme280_registers() -> VecDeque<(Vec<u8>, Vec<u8>)> {
        let le16 = |value: i64| (value as i16).to_le_bytes().to_vec();
        let t = [27_504, 26_435, -1_000];
        let p = [
            36_477, -10_685, 3_024, 2_855, 140, -7, 15_500, -14_600, 6_000,
        ];
        let mut calib_lo = Vec::new();
        calib_lo.extend(le16(t[0]));
        for value in &t[1..] {
            calib_lo.extend(le16(*value));
        }
        for value in p {
            calib_lo.extend(le16(value));
        }
        calib_lo.extend([0, 75]);
        let h = [362_i64, 0, 325, 50, 30];
        let mut calib_hi = le16(h[0]);
        calib_hi.extend([
            h[1] as u8,
            (h[2] >> 4) as u8,
            ((h[2] & 0xf) | ((h[3] & 0xf) << 4)) as u8,
            (h[3] >> 4) as u8,
            h[4] as u8,
        ]);
        let adc_p = 415_148_u32;
        let adc_t = 519_888_u32;
        let adc_h = 32_257_u16;
        let measurement = vec![
            (adc_p >> 12) as u8,
            (adc_p >> 4) as u8,
            ((adc_p & 0xf) << 4) as u8,
            (adc_t >> 12) as u8,
            (adc_t >> 4) as u8,
            ((adc_t & 0xf) << 4) as u8,
            (adc_h >> 8) as u8,
            adc_h as u8,
        ];
        VecDeque::from([
            (vec![0xd0], vec![0x60]),
            (vec![0x88], calib_lo),
            (vec![0xe1], calib_hi),
            (vec![0xf7], measurement),
        ])
    }

    #[test]
    fn embedded_bme280_runs_through_generic_sensor_provider() {
        let spec: ozma_device_ir::DeviceSpec =
            serde_json::from_str(include_str!("../../examples/device/bme280.device.json")).unwrap();
        let artifact =
            ozma_device_ir::decode_artifact(&ozma_device_ir::compile(&spec).unwrap()).unwrap();
        let bus_config = BusConfig::new()
            .with_i2c_allow(&["1:0x77".to_owned()])
            .unwrap();
        let bus_state = BusState::with_backends(
            bus_config,
            Arc::new(Bme280Bus {
                reads: Mutex::new(bme280_registers()),
            }),
            Arc::new(UnusedSpi),
        )
        .unwrap();
        let sensor =
            DeviceIrSensor::on_i2c_bus_with_address(&artifact, bus_state, 1, 0x77).unwrap();
        assert_eq!(sensor.sensor_type(), "bme280");
        assert_eq!(sensor.address(), 0x77);
        ExpansionSensor::sample(&sensor).unwrap();
        let latest = sensor.latest_json().unwrap();
        assert_eq!(latest["values"]["temperature"], 25.08);
        assert_eq!(latest["values"]["pressure"], 100_653.25);
        assert_eq!(latest["values"]["relative_humidity"], 63.27);
        assert_eq!(sensor.history_json().len(), 1);
    }

    #[test]
    fn bme280_address_override_requires_exact_operator_allowlist() {
        let spec: ozma_device_ir::DeviceSpec =
            serde_json::from_str(include_str!("../../examples/device/bme280.device.json")).unwrap();
        let artifact =
            ozma_device_ir::decode_artifact(&ozma_device_ir::compile(&spec).unwrap()).unwrap();
        let bus_config = BusConfig::new()
            .with_i2c_allow(&["1:0x76".to_owned()])
            .unwrap();
        let bus_state = BusState::with_backends(
            bus_config,
            Arc::new(Bme280Bus {
                reads: Mutex::new(VecDeque::new()),
            }),
            Arc::new(UnusedSpi),
        )
        .unwrap();
        let error = DeviceIrSensor::on_i2c_bus_with_address(&artifact, bus_state, 1, 0x77)
            .err()
            .expect("unallowlisted BME280 address must be rejected");
        assert!(error.contains("not allowlisted"));
        assert!(error.contains("0x77"));
    }

    struct Ina226ProviderBus;

    impl i2c::I2cBackend for Ina226ProviderBus {
        fn detect(&self, _: u16, _: Duration) -> Result<Vec<u8>, BusError> {
            Ok(vec![])
        }

        fn read(&self, _: u16, _: u8, _: &i2c::I2cReadOp, _: bool) -> Result<Vec<u8>, BusError> {
            unreachable!()
        }

        fn write(&self, _: u16, _: u8, _: &i2c::I2cWriteOp, _: bool) -> Result<(), BusError> {
            unreachable!()
        }

        fn rdwr(&self, bus: u16, messages: &[i2c::I2cRdwrOp]) -> Result<Vec<Vec<u8>>, BusError> {
            assert_eq!(bus, 1);
            use i2c::I2cRdwrOpKind::{Read, Write};
            match messages {
                [i2c::I2cRdwrOp {
                    kind: Write(data), ..
                }] => {
                    assert!(data == &[0, 0x41, 0x27] || data == &[5, 0x0a, 0]);
                    Ok(vec![vec![]])
                }
                [i2c::I2cRdwrOp {
                    kind: Write(command),
                    ..
                }, i2c::I2cRdwrOp {
                    kind: Read(length), ..
                }] => {
                    let data = match command.as_slice() {
                        [2] => vec![0x25, 0x70],
                        [4] => vec![0x27, 0x10],
                        [3] => vec![0x12, 0xb8],
                        [6] => vec![0, 0],
                        _ => {
                            return Err(BusError::IoFailed {
                                detail: format!("unexpected INA226 register {command:?}"),
                            })
                        }
                    };
                    assert_eq!(*length, data.len());
                    Ok(vec![vec![], data])
                }
                _ => panic!("unexpected INA226 transaction: {messages:?}"),
            }
        }
    }

    #[test]
    fn ina226_catalog_artifact_runs_through_generic_sensor_provider() {
        let spec: ozma_device_ir::DeviceSpec =
            serde_json::from_str(include_str!("../../examples/device/ina226.device.json")).unwrap();
        let artifact =
            ozma_device_ir::decode_artifact(&ozma_device_ir::compile(&spec).unwrap()).unwrap();
        let bus_config = BusConfig::new()
            .with_i2c_allow(&["1:0x41".to_owned()])
            .unwrap();
        let bus_state =
            BusState::with_backends(bus_config, Arc::new(Ina226ProviderBus), Arc::new(UnusedSpi))
                .unwrap();
        let params = BTreeMap::from([("shunt_microohms".into(), IrValue::Integer(2_000))]);
        let sensor = DeviceIrSensor::on_i2c_bus_with_address_and_startup_control(
            &artifact,
            bus_state,
            1,
            0x41,
            "configure".into(),
            params,
        )
        .unwrap();
        assert_eq!(sensor.sensor_type(), "ina226");
        ExpansionSensor::sample(&sensor).unwrap();
        let latest = sensor.latest_json().unwrap();
        assert_eq!(latest["values"]["current_ma"].as_f64(), Some(10_000.0));
        assert_eq!(latest["values"]["voltage_v"].as_f64(), Some(11.98));
        assert_eq!(latest["values"]["power_mw"].as_f64(), Some(119_800.0));
        assert_eq!(sensor.history_json().len(), 1);

        let denied_config = BusConfig::new()
            .with_i2c_allow(&["1:0x40".to_owned()])
            .unwrap();
        let denied_state = BusState::with_backends(
            denied_config,
            Arc::new(Ina226ProviderBus),
            Arc::new(UnusedSpi),
        )
        .unwrap();
        let error = match DeviceIrSensor::on_i2c_bus_with_address_and_startup_control(
            &artifact,
            denied_state,
            1,
            0x41,
            "configure".into(),
            BTreeMap::from([("shunt_microohms".into(), IrValue::Integer(2_000))]),
        ) {
            Ok(_) => panic!("startup controls must not bypass I²C allowlists"),
            Err(error) => error,
        };
        assert!(error.contains("not allowlisted"));
        assert!(error.contains("--i2c-allow 1:0x41"));
    }

    #[test]
    fn startup_control_json_is_typed_bounded_and_artifact_scoped() {
        let spec: ozma_device_ir::DeviceSpec = serde_json::from_str(include_str!(
            "../../examples/device/ina226.device.json"
        ))
        .unwrap();
        let artifact =
            ozma_device_ir::decode_artifact(&ozma_device_ir::compile(&spec).unwrap()).unwrap();
        let params = DeviceIrSensor::parse_startup_control_params(
            &artifact,
            "configure",
            r#"{"shunt_microohms":2000}"#,
        )
        .unwrap();
        assert_eq!(params.get("shunt_microohms"), Some(&IrValue::Integer(2_000)));

        for (json, expected) in [
            (r#"{"unknown":1}"#, "unknown parameter"),
            (r#"{"shunt_microohms":1.5}"#, "signed JSON integer"),
            (r#"{"shunt_microohms":50}"#, "outside its declared range"),
            (r#"{"shunt_microohms":2000"#, "not valid JSON"),
        ] {
            let error = DeviceIrSensor::parse_startup_control_params(&artifact, "configure", json)
                .unwrap_err();
            assert!(error.contains(expected), "{json}: {error}");
        }
        assert!(DeviceIrSensor::parse_startup_control_params(&artifact, "missing", "{}")
            .unwrap_err()
            .contains("has no control"));
        assert!(DeviceIrSensor::parse_startup_control_params(&artifact, "configure", "{}")
            .unwrap_err()
            .contains("required startup parameter"));
    }

    fn si_crc8(bytes: &[u8]) -> u8 {
        let mut crc = 0;
        for byte in bytes {
            crc ^= byte;
            for _ in 0..8 {
                crc = if crc & 0x80 != 0 {
                    (crc << 1) ^ 0x31
                } else {
                    crc << 1
                };
            }
        }
        crc
    }

    #[test]
    fn provider_runs_ir_and_exposes_named_values_units_and_metrics() {
        let spec: ozma_device_ir::DeviceSpec =
            serde_json::from_str(include_str!("../../examples/device/si7021.device.json")).unwrap();
        let artifact =
            ozma_device_ir::decode_artifact(&ozma_device_ir::compile(&spec).unwrap()).unwrap();
        let bus_config = BusConfig::new()
            .with_i2c_allow(&["1:0x40".to_owned()])
            .unwrap();
        let bus_state =
            BusState::with_backends(bus_config, Arc::new(Si7021Bus), Arc::new(UnusedSpi)).unwrap();
        let sensor = DeviceIrSensor::new(
            &artifact,
            bus_state,
            BTreeMap::from([("i2c".into(), 1)]),
            BTreeMap::new(),
        )
        .unwrap();

        ExpansionSensor::sample(&sensor).unwrap();
        let latest = sensor.latest_json().unwrap();
        assert_eq!(latest["values"]["relative_humidity"], 56.5);
        assert_eq!(latest["values"]["temperature"], 24.66);
        assert_eq!(latest["units"]["relative_humidity"], "%RH");
        assert_eq!(sensor.history_json().len(), 1);
        let metrics = sensor.metrics_json().unwrap();
        assert_eq!(metrics["sensor.si7021.relative_humidity"], 56.5);
        assert_eq!(metrics["sensor.si7021.temperature"], 24.66);
    }

    #[tokio::test]
    async fn migrated_sht31_definition_runs_through_the_node_provider() {
        use crate::controller_compat::{CompatStats, ConnectionInfo, ConnectionState, legacy_router};
        use axum::body::{Body, to_bytes};
        use axum::http::{Request, StatusCode};
        use tower::ServiceExt;

        let artifact = crate::device_registry::embedded_catalog()
            .unwrap()
            .into_iter()
            .find(|artifact| artifact.device_id == "sht31")
            .expect("SHT31 is an embedded Device IR artifact");
        let bus_config = BusConfig::new()
            .with_i2c_allow(&["1:0x44".to_owned()])
            .unwrap();
        let bus = Arc::new(Sht31Bus::default());
        let bus_state = BusState::with_backends(bus_config, bus.clone(), Arc::new(UnusedSpi)).unwrap();
        let sensor = Arc::new(DeviceIrSensor::on_i2c_bus(&artifact, bus_state, 1).unwrap());
        assert_eq!(sensor.sensor_type(), "sht31");
        assert_eq!(sensor.address(), 0x44);
        assert_eq!(
            sensor.sampling_interval(),
            crate::expansion_sensors::SAMPLE_INTERVAL
        );
        assert!(sensor.latest_json().is_none());
        let provider = sensor.provider_evidence().unwrap();
        assert_eq!(provider["artifact_id"], "sht31");
        assert_eq!(provider["spec_digest"], artifact.spec_digest);
        assert_eq!(
            provider["provenance"]["source"],
            artifact.spec.provenance.source
        );
        assert_eq!(
            provider["bindings"][0],
            serde_json::json!({
                "id": "i2c", "kind": "i2c", "bus": 1, "address": 68, "ten_bit": false,
            })
        );

        sensor.sample().unwrap();
        let latest = sensor.latest_json().unwrap();
        assert_eq!(latest["values"]["temperature"], 25.0);
        assert_eq!(latest["values"]["relative_humidity"], 50.0);

        let app = legacy_router(
            ConnectionState::new(
                ConnectionInfo::new("fixture-node", "hardware", 7382, 7384, 7331, "none"),
                CompatStats::default(),
            )
            .with_expansion_sensor(Some(sensor.clone())),
        );
        let response = app
            .clone()
            .oneshot(Request::get("/sensors").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), 8192).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            &body["sensors"][0]["provider"],
            sensor.provider_evidence().unwrap()
        );
        assert_eq!(body["sensors"][0]["values"], latest["values"]);
        assert_eq!(body["sensors"][0]["sample_current"], true);

        bus.bad_crc.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(sensor.sample().is_err());
        let response = app
            .oneshot(Request::get("/sensors").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let bytes = to_bytes(response.into_body(), 8192).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["sensors"][0]["sample_current"], false);
        assert_eq!(body["sensors"][0]["values"], latest["values"]);
    }

    struct Scd40ProviderBus;

    impl i2c::I2cBackend for Scd40ProviderBus {
        fn detect(&self, _: u16, _: Duration) -> Result<Vec<u8>, BusError> {
            Ok(vec![])
        }

        fn read(&self, _: u16, _: u8, _: &i2c::I2cReadOp, _: bool) -> Result<Vec<u8>, BusError> {
            unreachable!()
        }

        fn write(&self, _: u16, _: u8, _: &i2c::I2cWriteOp, _: bool) -> Result<(), BusError> {
            unreachable!()
        }

        fn rdwr(&self, bus: u16, messages: &[i2c::I2cRdwrOp]) -> Result<Vec<Vec<u8>>, BusError> {
            assert_eq!(bus, 1);
            use i2c::I2cRdwrOpKind::{Read, Write};
            match messages {
                [i2c::I2cRdwrOp {
                    kind: Write(command),
                    ..
                }] => {
                    assert!(command == &[0x21, 0xb1] || command == &[0xec, 0x05]);
                    Ok(vec![vec![]])
                }
                [i2c::I2cRdwrOp { kind: Read(9), .. }] => {
                    // SCD4x v1.7 §3.6.2 published 500 ppm / 25 °C / 37 %RH frame.
                    Ok(vec![vec![
                        0x01, 0xf4, 0x33, 0x66, 0x67, 0xa2, 0x5e, 0xb9, 0x3c,
                    ]])
                }
                _ => panic!("unexpected SCD40 transaction: {messages:?}"),
            }
        }
    }

    #[test]
    fn scd40_catalog_provider_uses_declared_interval_startup_and_exact_allowlist() {
        let spec: ozma_device_ir::DeviceSpec =
            serde_json::from_str(include_str!("../../examples/device/scd40.device.json")).unwrap();
        let artifact =
            ozma_device_ir::decode_artifact(&ozma_device_ir::compile(&spec).unwrap()).unwrap();
        let bus_config = BusConfig::new()
            .with_i2c_allow(&["1:0x62".to_owned()])
            .unwrap();
        let bus_state =
            BusState::with_backends(bus_config, Arc::new(Scd40ProviderBus), Arc::new(UnusedSpi))
                .unwrap();
        let sensor = DeviceIrSensor::on_i2c_bus_with_startup_control(
            &artifact,
            bus_state,
            1,
            "start_periodic_measurement".to_owned(),
            BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(sensor.address(), 0x62);
        assert_eq!(sensor.sampling_interval(), Duration::from_secs(5));
        ExpansionSensor::sample(&sensor).unwrap();
        let latest = sensor.latest_json().unwrap();
        assert_eq!(latest["values"]["co2"].as_f64(), Some(500.0));
        assert_eq!(latest["values"]["temperature"], 25.0);
        assert_eq!(latest["values"]["relative_humidity"], 37.0);

        let denied_config = BusConfig::new()
            .with_i2c_allow(&["1:0x61".to_owned()])
            .unwrap();
        let denied_state = BusState::with_backends(
            denied_config,
            Arc::new(Scd40ProviderBus),
            Arc::new(UnusedSpi),
        )
        .unwrap();
        let error = match DeviceIrSensor::on_i2c_bus(&artifact, denied_state, 1) {
            Ok(_) => panic!("unallowlisted SCD40 target must be rejected"),
            Err(error) => error,
        };
        assert!(error.contains("--i2c-allow 1:0x62"));
    }

    struct Stusb4500ProviderBus;

    impl i2c::I2cBackend for Stusb4500ProviderBus {
        fn detect(&self, _: u16, _: Duration) -> Result<Vec<u8>, BusError> {
            Ok(vec![])
        }

        fn read(&self, _: u16, _: u8, _: &i2c::I2cReadOp, _: bool) -> Result<Vec<u8>, BusError> {
            unreachable!()
        }

        fn write(&self, _: u16, _: u8, _: &i2c::I2cWriteOp, _: bool) -> Result<(), BusError> {
            unreachable!()
        }

        fn rdwr(&self, bus: u16, messages: &[i2c::I2cRdwrOp]) -> Result<Vec<Vec<u8>>, BusError> {
            assert_eq!(bus, 1);
            assert!(messages.iter().all(|message| message.address == 0x2b));
            use i2c::I2cRdwrOpKind::{Read, Write};
            match messages {
                [i2c::I2cRdwrOp {
                    kind: Write(pointer),
                    ..
                }, i2c::I2cRdwrOp { kind: Read(1), .. }]
                    if pointer == &[0x0e] =>
                {
                    Ok(vec![vec![], vec![0x21]])
                }
                [i2c::I2cRdwrOp {
                    kind: Write(pointer),
                    ..
                }, i2c::I2cRdwrOp { kind: Read(1), .. }]
                    if pointer == &[0x11] =>
                {
                    Ok(vec![vec![], vec![0x16]])
                }
                [i2c::I2cRdwrOp {
                    kind: Write(pointer),
                    ..
                }, i2c::I2cRdwrOp { kind: Read(1), .. }]
                    if pointer == &[0x15] =>
                {
                    Ok(vec![vec![], vec![0x82]])
                }
                _ => panic!("unexpected STUSB4500 transaction: {messages:?}"),
            }
        }
    }

    #[test]
    fn stusb4500_catalog_provider_reads_only_status_registers_and_decodes_fields() {
        let spec: ozma_device_ir::DeviceSpec =
            serde_json::from_str(include_str!("../../examples/device/stusb4500.device.json"))
                .unwrap();
        let artifact =
            ozma_device_ir::decode_artifact(&ozma_device_ir::compile(&spec).unwrap()).unwrap();
        let bus_config = BusConfig::new()
            .with_i2c_allow(&["1:0x2b".to_owned()])
            .unwrap();
        let bus_state = BusState::with_backends(
            bus_config,
            Arc::new(Stusb4500ProviderBus),
            Arc::new(UnusedSpi),
        )
        .unwrap();
        let sensor =
            DeviceIrSensor::on_i2c_bus_with_address(&artifact, bus_state, 1, 0x2b).unwrap();
        assert_eq!(sensor.address(), 0x2b);
        assert_eq!(sensor.sampling_interval(), Duration::from_secs(2));
        ExpansionSensor::sample(&sensor).unwrap();
        let latest = sensor.latest_json().unwrap();
        assert_eq!(latest["values"]["attached"], true);
        assert_eq!(latest["values"]["attached_device"].as_f64(), Some(1.0));
        assert_eq!(latest["values"]["power_mode"].as_f64(), Some(0.0));
        assert_eq!(latest["values"]["data_mode"].as_f64(), Some(0.0));
        assert_eq!(latest["values"]["looking_for_connection"], false);
        assert_eq!(latest["values"]["connect_result"].as_f64(), Some(1.0));
        assert_eq!(latest["values"]["cc1_state"].as_f64(), Some(2.0));
        assert_eq!(latest["values"]["cc2_state"].as_f64(), Some(1.0));
        assert_eq!(latest["values"]["reverse_cc2"], true);
        assert_eq!(latest["values"]["typec_fsm_state"].as_f64(), Some(2.0));

        let denied_config = BusConfig::new()
            .with_i2c_allow(&["1:0x28".to_owned()])
            .unwrap();
        let denied_state = BusState::with_backends(
            denied_config,
            Arc::new(Stusb4500ProviderBus),
            Arc::new(UnusedSpi),
        )
        .unwrap();
        let error = match DeviceIrSensor::on_i2c_bus_with_address(&artifact, denied_state, 1, 0x2b)
        {
            Ok(_) => panic!("STUSB4500 reads must require the exact address allowlist"),
            Err(error) => error,
        };
        assert!(error.contains("--i2c-allow 1:0x2b"));
    }

    struct Lis3dhProviderBus;

    impl i2c::I2cBackend for Lis3dhProviderBus {
        fn detect(&self, _: u16, _: Duration) -> Result<Vec<u8>, BusError> {
            Ok(vec![])
        }

        fn read(&self, _: u16, _: u8, _: &i2c::I2cReadOp, _: bool) -> Result<Vec<u8>, BusError> {
            unreachable!()
        }

        fn write(&self, _: u16, _: u8, _: &i2c::I2cWriteOp, _: bool) -> Result<(), BusError> {
            unreachable!()
        }

        fn rdwr(&self, bus: u16, messages: &[i2c::I2cRdwrOp]) -> Result<Vec<Vec<u8>>, BusError> {
            assert_eq!(bus, 1);
            use i2c::I2cRdwrOpKind::{Read, Write};
            match messages {
                [i2c::I2cRdwrOp {
                    kind: Write(command),
                    ..
                }] if command == &[0x20, 0x57] || command == &[0x23, 0x88] => Ok(vec![vec![]]),
                [i2c::I2cRdwrOp {
                    kind: Write(command),
                    ..
                }, i2c::I2cRdwrOp { kind: Read(1), .. }]
                    if command == &[0x0f] =>
                {
                    Ok(vec![vec![], vec![0x33]])
                }
                [i2c::I2cRdwrOp {
                    kind: Write(command),
                    ..
                }, i2c::I2cRdwrOp { kind: Read(6), .. }]
                    if command == &[0xa8] =>
                {
                    // -1234 mg, +500 mg and +1000 mg in 12-bit HR, left-aligned format.
                    Ok(vec![vec![], vec![0xe0, 0xb2, 0x40, 0x1f, 0x80, 0x3e]])
                }
                _ => panic!("unexpected LIS3DH transaction: {messages:?}"),
            }
        }
    }

    #[test]
    fn lis3dh_catalog_provider_uses_generic_sensor_and_exact_allowlist() {
        let spec: ozma_device_ir::DeviceSpec =
            serde_json::from_str(include_str!("../../examples/device/lis3dh.device.json")).unwrap();
        let artifact =
            ozma_device_ir::decode_artifact(&ozma_device_ir::compile(&spec).unwrap()).unwrap();
        let bus_config = BusConfig::new()
            .with_i2c_allow(&["1:0x18".to_owned()])
            .unwrap();
        let bus_state =
            BusState::with_backends(bus_config, Arc::new(Lis3dhProviderBus), Arc::new(UnusedSpi))
                .unwrap();
        let sensor = DeviceIrSensor::on_i2c_bus(&artifact, bus_state, 1).unwrap();
        assert_eq!(sensor.address(), 0x18);
        assert_eq!(sensor.sensor_type(), "lis3dh");
        ExpansionSensor::sample(&sensor).unwrap();
        let latest = sensor.latest_json().unwrap();
        assert_eq!(
            latest["values"]["acceleration_x_mg"].as_f64(),
            Some(-1234.0)
        );
        assert_eq!(latest["values"]["acceleration_y_mg"].as_f64(), Some(500.0));
        assert_eq!(latest["values"]["acceleration_z_mg"].as_f64(), Some(1000.0));

        let denied_config = BusConfig::new()
            .with_i2c_allow(&["1:0x19".to_owned()])
            .unwrap();
        let denied_state = BusState::with_backends(
            denied_config,
            Arc::new(Lis3dhProviderBus),
            Arc::new(UnusedSpi),
        )
        .unwrap();
        let error = match DeviceIrSensor::on_i2c_bus(&artifact, denied_state, 1) {
            Ok(_) => panic!("unallowlisted LIS3DH target must be rejected"),
            Err(error) => error,
        };
        assert!(error.contains("--i2c-allow 1:0x18"));
    }

    struct Adxl345ProviderBus;

    impl i2c::I2cBackend for Adxl345ProviderBus {
        fn detect(&self, _: u16, _: Duration) -> Result<Vec<u8>, BusError> {
            Ok(vec![])
        }

        fn read(&self, _: u16, _: u8, _: &i2c::I2cReadOp, _: bool) -> Result<Vec<u8>, BusError> {
            unreachable!()
        }

        fn write(&self, _: u16, _: u8, _: &i2c::I2cWriteOp, _: bool) -> Result<(), BusError> {
            unreachable!()
        }

        fn rdwr(&self, bus: u16, messages: &[i2c::I2cRdwrOp]) -> Result<Vec<Vec<u8>>, BusError> {
            assert_eq!(bus, 1);
            use i2c::I2cRdwrOpKind::{Read, Write};
            match messages {
                [i2c::I2cRdwrOp {
                    kind: Write(command),
                    ..
                }, i2c::I2cRdwrOp { kind: Read(1), .. }]
                    if command == &[0x00] =>
                {
                    Ok(vec![vec![], vec![0xe5]])
                }
                [i2c::I2cRdwrOp {
                    kind: Write(command),
                    ..
                }] if command == &[0x2c, 0x0a]
                    || command == &[0x31, 0x08]
                    || command == &[0x2d, 0x08] =>
                {
                    Ok(vec![vec![]])
                }
                [i2c::I2cRdwrOp {
                    kind: Write(command),
                    ..
                }, i2c::I2cRdwrOp { kind: Read(6), .. }]
                    if command == &[0x32] =>
                {
                    // Signed -128, +256, +64 counts -> -500, +1000, +250 mg.
                    Ok(vec![vec![], vec![0x80, 0xff, 0x00, 0x01, 0x40, 0x00]])
                }
                _ => panic!("unexpected ADXL345 transaction: {messages:?}"),
            }
        }
    }

    #[test]
    fn adxl345_catalog_provider_uses_generic_sensor_and_exact_allowlist() {
        let spec: ozma_device_ir::DeviceSpec =
            serde_json::from_str(include_str!("../../examples/device/adxl345.device.json"))
                .unwrap();
        let artifact =
            ozma_device_ir::decode_artifact(&ozma_device_ir::compile(&spec).unwrap()).unwrap();
        let bus_config = BusConfig::new()
            .with_i2c_allow(&["1:0x53".to_owned()])
            .unwrap();
        let bus_state = BusState::with_backends(
            bus_config,
            Arc::new(Adxl345ProviderBus),
            Arc::new(UnusedSpi),
        )
        .unwrap();
        let sensor = DeviceIrSensor::on_i2c_bus(&artifact, bus_state, 1).unwrap();
        assert_eq!(sensor.address(), 0x53);
        assert_eq!(sensor.sensor_type(), "adxl345");
        ExpansionSensor::sample(&sensor).unwrap();
        let latest = sensor.latest_json().unwrap();
        assert_eq!(latest["values"]["acceleration_x_mg"].as_f64(), Some(-500.0));
        assert_eq!(latest["values"]["acceleration_y_mg"].as_f64(), Some(1000.0));
        assert_eq!(latest["values"]["acceleration_z_mg"].as_f64(), Some(250.0));

        let denied_config = BusConfig::new()
            .with_i2c_allow(&["1:0x52".to_owned()])
            .unwrap();
        let denied_state = BusState::with_backends(
            denied_config,
            Arc::new(Adxl345ProviderBus),
            Arc::new(UnusedSpi),
        )
        .unwrap();
        let error = match DeviceIrSensor::on_i2c_bus(&artifact, denied_state, 1) {
            Ok(_) => panic!("unallowlisted ADXL345 target must be rejected"),
            Err(error) => error,
        };
        assert!(error.contains("--i2c-allow 1:0x53"));
    }

    #[test]
    fn sht31_address_override_is_allowlisted_and_reported() {
        let spec: ozma_device_ir::DeviceSpec =
            serde_json::from_str(include_str!("../../examples/device/sht31.device.json")).unwrap();
        let artifact =
            ozma_device_ir::decode_artifact(&ozma_device_ir::compile(&spec).unwrap()).unwrap();
        let bus_config = BusConfig::new()
            .with_i2c_allow(&["1:0x45".to_owned()])
            .unwrap();
        let bus_state =
            BusState::with_backends(bus_config, Arc::new(Sht31Bus::default()), Arc::new(UnusedSpi)).unwrap();
        let sensor =
            DeviceIrSensor::on_i2c_bus_with_address(&artifact, bus_state, 1, 0x45).unwrap();
        assert_eq!(sensor.address(), 0x45);
        assert_eq!(sensor.sensor_type(), "sht31");
    }

    #[test]
    fn i2c_constructor_requires_operator_allowlist_for_spec_address() {
        let spec: ozma_device_ir::DeviceSpec =
            serde_json::from_str(include_str!("../../examples/device/si7021.device.json")).unwrap();
        let artifact =
            ozma_device_ir::decode_artifact(&ozma_device_ir::compile(&spec).unwrap()).unwrap();
        let state =
            BusState::with_backends(BusConfig::new(), Arc::new(Si7021Bus), Arc::new(UnusedSpi))
                .unwrap();
        let error = match DeviceIrSensor::on_i2c_bus(&artifact, state, 1) {
            Ok(_) => panic!("unallowlisted device IR target must be rejected"),
            Err(error) => error,
        };
        assert!(error.contains("not allowlisted"));
        assert!(error.contains("--i2c-allow 1:0x40"));
    }
}
