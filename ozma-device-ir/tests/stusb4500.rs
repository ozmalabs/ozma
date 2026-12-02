// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Datasheet transcript for the read-only STUSB4500 status artifact.

use ozma_device_ir::{
    Bus, BusAction, BusBinding, DeviceInstance, DeviceIo, Value, compile, decode_artifact,
};
use std::collections::VecDeque;

struct Transcript(VecDeque<(BusAction, Value)>);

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
                address: 0x28,
                ten_bit: false
            }
        );
        let (expected, value) = self.0.pop_front().ok_or("unexpected STUSB4500 I/O")?;
        assert_eq!(action, expected);
        Ok(Some(value))
    }

    fn delay_ms(&mut self, milliseconds: u32) -> Result<(), String> {
        assert_eq!(milliseconds, 0);
        Ok(())
    }
}

#[test]
fn reads_only_non_read_clear_status_registers_and_decodes_datasheet_fields() {
    let spec: ozma_device_ir::DeviceSpec =
        serde_json::from_str(include_str!("../../examples/device/stusb4500.device.json")).unwrap();
    let artifact = decode_artifact(&compile(&spec).unwrap()).unwrap();
    assert_eq!(
        artifact.spec.limits.minimum_sampling_interval_ms,
        Some(2000)
    );
    assert!(artifact.spec.program.init.is_empty());
    assert!(artifact.spec.program.controls.is_empty());
    assert!(
        artifact
            .spec
            .program
            .sample
            .iter()
            .take(3)
            .all(|step| matches!(step,
                ozma_device_ir::Step::WriteRead { write, read_length: 1, .. }
                    if write.len() == 1 && matches!(write[0], 0x0e | 0x11 | 0x15)
            ))
    );

    let mut instance = DeviceInstance::new(&artifact.spec).unwrap();
    let mut io = Transcript(VecDeque::from([
        (
            BusAction::WriteRead {
                write: vec![0x0e],
                read_length: 1,
            },
            Value::Bytes(vec![0x21]),
        ),
        (
            BusAction::WriteRead {
                write: vec![0x11],
                read_length: 1,
            },
            Value::Bytes(vec![0x16]),
        ),
        (
            BusAction::WriteRead {
                write: vec![0x15],
                read_length: 1,
            },
            Value::Bytes(vec![0x82]),
        ),
    ]));
    instance.initialize(&mut io).unwrap();
    let result = instance.sample(&mut io).unwrap();
    assert_eq!(result.values["attached"], Value::Boolean(true));
    assert_eq!(result.values["attached_device"], Value::Integer(1));
    assert_eq!(result.values["power_mode"], Value::Integer(0));
    assert_eq!(result.values["data_mode"], Value::Integer(0));
    assert_eq!(
        result.values["looking_for_connection"],
        Value::Boolean(false)
    );
    assert_eq!(result.values["connect_result"], Value::Integer(1));
    assert_eq!(result.values["cc1_state"], Value::Integer(2));
    assert_eq!(result.values["cc2_state"], Value::Integer(1));
    assert_eq!(result.values["reverse_cc2"], Value::Boolean(true));
    assert_eq!(result.values["typec_fsm_state"], Value::Integer(2));
    assert!(io.0.is_empty());
}
