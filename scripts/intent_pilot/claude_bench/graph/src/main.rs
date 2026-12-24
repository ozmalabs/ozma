use std::io::{self, Read, Write};
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut input = Vec::new();
    if let Err(error) = io::stdin().read_to_end(&mut input) {
        eprintln!("failed to read census input from stdin: {error}");
        return ExitCode::from(1);
    }
    match claude_bench_graph::build_report_from_slice(&input) {
        Ok(report) => match serde_json::to_string_pretty(&report) {
            Ok(text) => {
                let mut stdout = io::stdout().lock();
                if let Err(error) = stdout.write_all(text.as_bytes()) {
                    eprintln!("failed to write census report: {error}");
                    return ExitCode::from(1);
                }
                if let Err(error) = stdout.write_all(b"\n") {
                    eprintln!("failed to write census report: {error}");
                    return ExitCode::from(1);
                }
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("failed to serialize census report: {error}");
                ExitCode::from(1)
            }
        },
        Err(error) => {
            eprintln!("census computation failed: {error}");
            ExitCode::from(1)
        }
    }
}
