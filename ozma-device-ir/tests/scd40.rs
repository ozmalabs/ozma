// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Sensirion SCD4x datasheet-vector checks for the embedded SCD40 IR program.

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
                address: 0x62,
                ten_bit: false
            }
        );
        let (expected, response) = self.expected.pop_front().ok_or("unexpected SCD40 I/O")?;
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
        serde_json::from_str(include_str!("../../examples/device/scd40.device.json")).unwrap();
    decode_artifact(&ozma_device_ir::compile(&spec).unwrap()).unwrap()
}

fn crc8(bytes: &[u8]) -> u8 {
    let mut crc = 0xff_u8;
    for byte in bytes {
        crc ^= byte;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 {
                (crc << 1) ^ 0x31
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn frame(words: [u16; 3]) -> Vec<u8> {
    words
        .into_iter()
        .flat_map(|word| {
            let [high, low] = word.to_be_bytes();
            [high, low, crc8(&[high, low])]
        })
        .collect()
}

fn start(instance: &mut DeviceInstance) -> Transcript {
    let mut io = Transcript {
        expected: VecDeque::from([(BusAction::Write(vec![0x21, 0xb1]), None)]),
        delays: VecDeque::from([5000]),
    };
    instance.initialize(&mut io).unwrap();
    instance
        .control("start_periodic_measurement", &mut io)
        .unwrap();
    assert!(io.expected.is_empty());
    assert!(io.delays.is_empty());
    io
}

fn sample_transcript(frame: Vec<u8>) -> Transcript {
    Transcript {
        expected: VecDeque::from([
            (BusAction::Write(vec![0xec, 0x05]), None),
            (BusAction::Read { length: 9 }, Some(Value::Bytes(frame))),
        ]),
        delays: VecDeque::from([1]),
    }
}

#[test]
fn datasheet_vector_checks_big_endian_crc_conversion_and_abi() {
    let artifact = artifact();
    assert_eq!(artifact.runtime_abi, ozma_device_ir::DEVICE_RUNTIME_ABI);
    assert_eq!(
        artifact.spec.limits.minimum_sampling_interval_ms,
        Some(5000)
    );
    // SCD4x v1.7 §3.6.2 example: 500 ppm, 25 °C, 37 %RH.
    let datasheet_frame = vec![0x01, 0xf4, 0x33, 0x66, 0x67, 0xa2, 0x5e, 0xb9, 0x3c];
    assert_eq!(frame([500, 0x6667, 0x5eb9]), datasheet_frame);
    let mut instance = DeviceInstance::new(&artifact.spec).unwrap();
    let startup = start(&mut instance);
    assert!(startup.expected.is_empty());
    let mut io = sample_transcript(datasheet_frame);
    let result = instance.sample(&mut io).unwrap();
    assert!(io.expected.is_empty());
    assert!(io.delays.is_empty());
    assert_eq!(result.values.get("co2"), Some(&Value::Integer(500)));
    assert_eq!(
        result.values.get("temperature"),
        Some(&Value::Integer(2500))
    );
    assert_eq!(
        result.values.get("relative_humidity"),
        Some(&Value::Integer(3700))
    );
}

#[test]
fn every_crc_word_is_checked_before_emitting_any_output() {
    for crc_index in [2, 5, 8] {
        let mut response = frame([500, 0x6667, 0x5eb9]);
        response[crc_index] ^= 1;
        let mut instance = DeviceInstance::new(&artifact().spec).unwrap();
        let mut startup = start(&mut instance);
        startup.expected.clear();
        let error = instance
            .sample(&mut sample_transcript(response))
            .unwrap_err();
        assert!(error.message.contains(match crc_index {
            2 => "scd40_co2_crc_mismatch",
            5 => "scd40_temperature_crc_mismatch",
            _ => "scd40_humidity_crc_mismatch",
        }));
        assert!(instance.values().is_empty());
    }
}

#[test]
fn conversion_vectors_cover_raw_endpoints_and_nearest_centi_rounding() {
    let spec = artifact().spec;
    let mut min = DeviceInstance::new(&spec).unwrap();
    let mut startup = start(&mut min);
    startup.expected.clear();
    let min_result = min
        .sample(&mut sample_transcript(frame([0, 0, 0])))
        .unwrap();
    assert_eq!(min_result.values.get("co2"), Some(&Value::Integer(0)));
    assert_eq!(
        min_result.values.get("temperature"),
        Some(&Value::Integer(-4500))
    );
    assert_eq!(
        min_result.values.get("relative_humidity"),
        Some(&Value::Integer(0))
    );

    let mut max = DeviceInstance::new(&spec).unwrap();
    let mut startup = start(&mut max);
    startup.expected.clear();
    let max_result = max
        .sample(&mut sample_transcript(frame([40_000, u16::MAX, u16::MAX])))
        .unwrap();
    assert_eq!(max_result.values.get("co2"), Some(&Value::Integer(40_000)));
    assert_eq!(
        max_result.values.get("temperature"),
        Some(&Value::Integer(13_000))
    );
    assert_eq!(
        max_result.values.get("relative_humidity"),
        Some(&Value::Integer(10_000))
    );
}
