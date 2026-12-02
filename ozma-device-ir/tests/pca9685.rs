// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! PCA9685 control-only acceptance through the production compiler/artifact.

use ozma_device_ir::{
    decode_artifact, Bus, BusAction, BusBinding, DeviceInstance, DeviceIo, Value,
};
use std::collections::VecDeque;
use std::fs;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

struct Transcript {
    expected_actions: VecDeque<BusAction>,
    expected_delays: VecDeque<u32>,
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
                address: 0x40,
                ten_bit: false
            }
        );
        let expected = self
            .expected_actions
            .pop_front()
            .ok_or_else(|| format!("unexpected extra I²C action: {action:?}"))?;
        assert_eq!(action, expected);
        Ok(None)
    }

    fn delay_ms(&mut self, milliseconds: u32) -> Result<(), String> {
        let expected = self
            .expected_delays
            .pop_front()
            .ok_or_else(|| format!("unexpected extra delay: {milliseconds} ms"))?;
        assert_eq!(milliseconds, expected);
        Ok(())
    }
}

fn compiled_pca9685() -> ozma_device_ir::CompiledArtifact {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock before epoch")
        .as_nanos();
    let directory =
        std::env::temp_dir().join(format!("ozma-pca9685-{}-{nonce}", std::process::id()));
    fs::create_dir_all(&directory).expect("create compiler fixture directory");
    let spec_path = directory.join("pca9685.device.json");
    let artifact_path = directory.join("pca9685.artifact.json");
    fs::write(
        &spec_path,
        include_str!("../../examples/device/pca9685.device.json"),
    )
    .expect("write PCA9685 definition");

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

#[test]
fn production_artifact_executes_bounded_sleep_prescale_restart_and_led0_write() {
    let artifact = compiled_pca9685();
    assert_eq!(artifact.device_id, "pca9685");
    assert!(artifact.spec.program.sample.is_empty());
    assert!(artifact.spec.program.init.len() <= 5);
    assert_eq!(artifact.spec.program.controls.len(), 1);
    assert_eq!(
        artifact.spec.buses[0].bus,
        Bus::I2c {
            address: 0x40,
            ten_bit: false
        }
    );

    let mut io = Transcript {
        expected_actions: VecDeque::from([
            BusAction::Write(vec![0x00, 0x11]), // MODE1: sleep, ALLCALL retained
            BusAction::Write(vec![0xfe, 0x1e]), // PRE_SCALE: documented 200 Hz example
            BusAction::Write(vec![0x00, 0x01]), // MODE1: wake
            BusAction::Write(vec![0x00, 0x81]), // MODE1: restart
            BusAction::Write(vec![0x06, 0x00, 0x00, 0x00, 0x08]), // LED0 OFF=2048
        ]),
        expected_delays: VecDeque::from([1]),
    };
    let mut instance = DeviceInstance::new(&artifact.spec).expect("valid PCA9685 artifact");
    assert!(instance
        .initialize(&mut io)
        .expect("initialize PCA9685")
        .values
        .is_empty());
    let params = [("brightness".to_owned(), Value::Integer(2048))]
        .into_iter()
        .collect();
    assert_eq!(
        instance
            .control_with_params("led0_brightness", &params, &mut io)
            .expect("write LED0 control")
            .values["led0"],
        Value::Integer(2048)
    );
    assert!(io.expected_actions.is_empty());
    assert!(io.expected_delays.is_empty());
}

#[test]
fn control_only_artifact_requires_initialization_and_has_no_sensor_output() {
    let artifact = compiled_pca9685();
    assert_eq!(artifact.spec.outputs.len(), 1);
    assert!(matches!(
        artifact.spec.outputs[0].kind,
        ozma_device_ir::OutputKind::Led
    ));

    let mut instance = DeviceInstance::new(&artifact.spec).expect("valid PCA9685 artifact");
    let mut io = Transcript {
        expected_actions: VecDeque::new(),
        expected_delays: VecDeque::new(),
    };
    let before_init = instance
        .control("led0_brightness", &mut io)
        .expect_err("controls must not run before initialization");
    assert!(before_init.message.contains("initialize"));

    let mut io = Transcript {
        expected_actions: VecDeque::from([
            BusAction::Write(vec![0x00, 0x11]),
            BusAction::Write(vec![0xfe, 0x1e]),
            BusAction::Write(vec![0x00, 0x01]),
            BusAction::Write(vec![0x00, 0x81]),
        ]),
        expected_delays: VecDeque::from([1]),
    };
    instance.initialize(&mut io).expect("initialize PCA9685");
    let unknown = instance
        .control("not_a_control", &mut io)
        .expect_err("unknown control must be rejected");
    assert!(unknown.message.contains("unknown control"));
    assert!(io.expected_actions.is_empty());
    assert!(io.expected_delays.is_empty());
}

#[test]
fn brightness_endpoints_are_monotonic_direct_off_counts() {
    let artifact = compiled_pca9685();
    let mut io = Transcript {
        expected_actions: VecDeque::from([
            BusAction::Write(vec![0x00, 0x11]),
            BusAction::Write(vec![0xfe, 0x1e]),
            BusAction::Write(vec![0x00, 0x01]),
            BusAction::Write(vec![0x00, 0x81]),
            BusAction::Write(vec![0x06, 0x00, 0x00, 0x01, 0x00]),
            BusAction::Write(vec![0x06, 0x00, 0x00, 0xff, 0x0f]),
        ]),
        expected_delays: VecDeque::from([1]),
    };
    let mut instance = DeviceInstance::new(&artifact.spec).unwrap();
    instance.initialize(&mut io).unwrap();
    for brightness in [1, 4095] {
        let params = [("brightness".to_owned(), Value::Integer(brightness))]
            .into_iter()
            .collect();
        instance
            .control_with_params("led0_brightness", &params, &mut io)
            .unwrap();
    }
    assert!(io.expected_actions.is_empty());
}
