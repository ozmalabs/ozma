//! ST LIS3DH datasheet-vector checks for its generic Device IR artifact.

use ozma_device_ir::{
    decode_artifact, Bus, BusAction, BusBinding, DeviceInstance, DeviceIo, Value,
};
use std::collections::VecDeque;

struct Transcript {
    expected: VecDeque<(BusAction, Option<Value>)>,
    delays: VecDeque<u32>,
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
                address: 0x18,
                ten_bit: false
            }
        );
        let (expected, response) = self.expected.pop_front().ok_or("unexpected LIS3DH I/O")?;
        assert_eq!(action, expected);
        Ok(response)
    }

    fn delay_ms(&mut self, milliseconds: u32) -> Result<(), String> {
        assert_eq!(self.delays.pop_front(), Some(milliseconds));
        Ok(())
    }
}

fn artifact() -> ozma_device_ir::CompiledArtifact {
    let spec: ozma_device_ir::DeviceSpec =
        serde_json::from_str(include_str!("../../examples/device/lis3dh.device.json")).unwrap();
    decode_artifact(&ozma_device_ir::compile(&spec).unwrap()).unwrap()
}

fn startup(instance: &mut DeviceInstance, who_am_i: u8) -> Transcript {
    let mut io = Transcript {
        expected: VecDeque::from([
            (
                BusAction::WriteRead {
                    write: vec![0x0f],
                    read_length: 1,
                },
                Some(Value::Bytes(vec![who_am_i])),
            ),
            (BusAction::Write(vec![0x20, 0x57]), None),
            (BusAction::Write(vec![0x23, 0x88]), None),
        ]),
        delays: VecDeque::from([5, 70]),
    };
    instance.initialize(&mut io).unwrap();
    io
}

#[test]
fn datasheet_vector_checks_identity_configuration_autoincrement_and_signed_scaling() {
    let artifact = artifact();
    let mut instance = DeviceInstance::new(&artifact.spec).unwrap();
    let io = startup(&mut instance, 0x33);
    assert!(io.expected.is_empty());
    assert!(io.delays.is_empty());

    // 12-bit high-resolution values are left-aligned in 16-bit registers;
    // samples represent -1234 mg, +500 mg and +1000 mg at 1 mg/digit.
    let mut sample = Transcript {
        expected: VecDeque::from([(
            BusAction::WriteRead {
                write: vec![0xa8], // auto-increment bit + OUT_X_L (0x28)
                read_length: 6,
            },
            Some(Value::Bytes(vec![0xe0, 0xb2, 0x40, 0x1f, 0x80, 0x3e])),
        )]),
        delays: VecDeque::new(),
    };
    let result = instance.sample(&mut sample).unwrap();
    assert!(sample.expected.is_empty());
    assert_eq!(
        result.values.get("acceleration_x_mg"),
        Some(&Value::Integer(-1234))
    );
    assert_eq!(
        result.values.get("acceleration_y_mg"),
        Some(&Value::Integer(500))
    );
    assert_eq!(
        result.values.get("acceleration_z_mg"),
        Some(&Value::Integer(1000))
    );
}

#[test]
fn startup_rejects_an_unexpected_identity_before_configuration_writes() {
    let artifact = artifact();
    let mut instance = DeviceInstance::new(&artifact.spec).unwrap();
    let mut io = Transcript {
        expected: VecDeque::from([(
            BusAction::WriteRead {
                write: vec![0x0f],
                read_length: 1,
            },
            Some(Value::Bytes(vec![0x00])),
        )]),
        delays: VecDeque::from([5]),
    };
    let error = instance.initialize(&mut io).unwrap_err();
    assert!(error.to_string().contains("lis3dh_identity_mismatch"));
    assert!(io.expected.is_empty());
}
