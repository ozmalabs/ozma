//! Production compiler/artifact proof for CAN-FD send and receive operations.

use ozma_device_ir::{
    compile, decode_artifact, Bus, BusAction, BusBinding, DeviceInstance, DeviceIo, Value,
};
use std::collections::VecDeque;

struct Transcript {
    expected: VecDeque<(BusAction, Option<Value>)>,
}

impl DeviceIo for Transcript {
    fn perform(
        &mut self,
        binding: &BusBinding,
        action: BusAction,
    ) -> Result<Option<Value>, String> {
        assert_eq!(binding.id, "can0");
        assert_eq!(
            binding.bus,
            Bus::Can {
                interface: "can0".into(),
                bitrate: 500_000,
                data_bitrate: Some(2_000_000),
                extended: false,
            }
        );
        let (expected, value) = self
            .expected
            .pop_front()
            .ok_or_else(|| format!("unexpected action {action:?}"))?;
        assert_eq!(action, expected);
        Ok(value)
    }

    fn delay_ms(&mut self, milliseconds: u32) -> Result<(), String> {
        assert_eq!(milliseconds, 0);
        Ok(())
    }
}

#[test]
fn compiled_artifact_preserves_can_fd_flags_and_64_byte_receive() {
    let spec: ozma_device_ir::DeviceSpec = serde_json::from_str(include_str!(
        "../../examples/device/canfd-telemetry.device.json"
    ))
    .unwrap();
    let artifact =
        decode_artifact(&compile(&spec).expect("compile CAN-FD IR")).expect("decode artifact");
    let mut instance = DeviceInstance::new(&artifact.spec).expect("valid CAN-FD artifact");
    let mut init = Transcript {
        expected: VecDeque::from([(
            BusAction::CanSend {
                id: 512,
                data: vec![0x34, 0x12, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12],
                fd: true,
                brs: true,
            },
            None,
        )]),
    };
    instance
        .initialize(&mut init)
        .expect("initialize CAN-FD artifact");
    assert!(init.expected.is_empty());

    let mut frame = vec![0u8; 64];
    frame[0] = 0x34;
    frame[1] = 0x12;
    let mut io = Transcript {
        expected: VecDeque::from([(
            BusAction::CanReceive {
                filter: ozma_device_ir::CanFilter {
                    id: 512,
                    mask: 2047,
                    extended: false,
                },
                length: 64,
                timeout_ms: 100,
                fd: true,
            },
            Some(Value::Bytes(frame)),
        )]),
    };
    let result = instance.sample(&mut io).expect("sample CAN-FD artifact");
    assert!(io.expected.is_empty());
    assert_eq!(result.values["counter"], Value::Integer(0x1234));
}

#[test]
fn classic_can_defaults_remain_valid() {
    let spec: ozma_device_ir::DeviceSpec = serde_json::from_str(include_str!(
        "../../examples/device/can-telemetry.device.json"
    ))
    .unwrap();
    assert!(ozma_device_ir::validate(&spec, Default::default()).is_ok());
}
