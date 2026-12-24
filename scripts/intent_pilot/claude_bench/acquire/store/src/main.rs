use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::process::ExitCode;

use pack_store::Store;

fn usage() {
    eprintln!("usage: pack-store CACHE");
    eprintln!("Read lookup/install JSON objects as JSON lines on stdin; emit one flushed JSON line per request.");
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() == 1 && (args[0] == "--help" || args[0] == "-h") {
        println!("pack-store: persistent checksum packs with a resident JSONL catalog");
        println!("usage: pack-store CACHE");
        return ExitCode::SUCCESS;
    }
    if args.len() != 1 {
        usage();
        return ExitCode::from(2);
    }

    let mut store = match Store::open(&args[0]) {
        Ok(store) => store,
        Err(error) => {
            eprintln!("pack-store: open cache: {error}");
            return ExitCode::from(1);
        }
    };

    let stdin = io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let stdout = io::stdout();
    let mut writer = BufWriter::new(stdout.lock());
    let mut line = String::new();

    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(error) => {
                eprintln!("pack-store: read stdin: {error}");
                return ExitCode::from(1);
            }
        }
        if line.trim().is_empty() {
            continue;
        }
        let response = store.request_json_line(&line);
        if writeln!(writer, "{response}").is_err() || writer.flush().is_err() {
            // Closed stdout is a normal shutdown for a line-oriented resident.
            break;
        }
    }
    let _ = writer.flush();
    ExitCode::SUCCESS
}
