// SPDX-License-Identifier: AGPL-3.0-only
//! Test support: a mock core implementing the core methods mesh-connect
//! requires (`nodes.list`, `nodes.get`, `settings.get`, `secrets.open`,
//! `secrets.seal`, `secrets.unseal`, `identity.public_keys`, `identity.sign`
//! with the C4 domain and the proposed X.509 domains, the proposed
//! `identity.rotate_mesh_ca` and `identity.set_mesh_ca_overlap`,
//! `extensions.register`), a fake Ozma Connect and a fake peer controller,
//! consumer probes, and a host with mesh-connect attached in process or as a
//! process. Adapted from ozma-observability's tests/support (fake server,
//! signing, probes, schema subset).
#![allow(dead_code)]

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use bytes::Bytes;
use http_body_util::BodyExt;
use ozma_capability::context::{AuthMethod, Principal, PrincipalId, PrincipalKind};
use ozma_capability::fault::{error_body, http_status, Fault, FaultError};
use ozma_capability::host::{Authenticated, CallBody, CoreCall, CoreService, Host, HostConfig, HttpCall, HttpOutcome, ReplyBody};
use ozma_capability::manifest::{ManifestDocument, Method, TopicRef};
use ozma_capability::scopes::Scope;
use ozma_capability::session::Chunk;
use ozma_capability::set::CoreDescriptor;
use ozma_capability::signing::{sign_with_seed, ManifestKey, ManifestVerifier};
use ozma_capability::{Capability, CoreClient, Cx, EventDelivery, HandlerError, Phase};
use ozma_mesh_connect::pyextra::unmagic;
use ozma_mesh_connect::util::{now, B64};
use ozma_mesh_connect::wg::RecordingDataplane;
use ozma_mesh_connect::x509::{self, Cert, Spki};
use ozma_mesh_connect::{Config, MeshConnect};
use p256::ecdsa::signature::Signer;
use p256::pkcs8::DecodePrivateKey;
use serde_json::{json, Map, Value};
use tokio::sync::mpsc;

pub const MC: &str = "org.ozma.controller.mesh-connect";
const SEED: [u8; 32] = [7; 32];
const KEY_ID: &str = "test-key";

pub fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

pub fn read_json(rel: &str) -> Value {
    serde_json::from_slice(&std::fs::read(crate_dir().join(rel)).unwrap()).unwrap()
}

pub fn fixture(name: &str) -> Value {
    read_json(&format!("fixtures/{name}"))
}

pub fn crypto() -> Value {
    fixture("crypto.json")
}

// ------------------------------------------------------------------ mock core

/// A value sealed the way the mock core seals (`{lease, aad, plaintext_b64}`).
pub fn seal(lease: &str, plaintext: &[u8], aad: &str) -> String {
    let env = json!({"lease": lease, "aad": aad, "plaintext_b64": B64.encode(plaintext)}).to_string();
    B64.encode(format!("mock-seal:{env}"))
}

/// One X.509 mesh CA the mock core holds.
#[derive(Clone)]
pub struct X509Ca {
    pub cert: Cert,
    pub key: Option<p256::ecdsa::SigningKey>,
}

impl X509Ca {
    pub fn from_pem(cert_pem: &str, key_pem: &str) -> X509Ca {
        X509Ca { cert: Cert::from_pem(cert_pem).unwrap(), key: Some(p256::ecdsa::SigningKey::from_pkcs8_pem(key_pem).unwrap()) }
    }

    /// `_generate_ca_pair`.
    pub fn generate() -> X509Ca {
        let (ek, pkcs8) = x509::EcKey::generate();
        let key = p256::ecdsa::SigningKey::from_pkcs8_der(&pkcs8).unwrap();
        let spki = ek.spki();
        let t = now().floor() as i64;
        let tbs = x509::mesh_ca_tbs(&spki, &x509::random_serial(), t - 300, t + 3650 * 86_400);
        let sig: p256::ecdsa::Signature = key.sign(&tbs);
        let der = x509::assemble(&tbs, sig.to_der().as_bytes());
        X509Ca { cert: Cert::parse(&der).unwrap(), key: Some(key) }
    }

    pub fn sign(&self, msg: &[u8]) -> Option<Vec<u8>> {
        let sig: p256::ecdsa::Signature = self.key.as_ref()?.sign(msg);
        Some(sig.to_der().as_bytes().to_vec())
    }

    pub fn spki(&self) -> &Spki {
        &self.cert.spki
    }
}

pub struct CoreState {
    pub nodes: Vec<Value>,
    pub settings: HashMap<String, Value>,
    pub calls: Vec<(String, String, Value)>,
    pub handles: HashMap<String, String>,
    pub pairing_ca: ed25519_dalek::SigningKey,
    pub controller: ed25519_dalek::SigningKey,
    /// The X.509 mesh CA; `None` = not configured.
    pub x509: Option<X509Ca>,
    pub previous: Option<X509Ca>,
    pub overlap_until: Option<f64>,
    pub registrations: Vec<Value>,
    /// Refuse every `identity.sign` (core down).
    pub sign_down: bool,
}

/// The core methods mesh-connect requires.
#[derive(Clone)]
pub struct MockCore {
    pub state: Arc<Mutex<CoreState>>,
}

fn bad(detail: &str) -> FaultError {
    FaultError::new(Fault::InvalidRequest, detail)
}

fn b64(v: &Value, k: &str) -> Result<Vec<u8>, FaultError> {
    v.get(k).and_then(Value::as_str).and_then(|s| B64.decode(s).ok()).ok_or_else(|| bad(k))
}

const SECRET_LEASES: [&str; 4] = ["connect-token", "wg-keys", "turn-secret", "mobile-ca"];

impl MockCore {
    pub fn new(nodes: Vec<Value>) -> Self {
        let c = crypto();
        let seed = |k: &str| -> [u8; 32] { ozma_mesh_connect::util::unhex(c["pairing"][k].as_str().unwrap()).unwrap().try_into().unwrap() };
        let x = X509Ca::from_pem(c["mesh_ca"]["certificate_pem"].as_str().unwrap(), c["mesh_ca"]["key_pem"].as_str().unwrap());
        Self {
            state: Arc::new(Mutex::new(CoreState {
                nodes,
                settings: HashMap::new(),
                calls: Vec::new(),
                handles: HashMap::new(),
                pairing_ca: ed25519_dalek::SigningKey::from_bytes(&seed("ca_seed_hex")),
                controller: ed25519_dalek::SigningKey::from_bytes(&seed("controller_seed_hex")),
                x509: Some(x),
                previous: None,
                overlap_until: None,
                registrations: Vec::new(),
                sign_down: false,
            })),
        }
    }

    pub fn set(&self, key: &str, value: Value) {
        self.state.lock().unwrap().settings.insert(key.into(), value);
    }

    pub fn calls(&self, method: &str) -> Vec<Value> {
        self.state.lock().unwrap().calls.iter().filter(|(m, _, _)| m == method).map(|(_, _, a)| a.clone()).collect()
    }

    pub fn x509_current(&self) -> X509Ca {
        self.state.lock().unwrap().x509.clone().unwrap()
    }

    fn public_keys(&self) -> Value {
        let s = self.state.lock().unwrap();
        let mut keys = vec![
            json!({"purpose": "mesh-ca", "algorithm": "ed25519", "key_id": "pairing-ca", "public_key_b64": B64.encode(s.pairing_ca.verifying_key().as_bytes()), "current": true}),
            json!({"purpose": "controller-identity", "algorithm": "ed25519", "key_id": "controller", "public_key_b64": B64.encode(s.controller.verifying_key().as_bytes()), "current": true}),
        ];
        if let Some(x) = &s.x509 {
            keys.push(json!({"purpose": "mesh-ca-x509", "algorithm": "ecdsa-p256-sha256", "key_id": x.cert.fingerprint(),
                             "public_key_b64": B64.encode(&x.cert.spki.der), "certificate_der_b64": B64.encode(&x.cert.der), "current": true}));
        }
        if let Some(p) = &s.previous {
            let mut k = json!({"purpose": "mesh-ca-x509", "algorithm": "ecdsa-p256-sha256", "key_id": p.cert.fingerprint(),
                               "public_key_b64": B64.encode(&p.cert.spki.der), "certificate_der_b64": B64.encode(&p.cert.der),
                               "current": false, "can_sign": p.key.is_some()});
            if let Some(u) = s.overlap_until {
                k["overlap_until"] = json!(ozma_mesh_connect::util::rfc3339_micros(u));
            }
            keys.push(k);
        }
        json!({"keys": keys})
    }

    fn sign(&self, caller: &str, args: &Value) -> Result<Value, FaultError> {
        let s = self.state.lock().unwrap();
        if s.sign_down {
            return Err(FaultError::new(Fault::Unavailable, "key store locked"));
        }
        let handle = args["handle"].as_str().unwrap_or("");
        let key = s.handles.get(handle).cloned().ok_or_else(|| FaultError::new(Fault::NotFound, "unknown handle"))?;
        let domain = args["domain"].as_str().unwrap_or("");
        let need = match domain {
            "mesh-node-certificate-v1" => "key:mesh-ca",
            "mesh-x509-tbs-v1" | "mesh-revocation-feed-v1" => "key:mesh-ca-x509",
            _ => return Err(bad("unknown signing domain")),
        };
        if key != need || caller != "mesh-connect" {
            return Err(FaultError::new(Fault::Denied, "domain needs another key"));
        }
        if domain == "mesh-node-certificate-v1" {
            let cert = ozma_mesh_connect::pairing::NodeCertificate {
                node_id: args["node_id"].as_str().ok_or_else(|| bad("node_id"))?.into(),
                public_key: b64(args, "public_key_b64")?,
                capabilities: args["capabilities"].as_array().ok_or_else(|| bad("capabilities"))?.iter().map(|c| c.as_str().unwrap_or("").to_string()).collect(),
                not_after: args["not_after"].as_f64().ok_or_else(|| bad("not_after"))?,
                signature: vec![],
            };
            if cert.node_id.contains('\0') || cert.node_id.contains(',') || cert.public_key.len() != 32 {
                return Err(bad("certificate fields"));
            }
            use ed25519_dalek::Signer as _;
            let sig = s.pairing_ca.sign(&cert.to_bytes());
            return Ok(json!({"signature_b64": B64.encode(sig.to_bytes()), "key_id": "pairing-ca", "algorithm": "ed25519", "domain": domain}));
        }
        let key_id = args["key_id"].as_str().unwrap_or("");
        let ca = [s.x509.as_ref(), s.previous.as_ref()].into_iter().flatten().find(|c| c.cert.fingerprint() == key_id).ok_or_else(|| FaultError::new(Fault::NotFound, "no such CA"))?;
        let previous = s.previous.as_ref().is_some_and(|p| p.cert.fingerprint() == key_id);
        let sig = if domain == "mesh-x509-tbs-v1" {
            if previous {
                return Err(FaultError::new(Fault::Denied, "only the current CA issues leaves"));
            }
            let tbs = b64(args, "tbs_der_b64")?;
            x509::leaf_tbs_policy(&tbs, &ca.cert).map_err(|e| FaultError::new(Fault::Denied, e))?;
            ca.sign(&tbs)
        } else {
            let payload = b64(args, "payload_b64")?;
            let v: Value = serde_json::from_slice(&payload).map_err(|_| bad("payload is not JSON"))?;
            if v["key_id"] != key_id || v["version"] != 1 {
                return Err(FaultError::new(Fault::Denied, "payload is not this CA's revocation body"));
            }
            if previous && !s.overlap_until.is_some_and(|u| u > now()) {
                return Err(FaultError::new(Fault::Denied, "overlap ended"));
            }
            ca.sign(&payload)
        }
        .ok_or_else(|| FaultError::new(Fault::Denied, "the key was retired"))?;
        Ok(json!({"signature_b64": B64.encode(sig), "key_id": key_id, "algorithm": "ecdsa-p256-sha256", "domain": domain}))
    }
}

fn unseal_env(env: &str) -> Option<Value> {
    let raw = String::from_utf8(B64.decode(env).ok()?).ok()?;
    serde_json::from_str(raw.strip_prefix("mock-seal:")?).ok()
}

#[async_trait]
impl CoreService for MockCore {
    async fn call(&self, call: CoreCall) -> Result<Value, FaultError> {
        let args = Value::Object(call.args.clone());
        self.state.lock().unwrap().calls.push((call.method.clone(), call.caller.capability.clone(), args.clone()));
        if call.contract != "org.ozma.controller.core" || call.major != 1 {
            return Err(FaultError::new(Fault::Unsupported, "unknown contract"));
        }
        let s = |k: &str| args.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        match call.method.as_str() {
            "nodes.list" => Ok(json!({"nodes": self.state.lock().unwrap().nodes.clone(), "active_node_id": null})),
            "nodes.get" => {
                let id = s("node_id");
                self.state.lock().unwrap().nodes.iter().find(|n| n["id"] == id.as_str()).cloned().ok_or_else(|| FaultError::new(Fault::NotFound, "unknown node"))
            }
            "settings.get" => {
                let key = s("key");
                if !key.starts_with("mesh-connect.") {
                    return Err(FaultError::new(Fault::Denied, "outside the lease"));
                }
                let v = self.state.lock().unwrap().settings.get(&key).cloned();
                v.map(|v| json!({"key": key, "value": v, "revision": 1})).ok_or_else(|| FaultError::new(Fault::NotFound, "unset"))
            }
            "secrets.open" => {
                let target = if let Some(r) = args.get("resource").and_then(Value::as_str) {
                    if !SECRET_LEASES.contains(&r) {
                        return Err(FaultError::new(Fault::Denied, "not a leased secret"));
                    }
                    format!("lease:{r}")
                } else {
                    let k = s("key");
                    if !["mesh-ca", "mesh-ca-x509", "controller-identity"].contains(&k.as_str()) || args["operations"] != json!(["sign"]) {
                        return Err(FaultError::new(Fault::Denied, "not a core signing key"));
                    }
                    format!("key:{k}")
                };
                let mut st = self.state.lock().unwrap();
                let h = format!("mock-handle-{:04}", st.handles.len());
                st.handles.insert(h.clone(), target);
                Ok(json!({"handle": h}))
            }
            "secrets.seal" | "secrets.unseal" => {
                let lease = self.state.lock().unwrap().handles.get(&s("handle")).cloned().ok_or_else(|| FaultError::new(Fault::Denied, "unknown handle"))?;
                let Some(lease) = lease.strip_prefix("lease:").map(str::to_string) else {
                    return Err(FaultError::new(Fault::Denied, "seal is not on core keys"));
                };
                let aad = String::from_utf8(B64.decode(s("aad_b64")).unwrap_or_default()).unwrap_or_default();
                if call.method == "secrets.seal" {
                    let pt = b64(&args, "plaintext_b64")?;
                    return Ok(json!({"envelope_b64": seal(&lease, &pt, &aad)}));
                }
                let env = unseal_env(&s("envelope_b64")).ok_or_else(|| bad("envelope"))?;
                if env["aad"] != aad.as_str() || env["lease"] != lease.as_str() {
                    return Err(FaultError::new(Fault::Denied, "aad or lease mismatch"));
                }
                Ok(json!({"plaintext_b64": env["plaintext_b64"]}))
            }
            "identity.public_keys" => Ok(self.public_keys()),
            "identity.sign" => self.sign(&call.caller.capability, &args),
            "identity.rotate_mesh_ca" => {
                let secs = args["overlap_seconds"].as_i64().ok_or_else(|| bad("overlap_seconds"))?;
                let mut st = self.state.lock().unwrap();
                let mut old = st.x509.take().ok_or_else(|| FaultError::new(Fault::NotFound, "no mesh CA"))?;
                if secs == 0 {
                    old.key = None;
                }
                st.previous = Some(old);
                st.overlap_until = Some(now() + secs as f64);
                st.x509 = Some(X509Ca::generate());
                Ok(json!({}))
            }
            "identity.set_mesh_ca_overlap" => {
                let secs = args["overlap_seconds"].as_i64().ok_or_else(|| bad("overlap_seconds"))?;
                let mut st = self.state.lock().unwrap();
                if st.previous.is_none() {
                    return Err(FaultError::new(Fault::Conflict, "no previous mesh CA"));
                }
                st.overlap_until = Some(now() + secs as f64);
                if secs == 0 {
                    if let Some(p) = st.previous.as_mut() {
                        p.key = None;
                    }
                }
                Ok(json!({}))
            }
            "extensions.register" => {
                let mut st = self.state.lock().unwrap();
                st.registrations.push(args.clone());
                Ok(json!({"registration_id": format!("reg-{}", st.registrations.len())}))
            }
            _ => Err(FaultError::new(Fault::Unsupported, "not a method of this mock")),
        }
    }
}

// ------------------------------------------------------------------ fake HTTP server

/// What a fake server received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Received {
    pub method: String,
    pub target: String,
    pub authorization: Option<String>,
    pub content_type: Option<String>,
    pub body: String,
}

impl Received {
    pub fn to_json(&self) -> Value {
        json!({"method": self.method, "target": self.target, "authorization": self.authorization,
               "content_type": self.content_type, "body": self.body})
    }
}

#[derive(Default)]
struct ServerState {
    routes: HashMap<String, Value>,
    received: Vec<Received>,
}

/// A scripted HTTP server on 127.0.0.1 (ephemeral port): answers by path,
/// 404 otherwise, and records every request (as fixtures/capture.py's).
#[derive(Clone)]
pub struct FakeServer {
    state: Arc<Mutex<ServerState>>,
    pub port: u16,
}

impl FakeServer {
    pub async fn start() -> Self {
        let state: Arc<Mutex<ServerState>> = Arc::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let st = state.clone();
        let app = axum::Router::new().fallback(move |req: axum::extract::Request| {
            let st = st.clone();
            async move { serve(st, req).await }
        });
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self { state, port }
    }

    pub fn routes(&self, routes: &Value) {
        let mut s = self.state.lock().unwrap();
        s.routes = routes.as_object().map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect()).unwrap_or_default();
    }

    pub fn take(&self) -> Vec<Received> {
        std::mem::take(&mut self.state.lock().unwrap().received)
    }
}

async fn serve(state: Arc<Mutex<ServerState>>, req: axum::extract::Request) -> axum::response::Response {
    let (parts, body) = req.into_parts();
    let body = body.collect().await.map(|b| b.to_bytes()).unwrap_or_default();
    let h = |n: &str| parts.headers.get(n).and_then(|v| v.to_str().ok()).map(str::to_string);
    let script = {
        let mut s = state.lock().unwrap();
        s.received.push(Received {
            method: parts.method.to_string(),
            target: parts.uri.path_and_query().map(|p| p.as_str().to_string()).unwrap_or_default(),
            authorization: h("authorization"),
            content_type: h("content-type"),
            body: String::from_utf8_lossy(&body).into_owned(),
        });
        let script = s.routes.get(parts.uri.path()).cloned();
        match script {
            Some(Value::Object(mut m)) if m.contains_key("sequence") => {
                let seq = m.get_mut("sequence").and_then(Value::as_array_mut).unwrap();
                let next = if seq.len() > 1 { seq.remove(0) } else { seq[0].clone() };
                s.routes.insert(parts.uri.path().to_string(), Value::Object(m));
                Some(next)
            }
            other => other,
        }
    };
    let script = script.unwrap_or_else(|| json!({"status": 404, "headers": [["content-type", "application/json"]], "body": "{\"detail\":\"Not Found\"}"}));
    if let Some(ms) = script.get("stall_ms").and_then(Value::as_u64) {
        tokio::time::sleep(Duration::from_millis(ms)).await;
    }
    let data = match (script.get("body_b64"), script.get("body")) {
        (Some(Value::String(b)), _) => base64::engine::general_purpose::STANDARD.decode(b).unwrap(),
        (_, Some(Value::String(t))) => t.clone().into_bytes(),
        _ => Vec::new(),
    };
    let mut resp = axum::response::Response::new(axum::body::Body::from(data));
    *resp.status_mut() = axum::http::StatusCode::from_u16(script["status"].as_u64().unwrap() as u16).unwrap();
    for h in script["headers"].as_array().unwrap() {
        resp.headers_mut().append(
            axum::http::HeaderName::try_from(h[0].as_str().unwrap()).unwrap(),
            axum::http::HeaderValue::try_from(h[1].as_str().unwrap()).unwrap(),
        );
    }
    resp
}

pub fn closed_port() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

// ------------------------------------------------------------------ signing and host

fn core_descriptor() -> CoreDescriptor {
    CoreDescriptor::from_value(&json!({
        "contract": {"major": 1, "minor": 1},
        "contracts": [{"contract": "org.ozma.controller.core", "major": 1, "minor": 2}],
        "topics": [],
        "reserved_routes": [{"id": "auth", "path": "/api/v1/auth/{rest:path}"}]
    }))
    .unwrap()
}

fn public_key() -> Vec<u8> {
    let mut doc = sign(json!({
        "id": "probe", "version": "1.0.0", "contract": {"major": 1, "minor": 0},
        "implementation": "rust-inproc", "origin": {"kind": "in-tree"}, "entrypoint": "probe",
        "provides": [], "requires": [], "routes": [], "events": {"publish": [], "subscribe": []}, "resources": [],
        "dispatch": {"template": {"id": "controller.probe", "revision": "1"}, "instance_key": "singleton"}
    }));
    doc.signatures.clear();
    sign_with_seed(&mut doc, "ml-dsa-65", KEY_ID, &SEED).unwrap()
}

pub fn sign(manifest: Value) -> ManifestDocument {
    let mut doc = ManifestDocument::from_value(json!({
        "schema": "org.ozma.controller-capability/1",
        "manifest": manifest,
        "signatures": [{"algorithm": "ed25519", "key_id": "placeholder", "signature": "00"}]
    }))
    .unwrap();
    doc.signatures.clear();
    sign_with_seed(&mut doc, "ml-dsa-65", KEY_ID, &SEED).unwrap();
    ManifestDocument::from_value(doc.to_value()).unwrap()
}

pub fn verifier() -> ManifestVerifier {
    ManifestVerifier::default_policy(&[ManifestKey { algorithm: "ml-dsa-65".into(), key_id: KEY_ID.into(), public_key: public_key() }])
        .unwrap()
}

/// The crate's manifest (`manifest.json`: the contract manifest with the
/// deltas listed in the README) for the given implementation kind.
pub fn manifest(implementation: &str) -> ManifestDocument {
    let mut m = read_json("manifest.json")["manifest"].clone();
    m["implementation"] = json!(implementation);
    sign(m)
}

/// One answer as a client sees it at the edge.
#[derive(Debug, Clone)]
pub struct Answer {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
}

impl Answer {
    pub fn header(&self, n: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v.as_str())
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

pub fn principal(subject: &str, scopes: &[Scope]) -> Authenticated {
    Authenticated {
        principal: Principal { kind: PrincipalKind::User, id: PrincipalId::new(subject).unwrap() },
        scopes: scopes.to_vec(),
        session: None,
        auth_method: Some(AuthMethod::Jwt),
    }
}

pub fn fixture_principal(name: &str) -> Option<Authenticated> {
    Some(match name {
        "read" => principal("fixture-read", &[Scope::Read]),
        "write" => principal("fixture-write", &[Scope::Read, Scope::Write]),
        "admin" => principal("fixture-admin", &[Scope::Admin]),
        _ => return None,
    })
}

pub fn fault_answer(f: Fault) -> Answer {
    Answer {
        status: http_status(f),
        headers: vec![("content-type".into(), "application/json".into())],
        body: Bytes::from(error_body(f).to_string()),
    }
}

// ------------------------------------------------------------------ consumer probes

/// A consumer capability: it keeps its core client and forwards every event
/// it is delivered.
pub struct Probe {
    core: Mutex<Option<CoreClient>>,
    events: mpsc::UnboundedSender<(String, Value)>,
}

#[async_trait]
impl Capability for Probe {
    async fn lifecycle(&self, phase: Phase, cx: &Cx) -> Result<Option<String>, HandlerError> {
        if phase == Phase::Serve {
            *self.core.lock().unwrap() = Some(cx.core.clone());
        }
        Ok(None)
    }

    async fn event(&self, event: EventDelivery, _cx: Cx) -> Result<(), HandlerError> {
        let _ = self.events.send((event.topic, unmagic(Value::Object(event.data))));
        Ok(())
    }
}

/// An admitted consumer: its client and its delivered events.
pub struct Consumer {
    pub id: String,
    pub probe: Arc<Probe>,
    pub events: tokio::sync::Mutex<mpsc::UnboundedReceiver<(String, Value)>>,
}

impl Consumer {
    pub fn core(&self) -> CoreClient {
        self.probe.core.lock().unwrap().clone().expect("serving")
    }

    pub async fn call(&self, method: &str, args: Value) -> Result<Value, FaultError> {
        self.core().call(MC, 1, method, args).await.map(unmagic)
    }

    /// Events delivered so far (waiting `settle` for stragglers).
    pub async fn drain(&self, settle: Duration) -> Vec<(String, Value)> {
        tokio::time::sleep(settle).await;
        let mut rx = self.events.lock().await;
        let mut out = Vec::new();
        while let Ok(e) = rx.try_recv() {
            out.push(e);
        }
        out
    }
}

/// The consumers' manifests as the contract has them (`fixtures/consumers.json`).
pub fn consumers() -> Value {
    fixture("consumers.json")
}

pub fn subst(v: &Value, ports: &[(String, u16)]) -> Value {
    match v {
        Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (k.clone(), subst(x, ports))).collect::<Map<_, _>>()),
        Value::Array(a) => Value::Array(a.iter().map(|x| subst(x, ports)).collect()),
        Value::String(s) => {
            for (k, p) in ports {
                if s == &format!("{{{k}}}") {
                    return json!(p);
                }
            }
            let mut s = s.clone();
            for (k, p) in ports {
                s = s.replace(&format!("{{{k}}}"), &p.to_string());
            }
            Value::String(s)
        }
        other => other.clone(),
    }
}

/// Mask port numbers back to `{name}` placeholders.
pub fn mask(s: &str, ports: &[(String, u16)]) -> String {
    let mut s = s.to_string();
    for (k, p) in ports {
        s = s.replace(&format!(":{p}"), &format!(":{{{k}}}"));
    }
    s
}

// ------------------------------------------------------------------ JSON Schema (the subset the contract uses)

/// `contract.schema.json` of the mesh-connect contract (a copy).
pub fn contract_schema() -> Value {
    fixture("contract.schema.json")
}

/// Validate `v` against the `$defs` entry `name` of the contract schema.
pub fn validate_def(root: &Value, name: &str, v: &Value) -> Result<(), String> {
    let schema = root["$defs"].get(name).ok_or_else(|| format!("no $defs/{name}"))?;
    validate(root, schema, v, "")
}

fn type_ok(t: &str, v: &Value) -> bool {
    match t {
        "string" => v.is_string(),
        "boolean" => v.is_boolean(),
        "null" => v.is_null(),
        "object" => v.is_object(),
        "array" => v.is_array(),
        "number" => v.is_number(),
        "integer" => v.as_f64().is_some_and(|x| x.fract() == 0.0) && v.is_number(),
        _ => false,
    }
}

/// Keywords: `$ref` (local), `type`, `enum`, `const`, `anyOf`, `required`,
/// `properties`, `additionalProperties: false`, `items`, `prefixItems`,
/// `minItems`, `maxItems`, `minimum`, `minLength`, `maxLength`.
pub fn validate(root: &Value, schema: &Value, v: &Value, at: &str) -> Result<(), String> {
    if let Some(r) = schema.get("$ref").and_then(Value::as_str) {
        let name = r.strip_prefix("#/$defs/").ok_or_else(|| format!("{at}: unsupported $ref {r}"))?;
        return validate(root, &root["$defs"][name], v, at);
    }
    if let Some(t) = schema.get("type") {
        let ok = match t {
            Value::String(t) => type_ok(t, v),
            Value::Array(ts) => ts.iter().filter_map(Value::as_str).any(|t| type_ok(t, v)),
            _ => true,
        };
        if !ok {
            return Err(format!("{at}: {v} is not {t}"));
        }
    }
    if let Some(e) = schema.get("enum").and_then(Value::as_array) {
        if !e.contains(v) {
            return Err(format!("{at}: {v} not in {e:?}"));
        }
    }
    if let Some(c) = schema.get("const") {
        if c != v {
            return Err(format!("{at}: {v} is not {c}"));
        }
    }
    if let Some(any) = schema.get("anyOf").and_then(Value::as_array) {
        if !any.iter().any(|s| validate(root, s, v, at).is_ok()) {
            return Err(format!("{at}: {v} matches no anyOf branch"));
        }
    }
    if let Value::Object(o) = v {
        for r in schema.get("required").and_then(Value::as_array).into_iter().flatten() {
            if !o.contains_key(r.as_str().unwrap()) {
                return Err(format!("{at}: missing {r}"));
            }
        }
        let props = schema.get("properties").and_then(Value::as_object);
        for (k, x) in o {
            match props.and_then(|p| p.get(k)) {
                Some(s) => validate(root, s, x, &format!("{at}/{k}"))?,
                None if schema.get("additionalProperties") == Some(&Value::Bool(false)) => {
                    return Err(format!("{at}: unexpected member {k}"));
                }
                None => {}
            }
        }
    }
    if let Value::Array(a) = v {
        if let Some(n) = schema.get("minItems").and_then(Value::as_u64) {
            if (a.len() as u64) < n {
                return Err(format!("{at}: fewer than {n} items"));
            }
        }
        if let Some(n) = schema.get("maxItems").and_then(Value::as_u64) {
            if (a.len() as u64) > n {
                return Err(format!("{at}: more than {n} items"));
            }
        }
        let prefix = schema.get("prefixItems").and_then(Value::as_array);
        for (i, x) in a.iter().enumerate() {
            match prefix.and_then(|p| p.get(i)) {
                Some(s) => validate(root, s, x, &format!("{at}/{i}"))?,
                None => {
                    if let Some(s) = schema.get("items") {
                        validate(root, s, x, &format!("{at}/{i}"))?;
                    }
                }
            }
        }
    }
    if let (Some(min), Some(x)) = (schema.get("minimum").and_then(Value::as_f64), v.as_f64()) {
        if x < min {
            return Err(format!("{at}: {x} < {min}"));
        }
    }
    if let Value::String(s) = v {
        let n = s.chars().count() as u64;
        if schema.get("minLength").and_then(Value::as_u64).is_some_and(|m| n < m) || schema.get("maxLength").and_then(Value::as_u64).is_some_and(|m| n > m) {
            return Err(format!("{at}: length {n} out of bounds"));
        }
    }
    Ok(())
}


// ------------------------------------------------------------------ harness

pub const WG_ENDPOINT: &str = "192.0.2.10:51820";

/// How the harness runs mesh-connect.
pub enum Mode {
    InProcess,
    Process,
}

/// Host + mock core + fake servers, with mesh-connect and the consumer
/// probes attached.
pub struct Harness {
    pub host: Host,
    pub core: MockCore,
    pub connect: FakeServer,
    pub peer: FakeServer,
    pub ports: Vec<(String, u16)>,
    pub mc: Option<MeshConnect>,
    pub dataplane: Arc<RecordingDataplane>,
    pub consumers: HashMap<String, Consumer>,
    pub child: Option<tokio::process::Child>,
    pub state_dir: PathBuf,
    _dirs: Vec<tempfile::TempDir>,
}

pub fn node_principal(id: &str) -> Authenticated {
    Authenticated { principal: Principal { kind: PrincipalKind::Node, id: PrincipalId::new(id).unwrap() }, scopes: vec![Scope::Read], session: None, auth_method: Some(AuthMethod::NodeCredential) }
}

/// The fixture's principals: users, the node-a token and the
/// controller-wide node token.
pub fn who(name: Option<&str>) -> Option<Authenticated> {
    match name? {
        "node" => Some(node_principal("node-a")),
        "node-controller" => Some(node_principal("controller")),
        n => fixture_principal(n),
    }
}

/// Seed the state directory with the Python capture's legacy files: the
/// plaintext WireGuard key and mobile CA key (both are sealed on load).
pub fn seed_state(dir: &std::path::Path) {
    let c = crypto();
    std::fs::write(dir.join("wg_keys.json"), json!({"private_key": c["wg"]["private_key"], "public_key": c["wg"]["public_key"]}).to_string()).unwrap();
    let m = dir.join("mobile");
    std::fs::create_dir_all(&m).unwrap();
    std::fs::write(m.join("mobile-ca.cert.pem"), c["mobile_ca"]["certificate_pem"].as_str().unwrap()).unwrap();
    std::fs::write(m.join("mobile-ca.key.pem"), c["mobile_ca"]["key_pem"].as_str().unwrap()).unwrap();
}

async fn admit_probes(host: &Host, publishers: bool, consumers_map: &mut HashMap<String, Consumer>) {
        for (id, m) in consumers()["consumers"].as_object().unwrap() {
            if (id == "discovery") != publishers {
                continue;
            }
            let (tx, rx) = mpsc::unbounded_channel();
            let probe = Arc::new(Probe { core: Mutex::new(None), events: tx });
            let doc = sign(json!({
                "id": id, "version": "1.0.0", "contract": {"major": 1, "minor": 0},
                "implementation": "rust-inproc", "origin": {"kind": "in-tree"}, "entrypoint": format!("probe-{id}"),
                "provides": [], "requires": m["requires"], "routes": [],
                "events": {"publish": m["publish"], "subscribe": m["subscribe"]}, "resources": [],
                "dispatch": {"template": {"id": format!("controller.{id}"), "revision": "1"}, "instance_key": "singleton"}
            }));
            let ticket = host.admit(&doc).unwrap_or_else(|e| panic!("admit {id}: {e}"));
            host.attach_in_process(&ticket, probe.clone());
            host.activate(&ticket).await.unwrap_or_else(|e| panic!("activate {id}: {e}"));
            consumers_map.insert(id.clone(), Consumer { id: id.clone(), probe, events: tokio::sync::Mutex::new(rx) });
        }
}

impl Harness {
    pub async fn new() -> Self {
        Self::with(Mode::InProcess, true).await
    }

    pub async fn with(mode: Mode, seeded: bool) -> Self {
        let connect = FakeServer::start().await;
        let peer = FakeServer::start().await;
        let closed = closed_port();
        let ports = vec![("connect_port".to_string(), connect.port), ("peer_port".to_string(), peer.port), ("closed_port".to_string(), closed)];
        let doc = fixture("http.json");
        let nodes = subst(&doc["nodes"], &ports).as_array().cloned().unwrap();
        let core = MockCore::new(nodes);
        let c = crypto();
        let t = &c["turn"]["config"];
        core.set("mesh-connect.connect", json!({"api_base": format!("http://127.0.0.1:{}", connect.port)}));
        core.set(
            "mesh-connect.turn",
            json!({"servers": t["servers"], "ttl_seconds": t["ttl_seconds"], "realm": t["realm"], "profile": t["profile"],
                   "secret_sealed": {"envelope_b64": seal("turn-secret", t["secret"].as_str().unwrap().as_bytes(), &format!("{MC}/turn/secret_sealed"))},
                   "previous_secret_sealed": {"envelope_b64": seal("turn-secret", t["previous_secret"].as_str().unwrap().as_bytes(), &format!("{MC}/turn/previous_secret_sealed"))}}),
        );
        core.set("mesh-connect.wg", json!({"endpoint": WG_ENDPOINT}));
        let mut config = HostConfig::new(core_descriptor());
        // capabilities/local-policy.json `unauthenticated` for mesh-connect.
        config.route_policy = serde_json::from_value(json!({"unauthenticated": {"mesh-connect": {"write_routes": ["mesh.ca.enroll.public", "mobile.enroll.public", "mobile.renew.public"]}}})).unwrap();
        let host = Host::new(config, verifier(), Arc::new(core.clone()));
        let tmp = tempfile::tempdir().unwrap();
        let state_dir = tmp.path().join("state");
        std::fs::create_dir_all(&state_dir).unwrap();
        if seeded {
            seed_state(&state_dir);
        }
        let mut consumers_map = HashMap::new();
        admit_probes(&host, true, &mut consumers_map).await;
        let dataplane = Arc::new(RecordingDataplane::default());
        let mut mc = None;
        let mut child = None;
        match mode {
            Mode::InProcess => {
                let ticket = host.admit(&manifest("rust-inproc")).unwrap();
                let m = MeshConnect::new(Config { state_dir: Some(state_dir.clone()), dataplane: dataplane.clone(), background: false }).unwrap();
                host.attach_in_process(&ticket, Arc::new(m.clone()));
                host.activate(&ticket).await.unwrap();
                mc = Some(m);
            }
            Mode::Process => {
                let socket = tmp.path().join("core.sock");
                host.serve_unix(&socket).unwrap();
                let doc = manifest("rust-process");
                let manifest_path = tmp.path().join("mesh-connect.manifest.json");
                std::fs::write(&manifest_path, serde_json::to_vec(&doc.to_value()).unwrap()).unwrap();
                let ticket = host.admit(&doc).unwrap();
                let c = tokio::process::Command::new(env!("CARGO_BIN_EXE_ozma-mesh-connect-capability"))
                    .arg("--manifest")
                    .arg(&manifest_path)
                    .arg("--state-dir")
                    .arg(&state_dir)
                    .arg("--no-dataplane")
                    .envs(host.launch_environment(&ticket))
                    .env("RUST_LOG", "warn")
                    .kill_on_drop(true)
                    .spawn()
                    .unwrap();
                child = Some(c);
                host.activate(&ticket).await.unwrap();
            }
        }
        admit_probes(&host, false, &mut consumers_map).await;
        Self { host, core, connect, peer, ports, mc, dataplane, consumers: consumers_map, child, state_dir, _dirs: vec![tmp] }
    }

    pub fn mc(&self) -> &MeshConnect {
        self.mc.as_ref().expect("in-process mesh-connect")
    }

    pub fn consumer(&self, id: &str) -> &Consumer {
        &self.consumers[id]
    }

    /// A local subscriber to every mesh-connect topic.
    pub fn subscribe_all(&self) -> mpsc::Receiver<ozma_capability::host::LocalEvent> {
        self.host.subscribe_local(TopicRef { topic: format!("{MC}.*"), major: 1 }, 1024)
    }

    pub async fn request(&self, method: &str, path: &str, query: &str, headers: Vec<(String, String)>, body: Option<Vec<u8>>, auth: Option<Authenticated>) -> Answer {
        let len = body.as_ref().map(Vec::len);
        let mut headers = headers;
        if let Some(l) = len {
            headers.push(("content-length".into(), l.to_string()));
        }
        let call = HttpCall {
            method: Method::parse(method).unwrap(),
            path: path.into(),
            query: query.into(),
            headers,
            body: match body {
                Some(b) if !b.is_empty() => CallBody::Bytes(Bytes::from(b)),
                _ => CallBody::Empty,
            },
            content_length: len.map(|l| l as u64),
            auth,
            request_id: None,
            upgrade: false,
            client_cert: None,
        };
        match self.host.http(call).await {
            HttpOutcome::Response { status, headers, body } => {
                let body = match body {
                    ReplyBody::Bytes(b) => b,
                    ReplyBody::Stream(mut s) => {
                        let mut out = Vec::new();
                        while let Some(c) = s.recv().await {
                            match c {
                                Chunk::Data(b) => out.extend_from_slice(&b),
                                _ => break,
                            }
                        }
                        Bytes::from(out)
                    }
                };
                Answer { status, headers, body }
            }
            HttpOutcome::Fault(f) => fault_answer(f),
            HttpOutcome::Unauthenticated => Answer { status: 401, headers: vec![], body: Bytes::from_static(br#"{"detail":"unauthenticated"}"#) },
            HttpOutcome::NotFound => Answer { status: 404, headers: vec![], body: Bytes::from_static(br#"{"detail":"not_found"}"#) },
            HttpOutcome::MethodNotAllowed => Answer { status: 405, headers: vec![], body: Bytes::new() },
            HttpOutcome::PayloadTooLarge => Answer { status: 413, headers: vec![], body: Bytes::new() },
            other => panic!("unexpected outcome {other:?}"),
        }
    }

    pub async fn get(&self, path: &str, who_: Option<&str>) -> Answer {
        self.request("GET", path, "", vec![], None, who(who_)).await
    }

    pub async fn post_json(&self, path: &str, body: Value, who_: Option<&str>) -> Answer {
        let b = serde_json::to_vec(&body).unwrap();
        self.request("POST", path, "", vec![("content-type".into(), "application/json".into())], Some(b), who(who_)).await
    }
}

/// Dispatch one request to the in-process capability with the A4.4/A4.5
/// context extras the B1 host cannot forward (route credential, client
/// certificate).
pub async fn direct(h: &Harness, route: &str, method: Method, path: &str, body: Option<Value>, who: ozma_mesh_connect::handlers::Who, extras: ozma_mesh_connect::handlers::Extras) -> Answer {
    let mc = h.mc();
    let core = mc.core().unwrap();
    let (headers, body) = match body {
        Some(b) => (vec![("content-type".to_string(), "application/json".to_string())], ozma_capability::capability::Body::Inline(Bytes::from(b.to_string()))),
        None => (vec![], ozma_capability::capability::Body::Empty),
    };
    let hr = ozma_capability::HttpRequest { route: route.into(), method, path: path.into(), query: String::new(), headers, body, context: ozma_capability::context::HttpContext::anonymous() };
    let out = ozma_mesh_connect::handlers::dispatch(mc, &core, ozma_mesh_connect::request::Req::new(hr), who, extras).await;
    let resp: ozma_capability::HttpResponse = out.into();
    let body = match resp.body {
        ozma_capability::capability::ResponseBody::Full(b) => b,
        _ => Bytes::new(),
    };
    Answer { status: resp.status, headers: resp.headers, body }
}

/// `POST /api/v1/mesh/ca/enroll` with the token as the route credential.
pub async fn enroll(h: &Harness, csr: &str, token: Option<&str>) -> Answer {
    direct(h, "mesh.ca.enroll.public", Method::Post, "/api/v1/mesh/ca/enroll", Some(json!({"csr": csr})), Default::default(),
           ozma_mesh_connect::handlers::Extras { client_cert_der: None, credential: token.map(str::to_string) }).await
}

/// An admin enrollment token for `node_id` bound to `csr`.
pub async fn enrollment_token(h: &Harness, node_id: &str, csr: &str) -> String {
    let a = h.post_json("/api/v1/mesh/ca/enrollment-token", json!({"node_id": node_id, "csr": csr}), Some("admin")).await;
    assert_eq!(a.status, 200, "{}", a.text());
    a.json()["token"].as_str().unwrap().to_string()
}

/// A P-256 CSR for `cn` with DNS SANs `sans` (and its key).
pub fn csr(cn: &str, sans: &[&str]) -> (String, x509::EcKey) {
    let (key, _) = x509::EcKey::generate();
    let spki = key.spki();
    let subject = x509::name(&[(x509::OID_CN, cn)]);
    let san = x509::san_dns(sans);
    let info = yasna_csr_info(&subject, &spki.der, &san);
    let sig = key.sign(&info);
    let der = yasna::construct_der(|w| {
        w.write_sequence(|w| {
            w.next().write_der(&info);
            w.next().write_sequence(|w| w.next().write_oid(&yasna::models::ObjectIdentifier::from_slice(x509::OID_ECDSA_SHA256)));
            w.next().write_bitvec_bytes(&sig, sig.len() * 8);
        })
    });
    (x509::pem("CERTIFICATE REQUEST", &der), key)
}

fn yasna_csr_info(subject: &[u8], spki: &[u8], san: &[u8]) -> Vec<u8> {
    use yasna::models::ObjectIdentifier as Oid;
    yasna::construct_der(|w| {
        w.write_sequence(|w| {
            w.next().write_u8(0);
            w.next().write_der(subject);
            w.next().write_der(spki);
            w.next().write_tagged_implicit(yasna::Tag::context(0), |w| {
                w.write_set(|w| {
                    w.next().write_sequence(|w| {
                        w.next().write_oid(&Oid::from_slice(&[1, 2, 840, 113549, 1, 9, 14]));
                        w.next().write_set(|w| {
                            w.next().write_sequence(|w| {
                                w.next().write_sequence(|w| {
                                    w.next().write_oid(&Oid::from_slice(&[2, 5, 29, 17]));
                                    w.next().write_bytes(san);
                                })
                            })
                        })
                    })
                })
            });
        })
    })
}
