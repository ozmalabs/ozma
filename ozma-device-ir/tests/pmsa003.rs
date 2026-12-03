// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use ozma_device_ir::{
    compile, decode_artifact, Bus, BusAction, BusBinding, DeviceInstance, DeviceIo, DeviceSpec,
    Value,
};

struct Transcript(Vec<u8>);

impl DeviceIo for Transcript {
    fn perform(
        &mut self,
        binding: &BusBinding,
        action: BusAction,
    ) -> Result<Option<Value>, String> {
        assert_eq!(binding.id, "uart0");
        assert_eq!(
            binding.bus,
            Bus::Uart {
                interface: "uart0".into(),
                baud: 9600,
                data_bits: 8,
                parity: ozma_device_ir::Parity::None,
                stop_bits: 1,
            }
        );
        assert_eq!(
            action,
            BusAction::UartReadFrame {
                sync_prefix: vec![0x42, 0x4d, 0x00, 0x1c],
                frame_length: 32,
                max_scan_bytes: 64,
                timeout_ms: 5000,
            }
        );
        if self.0.get(..4) != Some(&[0x42, 0x4d, 0x00, 0x1c]) {
            return Err("UART frame sync prefix not found within scan limit".into());
        }
        Ok(Some(Value::Bytes(self.0.clone())))
    }

    fn delay_ms(&mut self, milliseconds: u32) -> Result<(), String> {
        assert_eq!(milliseconds, 0);
        Ok(())
    }
}

fn artifact() -> ozma_device_ir::CompiledArtifact {
    let spec: DeviceSpec =
        serde_json::from_str(include_str!("../../examples/device/pmsa003.device.json")).unwrap();
    decode_artifact(&compile(&spec).unwrap()).unwrap()
}

fn sample(
    frame: Vec<u8>,
) -> Result<ozma_device_ir::ExecutionResult, ozma_device_ir::ExecutionError> {
    let artifact = artifact();
    let mut instance = DeviceInstance::new(&artifact.spec).unwrap();
    instance.initialize(&mut Transcript(Vec::new())).unwrap();
    instance.sample(&mut Transcript(frame))
}

fn checksum(frame: &mut [u8; 32]) {
    let sum: u16 = frame[..30].iter().map(|byte| u16::from(*byte)).sum();
    frame[30..32].copy_from_slice(&sum.to_be_bytes());
}

fn boundary_frame(payload: u8) -> Vec<u8> {
    let mut frame = [0u8; 32];
    frame[..4].copy_from_slice(&[0x42, 0x4d, 0x00, 0x1c]);
    frame[4..30].fill(payload);
    checksum(&mut frame);
    frame.to_vec()
}

#[test]
fn pmsa003_nominal_frame_decodes_all_declared_outputs() {
    let frame = vec![
        0x42, 0x4d, 0x00, 0x1c, 0x00, 0x11, 0x00, 0x22, 0x00, 0x33, 0x00, 0x44, 0x00, 0x55, 0x00,
        0x66, 0x00, 0x0a, 0x00, 0x09, 0x00, 0x08, 0x00, 0x07, 0x00, 0x06, 0x00, 0x05, 0x00, 0x00,
        0x02, 0x3d,
    ];
    let result = sample(frame).unwrap();
    for (id, value) in [
        ("pm1_0_cf1", 17),
        ("pm2_5_cf1", 34),
        ("pm10_cf1", 51),
        ("pm1_0_atmospheric", 68),
        ("pm2_5_atmospheric", 85),
        ("pm10_atmospheric", 102),
        ("particles_gt_0_3um_per_0_1l", 10),
        ("particles_gt_0_5um_per_0_1l", 9),
        ("particles_gt_1_0um_per_0_1l", 8),
        ("particles_gt_2_5um_per_0_1l", 7),
        ("particles_gt_5_0um_per_0_1l", 6),
        ("particles_gt_10um_per_0_1l", 5),
    ] {
        assert_eq!(result.values.get(id), Some(&Value::Integer(value)), "{id}");
    }
}

#[test]
fn pmsa003_zero_and_wire_maximum_boundaries_decode() {
    let zero = sample(boundary_frame(0)).unwrap();
    assert_eq!(zero.values.get("pm1_0_cf1"), Some(&Value::Integer(0)));
    assert_eq!(
        zero.values.get("particles_gt_10um_per_0_1l"),
        Some(&Value::Integer(0))
    );
    let maximum = sample(boundary_frame(0xff)).unwrap();
    assert_eq!(
        maximum.values.get("pm1_0_cf1"),
        Some(&Value::Integer(65535))
    );
    assert_eq!(
        maximum.values.get("particles_gt_10um_per_0_1l"),
        Some(&Value::Integer(65535))
    );
}

#[test]
fn pmsa003_rejects_bad_checksum_header_and_length() {
    let mut bad_checksum = boundary_frame(0x22);
    *bad_checksum.last_mut().unwrap() ^= 1;
    assert!(sample(bad_checksum)
        .unwrap_err()
        .to_string()
        .contains("pmsa003_checksum_mismatch"));

    for (index, value) in [(0, 0x43), (3, 0x1b)] {
        let mut bad_prefix = boundary_frame(0);
        bad_prefix[index] = value;
        assert!(sample(bad_prefix)
            .unwrap_err()
            .to_string()
            .contains("sync prefix not found"));
    }
}
