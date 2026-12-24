use restore_session::{
    atomic_write, encode_snapshot, parse_epoch_arg, read_plain_state, read_snapshot,
    restore_transform, Session, SNAPSHOT_FORMAT, SNAPSHOT_VERSION,
};
use serde_json::{json, Value};
use std::fs::OpenOptions;
use std::io::{self, BufRead, Write};
use std::path::Path;
use std::process::ExitCode;

fn usage() -> &'static str {
    "restore-session - semantically safe session checkpoint/restore\n\n\
USAGE:\n\
  restore-session serve [--snapshot FILE] [--epoch N] [--log FILE]\n\
  restore-session restore --snapshot FILE [--epoch N] [--out STATE_FILE]\n\
  restore-session checkpoint --state STATE_FILE --snapshot FILE\n\
  restore-session version\n\
  restore-session help\n\n\
With no subcommand, `serve` is used. `serve` reads one JSON request per stdin\n\
line and writes one compact JSON response per line.\n"
}

fn parse_options(args: &[String]) -> Result<Vec<(String, String)>, String> {
    let mut options = Vec::new();
    let mut index = 0;
    while index < args.len() {
        let key = &args[index];
        if !key.starts_with("--") {
            return Err(format!("unexpected argument: {key}"));
        }
        let value = args
            .get(index + 1)
            .ok_or_else(|| format!("missing value for {key}"))?;
        options.push((key.clone(), value.clone()));
        index += 2;
    }
    Ok(options)
}

fn option(options: &[(String, String)], key: &str) -> Option<String> {
    options
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.clone())
}

fn audit_line(log: &mut Option<std::fs::File>, seq: u64, response: &Value) {
    let Some(file) = log.as_mut() else {
        return;
    };
    let entry = json!({
        "seq": seq,
        "op": response.get("op").cloned().unwrap_or(Value::Null),
        "ok": response.get("ok").and_then(Value::as_bool).unwrap_or(false),
        "error": response.get("error").cloned().unwrap_or(Value::Null),
    });
    if writeln!(file, "{entry}").is_ok() {
        let _ = file.flush();
    }
}

fn serve(args: &[String]) -> ExitCode {
    let options = match parse_options(args) {
        Ok(options) => options,
        Err(_) => {
            eprintln!("invalid arguments");
            return ExitCode::from(2);
        }
    };
    let snapshot_path = option(&options, "--snapshot").or_else(|| option(&options, "--load"));
    let epoch = match option(&options, "--epoch") {
        Some(raw) => match parse_epoch_arg(&raw) {
            Ok(epoch) => Some(epoch),
            Err(code) => {
                println!(
                    "{}",
                    json!({"ok": false, "op": "startup", "accepted": false, "error": code})
                );
                return ExitCode::from(2);
            }
        },
        None => None,
    };
    let log_path = option(&options, "--log");
    let mut session = Session::new();

    if let Some(path) = snapshot_path {
        let outcome =
            read_snapshot(Path::new(&path)).and_then(|snap| restore_transform(snap, epoch));
        match outcome {
            Ok(outcome) => {
                session = Session::from_state(outcome.state);
                eprintln!("{}", outcome.report);
            }
            Err(code) => {
                eprintln!(
                    "{}",
                    json!({"ok": false, "op": "startup", "accepted": false, "error": code})
                );
                return ExitCode::from(2);
            }
        }
    }

    let mut log = match log_path {
        Some(path) => match OpenOptions::new().create(true).append(true).open(&path) {
            Ok(file) => Some(file),
            Err(_) => {
                eprintln!("cannot open log file");
                return ExitCode::from(2);
            }
        },
        None => None,
    };

    let stdin = io::stdin();
    let mut stdout = io::stdout();
    let mut seq: u64 = 0;
    for line in stdin.lock().lines() {
        let Ok(line) = line else {
            break;
        };
        if line.trim().is_empty() {
            continue;
        }
        seq += 1;
        let response = match session.handle_line(&line) {
            Some(response) => response,
            None => continue,
        };
        if writeln!(stdout, "{response}").is_err() || stdout.flush().is_err() {
            break;
        }
        audit_line(&mut log, seq, &response);
    }
    ExitCode::SUCCESS
}

fn restore_cmd(args: &[String]) -> ExitCode {
    let options = match parse_options(args) {
        Ok(options) => options,
        Err(_) => {
            println!(
                "{}",
                json!({"ok": false, "op": "restore", "accepted": false, "error": "invalid_arguments"})
            );
            return ExitCode::from(2);
        }
    };
    let Some(snapshot_path) = option(&options, "--snapshot") else {
        println!(
            "{}",
            json!({"ok": false, "op": "restore", "accepted": false, "error": "invalid_arguments"})
        );
        return ExitCode::from(2);
    };
    let epoch = match option(&options, "--epoch") {
        Some(raw) => match parse_epoch_arg(&raw) {
            Ok(epoch) => Some(epoch),
            Err(code) => {
                println!(
                    "{}",
                    json!({"ok": false, "op": "restore", "accepted": false, "error": code})
                );
                return ExitCode::from(2);
            }
        },
        None => None,
    };
    let out_path = option(&options, "--out");
    let outcome = read_snapshot(Path::new(&snapshot_path))
        .and_then(|snapshot| restore_transform(snapshot, epoch));
    match outcome {
        Ok(outcome) => {
            let mut report = outcome.report;
            if let Some(out) = out_path {
                if restore_session::write_plain_state(Path::new(&out), &outcome.state).is_err() {
                    println!(
                        "{}",
                        json!({"ok": false, "op": "restore", "accepted": false, "error": "io_error"})
                    );
                    return ExitCode::from(2);
                }
                report["out"] = Value::String(out);
            }
            println!("{report}");
            ExitCode::SUCCESS
        }
        Err(code) => {
            println!(
                "{}",
                json!({"ok": false, "op": "restore", "accepted": false, "error": code})
            );
            ExitCode::from(2)
        }
    }
}

fn checkpoint_cmd(args: &[String]) -> ExitCode {
    let options = match parse_options(args) {
        Ok(options) => options,
        Err(_) => {
            println!(
                "{}",
                json!({"ok": false, "op": "checkpoint", "error": "invalid_arguments"})
            );
            return ExitCode::from(2);
        }
    };
    let (Some(state_path), Some(snapshot_path)) =
        (option(&options, "--state"), option(&options, "--snapshot"))
    else {
        println!(
            "{}",
            json!({"ok": false, "op": "checkpoint", "error": "invalid_arguments"})
        );
        return ExitCode::from(2);
    };
    let mut state = match read_plain_state(Path::new(&state_path)) {
        Ok(state) => state,
        Err(code) => {
            println!(
                "{}",
                json!({"ok": false, "op": "checkpoint", "error": code})
            );
            return ExitCode::from(2);
        }
    };
    state.generation = state.generation.saturating_add(1);
    let (bytes, sha) = encode_snapshot(&state);
    match atomic_write(Path::new(&snapshot_path), &bytes) {
        Ok(()) => {
            println!(
                "{}",
                json!({
                    "ok": true,
                    "op": "checkpoint",
                    "path": snapshot_path,
                    "generation": state.generation,
                    "sha256": sha,
                    "version": SNAPSHOT_VERSION,
                    "bytes": bytes.len(),
                })
            );
            ExitCode::SUCCESS
        }
        Err(_) => {
            println!(
                "{}",
                json!({"ok": false, "op": "checkpoint", "error": "io_error"})
            );
            ExitCode::from(2)
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None | Some("serve") => serve(if args.is_empty() { &[] } else { &args[1..] }),
        Some("restore") => restore_cmd(&args[1..]),
        Some("checkpoint") => checkpoint_cmd(&args[1..]),
        Some("version") | Some("--version") => {
            println!(
                "{}",
                json!({
                    "name": "restore-session",
                    "version": env!("CARGO_PKG_VERSION"),
                    "schema_version": SNAPSHOT_VERSION,
                    "snapshot_format": SNAPSHOT_FORMAT,
                })
            );
            ExitCode::SUCCESS
        }
        Some("help") | Some("--help") | Some("-h") => {
            print!("{}", usage());
            ExitCode::SUCCESS
        }
        Some(other) => {
            eprintln!("unknown subcommand: {other}\n{}", usage());
            ExitCode::from(2)
        }
    }
}
