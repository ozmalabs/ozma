use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::process::ExitCode;

use ozma_j12_timeline::{
    analyze_value, build_document, rejected_report, sanitize_text, AnalyzedReport,
};

fn usage() -> &'static str {
    "usage: cargo run --offline --release -- BASE.json [MORE.json ...]\n\
\n\
Offline independent validation and comparison of matched J12 650-turn\n\
sustained reports in the ../sustained/results/sustained_default.json shape.\n\
Emits sanitized JSON to stdout. No policy wins are claimed. Exit status:\n\
0 = all reports independently validated, complete and matched;\n\
1 = invalid, mismatched or incomplete evidence (JSON still emitted);\n\
2 = usage, read or JSON-parse error (JSON still emitted for parse errors)."
}

fn safe_label(path: &str) -> String {
    let base = Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("report.json");
    let sanitized = sanitize_text(base);
    let lower = sanitized.to_lowercase();
    let forbidden = [
        "/tmp/",
        "/home/",
        "/applications/",
        "bearer ",
        "home=",
        "token=",
        "key=",
        "secret=",
        "password=",
    ];
    if sanitized.is_empty()
        || sanitized == "<path>"
        || sanitized.contains('/')
        || forbidden.iter().any(|pattern| lower.contains(pattern))
    {
        "report.json".to_string()
    } else {
        sanitized
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        eprintln!("{}", usage());
        return ExitCode::from(2);
    }
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("{}", usage());
        return ExitCode::SUCCESS;
    }
    if let Some(option) = args.iter().find(|arg| arg.starts_with("--")) {
        eprintln!("unknown option: {option}\n{}", usage());
        return ExitCode::from(2);
    }

    let mut used_labels: BTreeMap<String, usize> = BTreeMap::new();
    let mut reports: Vec<AnalyzedReport> = Vec::new();
    let mut io_or_parse_error = false;
    for path in &args {
        let mut label = safe_label(path);
        let count = used_labels.entry(label.clone()).or_insert(0);
        *count += 1;
        if *count > 1 {
            label = format!("{label}#{count}");
        }
        match fs::read_to_string(path) {
            Err(_) => {
                io_or_parse_error = true;
                reports.push(rejected_report(&label, "input: unable to read file"));
            }
            Ok(text) => match serde_json::from_str::<serde_json::Value>(&text) {
                Ok(value) => reports.push(analyze_value(&label, &value)),
                Err(_) => {
                    io_or_parse_error = true;
                    reports.push(rejected_report(&label, "report: invalid JSON"));
                }
            },
        }
    }

    let document = build_document(&reports);
    let text = match serde_json::to_string_pretty(&document) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("failed to serialize output: {error}");
            return ExitCode::from(2);
        }
    };
    let mut stdout = io::stdout().lock();
    if stdout.write_all(text.as_bytes()).is_err() || stdout.write_all(b"\n").is_err() {
        eprintln!("failed to write output to stdout");
        return ExitCode::from(2);
    }

    if io_or_parse_error {
        return ExitCode::from(2);
    }
    let status = document
        .get("status")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("invalid");
    if status == "valid" {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}
