// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Export locally committed Device IR catalog audit events to JSONL.

use std::{env, path::PathBuf, process::ExitCode};

fn main() -> ExitCode {
    match run() {
        Ok(sequence) => {
            println!("exported through audit sequence {sequence}");
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("ozma-device-ir-audit-export: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<u64, String> {
    let mut args = env::args().skip(1);
    let mut catalog = None;
    let mut cursor = None;
    let mut output = None;
    let mut limit = 100usize;
    while let Some(flag) = args.next() {
        let value = args
            .next()
            .ok_or_else(|| format!("missing value for {flag}"))?;
        match flag.as_str() {
            "--catalog-dir" => catalog = Some(PathBuf::from(value)),
            "--cursor" => cursor = Some(PathBuf::from(value)),
            "--output" => output = Some(PathBuf::from(value)),
            "--limit" => {
                limit = value
                    .parse()
                    .map_err(|_| "--limit must be an integer in 1..=1000".to_owned())?
            }
            _ => return Err(format!("unknown option {flag}")),
        }
    }
    let catalog = catalog.ok_or_else(usage)?;
    let cursor = cursor.ok_or_else(usage)?;
    let output = output.ok_or_else(usage)?;
    let store = ozma_node::device_ir_catalog::DeviceIrReleaseCatalog::open_read_only(catalog)
        .map_err(|error| error.to_string())?;
    ozma_node::device_ir_catalog::export_audit_once(&store, &cursor, &output, limit)
        .map_err(|error| error.to_string())
}

fn usage() -> String {
    "usage: ozma-device-ir-audit-export --catalog-dir PATH --cursor PATH --output PATH [--limit 1..=1000]".into()
}
