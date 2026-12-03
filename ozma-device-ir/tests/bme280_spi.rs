// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! BME280 SPI acceptance through the production compiler and an exact transcript.

use ozma_device_ir::{
    decode_artifact, Bus, BusAction, BusBinding, DeviceInstance, DeviceIo, Value,
};
use std::collections::VecDeque;
use std::fs;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

struct Transcript {
    expected: VecDeque<(BusAction, Vec<u8>)>,
    expected_delays: VecDeque<u32>,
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
                chip_select: "bme280".into(),
                mode: 0,
                max_hz: 1_000_000,
            }
        );
        let (expected, response) = self
            .expected
            .pop_front()
            .ok_or_else(|| format!("unexpected extra SPI operation: {action:?}"))?;
        assert_eq!(action, expected);
        match action {
            BusAction::SpiTransfer { rx_length, .. } => {
                assert_eq!(response.len(), rx_length as usize);
                Ok(Some(Value::Bytes(response)))
            }
            _ => Err(format!("unexpected non-SPI operation: {action:?}")),
        }
    }

    fn delay_ms(&mut self, milliseconds: u32) -> Result<(), String> {
        let expected = self
            .expected_delays
            .pop_front()
            .ok_or_else(|| format!("unexpected extra delay: {milliseconds} ms"))?;
        assert_eq!(milliseconds, expected);
        Ok(())
    }
}

fn compiled_bme280_spi() -> ozma_device_ir::CompiledArtifact {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock before epoch")
        .as_nanos();
    let directory =
        std::env::temp_dir().join(format!("ozma-bme280-spi-{}-{nonce}", std::process::id()));
    fs::create_dir_all(&directory).expect("create compiler fixture directory");
    let spec_path = directory.join("bme280-spi.device.json");
    let artifact_path = directory.join("bme280-spi.artifact.json");
    fs::write(
        &spec_path,
        include_str!("../../examples/device/bme280-spi.device.json"),
    )
    .expect("write BME280 SPI definition");

    let compiler = env!("CARGO_BIN_EXE_ozma-device-compile");
    let result = Command::new(compiler)
        .arg(&spec_path)
        .args([
            "--output",
            artifact_path.to_str().expect("artifact path is UTF-8"),
        ])
        .output()
        .expect("launch production device compiler");
    assert!(
        result.status.success(),
        "production compiler failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    let bytes = fs::read(&artifact_path).expect("read compiled artifact");
    let artifact = decode_artifact(&bytes).expect("decode compiled artifact");
    fs::remove_dir_all(directory).expect("remove compiler fixture directory");
    artifact
}

fn le16(value: i64) -> [u8; 2] {
    (value as i16).to_le_bytes()
}

fn calibration() -> (Vec<u8>, Vec<u8>) {
    let t = [27504, 26435, -1000];
    let p = [36477, -10685, 3024, 2855, 140, -7, 15500, -14600, 6000];
    let mut low = Vec::new();
    low.extend_from_slice(&le16(t[0]));
    for value in &t[1..] {
        low.extend_from_slice(&le16(*value));
    }
    for value in p {
        low.extend_from_slice(&le16(value));
    }
    low.push(0); // reserved 0xA0
    low.push(75); // dig_H1 at 0xA1
    let h = [362, 0, 325, 50, 30];
    let mut high = Vec::new();
    high.extend_from_slice(&le16(h[0]));
    high.push(h[1] as u8);
    high.push((h[2] >> 4) as u8);
    high.push(((h[2] & 0xf) | ((h[3] & 0xf) << 4)) as u8);
    high.push((h[3] >> 4) as u8);
    high.push(h[4] as u8);
    (low, high)
}

fn measurement(adc_p: u32, adc_t: u32, adc_h: u16) -> Vec<u8> {
    vec![
        (adc_p >> 12) as u8,
        (adc_p >> 4) as u8,
        ((adc_p & 0xf) << 4) as u8,
        (adc_t >> 12) as u8,
        (adc_t >> 4) as u8,
        ((adc_t & 0xf) << 4) as u8,
        (adc_h >> 8) as u8,
        adc_h as u8,
    ]
}

fn init_transcript(chip_id: u8) -> VecDeque<(BusAction, Vec<u8>)> {
    let (calib_lo, calib_hi) = calibration();
    VecDeque::from([
        (
            BusAction::SpiTransfer {
                tx: vec![0xd0], // read bit set for chip ID register 0x50
                rx_length: 1,
            },
            vec![chip_id],
        ),
        (
            BusAction::SpiTransfer {
                tx: vec![0x88], // read bit set for calibration register 0x08
                rx_length: 26,
            },
            calib_lo,
        ),
        (
            BusAction::SpiTransfer {
                tx: vec![0xe1], // read bit set for calibration register 0x61
                rx_length: 7,
            },
            calib_hi,
        ),
    ])
}

#[test]
fn production_artifact_executes_spi_identity_calibration_and_forced_sample() {
    let artifact = compiled_bme280_spi();
    assert_eq!(artifact.device_id, "bme280-spi");
    assert_eq!(artifact.spec.buses.len(), 1);
    assert_eq!(
        artifact.spec.buses[0].bus,
        Bus::Spi {
            chip_select: "bme280".into(),
            mode: 0,
            max_hz: 1_000_000,
        }
    );

    let mut expected = init_transcript(0x60);
    expected.extend([
        (
            BusAction::SpiTransfer {
                tx: vec![0x72, 0x01], // write bit clear for register 0x72 (ctrl_hum)
                rx_length: 0,
            },
            vec![],
        ),
        (
            BusAction::SpiTransfer {
                tx: vec![0x74, 0x49], // write bit clear for register 0x74 (ctrl_meas)
                rx_length: 0,
            },
            vec![],
        ),
        (
            BusAction::SpiTransfer {
                tx: vec![0xf7], // read bit set for burst register 0x77
                rx_length: 8,
            },
            measurement(415148, 519888, 32257),
        ),
    ]);
    let mut io = Transcript {
        expected,
        expected_delays: VecDeque::from([10]),
    };
    let mut instance = DeviceInstance::new(&artifact.spec).expect("valid BME280 SPI artifact");
    instance
        .initialize(&mut io)
        .expect("read identity/calibration");
    let sample = instance
        .sample(&mut io)
        .expect("read and compensate sample");

    assert_eq!(sample.values["temperature"], Value::Integer(2508));
    assert_eq!(sample.values["pressure"], Value::Integer(10065325));
    assert_eq!(sample.values["relative_humidity"], Value::Integer(6327));
    assert!(io.expected.is_empty());
    assert!(io.expected_delays.is_empty());
}

#[test]
fn wrong_spi_chip_id_stops_before_calibration_reads() {
    let artifact = compiled_bme280_spi();
    let mut io = Transcript {
        expected: init_transcript(0x58).into_iter().take(1).collect(),
        expected_delays: VecDeque::new(),
    };
    let mut instance = DeviceInstance::new(&artifact.spec).expect("valid BME280 SPI artifact");
    let error = instance
        .initialize(&mut io)
        .expect_err("unexpected chip ID must reject initialization");

    assert!(error.message.contains("bme280_wrong_chip_id"));
    assert!(io.expected.is_empty());
}
