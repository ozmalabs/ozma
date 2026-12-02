// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Production compiler/artifact proof for a generic bounded IIO ADC input.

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
        assert_eq!(binding.id, "adc");
        assert_eq!(
            binding.bus,
            Bus::Adc {
                device: "iio:device0".into(),
                channel: "voltage0".into(),
                max_samples_per_second: 10
            }
        );
        let (expected, value) = self
            .expected
            .pop_front()
            .ok_or_else(|| "unexpected ADC action".to_owned())?;
        assert_eq!(action, expected);
        Ok(value)
    }

    fn delay_ms(&mut self, milliseconds: u32) -> Result<(), String> {
        assert_eq!(milliseconds, 0);
        Ok(())
    }
}

#[test]
fn production_artifact_reads_bounded_adc_and_emits_raw_value() {
    let spec: ozma_device_ir::DeviceSpec =
        serde_json::from_str(include_str!("../../examples/device/adc-input.device.json")).unwrap();
    let artifact =
        decode_artifact(&compile(&spec).expect("compile generic ADC IR")).expect("decode artifact");
    let mut instance = DeviceInstance::new(&artifact.spec).expect("valid ADC artifact");
    let mut init = Transcript {
        expected: VecDeque::new(),
    };
    instance
        .initialize(&mut init)
        .expect("initialize ADC artifact");
    let mut io = Transcript {
        expected: VecDeque::from([(
            BusAction::AdcRead { samples: 4 },
            Some(Value::Integer(1234)),
        )]),
    };
    let result = instance.sample(&mut io).expect("sample ADC artifact");
    assert!(io.expected.is_empty());
    assert_eq!(result.values.get("raw"), Some(&Value::Integer(1234)));
    assert_eq!(artifact.spec, spec);
}
