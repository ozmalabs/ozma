use claude_bench_acquire_ownership::{
    classify_json, plan_from_json_bytes, plan_from_request_json_bytes, PlanParams,
    CLASSIFICATION_SCHEMA,
};
use serde_json::json;
use std::fs;
use std::io::{self, Read, Write};
use std::process::ExitCode;

const USAGE: &str = "\
ownership: offline ownership classification and memory-budget planner

Usage:
  ownership classify [--graph <path>]
      Validate and classify a session value graph (stdin when --graph is omitted).
  ownership validate [--graph <path>]
      Validate a graph and print its summary.
  ownership plan --request <path>
      Plan representations from a combined plan_request/1 JSON document.
  ownership plan --graph <path> --measurements <path> --sessions <n> \\
      (--budget-bytes <bytes> | --budget-mib <mib>) \\
      [--pss-budget-bytes <bytes> | --pss-budget-mib <mib>]
      Plan representations for measured per-node costs and a hard byte budget.
  ownership --help
";

enum CliError {
    Usage(String),
    Rejected(claude_bench_acquire_ownership::OwnershipError),
    Io(String),
}

fn read_input(path: Option<&str>) -> Result<Vec<u8>, CliError> {
    match path {
        Some(path) if path != "-" => {
            fs::read(path).map_err(|error| CliError::Io(format!("failed to read {path}: {error}")))
        }
        Some(_) | None => {
            let mut buffer = Vec::new();
            io::stdin()
                .read_to_end(&mut buffer)
                .map_err(|error| CliError::Io(format!("failed to read stdin: {error}")))?;
            Ok(buffer)
        }
    }
}

fn parse_u64(value: &str, flag: &str) -> Result<u64, CliError> {
    value
        .parse::<u64>()
        .map_err(|_| CliError::Usage(format!("{flag} expects a nonnegative integer, got {value}")))
}

fn parse_mib(value: &str, flag: &str) -> Result<u64, CliError> {
    let mib = parse_u64(value, flag)?;
    mib.checked_mul(1024 * 1024)
        .ok_or_else(|| CliError::Usage(format!("{flag} overflows bytes")))
}

fn take_value(args: &mut impl Iterator<Item = String>, flag: &str) -> Result<String, CliError> {
    args.next()
        .ok_or_else(|| CliError::Usage(format!("missing value for {flag}")))
}

fn write_json<T: serde::Serialize>(value: &T) -> Result<(), CliError> {
    let text = serde_json::to_string_pretty(value)
        .map_err(|error| CliError::Io(format!("failed to serialize output: {error}")))?;
    let mut stdout = io::stdout().lock();
    stdout
        .write_all(text.as_bytes())
        .and_then(|()| stdout.write_all(b"\n"))
        .map_err(|error| CliError::Io(format!("failed to write stdout: {error}")))
}

fn run(mut args: impl Iterator<Item = String>) -> Result<(), CliError> {
    let Some(command) = args.next() else {
        return Err(CliError::Usage("missing command".to_string()));
    };
    match command.as_str() {
        "--help" | "-h" | "help" => {
            print!("{USAGE}");
            Ok(())
        }
        "classify" => {
            let mut graph_path: Option<String> = None;
            while let Some(flag) = args.next() {
                match flag.as_str() {
                    "--graph" => graph_path = Some(take_value(&mut args, "--graph")?),
                    other => return Err(CliError::Usage(format!("unexpected argument: {other}"))),
                }
            }
            let bytes = read_input(graph_path.as_deref())?;
            let report = classify_json(&bytes).map_err(CliError::Rejected)?;
            write_json(&report)
        }
        "validate" => {
            let mut graph_path: Option<String> = None;
            while let Some(flag) = args.next() {
                match flag.as_str() {
                    "--graph" => graph_path = Some(take_value(&mut args, "--graph")?),
                    other => return Err(CliError::Usage(format!("unexpected argument: {other}"))),
                }
            }
            let bytes = read_input(graph_path.as_deref())?;
            let report = classify_json(&bytes).map_err(CliError::Rejected)?;
            write_json(&json!({
                "ok": true,
                "schema": CLASSIFICATION_SCHEMA,
                "graph_sha256": report.graph_sha256,
                "session": report.session,
                "summary": report.summary,
            }))
        }
        "plan" => run_plan(args),
        other => Err(CliError::Usage(format!("unknown command: {other}"))),
    }
}

fn run_plan(mut args: impl Iterator<Item = String>) -> Result<(), CliError> {
    let mut request_path: Option<String> = None;
    let mut graph_path: Option<String> = None;
    let mut measurements_path: Option<String> = None;
    let mut sessions: Option<u64> = None;
    let mut budget_bytes: Option<u64> = None;
    let mut budget_mib: Option<u64> = None;
    let mut pss_budget_bytes: Option<u64> = None;
    let mut pss_budget_mib: Option<u64> = None;

    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--request" => request_path = Some(take_value(&mut args, "--request")?),
            "--graph" => graph_path = Some(take_value(&mut args, "--graph")?),
            "--measurements" => measurements_path = Some(take_value(&mut args, "--measurements")?),
            "--sessions" => {
                let value = take_value(&mut args, "--sessions")?;
                sessions = Some(parse_u64(&value, "--sessions")?);
            }
            "--budget-bytes" => {
                let value = take_value(&mut args, "--budget-bytes")?;
                budget_bytes = Some(parse_u64(&value, "--budget-bytes")?);
            }
            "--budget-mib" => {
                let value = take_value(&mut args, "--budget-mib")?;
                budget_mib = Some(parse_mib(&value, "--budget-mib")?);
            }
            "--pss-budget-bytes" => {
                let value = take_value(&mut args, "--pss-budget-bytes")?;
                pss_budget_bytes = Some(parse_u64(&value, "--pss-budget-bytes")?);
            }
            "--pss-budget-mib" => {
                let value = take_value(&mut args, "--pss-budget-mib")?;
                pss_budget_mib = Some(parse_mib(&value, "--pss-budget-mib")?);
            }
            other => return Err(CliError::Usage(format!("unexpected argument: {other}"))),
        }
    }

    if let Some(request_path) = request_path {
        if graph_path.is_some()
            || measurements_path.is_some()
            || sessions.is_some()
            || budget_bytes.is_some()
            || budget_mib.is_some()
            || pss_budget_bytes.is_some()
            || pss_budget_mib.is_some()
        {
            return Err(CliError::Usage(
                "--request cannot be combined with graph/measurement/budget flags".to_string(),
            ));
        }
        let bytes = fs::read(&request_path)
            .map_err(|error| CliError::Io(format!("failed to read {request_path}: {error}")))?;
        let report = plan_from_request_json_bytes(&bytes).map_err(CliError::Rejected)?;
        return write_json(&report);
    }

    let graph_path =
        graph_path.ok_or_else(|| CliError::Usage("plan requires --graph".to_string()))?;
    let measurements_path = measurements_path
        .ok_or_else(|| CliError::Usage("plan requires --measurements".to_string()))?;
    let sessions =
        sessions.ok_or_else(|| CliError::Usage("plan requires --sessions".to_string()))?;
    if sessions == 0 {
        return Err(CliError::Usage("--sessions must be at least 1".to_string()));
    }
    let budget_bytes = match (budget_bytes, budget_mib) {
        (Some(bytes), None) => bytes,
        (None, Some(mib)) => mib,
        (Some(_), Some(_)) => {
            return Err(CliError::Usage(
                "use only one of --budget-bytes or --budget-mib".to_string(),
            ))
        }
        (None, None) => {
            return Err(CliError::Usage(
                "plan requires --budget-bytes or --budget-mib".to_string(),
            ))
        }
    };
    let pss_budget_bytes = match (pss_budget_bytes, pss_budget_mib) {
        (Some(bytes), None) => Some(bytes),
        (None, Some(mib)) => Some(mib),
        (Some(_), Some(_)) => {
            return Err(CliError::Usage(
                "use only one of --pss-budget-bytes or --pss-budget-mib".to_string(),
            ))
        }
        (None, None) => None,
    };

    let graph_bytes = fs::read(&graph_path)
        .map_err(|error| CliError::Io(format!("failed to read {graph_path}: {error}")))?;
    let measurement_bytes = fs::read(&measurements_path)
        .map_err(|error| CliError::Io(format!("failed to read {measurements_path}: {error}")))?;
    let report = plan_from_json_bytes(
        &graph_bytes,
        &measurement_bytes,
        PlanParams {
            sessions,
            budget_bytes,
            pss_budget_bytes,
        },
    )
    .map_err(CliError::Rejected)?;
    write_json(&report)
}

fn main() -> ExitCode {
    match run(std::env::args().skip(1)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(CliError::Usage(message)) => {
            eprintln!("ownership: {message}");
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
        Err(CliError::Io(message)) => {
            eprintln!("ownership: {message}");
            ExitCode::from(2)
        }
        Err(CliError::Rejected(error)) => {
            let payload = json!({ "ok": false, "error": error });
            match serde_json::to_string(&payload) {
                Ok(text) => eprintln!("{text}"),
                Err(_) => eprintln!("ownership: [{}] {}", error.code, error.message),
            }
            ExitCode::from(1)
        }
    }
}
