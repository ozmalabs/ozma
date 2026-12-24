//! Protocol entry point for the Rust-owned constrained recognizer.
//!
//! Reads a JSON tree-sitter input payload from stdin (produced by the Python
//! I/O adapter) and writes either generated output as JSON or a fail-closed
//! refusal to stderr with exit code 2.

use std::io::{self, Read, Write};
use std::process::ExitCode;

use claude_bench_kernel::generator::{self, Generated, Input, Refusal};

fn read_input() -> Result<Input, Refusal> {
    let mut raw = String::new();
    io::stdin()
        .read_to_string(&mut raw)
        .map_err(|error| Refusal(format!("cannot read input: {error}")))?;
    serde_json::from_str(&raw).map_err(|error| Refusal(format!("invalid input JSON: {error}")))
}

fn run(mode: &str) -> Result<String, Refusal> {
    let input = read_input()?;
    match mode {
        "generate" => {
            let output: Generated = generator::generate(&input)?;
            serde_json::to_string(&output)
                .map_err(|error| Refusal(format!("cannot serialize output: {error}")))
        }
        "shapes" => generator::shapes(&input),
        other => Err(Refusal(format!("unknown mode: {other}"))),
    }
}

fn main() -> ExitCode {
    let mode = std::env::args().nth(1).unwrap_or_default();
    match run(&mode) {
        Ok(output) => {
            let mut stdout = io::stdout().lock();
            if mode == "generate" {
                let _ = writeln!(stdout, "{output}");
            } else {
                let _ = write!(stdout, "{output}");
            }
            ExitCode::SUCCESS
        }
        Err(refusal) => {
            let _ = writeln!(io::stderr(), "{refusal}");
            ExitCode::from(2)
        }
    }
}
