use std::env;
use std::io::{self, Write};
use std::path::Path;
use std::process::ExitCode;

use ozma_j13_compare::analyze_directory;

fn usage() -> &'static str {
    "usage: cargo run --offline --release -- RESULTS_DIR\n\
\n\
Offline J13 context comparison. RESULTS_DIR must contain A1/, B1/, B2/ and\n\
A2/, each with report.json (J12 confirmation shape) and context.json\n\
(schema 1 ordered request observations). All six unordered pairs, including\n\
the two within-policy pairs, are compared descriptively. Emits sanitized\n\
JSON to stdout; makes no causal claim. Exit status:\n\
0 = all four arms have valid, complete evidence (divergences may still exist);\n\
1 = missing, malformed or incomplete evidence (sanitized JSON still emitted);\n\
2 = usage or output error."
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        eprintln!("{}", usage());
        return ExitCode::from(2);
    }
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        println!("{}", usage());
        return ExitCode::SUCCESS;
    }
    if args.len() != 1 || args[0].starts_with('-') {
        eprintln!("{}", usage());
        return ExitCode::from(2);
    }
    let document = analyze_directory(Path::new(&args[0]));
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
    if document
        .get("evidence_valid")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
    {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}
