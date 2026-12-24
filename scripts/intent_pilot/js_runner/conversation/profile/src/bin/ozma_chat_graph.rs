use std::io::{self, Read, Write};
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut input = Vec::new();
    if let Err(error) = io::stdin().read_to_end(&mut input) {
        eprintln!("failed to read extraction facts from stdin: {error}");
        return ExitCode::from(1);
    }
    match ozma_chat_profile::build_graph_from_facts(&input) {
        Ok(graph) => {
            let mut stdout = io::stdout().lock();
            if let Err(error) = stdout.write_all(graph.as_bytes()) {
                eprintln!("failed to write graph record: {error}");
                return ExitCode::from(1);
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("failed to build graph record: {error}");
            ExitCode::from(1)
        }
    }
}
