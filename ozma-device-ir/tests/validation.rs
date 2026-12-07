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
        firmware: Default::default(),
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
fn rejects_declared_limits_above_absolute_ceilings() {
    let mut spec = sample_spec();
    spec.limits.max_steps = MAX_PROGRAM_STEPS + 1;
    spec.limits.max_total_delay_ms = MAX_TOTAL_DELAY_MS + 1;
    spec.limits.max_transfer_bytes = MAX_TRANSFER_BYTES + 1;
    spec.limits.max_repeat_count = MAX_REPEAT_COUNT + 1;
    spec.limits.max_variables = MAX_VARIABLES + 1;

    let errors = validate(&spec, ValidationLimits::default()).unwrap_err();
    for (path, declared, ceiling) in [
        ("limits.max_steps", MAX_PROGRAM_STEPS + 1, MAX_PROGRAM_STEPS),
        (
            "limits.max_total_delay_ms",
            MAX_TOTAL_DELAY_MS + 1,
            MAX_TOTAL_DELAY_MS,
        ),
        (
            "limits.max_transfer_bytes",
            MAX_TRANSFER_BYTES + 1,
            MAX_TRANSFER_BYTES,
        ),
        (
            "limits.max_repeat_count",
            u32::from(MAX_REPEAT_COUNT + 1),
            u32::from(MAX_REPEAT_COUNT),
        ),
        (
            "limits.max_variables",
            u32::from(MAX_VARIABLES + 1),
            u32::from(MAX_VARIABLES),
        ),
    ] {
        assert!(
            errors.iter().any(|diagnostic| {
                diagnostic.path == path
                    && diagnostic.message.contains(&declared.to_string())
                    && diagnostic.message.contains(&ceiling.to_string())
            }),
            "missing ceiling diagnostic for {path}: {errors:?}"
        );
    }
}

#[test]
fn rejects_expanded_program_beyond_absolute_ceilings_despite_declared_limits() {
    // Expanded step count: three levels of bounded repeats exceed 4096 even
    // though the artifact declares the absolute step budget.
    let mut spec = sample_spec();
    spec.limits.max_steps = MAX_PROGRAM_STEPS;
    spec.program.sample = vec![Step::Repeat {
        count: 1_024,
        steps: vec![Step::Repeat {
            count: 5,
            steps: vec![Step::Delay { milliseconds: 0 }],
        }],
    }];
    let errors = validate(&spec, ValidationLimits::default()).unwrap_err();
    assert!(errors.iter().any(|diagnostic| {
        diagnostic.path == "limits.max_steps"
            && diagnostic.message.contains("worst-case")
            && diagnostic.message.contains("4096")
    }));

    // A repeat count above the absolute ceiling is rejected even when the
    // artifact declares a wider self-limit.
    let mut spec = sample_spec();
    spec.limits.max_repeat_count = MAX_REPEAT_COUNT + 1;
    spec.program.sample = vec![Step::Repeat {
        count: 1_500,
        steps: vec![Step::Delay { milliseconds: 0 }],
    }];
    let errors = validate(&spec, ValidationLimits::default()).unwrap_err();
    assert!(errors.iter().any(|diagnostic| {
        diagnostic.path == "program.sample[0].count" && diagnostic.message.contains("1024")
    }));

    // More distinct variables than the absolute ceiling are rejected even
    // when the artifact declares a wider self-limit.
    let mut spec = sample_spec();
    spec.limits.max_variables = MAX_VARIABLES + 1;
    spec.program.sample = (0..=MAX_VARIABLES)
        .map(|index| Step::Let {
            name: format!("v{index}"),
            value: Expr::Const { value: 0 },
        })
        .collect();
    let errors = validate(&spec, ValidationLimits::default()).unwrap_err();
    assert!(
        errors
            .iter()
            .filter(|diagnostic| diagnostic.path == "limits.max_variables")
            .count()
            >= 2
    );

    // Total delay above the absolute ceiling is rejected even when the
    // artifact declares a wider self-limit.
    let mut spec = sample_spec();
    spec.limits.max_total_delay_ms = MAX_TOTAL_DELAY_MS + 1;
    spec.program.sample = vec![Step::Delay {
        milliseconds: MAX_TOTAL_DELAY_MS + 1,
    }];
    let errors = validate(&spec, ValidationLimits::default()).unwrap_err();
    assert!(errors.iter().any(|diagnostic| {
        diagnostic.path == "limits.max_total_delay_ms"
            && diagnostic.message.contains("worst-case")
            && diagnostic.message.contains("60001")
    }));
}

#[test]
fn rejects_transfers_above_each_bus_ceiling() {
    // I2C is capped at 32 bytes even when the artifact declares a wider
    // transfer budget.
    let mut spec = sample_spec();
    spec.limits.max_transfer_bytes = MAX_I2C_TRANSFER_BYTES * 2;
    spec.program.sample = vec![Step::Read {
        bus: "i2c0".into(),
        length: MAX_I2C_TRANSFER_BYTES + 1,
        into: "raw".into(),
    }];
    let errors = validate(&spec, ValidationLimits::default()).unwrap_err();
    assert!(errors.iter().any(|diagnostic| {
        diagnostic.path == "program.sample[0]"
            && diagnostic.message.contains("33")
            && diagnostic.message.contains("32")
    }));

    // SPI is capped by the node backend's 64 KiB hard transfer ceiling.
    let mut spec = sample_spec();
    spec.buses = vec![BusBinding {
        id: "spi0".into(),
        bus: Bus::Spi {
            chip_select: "cs".into(),
            mode: 0,
            max_hz: 1_000_000,
        },
    }];
    spec.limits.max_transfer_bytes = MAX_SPI_TRANSFER_BYTES;
    spec.program.sample = vec![Step::SpiTransfer {
        bus: "spi0".into(),
        tx: vec![0; MAX_SPI_TRANSFER_BYTES as usize + 1],
        rx_length: 0,
        into: "reply".into(),
    }];
    let errors = validate(&spec, ValidationLimits::default()).unwrap_err();
    assert!(errors.iter().any(|diagnostic| {
        diagnostic.path == "program.sample[0]"
            && diagnostic.message.contains("65537")
            && diagnostic.message.contains("65536")
    }));
}

#[test]
fn absolute_ceilings_are_inclusive() {
    // Exactly 32 I2C bytes pass; 33 fail.
    let mut spec = sample_spec();
    spec.limits.max_transfer_bytes = MAX_I2C_TRANSFER_BYTES;
    spec.program.sample = vec![Step::Read {
        bus: "i2c0".into(),
        length: MAX_I2C_TRANSFER_BYTES,
        into: "raw".into(),
    }];
    assert_eq!(validate(&spec, ValidationLimits::default()), Ok(()));
    spec.program.sample[0] = Step::Read {
        bus: "i2c0".into(),
        length: MAX_I2C_TRANSFER_BYTES + 1,
        into: "raw".into(),
    };
    assert!(validate(&spec, ValidationLimits::default()).is_err());

    // Exactly the delay cap passes; one millisecond more fails.
    let mut spec = sample_spec();
    spec.limits.max_total_delay_ms = MAX_TOTAL_DELAY_MS;
    spec.program.sample = vec![Step::Delay {
        milliseconds: MAX_TOTAL_DELAY_MS,
    }];
    assert_eq!(validate(&spec, ValidationLimits::default()), Ok(()));
    spec.program.sample[0] = Step::Delay {
        milliseconds: MAX_TOTAL_DELAY_MS + 1,
    };
    let errors = validate(&spec, ValidationLimits::default()).unwrap_err();
    assert!(errors.iter().any(|diagnostic| {
        diagnostic.path == "limits.max_total_delay_ms" && diagnostic.message.contains("worst-case")
    }));

    // Exactly the repeat ceiling passes; one more fails.
    let mut spec = sample_spec();
    spec.limits.max_steps = MAX_PROGRAM_STEPS;
    spec.limits.max_repeat_count = MAX_REPEAT_COUNT;
    spec.program.sample = vec![Step::Repeat {
        count: MAX_REPEAT_COUNT,
        steps: vec![Step::Delay { milliseconds: 0 }],
    }];
    assert_eq!(validate(&spec, ValidationLimits::default()), Ok(()));
    spec.program.sample[0] = Step::Repeat {
        count: MAX_REPEAT_COUNT + 1,
        steps: vec![Step::Delay { milliseconds: 0 }],
    };
    assert!(validate(&spec, ValidationLimits::default()).is_err());
}

#[test]
fn expression_depth_ceiling_cannot_be_raised_by_the_caller() {
    let mut spec = sample_spec();
    let mut expr = Expr::Const { value: 1 };
    for _ in 0..MAX_EXPRESSION_DEPTH {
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
            max_expression_depth: 1_000,
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(errors
        .iter()
        .any(|diagnostic| diagnostic.message.contains("expression depth")));
}

#[test]
fn valid_example_artifacts_stay_within_absolute_ceilings() {
    for (name, raw) in [
        (
            "si7021",
            include_str!("../../examples/device/si7021.device.json"),
        ),
        (
            "ws2812",
            include_str!("../../examples/device/ws2812.device.json"),
        ),
        (
            "bme280",
            include_str!("../../examples/device/bme280.device.json"),
        ),
    ] {
        let spec: DeviceSpec = serde_json::from_str(raw).unwrap();
        assert_eq!(
            validate(&spec, ValidationLimits::default()),
            Ok(()),
            "{name} must remain valid"
        );
    }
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

#[test]
fn firmware_ledger_is_optional_and_validates_references_and_ozma_signature() {
    let mut spec = sample_spec();
    assert!(validate(&spec, ValidationLimits::default()).is_ok());
    assert!(firmware_warnings(&spec).is_empty());
    spec.firmware = FirmwareReference {
        flash_methods: vec![FlashMethod {
            id: "vendor_ota".into(),
            kind: FlashMethodKindValue::Known(FlashMethodKind::VendorOta),
            description: "Signed vendor update route".into(),
            access: vec![FlashAccess::LocalNetwork { ports: vec![443] }],
            identity: Some(FlashIdentity::SoftwareReported),
            recovery: None,
            references: vec![],
        }],
        builds: vec![
            FirmwareBuild {
                id: "stock_1".into(),
                version: "1.0".into(),
                publisher: FirmwarePublisher::Vendor,
                publisher_name: Some("Example Vendor".into()),
                digests: vec![],
                security_notes: vec![],
                advisories: vec![],
                writable_by: vec![],
                update_methods: vec!["vendor_ota".into()],
                signing: None,
            },
            FirmwareBuild {
                id: "ozma_1".into(),
                version: "1.0.0".into(),
                publisher: FirmwarePublisher::Ozma,
                publisher_name: Some("Ozma".into()),
                digests: vec![],
                security_notes: vec![],
                advisories: vec![],
                writable_by: vec!["vendor_ota".into()],
                update_methods: vec!["vendor_ota".into()],
                signing: Some(OzmaFirmwareSigning {
                    key_id: "release-key".into(),
                    release_id: "ozma-1".into(),
                    manifest_sha256: "a".repeat(64),
                }),
            },
        ],
        transitions: vec![FirmwareTransition {
            from: "stock_1".into(),
            to: "ozma_1".into(),
            method: Some("vendor_ota".into()),
            status: TransitionStatus::Supported,
            notes: vec!["Vendor signature chain verified".into()],
            references: vec![],
        }],
    };
    assert!(validate(&spec, ValidationLimits::default()).is_ok());
    let legacy = r#"{"from":"stock_1","to":"ozma_1","method":"vendor_ota","status":"supported","notes":["Vendor signature chain verified"],"references":[]}"#;
    assert_eq!(
        serde_json::to_string(&spec.firmware.transitions[0]).unwrap(),
        legacy
    );
    assert!(
        serde_json::from_str::<FirmwareTransition>(&legacy.replace(r#""vendor_ota""#, "null"))
            .is_err()
    );
    for status in [
        TransitionStatus::Blocked,
        TransitionStatus::Unknown,
        TransitionStatus::Supported,
    ] {
        spec.firmware.transitions[0].status = status;
        spec.firmware.transitions[0].method = None;
        let json = serde_json::to_value(&spec.firmware.transitions[0]).unwrap();
        assert!(json.get("method").is_none());
        assert_eq!(
            serde_json::from_value::<FirmwareTransition>(json).unwrap(),
            spec.firmware.transitions[0]
        );
        assert_eq!(
            validate(&spec, ValidationLimits::default()).is_ok(),
            status != TransitionStatus::Supported
        );
        spec.firmware.transitions[0].method = Some("missing".into());
        assert!(validate(&spec, ValidationLimits::default())
            .unwrap_err()
            .iter()
            .any(|d| d.path == "firmware.transitions[0].method"));
    }
    spec.firmware.transitions[0].status = TransitionStatus::Blocked;
    spec.firmware.transitions[0].method = None;
    spec.firmware.transitions[0].notes = vec![" \t".into()];
    assert!(validate(&spec, ValidationLimits::default())
        .unwrap_err()
        .iter()
        .any(|d| d.path == "firmware.transitions[0].notes"));
    spec.firmware.transitions[0].status = TransitionStatus::Supported;
    spec.firmware.transitions[0].method = Some("vendor_ota".into());
    spec.firmware.builds[1].signing = None;
    assert!(validate(&spec, ValidationLimits::default())
        .unwrap_err()
        .iter()
        .any(|d| d.path == "firmware.builds[1].signing"));
    spec.firmware.builds[1].signing = Some(OzmaFirmwareSigning {
        key_id: "release-key".into(),
        release_id: "ozma-1".into(),
        manifest_sha256: "a".repeat(64),
    });
    spec.firmware.builds[1].update_methods.clear();
    assert!(validate(&spec, ValidationLimits::default()).is_ok());
    assert_eq!(firmware_warnings(&spec).len(), 1);
}
