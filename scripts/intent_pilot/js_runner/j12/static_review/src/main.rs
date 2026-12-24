use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use ozma_j12_static_review::validate_reports_named;
use serde_json::Value;

const DEFAULT_RESULTS_DIR: &str = "../policy/alternate/results";
const STANDARD_FILES: [&str; 4] = [
    "alternate_pair1_default.json",
    "alternate_pair1_selected.json",
    "alternate_pair2_default.json",
    "alternate_pair2_selected.json",
];

fn usage() -> &'static str {
    "usage: ozma-j12-static-review [--results-dir <dir> | <four report paths>] [--output <path>]\n\
\n\
Offline independent review of the existing alternate follow-up reports\n\
alternate_pair{1,2}_{default,selected}.json. With no path arguments it reads\n\
the four standard files from ../policy/alternate/results. With --results-dir\n\
DIR it reads the four standard filenames from DIR. Otherwise pass the four\n\
report file paths (identified by pair_id and role, order-independent).\n\
Writes a sanitized JSON review to stdout (or --output). Exit status: 0 = pass,\n\
1 = fail/rejected/incomplete, 2 = usage or I/O error."
}

fn rejected_input(message: &str) -> Value {
    serde_json::json!({
        "schema": "ozma.j12.static_review.v1",
        "mode": "static_review",
        "valid": false,
        "data_complete": false,
        "validation_errors": [message],
        "unavailable_evidence": [],
        "observed_absence": [],
        "decision": {
            "status": "rejected",
            "passed": false,
            "exploratory": true,
            "confirmed": false,
            "reasons": [message]
        }
    })
}

fn print_report(report: &Value, output: Option<&str>) -> bool {
    let text = match serde_json::to_string_pretty(report) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("failed to serialize static review: {error}");
            return false;
        }
    };
    if let Some(path) = output {
        if fs::write(path, format!("{text}\n")).is_err() {
            eprintln!("failed to write static review output");
            return false;
        }
    } else {
        let mut stdout = io::stdout().lock();
        if stdout.write_all(text.as_bytes()).is_err() || stdout.write_all(b"\n").is_err() {
            eprintln!("failed to write static review to stdout");
            return false;
        }
    }
    true
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        return run_review(DEFAULT_RESULTS_DIR.to_string(), None, None);
    }
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("{}", usage());
        return ExitCode::SUCCESS;
    }
    let mut positional: Vec<String> = Vec::new();
    let mut results_dir: Option<String> = None;
    let mut output: Option<String> = None;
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
        } else if arg == "--results-dir" {
            index += 1;
            if index >= args.len() {
                eprintln!("missing value for --results-dir");
                return ExitCode::from(2);
            }
            results_dir = Some(args[index].clone());
        } else if arg.starts_with('-') {
            eprintln!("unknown option: {arg}");
            return ExitCode::from(2);
        } else {
            positional.push(arg.clone());
        }
        index += 1;
    }
    if results_dir.is_some() && !positional.is_empty() {
        eprintln!("use either --results-dir or four report paths, not both");
        return ExitCode::from(2);
    }
    if results_dir.is_none() && !positional.is_empty() && positional.len() != 4 {
        eprintln!("expected exactly four report paths");
        return ExitCode::from(2);
    }
    if let Some(dir) = results_dir {
        run_review(dir, None, output)
    } else if positional.is_empty() {
        run_review(DEFAULT_RESULTS_DIR.to_string(), None, output)
    } else if positional.len() == 4 {
        run_review(String::new(), Some(positional), output)
    } else {
        eprintln!("{}", usage());
        ExitCode::from(2)
    }
}

fn run_review(
    results_dir: String,
    explicit_paths: Option<Vec<String>>,
    output: Option<String>,
) -> ExitCode {
    let paths: Vec<PathBuf> = match explicit_paths {
        Some(paths) => paths.into_iter().map(PathBuf::from).collect(),
        None => {
            let base = Path::new(&results_dir);
            STANDARD_FILES.iter().map(|name| base.join(name)).collect()
        }
    };
    let mut named_inputs: Vec<(String, String)> = Vec::new();
    for path in &paths {
        let name = path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("report.json")
            .to_string();
        match fs::read_to_string(path) {
            Ok(text) => named_inputs.push((name, text)),
            Err(_) => {
                let report = rejected_input("input_read_failed");
                print_report(&report, output.as_deref());
                return ExitCode::from(2);
            }
        }
    }
    let report = validate_reports_named(&named_inputs);
    let passed = report
        .get("decision")
        .and_then(|decision| decision.get("passed"))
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
