use std::env;
use std::io::{self, Read, Write};
use std::process::ExitCode;

use ozma_j12_hotspots::aggregate_facts;
use serde_json::Value;

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!(
            "usage: ozma-j12-hotspots [--input facts.json] [--output report.json]\n\
             Reads JSON hotspot facts from stdin unless --input is supplied and writes\n\
             a sanitized aggregate report to stdout unless --output is supplied.\n\
             Exit 0 on valid facts, 1 on validation or sanitization failure, 2 on I/O or usage error."
        );
        return ExitCode::SUCCESS;
    }
    let mut input: Option<String> = None;
    let mut output: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--input" || arg == "-i" || arg == "--output" || arg == "-o" {
            i += 1;
            if i >= args.len() {
                eprintln!("missing value for {arg}");
                return ExitCode::from(2);
            }
            if arg == "--input" || arg == "-i" {
                input = Some(args[i].clone());
            } else {
                output = Some(args[i].clone());
            }
        } else {
            eprintln!("unknown argument: {arg}");
            return ExitCode::from(2);
        }
        i += 1;
    }
    let raw = match input {
        Some(path) => match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) => {
                eprintln!("cannot read input facts: {err}");
                return ExitCode::from(2);
            }
        },
        None => {
            let mut text = String::new();
            if let Err(err) = io::stdin().read_to_string(&mut text) {
                eprintln!("cannot read stdin: {err}");
                return ExitCode::from(2);
            }
            text
        }
    };
    let facts: Value = match serde_json::from_str(&raw) {
        Ok(value) => value,
        Err(err) => {
            eprintln!("invalid input JSON: {err}");
            return ExitCode::from(2);
        }
    };
    let report = match aggregate_facts(&facts) {
        Ok(value) => value,
        Err(message) => {
            eprintln!("rejected facts: {message}");
            return ExitCode::from(1);
        }
    };
    let rendered = match serde_json::to_string_pretty(&report) {
        Ok(text) => format!("{text}\n"),
        Err(err) => {
            eprintln!("cannot render report: {err}");
            return ExitCode::from(2);
        }
    };
    match output {
        Some(path) => {
            if let Err(err) = std::fs::write(path, rendered) {
                eprintln!("cannot write output report: {err}");
                return ExitCode::from(2);
            }
        }
        None => {
            if let Err(err) = io::stdout().write_all(rendered.as_bytes()) {
                eprintln!("cannot write stdout: {err}");
                return ExitCode::from(2);
            }
        }
    }
    ExitCode::SUCCESS
}
