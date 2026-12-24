use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match intent_pilot::run_cli(&args) {
        Ok(snapshots) => match serde_json::to_string(&snapshots) {
            Ok(output) => {
                println!("{output}");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("intent-pilot: failed to encode snapshots: {error}");
                ExitCode::from(1)
            }
        },
        Err(error) => {
            eprintln!("intent-pilot: {error}");
            ExitCode::from(1)
        }
    }
}
