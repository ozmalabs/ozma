// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! MCP23017 GPIO expander acceptance through the production compiler/artifact.

use ozma_device_ir::{
    decode_artifact, Bus, BusAction, BusBinding, DeviceInstance, DeviceIo, Value,
};
use std::collections::VecDeque;
use std::fs;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

struct Transcript {
    expected_actions: VecDeque<BusAction>,
    read_results: VecDeque<Vec<u8>>,
    fail_next_action: bool,
}

impl DeviceIo for Transcript {
    fn perform(
        &mut self,
        binding: &BusBinding,
        action: BusAction,
    ) -> Result<Option<Value>, String> {
        assert_eq!(binding.id, "i2c");
        assert_eq!(
            binding.bus,
            Bus::I2c {
                address: 0x20,
                ten_bit: false
            }
        );
        let expected = self
            .expected_actions
            .pop_front()
            .ok_or_else(|| format!("unexpected extra I²C action: {action:?}"))?;
        assert_eq!(action, expected);
        if std::mem::take(&mut self.fail_next_action) {
            return Err("transcript I²C bus failure".into());
        }
        if matches!(action, BusAction::WriteRead { .. }) {
            let bytes = self
                .read_results
                .pop_front()
                .ok_or_else(|| "missing transcript I²C read response".to_owned())?;
            return Ok(Some(Value::Bytes(bytes)));
        }
        Ok(None)
    }

    fn delay_ms(&mut self, milliseconds: u32) -> Result<(), String> {
        Err(format!("unexpected delay: {milliseconds} ms"))
    }
}

fn compiled_mcp23017() -> ozma_device_ir::CompiledArtifact {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock before epoch")
        .as_nanos();
    let directory =
        std::env::temp_dir().join(format!("ozma-mcp23017-{}-{nonce}", std::process::id()));
    fs::create_dir_all(&directory).expect("create compiler fixture directory");
    let spec_path = directory.join("mcp23017.device.json");
    let artifact_path = directory.join("mcp23017.artifact.json");
    fs::write(
        &spec_path,
        include_str!("../../examples/device/mcp23017.device.json"),
    )
    .expect("write MCP23017 definition");

    let compiler = env!("CARGO_BIN_EXE_ozma-device-compile");
    let result = Command::new(compiler)
        .arg(&spec_path)
        .args([
            "--output",
            artifact_path.to_str().expect("artifact path is UTF-8"),
        ])
        .output()
        .expect("launch production device compiler");
    assert!(
        result.status.success(),
        "production compiler failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    let bytes = fs::read(&artifact_path).expect("read compiled artifact");
    let artifact = decode_artifact(&bytes).expect("decode compiled artifact");
    fs::remove_dir_all(directory).expect("remove compiler fixture directory");
    artifact
}

fn initialization_actions() -> VecDeque<BusAction> {
    VecDeque::from([
        BusAction::Write(vec![0x0a, 0x00]), // IOCON: BANK=0 paired map, sequential operations
        BusAction::Write(vec![0x14, 0x00]), // OLATA: safe low before configuring output
        BusAction::Write(vec![0x15, 0x00]), // OLATB: safe low before configuring output
        BusAction::Write(vec![0x00, 0x7e]), // IODIRA: GPA0/GPA7 outputs, GPA1..6 inputs
        BusAction::Write(vec![0x01, 0x7f]), // IODIRB: GPB7 output-only, GPB0..6 inputs
        BusAction::Write(vec![0x0c, 0x02]), // GPPUA: pull up GPA1
        BusAction::Write(vec![0x0d, 0x00]), // GPPUB: no pull-ups
        BusAction::WriteRead {
            write: vec![0x0a],
            read_length: 1,
        }, // verify IOCON configuration
    ])
}

#[test]
fn production_artifact_executes_iocon_gpio_configuration_read_and_output_controls() {
    let artifact = compiled_mcp23017();
    assert_eq!(artifact.device_id, "mcp23017");
    assert_eq!(artifact.spec.buses.len(), 1);
    assert_eq!(
        artifact.spec.buses[0].bus,
        Bus::I2c {
            address: 0x20,
            ten_bit: false
        }
    );
    assert_eq!(artifact.spec.program.controls.len(), 2);
    assert_eq!(artifact.spec.program.init.len(), 9);

    let mut actions = initialization_actions();
    actions.push_back(BusAction::WriteRead {
        write: vec![0x12],
        read_length: 1,
    });
    actions.push_back(BusAction::Write(vec![0x14, 0x01]));
    actions.push_back(BusAction::Write(vec![0x14, 0x00]));
    let mut io = Transcript {
        expected_actions: actions,
        read_results: VecDeque::from([vec![0x00], vec![0x02]]),
        fail_next_action: false,
    };
    let mut instance = DeviceInstance::new(&artifact.spec).expect("valid MCP23017 artifact");

    let init = instance.initialize(&mut io).expect("configure MCP23017");
    assert!(init.values.is_empty());
    let sample = instance.sample(&mut io).expect("read GPIOA");
    assert_eq!(sample.values["port_a"], Value::Integer(0x02));
    assert_eq!(
        instance
            .control("gpa0_high", &mut io)
            .expect("drive GPA0 high")
            .values["gpa0"],
        Value::Boolean(true)
    );
    assert_eq!(
        instance
            .control("gpa0_low", &mut io)
            .expect("drive GPA0 low")
            .values["gpa0"],
        Value::Boolean(false)
    );
    assert!(io.expected_actions.is_empty());
}

#[test]
fn rejects_invalid_control_input_and_unknown_control() {
    let artifact = compiled_mcp23017();
    let mut instance = DeviceInstance::new(&artifact.spec).unwrap();
    let mut io = Transcript {
        expected_actions: initialization_actions(),
        read_results: VecDeque::from([vec![0x00]]),
        fail_next_action: false,
    };
    instance.initialize(&mut io).unwrap();

    let invalid_params = [("unexpected".to_owned(), Value::Integer(1))]
        .into_iter()
        .collect();
    let error = instance
        .control_with_params("gpa0_high", &invalid_params, &mut io)
        .expect_err("unexpected control parameter must reject");
    assert!(error.message.contains("unknown parameter"));

    let error = instance
        .control("gpa0_toggle", &mut io)
        .expect_err("unknown control must reject");
    assert!(error.message.contains("unknown control"));
    assert!(io.expected_actions.is_empty());
}

#[test]
fn propagates_i2c_bus_failure_without_emitting_gpio_sample() {
    let artifact = compiled_mcp23017();
    let mut instance = DeviceInstance::new(&artifact.spec).unwrap();
    let mut io = Transcript {
        expected_actions: initialization_actions(),
        read_results: VecDeque::from([vec![0x00]]),
        fail_next_action: false,
    };
    instance.initialize(&mut io).unwrap();

    io.expected_actions.push_back(BusAction::WriteRead {
        write: vec![0x12],
        read_length: 1,
    });
    io.fail_next_action = true;
    let error = instance
        .sample(&mut io)
        .expect_err("I²C failure must abort sample");
    assert!(error.message.contains("transcript I²C bus failure"));
    assert!(io.expected_actions.is_empty());
}
