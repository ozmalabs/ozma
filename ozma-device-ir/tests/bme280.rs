// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Datasheet-shaped BME280 acceptance.  The transcript is an intentionally
//! independent fixture: it supplies calibration and ADC bytes, while the
//! production compiler and decoded artifact execute the program.

use ozma_device_ir::{
    decode_artifact, Bus, BusAction, BusBinding, DeviceInstance, DeviceIo, Value,
};
use std::collections::VecDeque;
use std::fs;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

const RENODE_SCRIPT: &str = r#"
mach create
machine LoadPlatformDescriptionFromString "i2c: I2C.LiteX_I2C @ sysbus 0xF0007000"
machine LoadPlatformDescriptionFromString "bme280: I2C.BME280 @ i2c 0x76"
python """
from System import Array, Byte
from System.IO import File
sensor = monitor.Machine["sysbus.i2c.bme280"]
sensor.Temperature = 25
sensor.Humidity = 60
sensor.Pressure = 1000
def read_command(command, count):
    sensor.Write(Array[Byte](command))
    return ''.join('%02X' % int(value) for value in sensor.Read(count))
frames = [read_command([0xD0], 1), read_command([0x88], 26), read_command([0xE1], 7), read_command([0xF7], 8)]
File.WriteAllText("@OUTPUT@", '\n'.join(frames))
"""
quit
"#;

struct RenodeFrames(VecDeque<Vec<u8>>);

impl DeviceIo for RenodeFrames {
    fn perform(
        &mut self,
        binding: &BusBinding,
        action: BusAction,
    ) -> Result<Option<Value>, String> {
        assert_eq!(binding.id, "i2c");
        assert_eq!(
            binding.bus,
            Bus::I2c {
                address: 0x76,
                ten_bit: false
            }
        );
        match action {
            BusAction::WriteRead { write, read_length } => {
                let frame = self.0.pop_front().ok_or("Renode returned too few frames")?;
                if frame.len() != read_length as usize {
                    return Err("Renode frame length mismatch".into());
                }
                match write.as_slice() {
                    [0xd0] if read_length == 1 => assert_eq!(frame, [0x60]),
                    [0x88] if read_length == 26 => assert_eq!(frame.len(), 26),
                    [0xe1] if read_length == 7 => assert_eq!(frame, vec![0; 7]),
                    [0xf7] if read_length == 8 => {
                        assert_eq!(frame, vec![0, 0, 0, 0, 0, 0xff, 0xf6, 0x50])
                    }
                    _ => {
                        return Err(format!(
                            "unexpected BME280 command: {write:02x?}/{read_length}"
                        ))
                    }
                }
                Ok(Some(Value::Bytes(frame)))
            }
            BusAction::Write(data) => {
                assert!(data == [0xf2, 1] || data == [0xf4, 0x49]);
                Ok(None)
            }
            action => Err(format!("unexpected Renode action: {action:?}")),
        }
    }

    fn delay_ms(&mut self, milliseconds: u32) -> Result<(), String> {
        assert_eq!(milliseconds, 10);
        Ok(())
    }
}

struct Transcript {
    expected: VecDeque<(BusAction, Option<Value>)>,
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
                address: 0x76,
                ten_bit: false
            }
        );
        let (expected, value) = self
            .expected
            .pop_front()
            .ok_or("unexpected extra operation")?;
        assert_eq!(action, expected);
        Ok(value)
    }

    fn delay_ms(&mut self, milliseconds: u32) -> Result<(), String> {
        assert_eq!(milliseconds, 10);
        Ok(())
    }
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

fn compiled_bme280() -> ozma_device_ir::CompiledArtifact {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("ozma-bme280-{}-{nonce}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let spec = dir.join("bme280.device.json");
    let output = dir.join("bme280.artifact.json");
    fs::write(
        &spec,
        include_str!("../../examples/device/bme280.device.json"),
    )
    .unwrap();
    let compiler = env!("CARGO_BIN_EXE_ozma-device-compile");
    let result = Command::new(compiler)
        .arg(&spec)
        .args(["--output", output.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "compiler failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    let artifact = decode_artifact(&fs::read(&output).unwrap()).unwrap();
    fs::remove_dir_all(dir).unwrap();
    artifact
}

#[test]
fn production_compiler_artifact_executes_bosch_calibration_fixture() {
    let artifact = compiled_bme280();
    assert_eq!(artifact.device_id, "bme280");
    let (calib_lo, calib_hi) = calibration();
    let mut io = Transcript {
        expected: VecDeque::from([
            (
                BusAction::WriteRead {
                    write: vec![0xd0],
                    read_length: 1,
                },
                Some(Value::Bytes(vec![0x60])),
            ),
            (
                BusAction::WriteRead {
                    write: vec![0x88],
                    read_length: 26,
                },
                Some(Value::Bytes(calib_lo)),
            ),
            (
                BusAction::WriteRead {
                    write: vec![0xe1],
                    read_length: 7,
                },
                Some(Value::Bytes(calib_hi)),
            ),
            (BusAction::Write(vec![0xf2, 1]), None),
            (BusAction::Write(vec![0xf4, 0x49]), None),
            (
                BusAction::WriteRead {
                    write: vec![0xf7],
                    read_length: 8,
                },
                Some(Value::Bytes(measurement(415148, 519888, 32257))),
            ),
        ]),
    };
    let mut instance = DeviceInstance::new(&artifact.spec).unwrap();
    instance.initialize(&mut io).unwrap();
    let result = instance.sample(&mut io).unwrap();
    assert!(io.expected.is_empty());
    assert_eq!(result.values["temperature"], Value::Integer(2508));
    assert_eq!(result.values["pressure"], Value::Integer(10065325));
    assert_eq!(result.values["relative_humidity"], Value::Integer(6327));
}

#[test]
fn wrong_chip_id_is_rejected_before_calibration_read() {
    let artifact = compiled_bme280();
    let mut io = Transcript {
        expected: VecDeque::from([(
            BusAction::WriteRead {
                write: vec![0xd0],
                read_length: 1,
            },
            Some(Value::Bytes(vec![0x58])),
        )]),
    };
    let mut instance = DeviceInstance::new(&artifact.spec).unwrap();
    let error = instance.initialize(&mut io).unwrap_err();
    assert!(error.message.contains("bme280_wrong_chip_id"));
    assert!(io.expected.is_empty());
}

#[test]
fn zero_pressure_calibration_is_a_fault_boundary() {
    let artifact = compiled_bme280();
    let (mut low, high) = calibration();
    low[6] = 0;
    low[7] = 0;
    let mut io = Transcript {
        expected: VecDeque::from([
            (
                BusAction::WriteRead {
                    write: vec![0xd0],
                    read_length: 1,
                },
                Some(Value::Bytes(vec![0x60])),
            ),
            (
                BusAction::WriteRead {
                    write: vec![0x88],
                    read_length: 26,
                },
                Some(Value::Bytes(low)),
            ),
            (
                BusAction::WriteRead {
                    write: vec![0xe1],
                    read_length: 7,
                },
                Some(Value::Bytes(high)),
            ),
            (BusAction::Write(vec![0xf2, 1]), None),
            (BusAction::Write(vec![0xf4, 0x49]), None),
            (
                BusAction::WriteRead {
                    write: vec![0xf7],
                    read_length: 8,
                },
                Some(Value::Bytes(measurement(415148, 519888, 32257))),
            ),
        ]),
    };
    let mut instance = DeviceInstance::new(&artifact.spec).unwrap();
    instance.initialize(&mut io).unwrap();
    let error = instance.sample(&mut io).unwrap_err();
    assert!(error.message.contains("bme280_pressure_calibration_zero"));
}

#[test]
#[ignore = "requires Renode 1.17.1; set OZMA_RENODE_BIN"]
fn production_artifact_executes_against_renode_bme280_model() {
    let renode =
        std::env::var("OZMA_RENODE_BIN").expect("set OZMA_RENODE_BIN to Renode executable");
    let artifact = compiled_bme280();
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let directory =
        std::env::temp_dir().join(format!("ozma-renode-bme280-{}-{nonce}", std::process::id()));
    fs::create_dir_all(&directory).unwrap();
    let output_path = directory.join("raw-frames.txt");
    let escaped = output_path
        .to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    let script_path = directory.join("bme280.resc");
    fs::write(&script_path, RENODE_SCRIPT.replace("@OUTPUT@", &escaped)).unwrap();
    let output = Command::new(&renode)
        .args(["--console", "--disable-gui", "--hide-log"])
        .arg(&script_path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "Renode failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let frames = fs::read_to_string(&output_path)
        .unwrap()
        .lines()
        .map(parse_hex)
        .collect::<Result<VecDeque<_>, _>>()
        .unwrap();
    assert_eq!(frames.len(), 4);
    let mut instance = DeviceInstance::new(&artifact.spec).unwrap();
    let mut io = RenodeFrames(frames);
    instance.initialize(&mut io).unwrap();
    // Renode's 1.17.1 model exposes the independent register protocol and
    // sensor properties, but leaves pressure/temperature calibration words at
    // zero.  The production IR therefore reaches, and reports, its documented
    // divide-by-zero safety boundary rather than accepting invalid output.
    let error = instance.sample(&mut io).unwrap_err();
    assert!(error.message.contains("bme280_pressure_calibration_zero"));
    assert!(io.0.is_empty());
    fs::remove_dir_all(directory).unwrap();
}

fn parse_hex(line: &str) -> Result<Vec<u8>, String> {
    if !line.len().is_multiple_of(2) {
        return Err(format!("odd-length Renode frame: {line}"));
    }
    (0..line.len())
        .step_by(2)
        .map(|offset| {
            u8::from_str_radix(&line[offset..offset + 2], 16).map_err(|error| error.to_string())
        })
        .collect()
}
