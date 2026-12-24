use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;

use discord_graph::{build_report, parse_records};

struct Args {
    records: PathBuf,
    out: PathBuf,
    top_groups: usize,
    generated_at: String,
}

fn parse_args() -> Result<Args, String> {
    let mut records = None;
    let mut out = None;
    let mut top_groups = 20usize;
    let mut generated_at = String::new();
    let mut args = env::args().skip(1);
    while let Some(flag) = args.next() {
        let mut value = |name: &str| -> Result<String, String> {
            args.next()
                .ok_or_else(|| format!("missing value for {name}"))
        };
        match flag.as_str() {
            "--records" => records = Some(PathBuf::from(value("--records")?)),
            "--out" => out = Some(PathBuf::from(value("--out")?)),
            "--top-groups" => {
                let raw = value("--top-groups")?;
                top_groups = raw
                    .parse::<usize>()
                    .map_err(|err| format!("invalid --top-groups {raw:?}: {err}"))?;
            }
            "--generated-at" => generated_at = value("--generated-at")?,
            "--help" | "-h" => {
                return Err("usage: discord-graph --records <tsv> --out <json> [--top-groups N] [--generated-at ISO]".into());
            }
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    Ok(Args {
        records: records.ok_or("missing --records")?,
        out: out.ok_or("missing --out")?,
        top_groups,
        generated_at,
    })
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(args) => args,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::from(2);
        }
    };
    let text = match fs::read_to_string(&args.records) {
        Ok(text) => text,
        Err(err) => {
            eprintln!("cannot read {}: {err}", args.records.display());
            return ExitCode::from(1);
        }
    };
    let dataset = match parse_records(&text) {
        Ok(dataset) => dataset,
        Err(err) => {
            eprintln!("invalid records: {err}");
            return ExitCode::from(1);
        }
    };
    let report = build_report(&dataset, args.top_groups, &args.generated_at);
    if let Some(parent) = args.out.parent() {
        if let Err(err) = fs::create_dir_all(parent) {
            eprintln!("cannot create {}: {err}", parent.display());
            return ExitCode::from(1);
        }
    }
    if let Err(err) = fs::write(&args.out, report.render() + "\n") {
        eprintln!("cannot write {}: {err}", args.out.display());
        return ExitCode::from(1);
    }
    eprintln!(
        "[rust] wrote {} ({} files, {} regions, {} feature rows)",
        args.out.display(),
        dataset.files.len(),
        dataset.regions.len(),
        dataset.features.len()
    );
    ExitCode::SUCCESS
}
