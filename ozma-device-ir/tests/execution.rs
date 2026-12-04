// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use ozma_device_ir::*;

struct Transcript {
    expected: Vec<(BusAction, Option<Value>)>,
    delays: Vec<u32>,
}

impl DeviceIo for Transcript {
    fn perform(
        &mut self,
        binding: &BusBinding,
        action: BusAction,
    ) -> Result<Option<Value>, String> {
        assert!(binding.id == "i2c0" || binding.id == "i2c" || binding.id == "w1");
        assert_eq!(self.expected.first().map(|e| &e.0), Some(&action));
        Ok(self.expected.remove(0).1)
    }
    fn delay_ms(&mut self, ms: u32) -> Result<(), String> {
        self.delays.push(ms);
        Ok(())
    }
}

fn crc8_si7021(bytes: &[u8]) -> u8 {
    let mut crc = 0x00;
    for b in bytes {
        crc ^= b;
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

fn spec() -> DeviceSpec {
    let provenance = Provenance {
        source: "Si7021-A20 datasheet".into(),
        revision: Some("Rev 1.3".into()),
        references: vec![SourceRef {
            locator: "§5.1, p.17".into(),
            confidence: Confidence::Datasheet,
        }],
    };
    let var = |name: &str| Expr::Var { name: name.into() };
    let int = |value| Expr::Const { value };
    DeviceSpec {
        ir_version: IR_VERSION,
        id: "si7021".into(),
        name: "Si7021".into(),
        provenance: provenance.clone(),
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
                    write: vec![0xe5],
                    read_length: 3,
                    into: "frame".into(),
                },
                Step::Let {
                    name: "payload".into(),
                    value: Expr::BytesSlice {
                        value: Box::new(var("frame")),
                        offset: 0,
                        length: 2,
                    },
                },
                Step::Let {
                    name: "crc_expected".into(),
                    value: Expr::Crc {
                        algorithm: CrcAlgorithm::Crc8Si7021,
                        value: Box::new(var("payload")),
                    },
                },
                Step::Let {
                    name: "crc_received".into(),
                    value: Expr::BytesInt {
                        value: Box::new(var("frame")),
                        offset: 2,
                        width: 1,
                        endian: Endian::Big,
                        signed: false,
                    },
                },
                Step::Assert {
                    condition: Expr::Binary {
                        op: BinaryOp::Equal,
                        left: Box::new(var("crc_expected")),
                        right: Box::new(var("crc_received")),
                    },
                    code: "si7021_crc_mismatch".into(),
                },
                Step::Let {
                    name: "raw_humidity".into(),
                    value: Expr::BytesInt {
                        value: Box::new(var("frame")),
                        offset: 0,
                        width: 2,
                        endian: Endian::Big,
                        signed: false,
                    },
                },
                Step::Let {
                    name: "humidity".into(),
                    value: Expr::Binary {
                        op: BinaryOp::And,
                        left: Box::new(var("raw_humidity")),
                        right: Box::new(int(0xfffc)),
                    },
                },
                Step::Emit {
                    output: "humidity_raw".into(),
                    value: var("humidity"),
                },
            ],
            controls: Default::default(),
        },
        planning: PlanningReference::default(),
        firmware: Default::default(),
        evidence: vec![],
        outputs: vec![Output {
            id: "humidity_raw".into(),
            kind: OutputKind::Sensor,
            unit: "raw".into(),
            decimal_places: 0,
            range: None,
            provenance,
        }],
        limits: ProgramLimits::default(),
    }
}

#[test]
fn executes_datasheet_shaped_program_against_exact_bus_transcript() {
    let mut frame = vec![0x12, 0x34];
    frame.push(crc8_si7021(&frame));
    let mut io = Transcript {
        expected: vec![(
            BusAction::WriteRead {
                write: vec![0xe5],
                read_length: 3,
            },
            Some(Value::Bytes(frame)),
        )],
        delays: vec![],
    };
    let result = execute_sample(&spec(), &mut io).unwrap();
    assert!(io.expected.is_empty());
    assert_eq!(
        result.values.get("humidity_raw"),
        Some(&Value::Integer(0x1234))
    );
}

#[test]
fn crc_mismatch_stops_before_emitting_output() {
    let mut io = Transcript {
        expected: vec![(
            BusAction::WriteRead {
                write: vec![0xe5],
                read_length: 3,
            },
            Some(Value::Bytes(vec![0x12, 0x34, 0])),
        )],
        delays: vec![],
    };
    let error = execute_sample(&spec(), &mut io).unwrap_err();
    assert!(error.message.contains("si7021_crc_mismatch"));
}

#[test]
fn control_parameters_are_typed_bounded_and_available_to_expressions() {
    let mut device = spec();
    device.outputs[0].unit = "raw".into();
    device.program.controls.insert(
        "set_level".into(),
        Control::Definition {
            parameters: [(
                "level".into(),
                ControlParameter {
                    ty: ParameterType::Integer,
                    required: true,
                    default: None,
                    min: Some(0),
                    max: Some(1000),
                    max_bytes: None,
                },
            )]
            .into_iter()
            .collect(),
            steps: vec![Step::Emit {
                output: "humidity_raw".into(),
                value: Expr::Var {
                    name: "level".into(),
                },
            }],
        },
    );
    let mut instance = DeviceInstance::new(&device).unwrap();
    let mut io = Transcript {
        expected: vec![],
        delays: vec![],
    };
    instance.initialize(&mut io).unwrap();
    let values = [("level".into(), Value::Integer(250))]
        .into_iter()
        .collect();
    assert_eq!(
        instance
            .control_with_params("set_level", &values, &mut io)
            .unwrap()
            .values["humidity_raw"],
        Value::Integer(250)
    );
    let bad = [("level".into(), Value::Integer(1001))]
        .into_iter()
        .collect();
    assert!(instance
        .control_with_params("set_level", &bad, &mut io)
        .is_err());
    let wrong = [("level".into(), Value::Boolean(true))]
        .into_iter()
        .collect();
    assert!(instance
        .control_with_params("set_level", &wrong, &mut io)
        .is_err());
    let unknown = [("other".into(), Value::Integer(1))].into_iter().collect();
    assert!(instance
        .control_with_params("set_level", &unknown, &mut io)
        .is_err());
}

#[test]
fn one_wire_temperature_step_dispatches_rom_id_and_captures_integer() {
    let mut definition = spec();
    definition.buses = vec![BusBinding {
        id: "w1".into(),
        bus: Bus::OneWire {
            bus: "sysfs".into(),
        },
    }];
    definition.program.sample = vec![Step::OneWireReadTemperature {
        bus: "w1".into(),
        rom_id: "28-000000000001".into(),
        into: "temperature".into(),
    }];
    let mut io = Transcript {
        expected: vec![(
            BusAction::OneWireReadTemperature {
                rom_id: "28-000000000001".into(),
            },
            Some(Value::Integer(21_000)),
        )],
        delays: vec![],
    };
    let result = execute_sample(&definition, &mut io).unwrap();
    assert!(io.expected.is_empty());
    assert!(result.values.is_empty());
}

#[test]
fn instance_preserves_calibration_state_across_phases() {
    let mut definition = spec();
    definition.program.sample = vec![Step::Emit {
        output: "humidity_raw".into(),
        value: Expr::Var {
            name: "calibration".into(),
        },
    }];
    definition.program.init = vec![Step::Let {
        name: "calibration".into(),
        value: Expr::Const { value: 42 },
    }];
    let mut instance = DeviceInstance::new(&definition).unwrap();
    let mut io = Transcript {
        expected: vec![],
        delays: vec![],
    };
    assert!(instance
        .sample(&mut io)
        .unwrap_err()
        .message
        .contains("initialize"));
    instance.initialize(&mut io).unwrap();
    let result = instance.sample(&mut io).unwrap();
    assert_eq!(result.values.get("humidity_raw"), Some(&Value::Integer(42)));
}

fn generated_si7021() -> DeviceSpec {
    serde_json::from_str(include_str!("../../examples/device/si7021.device.json")).unwrap()
}

#[test]
fn datasheet_generated_si7021_definition_compiles_and_runs_full_transcript() {
    let definition = generated_si7021();
    let serial_a_data = [0x11, 0x22, 0x33, 0x44];
    let mut serial_a = Vec::new();
    for byte in serial_a_data {
        serial_a.push(byte);
        serial_a.push(crc8_si7021(&[byte]));
    }
    let serial_b_prefix = [0x15, 0x62];
    let serial_b_suffix = [0x33, 0x44];
    let serial_b = vec![
        0x15,
        0x62,
        crc8_si7021(&serial_b_prefix),
        0x33,
        0x44,
        crc8_si7021(&serial_b_suffix),
    ];
    let humidity_data = [0x80, 0x00];
    let humidity_frame = vec![0x80, 0x00, crc8_si7021(&humidity_data)];
    let mut io = Transcript {
        expected: vec![
            (
                BusAction::WriteRead {
                    write: vec![0xfa, 0x0f],
                    read_length: 8,
                },
                Some(Value::Bytes(serial_a)),
            ),
            (
                BusAction::WriteRead {
                    write: vec![0xfc, 0xc9],
                    read_length: 6,
                },
                Some(Value::Bytes(serial_b)),
            ),
            (
                BusAction::WriteRead {
                    write: vec![0xe5],
                    read_length: 3,
                },
                Some(Value::Bytes(humidity_frame)),
            ),
            (
                BusAction::WriteRead {
                    write: vec![0xe0],
                    read_length: 2,
                },
                Some(Value::Bytes(vec![0x68, 0x30])),
            ),
        ],
        delays: vec![],
    };
    let artifact = compile(&definition).unwrap();
    let compiled = decode_artifact(&artifact).unwrap();
    let mut instance = DeviceInstance::new(&compiled.spec).unwrap();
    instance.initialize(&mut io).unwrap();
    let result = instance.sample(&mut io).unwrap();
    assert!(io.expected.is_empty());
    assert_eq!(
        result.values.get("relative_humidity"),
        Some(&Value::Integer(5650))
    );
    let expected_temp_centi = (17572_i64 * 0x6830 / 65536) - 4685;
    assert_eq!(
        result.values.get("temperature"),
        Some(&Value::Integer(expected_temp_centi))
    );
    assert_eq!(compiled.spec, definition);
}

#[test]
fn datasheet_generated_si7021_rejects_wrong_family_identity() {
    let definition = generated_si7021();
    let a = [0x11, 0x22, 0x33, 0x44];
    let mut serial_a = Vec::new();
    for byte in a {
        serial_a.extend([byte, crc8_si7021(&[byte])]);
    }
    let b = [0x14, 0x62];
    let serial_b = vec![
        b[0],
        b[1],
        crc8_si7021(&b),
        0x33,
        0x44,
        crc8_si7021(&[0x33, 0x44]),
    ];
    let mut io = Transcript {
        expected: vec![
            (
                BusAction::WriteRead {
                    write: vec![0xfa, 0x0f],
                    read_length: 8,
                },
                Some(Value::Bytes(serial_a)),
            ),
            (
                BusAction::WriteRead {
                    write: vec![0xfc, 0xc9],
                    read_length: 6,
                },
                Some(Value::Bytes(serial_b)),
            ),
        ],
        delays: vec![],
    };
    let mut instance = DeviceInstance::new(&definition).unwrap();
    let error = instance.initialize(&mut io).unwrap_err();
    assert!(error.message.contains("not_si7021"));
}

#[test]
fn datasheet_generated_si7021_rejects_bad_measurement_crc() {
    let definition = generated_si7021();
    let a = [0x11, 0x22, 0x33, 0x44];
    let mut serial_a = Vec::new();
    for byte in a {
        serial_a.extend([byte, crc8_si7021(&[byte])]);
    }
    let b = [0x15, 0x62];
    let serial_b = vec![
        b[0],
        b[1],
        crc8_si7021(&b),
        0x33,
        0x44,
        crc8_si7021(&[0x33, 0x44]),
    ];
    let mut io = Transcript {
        expected: vec![
            (
                BusAction::WriteRead {
                    write: vec![0xfa, 0x0f],
                    read_length: 8,
                },
                Some(Value::Bytes(serial_a)),
            ),
            (
                BusAction::WriteRead {
                    write: vec![0xfc, 0xc9],
                    read_length: 6,
                },
                Some(Value::Bytes(serial_b)),
            ),
            (
                BusAction::WriteRead {
                    write: vec![0xe5],
                    read_length: 3,
                },
                Some(Value::Bytes(vec![0x80, 0x00, 0x00])),
            ),
        ],
        delays: vec![],
    };
    let artifact = decode_artifact(&compile(&definition).unwrap()).unwrap();
    let mut instance = DeviceInstance::new(&artifact.spec).unwrap();
    instance.initialize(&mut io).unwrap();
    let error = instance.sample(&mut io).unwrap_err();
    assert!(error.message.contains("humidity_crc_mismatch"));
    assert!(!instance.values().contains_key("relative_humidity"));
}
