// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Terminal client: one-shot catalog commands plus an interactive REPL that
//! owns the active playback lease and mpv session.

use crate::intent::IntentClient;
use crate::api::{
    ApiClient, AudioTrack, CatalogPage, OfferSelection, SubtitleTrack, TracksResponse,
};
use crate::mpv::MpvConfig;
use crate::progress::{
    lookup_resume_progress, stable_owner_id, LocalProgressStore, ProgressIdentity,
};
use crate::session::{PlaybackSession, SessionConfig, SessionStatus};
use crate::util::{default_state_dir, Secret};
use std::fs;
use std::io::{BufRead, IsTerminal, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const HELP: &str = "\
ozma-media-native — terminal client for Ozma media

Usage:
  ozma-media-native [GLOBAL OPTIONS] continue-watching
  ozma-media-native [GLOBAL OPTIONS] browse [--limit N] [--provider P] [--media-type T] [--cursor C]
  ozma-media-native [GLOBAL OPTIONS] search <query> [--limit N] [--mode prefix|substring] [--provider P] [--cursor C]
  ozma-media-native [GLOBAL OPTIONS] select <work_id> [--edition ID] [--min-width W] [--min-height H]
  ozma-media-native [GLOBAL OPTIONS] tracks <offer_id>
  ozma-media-native [GLOBAL OPTIONS] [play <work_id> [flags]]
  ozma-media-native [GLOBAL OPTIONS] repl

Global options:
  --base-url URL       Controller origin (env OZMA_MEDIA_URL); https off loopback,
                       plaintext http only for loopback hosts
  --token-file PATH    Read bearer credential from PATH (env OZMA_MEDIA_TOKEN_FILE); never argv
  --token-stdin        Read the bearer credential from the first line of stdin
  --state-dir PATH     Local state directory (env OZMA_MEDIA_STATE_DIR)
  --destination ID     Playback destination: local/default/auto, or an exact mpv
                       audio-device name that mpv must confirm (env OZMA_MEDIA_DESTINATION)
  --mpv PATH           mpv executable (env OZMA_MPV, default mpv)
  --headless           Use mpv null video/audio outputs (env OZMA_MEDIA_HEADLESS=1)
  --json               Print one-shot catalog/track results as JSON
  -h, --help           Show this help

Credential precedence: --token-stdin, --token-file, OZMA_MEDIA_TOKEN.
The controller bearer token and playback lease token are never written to disk
or printed, redirects are never followed, and TLS verification is never disabled.

REPL commands:
  browse [--limit N] [--provider P] [--media-type T] [--cursor C]
  search <query> [--limit N] [--mode prefix|substring] [--provider P] [--cursor C]
  select <work_id> [--edition ID]
  tracks [offer_id]
  play <work_id> [--edition ID] [--hls] [--audio STREAM_INDEX] [--subtitle STREAM_INDEX]
       [--resume|--no-resume] [--start SECONDS] [--destination ID]
  pause | resume | seek <seconds> | stop | status | wait <milliseconds>
  help | quit

play resumes from controller/local progress by default; use --no-resume or --start 0.
";

#[derive(Debug, Clone)]
struct Global {
    base_url: String,
    token_file: Option<PathBuf>,
    token_stdin: bool,
    state_dir: PathBuf,
    destination: String,
    mpv: PathBuf,
    headless: bool,
    json: bool,
    help: bool,
}

impl Default for Global {
    fn default() -> Self {
        let headless_env = std::env::var("OZMA_MEDIA_HEADLESS")
            .map(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes"))
            .unwrap_or(false);
        let display_available = std::env::var("DISPLAY")
            .map(|v| !v.trim().is_empty())
            .unwrap_or(false)
            || std::env::var("WAYLAND_DISPLAY")
                .map(|v| !v.trim().is_empty())
                .unwrap_or(false);
        Self {
            base_url: std::env::var("OZMA_MEDIA_URL").unwrap_or_default(),
            token_file: std::env::var_os("OZMA_MEDIA_TOKEN_FILE").map(PathBuf::from),
            token_stdin: false,
            state_dir: default_state_dir(),
            destination: std::env::var("OZMA_MEDIA_DESTINATION")
                .ok()
                .filter(|v| !v.trim().is_empty())
                .unwrap_or_else(|| "local".into()),
            mpv: std::env::var_os("OZMA_MPV")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("mpv")),
            headless: headless_env || !display_available,
            json: false,
            help: false,
        }
    }
}

fn parse_global(args: Vec<String>) -> Result<(Global, Vec<String>), String> {
    let mut global = Global::default();
    let mut rest = Vec::new();
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--" {
            rest.extend_from_slice(&args[index + 1..]);
            break;
        }
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        let mut take_value = |option: &str| -> Result<String, String> {
            if let Some(value) = &inline {
                return Ok(value.clone());
            }
            index += 1;
            args.get(index)
                .cloned()
                .ok_or_else(|| format!("{option} requires a value"))
        };
        match name {
            "--base-url" => global.base_url = take_value("--base-url")?,
            "--token-file" => global.token_file = Some(PathBuf::from(take_value("--token-file")?)),
            "--token-stdin" => global.token_stdin = true,
            "--state-dir" => global.state_dir = PathBuf::from(take_value("--state-dir")?),
            "--destination" => global.destination = take_value("--destination")?,
            "--mpv" => global.mpv = PathBuf::from(take_value("--mpv")?),
            "--headless" => global.headless = true,
            "--json" => global.json = true,
            "-h" | "--help" => global.help = true,
            _ => rest.push(arg.clone()),
        }
        index += 1;
    }
    if global.destination.trim().is_empty() {
        return Err("--destination must be non-empty".into());
    }
    Ok((global, rest))
}

fn load_token(global: &Global) -> Result<Secret, String> {
    if global.token_stdin {
        let mut line = String::new();
        std::io::stdin()
            .read_line(&mut line)
            .map_err(|e| format!("cannot read credential from stdin: {e}"))?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Err("stdin did not contain a credential".into());
        }
        return Ok(Secret::new(trimmed.to_string()));
    }
    if let Some(path) = &global.token_file {
        let metadata = fs::metadata(path)
            .map_err(|e| format!("cannot read credential file {}: {e}", path.display()))?;
        let mode = metadata.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            eprintln!(
                "warning: credential file {} is readable by other users (mode {:o}); use chmod 600",
                path.display(),
                mode
            );
        }
        let contents = fs::read_to_string(path)
            .map_err(|e| format!("cannot read credential file {}: {e}", path.display()))?;
        let trimmed = contents.trim_end_matches(['\r', '\n']);
        if trimmed.trim().is_empty() {
            return Err(format!("credential file {} is empty", path.display()));
        }
        return Ok(Secret::new(trimmed.to_string()));
    }
    if let Ok(token) = std::env::var("OZMA_MEDIA_TOKEN") {
        if !token.trim().is_empty() {
            return Ok(Secret::new(token.trim().to_string()));
        }
    }
    Err("credential required: use --token-file PATH, --token-stdin, or OZMA_MEDIA_TOKEN_FILE".into())
}

fn build_client(global: &Global) -> Result<ApiClient, String> {
    if global.base_url.trim().is_empty() {
        return Err("controller URL required: use --base-url URL or OZMA_MEDIA_URL".into());
    }
    let token = load_token(global)?;
    ApiClient::new(&global.base_url, Some(token)).map_err(|e| e.to_string())
}

pub fn run() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (global, rest) = match parse_global(args) {
        Ok(value) => value,
        Err(err) => {
            eprintln!("error: {err}");
            return 2;
        }
    };
    if global.help {
        print!("{HELP}");
        return 0;
    }
    let command = rest.first().map(|s| s.as_str()).unwrap_or("repl");
    match command {
        "browse" | "search" | "select" | "tracks" | "continue-watching" => {
            let api = match build_client(&global) {
                Ok(api) => api,
                Err(err) => {
                    eprintln!("error: {err}");
                    return 2;
                }
            };
            let outcome = execute_oneshot(&global, &api, &rest);
            match outcome {
                Ok(()) => 0,
                Err(err) => {
                    eprintln!("error: {err}");
                    1
                }
            }
        }
        "repl" | "play" => {
            let api = match build_client(&global) {
                Ok(api) => api,
                Err(err) => {
                    eprintln!("error: {err}");
                    return 2;
                }
            };
            let initial = if command == "play" {
                Some(rest.clone())
            } else {
                None
            };
            run_repl(global, Arc::new(api), initial)
        }
        other => {
            eprintln!("error: unknown command '{other}'");
            eprint!("{HELP}");
            2
        }
    }
}

fn execute_oneshot(global: &Global, api: &ApiClient, args: &[String]) -> Result<(), String> {
    let command = args[0].as_str();
    let tokens: Vec<&str> = args[1..].iter().map(|s| s.as_str()).collect();
    match command {
        "continue-watching" => {
            if !tokens.is_empty() {
                return Err("continue-watching accepts no arguments".into());
            }
            let page = api.continue_watching().map_err(|e| e.to_string())?;
            if global.json {
                println!("{}", serde_json::to_string(&page).map_err(|e| e.to_string())?);
            } else {
                for item in page.items {
                    println!("{}  {}/{} ms  work={} edition={}", item.title,
                        item.position_ms, item.duration_ms, item.work_id, item.edition_id);
                }
            }
        }
        "browse" => {
            let (limit, provider, media_type, cursor) = parse_browse_flags(&tokens)?;
            let page = api
                .browse_catalog(limit, provider.as_deref(), media_type.as_deref(), cursor.as_deref())
                .map_err(|e| e.to_string())?;
            print_catalog(&page, global.json);
        }
        "search" => {
            let (query, limit, mode, provider, cursor) = parse_search_flags(&tokens)?;
            let page = api
                .search_catalog(&query, limit, &mode, provider.as_deref(), cursor.as_deref())
                .map_err(|e| e.to_string())?;
            print_catalog(&page, global.json);
        }
        "select" => {
            let (work_id, edition, min_w, min_h) = parse_select_flags(&tokens)?;
            let selection = match edition.as_deref() {
                Some(edition_id) => api
                    .select_offer_exact(&work_id, edition_id, min_w, min_h, None, None)
                    .map_err(|e| e.to_string())?,
                None => api
                    .select_offer(&work_id, None, min_w, min_h, None, None)
                    .map_err(|e| e.to_string())?,
            };
            print_selection(&selection, global.json);
        }
        "tracks" => {
            let offer_id = tokens
                .first()
                .copied()
                .ok_or_else(|| "tracks requires an offer_id".to_string())?;
            if tokens.len() > 1 {
                return Err("tracks accepts one offer_id".into());
            }
            let tracks = api.fetch_tracks(offer_id).map_err(|e| e.to_string())?;
            print_tracks(&tracks, global.json);
        }
        _ => return Err(format!("unknown command '{command}'")),
    }
    Ok(())
}

fn parse_browse_flags(
    tokens: &[&str],
) -> Result<(u32, Option<String>, Option<String>, Option<String>), String> {
    let mut limit = 50u32;
    let mut provider = None;
    let mut media_type = None;
    let mut cursor = None;
    let mut i = 0;
    while i < tokens.len() {
        match tokens[i] {
            "--limit" => {
                limit = parse_u32_arg(tokens.get(i + 1), "--limit")?;
                i += 2;
            }
            "--provider" => {
                provider = Some(require_value(tokens, i, "--provider")?);
                i += 2;
            }
            "--media-type" => {
                media_type = Some(require_value(tokens, i, "--media-type")?);
                i += 2;
            }
            "--cursor" => {
                cursor = Some(require_value(tokens, i, "--cursor")?);
                i += 2;
            }
            other => return Err(format!("unexpected browse argument '{other}'")),
        }
    }
    Ok((limit, provider, media_type, cursor))
}

fn parse_search_flags(
    tokens: &[&str],
) -> Result<(String, u32, String, Option<String>, Option<String>), String> {
    let mut query_parts = Vec::new();
    let mut limit = 50u32;
    let mut mode = "substring".to_string();
    let mut provider = None;
    let mut cursor = None;
    let mut i = 0;
    while i < tokens.len() {
        match tokens[i] {
            "--limit" => {
                limit = parse_u32_arg(tokens.get(i + 1), "--limit")?;
                i += 2;
            }
            "--mode" => {
                mode = require_value(tokens, i, "--mode")?;
                if !matches!(mode.as_str(), "prefix" | "substring") {
                    return Err("--mode must be prefix or substring".into());
                }
                i += 2;
            }
            "--provider" => {
                provider = Some(require_value(tokens, i, "--provider")?);
                i += 2;
            }
            "--cursor" => {
                cursor = Some(require_value(tokens, i, "--cursor")?);
                i += 2;
            }
            other if other.starts_with("--") => {
                return Err(format!("unexpected search option '{other}'"))
            }
            other => {
                query_parts.push(other.to_string());
                i += 1;
            }
        }
    }
    let query = query_parts.join(" ");
    if query.trim().is_empty() {
        return Err("search requires a query".into());
    }
    Ok((query, limit, mode, provider, cursor))
}

fn parse_select_flags(
    tokens: &[&str],
) -> Result<(String, Option<String>, Option<u32>, Option<u32>), String> {
    let mut work_id = None;
    let mut edition = None;
    let mut min_w = None;
    let mut min_h = None;
    let mut i = 0;
    while i < tokens.len() {
        match tokens[i] {
            "--edition" => {
                edition = Some(require_value(tokens, i, "--edition")?);
                i += 2;
            }
            "--min-width" => {
                min_w = Some(parse_u32_arg(tokens.get(i + 1), "--min-width")?);
                i += 2;
            }
            "--min-height" => {
                min_h = Some(parse_u32_arg(tokens.get(i + 1), "--min-height")?);
                i += 2;
            }
            other if other.starts_with("--") => {
                return Err(format!("unexpected select option '{other}'"))
            }
            other => {
                if work_id.is_some() {
                    return Err("select accepts one work_id".into());
                }
                work_id = Some(other.to_string());
                i += 1;
            }
        }
    }
    let work_id = work_id.ok_or_else(|| "select requires a work_id".to_string())?;
    Ok((work_id, edition, min_w, min_h))
}

fn require_value(tokens: &[&str], index: usize, option: &str) -> Result<String, String> {
    tokens
        .get(index + 1)
        .map(|s| s.to_string())
        .ok_or_else(|| format!("{option} requires a value"))
}

fn parse_u32_arg(value: Option<&&str>, option: &str) -> Result<u32, String> {
    value
        .and_then(|v| v.parse::<u32>().ok())
        .ok_or_else(|| format!("{option} requires a non-negative integer"))
}

fn print_catalog(page: &CatalogPage, json: bool) {
    if json {
        let payload = serde_json::json!({
            "items": page.items,
            "next_cursor": page.next_cursor,
            "snapshot_revision": page.snapshot_revision,
            "principal_scope": page.principal_scope,
        });
        println!("{}", serde_json::to_string_pretty(&payload).unwrap_or_default());
        return;
    }
    if page.items.is_empty() {
        println!("no items");
    }
    for item in &page.items {
        let identity = item.media_identity.as_ref();
        let work_id = identity.map(|i| i.work_id.as_str()).unwrap_or("-");
        let edition_id = identity.map(|i| i.edition_id.as_str()).unwrap_or("-");
        let year = item
            .release_year
            .map(|y| y.to_string())
            .unwrap_or_else(|| "-".into());
        println!(
            "{work_id} | edition={edition_id} | {} ({}) | type={} | source={}:{} | title={}",
            item.title, year, item.media_type, item.provider, item.provider_item_id,
            truncate_title(&item.title)
        );
    }
    if let Some(cursor) = &page.next_cursor {
        println!("next_cursor: {cursor}");
    }
}

fn truncate_title(title: &str) -> String {
    title.replace(['\n', '\r'], " ")
}

fn print_selection(selection: &OfferSelection, json: bool) {
    if json {
        let payload = serde_json::json!({
            "offer": selection.offer,
            "content_url": selection.content_url,
            "readiness": selection.readiness,
            "expected_wait_ms": selection.expected_wait_ms,
        });
        println!("{}", serde_json::to_string_pretty(&payload).unwrap_or_default());
        return;
    }
    let offer = &selection.offer;
    println!(
        "offer_id: {}\nwork_id: {}\nedition_id: {}\nsource: {}:{}\nrendition: {} readiness={}\nresolution: {}x{}\nvideo_codec: {}\ncontent_url: {}",
        offer.offer_id,
        offer.work_id,
        offer.edition_id,
        offer.provider,
        offer.provider_item_id,
        offer.rendition_id,
        selection.readiness.as_deref().unwrap_or(&offer.readiness),
        offer.width.map(|v| v.to_string()).unwrap_or_else(|| "?".into()),
        offer.height.map(|v| v.to_string()).unwrap_or_else(|| "?".into()),
        offer.video_codec.as_deref().unwrap_or("?"),
        selection.content_url,
    );
}

fn print_tracks(tracks: &TracksResponse, json: bool) {
    if json {
        let payload = serde_json::json!({
            "offer_id": tracks.offer_id,
            "source_revision": tracks.source_revision,
            "container": tracks.container,
            "video_codec": tracks.video_codec,
            "audio_tracks": tracks.audio_tracks,
            "subtitle_tracks": tracks.subtitle_tracks,
        });
        println!("{}", serde_json::to_string_pretty(&payload).unwrap_or_default());
        return;
    }
    println!(
        "offer_id: {}\ncontainer: {}\nvideo_codec: {}",
        tracks.offer_id.as_deref().unwrap_or("-"),
        tracks.container.as_deref().unwrap_or("-"),
        tracks.video_codec.as_deref().unwrap_or("-"),
    );
    if tracks.audio_tracks.is_empty() {
        println!("audio_tracks: none");
    }
    for (index, track) in tracks.audio_tracks.iter().enumerate() {
        print_audio_track(index, track);
    }
    if tracks.subtitle_tracks.is_empty() {
        println!("subtitle_tracks: none");
    }
    for (index, track) in tracks.subtitle_tracks.iter().enumerate() {
        print_subtitle_track(index, track);
    }
}

fn print_audio_track(index: usize, track: &AudioTrack) {
    println!(
        "audio[{index}] stream_index={} codec={} language={} channels={} layout={} default={}",
        track.stream_index,
        track.codec,
        track.language.as_deref().unwrap_or("-"),
        track
            .channels
            .map(|c| c.to_string())
            .unwrap_or_else(|| "-".into()),
        track.channel_layout.as_deref().unwrap_or("-"),
        track.default.unwrap_or(false),
    );
}

fn print_subtitle_track(index: usize, track: &SubtitleTrack) {
    println!(
        "subtitle[{index}] stream_index={} codec={} kind={} language={} forced={} burn_in={}",
        track.stream_index,
        track.codec.as_deref().unwrap_or("-"),
        track.kind.as_deref().unwrap_or("-"),
        track.language.as_deref().unwrap_or("-"),
        track.forced.unwrap_or(false),
        track.hls_burn_in_supported.unwrap_or(false),
    );
}

struct ReplState {
    global: Global,
    api: Arc<ApiClient>,
    store: Arc<LocalProgressStore>,
    owner_id: String,
    session: Option<PlaybackSession>,
    last_selection: Option<OfferSelection>,
    intent: Arc<Mutex<IntentClient>>,
}

enum LoopControl {
    Continue,
    Quit,
}

fn run_repl(global: Global, api: Arc<ApiClient>, initial: Option<Vec<String>>) -> i32 {
    let store = match LocalProgressStore::open(&global.state_dir) {
        Ok(store) => Arc::new(store),
        Err(err) => {
            eprintln!("error: cannot open local state directory: {err}");
            return 1;
        }
    };
    let owner_id = match stable_owner_id(&global.state_dir) {
        Ok(owner) => owner,
        Err(err) => {
            eprintln!("error: cannot persist owner identity: {err}");
            return 1;
        }
    };
    let mut state = ReplState {
        global,
        api,
        store,
        owner_id,
        session: None,
        last_selection: None,
        intent: Arc::new(Mutex::new(IntentClient::new())),
    };
    if let Some(initial_args) = initial {
        if let Err(err) = execute_repl_command(&mut state, &initial_args, true) {
            println!("error: {err}");
        }
    }
    let stdin = std::io::stdin();
    let interactive = stdin.is_terminal();
    let mut reader = stdin.lock();
    loop {
        if interactive {
            print!("ozma-media> ");
            let _ = std::io::stdout().flush();
        }
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(err) => {
                eprintln!("error: cannot read terminal input: {err}");
                break;
            }
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let tokens: Vec<&str> = trimmed.split_whitespace().collect();
        match execute_repl_command(&mut state, &tokens, false) {
            Ok(LoopControl::Continue) => {}
            Ok(LoopControl::Quit) => break,
            Err(err) => println!("error: {err}"),
        }
        let _ = std::io::stdout().flush();
    }
    if let Some(session) = state.session.as_mut() {
        session.teardown();
    }
    0
}

fn execute_repl_command(
    state: &mut ReplState,
    tokens_in: &[impl AsRef<str>],
    top_level: bool,
) -> Result<LoopControl, String> {
    let tokens: Vec<&str> = tokens_in.iter().map(|s| s.as_ref()).collect();
    if tokens.is_empty() {
        return Ok(LoopControl::Continue);
    }
    // Top-level "play" is invoked with tokens including the leading command;
    // for nested initial execution also keep it explicit.
    let command = tokens[0];
    match command {
        "help" => {
            print!("{HELP}");
            Ok(LoopControl::Continue)
        }
        "quit" | "exit" => Ok(LoopControl::Quit),
        "browse" => {
            let (limit, provider, media_type, cursor) = parse_browse_flags(&tokens[1..])?;
            let page = state
                .api
                .browse_catalog(limit, provider.as_deref(), media_type.as_deref(), cursor.as_deref())
                .map_err(|e| e.to_string())?;
            print_catalog(&page, state.global.json);
            Ok(LoopControl::Continue)
        }
        "search" => {
            let (query, limit, mode, provider, cursor) = parse_search_flags(&tokens[1..])?;
            let page = state
                .api
                .search_catalog(&query, limit, &mode, provider.as_deref(), cursor.as_deref())
                .map_err(|e| e.to_string())?;
            print_catalog(&page, state.global.json);
            Ok(LoopControl::Continue)
        }
        "select" => {
            let (work_id, edition, min_w, min_h) = parse_select_flags(&tokens[1..])?;
            let selection = match edition.as_deref() {
                Some(edition_id) => state
                    .api
                    .select_offer_exact(&work_id, edition_id, min_w, min_h, None, None)
                    .map_err(|e| e.to_string())?,
                None => state
                    .api
                    .select_offer(&work_id, None, min_w, min_h, None, None)
                    .map_err(|e| e.to_string())?,
            };
            print_selection(&selection, state.global.json);
            state.last_selection = Some(selection);
            Ok(LoopControl::Continue)
        }
        "tracks" => {
            let offer_id = match tokens.get(1) {
                Some(value) => value.to_string(),
                None => state
                    .last_selection
                    .as_ref()
                    .map(|s| s.offer.offer_id.clone())
                    .ok_or_else(|| "tracks requires an offer_id or a prior select".to_string())?,
            };
            if tokens.len() > 2 {
                return Err("tracks accepts one offer_id".into());
            }
            let tracks = state
                .api
                .fetch_tracks(&offer_id)
                .map_err(|e| e.to_string())?;
            print_tracks(&tracks, state.global.json);
            Ok(LoopControl::Continue)
        }
        "play" => {
            command_play(state, &tokens[1..])?;
            Ok(LoopControl::Continue)
        }
        "pause" => {
            let session = state
                .session
                .as_mut()
                .ok_or_else(|| "no active playback session".to_string())?;
            let position = session.pause().map_err(|e| e.to_string())?;
            println!("state: paused position_ms: {position}");
            Ok(LoopControl::Continue)
        }
        "resume" => {
            let session = state
                .session
                .as_mut()
                .ok_or_else(|| "no active playback session".to_string())?;
            let position = session.resume_playback().map_err(|e| e.to_string())?;
            println!(
                "state: {} position_ms: {}",
                session.state().as_str(),
                position
            );
            Ok(LoopControl::Continue)
        }
        "seek" => {
            let value = tokens
                .get(1)
                .ok_or_else(|| "seek requires a position in seconds".to_string())?;
            let seconds: f64 = value
                .parse()
                .map_err(|_| "seek position must be a number of seconds".to_string())?;
            if !seconds.is_finite() || seconds < 0.0 {
                return Err("seek position must be a non-negative number".into());
            }
            let position_ms = (seconds * 1000.0).round() as u64;
            let session = state
                .session
                .as_mut()
                .ok_or_else(|| "no active playback session".to_string())?;
            let actual = session.seek(position_ms).map_err(|e| e.to_string())?;
            println!(
                "seeked position_ms: {actual} state: {}",
                session.state().as_str()
            );
            Ok(LoopControl::Continue)
        }
        "stop" => {
            let session = state
                .session
                .as_mut()
                .ok_or_else(|| "no active playback session".to_string())?;
            let position = session.stop().map_err(|e| e.to_string())?;
            let status = session.status();
            println!(
                "stopped position_ms: {position} state: {} lease: {}",
                status.state.as_str(),
                status.lease_state.as_str()
            );
            Ok(LoopControl::Continue)
        }
        "status" => {
            if let Some(session) = state.session.as_mut() {
                if let Err(err) = session.reconcile() {
                    println!("error: {err}");
                }
                print_status(&session.status());
            } else {
                println!("state: idle");
            }
            Ok(LoopControl::Continue)
        }
        "wait" | "sleep" => {
            let millis: u64 = tokens
                .get(1)
                .and_then(|v| v.parse().ok())
                .ok_or_else(|| "wait requires milliseconds".to_string())?;
            let deadline = Instant::now() + Duration::from_millis(millis.min(120_000));
            while Instant::now() < deadline {
                let step = (deadline - Instant::now()).min(Duration::from_millis(50));
                thread::sleep(step);
                if let Some(session) = state.session.as_mut() {
                    let _ = session.reconcile();
                }
            }
            if let Some(session) = state.session.as_mut() {
                let _ = session.reconcile();
                let status = session.status();
                println!(
                    "state: {} position_ms: {} duration_ms: {} lease: {}",
                    status.state.as_str(),
                    status.position_ms,
                    status.duration_ms,
                    status.lease_state.as_str()
                );
            } else {
                println!("state: idle");
            }
            Ok(LoopControl::Continue)
        }
        other => {
            if top_level {
                Err(format!("unknown command '{other}'"))
            } else {
                Err(format!("unknown command '{other}' (type help)"))
            }
        }
    }
}

fn command_play(state: &mut ReplState, tokens: &[&str]) -> Result<(), String> {
    let mut work_id: Option<String> = None;
    let mut edition: Option<String> = None;
    let mut hls = false;
    let mut audio: Option<i64> = None;
    let mut subtitle: Option<i64> = None;
    let mut resume_flag: Option<bool> = None;
    let mut start_ms: Option<u64> = None;
    let mut destination: Option<String> = None;
    let mut i = 0;
    while i < tokens.len() {
        match tokens[i] {
            "--hls" => {
                hls = true;
                i += 1;
            }
            "--resume" => {
                resume_flag = Some(true);
                i += 1;
            }
            "--no-resume" => {
                resume_flag = Some(false);
                i += 1;
            }
            "--edition" => {
                edition = Some(require_value(tokens, i, "--edition")?);
                i += 2;
            }
            "--audio" => {
                let value = require_value(tokens, i, "--audio")?;
                audio = Some(
                    value
                        .parse::<i64>()
                        .map_err(|_| "--audio requires a stream index integer".to_string())?,
                );
                i += 2;
            }
            "--subtitle" => {
                let value = require_value(tokens, i, "--subtitle")?;
                subtitle = Some(
                    value
                        .parse::<i64>()
                        .map_err(|_| "--subtitle requires a stream index integer".to_string())?,
                );
                i += 2;
            }
            "--start" => {
                let value = require_value(tokens, i, "--start")?;
                let seconds: f64 = value
                    .parse()
                    .map_err(|_| "--start requires seconds".to_string())?;
                if !seconds.is_finite() || seconds < 0.0 {
                    return Err("--start must be a non-negative number of seconds".into());
                }
                start_ms = Some((seconds * 1000.0).round() as u64);
                i += 2;
            }
            "--destination" => {
                destination = Some(require_value(tokens, i, "--destination")?);
                i += 2;
            }
            other if other.starts_with("--") => {
                return Err(format!("unexpected play option '{other}'"));
            }
            other => {
                if work_id.is_some() {
                    return Err("play accepts one work_id".into());
                }
                work_id = Some(other.to_string());
                i += 1;
            }
        }
    }
    let work_id = work_id.ok_or_else(|| "play requires a work_id".to_string())?;
    if !hls && (audio.is_some() || subtitle.is_some()) {
        println!("warning: --audio/--subtitle apply to --hls sessions; ignored for direct playback");
    }

    // Release any prior session (and its lease) before opening a new one.
    if let Some(mut old) = state.session.take() {
        old.teardown();
    }

    let selection = match edition.as_deref() {
        Some(edition_id) => state
            .api
            .select_offer_exact(&work_id, edition_id, None, None, None, None)
            .map_err(|e| e.to_string())?,
        None => state
            .api
            .select_offer(&work_id, None, None, None, None, None)
            .map_err(|e| e.to_string())?,
    };
    state.last_selection = Some(selection.clone());
    println!(
        "selected offer_id={} work_id={} edition_id={}",
        selection.offer.offer_id, selection.offer.work_id, selection.offer.edition_id
    );

    let identity = ProgressIdentity::scoped(
        selection.offer.work_id.clone(),
        selection.offer.edition_id.clone(),
        Some(selection.offer.provider_item_id.clone()),
        state.api.origin(),
        selection.offer.principal_scope.clone(),
    );
    let mut resume_warning = None;
    let start_position_ms = if let Some(ms) = start_ms {
        if ms > 0 {
            Some(ms)
        } else {
            None
        }
    } else if resume_flag == Some(false) {
        None
    } else {
        let lookup = lookup_resume_progress(&state.api, &state.store, &identity);
        resume_warning = lookup.warning;
        if let Some(position) = lookup.position_ms {
            println!(
                "resume: position_ms={} source={}",
                position, lookup.source
            );
            Some(position)
        } else {
            println!("resume: position_ms=0 source={}", lookup.source);
            None
        }
    };
    if let Some(warning) = &resume_warning {
        println!("warning: {warning}");
    }

    let destination = destination
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| state.global.destination.clone());
    let config = SessionConfig {
        owner_id: state.owner_id.clone(),
        destination_id: destination,
        hls,
        audio_stream_index: audio,
        subtitle_stream_index: subtitle,
        start_position_ms,
        mpv: MpvConfig {
            binary: state.global.mpv.clone(),
            headless: state.global.headless,
            extra_args: Vec::new(),
            startup_timeout: MpvConfig::default().startup_timeout,
        },
        lease: crate::lease::LeaseConfig::default(),
        progress_interval: crate::session::DEFAULT_PROGRESS_INTERVAL,
        monitor_tick: crate::session::DEFAULT_MONITOR_TICK,
        startup_timeout: crate::session::DEFAULT_STARTUP_TIMEOUT,
        state_dir: state.global.state_dir.clone(),
        expected_edition_id: edition.clone(),
        // One reducer per terminal player; generation increases on every
        // offer/session/encoder/destination change for this process.
        intent: Some(state.intent.clone()),
    };
    match PlaybackSession::start(state.api.clone(), selection, config) {
        Ok(mut session) => {
            if let Some(warning) = resume_warning {
                session.add_warning(warning);
            }
            let status = session.status();
            println!(
                "playing offer_id={} encoder_id={} destination_id={} lease_session={} lease_generation={}",
                status.offer_id,
                status.encoder_id,
                status.destination_id,
                status.lease_session_id,
                status.lease_generation
            );
            if let Some(hls_id) = &status.hls_session_id {
                println!("hls_session_id: {hls_id}");
            }
            print_status(&status);
            state.session = Some(session);
            Ok(())
        }
        Err(err) => Err(err.to_string()),
    }
}

fn print_status(status: &SessionStatus) {
    println!("state: {}", status.state.as_str());
    println!(
        "position_ms: {} duration_ms: {}",
        status.position_ms, status.duration_ms
    );
    println!(
        "media: offer_id={} work_id={} edition_id={} source={}",
        status.offer_id, status.work_id, status.edition_id, status.provider_item_id
    );
    println!(
        "transport: encoder_id={} destination_id={} audio_device={} owner_id={} mpv_pid={}",
        status.encoder_id,
        status.destination_id,
        status.mpv_audio_device.as_deref().unwrap_or("-"),
        status.owner_id,
        status.mpv_pid
    );
    println!(
        "lease: {} generation={} next_sequence={} server_state={} session={} error={}",
        status.lease_state.as_str(),
        status.lease_generation,
        status.lease_next_sequence,
        status.lease_server_state.as_deref().unwrap_or("-"),
        status.lease_session_id,
        status.lease_error.as_deref().unwrap_or("-"),
    );
    println!(
        "intent: {} ({}) generation={} sequence={} bound={}",
        status.intent_state_name,
        status.intent_state,
        status.intent_generation,
        status.intent_sequence,
        status.intent_bound
    );
    if let Some(hls_id) = &status.hls_session_id {
        println!("hls_session_id: {hls_id}");
    }
    for warning in &status.warnings {
        println!("warning: {warning}");
    }
}
