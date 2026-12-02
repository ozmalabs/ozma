// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Production compiler/artifact proof for a bounded classic-CAN telemetry IR.

use ozma_device_ir::{
    decode_artifact, Bus, BusAction, BusBinding, DeviceInstance, DeviceIo, Value,
};
use std::collections::VecDeque;
use std::fs;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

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
                extended: false,
                data_bitrate: None,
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
        if milliseconds == 0 {
            Ok(())
        } else {
            Err(format!("unexpected delay {milliseconds}"))
        }
    }
}

fn compiled_artifact() -> ozma_device_ir::CompiledArtifact {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir =
        std::env::temp_dir().join(format!("ozma-can-telemetry-{}-{nonce}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let spec = dir.join("can-telemetry.device.json");
    let artifact = dir.join("can-telemetry.artifact.json");
    fs::write(
        &spec,
        include_str!("../../examples/device/can-telemetry.device.json"),
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_ozma-device-compile"))
        .args([spec.to_str().unwrap(), "--output"])
        .arg(&artifact)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "compiler failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    let decoded = decode_artifact(&fs::read(&artifact).unwrap()).unwrap();
    fs::remove_dir_all(dir).unwrap();
    decoded
}

#[test]
fn production_artifact_decodes_classic_can_telemetry() {
    let artifact = compiled_artifact();
    assert_eq!(
        artifact.spec.buses[0].bus,
        Bus::Can {
            interface: "can0".into(),
            bitrate: 500_000,
            extended: false,
            data_bitrate: None,
        }
    );
    let mut io = Transcript {
        expected: VecDeque::from([(
            BusAction::CanReceive {
                filter: ozma_device_ir::CanFilter {
                    id: 384,
                    mask: 2047,
                    extended: false,
                },
                length: 8,
                timeout_ms: 100,
                fd: false,
            },
            Some(Value::Bytes(vec![0x34, 0x12, 0xfb, 0, 0, 0, 0, 0])),
        )]),
    };
    let mut instance = DeviceInstance::new(&artifact.spec).unwrap();
    instance.initialize(&mut io).unwrap();
    let result = instance.sample(&mut io).unwrap();
    assert!(io.expected.is_empty());
    assert_eq!(result.values["engine_speed"], Value::Integer(0x1234));
    assert_eq!(result.values["coolant_temperature"], Value::Integer(-5));
}
