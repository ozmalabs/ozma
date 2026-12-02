// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Deterministic INA219 transcript tests for the production IR artifact.

use ozma_device_ir::{
    decode_artifact, Bus, BusAction, BusBinding, DeviceInstance, DeviceIo, Value,
};
use std::collections::VecDeque;

struct Transcript {
    expected: VecDeque<(BusAction, Result<Option<Value>, String>)>,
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
        let (expected, result) = self
            .expected
            .pop_front()
            .ok_or("unexpected extra operation")?;
        assert_eq!(action, expected);
        result
    }

    fn delay_ms(&mut self, milliseconds: u32) -> Result<(), String> {
        assert_eq!(milliseconds, 0);
        Ok(())
    }
}

fn artifact() -> ozma_device_ir::CompiledArtifact {
    let spec: ozma_device_ir::DeviceSpec =
        serde_json::from_str(include_str!("../../examples/device/ina219.device.json")).unwrap();
    decode_artifact(&ozma_device_ir::compile(&spec).unwrap()).unwrap()
}

fn configured_instance() -> DeviceInstance {
    let artifact = artifact();
    let mut instance = DeviceInstance::new(&artifact.spec).unwrap();
    let mut io = Transcript {
        expected: VecDeque::from([
            (BusAction::Write(vec![5, 0x10, 0x62]), Ok(None)),
            (BusAction::Write(vec![0, 0x39, 0x9f]), Ok(None)),
        ]),
    };
    instance.initialize(&mut io).unwrap();
    instance
        .control_with_params(
            "configure",
            &std::collections::BTreeMap::from([(
                "shunt_microohms".into(),
                Value::Integer(100_000),
            )]),
            &mut io,
        )
        .unwrap();
    instance
}

#[test]
fn normal_and_negative_current_preserve_register_scaling() {
    let mut instance = configured_instance();
    let mut io = Transcript {
        expected: VecDeque::from([
            (
                BusAction::WriteRead {
                    write: vec![1],
                    read_length: 2,
                },
                Ok(Some(Value::Bytes(vec![0, 100]))),
            ),
            (
                BusAction::WriteRead {
                    write: vec![2],
                    read_length: 2,
                },
                Ok(Some(Value::Bytes(vec![0x5d, 0xc0]))),
            ),
            (
                BusAction::WriteRead {
                    write: vec![3],
                    read_length: 2,
                },
                Ok(Some(Value::Bytes(vec![0, 50]))),
            ),
            (
                BusAction::WriteRead {
                    write: vec![1],
                    read_length: 2,
                },
                Ok(Some(Value::Bytes(vec![0xff, 0x9c]))),
            ),
            (
                BusAction::WriteRead {
                    write: vec![2],
                    read_length: 2,
                },
                Ok(Some(Value::Bytes(vec![0, 0]))),
            ),
            (
                BusAction::WriteRead {
                    write: vec![3],
                    read_length: 2,
                },
                Ok(Some(Value::Bytes(vec![0, 0]))),
            ),
        ]),
    };
    let first = instance.sample(&mut io).unwrap();
    assert_eq!(first.values["current_ma"], Value::Integer(10_000));
    assert_eq!(first.values["voltage_v"], Value::Integer(12_000));
    assert_eq!(first.values["power_mw"], Value::Integer(97_656));
    let second = instance.sample(&mut io).unwrap();
    assert_eq!(second.values["current_ma"], Value::Integer(-10_000));
    assert_eq!(second.values["voltage_v"], Value::Integer(0));
    assert_eq!(io.expected.len(), 0);
}

#[test]
fn typed_setup_rejects_invalid_shunt_and_failed_write() {
    let artifact = artifact();
    let mut instance = DeviceInstance::new(&artifact.spec).unwrap();
    let mut io = Transcript {
        expected: VecDeque::new(),
    };
    instance.initialize(&mut io).unwrap();
    let invalid = instance
        .control_with_params(
            "configure",
            &std::collections::BTreeMap::from([("shunt_microohms".into(), Value::Integer(1))]),
            &mut io,
        )
        .unwrap_err();
    assert!(invalid.message.contains("outside its declared range"));

    let mut instance = DeviceInstance::new(&artifact.spec).unwrap();
    let mut io = Transcript {
        expected: VecDeque::from([(
            BusAction::Write(vec![5, 0x10, 0x62]),
            Err("setup I/O failed".into()),
        )]),
    };
    instance.initialize(&mut io).unwrap();
    let failed = instance
        .control_with_params(
            "configure",
            &std::collections::BTreeMap::from([(
                "shunt_microohms".into(),
                Value::Integer(100_000),
            )]),
            &mut io,
        )
        .unwrap_err();
    assert!(failed.message.contains("setup I/O failed"));
}
