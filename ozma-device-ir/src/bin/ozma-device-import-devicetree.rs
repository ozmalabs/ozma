// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Import Device Tree Source into a reviewable, non-executable report.

use ozma_device_ir::devicetree_import::{PartialDeviceTreeImport, MAX_DEVICETREE_BYTES};
use std::io::{self, Read, Write};
use std::process::ExitCode;

const USAGE: &str = "Usage: ozma-device-import-devicetree <device.dts|-> [-o|--output <partial.json|->]\n\nReads bounded Device Tree Source and writes a partial, non-executable Ozma import report. This does not generate a bus driver or executable DeviceSpec.";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("ozma-device-import-devicetree: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let Some(input) = args.next() else {
        return Err(USAGE.into());
    };
    if input == "-h" || input == "--help" {
        println!("{USAGE}");
        return Ok(());
    }
    let mut output = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            "-o" | "--output" => {
                let path = args.next().ok_or("-o/--output requires a path")?;
                if output.replace(path).is_some() {
                    return Err("output path was specified more than once".into());
                }
            }
            value if value.starts_with('-') && value != "-" => {
                return Err(format!("unknown option {value:?}\n\n{USAGE}"))
            }
            value => return Err(format!("unexpected argument {value:?}\n\n{USAGE}")),
        }
    }
    let bytes = if input == "-" {
        read_bounded(io::stdin().lock())
            .map_err(|error| format!("could not read stdin: {error}"))?
    } else {
        let file = std::fs::File::open(&input)
            .map_err(|error| format!("could not open {}: {error}", input))?;
        read_bounded(file).map_err(|error| format!("could not read {}: {error}", input))?
    };
    let source = std::str::from_utf8(&bytes)
        .map_err(|error| format!("Device Tree source is not UTF-8: {error}"))?;
    let locator = if input == "-" {
        "stdin".to_owned()
    } else {
        input.clone()
    };
    let partial = PartialDeviceTreeImport::parse(source, locator)
        .map_err(|error| error.to_string())?;
    let json = serde_json::to_vec_pretty(&partial)
        .map_err(|error| format!("could not encode report: {error}"))?;
    match output.as_deref() {
        None | Some("-") => io::stdout()
            .lock()
            .write_all(&json)
            .map_err(|error| format!("could not write stdout: {error}")),
        Some(path) => {
            std::fs::write(path, json).map_err(|error| format!("could not write {}: {error}", path))
        }
    }
}

fn read_bounded(mut reader: impl Read) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader
        .by_ref()
        .take(MAX_DEVICETREE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_DEVICETREE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("input exceeds {MAX_DEVICETREE_BYTES} bytes"),
        ));
    }
    Ok(bytes)
}
