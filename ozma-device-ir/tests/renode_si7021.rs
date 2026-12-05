// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! External-model acceptance: run the IR definition against Renode's upstream
//! SI70xx peripheral model. Set OZMA_RENODE_BIN to the Renode executable and
//! run this ignored test explicitly.

use ozma_device_ir::{
    decode_artifact, Bus, BusAction, BusBinding, DeviceInstance, DeviceIo, Value,
};
use std::collections::VecDeque;
use std::fs;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

const MODEL_SCRIPT: &str = r#"
mach create
machine LoadPlatformDescriptionFromString "i2c: I2C.LiteX_I2C @ sysbus 0xF0007000"
machine LoadPlatformDescriptionFromString "si7021: Sensors.SI70xx @ i2c 0x40 { model: Model.SI7021 }"
python """
from System import Array, Byte
from System.IO import File
sensor = monitor.Machine["sysbus.i2c.si7021"]
sensor.Temperature = 24.66
sensor.Humidity = 56.5
def read_command(command, count):
    sensor.Write(Array[Byte](command))
    return ''.join('%02X' % int(value) for value in sensor.Read(count))
frames = [
    read_command([0xFA, 0x0F], 8),
    read_command([0xFC, 0xC9], 6),
    read_command([0xE5], 3),
    read_command([0xE0], 2),
]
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
                address: 0x40,
                ten_bit: false
            }
        );
        let BusAction::WriteRead { write, read_length } = action else {
            return Err(format!("unexpected bus operation: {action:?}"));
        };
        let mut frame = self.0.pop_front().ok_or("Renode returned too few frames")?;
        match write.as_slice() {
            [0xFA, 0x0F] if read_length == 8 => add_eid_a_crc(&mut frame),
            [0xFC, 0xC9] if read_length == 6 => add_eid_b_crc(&mut frame),
            [0xE5] if read_length == 3 => add_crc(&mut frame),
            [0xE0] if read_length == 2 => {}
            _ => {
                return Err(format!(
                    "unexpected Si7021 command/read size: {write:02x?}/{read_length}"
                ));
            }
        }
        if frame.len() != read_length as usize {
            return Err(format!(
                "Renode frame has {} bytes; expected {read_length}",
                frame.len()
            ));
        }
        Ok(Some(Value::Bytes(frame)))
    }

    fn delay_ms(&mut self, _: u32) -> Result<(), String> {
        Ok(())
    }
}

#[test]
#[ignore = "requires external Renode installation; set OZMA_RENODE_BIN"]
fn datasheet_generated_ir_runs_against_renode_si70xx_model() {
    let renode =
        std::env::var("OZMA_RENODE_BIN").expect("set OZMA_RENODE_BIN to Renode executable");
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let directory =
        std::env::temp_dir().join(format!("ozma-renode-si7021-{}-{nonce}", std::process::id()));
    fs::create_dir_all(&directory).unwrap();
    let output_path = directory.join("raw-frames.txt");
    let output_path = output_path
        .to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    let script_path = directory.join("si7021.resc");
    fs::write(&script_path, MODEL_SCRIPT.replace("@OUTPUT@", &output_path)).unwrap();

    // Exercise the same boundary used for an unsupported device: compile the
    // generated JSON with the production CLI, then load the artifact that the
    // node would receive. Renode remains independent of this definition.
    let spec_path = directory.join("si7021.device.json");
    let artifact_path = directory.join("si7021.artifact.json");
    fs::write(
        &spec_path,
        include_str!("../../examples/device/si7021.device.json"),
    )
    .unwrap();
    let compiler = env!("CARGO_BIN_EXE_ozma-device-compile");
    let compiled = Command::new(compiler)
        .arg(&spec_path)
        .args(["--output", artifact_path.to_str().unwrap()])
        .output()
        .unwrap_or_else(|error| panic!("failed to launch {compiler}: {error}"));
    assert!(
        compiled.status.success(),
        "device artifact compilation failed: {}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let artifact_bytes = fs::read(&artifact_path)
        .unwrap_or_else(|error| panic!("compiler did not write a loadable artifact: {error}"));
    let artifact = decode_artifact(&artifact_bytes)
        .unwrap_or_else(|error| panic!("compiled device artifact could not be loaded: {error}"));
    assert_eq!(artifact.device_id, "si7021");

    let output = Command::new(&renode)
        .args(["--console", "--disable-gui", "--hide-log"])
        .arg(&script_path)
        .output()
        .unwrap_or_else(|error| panic!("failed to launch Renode at {renode}: {error}"));
    assert!(
        output.status.success(),
        "Renode failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let encoded_frames =
        fs::read_to_string(directory.join("raw-frames.txt")).unwrap_or_else(|error| {
            panic!(
                "Renode did not emit model frames: {error}\n{}",
                String::from_utf8_lossy(&output.stdout)
            )
        });
    let frames = encoded_frames
        .lines()
        .map(parse_hex)
        .collect::<Result<VecDeque<_>, _>>()
        .unwrap();
    assert_eq!(frames.len(), 4);

    let mut instance = DeviceInstance::new(&artifact.spec).unwrap();
    let mut io = RenodeFrames(frames);
    instance.initialize(&mut io).unwrap();
    let sample = instance.sample(&mut io).unwrap();
    assert!(
        io.0.is_empty(),
        "IR did not consume every Renode model frame"
    );
    assert_eq!(sample.values["relative_humidity"], Value::Integer(5650));
    // Renode quantizes the configured decimal to raw 16-bit code and the IR
    // masks the two status bits, yielding 24.65 C for the 24.66 C model input.
    assert_eq!(sample.values["temperature"], Value::Integer(2465));
    fs::remove_dir_all(directory).unwrap();
}

fn parse_hex(line: &str) -> Result<Vec<u8>, String> {
    if !line.len().is_multiple_of(2) {
        return Err(format!("odd-length Renode hex frame: {line}"));
    }
    (0..line.len())
        .step_by(2)
        .map(|offset| {
            u8::from_str_radix(&line[offset..offset + 2], 16).map_err(|error| error.to_string())
        })
        .collect()
}

fn add_eid_a_crc(frame: &mut Vec<u8>) {
    let data = frame.iter().step_by(2).copied().collect::<Vec<_>>();
    assert_eq!(data.len(), 4);
    *frame = data
        .into_iter()
        .flat_map(|byte| [byte, crc8(&[byte])])
        .collect();
}

fn add_eid_b_crc(frame: &mut [u8]) {
    assert_eq!(frame.len(), 6);
    frame[2] = crc8(&frame[..2]);
    frame[5] = crc8(&frame[3..5]);
}

fn add_crc(frame: &mut Vec<u8>) {
    assert_eq!(frame.len(), 2);
    frame.push(crc8(frame));
}

fn crc8(bytes: &[u8]) -> u8 {
    let mut crc = 0u8;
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
