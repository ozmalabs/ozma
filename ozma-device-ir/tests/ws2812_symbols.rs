// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Datasheet-timing transcript for the embedded WS2812 SPI profile.

use ozma_device_ir::{
    compile, decode_artifact, Bus, BusAction, BusBinding, DeviceInstance, DeviceIo, Expr, Step,
    Value,
};
use std::collections::BTreeMap;

struct Transcript {
    expected: BusAction,
}

impl DeviceIo for Transcript {
    fn perform(
        &mut self,
        binding: &BusBinding,
        action: BusAction,
    ) -> Result<Option<Value>, String> {
        assert_eq!(binding.id, "spi");
        assert_eq!(
            binding.bus,
            Bus::Spi {
                chip_select: "rgb".into(),
                mode: 0,
                max_hz: 6_400_000,
            }
        );
        assert_eq!(action, self.expected);
        Ok(None)
    }

    fn delay_ms(&mut self, milliseconds: u32) -> Result<(), String> {
        assert_eq!(milliseconds, 0);
        Ok(())
    }
}

fn artifact() -> ozma_device_ir::CompiledArtifact {
    let spec: ozma_device_ir::DeviceSpec =
        serde_json::from_str(include_str!("../../examples/device/ws2812.device.json")).unwrap();
    decode_artifact(&compile(&spec).unwrap()).unwrap()
}

fn encode_pixels(pixels: &[u8]) -> Vec<u8> {
    let artifact = artifact();
    // Initialization is intentionally empty and should not touch the bus.
    let mut instance = DeviceInstance::new(&artifact.spec).unwrap();
    let expected = expected_waveform(pixels);
    instance.initialize(&mut NoIo).unwrap();
    instance
        .control_with_params(
            "write_pixels",
            &BTreeMap::from([("pixels".into(), Value::Bytes(pixels.to_vec()))]),
            &mut Transcript {
                expected: BusAction::SpiTransfer {
                    tx: expected.clone(),
                    rx_length: 0,
                },
            },
        )
        .unwrap();
    expected
}

struct NoIo;

impl DeviceIo for NoIo {
    fn perform(&mut self, _: &BusBinding, _: BusAction) -> Result<Option<Value>, String> {
        Err("empty init unexpectedly performed I/O".into())
    }
    fn delay_ms(&mut self, _: u32) -> Result<(), String> {
        Err("empty init unexpectedly delayed".into())
    }
}

#[allow(clippy::chunks_exact_to_as_chunks)]
fn expected_waveform(rgb: &[u8]) -> Vec<u8> {
    assert!(rgb.len().is_multiple_of(3));
    let mut result = Vec::with_capacity(rgb.len() * 8 + 225);
    for pixel in rgb.chunks_exact(3) {
        for component in [pixel[1], pixel[0], pixel[2]] {
            for shift in (0..8).rev() {
                result.push(if component & (1 << shift) != 0 {
                    0xf0
                } else {
                    0xc0
                });
            }
        }
    }
    result.resize(rgb.len() * 8 + 225, 0);
    result
}

#[test]
fn emits_grb_msb_symbols_with_datasheet_timing_and_reset() {
    let frame = encode_pixels(&[0x80, 0, 1]);
    assert_eq!(frame.len(), 249);
    assert_eq!(&frame[..8], &[0xc0; 8]); // G = 0
    assert_eq!(frame[8], 0xf0); // R7 = 1
    assert!(frame[9..16].iter().all(|byte| *byte == 0xc0));
    assert!(frame[16..23].iter().all(|byte| *byte == 0xc0));
    assert_eq!(frame[23], 0xf0); // B0 = 1
    assert!(frame[24..].iter().all(|byte| *byte == 0));

    // At 6.4 MHz each byte spans 1.25 us: 0xC0 has 2 high clocks/6 low,
    // and 0xF0 has 4 high/4 low. The reset suffix is 225*1.25us = 281.25us.
    let spi_period_ns = 1_000_000_000.0_f64 / 6_400_000.0;
    assert!((220.0..=380.0).contains(&(spi_period_ns * 2.0)));
    assert!((580.0..=1000.0).contains(&(spi_period_ns * 4.0)));
    assert!((580.0..=1000.0).contains(&(spi_period_ns * 6.0)));
    assert!(spi_period_ns * 8.0 >= 1_250.0);
    assert!(spi_period_ns * 8.0 * 225.0 > 280_000.0);
}

#[test]
fn rejects_partial_pixel_groups_and_invalid_channel_permutations() {
    let artifact = artifact();
    let mut instance = DeviceInstance::new(&artifact.spec).unwrap();
    instance.initialize(&mut NoIo).unwrap();
    let error = instance
        .control_with_params(
            "write_pixels",
            &BTreeMap::from([("pixels".into(), Value::Bytes(vec![1, 2]))]),
            &mut NoIo,
        )
        .unwrap_err();
    assert!(error.message.contains("complete groups"));

    let mut spec = artifact.spec.clone();
    let control = spec.program.controls.get_mut("write_pixels").unwrap();
    let ozma_device_ir::Control::Definition { steps, .. } = control else {
        panic!("expected parameterized control");
    };
    let Step::SpiWriteExpr { data, .. } = &mut steps[0] else {
        panic!("expected SPI expression write");
    };
    let Expr::BytesEncodeSymbols { byte_order, .. } = data else {
        panic!("expected byte symbol encoder");
    };
    *byte_order = vec![1, 1, 2];
    let errors = ozma_device_ir::validate(&spec, Default::default()).unwrap_err();
    assert!(errors
        .iter()
        .any(|error| error.message.contains("permutation")));
}
