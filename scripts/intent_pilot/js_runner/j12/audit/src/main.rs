use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::process::ExitCode;

use ozma_j12_audit::{audit_governor_reports_with_runtime_dir, audit_reports_named};
use serde_json::Value;

fn safe_name(path: &str) -> String {
    let base = Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("report.json");
    let sensitive = [
        "/tmp/",
        "/home/",
        "/applications/",
        "Bearer ",
        "bearer ",
        "HOME=",
    ];
    if base.is_empty() || sensitive.iter().any(|pattern| base.contains(pattern)) {
        "report.json".to_string()
    } else {
        base.to_string()
    }
}

fn rejected_input(message: &str) -> Value {
    serde_json::json!({
        "schema": "ozma.j12.report_audit.v1",
        "valid": false,
        "data_complete": false,
        "decision": {
            "status": "rejected",
            "passed": false,
            "exploratory": true,
            "confirmed": false,
            "reasons": [message]
        },
        "validation_errors": [message],
        "missing_data": []
    })
}

fn usage() -> &'static str {
    "usage: ozma-j12-audit <default.json> <second.json> [--governor-summary <governor_summary.json>] [--output <path>]\n\
\n\
Offline J12 audit of a matched engine24 report pair. Without --governor-summary,\n\
strict control mode expects loader_default + loader_optimize (--optimize-for-size).\n\
With --governor-summary FILE, governor mode expects governor_default.json and\n\
governor_adaptive.json (both report loader_default because the wrapper supplies\n\
the governor) plus the matching governor_summary.json.\n\
Writes a sanitized JSON audit report to stdout (or --output). Exit status:\n\
0 = diagnostic pass, 1 = fail/rejected/incomplete, 2 = usage or I/O error."
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() || args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{}", usage());
        return if args.is_empty() {
            ExitCode::from(2)
        } else {
            ExitCode::SUCCESS
        };
    }
    let mut positional: Vec<String> = Vec::new();
    let mut output: Option<String> = None;
    let mut governor_summary: Option<String> = None;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--output" || arg == "-o" {
            index += 1;
            if index >= args.len() {
                eprintln!("missing value for --output");
                return ExitCode::from(2);
            }
            output = Some(args[index].clone());
        } else if arg == "--governor-summary" {
            index += 1;
            if index >= args.len() {
                eprintln!("missing value for --governor-summary");
                return ExitCode::from(2);
            }
            governor_summary = Some(args[index].clone());
        } else if arg.starts_with('-') {
            eprintln!("unknown option: {arg}");
            return ExitCode::from(2);
        } else {
            positional.push(arg.clone());
        }
        index += 1;
    }
    if positional.len() != 2 {
        eprintln!("{}", usage());
        return ExitCode::from(2);
    }
    let default_path = &positional[0];
    let optimize_path = &positional[1];
    let default_text = match fs::read_to_string(default_path) {
        Ok(text) => text,
        Err(_) => {
            let report = rejected_input("input_read_failed_default");
            print_report(&report, output.as_deref());
            return ExitCode::from(2);
        }
    };
    let optimize_text = match fs::read_to_string(optimize_path) {
        Ok(text) => text,
        Err(_) => {
            let report = rejected_input("input_read_failed_optimize");
            print_report(&report, output.as_deref());
            return ExitCode::from(2);
        }
    };
    let report = if let Some(summary_path) = governor_summary.as_deref() {
        let summary_text = match fs::read_to_string(summary_path) {
            Ok(text) => text,
            Err(_) => {
                let report = rejected_input("input_read_failed_governor_summary");
                print_report(&report, output.as_deref());
                return ExitCode::from(2);
            }
        };
        let runtime_dir = Path::new(summary_path)
            .parent()
            .map(|parent| parent.join("adaptive_runtime"));
        audit_governor_reports_with_runtime_dir(
            &default_text,
            &optimize_text,
            &summary_text,
            &safe_name(default_path),
            &safe_name(optimize_path),
            &safe_name(summary_path),
            runtime_dir.as_deref(),
        )
    } else {
        audit_reports_named(
            &default_text,
            &optimize_text,
            &safe_name(default_path),
            &safe_name(optimize_path),
        )
    };
    let passed = report
        .get("decision")
        .and_then(|d| d.get("passed"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !print_report(&report, output.as_deref()) {
        return ExitCode::from(2);
    }
    if passed {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

fn print_report(report: &Value, output: Option<&str>) -> bool {
    let text = match serde_json::to_string_pretty(report) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("failed to serialize audit report: {error}");
            return false;
        }
    };
    if let Some(path) = output {
        if fs::write(path, format!("{text}\n")).is_err() {
            eprintln!("failed to write audit report output");
            return false;
        }
    } else {
        let mut stdout = io::stdout().lock();
        if stdout.write_all(text.as_bytes()).is_err() || stdout.write_all(b"\n").is_err() {
            eprintln!("failed to write audit report to stdout");
            return false;
        }
    }
    true
}
