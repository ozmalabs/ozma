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
        assert_eq!(binding.id, "i2c0");
        assert_eq!(self.expected.first().map(|e| &e.0), Some(&action));
        Ok(self.expected.remove(0).1)
    }
    fn delay_ms(&mut self, ms: u32) -> Result<(), String> {
        self.delays.push(ms);
        Ok(())
    }
}

fn crc8_sensirion(bytes: &[u8]) -> u8 {
    let mut crc = 0xff;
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
                        algorithm: CrcAlgorithm::Crc8Sensirion,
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
        outputs: vec![Output {
            id: "humidity_raw".into(),
            kind: OutputKind::Sensor,
            unit: "raw".into(),
            range: None,
            provenance,
        }],
        limits: ProgramLimits::default(),
    }
}

#[test]
fn executes_datasheet_shaped_program_against_exact_bus_transcript() {
    let mut frame = vec![0x12, 0x34];
    frame.push(crc8_sensirion(&frame));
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
