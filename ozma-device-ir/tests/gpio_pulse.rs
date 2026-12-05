// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Generic bounded GPIO pulse IR operation.

use ozma_device_ir::*;

fn spec(duration_ms: u32) -> DeviceSpec {
    let provenance = Provenance {
        source: "operator-supplied GPIO actuator".into(),
        revision: Some("generic test profile".into()),
        references: vec![SourceRef {
            locator: "pulse duration is supplied by the declared IR control".into(),
            confidence: Confidence::Inferred,
        }],
    };
    DeviceSpec {
        ir_version: IR_VERSION,
        id: "gpio-pulse-test".into(),
        name: "Generic GPIO pulse test".into(),
        provenance: provenance.clone(),
        buses: vec![BusBinding {
            id: "relay".into(),
            bus: Bus::Gpio {
                chip: "gpiochip0".into(),
                line: 7,
            },
        }],
        program: Program {
            init: vec![],
            sample: vec![],
            controls: [(
                "pulse".into(),
                Control::Steps(vec![Step::GpioPulse {
                    bus: "relay".into(),
                    value: true,
                    duration_ms,
                }]),
            )]
            .into(),
        },
        planning: PlanningReference::default(),
        firmware: Default::default(),
        evidence: vec![],
        outputs: vec![],
        limits: ProgramLimits {
            max_steps: 4,
            max_total_delay_ms: 5_000,
            max_transfer_bytes: 1,
            max_repeat_count: 1,
            max_variables: 1,
            ..ProgramLimits::default()
        },
    }
}

struct Transcript(Vec<BusAction>);

impl DeviceIo for Transcript {
    fn perform(
        &mut self,
        binding: &BusBinding,
        action: BusAction,
    ) -> Result<Option<Value>, String> {
        assert_eq!(binding.id, "relay");
        assert_eq!(
            binding.bus,
            Bus::Gpio {
                chip: "gpiochip0".into(),
                line: 7
            }
        );
        self.0.push(action);
        Ok(None)
    }

    fn delay_ms(&mut self, milliseconds: u32) -> Result<(), String> {
        assert_eq!(milliseconds, 0);
        Ok(())
    }
}

#[test]
fn bounded_gpio_pulse_executes_as_one_restoring_bus_operation() {
    let artifact = decode_artifact(&compile(&spec(200)).unwrap()).unwrap();
    assert_eq!(artifact.runtime_abi, DEVICE_RUNTIME_ABI);
    let mut instance = DeviceInstance::new(&artifact.spec).unwrap();
    let mut io = Transcript(Vec::new());
    instance.initialize(&mut io).unwrap();
    instance.control("pulse", &mut io).unwrap();
    assert_eq!(
        io.0,
        [BusAction::GpioPulse {
            value: true,
            duration_ms: 200
        }]
    );
}

#[test]
fn pulse_duration_is_bounded_and_included_in_total_delay_limit() {
    assert!(validate(&spec(1), ValidationLimits::default()).is_ok());
    assert!(validate(&spec(5_000), ValidationLimits::default()).is_ok());
    assert!(validate(&spec(0), ValidationLimits::default()).is_err());
    assert!(validate(&spec(5_001), ValidationLimits::default()).is_err());
    let mut limited = spec(200);
    limited.limits.max_total_delay_ms = 199;
    assert!(validate(&limited, ValidationLimits::default()).is_err());
}
