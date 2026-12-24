use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{c_char, c_int, c_uint, c_void, CString};
use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use intent_pilot::model::{parse_events, parse_history, Row, Snapshot, TENANT};
use intent_pilot::package::{
    load_package, RequestParams, SitePackage, OP_EVENTS_POLL, OP_HISTORY_OLDER, OP_HISTORY_OPEN,
};
use intent_pilot::state::Session;
use intent_pilot::transport::RequestTarget;

const MAX_REPLAY_FILE_BYTES: usize = 1024 * 1024;

const RTLD_NOW: c_int = 2;
const RTLD_LOCAL: c_int = 0;
const SCMP_ACT_ALLOW: u32 = 0x7fff_0000;
const SCMP_ACT_ERRNO_EPERM: u32 = 0x0005_0001;
const EPERM: i32 = 1;

#[repr(C)]
struct SockAddrIn {
    sin_family: u16,
    sin_port: u16,
    sin_addr: u32,
    sin_zero: [u8; 8],
}

extern "C" {
    fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlerror() -> *const c_char;
    fn socket(domain: c_int, ty: c_int, protocol: c_int) -> c_int;
    fn connect(sockfd: c_int, addr: *const c_void, addrlen: c_uint) -> c_int;
    fn close(fd: c_int) -> c_int;
}

fn dlerror_string() -> String {
    unsafe {
        let ptr = dlerror();
        if ptr.is_null() {
            return "unknown dynamic loader error".to_owned();
        }
        std::ffi::CStr::from_ptr(ptr).to_string_lossy().into_owned()
    }
}

fn load_libseccomp() -> Result<*mut c_void, String> {
    let mut last_error = String::new();
    for name in ["libseccomp.so.2", "libseccomp.so"] {
        let c_name = CString::new(name).map_err(|e| e.to_string())?;
        let handle = unsafe { dlopen(c_name.as_ptr(), RTLD_NOW | RTLD_LOCAL) };
        if !handle.is_null() {
            return Ok(handle);
        }
        last_error = dlerror_string();
    }
    Err(format!("libseccomp unavailable: {last_error}"))
}

unsafe fn load_symbol(handle: *mut c_void, name: &str) -> Result<*mut c_void, String> {
    let c_name = CString::new(name).map_err(|e| e.to_string())?;
    let ptr = dlsym(handle, c_name.as_ptr());
    if ptr.is_null() {
        return Err(format!(
            "libseccomp missing symbol {name}: {}",
            dlerror_string()
        ));
    }
    Ok(ptr)
}

/// Install a Linux seccomp-bpf filter via libseccomp that denies socket and
/// connect (plus related IP socket syscalls) with EPERM before any replay.
fn install_network_denial() -> Result<(), String> {
    let handle = load_libseccomp()?;
    unsafe {
        let init_ptr = load_symbol(handle, "seccomp_init")?;
        let rule_add_ptr = load_symbol(handle, "seccomp_rule_add")?;
        let load_ptr = load_symbol(handle, "seccomp_load")?;
        let release_ptr = load_symbol(handle, "seccomp_release")?;
        let resolve_ptr = load_symbol(handle, "seccomp_syscall_resolve_name")?;

        let init: unsafe extern "C" fn(u32) -> *mut c_void = std::mem::transmute(init_ptr);
        let rule_add: unsafe extern "C" fn(*mut c_void, u32, c_int, c_uint) -> c_int =
            std::mem::transmute(rule_add_ptr);
        let load: unsafe extern "C" fn(*mut c_void) -> c_int = std::mem::transmute(load_ptr);
        let release: unsafe extern "C" fn(*mut c_void) = std::mem::transmute(release_ptr);
        let resolve: unsafe extern "C" fn(*const c_char) -> c_int =
            std::mem::transmute(resolve_ptr);

        let ctx = init(SCMP_ACT_ALLOW);
        if ctx.is_null() {
            return Err("seccomp_init failed".to_owned());
        }
        let required = ["socket", "connect"];
        let optional = [
            "socketpair", "bind", "listen", "accept", "accept4", "sendto", "recvfrom",
            "sendmsg", "recvmsg",
        ];
        for name in required.iter().chain(optional.iter()) {
            let c_name = CString::new(*name).map_err(|e| e.to_string())?;
            let syscall = resolve(c_name.as_ptr());
            if syscall < 0 {
                if required.contains(name) {
                    release(ctx);
                    return Err(format!("required network syscall {name} is unavailable"));
                }
                continue;
            }
            let rc = rule_add(ctx, SCMP_ACT_ERRNO_EPERM, syscall, 0);
            if rc != 0 {
                release(ctx);
                return Err(format!("seccomp_rule_add({name}) failed: {rc}"));
            }
        }
        let rc = load(ctx);
        release(ctx);
        if rc != 0 {
            return Err(format!("seccomp_load failed: {rc}"));
        }
    }
    Ok(())
}

#[derive(Debug, Serialize)]
struct NetworkProof {
    schema_version: u32,
    network_denial: String,
    seccomp_installed: bool,
    socket_denied: bool,
    socket_errno: i32,
    connect_denied: bool,
    connect_errno: i32,
}

fn prove_network_denied() -> Result<NetworkProof, String> {
    install_network_denial()?;
    unsafe {
        let fd = socket(2, 1, 0);
        let socket_errno = if fd == -1 {
            std::io::Error::last_os_error()
                .raw_os_error()
                .unwrap_or_default()
        } else {
            0
        };
        if fd >= 0 {
            close(fd);
        }
        let addr = SockAddrIn {
            sin_family: 2,
            sin_port: 0,
            sin_addr: 0,
            sin_zero: [0; 8],
        };
        let rc = connect(
            -1,
            &addr as *const SockAddrIn as *const c_void,
            std::mem::size_of::<SockAddrIn>() as c_uint,
        );
        let connect_errno = if rc == -1 {
            std::io::Error::last_os_error()
                .raw_os_error()
                .unwrap_or_default()
        } else {
            0
        };
        Ok(NetworkProof {
            schema_version: 1,
            network_denial: "libseccomp".to_owned(),
            seccomp_installed: true,
            socket_denied: fd == -1 && socket_errno == EPERM,
            socket_errno,
            connect_denied: rc == -1 && connect_errno == EPERM,
            connect_errno,
        })
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema_version: u32,
    scenarios: Vec<Scenario>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Scenario {
    name: String,
    tenant: String,
    profile: String,
    origin: String,
    version: String,
    steps: Vec<Step>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    action: String,
    method: String,
    path: String,
    query: BTreeMap<String, String>,
    status: u16,
    body: Value,
}

#[derive(Debug, Serialize)]
struct ReplayOutput {
    schema_version: u32,
    network_used: bool,
    network_denial: String,
    replays: Vec<Replay>,
}

#[derive(Debug, Serialize)]
struct Replay {
    name: String,
    tenant: String,
    profile: String,
    origin: String,
    version: String,
    wire_tenant: String,
    views: Vec<View>,
}

#[derive(Debug, Serialize)]
struct View {
    action: String,
    channel: String,
    rows: Vec<RowOut>,
    seq: Option<u64>,
    next: Option<String>,
    status_text: String,
    status_kind: String,
    empty: bool,
    error: bool,
    controls: BTreeMap<String, String>,
    accessibility: Value,
    focus_order: Vec<String>,
}

#[derive(Debug, Serialize)]
struct RowOut {
    tenant: String,
    channel: String,
    id: u64,
    revision: u64,
    author: String,
    text: String,
}

fn expected_profile(tenant: &str) -> Option<&'static str> {
    match tenant {
        "north" => Some("ozma-w6-contract-north"),
        "south" => Some("ozma-w6-contract-south"),
        _ => None,
    }
}

fn validate_loopback_origin(origin: &str) -> Result<(), String> {
    let Some(rest) = origin.strip_prefix("http://127.0.0.1:") else {
        return Err("scenario origin must be loopback http://127.0.0.1:<port>".to_owned());
    };
    if rest.contains('/') {
        return Err("scenario origin must not carry a path".to_owned());
    }
    let port: u16 = rest
        .parse()
        .map_err(|_| "scenario origin port is invalid".to_owned())?;
    if port == 0 {
        return Err("scenario origin port must be positive".to_owned());
    }
    Ok(())
}

fn query_map(target: &RequestTarget) -> BTreeMap<String, String> {
    target
        .query
        .iter()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

fn verify_target(step: &Step, expected: &RequestTarget) -> Result<(), String> {
    if step.method != "GET" {
        return Err(format!(
            "scenario step {} must be a declared GET",
            step.action
        ));
    }
    if step.path != expected.path {
        return Err(format!(
            "scenario step {} path does not match declared binding",
            step.action
        ));
    }
    if step.query != query_map(expected) {
        return Err(format!(
            "scenario step {} query does not match declared binding",
            step.action
        ));
    }
    Ok(())
}

fn controls_map(events_enabled: bool, older_enabled: bool) -> BTreeMap<String, String> {
    let mut controls = BTreeMap::new();
    controls.insert("a".to_owned(), "enabled".to_owned());
    controls.insert("b".to_owned(), "enabled".to_owned());
    controls.insert(
        "events".to_owned(),
        if events_enabled { "enabled" } else { "disabled" }.to_owned(),
    );
    controls.insert(
        "older".to_owned(),
        if older_enabled { "enabled" } else { "disabled" }.to_owned(),
    );
    controls
}

fn accessibility_value(
    status_text: &str,
    channel: &str,
    rows: &[RowOut],
    events_enabled: bool,
    older_enabled: bool,
    focus_order: &[String],
) -> Value {
    json!({
        "banner": {
            "heading": {
                "role": "heading",
                "name": "Demo channels",
                "level": 1
            },
            "status": {
                "role": "status",
                "name": status_text
            }
        },
        "navigation": {
            "role": "navigation",
            "name": "Channels and actions",
            "buttons": [
                {
                    "id": "a",
                    "role": "button",
                    "name": "Channel a",
                    "pressed": channel == "a",
                    "disabled": false
                },
                {
                    "id": "b",
                    "role": "button",
                    "name": "Channel b",
                    "pressed": channel == "b",
                    "disabled": false
                },
                {
                    "id": "events",
                    "role": "button",
                    "name": "Apply events",
                    "pressed": Value::Null,
                    "disabled": !events_enabled
                }
            ]
        },
        "main": {
            "role": "main",
            "name": "Channel history",
            "list": {
                "role": "list",
                "name": "Messages",
                "items": rows.iter().map(|row| {
                    json!({
                        "role": "listitem",
                        "name": format!("{}: {}", row.author, row.text)
                    })
                }).collect::<Vec<Value>>()
            },
            "older": {
                "id": "older",
                "role": "button",
                "name": "Load older",
                "disabled": !older_enabled
            }
        },
        "focus_order": focus_order
    })
}

fn focus_order(events_enabled: bool, older_enabled: bool) -> Vec<String> {
    let mut order = vec!["a".to_owned(), "b".to_owned()];
    if events_enabled {
        order.push("events".to_owned());
    }
    order.push("rows".to_owned());
    if older_enabled {
        order.push("older".to_owned());
    }
    order
}

fn rows_for(snapshot: Option<&Snapshot>, tenant: &str, channel: &str) -> Vec<RowOut> {
    snapshot
        .map(|snap| {
            snap.rows
                .iter()
                .map(|row: &Row| RowOut {
                    tenant: tenant.to_owned(),
                    channel: channel.to_owned(),
                    id: row.id,
                    revision: row.revision,
                    author: row.author.clone(),
                    text: row.text.clone(),
                })
                .collect()
        })
        .unwrap_or_default()
}

#[allow(clippy::too_many_arguments)]
fn build_view(
    action: &str,
    tenant: &str,
    channel: &str,
    snapshot: Option<&Snapshot>,
    status_text: String,
    status_kind: &str,
    events_enabled: bool,
    older_enabled: bool,
) -> View {
    let rows = rows_for(snapshot, tenant, channel);
    let seq = snapshot.map(|snap| snap.seq);
    let next = snapshot.and_then(|snap| snap.next.clone());
    let order = focus_order(events_enabled, older_enabled);
    let controls = controls_map(events_enabled, older_enabled);
    let accessibility = accessibility_value(
        &status_text,
        channel,
        &rows,
        events_enabled,
        older_enabled,
        &order,
    );
    View {
        action: action.to_owned(),
        channel: channel.to_owned(),
        rows,
        seq,
        next,
        status_text,
        status_kind: status_kind.to_owned(),
        empty: status_kind == "empty",
        error: status_kind == "load_failed",
        controls,
        accessibility,
        focus_order: order,
    }
}

fn run_scenario(package: &SitePackage, scenario: &Scenario) -> Result<Replay, String> {
    let expected = expected_profile(&scenario.tenant)
        .ok_or_else(|| format!("unknown tenant binding: {}", scenario.tenant))?;
    if scenario.profile != expected {
        return Err(format!(
            "profile binding does not match tenant {}",
            scenario.tenant
        ));
    }
    if scenario.name.is_empty() || scenario.version.is_empty() {
        return Err("scenario name and version must be non-empty".to_owned());
    }
    validate_loopback_origin(&scenario.origin)?;
    if scenario.steps.len() != 4 {
        return Err("scenario must contain exactly four response steps".to_owned());
    }
    let actions = ["open", "older", "events", "switch_b"];
    for (step, action) in scenario.steps.iter().zip(actions) {
        if step.action != *action {
            return Err(format!(
                "unexpected step action {} (expected {action})",
                step.action
            ));
        }
    }

    let mut session = Session::with_limits(package.limits()).map_err(|e| e.to_string())?;
    let mut views = Vec::with_capacity(5);

    // Open channel a latest page.
    let open = &scenario.steps[0];
    let target = package
        .target(
            OP_HISTORY_OPEN,
            RequestParams {
                channel: "a",
                cursor: None,
                after: None,
            },
        )
        .map_err(|e| e.to_string())?;
    verify_target(open, &target)?;
    if open.status != 200 {
        return Err("history.open requires status 200".to_owned());
    }
    package
        .check_response(OP_HISTORY_OPEN, &open.body)
        .map_err(|e| e.to_string())?;
    let first = parse_history(open.body.clone()).map_err(|e| e.to_string())?;
    let snap = session
        .open_history("a", None, first)
        .map_err(|e| e.to_string())?;
    let count = snap.rows.len();
    let kind = if count == 0 { "empty" } else { "loaded" };
    views.push(build_view(
        "open",
        &scenario.tenant,
        "a",
        Some(&snap),
        format!("Channel a — loaded {count} messages."),
        kind,
        true,
        snap.next.is_some(),
    ));

    // Older page for channel a.
    let older = &scenario.steps[1];
    let target = package
        .target(
            OP_HISTORY_OLDER,
            RequestParams {
                channel: "a",
                cursor: Some("older"),
                after: None,
            },
        )
        .map_err(|e| e.to_string())?;
    verify_target(older, &target)?;
    if older.status != 200 {
        return Err("history.older requires status 200".to_owned());
    }
    package
        .check_response(OP_HISTORY_OLDER, &older.body)
        .map_err(|e| e.to_string())?;
    let older_page = parse_history(older.body.clone()).map_err(|e| e.to_string())?;
    let snap = session
        .open_history("a", Some("older"), older_page)
        .map_err(|e| e.to_string())?;
    let count = snap.rows.len();
    views.push(build_view(
        "older",
        &scenario.tenant,
        "a",
        Some(&snap),
        format!("Channel a — {count} messages loaded."),
        "older_loaded",
        true,
        snap.next.is_some(),
    ));

    // Apply the event batch after the currently cached sequence.
    let events_step = &scenario.steps[2];
    let after = session
        .current_seq("a")
        .map_err(|e| e.to_string())?;
    let target = package
        .target(
            OP_EVENTS_POLL,
            RequestParams {
                channel: "a",
                cursor: None,
                after: Some(after),
            },
        )
        .map_err(|e| e.to_string())?;
    verify_target(events_step, &target)?;
    if events_step.status != 200 {
        return Err("events.poll requires status 200".to_owned());
    }
    package
        .check_response(OP_EVENTS_POLL, &events_step.body)
        .map_err(|e| e.to_string())?;
    let events = parse_events(events_step.body.clone()).map_err(|e| e.to_string())?;
    let applied = events.events.len();
    let snap = session
        .apply_events("a", after, events)
        .map_err(|e| e.to_string())?;
    let plural = if applied == 1 { "" } else { "s" };
    views.push(build_view(
        "events",
        &scenario.tenant,
        "a",
        Some(&snap),
        format!(
            "Channel a — applied {applied} event{plural}, sequence {}.",
            snap.seq
        ),
        "events_applied",
        true,
        snap.next.is_some(),
    ));

    // Switch to channel b: either an empty member view (200) or denied (403).
    let switch = &scenario.steps[3];
    let target = package
        .target(
            OP_HISTORY_OPEN,
            RequestParams {
                channel: "b",
                cursor: None,
                after: None,
            },
        )
        .map_err(|e| e.to_string())?;
    verify_target(switch, &target)?;
    if switch.status == 200 {
        package
            .check_response(OP_HISTORY_OPEN, &switch.body)
            .map_err(|e| e.to_string())?;
        let b_history = parse_history(switch.body.clone()).map_err(|e| e.to_string())?;
        let b_snap = session
            .open_history("b", None, b_history)
            .map_err(|e| e.to_string())?;
        let count = b_snap.rows.len();
        let kind = if count == 0 { "empty" } else { "loaded" };
        views.push(build_view(
            "switch_b",
            &scenario.tenant,
            "b",
            Some(&b_snap),
            format!("Channel b — loaded {count} messages."),
            kind,
            true,
            b_snap.next.is_some(),
        ));
    } else if switch.status == 403 {
        if !switch.body.is_object() {
            return Err("denied history response must be a JSON object".to_owned());
        }
        views.push(build_view(
            "switch_b",
            &scenario.tenant,
            "b",
            None,
            "Channel b — load failed: HTTP 403".to_owned(),
            "load_failed",
            false,
            false,
        ));
    } else {
        return Err(format!(
            "unexpected history.open status for channel b: {}",
            switch.status
        ));
    }

    // Cached return to channel a: no request, state restored from this session.
    let cached = session
        .cached("a")
        .ok_or_else(|| "channel a is missing from the scoped cache".to_owned())?;
    let count = cached.rows.len();
    views.push(build_view(
        "return_a",
        &scenario.tenant,
        "a",
        Some(&cached),
        format!("Channel a — {count} messages, sequence {}.", cached.seq),
        "cached_return",
        true,
        cached.next.is_some(),
    ));

    Ok(Replay {
        name: scenario.name.clone(),
        tenant: scenario.tenant.clone(),
        profile: scenario.profile.clone(),
        origin: scenario.origin.clone(),
        version: scenario.version.clone(),
        wire_tenant: TENANT.to_owned(),
        views,
    })
}

fn run(manifest: Manifest) -> Result<ReplayOutput, String> {
    if manifest.schema_version != 1 {
        return Err("unsupported replay schema version".to_owned());
    }
    if manifest.scenarios.is_empty() {
        return Err("replay manifest contains no scenarios".to_owned());
    }
    let package = load_package().map_err(|e| e.to_string())?;
    let mut names = BTreeSet::new();
    let mut tenants = BTreeSet::new();
    let mut profiles = BTreeSet::new();
    let mut origins = BTreeSet::new();
    let mut replays = Vec::with_capacity(manifest.scenarios.len());
    for scenario in &manifest.scenarios {
        if !names.insert(scenario.name.clone()) {
            return Err("duplicate scenario name".to_owned());
        }
        if !tenants.insert(scenario.tenant.clone()) {
            return Err("duplicate scoped tenant in replay manifest".to_owned());
        }
        if !profiles.insert(scenario.profile.clone()) {
            return Err("duplicate profile in replay manifest".to_owned());
        }
        if !origins.insert(scenario.origin.clone()) {
            return Err("duplicate origin in replay manifest".to_owned());
        }
        replays.push(run_scenario(&package, scenario)?);
    }
    Ok(ReplayOutput {
        schema_version: 1,
        network_used: false,
        network_denial: "libseccomp".to_owned(),
        replays,
    })
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() == 1 && args[0] == "--prove-network-denied" {
        return match prove_network_denied() {
            Ok(proof) => {
                let ok = proof.seccomp_installed && proof.socket_denied && proof.connect_denied;
                match serde_json::to_string(&proof) {
                    Ok(encoded) => {
                        println!("{encoded}");
                        if ok {
                            ExitCode::SUCCESS
                        } else {
                            eprintln!("w6-contract-l2: libseccomp installed but socket/connect was not denied");
                            ExitCode::from(1)
                        }
                    }
                    Err(error) => {
                        eprintln!("w6-contract-l2: failed to encode network proof: {error}");
                        ExitCode::from(1)
                    }
                }
            }
            Err(error) => {
                eprintln!("w6-contract-l2: network denial could not be installed: {error}");
                ExitCode::from(1)
            }
        };
    }
    if args.len() != 2 || args[0] != "--replay" {
        eprintln!(
            "w6-contract-l2: usage: w6-contract-l2 --replay <manifest.json> | --prove-network-denied"
        );
        return ExitCode::from(2);
    }
    let path = PathBuf::from(&args[1]);
    let result = (|| -> Result<ReplayOutput, String> {
        install_network_denial()?;
        let bytes = fs::read(&path)
            .map_err(|e| format!("failed to read replay manifest: {e}"))?;
        if bytes.len() > MAX_REPLAY_FILE_BYTES {
            return Err("replay manifest exceeds size limit".to_owned());
        }
        let manifest: Manifest = serde_json::from_slice(&bytes)
            .map_err(|e| format!("invalid replay manifest: {e}"))?;
        run(manifest)
    })();
    match result {
        Ok(output) => match serde_json::to_string(&output) {
            Ok(encoded) => {
                println!("{encoded}");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("w6-contract-l2: failed to encode output: {error}");
                ExitCode::from(1)
            }
        },
        Err(error) => {
            eprintln!("w6-contract-l2: {error}");
            ExitCode::from(1)
        }
    }
}
