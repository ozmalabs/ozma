// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Compile a JSON device IR specification to a deterministic Ozma artifact.

use ozma_device_ir::{compile, firmware_warnings, DeviceSpec, MAX_ARTIFACT_BYTES};
use std::io::{self, Read, Write};
use std::process::ExitCode;

const USAGE: &str = "Usage: ozma-device-compile <spec.json|-> [-o|--output <artifact.json|->]\n\nReads a DeviceSpec JSON file (or stdin when input is '-') and writes a validated,\nversioned artifact to the output path (or stdout when output is omitted or '-').";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("ozma-device-compile: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let Some(first) = args.next() else {
        return Err(USAGE.into());
    };
    if first == "-h" || first == "--help" {
        println!("{USAGE}");
        return Ok(());
    }

    let mut input = Some(first);
    let mut output = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            "-o" | "--output" => {
                let path = args
                    .next()
                    .ok_or_else(|| "-o/--output requires a path".to_owned())?;
                if output.replace(path).is_some() {
                    return Err("output path was specified more than once".into());
                }
            }
            value if value.starts_with('-') && value != "-" => {
                return Err(format!("unknown option {value:?}\n\n{USAGE}"));
            }
            value => {
                if input.is_some() {
                    return Err(format!(
                        "unexpected positional argument {value:?}\n\n{USAGE}"
                    ));
                }
                input = Some(value.to_owned());
            }
        }
    }

    let input = input.expect("input is initialized from the first argument");
    let source = if input == "-" {
        read_bounded(io::stdin().lock()).map_err(|e| format!("could not read stdin: {e}"))?
    } else {
        let file = std::fs::File::open(&input)
            .map_err(|e| format!("could not open input {}: {e}", input))?;
        read_bounded(file).map_err(|e| format!("could not read input {}: {e}", input))?
    };
    let spec: DeviceSpec = serde_json::from_slice(&source)
        .map_err(|e| format!("input is not a valid DeviceSpec JSON document: {e}"))?;
    for warning in firmware_warnings(&spec) {
        eprintln!("warning: {}: {}", warning.path, warning.message);
    }
    let artifact = compile(&spec).map_err(|e| e.to_string())?;

    match output.as_deref() {
        None | Some("-") => io::stdout()
            .lock()
            .write_all(&artifact)
            .map_err(|e| format!("could not write artifact to stdout: {e}")),
        Some(path) => std::fs::write(path, artifact)
            .map_err(|e| format!("could not write artifact {}: {e}", path)),
    }
}

fn read_bounded(mut reader: impl Read) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader
        .by_ref()
        .take(MAX_ARTIFACT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_ARTIFACT_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("input exceeds the {} byte limit", MAX_ARTIFACT_BYTES),
        ));
    }
    Ok(bytes)
}
