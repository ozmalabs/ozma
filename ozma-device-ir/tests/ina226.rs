// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Datasheet-vector transcript checks for the INA226 IR artifact.

use ozma_device_ir::{
    decode_artifact, Bus, BusAction, BusBinding, DeviceInstance, DeviceIo, Value,
};
use std::collections::{BTreeMap, VecDeque};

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
                address: 0x41,
                ten_bit: false
            }
        );
        let (expected, response) = self
            .expected
            .pop_front()
            .ok_or("unexpected extra INA226 operation")?;
        assert_eq!(action, expected);
        response
    }

    fn delay_ms(&mut self, milliseconds: u32) -> Result<(), String> {
        assert_eq!(milliseconds, 10);
        Ok(())
    }
}

fn artifact() -> ozma_device_ir::CompiledArtifact {
    let spec: ozma_device_ir::DeviceSpec =
        serde_json::from_str(include_str!("../../examples/device/ina226.device.json")).unwrap();
    decode_artifact(&ozma_device_ir::compile(&spec).unwrap()).unwrap()
}

fn initialized() -> DeviceInstance {
    let artifact = artifact();
    let mut instance = DeviceInstance::new(&artifact.spec).unwrap();
    let mut io = Transcript {
        expected: VecDeque::from([
            (BusAction::Write(vec![0, 0x41, 0x27]), Ok(None)),
            (BusAction::Write(vec![5, 0x0a, 0x00]), Ok(None)),
        ]),
    };
    instance.initialize(&mut io).unwrap();
    instance
        .control_with_params(
            "configure",
            &BTreeMap::from([("shunt_microohms".into(), Value::Integer(2_000))]),
            &mut io,
        )
        .unwrap();
    instance
}

#[test]
fn ti_calibration_vector_and_register_scaling() {
    // TI Rev. C §6.5.1 example: 2mΩ, 1mA/bit, CAL=2560, current raw=10000,
    // bus raw=9584 (11.98V), power raw=4792 (119.8W).
    let mut instance = initialized();
    let mut io = Transcript {
        expected: VecDeque::from([
            (
                BusAction::WriteRead {
                    write: vec![2],
                    read_length: 2,
                },
                Ok(Some(Value::Bytes(vec![0x25, 0x70]))),
            ),
            (
                BusAction::WriteRead {
                    write: vec![4],
                    read_length: 2,
                },
                Ok(Some(Value::Bytes(vec![0x27, 0x10]))),
            ),
            (
                BusAction::WriteRead {
                    write: vec![3],
                    read_length: 2,
                },
                Ok(Some(Value::Bytes(vec![0x12, 0xb8]))),
            ),
            (
                BusAction::WriteRead {
                    write: vec![6],
                    read_length: 2,
                },
                Ok(Some(Value::Bytes(vec![0, 0]))),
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
                    write: vec![4],
                    read_length: 2,
                },
                Ok(Some(Value::Bytes(vec![0xff, 0x06]))),
            ),
            (
                BusAction::WriteRead {
                    write: vec![3],
                    read_length: 2,
                },
                Ok(Some(Value::Bytes(vec![0, 0]))),
            ),
            (
                BusAction::WriteRead {
                    write: vec![6],
                    read_length: 2,
                },
                Ok(Some(Value::Bytes(vec![0, 0]))),
            ),
        ]),
    };
    let positive = instance.sample(&mut io).unwrap();
    assert_eq!(positive.values["current_ma"], Value::Integer(10_000));
    assert_eq!(positive.values["voltage_v"], Value::Integer(11_980_000));
    assert_eq!(positive.values["power_mw"], Value::Integer(119_800));

    let negative = instance.sample(&mut io).unwrap();
    assert_eq!(negative.values["current_ma"], Value::Integer(-250));
    assert_eq!(negative.values["voltage_v"], Value::Integer(0));
    assert_eq!(negative.values["power_mw"], Value::Integer(0));
    assert!(io.expected.is_empty());
}

#[test]
fn math_overflow_flag_rejects_current_and_power_outputs() {
    let mut instance = initialized();
    let mut io = Transcript {
        expected: VecDeque::from([
            (
                BusAction::WriteRead {
                    write: vec![2],
                    read_length: 2,
                },
                Ok(Some(Value::Bytes(vec![0x25, 0x70]))),
            ),
            (
                BusAction::WriteRead {
                    write: vec![4],
                    read_length: 2,
                },
                Ok(Some(Value::Bytes(vec![0x27, 0x10]))),
            ),
            (
                BusAction::WriteRead {
                    write: vec![3],
                    read_length: 2,
                },
                Ok(Some(Value::Bytes(vec![0x12, 0xb8]))),
            ),
            (
                BusAction::WriteRead {
                    write: vec![6],
                    read_length: 2,
                },
                Ok(Some(Value::Bytes(vec![0, 4]))),
            ),
        ]),
    };
    let error = instance.sample(&mut io).unwrap_err();
    assert!(error.message.contains("ina226_math_overflow"));
    assert!(io.expected.is_empty());
}

#[test]
fn calibration_input_range_and_failed_write_are_checked() {
    let artifact = artifact();
    let mut instance = DeviceInstance::new(&artifact.spec).unwrap();
    let mut io = Transcript {
        expected: VecDeque::from([(BusAction::Write(vec![0, 0x41, 0x27]), Ok(None))]),
    };
    instance.initialize(&mut io).unwrap();
    let invalid = instance
        .control_with_params(
            "configure",
            &BTreeMap::from([("shunt_microohms".into(), Value::Integer(99))]),
            &mut io,
        )
        .unwrap_err();
    assert!(invalid.message.contains("outside its declared range"));

    let mut instance = DeviceInstance::new(&artifact.spec).unwrap();
    let mut io = Transcript {
        expected: VecDeque::from([
            (BusAction::Write(vec![0, 0x41, 0x27]), Ok(None)),
            (
                BusAction::Write(vec![5, 0x0a, 0x00]),
                Err("calibration bus failure".into()),
            ),
        ]),
    };
    instance.initialize(&mut io).unwrap();
    let failure = instance
        .control_with_params(
            "configure",
            &BTreeMap::from([("shunt_microohms".into(), Value::Integer(2_000))]),
            &mut io,
        )
        .unwrap_err();
    assert!(failure.message.contains("calibration bus failure"));
}
