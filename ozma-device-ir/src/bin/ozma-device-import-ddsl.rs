// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Import a bounded DDSL JSON register map as a partial, non-executable report.
use ozma_device_ir::ddsl_import::{PartialDdslImport, MAX_DDSL_BYTES};
use std::io::{self, Read, Write};
use std::process::ExitCode;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("ozma-device-import-ddsl: {error}");
            ExitCode::FAILURE
        }
    }
}
fn run() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let input = args
        .next()
        .ok_or("Usage: ozma-device-import-ddsl <map.json|-> [-o output]")?;
    let mut output = None;
    while let Some(arg) = args.next() {
        if arg == "-o" || arg == "--output" {
            output = Some(args.next().ok_or("output path required")?);
        } else {
            return Err(format!("unknown argument {arg}"));
        }
    }
    let bytes = if input == "-" {
        read_bounded(io::stdin().lock())
    } else {
        std::fs::read(&input).map_err(|e| e.to_string())?
    };
    if bytes.len() > MAX_DDSL_BYTES {
        return Err(format!("input exceeds {MAX_DDSL_BYTES} bytes"));
    }
    let text = std::str::from_utf8(&bytes).map_err(|e| e.to_string())?;
    let report = PartialDdslImport::parse(text, if input == "-" { "stdin".into() } else { input })
        .map_err(|e| e.to_string())?;
    let json = serde_json::to_vec_pretty(&report).map_err(|e| e.to_string())?;
    match output.as_deref() {
        Some(path) if path != "-" => std::fs::write(path, json).map_err(|e| e.to_string()),
        _ => io::stdout().write_all(&json).map_err(|e| e.to_string()),
    }
}
fn read_bounded(mut reader: impl Read) -> Vec<u8> {
    let mut bytes = Vec::new();
    let _ = reader
        .by_ref()
        .take((MAX_DDSL_BYTES + 1) as u64)
        .read_to_end(&mut bytes);
    bytes
}
