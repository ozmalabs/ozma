use std::io::{self, Read, Write};
use std::process::ExitCode;

use pack_place::evaluate_json;

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    if let Some(arg) = args.next() {
        if arg == "--help" || arg == "-h" {
            println!(
                "pack-place: read placement JSON from stdin and emit an advisory decision JSON"
            );
            return ExitCode::SUCCESS;
        }
        eprintln!("pack-place: unexpected argument: {arg}");
        return ExitCode::from(2);
    }
    if args.next().is_some() {
        eprintln!("pack-place: expected at most one argument");
        return ExitCode::from(2);
    }

    let mut input = Vec::new();
    if let Err(error) = io::stdin().read_to_end(&mut input) {
        eprintln!("pack-place: failed to read stdin: {error}");
        return ExitCode::from(1);
    }
    match evaluate_json(&input) {
        Ok(decision) => match serde_json::to_string_pretty(&decision) {
            Ok(text) => {
                let mut stdout = io::stdout().lock();
                if let Err(error) = stdout.write_all(text.as_bytes()) {
                    eprintln!("pack-place: failed to write stdout: {error}");
                    return ExitCode::from(1);
                }
                if let Err(error) = stdout.write_all(b"\n") {
                    eprintln!("pack-place: failed to write stdout: {error}");
                    return ExitCode::from(1);
                }
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("pack-place: failed to serialize decision: {error}");
                ExitCode::from(1)
            }
        },
        Err(error) => {
            eprintln!("pack-place: invalid input: {error}");
            ExitCode::from(2)
        }
    }
}
