//! Common local execution gate for arithmetic, reducer and collection packs.
//!
//! This is a trusted-operator CLI: it verifies a reviewed manifest and its
//! pinned artifacts, selects the cheapest eligible host, and executes only a
//! verified, staged native binary. Pre-launch ineligibility falls back to an
//! available JavaScript host; failures after launch abort without replay.

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::error::Error;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

const MAX_REQUEST_BYTES: usize = 2 * 1024 * 1024;
const MAX_INPUT_BYTES: usize = 128 * 1024;
const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
const MAX_STDERR_BYTES: usize = 64 * 1024;
const MAX_MANIFEST_BYTES: usize = 1024 * 1024;
const MAX_QUALIFICATION_BYTES: usize = 16 * 1024 * 1024;
const MAX_SOURCE_BYTES: usize = 16 * 1024 * 1024;
const MAX_WORKER_BYTES: usize = 64 * 1024 * 1024;
const MAX_TRACES: usize = 65_536;
const EXEC_TIMEOUT: Duration = Duration::from_secs(10);

const ARITHMETIC: &str = "arithmetic/1";
const REDUCER: &str = "reducer/1";
const COLLECTION: &str = "collection/1";

static NEXT_STAGE_ID: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
enum CliError {
    Reject(String),
    Abort(String),
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Reject(message) | Self::Abort(message) => f.write_str(message),
        }
    }
}

impl Error for CliError {}

type Res<T> = Result<T, CliError>;

fn reject<T>(message: impl Into<String>) -> Res<T> {
    Err(CliError::Reject(message.into()))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn valid_domain(value: &str) -> bool {
    matches!(value, ARITHMETIC | REDUCER | COLLECTION)
}

fn read_bounded(path: &Path, limit: usize) -> Result<Vec<u8>, String> {
    let file = fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if bytes.len() > limit {
        return Err(format!("{} exceeds {limit} byte budget", path.display()));
    }
    Ok(bytes)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Cost {
    us: u64,
    kib: u64,
}

struct Costs {
    node: Cost,
    bun: Cost,
    native: Cost,
}

impl Costs {
    fn host(&self, name: &str) -> Option<Cost> {
        match name {
            "node" => Some(self.node),
            "bun" => Some(self.bun),
            _ => None,
        }
    }
}

struct Request {
    domain: String,
    input: String,
    enabled: bool,
    hosts: Vec<String>,
    retained: bool,
    bridge_us: u64,
    compile_us: u64,
    sessions: u64,
}

struct Trace {
    input: String,
    output: String,
}

struct Pins {
    app_js: String,
    worker: String,
    qualification: String,
}

struct Verified {
    domain: String,
    costs: Costs,
    pins: Pins,
    worker_bytes: Vec<u8>,
    qualification_bytes: Vec<u8>,
}

fn parse_request(bytes: &[u8]) -> Result<Request, String> {
    let value: Value = serde_json::from_slice(bytes).map_err(|e| format!("request JSON: {e}"))?;
    let object = value
        .as_object()
        .ok_or_else(|| "request must be a JSON object".to_owned())?;
    let domain = request_string(object, "domain")?;
    if domain.is_empty() || domain.len() > 64 {
        return Err("invalid request domain".into());
    }
    let input = request_string(object, "input")?;
    if input.len() > MAX_INPUT_BYTES {
        return Err("stream budget: input too large".into());
    }
    let enabled = request_bool(object, "enabled")?;
    let retained = request_bool(object, "retained")?;
    let hosts_value = object
        .get("hosts")
        .ok_or_else(|| "missing request hosts".to_owned())?;
    let hosts_array = hosts_value
        .as_array()
        .ok_or_else(|| "request hosts must be an array".to_owned())?;
    if hosts_array.is_empty() || hosts_array.len() > 8 {
        return Err("invalid request hosts".into());
    }
    let mut hosts = Vec::new();
    for item in hosts_array {
        let name = item
            .as_str()
            .ok_or_else(|| "request host must be a string".to_owned())?;
        if !matches!(name, "node" | "bun") {
            return Err(format!("unknown request host: {name}"));
        }
        if !hosts.iter().any(|existing| existing == name) {
            hosts.push(name.to_owned());
        }
    }
    let bridge_us = request_u64(object, "bridge_us")?;
    let compile_us = request_u64(object, "compile_us")?;
    let sessions = request_u64(object, "sessions")?;
    Ok(Request {
        domain: domain.to_owned(),
        input: input.to_owned(),
        enabled,
        hosts,
        retained,
        bridge_us,
        compile_us,
        sessions,
    })
}

fn request_string<'a>(object: &'a Map<String, Value>, key: &str) -> Result<&'a str, String> {
    object
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("invalid request {key}"))
}

fn request_bool(object: &Map<String, Value>, key: &str) -> Result<bool, String> {
    object
        .get(key)
        .and_then(Value::as_bool)
        .ok_or_else(|| format!("invalid request {key}"))
}

fn request_u64(object: &Map<String, Value>, key: &str) -> Result<u64, String> {
    object
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("invalid request {key}"))
}

fn parse_cost(value: &Value, name: &str) -> Result<Cost, String> {
    let object = value
        .as_object()
        .ok_or_else(|| format!("missing cost {name}"))?;
    let us = object
        .get("us")
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("invalid {name} us"))?;
    let kib = object
        .get("kib")
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("invalid {name} kib"))?;
    Ok(Cost { us, kib })
}

fn parse_costs(value: &Value) -> Result<Costs, String> {
    let object = value
        .as_object()
        .ok_or_else(|| "missing manifest costs".to_owned())?;
    Ok(Costs {
        node: parse_cost(
            object
                .get("node")
                .ok_or_else(|| "missing node cost".to_owned())?,
            "node",
        )?,
        bun: parse_cost(
            object
                .get("bun")
                .ok_or_else(|| "missing bun cost".to_owned())?,
            "bun",
        )?,
        native: parse_cost(
            object
                .get("native")
                .ok_or_else(|| "missing native cost".to_owned())?,
            "native",
        )?,
    })
}

fn parse_pins(value: &Value) -> Result<Pins, String> {
    let object = value
        .as_object()
        .ok_or_else(|| "missing manifest pins".to_owned())?;
    let read = |name: &str| -> Result<String, String> {
        let digest = object
            .get(name)
            .and_then(Value::as_str)
            .ok_or_else(|| format!("missing pin {name}"))?;
        if !valid_sha256(digest) {
            return Err(format!("invalid pin {name}"));
        }
        Ok(digest.to_owned())
    };
    Ok(Pins {
        app_js: read("app.js")?,
        worker: read("worker")?,
        qualification: read("qualification.json")?,
    })
}

fn verify_manifest(directory: &Path, reviewed_pin: &str, bytes: &[u8]) -> Result<Verified, String> {
    if !valid_sha256(reviewed_pin) || sha256_hex(bytes) != reviewed_pin {
        return Err("manifest changed: reviewed pin mismatch".into());
    }
    let value: Value =
        serde_json::from_slice(bytes).map_err(|e| format!("manifest schema mismatch: {e}"))?;
    let object = value
        .as_object()
        .ok_or_else(|| "manifest schema mismatch: not an object".to_owned())?;
    if object.get("schema").and_then(Value::as_str) != Some("ozma.execution/1") {
        return Err("manifest schema mismatch".into());
    }
    let domain = object
        .get("domain")
        .and_then(Value::as_str)
        .ok_or_else(|| "manifest domain mismatch".to_owned())?;
    if !valid_domain(domain) {
        return Err("manifest domain mismatch: unsupported domain".into());
    }
    let costs = parse_costs(object.get("costs").unwrap_or(&Value::Null))
        .map_err(|e| format!("manifest costs mismatch: {e}"))?;
    let pins = parse_pins(object.get("pins").unwrap_or(&Value::Null))
        .map_err(|e| format!("manifest pin mismatch: {e}"))?;

    let app_bytes = read_bounded(&directory.join("app.js"), MAX_SOURCE_BYTES)
        .map_err(|e| format!("artifact pin mismatch: app.js: {e}"))?;
    if sha256_hex(&app_bytes) != pins.app_js {
        return Err("artifact pin mismatch: app.js changed".into());
    }
    let qualification_bytes = read_bounded(
        &directory.join("qualification.json"),
        MAX_QUALIFICATION_BYTES,
    )
    .map_err(|e| format!("artifact pin mismatch: qualification.json: {e}"))?;
    if sha256_hex(&qualification_bytes) != pins.qualification {
        return Err("artifact pin mismatch: qualification.json changed".into());
    }
    let worker_bytes = read_bounded(&directory.join("worker"), MAX_WORKER_BYTES)
        .map_err(|e| format!("artifact pin mismatch: worker: {e}"))?;
    if sha256_hex(&worker_bytes) != pins.worker {
        return Err("artifact pin mismatch: worker changed".into());
    }
    Ok(Verified {
        domain: domain.to_owned(),
        costs,
        pins,
        worker_bytes,
        qualification_bytes,
    })
}

fn verify_qualification(bytes: &[u8], domain: &str, pins: &Pins) -> Result<Vec<Trace>, String> {
    let value: Value =
        serde_json::from_slice(bytes).map_err(|e| format!("qualification mismatch: JSON: {e}"))?;
    let object = value
        .as_object()
        .ok_or_else(|| "qualification mismatch: not an object".to_owned())?;
    if object.get("domain").and_then(Value::as_str) != Some(domain) {
        return Err("qualification mismatch: domain".into());
    }
    if object.get("source_sha256").and_then(Value::as_str) != Some(pins.app_js.as_str()) {
        return Err("qualification mismatch: source_sha256".into());
    }
    if object.get("worker_sha256").and_then(Value::as_str) != Some(pins.worker.as_str()) {
        return Err("qualification mismatch: worker_sha256".into());
    }
    let traces_value = object
        .get("traces")
        .and_then(Value::as_array)
        .ok_or_else(|| "qualification mismatch: traces".to_owned())?;
    if traces_value.len() > MAX_TRACES {
        return Err("qualification mismatch: too many traces".into());
    }
    let mut traces = Vec::with_capacity(traces_value.len());
    for trace in traces_value {
        let trace = trace
            .as_object()
            .ok_or_else(|| "qualification mismatch: trace".to_owned())?;
        let input = trace
            .get("input")
            .and_then(Value::as_str)
            .ok_or_else(|| "qualification mismatch: trace input".to_owned())?;
        let output = trace
            .get("output")
            .and_then(Value::as_str)
            .ok_or_else(|| "qualification mismatch: trace output".to_owned())?;
        if !valid_sha256(input) || !valid_sha256(output) {
            return Err("qualification mismatch: invalid trace digest".into());
        }
        traces.push(Trace {
            input: input.to_owned(),
            output: output.to_owned(),
        });
    }
    Ok(traces)
}

fn fallback_host(request: &Request, costs: Option<&Costs>) -> (String, Option<Cost>) {
    let mut best: Option<(String, Option<Cost>)> = None;
    for name in &request.hosts {
        let cost = costs.and_then(|value| value.host(name));
        let replace = match &best {
            None => true,
            Some((_, None)) => false,
            Some((_, Some(current))) => match cost {
                None => false,
                Some(next) => {
                    next.us < current.us || (next.us == current.us && next.kib < current.kib)
                }
            },
        };
        if replace {
            best = Some((name.clone(), cost));
        }
    }
    best.unwrap_or_else(|| {
        let fallback = request
            .hosts
            .first()
            .cloned()
            .unwrap_or_else(|| "node".to_owned());
        (fallback, None)
    })
}

fn fallback_response(request: &Request, costs: Option<&Costs>, reason: impl Into<String>) -> Value {
    let (selected, _) = fallback_host(request, costs);
    json!({
        "selected": selected,
        "reason": reason.into(),
    })
}

fn evaluate(directory: &Path, reviewed_pin: &str, request: &Request) -> Res<Value> {
    let manifest_bytes = match read_bounded(&directory.join("manifest.json"), MAX_MANIFEST_BYTES) {
        Ok(bytes) => bytes,
        Err(error) => {
            return Ok(fallback_response(
                request,
                None,
                format!("manifest unavailable: {error}"),
            ));
        }
    };
    let verified = match verify_manifest(directory, reviewed_pin, &manifest_bytes) {
        Ok(value) => value,
        Err(reason) => {
            // If the manifest itself was trusted but a pinned artifact or
            // qualification field failed, its costs are still useful for
            // choosing a safe JavaScript fallback.
            let costs = if !reason.starts_with("manifest changed")
                && !reason.starts_with("manifest schema")
                && !reason.starts_with("manifest domain")
            {
                serde_json::from_slice::<Value>(&manifest_bytes)
                    .ok()
                    .and_then(|value| parse_costs(value.get("costs")?).ok())
            } else {
                None
            };
            return Ok(fallback_response(request, costs.as_ref(), reason));
        }
    };
    let traces = match verify_qualification(
        &verified.qualification_bytes,
        &verified.domain,
        &verified.pins,
    ) {
        Ok(traces) => traces,
        Err(reason) => {
            return Ok(fallback_response(request, Some(&verified.costs), reason));
        }
    };

    if !request.enabled || request.retained {
        return Ok(fallback_response(
            request,
            Some(&verified.costs),
            "disabled or retained",
        ));
    }
    if request.domain != verified.domain {
        return Ok(fallback_response(
            request,
            Some(&verified.costs),
            "outside contract: domain mismatch",
        ));
    }

    let input_hash = sha256_hex(request.input.as_bytes());
    let matching: Vec<&Trace> = traces
        .iter()
        .filter(|trace| trace.input == input_hash)
        .collect();
    if matching.is_empty() {
        return Ok(fallback_response(
            request,
            Some(&verified.costs),
            "outside contract: unqualified input",
        ));
    }
    let expected_output = matching[0].output.clone();
    if matching.iter().any(|trace| trace.output != expected_output) {
        return Ok(fallback_response(
            request,
            Some(&verified.costs),
            "qualification mismatch: conflicting trace output",
        ));
    }

    let (js_host, js_cost) = fallback_host(request, Some(&verified.costs));
    let js_cost = js_cost.expect("validated manifest costs include both hosts");
    if request.sessions == 0 {
        return Ok(fallback_response(
            request,
            Some(&verified.costs),
            "placement: no sessions",
        ));
    }
    let native_cost = &verified.costs.native;
    let native_scaled = u128::from(native_cost.us)
        .saturating_add(u128::from(request.bridge_us))
        .saturating_mul(u128::from(request.sessions))
        .saturating_add(u128::from(request.compile_us));
    let js_scaled = u128::from(js_cost.us).saturating_mul(u128::from(request.sessions));
    let native_wins = match native_scaled.cmp(&js_scaled) {
        std::cmp::Ordering::Less => true,
        std::cmp::Ordering::Greater => false,
        std::cmp::Ordering::Equal => native_cost.kib <= js_cost.kib,
    };
    if !native_wins {
        return Ok(fallback_response(
            request,
            Some(&verified.costs),
            format!("placement: {js_host} has lower measured cost"),
        ));
    }

    // Prevent concurrent fork/exec from inheriting a still-open writer on
    // another staged executable (transient ETXTBSY on parallel launches).
    static STAGING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let staging = STAGING
        .lock()
        .map_err(|_| CliError::Abort("staging lock".into()))?;
    let (stage, staged_path) = stage_binary(&verified.worker_bytes)
        .map_err(|error| CliError::Abort(format!("staging failed: {error}")))?;
    let args: &[&str] = if verified.domain == ARITHMETIC {
        &["--batch"]
    } else {
        &[]
    };
    let stdout = match run_staged(&staged_path, args, request.input.as_bytes(), staging) {
        Ok(stdout) => stdout,
        Err(ExecError::Launch(error)) => {
            drop(stage);
            return Ok(fallback_response(
                request,
                Some(&verified.costs),
                format!("native launch failed: {error}"),
            ));
        }
        Err(ExecError::Aborted(error)) => {
            drop(stage);
            return Err(CliError::Abort(error));
        }
    };
    drop(stage);
    if sha256_hex(&stdout) != expected_output {
        return Err(CliError::Abort(
            "stdout pin mismatch after launch; no replay".into(),
        ));
    }
    let text = String::from_utf8(stdout)
        .map_err(|_| CliError::Abort("stdout encoding invalid after launch; no replay".into()))?;
    Ok(json!({
        "selected": "native",
        "reason": "placement: qualified native lowest measured cost",
        "stdout": text,
        "output_sha256": expected_output,
        "domain": verified.domain,
    }))
}

struct Stage {
    directory: PathBuf,
}

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}

fn stage_binary(bytes: &[u8]) -> Result<(Stage, PathBuf), String> {
    let id = NEXT_STAGE_ID.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let directory =
        std::env::temp_dir().join(format!("ozma-place-{}-{id}-{nanos}", std::process::id()));
    fs::create_dir(&directory).map_err(|error| error.to_string())?;
    #[cfg(unix)]
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))
        .map_err(|error| error.to_string())?;
    let path = directory.join("worker");
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|error| error.to_string())?;
    file.write_all(bytes).map_err(|error| error.to_string())?;
    file.flush().map_err(|error| error.to_string())?;
    drop(file);
    #[cfg(unix)]
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700))
        .map_err(|error| error.to_string())?;
    Ok((Stage { directory }, path))
}

enum ExecError {
    Launch(String),
    Aborted(String),
}

fn read_limited<R: Read + Send + 'static>(
    mut reader: R,
    limit: usize,
) -> thread::JoinHandle<io::Result<(Vec<u8>, bool)>> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        reader
            .by_ref()
            .take(limit as u64 + 1)
            .read_to_end(&mut bytes)?;
        let overflow = bytes.len() > limit;
        Ok((bytes, overflow))
    })
}

fn run_staged(
    path: &Path,
    args: &[&str],
    input: &[u8],
    staging: std::sync::MutexGuard<'_, ()>,
) -> Result<Vec<u8>, ExecError> {
    let mut command = Command::new(path);
    command
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|error| ExecError::Launch(error.to_string()))?;
    drop(staging);
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| ExecError::Aborted("missing stdin pipe".into()))?;
    let input = input.to_vec();
    let writer = thread::spawn(move || {
        let _ = stdin.write_all(&input);
        let _ = stdin.flush();
    });
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| ExecError::Aborted("missing stdout pipe".into()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| ExecError::Aborted("missing stderr pipe".into()))?;
    let stdout_reader = read_limited(stdout, MAX_OUTPUT_BYTES);
    let stderr_reader = read_limited(stderr, MAX_STDERR_BYTES);
    let deadline = Instant::now() + EXEC_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = writer.join();
                    let _ = stdout_reader.join();
                    let _ = stderr_reader.join();
                    return Err(ExecError::Aborted(
                        "native execution timed out; no replay".into(),
                    ));
                }
                thread::sleep(Duration::from_micros(250));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = writer.join();
                let _ = stdout_reader.join();
                let _ = stderr_reader.join();
                return Err(ExecError::Aborted(format!(
                    "native wait failed: {error}; no replay"
                )));
            }
        }
    };
    let _ = writer.join();
    let (stdout, stdout_overflow) = match stdout_reader.join() {
        Ok(Ok(value)) => value,
        _ => {
            return Err(ExecError::Aborted(
                "native stdout read failed; no replay".into(),
            ));
        }
    };
    let (stderr, _) = match stderr_reader.join() {
        Ok(Ok(value)) => value,
        _ => (Vec::new(), false),
    };
    if stdout_overflow {
        return Err(ExecError::Aborted(
            "native stdout exceeds budget; no replay".into(),
        ));
    }
    if !status.success() {
        let detail = String::from_utf8_lossy(&stderr);
        let detail: String = detail.chars().take(256).collect();
        return Err(ExecError::Aborted(format!(
            "native exited unsuccessfully ({status}): {detail}; no replay"
        )));
    }
    Ok(stdout)
}

fn read_request_stdin() -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    io::stdin()
        .lock()
        .take(MAX_REQUEST_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("failed to read request: {error}"))?;
    if bytes.len() > MAX_REQUEST_BYTES {
        return Err("stream budget: request too large".into());
    }
    Ok(bytes)
}

// Offline comparison of complete UI paths, separate from authorization of
// standalone binaries. A retained host can only use its own measured arms.
fn compare_ui(data: &[u8]) -> Res<Value> {
    let report: Value =
        serde_json::from_slice(data).map_err(|_| CliError::Reject("UI measurements".into()))?;
    if report["checks"]["all_passed"] != true
        || report["summary"]["abort_no_replay_after_failure"] != true
    {
        return reject("unqualified UI traces");
    }
    let mut result = json!({"authorized":false});
    for host in ["node", "bun"] {
        let reference = &report["arms"][format!("{host}-js")]["trace"];
        let mut costs = Vec::new();
        for mode in ["js", "retained-single", "retained-batch"] {
            let id = format!("{host}-{mode}");
            let arm = &report["arms"][&id];
            for key in ["display_sha256", "callback_sha256"] {
                if !reference[key].as_str().is_some_and(valid_sha256)
                    || arm["trace"][key] != reference[key]
                {
                    return reject("UI trace drift");
                }
            }
            let ms = arm["timing_ms"]["host_wall"]["median"]
                .as_f64()
                .filter(|x| *x > 0.0 && *x < 1e9)
                .ok_or_else(|| CliError::Reject("missing UI cost".into()))?;
            let kib = report["pss_kib"][&id]["multi_instance"]["median_total"]
                .as_f64()
                .filter(|x| *x > 0.0 && *x < 1e12)
                .ok_or_else(|| CliError::Reject("missing UI PSS".into()))?;
            costs.push(((ms * 1000.).round() as u64, kib as u64, mode));
        }
        result[host] = json!({"latency_first":costs.iter().min().unwrap().2,"memory_first":costs.iter().min_by_key(|(us,kib,_)|(*kib,*us)).unwrap().2});
    }
    Ok(result)
}

fn main() {
    let result = (|| -> Res<Value> {
        let mut args = std::env::args_os().skip(1);
        let directory = args.next().map(PathBuf::from).ok_or_else(|| {
            CliError::Reject("usage: place <directory> <reviewed-manifest-sha256>".into())
        })?;
        if directory == Path::new("--compare-ui") {
            return compare_ui(&read_request_stdin().map_err(CliError::Reject)?);
        }
        let pin = args
            .next()
            .ok_or_else(|| {
                CliError::Reject("usage: place <directory> <reviewed-manifest-sha256>".into())
            })?
            .into_string()
            .map_err(|_| CliError::Reject("reviewed pin is not UTF-8".into()))?;
        if args.next().is_some() {
            return reject("usage: place <directory> <reviewed-manifest-sha256>");
        }
        let request_bytes = read_request_stdin().map_err(CliError::Reject)?;
        let request = parse_request(&request_bytes).map_err(CliError::Reject)?;
        evaluate(&directory, &pin, &request)
    })();
    match result {
        Ok(value) => match serde_json::to_string(&value) {
            Ok(text) => println!("{text}"),
            Err(error) => {
                eprintln!("place: failed to encode response: {error}");
                std::process::exit(1);
            }
        },
        Err(CliError::Abort(message)) => {
            let reason = format!("abort: {message}");
            let response = json!({
                "selected": "native",
                "reason": reason,
                "error": message,
            });
            if let Ok(text) = serde_json::to_string(&response) {
                println!("{text}");
            }
            eprintln!("place: {message}");
            std::process::exit(1);
        }
        Err(CliError::Reject(message)) => {
            eprintln!("place: {message}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    static TEST_ID: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let id = TEST_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("place-test-{}-{id}", std::process::id()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    struct Fixture {
        dir: TempDir,
        pin: String,
        request: Value,
    }

    fn fixture(
        domain: &str,
        input: &str,
        output: &[u8],
        worker_script: &str,
        costs: Value,
    ) -> Fixture {
        let dir = TempDir::new();
        let app = b"// app\n";
        let worker = worker_script.as_bytes();
        let qualification = json!({
            "domain": domain,
            "source_sha256": sha256_hex(app),
            "worker_sha256": sha256_hex(worker),
            "traces": [{
                "input": sha256_hex(input.as_bytes()),
                "output": sha256_hex(output),
            }],
        });
        let qualification_bytes = serde_json::to_vec(&qualification).unwrap();
        fs::write(dir.0.join("app.js"), app).unwrap();
        fs::write(dir.0.join("worker"), worker).unwrap();
        fs::write(dir.0.join("qualification.json"), &qualification_bytes).unwrap();
        let manifest = json!({
            "schema": "ozma.execution/1",
            "domain": domain,
            "pins": {
                "app.js": sha256_hex(app),
                "worker": sha256_hex(worker),
                "qualification.json": sha256_hex(&qualification_bytes),
            },
            "costs": costs,
        });
        let manifest_bytes = serde_json::to_vec(&manifest).unwrap();
        fs::write(dir.0.join("manifest.json"), &manifest_bytes).unwrap();
        Fixture {
            pin: sha256_hex(&manifest_bytes),
            dir,
            request: json!({
                "domain": domain,
                "input": input,
                "enabled": true,
                "hosts": ["node", "bun"],
                "retained": false,
                "bridge_us": 0,
                "compile_us": 0,
                "sessions": 1,
            }),
        }
    }

    fn costs(node_us: u64, bun_us: u64, native_us: u64) -> Value {
        json!({
            "node": {"us": node_us, "kib": 1000},
            "bun": {"us": bun_us, "kib": 800},
            "native": {"us": native_us, "kib": 100},
        })
    }

    fn run(fixture: &Fixture) -> Value {
        let request = parse_request(&serde_json::to_vec(&fixture.request).unwrap()).unwrap();
        evaluate(&fixture.dir.0, &fixture.pin, &request).unwrap()
    }

    fn run_err(fixture: &Fixture) -> CliError {
        let request = parse_request(&serde_json::to_vec(&fixture.request).unwrap()).unwrap();
        evaluate(&fixture.dir.0, &fixture.pin, &request).unwrap_err()
    }

    #[test]
    fn arithmetic_uses_batch_and_returns_pinned_stdout() {
        let input = "{\"op\":\"add\",\"a\":1,\"b\":2}\n";
        let fixture = fixture(
            ARITHMETIC,
            input,
            input.as_bytes(),
            "#!/bin/sh\nif [ \"$1\" = \"--batch\" ]; then cat; else exit 9; fi\n",
            costs(100, 80, 10),
        );
        let reply = run(&fixture);
        assert_eq!(reply["selected"], "native");
        assert_eq!(reply["stdout"], input);
    }

    #[test]
    fn reducer_and_collection_pass_no_arguments() {
        for domain in [REDUCER, COLLECTION] {
            let input = "line\n";
            let fixture = fixture(
                domain,
                input,
                input.as_bytes(),
                "#!/bin/sh\nif [ \"$#\" -ne 0 ]; then exit 9; fi\ncat\n",
                costs(100, 80, 10),
            );
            let reply = run(&fixture);
            assert_eq!(reply["selected"], "native", "{reply}");
            assert_eq!(reply["stdout"], input);
        }
    }

    #[test]
    fn unqualified_input_falls_back_to_cheapest_host_with_memory_tiebreak() {
        let fixture = fixture(
            ARITHMETIC,
            "qualified\n",
            b"qualified\n",
            "#!/bin/sh\ncat\n",
            json!({
                "node": {"us": 50, "kib": 900},
                "bun": {"us": 50, "kib": 300},
                "native": {"us": 1, "kib": 1},
            }),
        );
        let mut fixture = fixture;
        fixture.request["input"] = json!("other\n");
        let reply = run(&fixture);
        assert_eq!(reply["selected"], "bun");
        assert!(reply["reason"]
            .as_str()
            .unwrap()
            .contains("outside contract"));
    }

    #[test]
    fn disabled_or_retained_never_executes_native() {
        let fixture = fixture(
            ARITHMETIC,
            "x\n",
            b"x\n",
            "#!/bin/sh\ncat\n",
            costs(100, 80, 10),
        );
        let mut fixture = fixture;
        fixture.request["enabled"] = json!(false);
        let reply = run(&fixture);
        assert_eq!(reply["selected"], "bun");
        assert!(reply["reason"]
            .as_str()
            .unwrap()
            .contains("disabled or retained"));

        fixture.request["enabled"] = json!(true);
        fixture.request["retained"] = json!(true);
        let reply = run(&fixture);
        assert_eq!(reply["selected"], "bun");
        assert!(reply["reason"]
            .as_str()
            .unwrap()
            .contains("disabled or retained"));
    }

    #[test]
    fn selection_charges_bridge_and_exact_amortized_compile() {
        let fixture = fixture(
            ARITHMETIC,
            "x\n",
            b"x\n",
            "#!/bin/sh\ncat\n",
            costs(100, 50, 10),
        );
        let mut fixture = fixture;
        fixture.request["bridge_us"] = json!(45);
        let reply = run(&fixture);
        assert_eq!(reply["selected"], "bun");
        assert!(reply["reason"].as_str().unwrap().contains("placement"));

        fixture.request["bridge_us"] = json!(0);
        fixture.request["compile_us"] = json!(401);
        fixture.request["sessions"] = json!(10);
        let reply = run(&fixture);
        assert_eq!(reply["selected"], "bun");

        fixture.request["compile_us"] = json!(400);
        let reply = run(&fixture);
        assert_eq!(reply["selected"], "native");
    }

    #[test]
    fn tampered_artifact_or_manifest_pin_falls_back() {
        let fixture = fixture(
            ARITHMETIC,
            "x\n",
            b"x\n",
            "#!/bin/sh\ncat\n",
            costs(100, 80, 10),
        );
        fs::write(fixture.dir.0.join("worker"), b"#!/bin/sh\necho wrong\n").unwrap();
        let reply = run(&fixture);
        assert_eq!(reply["selected"], "bun");
        assert!(reply["reason"].as_str().unwrap().contains("pin mismatch"));

        let mut fixture = fixture;
        fixture.pin = "0".repeat(64);
        let reply = run(&fixture);
        assert_eq!(reply["selected"], "node");
        assert!(reply["reason"]
            .as_str()
            .unwrap()
            .contains("manifest changed"));
    }

    #[test]
    fn qualification_internal_mismatch_falls_back() {
        let mut fixture = fixture(
            ARITHMETIC,
            "x\n",
            b"x\n",
            "#!/bin/sh\ncat\n",
            costs(100, 80, 10),
        );
        let mut qualification: Value =
            serde_json::from_slice(&fs::read(fixture.dir.0.join("qualification.json")).unwrap())
                .unwrap();
        qualification["worker_sha256"] = json!("1".repeat(64));
        let bytes = serde_json::to_vec(&qualification).unwrap();
        fs::write(fixture.dir.0.join("qualification.json"), &bytes).unwrap();
        let mut manifest: Value =
            serde_json::from_slice(&fs::read(fixture.dir.0.join("manifest.json")).unwrap())
                .unwrap();
        manifest["pins"]["qualification.json"] = json!(sha256_hex(&bytes));
        let manifest_bytes = serde_json::to_vec(&manifest).unwrap();
        fs::write(fixture.dir.0.join("manifest.json"), &manifest_bytes).unwrap();
        fixture.pin = sha256_hex(&manifest_bytes);
        let reply = run(&fixture);
        assert_eq!(reply["selected"], "bun");
        assert!(reply["reason"].as_str().unwrap().contains("qualification"));
    }

    #[test]
    fn post_launch_failure_aborts_and_does_not_replay() {
        let fixture = fixture(
            ARITHMETIC,
            "x\n",
            b"x\n",
            "#!/bin/sh\nexit 7\n",
            costs(100, 80, 10),
        );
        match run_err(&fixture) {
            CliError::Abort(message) => assert!(message.contains("no replay")),
            other => panic!("expected abort, got {other}"),
        }
    }

    #[test]
    fn stdout_pin_mismatch_aborts_when_native_passes_wrong_bytes() {
        let fixture = fixture(
            ARITHMETIC,
            "x\n",
            b"expected\n",
            "#!/bin/sh\nprintf 'different\\n'\n",
            costs(100, 80, 10),
        );
        match run_err(&fixture) {
            CliError::Abort(message) => assert!(message.contains("pin mismatch")),
            other => panic!("expected abort, got {other}"),
        }
    }

    #[test]
    fn launch_failure_before_execution_falls_back() {
        let fixture = fixture(
            ARITHMETIC,
            "x\n",
            b"x\n",
            "not an executable format\n",
            costs(100, 80, 10),
        );
        let reply = run(&fixture);
        assert_eq!(reply["selected"], "bun");
        assert!(reply["reason"].as_str().unwrap().contains("launch failed"));
    }

    #[test]
    fn request_validation_is_bounded_and_strict() {
        let base = json!({
            "domain": ARITHMETIC,
            "input": "x",
            "enabled": true,
            "hosts": ["node", "bun"],
            "retained": false,
            "bridge_us": 0,
            "compile_us": 0,
            "sessions": 1,
        });
        let mut bad = base.clone();
        bad["hosts"] = json!(["node", "python"]);
        assert!(parse_request(&serde_json::to_vec(&bad).unwrap()).is_err());
        let mut bad = base.clone();
        bad["sessions"] = json!(-1);
        assert!(parse_request(&serde_json::to_vec(&bad).unwrap()).is_err());
        let mut bad = base;
        bad["input"] = json!("x".repeat(MAX_INPUT_BYTES + 1));
        assert!(parse_request(&serde_json::to_vec(&bad).unwrap()).is_err());
    }
}
