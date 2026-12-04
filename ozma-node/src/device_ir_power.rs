// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Power compatibility adapter over declared Device IR controls.

use crate::buses::{gpio, BusState};
use crate::device_ir_runtime::DeviceIrRuntime;
use async_trait::async_trait;
use ozma_device_ir::{Bus, CompiledArtifact, OutputKind, Value};
use ozma_power::{PowerBackend, PowerError, PowerState};
use std::collections::BTreeMap;
use std::sync::Arc;

const POWERED_OUTPUT: &str = "powered";
const POWER_ON_CONTROL: &str = "power_on";
const POWER_OFF_CONTROL: &str = "power_off";
const RESET_CONTROL: &str = "reset";
const FORCE_OFF_CONTROL: &str = "force_off";
const CYCLE_CONTROL: &str = "cycle";

/// Power API adapter for one operator-configured GPIO Device IR artifact.
///
/// All physical line access and timing live in the artifact and shared IR bus
/// runtime. This adapter only maps stable power API operations onto declared
/// controls and converts the declared `powered` Boolean output to a power
/// status.
pub struct DeviceIrPower {
    runtime: Arc<DeviceIrRuntime>,
}

impl DeviceIrPower {
    /// Validate the artifact contract, check every declared GPIO line against
    /// the exact node allowlist, then initialize it once.
    pub fn new(artifact: &CompiledArtifact, bus_state: BusState) -> Result<Self, String> {
        let required_controls = [
            POWER_ON_CONTROL,
            POWER_OFF_CONTROL,
            RESET_CONTROL,
            FORCE_OFF_CONTROL,
            CYCLE_CONTROL,
        ];
        if !required_controls
            .iter()
            .all(|control| artifact.spec.program.controls.contains_key(*control))
        {
            return Err("power Device IR artifact is missing one or more required controls".into());
        }
        if !artifact
            .spec
            .outputs
            .iter()
            .any(|output| output.id == POWERED_OUTPUT && output.kind == OutputKind::BinarySensor)
        {
            return Err(
                "power Device IR artifact must declare Boolean state output `powered`".into(),
            );
        }
        if !matches!(
            artifact.spec.program.init.first(),
            Some(ozma_device_ir::Step::GpioSet { bus, value: false }) if bus == "power_relay"
        ) || !matches!(
            artifact.spec.program.init.get(1),
            Some(ozma_device_ir::Step::GpioSet { bus, value: false }) if bus == "reset_relay"
        ) {
            return Err(
                "power Device IR initialization must drive power_relay and reset_relay low first"
                    .into(),
            );
        }

        let mut gpio_bindings = BTreeMap::new();
        for binding in &artifact.spec.buses {
            let Bus::Gpio { chip, line } = &binding.bus else {
                return Err(format!(
                    "power Device IR binding `{}` must be GPIO",
                    binding.id
                ));
            };
            let expected_direction = match binding.id.as_str() {
                "power_relay" | "reset_relay" => gpio::GpioDirection::Output,
                "power_led" => gpio::GpioDirection::Input,
                other => return Err(format!("unknown power GPIO binding `{other}`")),
            };
            let canonical_chip = gpio::parse_chip(chip).map_err(|error| error.to_string())?;
            let direction = bus_state
                .config()
                .gpio
                .direction(&canonical_chip, *line)
                .ok_or_else(|| {
                    format!(
                        "GPIO {}:{} is not allowlisted; add --gpio-allow {}:{}:{}",
                        canonical_chip,
                        line,
                        canonical_chip,
                        line,
                        match expected_direction {
                            gpio::GpioDirection::Input => "input",
                            gpio::GpioDirection::Output => "output",
                        }
                    )
                })?;
            if direction != expected_direction {
                return Err(format!(
                    "GPIO {}:{} must be allowlisted as {}",
                    chip,
                    line,
                    match expected_direction {
                        gpio::GpioDirection::Input => "input",
                        gpio::GpioDirection::Output => "output",
                    }
                ));
            }
            gpio_bindings.insert(binding.id.as_str(), direction);
        }
        for name in ["power_relay", "reset_relay", "power_led"] {
            if !gpio_bindings.contains_key(name) {
                return Err(format!("power Device IR artifact must bind GPIO `{name}`"));
            }
        }

        let runtime = DeviceIrRuntime::new(artifact, bus_state, BTreeMap::new(), BTreeMap::new())
            .map_err(|error| error.to_string())?;
        runtime.initialize().map_err(|error| error.to_string())?;
        Ok(Self {
            runtime: Arc::new(runtime),
        })
    }

    async fn control(&self, name: &'static str) -> Result<(), PowerError> {
        let runtime = Arc::clone(&self.runtime);
        tokio::task::spawn_blocking(move || runtime.control(name))
            .await
            .map_err(|error| PowerError::InvalidState(format!("Device IR worker failed: {error}")))?
            .map(|_| ())
            .map_err(|error| PowerError::InvalidState(format!("Device IR control failed: {error}")))
    }
}

#[async_trait]
impl PowerBackend for DeviceIrPower {
    async fn query_status(&mut self) -> Result<PowerState, PowerError> {
        let runtime = Arc::clone(&self.runtime);
        let values = tokio::task::spawn_blocking(move || runtime.sample())
            .await
            .map_err(|error| PowerError::InvalidState(format!("Device IR worker failed: {error}")))?
            .map_err(|error| {
                PowerError::InvalidState(format!("Device IR state read failed: {error}"))
            })?;
        match values.get(POWERED_OUTPUT) {
            Some(Value::Boolean(true)) => Ok(PowerState::running()),
            Some(Value::Boolean(false)) => Ok(PowerState::shutoff()),
            Some(value) => Err(PowerError::InvalidState(format!(
                "Device IR `powered` output returned {value:?}, expected a Boolean"
            ))),
            None => Err(PowerError::InvalidState(
                "Device IR state phase did not emit `powered`".into(),
            )),
        }
    }

    async fn cont(&mut self) -> Result<(), PowerError> {
        self.control(POWER_ON_CONTROL).await
    }

    async fn pause(&mut self) -> Result<(), PowerError> {
        Err(PowerError::Unsupported("pause".into()))
    }

    async fn resume(&mut self) -> Result<(), PowerError> {
        Err(PowerError::Unsupported("resume".into()))
    }

    async fn system_powerdown(&mut self) -> Result<(), PowerError> {
        self.control(POWER_OFF_CONTROL).await
    }

    async fn system_reset(&mut self) -> Result<(), PowerError> {
        self.control(RESET_CONTROL).await
    }

    async fn stop(&mut self) -> Result<(), PowerError> {
        self.control(FORCE_OFF_CONTROL).await
    }

    async fn cycle(&mut self) -> Result<(), PowerError> {
        self.control(CYCLE_CONTROL).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buses::{can, gpio, i2c, spi, BusConfig};
    use ozma_device_ir::{
        Confidence, DeviceSpec, PlanningReference, Program, ProgramLimits, Provenance, SourceRef,
    };
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    #[derive(Default)]
    struct FakeGpio {
        calls: Arc<Mutex<Vec<String>>>,
    }

    impl gpio::GpioBackend for FakeGpio {
        fn info(
            &self,
            chip: &str,
            line: u32,
        ) -> Result<gpio::GpioLineInfo, crate::buses::BusError> {
            Ok(gpio::GpioLineInfo {
                chip: chip.to_owned(),
                line,
                device: format!("/dev/{chip}"),
                available: true,
                kernel_direction: None,
                kernel_name: None,
                consumer: None,
                kernel: false,
                active_low: false,
                open_drain: false,
                open_source: false,
                bias: None,
            })
        }

        fn get(&self, chip: &str, line: u32) -> Result<u8, crate::buses::BusError> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("get:{chip}:{line}"));
            Ok(1)
        }

        fn set(
            &self,
            chip: &str,
            line: u32,
            value: u8,
        ) -> Result<gpio::GpioSetOutcome, crate::buses::BusError> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("set:{chip}:{line}:{value}"));
            Ok(gpio::GpioSetOutcome { value })
        }

        fn pulse(
            &self,
            chip: &str,
            line: u32,
            value: u8,
            duration: Duration,
        ) -> Result<gpio::GpioPulseOutcome, crate::buses::BusError> {
            self.calls.lock().unwrap().push(format!(
                "pulse:{chip}:{line}:{value}:{}",
                duration.as_millis()
            ));
            Ok(gpio::GpioPulseOutcome {
                previous: 0,
                pulsed: value,
                restored: 0,
            })
        }

        fn poll_events(
            &self,
            _: &str,
            _: u32,
            _: gpio::GpioEdge,
            _: Duration,
            _: usize,
        ) -> Result<gpio::GpioPollEventsOutcome, crate::buses::BusError> {
            Err(crate::buses::BusError::Unsupported {
                detail: "test backend".into(),
            })
        }
    }

    fn power_spec() -> DeviceSpec {
        let source = Provenance {
            source: "operator-configured GPIO power control".into(),
            revision: Some("generic test fixture".into()),
            references: vec![SourceRef {
                locator: "timings are explicit operator policy".into(),
                confidence: Confidence::Inferred,
            }],
        };
        let binding = |id: &str, line| ozma_device_ir::BusBinding {
            id: id.into(),
            bus: Bus::Gpio {
                chip: "gpiochip0".into(),
                line,
            },
        };
        let pulse = |bus: &str, duration_ms| ozma_device_ir::Step::GpioPulse {
            bus: bus.into(),
            value: true,
            duration_ms,
        };
        DeviceSpec {
            ir_version: ozma_device_ir::IR_VERSION,
            id: "test-gpio-power".into(),
            name: "test GPIO power control".into(),
            provenance: source.clone(),
            buses: vec![
                binding("power_relay", 17),
                binding("reset_relay", 27),
                binding("power_led", 22),
            ],
            program: Program {
                init: vec![
                    ozma_device_ir::Step::GpioSet {
                        bus: "power_relay".into(),
                        value: false,
                    },
                    ozma_device_ir::Step::GpioSet {
                        bus: "reset_relay".into(),
                        value: false,
                    },
                ],
                sample: vec![
                    ozma_device_ir::Step::GpioRead {
                        bus: "power_led".into(),
                        into: "powered_raw".into(),
                    },
                    ozma_device_ir::Step::Emit {
                        output: "powered".into(),
                        value: ozma_device_ir::Expr::Var {
                            name: "powered_raw".into(),
                        },
                    },
                ],
                controls: BTreeMap::from([
                    (
                        "power_on".into(),
                        ozma_device_ir::Control::Steps(vec![pulse("power_relay", 200)]),
                    ),
                    (
                        "power_off".into(),
                        ozma_device_ir::Control::Steps(vec![pulse("power_relay", 200)]),
                    ),
                    (
                        "reset".into(),
                        ozma_device_ir::Control::Steps(vec![pulse("reset_relay", 200)]),
                    ),
                    (
                        "force_off".into(),
                        ozma_device_ir::Control::Steps(vec![pulse("power_relay", 5_000)]),
                    ),
                    (
                        "cycle".into(),
                        ozma_device_ir::Control::Steps(vec![
                            pulse("power_relay", 5_000),
                            ozma_device_ir::Step::Delay {
                                milliseconds: 2_000,
                            },
                            pulse("power_relay", 200),
                        ]),
                    ),
                ]),
            },
            planning: PlanningReference::default(),
            firmware: Default::default(),
            evidence: vec![],
            outputs: vec![ozma_device_ir::Output {
                id: "powered".into(),
                kind: OutputKind::BinarySensor,
                unit: "boolean".into(),
                decimal_places: 0,
                range: None,
                provenance: source,
            }],
            limits: ProgramLimits {
                max_steps: 32,
                max_total_delay_ms: 15_000,
                max_transfer_bytes: 1,
                max_repeat_count: 1,
                max_variables: 8,
                ..ProgramLimits::default()
            },
        }
    }

    fn operator_bound_template() -> DeviceSpec {
        let mut spec: DeviceSpec = serde_json::from_str(include_str!(
            "../../examples/device/gpio-power.template.device.json"
        ))
        .unwrap();
        for binding in &mut spec.buses {
            let line = match binding.id.as_str() {
                "power_relay" => 17,
                "reset_relay" => 27,
                "power_led" => 22,
                other => panic!("unexpected template GPIO binding {other}"),
            };
            binding.bus = Bus::Gpio {
                chip: "gpiochip0".into(),
                line,
            };
        }
        spec
    }

    fn bus_state(calls: Arc<Mutex<Vec<String>>>) -> BusState {
        let config = BusConfig::new()
            .with_gpio_allow(&[
                "gpiochip0:17:output".into(),
                "gpiochip0:27:output".into(),
                "gpiochip0:22:input".into(),
            ])
            .unwrap();
        BusState::with_all_backends(
            config,
            Arc::new(i2c::RealI2cBackend),
            Arc::new(spi::RealSpiBackend),
            Arc::new(FakeGpio { calls }),
            Arc::new(can::RealCanBackend::default()),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn power_adapter_uses_allowlisted_ir_controls_and_reports_led_state() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let spec = power_spec();
        let artifact =
            ozma_device_ir::decode_artifact(&ozma_device_ir::compile(&spec).unwrap()).unwrap();
        let mut power = DeviceIrPower::new(&artifact, bus_state(Arc::clone(&calls))).unwrap();
        assert_eq!(power.query_status().await.unwrap(), PowerState::running());
        power.cont().await.unwrap();
        power.system_powerdown().await.unwrap();
        power.system_reset().await.unwrap();
        power.stop().await.unwrap();
        power.cycle().await.unwrap();
        assert!(matches!(
            power.pause().await,
            Err(PowerError::Unsupported(_))
        ));
        assert!(matches!(
            power.resume().await,
            Err(PowerError::Unsupported(_))
        ));
        let calls = calls.lock().unwrap();
        assert!(calls.iter().any(|call| call == "set:gpiochip0:17:0"));
        assert!(calls.iter().any(|call| call == "set:gpiochip0:27:0"));
        assert!(calls.iter().any(|call| call == "get:gpiochip0:22"));
        assert!(calls.iter().any(|call| call == "pulse:gpiochip0:17:1:200"));
        assert!(calls.iter().any(|call| call == "pulse:gpiochip0:27:1:200"));
        assert!(calls.iter().any(|call| call == "pulse:gpiochip0:17:1:5000"));
    }

    #[test]
    fn operator_bound_template_compiles_without_embedded_board_lines() {
        let spec = operator_bound_template();
        let artifact =
            ozma_device_ir::decode_artifact(&ozma_device_ir::compile(&spec).unwrap()).unwrap();
        assert_eq!(artifact.spec.id, "gpio-power-template");
        assert!(artifact.spec.buses.iter().all(
            |binding| matches!(binding.bus, Bus::Gpio { ref chip, .. } if chip == "gpiochip0")
        ));
    }

    #[test]
    fn power_adapter_rejects_missing_gpio_allowlist_before_runtime_init() {
        let spec = power_spec();
        let artifact =
            ozma_device_ir::decode_artifact(&ozma_device_ir::compile(&spec).unwrap()).unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let config = BusConfig::new()
            .with_gpio_allow(&["gpiochip0:17:output".into()])
            .unwrap();
        let state = BusState::with_all_backends(
            config,
            Arc::new(i2c::RealI2cBackend),
            Arc::new(spi::RealSpiBackend),
            Arc::new(FakeGpio {
                calls: Arc::clone(&calls),
            }),
            Arc::new(can::RealCanBackend::default()),
        )
        .unwrap();
        let error = match DeviceIrPower::new(&artifact, state) {
            Ok(_) => panic!("missing GPIO allowlist entries must be rejected"),
            Err(error) => error,
        };
        assert!(error.contains("not allowlisted"));
        assert!(calls.lock().unwrap().is_empty());
    }
}
