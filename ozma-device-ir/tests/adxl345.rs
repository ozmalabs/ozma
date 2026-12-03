//! Analog Devices ADXL345 Rev. G transcript checks for its generic Device IR artifact.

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
                address: 0x53,
                ten_bit: false
            }
        );
        let (expected, response) = self.expected.pop_front().ok_or("unexpected ADXL345 I/O")?;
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
        serde_json::from_str(include_str!("../../examples/device/adxl345.device.json")).unwrap();
    decode_artifact(&ozma_device_ir::compile(&spec).unwrap()).unwrap()
}

fn startup(instance: &mut DeviceInstance, devid: u8) -> Transcript {
    let mut io = Transcript {
        expected: VecDeque::from([
            (
                BusAction::WriteRead {
                    write: vec![0x00],
                    read_length: 1,
                },
                Some(Value::Bytes(vec![devid])),
            ),
            (BusAction::Write(vec![0x2c, 0x0a]), None),
            (BusAction::Write(vec![0x31, 0x08]), None),
            (BusAction::Write(vec![0x2d, 0x08]), None),
        ]),
        delays: VecDeque::from([10]),
    };
    instance.initialize(&mut io).unwrap();
    io
}

#[test]
fn datasheet_vector_checks_devid_setup_sequential_read_and_signed_mg_scaling() {
    let artifact = artifact();
    let mut instance = DeviceInstance::new(&artifact.spec).unwrap();
    let io = startup(&mut instance, 0xe5);
    assert!(io.expected.is_empty());
    assert!(io.delays.is_empty());

    // Full-resolution nominal scale is 256 LSB/g. The selected signed raw
    // values -128, +256 and +64 convert to -500, +1000 and +250 mg.
    let mut sample = Transcript {
        expected: VecDeque::from([(
            BusAction::WriteRead {
                write: vec![0x32], // DATAX0; I2C sequential read increments registers.
                read_length: 6,
            },
            Some(Value::Bytes(vec![0x80, 0xff, 0x00, 0x01, 0x40, 0x00])),
        )]),
        delays: VecDeque::new(),
    };
    let result = instance.sample(&mut sample).unwrap();
    assert!(sample.expected.is_empty());
    assert_eq!(
        result.values.get("acceleration_x_mg"),
        Some(&Value::Integer(-500))
    );
    assert_eq!(
        result.values.get("acceleration_y_mg"),
        Some(&Value::Integer(1000))
    );
    assert_eq!(
        result.values.get("acceleration_z_mg"),
        Some(&Value::Integer(250))
    );
}

#[test]
fn startup_rejects_an_unexpected_devid_before_configuration_writes() {
    let artifact = artifact();
    let mut instance = DeviceInstance::new(&artifact.spec).unwrap();
    let mut io = Transcript {
        expected: VecDeque::from([(
            BusAction::WriteRead {
                write: vec![0x00],
                read_length: 1,
            },
            Some(Value::Bytes(vec![0x00])),
        )]),
        delays: VecDeque::new(),
    };
    let error = instance.initialize(&mut io).unwrap_err();
    assert!(error.to_string().contains("adxl345_identity_mismatch"));
    assert!(io.expected.is_empty());
}
