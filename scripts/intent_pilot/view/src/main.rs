use intent_pilot_view::{
    parse_snapshots, render_all, DEFAULT_HEIGHT, MAX_HEIGHT,
};
use std::env;
use std::io::{self, Read, Write};
use std::process::ExitCode;

const USAGE: &str = "\
Usage: intent-pilot-view [--height N]

Replay channel snapshots as terminal frames.

Reads a JSON array of snapshots from stdin:
  [{\"tenant\":\"demo\",\"channel\":\"a\",\"seq\":0,
    \"rows\":[{\"id\":3,\"revision\":1,\"author\":\"Ada\",\"text\":\"a-3\"}],
    \"next\":\"older\"}, ...]

Options:
  --height N   Maximum visible rows per frame (1-1024, default 8)
  -h, --help   Show this help
";

struct Options {
    height: usize,
    help: bool,
}

fn parse_args(args: &[String]) -> Result<Options, String> {
    let mut height = None;
    let mut help = false;
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        match arg {
            "-h" | "--help" => {
                help = true;
                index += 1;
            }
            "--height" => {
                if height.is_some() {
                    return Err("--height may only be supplied once".into());
                }
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| "missing value for --height".to_string())?;
                height = Some(parse_height(value)?);
                index += 2;
            }
            _ if arg.starts_with("--height=") => {
                if height.is_some() {
                    return Err("--height may only be supplied once".into());
                }
                height = Some(parse_height(&arg["--height=".len()..])?);
                index += 1;
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(Options {
        height: height.unwrap_or(DEFAULT_HEIGHT),
        help,
    })
}

fn parse_height(value: &str) -> Result<usize, String> {
    let height: usize = value
        .parse()
        .map_err(|_| "height must be a positive integer".to_string())?;
    if height == 0 || height > MAX_HEIGHT {
        return Err(format!("height must be between 1 and {MAX_HEIGHT}"));
    }
    Ok(height)
}

fn run(args: &[String]) -> Result<String, String> {
    let options = parse_args(args)?;
    if options.help {
        return Ok(USAGE.to_string());
    }
    let mut input = String::new();
    io::stdin()
        .read_to_string(&mut input)
        .map_err(|error| format!("could not read stdin: {error}"))?;
    let snapshots = parse_snapshots(&input)?;
    render_all(&snapshots, options.height)
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match run(&args) {
        Ok(output) => {
            let mut stdout = io::stdout().lock();
            if let Err(error) = stdout.write_all(output.as_bytes()) {
                if error.kind() != io::ErrorKind::BrokenPipe {
                    eprintln!("intent-pilot-view: could not write stdout: {error}");
                    return ExitCode::from(1);
                }
            }
            let _ = stdout.flush();
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("intent-pilot-view: {error}");
            ExitCode::from(2)
        }
    }
}
