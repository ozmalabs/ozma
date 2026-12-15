// SPDX-License-Identifier: AGPL-3.0-only
//! Shared fixtures for the B5 suites (event bus and RPC routing over the 25
//! generated capability manifests).
//!
//! Inputs are read-only and come from the main ozma checkout
//! (`$OZMA_B5_REPO`, default `../../../ozma` from this crate): the source
//! manifests under `capabilities/`, `core/core.json`, `local-policy.json`,
//! the overrides and contract schemas, and the A2 callback graph. Source
//! manifests carry no signatures; copies are signed at test time with the
//! A4 golden test key `pq-2025` (ML-DSA-65), the way
//! `manifest_gen.py --verify` does. Tests print `SKIP` and pass when the
//! inputs are absent.
#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use ozma_capability::capability::{Capability, Cx, EventDelivery, HandlerError, HttpRequest, HttpResponse, RpcRequest};
use ozma_capability::client::{CallOptions, CapabilityRuntime, CoreClient};
use ozma_capability::context::Publisher;
use ozma_capability::fault::{Fault, FaultError};
use ozma_capability::host::{CoreCall, CoreService, Host, HostConfig, Ticket};
use ozma_capability::manifest::{Manifest, ManifestDocument, Required, TopicRef};
use ozma_capability::scopes::Scope;
use ozma_capability::set::{CoreDescriptor, RoutePolicy};
use ozma_capability::signing::{sign_with_seed, ManifestKey, ManifestVerifier};
use ozma_capability::wire::Phase;
use serde_json::{json, Map, Value};

pub const CONTRACT_PREFIX: &str = "org.ozma.controller";
pub const KEY_ID: &str = "pq-2025";
pub const ALGORITHM: &str = "ml-dsa-65";

// ---------------------------------------------------------------------------
// Inputs

/// The main checkout holding the generated manifests and the A2 graph.
pub fn repo_dir() -> PathBuf {
    match std::env::var_os("OZMA_B5_REPO") {
        Some(p) => PathBuf::from(p),
        None => PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../ozma"),
    }
}

/// The A4 SDK worktree (golden vectors and the Python checker).
pub fn sdk_dir() -> PathBuf {
    match std::env::var_os("OZMA_B5_SDK") {
        Some(p) => PathBuf::from(p),
        None => PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../sdk-a47"),
    }
}

pub fn contract_of(cap: &str) -> String {
    format!("{CONTRACT_PREFIX}.{cap}")
}

/// Capability ID of a contract or topic under `org.ozma.controller.`.
pub fn owner_of(name: &str) -> Option<String> {
    name.strip_prefix("org.ozma.controller.")
        .map(|rest| rest.split('.').next().unwrap_or_default().to_string())
}

pub struct Inputs {
    pub repo: PathBuf,
    /// The 25 capability IDs, sorted.
    pub caps: Vec<String>,
    /// Source documents `{"schema", "manifest"}` (unsigned).
    pub sources: BTreeMap<String, Value>,
    /// `overrides.json` per capability and for `core`.
    pub overrides: BTreeMap<String, Value>,
    /// `$defs` of `contract.schema.json` per capability and for `core`
    /// (empty for `media`, which has only an inventory draft).
    pub defs: BTreeMap<String, Map<String, Value>>,
    pub core_json: Value,
    pub local_policy: Value,
    pub graph: Value,
    /// SHA-256 of every input file read, by path relative to the repo.
    pub digests: BTreeMap<String, String>,
}

fn read_json(path: &std::path::Path, digests: &mut BTreeMap<String, String>, repo: &std::path::Path) -> Value {
    use sha2::{Digest, Sha256};
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let hex: String = Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
    let rel = path.strip_prefix(repo).unwrap_or(path).display().to_string();
    digests.insert(rel, hex);
    serde_json::from_slice(&bytes).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// Load the inputs once per test binary; `None` (with a SKIP line) when absent.
pub fn inputs() -> Option<Arc<Inputs>> {
    static INPUTS: OnceLock<Option<Arc<Inputs>>> = OnceLock::new();
    INPUTS
        .get_or_init(|| {
            let repo = repo_dir();
            let caps_dir = repo.join("capabilities");
            let graph_path = repo.join("docs/controller-migration/callback-graph.json");
            if !caps_dir.join("core/core.json").exists() || !graph_path.exists() {
                eprintln!(
                    "SKIP: B5 inputs not found under {} (set OZMA_B5_REPO to the ozma checkout with capabilities/ and docs/controller-migration/)",
                    repo.display()
                );
                return None;
            }
            // A set written against a newer contract minor than this host
            // serves is not admissible here (revision 5, ABI 1.2: "a manifest
            // that uses a 1.2 field declares contract minor 2 and is not
            // admitted by a core serving less"). Skip rather than report a
            // schema error for fields this host does not know.
            let core_minor = std::fs::read_to_string(caps_dir.join("core/core.json"))
                .ok()
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                .and_then(|v| v["contract"]["minor"].as_u64())
                .unwrap_or(0);
            if core_minor > u64::from(ozma_capability::wire::ABI.minor) {
                eprintln!(
                    "SKIP: B5 inputs under {} are written against contract minor {core_minor}; this host serves {} (set OZMA_B5_REPO to a capability set this host serves)",
                    repo.display(),
                    ozma_capability::wire::ABI
                );
                return None;
            }
            let mut digests = BTreeMap::new();
            let mut caps: Vec<String> = std::fs::read_dir(&caps_dir)
                .unwrap()
                .filter_map(|e| e.ok())
                .filter(|e| e.path().join("manifest.json").exists() || e.path().join("manifest.draft.json").exists())
                .map(|e| e.file_name().to_string_lossy().to_string())
                .collect();
            caps.sort();
            let mut sources = BTreeMap::new();
            let mut overrides = BTreeMap::new();
            let mut defs = BTreeMap::new();
            for cap in caps.iter().map(String::as_str).chain(["core"]) {
                let dir = caps_dir.join(cap);
                if cap != "core" {
                    let file = if dir.join("manifest.json").exists() { "manifest.json" } else { "manifest.draft.json" };
                    sources.insert(cap.to_string(), read_json(&dir.join(file), &mut digests, &repo));
                }
                let ov = dir.join("overrides.json");
                overrides.insert(
                    cap.to_string(),
                    if ov.exists() { read_json(&ov, &mut digests, &repo) } else { json!({}) },
                );
                let schema = dir.join("contract.schema.json");
                let d = if schema.exists() {
                    read_json(&schema, &mut digests, &repo)["$defs"].as_object().cloned().unwrap_or_default()
                } else {
                    Map::new()
                };
                defs.insert(cap.to_string(), d);
            }
            let core_json = read_json(&caps_dir.join("core/core.json"), &mut digests, &repo);
            let local_policy = read_json(&caps_dir.join("local-policy.json"), &mut digests, &repo);
            let graph = read_json(&graph_path, &mut digests, &repo);
            Some(Arc::new(Inputs {
                repo,
                caps,
                sources,
                overrides,
                defs,
                core_json,
                local_policy,
                graph,
                digests,
            }))
        })
        .clone()
}

impl Inputs {
    pub fn manifest(&self, cap: &str) -> &Value {
        &self.sources[cap]["manifest"]
    }

    /// The core table: `core.json` as published. `CoreDescriptor` ignores
    /// its documentation keys (`$comment`, `routes`, `extension_points`, ...).
    pub fn core_table(&self) -> Value {
        self.core_json.clone()
    }

    pub fn core_descriptor(&self) -> CoreDescriptor {
        CoreDescriptor::from_value(&self.core_table()).expect("core table")
    }

    /// Local policy as published, every key checked by the set rules.
    pub fn route_policy(&self) -> RoutePolicy {
        RoutePolicy::from_value(&self.local_policy).expect("route policy")
    }

    pub fn core_topics(&self) -> Vec<String> {
        self.core_json["topics"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["topic"].as_str().unwrap().to_string())
            .collect()
    }

    /// Topics a capability (or `core`) publishes.
    pub fn publishes(&self, cap: &str) -> Vec<String> {
        if cap == "core" {
            return self.core_topics();
        }
        self.manifest(cap)["events"]["publish"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["topic"].as_str().unwrap().to_string())
            .collect()
    }

    pub fn subscriptions(&self, cap: &str) -> Vec<String> {
        self.manifest(cap)["events"]["subscribe"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["topic"].as_str().unwrap().to_string())
            .collect()
    }

    /// Capabilities whose subscriptions match `topic` (major 1), with the
    /// number of their subscriptions that match.
    pub fn subscribers_of(&self, topic: &str) -> BTreeMap<String, usize> {
        self.caps
            .iter()
            .filter_map(|c| {
                let n = self.subscriptions(c).iter().filter(|s| topic_matches(s, topic)).count();
                (n > 0).then(|| (c.clone(), n))
            })
            .collect()
    }

    pub fn requirement(&self, cap: &str, dep: &str) -> Option<&Value> {
        let contract = contract_of(dep);
        self.manifest(cap)["requires"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["contract"] == contract.as_str())
    }

    /// The provider (capability ID or `core`) of a contract.
    pub fn provider_of(&self, contract: &str) -> Option<String> {
        if contract == contract_of("core") {
            return Some("core".into());
        }
        self.caps.iter().find_map(|c| {
            self.manifest(c)["provides"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["contract"] == contract)
                .then(|| c.clone())
        })
    }

    /// RPC methods a provider declares in its contract schema.
    pub fn methods(&self, cap: &str) -> Vec<String> {
        let mut out: Vec<String> = self.defs[cap]
            .keys()
            .filter_map(|k| k.strip_prefix("rpc.").and_then(|k| k.strip_suffix(".request")).map(str::to_string))
            .collect();
        out.sort();
        out
    }

    /// Admission order for one-by-one admission: every provider and every
    /// publisher of an exact subscription before its dependents. `None` if
    /// those relations form a cycle.
    pub fn admission_order(&self) -> Result<Vec<String>, Vec<String>> {
        let mut deps: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for c in &self.caps {
            let mut d = BTreeSet::new();
            for r in self.manifest(c)["requires"].as_array().unwrap() {
                if let Some(p) = self.provider_of(r["contract"].as_str().unwrap()) {
                    if p != "core" {
                        d.insert(p);
                    }
                }
            }
            for s in self.subscriptions(c) {
                if s.ends_with(".*") {
                    continue;
                }
                if let Some(p) = self.caps.iter().find(|p| self.publishes(p).contains(&s)) {
                    if p != c {
                        d.insert(p.clone());
                    }
                }
            }
            deps.insert(c.clone(), d);
        }
        topo(&deps)
    }
}

/// Depth-first topological order; `Err(cycle)` on a cycle.
pub fn topo(deps: &BTreeMap<String, BTreeSet<String>>) -> Result<Vec<String>, Vec<String>> {
    fn visit(
        n: &str,
        deps: &BTreeMap<String, BTreeSet<String>>,
        state: &mut HashMap<String, u8>,
        path: &mut Vec<String>,
        out: &mut Vec<String>,
    ) -> Result<(), Vec<String>> {
        match state.get(n) {
            Some(2) => return Ok(()),
            Some(1) => {
                let start = path.iter().position(|p| p == n).unwrap_or(0);
                let mut cycle = path[start..].to_vec();
                cycle.push(n.to_string());
                return Err(cycle);
            }
            _ => {}
        }
        state.insert(n.to_string(), 1);
        path.push(n.to_string());
        for d in deps.get(n).into_iter().flatten() {
            visit(d, deps, state, path, out)?;
        }
        path.pop();
        state.insert(n.to_string(), 2);
        out.push(n.to_string());
        Ok(())
    }
    let mut state = HashMap::new();
    let mut out = Vec::new();
    for n in deps.keys() {
        visit(n, deps, &mut state, &mut Vec::new(), &mut out)?;
    }
    Ok(out)
}

/// The contract's topic rule, written independently of the host's matcher.
pub fn topic_matches(subscription: &str, topic: &str) -> bool {
    match subscription.strip_suffix(".*") {
        Some(prefix) => topic.len() > prefix.len() + 1 && topic.starts_with(prefix) && topic.as_bytes()[prefix.len()] == b'.',
        None => subscription == topic,
    }
}

// ---------------------------------------------------------------------------
// Signing

fn golden_key() -> Option<(Vec<u8>, Vec<u8>)> {
    let path = sdk_dir().join("conformance/golden/controller-capability-v1.json");
    let golden: Value = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
    let seed = hex(golden["test_keys"][KEY_ID]["seeds_hex"][0].as_str()?);
    let public = hex(golden["trust"][KEY_ID]["public_key_hex"].as_str()?);
    assert_eq!(golden["trust"][KEY_ID]["algorithm"], ALGORITHM);
    Some((seed, public))
}

fn hex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

/// A verifier under the contract's default crypto policy (`ml-dsa-65`, rule
/// `any`) trusting the golden `pq-2025` key.
pub fn verifier() -> ManifestVerifier {
    let (_, public) = golden_key().expect("golden vectors");
    ManifestVerifier::default_policy(&[ManifestKey {
        algorithm: ALGORITHM.into(),
        key_id: KEY_ID.into(),
        public_key: public,
    }])
    .unwrap()
}

/// Sign a source document (`{"schema", "manifest"}`) in Rust with the golden
/// `pq-2025` seed. The derived public key must equal the golden one.
pub fn sign_rust(source: &Value) -> ManifestDocument {
    let (seed, public) = golden_key().expect("golden vectors");
    let mut v = source.clone();
    v["signatures"] = json!([{"algorithm": ALGORITHM, "key_id": "placeholder", "signature": "00"}]);
    let mut doc = ManifestDocument::from_value(v).unwrap_or_else(|e| panic!("{}: {e}", source["manifest"]["id"]));
    doc.signatures.clear();
    let derived = sign_with_seed(&mut doc, ALGORITHM, KEY_ID, &seed).unwrap();
    assert_eq!(derived, public, "golden pq-2025 seed derives the golden public key");
    ManifestDocument::from_value(doc.to_value()).unwrap()
}

pub fn python() -> String {
    std::env::var("OZMA_B5_PYTHON").unwrap_or_else(|_| "python3".into())
}

/// Run the Python helper (the A4 reference checker) with a JSON request.
pub fn run_python(request: &Value) -> Result<Value, String> {
    use std::io::Write;
    // `ozma-capability` (or a sibling crate including these suites, C7).
    let helper = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../ozma-capability/tests/b5_support/a4_checker.py");
    let tool = sdk_dir().join("tools/controller_capability.py");
    if !tool.exists() {
        return Err(format!("{} not found", tool.display()));
    }
    let mut child = std::process::Command::new(python())
        .arg(&helper)
        .arg(&tool)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("{}: {e}", python()))?;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(request).unwrap())
        .map_err(|e| e.to_string())?;
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).to_string());
    }
    serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())
}

/// How the signed copies were made.
pub struct Signed {
    pub docs: BTreeMap<String, ManifestDocument>,
    /// `python` (the A4 checker's `sign`, exactly as `manifest_gen.py
    /// --verify`) or `rust` (fallback when Python is unavailable).
    pub signer: &'static str,
    /// Per capability: the Python checker's `admit` verdict on its copy.
    pub python_admit: BTreeMap<String, String>,
}

/// Signed copies of all 25 manifests, made once per test binary.
pub fn signed() -> Option<Arc<Signed>> {
    static SIGNED: OnceLock<Option<Arc<Signed>>> = OnceLock::new();
    SIGNED
        .get_or_init(|| {
            let inputs = inputs()?;
            golden_key().or_else(|| {
                eprintln!("SKIP: A4 golden vectors not found under {}", sdk_dir().display());
                None
            })?;
            let request = json!({"op": "sign", "docs": inputs.sources});
            match run_python(&request) {
                Ok(resp) => {
                    let mut docs = BTreeMap::new();
                    let mut python_admit = BTreeMap::new();
                    for (cap, d) in resp["docs"].as_object().unwrap() {
                        docs.insert(cap.clone(), ManifestDocument::from_value(d.clone()).unwrap());
                        python_admit.insert(cap.clone(), resp["admit"][cap].as_str().unwrap_or("?").to_string());
                    }
                    Some(Arc::new(Signed { docs, signer: "python", python_admit }))
                }
                Err(e) => {
                    eprintln!("NOTE: Python A4 checker unavailable ({e}); signing in Rust");
                    let docs = inputs.sources.iter().map(|(c, s)| (c.clone(), sign_rust(s))).collect();
                    Some(Arc::new(Signed { docs, signer: "rust", python_admit: BTreeMap::new() }))
                }
            }
        })
        .clone()
}

// ---------------------------------------------------------------------------
// Schemas: validation and schema-valid samples

pub struct Schemas {
    defs: BTreeMap<String, Arc<Map<String, Value>>>,
    cache: Mutex<HashMap<(String, String), Arc<jsonschema::Validator>>>,
}

impl Schemas {
    pub fn new(inputs: &Inputs) -> Arc<Self> {
        Arc::new(Self {
            defs: inputs.defs.iter().map(|(k, v)| (k.clone(), Arc::new(v.clone()))).collect(),
            cache: Mutex::new(HashMap::new()),
        })
    }

    pub fn has(&self, cap: &str, def: &str) -> bool {
        self.defs.get(cap).is_some_and(|d| d.contains_key(def))
    }

    fn validator(&self, cap: &str, def: &str) -> Option<Arc<jsonschema::Validator>> {
        if !self.has(cap, def) {
            return None;
        }
        let key = (cap.to_string(), def.to_string());
        if let Some(v) = self.cache.lock().unwrap().get(&key) {
            return Some(v.clone());
        }
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": Value::Object((*self.defs[cap]).clone()),
            "$ref": format!("#/$defs/{}", def.replace('~', "~0").replace('/', "~1")),
        });
        let v = Arc::new(jsonschema::validator_for(&schema).unwrap_or_else(|e| panic!("{cap} {def}: {e}")));
        self.cache.lock().unwrap().insert(key, v.clone());
        Some(v)
    }

    /// `None` when the schema has no such definition.
    pub fn check(&self, cap: &str, def: &str, value: &Value) -> Option<Result<(), String>> {
        let v = self.validator(cap, def)?;
        Some(v.validate(value).map_err(|e| e.to_string()))
    }

    /// A small instance of a definition, checked against it.
    pub fn sample(&self, cap: &str, def: &str) -> Option<Value> {
        let defs = self.defs.get(cap)?;
        let schema = defs.get(def)?;
        Some(sample(schema, defs, 0))
    }
}

/// A minimal instance of a JSON schema (the subset the contract schemas use).
pub fn sample(schema: &Value, defs: &Map<String, Value>, depth: usize) -> Value {
    let Some(s) = schema.as_object() else {
        return json!({});
    };
    if depth > 24 {
        return Value::Null;
    }
    if let Some(c) = s.get("const") {
        return c.clone();
    }
    if let Some(e) = s.get("enum").and_then(Value::as_array).and_then(|e| e.first()) {
        return e.clone();
    }
    if let Some(r) = s.get("$ref").and_then(Value::as_str) {
        let name = r.trim_start_matches("#/$defs/").replace("~1", "/").replace("~0", "~");
        return defs.get(&name).map(|d| sample(d, defs, depth + 1)).unwrap_or(Value::Null);
    }
    // An object with its own properties whose oneOf/anyOf branches only
    // add `required` (a request that is inline or streamed): sample the
    // object with the first branch's requirements.
    if s.contains_key("properties") {
        for k in ["oneOf", "anyOf"] {
            if let Some(first) = s.get(k).and_then(Value::as_array).and_then(|b| b.first()) {
                let mut base = s.clone();
                base.remove("oneOf");
                base.remove("anyOf");
                let mut required: Vec<Value> = base.get("required").and_then(Value::as_array).cloned().unwrap_or_default();
                required.extend(first.get("required").and_then(Value::as_array).cloned().unwrap_or_default());
                base.insert("required".into(), Value::Array(required));
                return sample(&Value::Object(base), defs, depth + 1);
            }
        }
    }
    for k in ["anyOf", "oneOf"] {
        if let Some(branches) = s.get(k).and_then(Value::as_array) {
            // Prefer a non-null branch.
            let pick = branches.iter().find(|b| b.get("type") != Some(&json!("null"))).or(branches.first());
            return pick.map(|b| sample(b, defs, depth + 1)).unwrap_or(Value::Null);
        }
    }
    if let Some(all) = s.get("allOf").and_then(Value::as_array) {
        let mut out = Map::new();
        for b in all {
            if let Value::Object(m) = sample(b, defs, depth + 1) {
                out.extend(m);
            }
        }
        return Value::Object(out);
    }
    let ty = match s.get("type") {
        Some(Value::String(t)) => t.clone(),
        Some(Value::Array(ts)) => ts
            .iter()
            .filter_map(Value::as_str)
            .find(|t| *t != "null")
            .or_else(|| ts.first().and_then(Value::as_str))
            .unwrap_or("null")
            .to_string(),
        _ if s.contains_key("properties") => "object".into(),
        _ if s.contains_key("items") || s.contains_key("prefixItems") => "array".into(),
        _ => return json!({}),
    };
    match ty.as_str() {
        "object" => {
            let mut out = Map::new();
            let props = s.get("properties").and_then(Value::as_object);
            for r in s.get("required").and_then(Value::as_array).into_iter().flatten() {
                let Some(name) = r.as_str() else { continue };
                let sub = props
                    .and_then(|p| p.get(name))
                    .or_else(|| s.get("additionalProperties").filter(|a| a.is_object()))
                    .cloned()
                    .unwrap_or(json!({}));
                out.insert(name.to_string(), sample(&sub, defs, depth + 1));
            }
            let min = s.get("minProperties").and_then(Value::as_u64).unwrap_or(0) as usize;
            if out.len() < min {
                if let Some(p) = props {
                    for (k, v) in p {
                        if out.len() >= min {
                            break;
                        }
                        out.entry(k.clone()).or_insert_with(|| sample(v, defs, depth + 1));
                    }
                }
            }
            Value::Object(out)
        }
        "array" => {
            let min = s.get("minItems").and_then(Value::as_u64).unwrap_or(0) as usize;
            let mut out: Vec<Value> = s
                .get("prefixItems")
                .and_then(Value::as_array)
                .map(|p| p.iter().map(|x| sample(x, defs, depth + 1)).collect())
                .unwrap_or_default();
            let item = s.get("items").cloned().unwrap_or(json!({}));
            while out.len() < min {
                out.push(sample(&item, defs, depth + 1));
            }
            Value::Array(out)
        }
        "string" => Value::String(sample_string(s)),
        "integer" => {
            let lo = s.get("minimum").and_then(Value::as_i64).unwrap_or(0);
            let lo = s.get("exclusiveMinimum").and_then(Value::as_i64).map_or(lo, |x| lo.max(x + 1));
            let hi = s.get("maximum").and_then(Value::as_i64).unwrap_or(i64::MAX);
            json!(lo.max(0).min(hi).max(lo))
        }
        "number" => {
            let lo = s.get("minimum").and_then(Value::as_f64).unwrap_or(0.0);
            let hi = s.get("maximum").and_then(Value::as_f64).unwrap_or(f64::MAX);
            let v = lo.max(0.0).min(hi).max(lo);
            if v.fract() == 0.0 && v.abs() < 1e15 {
                json!(v as i64)
            } else {
                json!(v)
            }
        }
        "boolean" => json!(false),
        _ => Value::Null,
    }
}

fn sample_string(s: &Map<String, Value>) -> String {
    let min = s.get("minLength").and_then(Value::as_u64).unwrap_or(0) as usize;
    let max = s.get("maxLength").and_then(Value::as_u64).unwrap_or(u64::MAX) as usize;
    if s.get("format").and_then(Value::as_str) == Some("uri") {
        return "https://example.invalid/b5".into();
    }
    let pad = |base: &str| {
        let mut out = base.to_string();
        while out.chars().count() < min {
            out.push('a');
        }
        out
    };
    let mut candidates = vec![
        pad("b5"),
        pad("/b5"),
        pad("b5.x"),
        "aaaaaaaaaaaaaaaa".to_string(),
        pad("b5-x_1"),
        pad("a"),
        // 32 hex digits (Jellyfin item IDs).
        "0123456789abcdef0123456789abcdef".to_string(),
        "2024".to_string(),
        String::new(),
    ];
    // Literal alternatives of a `^(a|b|...)$` pattern.
    if let Some(body) = s
        .get("pattern")
        .and_then(Value::as_str)
        .and_then(|p| p.strip_prefix("^("))
        .and_then(|p| p.strip_suffix(")$"))
    {
        candidates.extend(
            body.split('|')
                .filter(|a| !a.is_empty() && a.chars().all(|c| c.is_ascii_alphanumeric() || "_-:".contains(c)))
                .map(str::to_string),
        );
    }
    let mut check = Map::new();
    check.insert("type".into(), json!("string"));
    for k in ["pattern", "minLength", "maxLength"] {
        if let Some(v) = s.get(k) {
            check.insert(k.into(), v.clone());
        }
    }
    let check = Value::Object(check);
    candidates
        .iter()
        .find(|c| c.chars().count() <= max && jsonschema::is_valid(&check, &json!(c)))
        .cloned()
        .unwrap_or_else(|| pad("b5"))
}

// ---------------------------------------------------------------------------
// Recording stubs

#[derive(Debug, Clone)]
pub struct RpcSeen {
    pub provider: String,
    pub tag: String,
    pub caller: String,
    pub caller_generation: u64,
    pub contract: String,
    pub method: String,
    pub request_id: String,
    /// `None` when the provider has no request schema for the method.
    pub args_valid: Option<Result<(), String>>,
    pub principal: Option<String>,
    pub scopes: Option<Vec<Scope>>,
    pub session: Option<String>,
}

#[derive(Debug, Clone)]
pub struct EventSeen {
    pub subscriber: String,
    pub tag: String,
    pub topic: String,
    /// `core` or `<capability>@<generation>`.
    pub publisher: String,
    pub seq: u64,
    pub dropped: Option<u64>,
    pub data: Map<String, Value>,
    pub data_valid: Option<Result<(), String>>,
}

#[derive(Default)]
pub struct Recorder {
    pub rpc: Mutex<Vec<RpcSeen>>,
    /// Calls the core itself made to a capability (a real core's extension
    /// callbacks, C7/INT-2, e.g. `edge.host_route` claims asked at
    /// registration). Kept apart: they are not a capability's call.
    pub core_callbacks: Mutex<Vec<RpcSeen>>,
    pub events: Mutex<Vec<EventSeen>>,
    pub notify: tokio::sync::Notify,
}

impl Recorder {
    pub fn clear(&self) {
        self.rpc.lock().unwrap().clear();
        self.events.lock().unwrap().clear();
    }

    pub fn rpc_snapshot(&self) -> Vec<RpcSeen> {
        self.rpc.lock().unwrap().clone()
    }

    pub fn events_snapshot(&self) -> Vec<EventSeen> {
        self.events.lock().unwrap().clone()
    }

    /// Wait until `done` holds over the recorded events, or the timeout.
    pub async fn wait_events(&self, timeout: Duration, done: impl Fn(&[EventSeen]) -> bool) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let notified = self.notify.notified();
            if done(&self.events.lock().unwrap()) {
                return true;
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return done(&self.events.lock().unwrap());
            }
        }
    }
}

/// A call a stub makes while handling a request (for `on_behalf_of` tests).
#[derive(Debug, Clone)]
pub struct CallSpec {
    pub contract: String,
    pub method: String,
    pub args: Value,
    pub on_behalf_of: bool,
}

/// Results of the calls a stub made under a plan, by label.
pub type PlanResults = Arc<Mutex<Vec<(String, Result<Value, Fault>)>>>;

pub struct Stub {
    pub id: String,
    pub tag: String,
    schemas: Arc<Schemas>,
    rec: Arc<Recorder>,
    pub core: Mutex<Option<CoreClient>>,
    /// Delay per incoming rpc, consumed in order (ms).
    pub delays: Mutex<VecDeque<u64>>,
    /// While handling an http request: calls to make.
    pub http_plan: Mutex<Vec<CallSpec>>,
    /// After answering an http request: one call naming it (late).
    pub http_late: Mutex<Option<CallSpec>>,
    /// While handling a delegated rpc: calls to make on behalf of it.
    pub rpc_plan: Mutex<Vec<CallSpec>>,
    /// While handling an event: calls naming the event delivery.
    pub event_plan: Mutex<Vec<CallSpec>>,
    pub results: PlanResults,
}

impl Stub {
    pub fn new(id: &str, tag: &str, schemas: Arc<Schemas>, rec: Arc<Recorder>) -> Arc<Self> {
        Arc::new(Self {
            id: id.into(),
            tag: tag.into(),
            schemas,
            rec,
            core: Mutex::new(None),
            delays: Mutex::new(VecDeque::new()),
            http_plan: Mutex::new(Vec::new()),
            http_late: Mutex::new(None),
            rpc_plan: Mutex::new(Vec::new()),
            event_plan: Mutex::new(Vec::new()),
            results: Arc::new(Mutex::new(Vec::new())),
        })
    }

    pub fn client(&self) -> CoreClient {
        self.core.lock().unwrap().clone().expect("stub bound")
    }

    async fn run(&self, label: &str, spec: &CallSpec, request_id: &str, core: &CoreClient) {
        run_call(&self.results, label, spec, request_id, core).await;
    }
}

fn publisher_name(p: &Publisher) -> String {
    match p {
        Publisher::Core(_) => "core".into(),
        Publisher::Capability(c) => format!("{}@{}", c.capability, c.generation),
    }
}

#[async_trait]
impl Capability for Stub {
    async fn lifecycle(&self, _phase: Phase, cx: &Cx) -> Result<Option<String>, HandlerError> {
        let mut core = self.core.lock().unwrap();
        if core.is_none() {
            *core = Some(cx.core.clone());
        }
        Ok(None)
    }

    async fn http(&self, request: HttpRequest, cx: Cx) -> Result<HttpResponse, HandlerError> {
        let plan = self.http_plan.lock().unwrap().clone();
        for (i, spec) in plan.iter().enumerate() {
            self.run(&format!("http#{i}"), spec, &cx.request_id, &cx.core).await;
        }
        if let Some(spec) = self.http_late.lock().unwrap().clone() {
            let core = cx.core.clone();
            let rid = cx.request_id.clone();
            let results = self.results.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(100)).await;
                run_call(&results, "http-late", &spec, &rid, &core).await;
            });
        }
        Ok(HttpResponse::json(200, &json!({
            "capability": self.id,
            "tag": self.tag,
            "route": request.route,
            "principal": request.context.principal.as_ref().map(|p| p.id.as_wire().to_string()),
        })))
    }

    async fn rpc(&self, request: RpcRequest, cx: Cx) -> Result<Value, HandlerError> {
        let defs_cap = self.id.as_str();
        let args = Value::Object(request.args.clone());
        let args_valid = self.schemas.check(defs_cap, &format!("rpc.{}.request", request.method), &args);
        let from_core = request.context.caller.capability == "core";
        let seen = RpcSeen {
            provider: self.id.clone(),
            tag: self.tag.clone(),
            caller: request.context.caller.capability.clone(),
            caller_generation: request.context.caller.generation,
            contract: request.contract.clone(),
            method: request.method.clone(),
            request_id: cx.request_id.clone(),
            args_valid,
            principal: request.context.principal.as_ref().map(|p| p.id.as_wire().to_string()),
            scopes: request.context.scopes.clone(),
            session: request.context.session.as_ref().map(|s| s.as_wire().to_string()),
        };
        if from_core {
            // A real core's own callback: answer the sample, run no plan.
            self.rec.core_callbacks.lock().unwrap().push(seen);
        } else {
            self.rec.rpc.lock().unwrap().push(seen);
        }
        self.rec.notify.notify_waiters();
        let plan = if from_core { Vec::new() } else { self.rpc_plan.lock().unwrap().clone() };
        for (i, spec) in plan.iter().enumerate() {
            self.run(&format!("rpc#{i}"), spec, &cx.request_id, &cx.core).await;
        }
        let delay = self.delays.lock().unwrap().pop_front();
        if let Some(ms) = delay {
            tokio::time::sleep(Duration::from_millis(ms)).await;
        }
        match self.schemas.sample(defs_cap, &format!("rpc.{}.response", request.method)) {
            Some(v) => Ok(v),
            // Media has no contract schema yet (inventory draft): answer any method.
            None if self.schemas.defs.get(defs_cap).is_none_or(|d| d.is_empty()) => {
                Ok(json!({"echo": request.method, "args": request.args}))
            }
            None => Err(FaultError::new(Fault::Unsupported, format!("{} has no method {}", self.id, request.method)).into()),
        }
    }

    async fn event(&self, event: EventDelivery, cx: Cx) -> Result<(), HandlerError> {
        let owner = owner_of(&event.topic).unwrap_or_default();
        let data_valid = self.schemas.check(&owner, &format!("event.{}", event.topic), &Value::Object(event.data.clone()));
        self.rec.events.lock().unwrap().push(EventSeen {
            subscriber: self.id.clone(),
            tag: self.tag.clone(),
            topic: event.topic.clone(),
            publisher: publisher_name(&event.context.publisher),
            seq: event.context.seq,
            dropped: event.context.dropped,
            data: event.data.clone(),
            data_valid,
        });
        self.rec.notify.notify_waiters();
        let plan = self.event_plan.lock().unwrap().clone();
        for (i, spec) in plan.iter().enumerate() {
            self.run(&format!("event#{i}"), spec, &cx.request_id, &cx.core).await;
        }
        Ok(())
    }
}

async fn run_call(results: &PlanResults, label: &str, spec: &CallSpec, request_id: &str, core: &CoreClient) {
    let options = CallOptions {
        on_behalf_of: spec.on_behalf_of.then(|| request_id.to_string()),
        ..Default::default()
    };
    let r = core
        .call_with(&spec.contract, 1, &spec.method, spec.args.clone(), options)
        .await
        .map(|(v, _)| v)
        .map_err(|e| e.fault);
    results.lock().unwrap().push((label.to_string(), r));
}

/// The core's contract, stubbed: schema-checked arguments, schema-valid
/// answers, every call recorded with its delegated authority.
///
/// With a real core (`real`, C7: the suites included by
/// `ozma-controller/tests/b5_real_core.rs`, built with `cfg(b5_real_core)`),
/// every call goes to the integrated core first. Its answer is passed on
/// when it is schema-valid under the input set's contract; otherwise (a
/// fault, or an answer in a newer contract minor's shape) the stub's sample
/// stands in, so the routing assertions keep their meaning, and the real
/// outcome is recorded in [`RealCoreOutcome`] for the report.
pub struct CoreStub {
    schemas: Arc<Schemas>,
    rec: Arc<Recorder>,
    real: Option<Arc<dyn CoreService>>,
}

/// What the real core answered one call (B5 against the real core, C7).
#[derive(Debug, Clone)]
pub struct RealCoreOutcome {
    pub caller: String,
    pub method: String,
    pub args_valid: Option<Result<(), String>>,
    /// `ok`, `ok-newer-shape` or the fault name.
    pub outcome: String,
    pub passed_on: bool,
}

pub static REAL_CORE_OUTCOMES: Mutex<Vec<RealCoreOutcome>> = Mutex::new(Vec::new());

/// The real core for this test binary, if it has one.
#[cfg(b5_real_core)]
fn real_core(host_cell: Arc<OnceLock<Host>>) -> Option<Arc<dyn CoreService>> {
    Some(crate::real_core(host_cell))
}

#[cfg(not(b5_real_core))]
fn real_core(_host_cell: Arc<OnceLock<Host>>) -> Option<Arc<dyn CoreService>> {
    None
}

#[async_trait]
impl CoreService for CoreStub {
    async fn call(&self, call: CoreCall) -> Result<Value, FaultError> {
        let args = Value::Object(call.args.clone());
        let args_valid = self.schemas.check("core", &format!("rpc.{}.request", call.method), &args);
        self.rec.rpc.lock().unwrap().push(RpcSeen {
            provider: "core".into(),
            tag: "core".into(),
            caller: call.caller.capability.clone(),
            caller_generation: call.caller.generation,
            contract: call.contract.clone(),
            method: call.method.clone(),
            request_id: String::new(),
            args_valid,
            principal: call.delegated.as_ref().map(|d| d.principal.id.as_wire().to_string()),
            scopes: call.delegated.as_ref().map(|d| d.scopes.clone()),
            session: call.delegated.as_ref().and_then(|d| d.session.as_ref().map(|s| s.as_wire().to_string())),
        });
        self.rec.notify.notify_waiters();
        let sample = self
            .schemas
            .sample("core", &format!("rpc.{}.response", call.method))
            .ok_or_else(|| FaultError::new(Fault::Unsupported, format!("core has no method {}", call.method)));
        let Some(real) = &self.real else { return sample };
        let caller = call.caller.capability.clone();
        let method = call.method.clone();
        let args_valid = self.schemas.check("core", &format!("rpc.{method}.request"), &args);
        let r = real.call(call).await;
        let (outcome, passed) = match &r {
            Ok(v) => match self.schemas.check("core", &format!("rpc.{method}.response"), v) {
                Some(Ok(())) | None => ("ok".to_string(), true),
                Some(Err(_)) => ("ok-newer-shape".to_string(), false),
            },
            Err(e) => (ozma_capability::fault::fault_name(e.fault).to_string(), false),
        };
        {
            let mut all = REAL_CORE_OUTCOMES.lock().unwrap();
            all.push(RealCoreOutcome { caller, method, args_valid, outcome, passed_on: passed });
            let rows: Vec<Value> = all
                .iter()
                .map(|o| json!({"caller": o.caller, "method": o.method, "args_valid": o.args_valid.as_ref().map(|r| r.is_ok()),
                                "outcome": o.outcome, "passed_on": o.passed_on}))
                .collect();
            let name = format!("real-core-{}", module_path!().replace("::", "-"));
            let path = results_dir().join(format!("{name}.json"));
            let _ = std::fs::write(&path, serde_json::to_vec_pretty(&json!({"calls": rows})).unwrap());
        }
        if passed {
            r
        } else {
            sample
        }
    }
}

// ---------------------------------------------------------------------------
// The full set in one host

/// Edits a source manifest (by capability ID) before it is signed.
pub type Patch = Box<dyn Fn(&str, &mut Value) + Send + Sync>;

/// Make a manifest's hot updates overlap (ABI 1.1 `overlap: allow` on every
/// lease that would forbid it), so a suite can exercise the overlapping
/// update and its generation fencing; the hand-off has its own tests.
pub fn allow_overlap(m: &mut Value) {
    if m["contract"]["minor"].as_u64().unwrap_or(0) < 1 {
        m["contract"]["minor"] = json!(1);
    }
    for r in m["resources"].as_array_mut().into_iter().flatten() {
        let forbidding = ["storage", "device", "port", "host-network", "host-service"].contains(&r["kind"].as_str().unwrap_or(""));
        if r["use"] == "exclusive" && forbidding {
            r["overlap"] = json!("allow");
        }
    }
}

pub struct Options {
    pub event_queue: usize,
    /// Patch a source manifest before signing (re-signed in Rust).
    pub patch: Option<Patch>,
    /// Capability IDs not to attach and activate (admitted only).
    pub skip_attach: BTreeSet<String>,
}

impl Default for Options {
    fn default() -> Self {
        Self { event_queue: 256, patch: None, skip_attach: BTreeSet::new() }
    }
}

pub struct Fixture {
    pub inputs: Arc<Inputs>,
    pub host: Host,
    pub schemas: Arc<Schemas>,
    pub rec: Arc<Recorder>,
    pub stubs: BTreeMap<String, Arc<Stub>>,
    pub tickets: BTreeMap<String, Ticket>,
    pub docs: BTreeMap<String, ManifestDocument>,
    pub order: Vec<String>,
}

/// The manifest the capability side of a stub runs with: the admitted one
/// with every requirement widened to all methods, every other contract
/// required, and every topic (plus a sentinel) publishable. The stub's SDK
/// then refuses nothing locally, so every denial seen comes from the host.
pub fn widened(m: &Manifest, inputs: &Inputs) -> Manifest {
    let mut w = m.clone();
    for r in &mut w.requires {
        r.methods = None;
    }
    let mut contracts: Vec<String> = vec![contract_of("core")];
    contracts.extend(inputs.caps.iter().map(|c| contract_of(c)));
    for c in contracts {
        if !w.requires.iter().any(|r| r.contract == c) && !m.provides_contract(&c, 1) {
            w.requires.push(Required { contract: c, major: 1, min_minor: 0, methods: None });
        }
    }
    let mut topics: Vec<String> = inputs.core_topics();
    for c in &inputs.caps {
        topics.extend(inputs.publishes(c));
    }
    topics.push(sentinel_topic(&m.id));
    for t in topics {
        if !w.publishes(&t, 1) {
            w.events.publish.push(TopicRef { topic: t, major: 1 });
        }
    }
    w
}

pub fn sentinel_topic(cap: &str) -> String {
    format!("{}.b5.undeclared", contract_of(cap))
}

impl Fixture {
    pub async fn load(options: Options) -> Option<Fixture> {
        let inputs = inputs()?;
        let signed = signed()?;
        let schemas = Schemas::new(&inputs);
        let rec = Arc::new(Recorder::default());
        let mut config = HostConfig::new(inputs.core_descriptor());
        config.route_policy = inputs.route_policy();
        config.event_queue = options.event_queue;
        let host_cell = Arc::new(OnceLock::new());
        let real = real_core(host_cell.clone());
        let host = Host::new(config, verifier(), Arc::new(CoreStub { schemas: schemas.clone(), rec: rec.clone(), real }));
        let _ = host_cell.set(host.clone());
        let order = inputs.admission_order().expect("admission order");
        let mut docs = BTreeMap::new();
        let mut tickets = BTreeMap::new();
        let mut stubs = BTreeMap::new();
        for cap in &order {
            let doc = match &options.patch {
                Some(patch) => {
                    let mut src = inputs.sources[cap].clone();
                    let before = src.clone();
                    patch(cap, &mut src["manifest"]);
                    if src == before { signed.docs[cap].clone() } else { sign_rust(&src) }
                }
                None => signed.docs[cap].clone(),
            };
            let ticket = host.admit(&doc).unwrap_or_else(|e| panic!("admit {cap}: {e}"));
            if !options.skip_attach.contains(cap) {
                let stub = Stub::new(cap, &format!("{cap}@{}", ticket.generation), schemas.clone(), rec.clone());
                attach(&host, &inputs, &ticket, stub.clone());
                host.activate(&ticket).await.unwrap_or_else(|e| panic!("activate {cap}: {e}"));
                stubs.insert(cap.clone(), stub);
            }
            docs.insert(cap.clone(), doc);
            tickets.insert(cap.clone(), ticket);
        }
        Some(Fixture { inputs, host, schemas, rec, stubs, tickets, docs, order })
    }

    pub fn client(&self, cap: &str) -> CoreClient {
        self.stubs[cap].client()
    }

    /// Sign a new version of a capability's manifest (for a hot update).
    pub fn next_version(&self, cap: &str, version: &str, patch: impl Fn(&mut Value)) -> ManifestDocument {
        let mut src = self.inputs.sources[cap].clone();
        src["manifest"]["version"] = json!(version);
        patch(&mut src["manifest"]);
        sign_rust(&src)
    }
}

/// Attach a stub to an admitted generation with the widened manifest.
pub fn attach(host: &Host, inputs: &Inputs, ticket: &Ticket, stub: Arc<Stub>) {
    let runtime = CapabilityRuntime::with_rules(
        Arc::new(widened(&ticket.manifest, inputs)),
        stub,
        host.config().rules.clone(),
    );
    host.attach_runtime(ticket, runtime);
}

/// Where the suites leave machine-readable results for the report.
pub fn results_dir() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("b5");
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

pub fn write_result(name: &str, value: &Value) {
    let path = results_dir().join(format!("{name}.json"));
    std::fs::write(&path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
    eprintln!("B5 result written to {}", path.display());
}

pub fn init_tracing() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "error".into()))
        .with_test_writer()
        .try_init();
}
