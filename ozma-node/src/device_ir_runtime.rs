// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Thread-safe, library-facing runtime for complete device IR artifacts.
//!
//! [`DeviceIrRuntime`] is deliberately independent of the legacy sensor
//! provider.  A device may have no sensor outputs at all and may instead use
//! named controls to perform actuator or other bus operations.  The runtime
//! keeps one interpreter instance for the lifetime of the handle, so variables
//! and initialization results persist across samples and controls.

use crate::buses::{device_ir::DeviceRunner, BusState};
use crate::serial::{SerialParity, SerialService};
use ozma_device_ir::{
    Bus, CompiledArtifact, ExecutionError, ExecutionResult, Output, OutputKind, Parity, Value,
};
use std::collections::BTreeMap;
use std::sync::Mutex;
use thiserror::Error;

/// Values emitted by a device IR phase, keyed by the artifact's output ID.
///
/// The values remain typed as the IR runtime's [`Value`] rather than being
/// converted to JSON or to the legacy sensor representation.
pub type DeviceIrValues = BTreeMap<String, Value>;

/// Check an external UART control binding before runtime initialization. The
/// map must name the artifact's sole UART bus exactly, and its existing
/// SerialService must already carry the declared line settings.
pub fn validate_uart_service_bindings(
    artifact: &CompiledArtifact,
    services: &BTreeMap<String, SerialService>,
) -> Result<(), String> {
    let uart_bindings: Vec<_> = artifact
        .spec
        .buses
        .iter()
        .filter(|binding| matches!(binding.bus, Bus::Uart { .. }))
        .collect();
    if uart_bindings.len() != 1 {
        return Err(format!(
            "UART Device IR control requires exactly one UART binding; found {}",
            uart_bindings.len()
        ));
    }
    let binding = uart_bindings[0];
    if services.len() != 1 || !services.contains_key(&binding.id) {
        return Err(format!(
            "UART service map must contain exactly artifact binding `{}`",
            binding.id
        ));
    }
    let service = &services[&binding.id];
    let Bus::Uart {
        baud,
        data_bits,
        parity,
        stop_bits,
        ..
    } = &binding.bus
    else {
        unreachable!("binding was filtered as UART")
    };
    let expected_parity = match parity {
        Parity::None => SerialParity::None,
        Parity::Even => SerialParity::Even,
        Parity::Odd => SerialParity::Odd,
    };
    let line = service.status().line;
    if line.baud_rate != *baud
        || line.data_bits != *data_bits
        || line.parity != expected_parity
        || line.stop_bits != *stop_bits
    {
        return Err(format!(
            "UART binding `{}` line settings do not match the configured serial service",
            binding.id
        ));
    }
    Ok(())
}

#[derive(Debug, Error)]
pub enum DeviceIrRuntimeError {
    #[error("device IR execution failed: {0}")]
    Execution(#[from] ExecutionError),
    #[error("device IR emitted undeclared output `{name}`")]
    UndeclaredOutput { name: String },
    #[error(
        "device IR output `{name}` emitted {actual} but its declared kind `{declared}` requires {expected}"
    )]
    OutputType {
        name: String,
        declared: String,
        expected: &'static str,
        actual: &'static str,
    },
    #[error("device IR numeric output `{name}` has unsupported decimal_places {decimal_places}")]
    OutputScale { name: String, decimal_places: u8 },
    #[error(
        "device IR numeric output `{name}` value {scaled} is outside declared range [{min}, {max}]"
    )]
    OutputRange {
        name: String,
        scaled: f64,
        min: f64,
        max: f64,
    },
}

struct RuntimeState {
    runner: DeviceRunner,
}

/// A persistent, thread-safe runtime for one already-decoded device artifact.
///
/// The artifact's logical I²C IDs are resolved through `i2c_bus_numbers`, and
/// logical SPI IDs through `spi_device_paths`.  Both mappings are explicit;
/// the underlying [`BusState`] still applies its allowlists on every transfer.
/// Construction accepts artifacts with an empty `outputs` list, which is useful
/// for control-only devices.
pub struct DeviceIrRuntime {
    outputs: BTreeMap<String, Output>,
    state: Mutex<RuntimeState>,
}

impl DeviceIrRuntime {
    /// Create a runtime from one decoded artifact.
    pub fn new(
        artifact: &CompiledArtifact,
        bus_state: BusState,
        i2c_bus_numbers: BTreeMap<String, u16>,
        spi_device_paths: BTreeMap<String, String>,
    ) -> Result<Self, DeviceIrRuntimeError> {
        let outputs = artifact
            .spec
            .outputs
            .iter()
            .cloned()
            .map(|output| (output.id.clone(), output))
            .collect();
        let runner = DeviceRunner::new(artifact, bus_state, i2c_bus_numbers)?
            .with_spi_device_paths(spi_device_paths);
        Ok(Self {
            outputs,
            state: Mutex::new(RuntimeState { runner }),
        })
    }

    /// Create a runtime while consuming an already-decoded artifact.
    ///
    /// This is equivalent to [`Self::new`] and is convenient when the artifact
    /// will not be used by a registry after the runtime is configured.
    pub fn from_artifact(
        artifact: CompiledArtifact,
        bus_state: BusState,
        i2c_bus_numbers: BTreeMap<String, u16>,
        spi_device_paths: BTreeMap<String, String>,
    ) -> Result<Self, DeviceIrRuntimeError> {
        Self::new(&artifact, bus_state, i2c_bus_numbers, spi_device_paths)
    }

    /// Attach explicitly configured serial services for UART bindings. Serial
    /// service device paths and line settings remain operator-owned, and the
    /// runtime checks each IR UART binding against those settings before I/O.
    pub fn with_serial_services(self, services: BTreeMap<String, SerialService>) -> Self {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.runner.set_serial_services(services);
        drop(state);
        self
    }

    /// Apply operator-selected logical I²C target overrides. BusState still
    /// checks each final target against its exact allowlist at transfer time.
    pub fn with_i2c_addresses(self, addresses: BTreeMap<String, u16>) -> Self {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.runner.set_i2c_addresses(addresses);
        drop(state);
        self
    }

    /// Attach explicit operator-selected IIO device/channel mappings for
    /// logical ADC buses. The underlying BusState checks the exact channel
    /// allowlist for every sample.
    pub fn with_adc_channels(self, channels: BTreeMap<String, (String, String)>) -> Self {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.runner.set_adc_channels(channels);
        drop(state);
        self
    }

    /// Run the initialization phase once and return its emitted values.
    pub fn initialize(&self) -> Result<DeviceIrValues, DeviceIrRuntimeError> {
        self.execute(|runner| runner.initialize())
    }

    /// Run one sample phase and return its emitted values.
    pub fn sample(&self) -> Result<DeviceIrValues, DeviceIrRuntimeError> {
        self.execute(|runner| runner.sample())
    }

    /// Run a named control phase and return its emitted values.
    pub fn control(&self, name: &str) -> Result<DeviceIrValues, DeviceIrRuntimeError> {
        self.execute(|runner| runner.control(name))
    }

    pub fn control_with_params(
        &self,
        name: &str,
        params: BTreeMap<String, Value>,
    ) -> Result<DeviceIrValues, DeviceIrRuntimeError> {
        self.execute(|runner| runner.control_with_params(name, &params))
    }

    /// Return the latest persistent values emitted by the interpreter.
    pub fn values(&self) -> Result<DeviceIrValues, DeviceIrRuntimeError> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let values = state.runner.values().clone();
        self.validate_values(&values)?;
        Ok(values)
    }

    /// Return the artifact's declared outputs and their metadata.
    pub fn outputs(&self) -> &BTreeMap<String, Output> {
        &self.outputs
    }

    fn execute<F>(&self, operation: F) -> Result<DeviceIrValues, DeviceIrRuntimeError>
    where
        F: FnOnce(&mut DeviceRunner) -> Result<ExecutionResult, ExecutionError>,
    {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let result = operation(&mut state.runner)?;
        self.validate_values(&result.values)?;
        Ok(result.values)
    }

    fn validate_values(&self, values: &DeviceIrValues) -> Result<(), DeviceIrRuntimeError> {
        for (name, value) in values {
            let output = self
                .outputs
                .get(name)
                .ok_or_else(|| DeviceIrRuntimeError::UndeclaredOutput { name: name.clone() })?;
            let (expected, actual) = match (&output.kind, value) {
                (OutputKind::BinarySensor | OutputKind::DigitalOutput, Value::Boolean(_)) => {
                    (None, None)
                }
                (OutputKind::BinarySensor | OutputKind::DigitalOutput, value) => {
                    (Some("boolean"), Some(value_type(value)))
                }
                (_, Value::Integer(_)) => (None, None),
                (_, value) => (Some("integer"), Some(value_type(value))),
            };
            if let (Some(expected), Some(actual)) = (expected, actual) {
                return Err(DeviceIrRuntimeError::OutputType {
                    name: name.clone(),
                    declared: format!("{:?}", output.kind),
                    expected,
                    actual,
                });
            }
            if let Value::Integer(value) = value {
                if output.decimal_places > 6 {
                    return Err(DeviceIrRuntimeError::OutputScale {
                        name: name.clone(),
                        decimal_places: output.decimal_places,
                    });
                }
                if let Some((min, max)) = output.range {
                    let divisor = 10_f64.powi(i32::from(output.decimal_places));
                    let scaled = *value as f64 / divisor;
                    if !scaled.is_finite() {
                        return Err(DeviceIrRuntimeError::OutputRange {
                            name: name.clone(),
                            scaled,
                            min,
                            max,
                        });
                    }
                    if scaled < min || scaled > max {
                        return Err(DeviceIrRuntimeError::OutputRange {
                            name: name.clone(),
                            scaled,
                            min,
                            max,
                        });
                    }
                }
            }
        }
        Ok(())
    }
}

fn value_type(value: &Value) -> &'static str {
    match value {
        Value::Integer(_) => "integer",
        Value::Boolean(_) => "boolean",
        Value::Bytes(_) => "bytes",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buses::{i2c, spi, BusConfig, BusError};
    use ozma_device_ir::{
        compile, Bus, BusBinding, Confidence, Control, DeviceSpec, Expr, OutputKind, Program,
        Provenance, SourceRef, Step, IR_VERSION,
    };
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    #[derive(Clone, Default)]
    struct FakeI2c {
        rdwr_calls: Arc<Mutex<usize>>,
    }

    impl i2c::I2cBackend for FakeI2c {
        fn detect(&self, _: u16, _: Duration) -> Result<Vec<u8>, BusError> {
            Ok(vec![])
        }

        fn read(&self, _: u16, _: u8, _: &i2c::I2cReadOp, _: bool) -> Result<Vec<u8>, BusError> {
            Ok(vec![])
        }

        fn write(&self, _: u16, _: u8, _: &i2c::I2cWriteOp, _: bool) -> Result<(), BusError> {
            Ok(())
        }

        fn rdwr(&self, _: u16, messages: &[i2c::I2cRdwrOp]) -> Result<Vec<Vec<u8>>, BusError> {
            *self.rdwr_calls.lock().unwrap() += 1;
            Ok(messages
                .iter()
                .map(|message| match &message.kind {
                    i2c::I2cRdwrOpKind::Write(_) => vec![],
                    i2c::I2cRdwrOpKind::Read(length) => vec![0; *length],
                })
                .collect())
        }
    }

    fn control_only_artifact() -> CompiledArtifact {
        let spec = DeviceSpec {
            ir_version: IR_VERSION,
            id: "control-only".into(),
            name: "Control-only test device".into(),
            provenance: Provenance {
                source: "test".into(),
                revision: None,
                references: vec![],
            },
            buses: vec![BusBinding {
                id: "control_bus".into(),
                bus: Bus::I2c {
                    address: 0x40,
                    ten_bit: false,
                },
            }],
            program: Program {
                init: vec![Step::Delay { milliseconds: 0 }],
                sample: vec![],
                controls: [(
                    "enable".into(),
                    Control::Steps(vec![
                        Step::Write {
                            bus: "control_bus".into(),
                            data: vec![0x01],
                        },
                        Step::Emit {
                            output: "enabled".into(),
                            value: Expr::Bool { value: true },
                        },
                    ]),
                )]
                .into_iter()
                .collect(),
            },
            planning: Default::default(),
            firmware: Default::default(),
            evidence: vec![],
            // This is a digital control state, not a sensor output.  The
            // runtime must accept the artifact without requiring a sensor.
            outputs: vec![Output {
                id: "enabled".into(),
                kind: OutputKind::DigitalOutput,
                unit: "boolean".into(),
                decimal_places: 0,
                range: None,
                provenance: Provenance {
                    source: "test".into(),
                    revision: None,
                    references: vec![SourceRef {
                        locator: "test".into(),
                        confidence: Confidence::Inferred,
                    }],
                },
            }],
            limits: Default::default(),
        };
        ozma_device_ir::decode_artifact(&compile(&spec).unwrap()).unwrap()
    }

    fn runtime(fake: &FakeI2c) -> DeviceIrRuntime {
        let config = BusConfig::new().with_i2c_allow(&["1:0x40".into()]).unwrap();
        let buses = BusState::with_backends(
            config,
            Arc::new(fake.clone()),
            Arc::new(spi::RealSpiBackend),
        )
        .unwrap();
        DeviceIrRuntime::new(
            &control_only_artifact(),
            buses,
            [("control_bus".into(), 1)].into_iter().collect(),
            BTreeMap::new(),
        )
        .unwrap()
    }

    #[test]
    fn control_only_artifact_supports_persistent_init_sample_and_named_control() {
        let fake = FakeI2c::default();
        let runtime = runtime(&fake);
        assert!(runtime.outputs().contains_key("enabled"));
        assert!(runtime.initialize().unwrap().is_empty());
        assert!(runtime.sample().unwrap().is_empty());

        let values = runtime.control("enable").unwrap();
        assert_eq!(values.get("enabled"), Some(&Value::Boolean(true)));
        assert_eq!(runtime.values().unwrap(), values);
        assert_eq!(*fake.rdwr_calls.lock().unwrap(), 1);
    }

    #[test]
    fn control_requires_initialization_and_unknown_control_is_rejected() {
        let fake = FakeI2c::default();
        let runtime = runtime(&fake);
        assert!(runtime
            .control("enable")
            .unwrap_err()
            .to_string()
            .contains("initialize"));
        runtime.initialize().unwrap();
        assert!(runtime
            .control("missing")
            .unwrap_err()
            .to_string()
            .contains("unknown control"));
    }

    #[test]
    fn uart_service_binding_requires_one_exact_id_and_matching_line_settings() {
        use crate::serial::{SerialConfig, SerialParity};
        use ozma_device_ir::{decode_artifact, DeviceSpec};

        let spec: DeviceSpec = serde_json::from_str(include_str!(
            "../../examples/device/uart-control-test.device.json"
        ))
        .unwrap();
        let artifact = decode_artifact(&compile(&spec).unwrap()).unwrap();
        let service = |baud| {
            let config = SerialConfig::new(
                "/dev/ozma-uart-validation-test",
                baud,
                8,
                SerialParity::None,
                1,
                Duration::from_millis(250),
            )
            .unwrap();
            SerialService::fake(config, &[], true)
        };
        assert!(validate_uart_service_bindings(&artifact, &BTreeMap::new())
            .unwrap_err()
            .contains("exactly artifact binding `serial0`"));
        assert!(validate_uart_service_bindings(
            &artifact,
            &BTreeMap::from([("other".into(), service(115_200))])
        )
        .unwrap_err()
        .contains("exactly artifact binding `serial0`"));
        assert!(validate_uart_service_bindings(
            &artifact,
            &BTreeMap::from([
                ("serial0".into(), service(115_200)),
                ("other".into(), service(115_200)),
            ])
        )
        .unwrap_err()
        .contains("exactly artifact binding `serial0`"));
        assert!(validate_uart_service_bindings(
            &artifact,
            &BTreeMap::from([("serial0".into(), service(9_600))])
        )
        .unwrap_err()
        .contains("line settings do not match"));
        validate_uart_service_bindings(
            &artifact,
            &BTreeMap::from([("serial0".into(), service(115_200))]),
        )
        .unwrap();
    }
}
