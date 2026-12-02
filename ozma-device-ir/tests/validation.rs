// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use ozma_device_ir::*;

fn sample_spec() -> DeviceSpec {
    let source = Provenance {
        source: "Si7021-A20 datasheet".into(),
        revision: Some("Rev 1.3".into()),
        references: vec![SourceRef {
            locator: "§5.1, p.17".into(),
            confidence: Confidence::Datasheet,
        }],
    };
    DeviceSpec {
        ir_version: IR_VERSION,
        id: "si7021".into(),
        name: "Si7021 temperature and humidity sensor".into(),
        provenance: source.clone(),
        buses: vec![BusBinding {
            id: "i2c0".into(),
            bus: Bus::I2c {
                address: 0x40,
                ten_bit: false,
            },
        }],
        program: Program {
            init: vec![],
            sample: vec![
                Step::WriteRead {
                    bus: "i2c0".into(),
                    write: vec![0xf5],
                    read_length: 3,
                    into: "humidity_frame".into(),
                },
                Step::Assert {
                    condition: Expr::Binary {
                        op: BinaryOp::Equal,
                        left: Box::new(Expr::Const { value: 1 }),
                        right: Box::new(Expr::Const { value: 1 }),
                    },
                    code: "measurement_valid".into(),
                },
                Step::Emit {
                    output: "humidity".into(),
                    value: Expr::Const { value: 500 },
                },
            ],
            controls: Default::default(),
        },
        planning: PlanningReference::default(),
        evidence: vec![],
        outputs: vec![Output {
            id: "humidity".into(),
            kind: OutputKind::Sensor,
            unit: "%RH".into(),
            decimal_places: 0,
            range: Some((0.0, 100.0)),
            provenance: source,
        }],
        limits: ProgramLimits::default(),
    }
}

#[test]
fn validates_small_bounded_program() {
    assert_eq!(
        validate(&sample_spec(), ValidationLimits::default()),
        Ok(())
    );
}

#[test]
fn spec_round_trips_as_canonical_json() {
    let encoded = serde_json::to_vec(&sample_spec()).unwrap();
    let decoded: DeviceSpec = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(decoded, sample_spec());
}

#[test]
fn rejects_wrong_bus_unbounded_program_and_missing_provenance() {
    let mut spec = sample_spec();
    spec.program.sample[0] = Step::SpiTransfer {
        bus: "i2c0".into(),
        tx: vec![0],
        rx_length: 1,
        into: "reply".into(),
    };
    spec.program.sample.push(Step::Repeat {
        count: 1024,
        steps: vec![Step::Delay { milliseconds: 20 }],
    });
    spec.limits.max_total_delay_ms = 10;
    spec.outputs[0].provenance.references.clear();
    let errors = validate(&spec, ValidationLimits::default()).unwrap_err();
    assert!(errors
        .iter()
        .any(|d| d.message.contains("incompatible with bus kind")));
    assert!(errors.iter().any(|d| d.path == "limits.max_total_delay_ms"));
    assert!(errors
        .iter()
        .any(|d| d.path == "outputs[0].provenance.references"));
}

#[test]
fn rejects_deep_expression() {
    let mut spec = sample_spec();
    let mut expr = Expr::Const { value: 1 };
    for _ in 0..4 {
        expr = Expr::Unary {
            op: UnaryOp::Negate,
            value: Box::new(expr),
        };
    }
    spec.program.sample[1] = Step::Assert {
        condition: expr,
        code: "ok".into(),
    };
    let errors = validate(
        &spec,
        ValidationLimits {
            max_expression_depth: 3,
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(errors
        .iter()
        .any(|d| d.message.contains("expression depth")));
}

#[test]
fn rejects_malformed_onewire_rom_id_statically() {
    let mut spec = sample_spec();
    spec.buses = vec![BusBinding {
        id: "w1".into(),
        bus: Bus::OneWire {
            bus: "sysfs".into(),
        },
    }];
    spec.program.sample = vec![Step::OneWireReadTemperature {
        bus: "w1".into(),
        rom_id: "28-not-a-rom".into(),
        into: "temperature".into(),
    }];
    let errors = validate(&spec, ValidationLimits::default()).unwrap_err();
    assert!(errors.iter().any(|diagnostic| {
        diagnostic.path == "program.sample[0].rom_id" && diagnostic.message.contains("ROM id")
    }));
}

#[test]
fn rejects_undefined_variables_and_output_type_mismatches() {
    let mut spec = sample_spec();
    spec.program.sample = vec![Step::Emit {
        output: "humidity".into(),
        value: Expr::Var {
            name: "never_loaded".into(),
        },
    }];
    let errors = validate(&spec, ValidationLimits::default()).unwrap_err();
    assert!(errors
        .iter()
        .any(|d| d.message.contains("undefined at this point")));

    spec.program.sample = vec![
        Step::Read {
            bus: "i2c0".into(),
            length: 2,
            into: "raw".into(),
        },
        Step::Emit {
            output: "humidity".into(),
            value: Expr::Var { name: "raw".into() },
        },
    ];
    let errors = validate(&spec, ValidationLimits::default()).unwrap_err();
    assert!(errors
        .iter()
        .any(|d| d.message.contains("expects Integer, got Bytes")));
}

#[test]
fn planning_data_requires_citations_and_valid_physical_ranges() {
    let mut spec = sample_spec();
    spec.planning.physical = Some(PhysicalReference {
        package: "DFN-6".into(),
        dimensions_mm: Some(DimensionsMm {
            length: NumericRange {
                min: 3.0,
                typical: Some(3.0),
                max: 3.0,
            },
            width: NumericRange {
                min: 3.0,
                typical: Some(3.0),
                max: 3.0,
            },
            height: NumericRange {
                min: 0.7,
                typical: Some(0.75),
                max: 0.8,
            },
        }),
        terminal_pitch_mm: Some(1.0),
        mounting: Some("surface mount".into()),
        pinout: vec![PinReference {
            number: "1".into(),
            name: "SDA".into(),
            function: "I2C data".into(),
            position: None,
        }],
        layout_notes: vec!["Use the pin-1 marker".into()],
    });
    let errors = validate(&spec, ValidationLimits::default()).unwrap_err();
    assert!(errors
        .iter()
        .any(|d| d.message.contains("needs a datasheet citation")));

    spec.evidence.push(Evidence {
        target: "/planning/physical".into(),
        references: vec![SourceRef {
            locator: "§9, package drawing".into(),
            confidence: Confidence::Datasheet,
        }],
    });
    spec.planning.physical.as_mut().unwrap().terminal_pitch_mm = Some(0.0);
    let errors = validate(&spec, ValidationLimits::default()).unwrap_err();
    assert!(errors
        .iter()
        .any(|d| d.path == "planning.physical.terminal_pitch_mm"));
}
