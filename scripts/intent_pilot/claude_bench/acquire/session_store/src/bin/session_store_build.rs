use std::fs;
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use session_store::{checkpoint_path, Store};

fn usage() {
    eprintln!("usage: session-store-build <input.jsonl> <output.transcript>");
    eprintln!("Each nonblank JSONL line is a JSON string or an object with a string \"text\" field; optional \"role\" is ignored.");
}

fn parse_line(line: &str) -> Result<String, String> {
    let value: serde_json::Value =
        serde_json::from_str(line).map_err(|error| format!("invalid JSON: {error}"))?;
    match value {
        serde_json::Value::String(text) => Ok(text),
        serde_json::Value::Object(map) => match map.get("text") {
            Some(serde_json::Value::String(text)) => Ok(text.clone()),
            Some(_) => Err("object field \"text\" must be a string".into()),
            None => Err("object line is missing string field \"text\"".into()),
        },
        _ => Err("line must be a JSON string or an object with \"text\"".into()),
    }
}

fn remove_outputs(output: &Path) {
    let _ = fs::remove_file(output);
    let _ = fs::remove_file(checkpoint_path(output));
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() == 1 && (args[0] == "--help" || args[0] == "-h") {
        println!("session-store-build: deterministic session transcript builder");
        usage();
        return ExitCode::SUCCESS;
    }
    if args.len() != 2 {
        usage();
        return ExitCode::from(2);
    }
    let input = PathBuf::from(&args[0]);
    let output = PathBuf::from(&args[1]);

    let file = match fs::File::open(&input) {
        Ok(file) => file,
        Err(error) => {
            eprintln!(
                "session-store-build: open input {}: {error}",
                input.display()
            );
            return ExitCode::from(1);
        }
    };

    remove_outputs(&output);
    let mut store = match Store::open(&output) {
        Ok(store) => store,
        Err(error) => {
            eprintln!(
                "session-store-build: open output {}: {error}",
                output.display()
            );
            return ExitCode::from(1);
        }
    };

    let reader = BufReader::new(file);
    for (line_number, line) in reader.lines().enumerate() {
        let line = match line {
            Ok(line) => line,
            Err(error) => {
                eprintln!("session-store-build: read input: {error}");
                drop(store);
                remove_outputs(&output);
                return ExitCode::from(1);
            }
        };
        if line.trim().is_empty() {
            continue;
        }
        let text = match parse_line(&line) {
            Ok(text) => text,
            Err(message) => {
                eprintln!(
                    "session-store-build: {}:{}: {message}",
                    input.display(),
                    line_number + 1
                );
                drop(store);
                remove_outputs(&output);
                return ExitCode::from(1);
            }
        };
        if let Err(error) = store.append(&text) {
            eprintln!(
                "session-store-build: {}:{}: append: {error}",
                input.display(),
                line_number + 1
            );
            drop(store);
            remove_outputs(&output);
            return ExitCode::from(1);
        }
    }

    let stats = store.stats();
    let summary = serde_json::json!({
        "path": output.display().to_string(),
        "bytes": stats.bytes,
        "records": stats.records,
        "generation": stats.generation,
        "integrity": stats.integrity.as_str(),
        "sha256": store.committed_sha256_hex(),
    });
    store.close();
    let stdout = io::stdout();
    use std::io::Write as _;
    let mut lock = stdout.lock();
    if let Err(error) = writeln!(lock, "{summary}") {
        eprintln!("session-store-build: write stdout: {error}");
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}
