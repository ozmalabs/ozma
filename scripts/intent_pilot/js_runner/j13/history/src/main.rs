use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use ozma_j13_history::{analyze_reports_named, standard_report_keys, standard_report_paths};
use serde_json::Value;

const DEFAULT_J12_ROOT: &str = "../../j12";

fn usage() -> &'static str {
    "usage: ozma-j13-history [--j12-root <dir>] [--output <path>]\n\
\n\
Step 1 length-only analyzer of six archived J12 final reports:\n\
sustained/{default,optimize_for_size}, long_static_hgp50_mss8,\n\
long_governor_adaptive, and confirmation_{default,hgp50_mss8}.\n\
Reads only those six report files; writes a sanitized JSON analysis to stdout\n\
(or --output). Exit status: 0 = analyzed, 1 = rejected, 2 = usage/I/O error."
}

fn rejected_input(message: &str) -> Value {
    serde_json::json!({
        "schema": "ozma.j13.history.step1.v1",
        "mode": "step1_length_only_drop_reconstruction",
        "valid": false,
        "status": "rejected",
        "validation_errors": [message],
    })
}

fn print_report(report: &Value, output: Option<&str>) -> bool {
    let text = match serde_json::to_string_pretty(report) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("failed to serialize history analysis: {error}");
            return false;
        }
    };
    if let Some(path) = output {
        if fs::write(path, format!("{text}\n")).is_err() {
            eprintln!("failed to write history analysis output");
            return false;
        }
    } else {
        let mut stdout = io::stdout().lock();
        if stdout.write_all(text.as_bytes()).is_err() || stdout.write_all(b"\n").is_err() {
            eprintln!("failed to write history analysis to stdout");
            return false;
        }
    }
    true
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("{}", usage());
        return ExitCode::SUCCESS;
    }
    let mut j12_root = DEFAULT_J12_ROOT.to_string();
    let mut output: Option<String> = None;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--j12-root" {
            index += 1;
            if index >= args.len() {
                eprintln!("missing value for --j12-root");
                return ExitCode::from(2);
            }
            j12_root = args[index].clone();
        } else if arg == "--output" || arg == "-o" {
            index += 1;
            if index >= args.len() {
                eprintln!("missing value for --output");
                return ExitCode::from(2);
            }
            output = Some(args[index].clone());
        } else {
            eprintln!("unknown argument: {arg}");
            return ExitCode::from(2);
        }
        index += 1;
    }

    let keys = standard_report_keys();
    let paths: Vec<PathBuf> = standard_report_paths(Path::new(&j12_root));
    let mut named_inputs: Vec<(String, String)> = Vec::new();
    for (key, path) in keys.iter().zip(paths.iter()) {
        match fs::read_to_string(path) {
            Ok(text) => named_inputs.push(((*key).to_string(), text)),
            Err(_) => {
                let report = rejected_input("input_read_failed");
                print_report(&report, output.as_deref());
                return ExitCode::from(2);
            }
        }
    }
    let report = analyze_reports_named(&named_inputs);
    let valid = report
        .get("valid")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !print_report(&report, output.as_deref()) {
        return ExitCode::from(2);
    }
    if valid {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}
