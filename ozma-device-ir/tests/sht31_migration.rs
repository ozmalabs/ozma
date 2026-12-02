// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use ozma_device_ir::{
    Bus, BusAction, BusBinding, DeviceInstance, DeviceIo, DeviceSpec, Value, compile,
    decode_artifact,
};
use std::collections::VecDeque;

struct Transcript {
    expected: VecDeque<(BusAction, Option<Value>)>,
    delays: Vec<u32>,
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
                address: 0x44,
                ten_bit: false
            }
        );
        let (expected_action, response) = self.expected.pop_front().expect("unexpected I/O");
        assert_eq!(action, expected_action);
        Ok(response)
    }

    fn delay_ms(&mut self, milliseconds: u32) -> Result<(), String> {
        self.delays.push(milliseconds);
        Ok(())
    }
}

fn definition() -> DeviceSpec {
    serde_json::from_str(include_str!("../../examples/device/sht31.device.json")).unwrap()
}

fn transcript(frame: Vec<u8>) -> Transcript {
    Transcript {
        expected: VecDeque::from([
            (BusAction::Write(vec![0x24, 0x00]), None),
            (BusAction::Read { length: 6 }, Some(Value::Bytes(frame))),
        ]),
        delays: Vec::new(),
    }
}

fn initialize(instance: &mut DeviceInstance<'_>) {
    let mut io = Transcript {
        expected: VecDeque::new(),
        delays: Vec::new(),
    };
    instance.initialize(&mut io).unwrap();
}

#[test]
fn generated_sht31_ir_compiles_and_matches_documented_crc_vector() {
    let spec = definition();
    let artifact = compile(&spec).expect("valid SHT31 IR");
    let artifact = decode_artifact(&artifact).unwrap();
    let mut instance = DeviceInstance::new(&artifact.spec).unwrap();
    initialize(&mut instance);
    let mut io = transcript(vec![0x66, 0x66, 0x93, 0x80, 0x00, 0xa2]);

    let result = instance.sample(&mut io).unwrap();
    assert!(io.expected.is_empty());
    assert_eq!(io.delays, vec![20]);
    assert_eq!(
        result.values.get("temperature"),
        Some(&Value::Integer(2500))
    );
    assert_eq!(
        result.values.get("relative_humidity"),
        Some(&Value::Integer(5000))
    );
    assert_eq!(artifact.spec, spec);
}

#[test]
fn generated_sht31_ir_rejects_temperature_and_humidity_crc_errors() {
    let spec = definition();
    let mut temperature_bad = transcript(vec![0x66, 0x66, 0x92, 0x80, 0x00, 0xa2]);
    let mut instance = DeviceInstance::new(&spec).unwrap();
    initialize(&mut instance);
    let error = instance.sample(&mut temperature_bad).unwrap_err();
    assert!(error.message.contains("sht31_temperature_crc_mismatch"));
    assert!(!instance.values().contains_key("temperature"));

    let mut humidity_bad = transcript(vec![0x66, 0x66, 0x93, 0x80, 0x00, 0xa3]);
    let mut instance = DeviceInstance::new(&spec).unwrap();
    initialize(&mut instance);
    let error = instance.sample(&mut humidity_bad).unwrap_err();
    assert!(error.message.contains("sht31_humidity_crc_mismatch"));
    assert!(!instance.values().contains_key("temperature"));
}

#[test]
fn generated_sht31_ir_converts_raw_range_endpoints() {
    let spec = definition();
    let mut instance = DeviceInstance::new(&spec).unwrap();
    initialize(&mut instance);
    let mut min_frame = transcript(vec![0x00, 0x00, 0x81, 0x00, 0x00, 0x81]);
    let min = instance.sample(&mut min_frame).unwrap();
    assert_eq!(min.values.get("temperature"), Some(&Value::Integer(-4500)));
    assert_eq!(
        min.values.get("relative_humidity"),
        Some(&Value::Integer(0))
    );

    let mut max_frame = transcript(vec![0xff, 0xff, 0xac, 0xff, 0xff, 0xac]);
    // Reinitialization is not allowed, so create a fresh program instance.
    let mut max_instance = DeviceInstance::new(&spec).unwrap();
    initialize(&mut max_instance);
    let max = max_instance.sample(&mut max_frame).unwrap();
    assert_eq!(max.values.get("temperature"), Some(&Value::Integer(13000)));
    assert_eq!(
        max.values.get("relative_humidity"),
        Some(&Value::Integer(10000))
    );
}
