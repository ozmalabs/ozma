pub mod error;
pub mod model;
pub mod package;
pub mod pilot;
pub mod state;
pub mod transport;

use std::path::PathBuf;

use error::{err, Result};
use model::Snapshot;
use package::load_package;
use pilot::{run_native, run_package};
use transport::{Fetcher, HttpFetcher, OfflineFetcher, MAX_BODY_BYTES};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Native,
    Package,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Live(u16),
    Offline(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cli {
    pub mode: Mode,
    pub source: Source,
}

pub fn parse_cli(args: &[String]) -> Result<Cli> {
    let mut mode = None;
    let mut port = None;
    let mut offline = None;
    let mut index = 0usize;
    while index < args.len() {
        let flag = args[index].as_str();
        let value = args
            .get(index + 1)
            .ok_or_else(|| err(format!("missing value for {flag}")))?;
        match flag {
            "--mode" => {
                if mode.is_some() {
                    return Err(err("--mode may only be supplied once"));
                }
                mode = Some(match value.as_str() {
                    "native" => Mode::Native,
                    "package" => Mode::Package,
                    _ => return Err(err("--mode must be native or package")),
                });
            }
            "--port" => {
                if port.is_some() {
                    return Err(err("--port may only be supplied once"));
                }
                let parsed = value
                    .parse::<u16>()
                    .map_err(|_| err("--port must be an integer between 1 and 65535"))?;
                if parsed == 0 {
                    return Err(err("--port must be between 1 and 65535"));
                }
                port = Some(parsed);
            }
            "--offline" => {
                if offline.is_some() {
                    return Err(err("--offline may only be supplied once"));
                }
                if value.is_empty() {
                    return Err(err("--offline requires a path"));
                }
                offline = Some(PathBuf::from(value));
            }
            _ => return Err(err(format!("unknown argument: {flag}"))),
        }
        index += 2;
    }
    let mode = mode.ok_or_else(|| err("--mode native|package is required"))?;
    let source = match (port, offline) {
        (Some(port), None) => Source::Live(port),
        (None, Some(path)) => Source::Offline(path),
        (Some(_), Some(_)) => return Err(err("--port and --offline are mutually exclusive")),
        (None, None) => return Err(err("one of --port or --offline is required")),
    };
    Ok(Cli { mode, source })
}

fn run_cli_checked(cli: &Cli) -> Result<Vec<Snapshot>> {
    let package = if cli.mode == Mode::Package {
        Some(load_package()?)
    } else {
        None
    };
    let max_body = package
        .as_ref()
        .map_or(MAX_BODY_BYTES, |pkg| pkg.guards.max_response_bytes);
    let mut fetcher: Box<dyn Fetcher> = match &cli.source {
        Source::Live(port) => Box::new(HttpFetcher::new(*port, max_body)?),
        Source::Offline(path) => Box::new(OfflineFetcher::load(path, max_body)?),
    };
    match &package {
        Some(pkg) => run_package(pkg, fetcher.as_mut()),
        None => run_native(fetcher.as_mut()),
    }
}

pub fn run_cli(args: &[String]) -> Result<Vec<Snapshot>> {
    let cli = parse_cli(args)?;
    run_cli_checked(&cli)
}
