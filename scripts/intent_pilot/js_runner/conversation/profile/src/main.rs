use ozma_chat_profile::{
    evaluate, selection_json, DISPATCH, ENV_ADDON, ENV_APP, ENV_ATTRIBUTION, ENV_DISPATCH,
    ENV_ENTRY, ENV_KEYS, ENV_STATS, PINNED_GRAPH_SHA256, REASON_INVALID_ARGUMENTS,
};
use std::env;
use std::ffi::OsString;
use std::io::{self, Write};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, ExitCode};

const USAGE: &str = "usage: ozma-chat-run --host ABS --preload ABS --addon ABS [--stats] [--disable] [--low-memory] ENTRY [ARGS...]";

struct Options {
    host: PathBuf,
    preload: PathBuf,
    addon: PathBuf,
    stats: bool,
    disabled: bool,
    low_memory: bool,
    entry: OsString,
    args: Vec<OsString>,
}

struct ParseFailure {
    stats_seen: bool,
    message: String,
}

fn parse_args(raw: Vec<OsString>) -> Result<Options, ParseFailure> {
    let mut host: Option<PathBuf> = None;
    let mut preload: Option<PathBuf> = None;
    let mut addon: Option<PathBuf> = None;
    let mut stats = false;
    let mut disabled = false;
    let mut low_memory = false;
    let mut entry: Option<OsString> = None;
    let mut args: Vec<OsString> = Vec::new();
    let mut index = 0;

    let fail = |stats_seen: bool, message: String| ParseFailure {
        stats_seen,
        message,
    };
    while index < raw.len() {
        if entry.is_some() {
            break;
        }
        let arg = &raw[index];
        match arg.to_str() {
            Some("--host") => {
                if host.is_some() || index + 1 >= raw.len() {
                    return Err(fail(stats, "--host requires one absolute path".to_string()));
                }
                index += 1;
                host = Some(PathBuf::from(&raw[index]));
            }
            Some("--preload") => {
                if preload.is_some() || index + 1 >= raw.len() {
                    return Err(fail(
                        stats,
                        "--preload requires one absolute path".to_string(),
                    ));
                }
                index += 1;
                preload = Some(PathBuf::from(&raw[index]));
            }
            Some("--addon") => {
                if addon.is_some() || index + 1 >= raw.len() {
                    return Err(fail(
                        stats,
                        "--addon requires one absolute path".to_string(),
                    ));
                }
                index += 1;
                addon = Some(PathBuf::from(&raw[index]));
            }
            Some("--stats") => {
                if stats {
                    return Err(fail(stats, "duplicate --stats".to_string()));
                }
                stats = true;
            }
            Some("--disable") => {
                if disabled {
                    return Err(fail(stats, "duplicate --disable".to_string()));
                }
                disabled = true;
            }
            Some("--low-memory") => {
                if low_memory {
                    return Err(fail(stats, "duplicate --low-memory".to_string()));
                }
                low_memory = true;
            }
            Some("--") => {
                index += 1;
                if index >= raw.len() {
                    return Err(fail(stats, "-- must be followed by ENTRY".to_string()));
                }
                entry = Some(raw[index].clone());
                index += 1;
                args = raw[index..].to_vec();
                break;
            }
            Some(option) if option.starts_with("--") => {
                return Err(fail(stats, format!("unknown option {option}")));
            }
            _ => {
                entry = Some(arg.clone());
                index += 1;
                args = raw[index..].to_vec();
                break;
            }
        }
        index += 1;
    }

    let Some(host) = host else {
        return Err(fail(stats, "--host is required".to_string()));
    };
    let Some(preload) = preload else {
        return Err(fail(stats, "--preload is required".to_string()));
    };
    let Some(addon) = addon else {
        return Err(fail(stats, "--addon is required".to_string()));
    };
    let Some(entry) = entry else {
        return Err(fail(stats, "ENTRY is required".to_string()));
    };
    Ok(Options {
        host,
        preload,
        addon,
        stats,
        disabled,
        low_memory,
        entry,
        args,
    })
}

fn print_selection(selected: bool, reason: &str) {
    let line = format!("OZMA_JS_SELECTION {}", selection_json(selected, reason));
    let mut stderr = io::stderr().lock();
    let _ = writeln!(stderr, "{line}");
    let _ = stderr.flush();
}

fn run() -> ExitCode {
    let raw: Vec<OsString> = env::args_os().skip(1).collect();
    let options = match parse_args(raw) {
        Ok(options) => options,
        Err(failure) => {
            if failure.stats_seen {
                print_selection(false, REASON_INVALID_ARGUMENTS);
            }
            eprintln!("ozma-chat-run: {}", failure.message);
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };

    let embedded_graph: &[u8] = include_bytes!("../graph.json");
    let outcome = evaluate(
        options.disabled,
        options.low_memory,
        std::path::Path::new(&options.entry),
        &options.preload,
        &options.addon,
        embedded_graph,
        PINNED_GRAPH_SHA256,
    );

    if options.stats {
        print_selection(outcome.selected, outcome.reason);
    }

    if outcome.selected {
        let Some(canonical_entry) = outcome.canonical_entry else {
            eprintln!("ozma-chat-run: selected outcome missing canonical entry");
            return ExitCode::from(2);
        };
        let Some(canonical_app) = outcome.canonical_app else {
            eprintln!("ozma-chat-run: selected outcome missing canonical app.js");
            return ExitCode::from(2);
        };
        let Some(canonical_addon) = outcome.canonical_addon else {
            eprintln!("ozma-chat-run: selected outcome missing canonical addon");
            return ExitCode::from(2);
        };
        let mut command = Command::new(&options.host);
        if options.low_memory && outcome.pinned_app_matched {
            command.arg("--optimize-for-size");
        }
        command
            .arg("--require")
            .arg(&options.preload)
            .arg(&canonical_entry)
            .args(&options.args);
        command.env(ENV_ENTRY, &canonical_entry);
        command.env(ENV_APP, &canonical_app);
        command.env(ENV_DISPATCH, DISPATCH);
        command.env(ENV_ADDON, &canonical_addon);
        if options.stats {
            command.env(ENV_STATS, "1");
            let incoming_attribution = env::var_os(ENV_ATTRIBUTION);
            if incoming_attribution.as_deref() == Some(std::ffi::OsStr::new("1")) {
                command.env(ENV_ATTRIBUTION, "1");
            } else {
                command.env_remove(ENV_ATTRIBUTION);
            }
        } else {
            command.env_remove(ENV_STATS);
            command.env_remove(ENV_ATTRIBUTION);
        }
        let error = command.exec();
        eprintln!(
            "ozma-chat-run: failed to exec host {}: {error}",
            options.host.display()
        );
        ExitCode::from(127)
    } else {
        let mut command = Command::new(&options.host);
        if options.low_memory && outcome.pinned_app_matched {
            command.arg("--optimize-for-size");
        }
        command.arg(&options.entry).args(&options.args);
        for key in ENV_KEYS {
            command.env_remove(key);
        }
        let error = command.exec();
        eprintln!(
            "ozma-chat-run: failed to exec host {}: {error}",
            options.host.display()
        );
        ExitCode::from(127)
    }
}

fn main() -> ExitCode {
    run()
}
