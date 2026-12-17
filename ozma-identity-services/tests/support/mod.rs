// SPDX-License-Identifier: AGPL-3.0-only
//! Test support: a mock core with the fixture's users and JWT key
//! (`settings.get`, `users.authenticate`, `users.get`,
//! `identity.public_keys`, `secrets.open`/`seal`/`unseal`/`close`, the
//! proposed `identity.sign` domain `oidc-id-token-v1`,
//! `extensions.register`), an edge model (A4.4 browser sessions with the
//! Origin check, A4.5 cookie forwarding), a fake Vaultwarden health
//! endpoint, a fake external OIDC provider, and a host with
//! identity-services attached in process (behind a recorder that keeps the
//! raw response headers) or as a process. Adapted from
//! ozma-mesh-connect's tests/support (signing, fake server, harness).
#![allow(dead_code)]

pub mod c1_jwt;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use bytes::Bytes;
use ed25519_dalek::Signer;
use http_body_util::BodyExt;
use ozma_capability::context::{AuthMethod, Principal, PrincipalId, PrincipalKind, SessionId};
use ozma_capability::fault::{error_body, http_status, Fault, FaultError};
use ozma_capability::host::{Authenticated, CallBody, CoreCall, CoreService, Host, HostConfig, HttpCall, HttpOutcome, ReplyBody};
use ozma_capability::manifest::{ManifestDocument, Method};
use ozma_capability::scopes::Scope;
use ozma_capability::session::Chunk;
use ozma_capability::set::CoreDescriptor;
use ozma_capability::signing::{sign_with_seed, ManifestKey, ManifestVerifier};
use ozma_capability::{Capability, CoreClient, Cx, EventDelivery, HandlerError, HttpRequest, HttpResponse, Phase, RpcRequest};
use ozma_identity_services::cookies::SetCookie;
use ozma_identity_services::util::{b64url, unhex, B64};
use ozma_identity_services::vault::RecordingRuntime;
use ozma_identity_services::{Config, IdentityServices};
use serde_json::{json, Value};

pub const CAP: &str = "identity-services";
pub const CONTRACT: &str = "org.ozma.controller.identity-services";
pub const CONTAINER_ID: &str = "c0ffee0000000000000000000000000000000000000000000000000000000000";
const SEED: [u8; 32] = [7; 32];
const KEY_ID: &str = "test-key";
pub const MESH: &str = "local";

pub fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

pub fn read_json(rel: &str) -> Value {
    serde_json::from_slice(&std::fs::read(crate_dir().join(rel)).unwrap()).unwrap()
}

pub fn fixture(name: &str) -> Value {
    read_json(&format!("fixtures/{name}"))
}

pub fn interop() -> Value {
    fixture("interop.json")
}

pub fn now() -> f64 {
    ozma_identity_services::util::now()
}

// ------------------------------------------------------------------ mock core

/// A value sealed the way the mock core seals.
pub fn seal(lease: &str, plaintext: &[u8], aad: &str) -> String {
    let env = json!({"lease": lease, "aad": aad, "plaintext_b64": B64.encode(plaintext)}).to_string();
    B64.encode(format!("mock-seal:{env}"))
}

pub fn unseal_env(env: &str) -> Option<Value> {
    let raw = String::from_utf8(B64.decode(env).ok()?).ok()?;
    serde_json::from_str(raw.strip_prefix("mock-seal:")?).ok()
}

#[derive(Debug, Clone)]
pub struct MockUser {
    pub id: String,
    pub username: String,
    pub display_name: String,
    pub password: String,
    pub email: String,
    pub role: String,
}

pub fn role_scopes(role: &str) -> Vec<&'static str> {
    match role {
        "owner" => vec!["read", "write", "admin"],
        "guest" => vec!["read"],
        _ => vec!["read", "write"],
    }
}

pub struct CoreState {
    pub users: Vec<MockUser>,
    pub settings: HashMap<String, Value>,
    pub calls: Vec<(String, String, Value)>,
    pub handles: HashMap<String, String>,
    pub jwt: ed25519_dalek::SigningKey,
    /// A previous JWT key still published for verification.
    pub previous_jwt: Option<ed25519_dalek::SigningKey>,
    pub controller: ed25519_dalek::SigningKey,
    pub registrations: Vec<Value>,
    pub sign_down: bool,
    /// Leases the serving manifest declares (secret kind).
    pub leases: Vec<String>,
    pub failures: HashMap<String, usize>,
    pub sessions: HashMap<String, String>,
    pub throttle_after: usize,
}

/// The core methods identity-services requires.
#[derive(Clone)]
pub struct MockCore {
    pub state: Arc<Mutex<CoreState>>,
}

fn bad(detail: &str) -> FaultError {
    FaultError::new(Fault::InvalidRequest, detail)
}

pub fn fixture_users() -> Vec<MockUser> {
    fixture("http.json")["users"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| MockUser {
            id: u["id"].as_str().unwrap().into(),
            username: u["username"].as_str().unwrap().into(),
            display_name: u["display_name"].as_str().unwrap().into(),
            password: u["password"].as_str().unwrap().into(),
            email: u["email"].as_str().unwrap().into(),
            role: u["role"].as_str().unwrap().into(),
        })
        .collect()
}

pub fn jwt_seed() -> [u8; 32] {
    unhex(interop()["jwt_seed_hex"].as_str().unwrap()).unwrap().try_into().unwrap()
}

impl MockCore {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(CoreState {
                users: fixture_users(),
                settings: HashMap::new(),
                calls: Vec::new(),
                handles: HashMap::new(),
                jwt: ed25519_dalek::SigningKey::from_bytes(&jwt_seed()),
                previous_jwt: None,
                controller: ed25519_dalek::SigningKey::from_bytes(&[9; 32]),
                registrations: Vec::new(),
                sign_down: false,
                leases: vec!["vault-admin-token".into(), "vault-oidc-client-secret".into()],
                failures: HashMap::new(),
                sessions: HashMap::new(),
                throttle_after: 10,
            })),
        }
    }

    pub fn set(&self, key: &str, value: Value) {
        self.state.lock().unwrap().settings.insert(key.into(), value);
    }

    pub fn calls(&self, method: &str) -> Vec<Value> {
        self.state.lock().unwrap().calls.iter().filter(|c| c.0 == method).map(|c| c.2.clone()).collect()
    }

    pub fn jwt_public(&self) -> [u8; 32] {
        self.state.lock().unwrap().jwt.verifying_key().to_bytes()
    }

    pub fn user(&self, username: &str) -> MockUser {
        self.state.lock().unwrap().users.iter().find(|u| u.username == username).cloned().unwrap()
    }

    fn view(u: &MockUser) -> Value {
        // `email` is a proposed userView member (README, needs from core).
        json!({"user": {"mesh": MESH, "id": u.id}, "username": u.username, "display_name": u.display_name,
               "role": u.role, "scopes": role_scopes(&u.role), "email": u.email})
    }

    fn public_keys(&self) -> Value {
        let st = self.state.lock().unwrap();
        let pk = |k: &ed25519_dalek::SigningKey| k.verifying_key().to_bytes();
        let mut keys = vec![
            json!({"purpose": "controller-identity", "algorithm": "ed25519", "key_id": ozma_identity_services::jose::kid(&pk(&st.controller)), "public_key_b64": B64.encode(pk(&st.controller))}),
            json!({"purpose": "jwt", "algorithm": "ed25519", "key_id": ozma_identity_services::jose::kid(&pk(&st.jwt)), "public_key_b64": B64.encode(pk(&st.jwt)), "current": true}),
        ];
        if let Some(p) = &st.previous_jwt {
            keys.push(json!({"purpose": "jwt", "algorithm": "ed25519", "key_id": ozma_identity_services::jose::kid(&pk(p)), "public_key_b64": B64.encode(pk(p)), "current": false, "verify_until": (now() as i64) + 3600}));
        }
        json!({"keys": keys})
    }

    /// The proposed `oidc-id-token-v1` domain: the core writes the header
    /// and checks the claims.
    fn sign(&self, caller: &str, args: &Value) -> Result<Value, FaultError> {
        let st = self.state.lock().unwrap();
        if st.sign_down {
            return Err(FaultError::new(Fault::Unavailable, "signing down"));
        }
        let target = st.handles.get(args["handle"].as_str().unwrap_or("")).cloned().ok_or_else(|| FaultError::new(Fault::NotFound, "handle"))?;
        if target != format!("key:jwt:{caller}") || args["domain"] != "oidc-id-token-v1" {
            return Err(FaultError::new(Fault::Denied, "domain and key mismatch"));
        }
        let raw = B64.decode(args["claims_b64"].as_str().unwrap_or("")).map_err(|_| bad("claims_b64"))?;
        let claims: Value = serde_json::from_slice(&raw).map_err(|_| bad("claims"))?;
        let c = claims.as_object().ok_or_else(|| bad("claims"))?;
        for k in ["iss", "sub", "aud", "iat", "exp"] {
            if !c.contains_key(k) {
                return Err(FaultError::new(Fault::Denied, format!("claim {k} missing")));
            }
        }
        let (iat, exp) = (c["iat"].as_f64().unwrap_or(0.0), c["exp"].as_f64().unwrap_or(0.0));
        if c.contains_key("scopes") || exp <= iat || exp - iat > 3600.0 {
            return Err(FaultError::new(Fault::Denied, "policy"));
        }
        let pk = st.jwt.verifying_key().to_bytes();
        let header = json!({"alg": "EdDSA", "typ": "JWT", "kid": ozma_identity_services::jose::kid(&pk)}).to_string();
        let input = format!("{}.{}", b64url(header.as_bytes()), b64url(&raw));
        let sig = st.jwt.sign(input.as_bytes());
        Ok(json!({"token": format!("{input}.{}", b64url(&sig.to_bytes()))}))
    }
}

impl Default for MockCore {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl CoreService for MockCore {
    async fn call(&self, call: CoreCall) -> Result<Value, FaultError> {
        let args = Value::Object(call.args.clone());
        let caller = call.caller.capability.clone();
        self.state.lock().unwrap().calls.push((call.method.clone(), caller.clone(), args.clone()));
        if call.contract != "org.ozma.controller.core" || call.major != 1 {
            return Err(FaultError::new(Fault::Unsupported, "unknown contract"));
        }
        let s = |k: &str| args.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        match call.method.as_str() {
            "settings.get" => {
                let key = s("key");
                if !key.starts_with(&format!("{caller}.")) {
                    return Err(FaultError::new(Fault::Denied, "outside the lease"));
                }
                let v = self.state.lock().unwrap().settings.get(&key).cloned();
                v.map(|v| json!({"key": key, "value": v, "revision": 1})).ok_or_else(|| FaultError::new(Fault::NotFound, "unset"))
            }
            "users.authenticate" => {
                if !["identity-services", "remote-access", "media"].contains(&caller.as_str()) {
                    return Err(FaultError::new(Fault::Denied, "allow-list"));
                }
                let (u, p) = (s("username"), s("password"));
                let mut st = self.state.lock().unwrap();
                if st.failures.get(&u).copied().unwrap_or(0) >= st.throttle_after {
                    return Err(FaultError::new(Fault::ResourceExhausted, "too many failed attempts"));
                }
                match st.users.iter().find(|x| x.username == u && x.password == p).cloned() {
                    Some(x) => Ok(json!({"user": {"kind": "user", "ref": {"mesh": MESH, "id": x.id}}, "scopes": role_scopes(&x.role)})),
                    None => {
                        *st.failures.entry(u).or_default() += 1;
                        Err(FaultError::new(Fault::Denied, "invalid credentials"))
                    }
                }
            }
            "sessions.create" => {
                if caller != "identity-services" {
                    return Err(FaultError::new(Fault::Denied, "allow-list"));
                }
                let user_id = s("user_id");
                let mut st = self.state.lock().unwrap();
                if !st.users.iter().any(|u| u.id == user_id) {
                    return Err(FaultError::new(Fault::NotFound, "no such user"));
                }
                let mut bytes = [0u8; 32];
                getrandom::getrandom(&mut bytes).unwrap();
                let sid = crate::support::b64url(&bytes);
                st.sessions.insert(sid.clone(), user_id);
                Ok(json!({"session_id": sid, "max_age_seconds": 3600, "expires_at_ms": 1_700_000_000_000_u64}))
            }
            "users.get" => {
                let r = args.get("user").ok_or_else(|| bad("user"))?;
                let (mesh, id) = (r["mesh"].as_str().unwrap_or(""), r["id"].as_str().unwrap_or(""));
                let st = self.state.lock().unwrap();
                st.users.iter().find(|u| mesh == MESH && u.id == id).map(Self::view).ok_or_else(|| FaultError::new(Fault::NotFound, "no such user"))
            }
            "identity.public_keys" => Ok(self.public_keys()),
            "identity.sign" => self.sign(&caller, &args),
            "secrets.open" => {
                let target = if let Some(l) = args.get("lease").and_then(Value::as_str) {
                    if !self.state.lock().unwrap().leases.iter().any(|x| x == l) {
                        return Err(FaultError::new(Fault::Denied, "not a secret lease of the caller"));
                    }
                    format!("lease:{l}")
                } else {
                    if s("key") != "jwt" || args["operations"] != json!(["sign"]) || caller != "identity-services" {
                        return Err(FaultError::new(Fault::Denied, "not a core signing key for this caller"));
                    }
                    format!("key:jwt:{caller}")
                };
                let mut st = self.state.lock().unwrap();
                let h = format!("mock-handle-{:04}", st.handles.len());
                st.handles.insert(h.clone(), target);
                Ok(json!({"handle": h, "operations": args.get("operations").cloned().unwrap_or(json!([]))}))
            }
            "secrets.close" => {
                let ok = self.state.lock().unwrap().handles.remove(&s("handle")).is_some();
                Ok(json!({"closed": ok}))
            }
            "secrets.seal" | "secrets.unseal" => {
                let target = self.state.lock().unwrap().handles.get(&s("handle")).cloned().ok_or_else(|| FaultError::new(Fault::Denied, "unknown handle"))?;
                let Some(lease) = target.strip_prefix("lease:").map(str::to_string) else {
                    return Err(FaultError::new(Fault::Denied, "seal is not on core keys"));
                };
                let aad = String::from_utf8(B64.decode(s("aad_b64")).unwrap_or_default()).unwrap_or_default();
                if call.method == "secrets.seal" {
                    let pt = B64.decode(s("plaintext_b64")).map_err(|_| bad("plaintext_b64"))?;
                    return Ok(json!({"sealed": seal(&lease, &pt, &aad), "algorithm": "mock", "key_id": "mock"}));
                }
                let env = unseal_env(&s("sealed")).ok_or_else(|| bad("sealed"))?;
                if env["aad"] != aad.as_str() || env["lease"] != lease.as_str() {
                    return Err(FaultError::new(Fault::Denied, "aad or lease mismatch"));
                }
                Ok(json!({"plaintext_b64": env["plaintext_b64"]}))
            }
            "extensions.register" => {
                let mut st = self.state.lock().unwrap();
                st.registrations.push(json!({"caller": caller, "args": args}));
                Ok(json!({"registration_id": format!("reg-{}", st.registrations.len())}))
            }
            _ => Err(FaultError::new(Fault::Unsupported, "not a method of this mock")),
        }
    }
}

// ------------------------------------------------------------------ fake HTTP servers

/// What a fake server received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Received {
    pub method: String,
    pub target: String,
    pub authorization: Option<String>,
    pub content_type: Option<String>,
    pub body: String,
}

type Handler = Arc<dyn Fn(&Received) -> (u16, Vec<(String, String)>, Vec<u8>) + Send + Sync>;

/// An HTTP server on 127.0.0.1 (ephemeral port) answering through a
/// closure and recording every request.
#[derive(Clone)]
pub struct FakeServer {
    received: Arc<Mutex<Vec<Received>>>,
    handler: Arc<Mutex<Handler>>,
    pub port: u16,
}

impl FakeServer {
    pub async fn start(handler: Handler) -> Self {
        let received: Arc<Mutex<Vec<Received>>> = Arc::default();
        let handler = Arc::new(Mutex::new(handler));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (rx, hx) = (received.clone(), handler.clone());
        let app = axum::Router::new().fallback(move |req: axum::extract::Request| {
            let (rx, hx) = (rx.clone(), hx.clone());
            async move {
                let (parts, body) = req.into_parts();
                let body = body.collect().await.map(|b| b.to_bytes()).unwrap_or_default();
                let h = |n: &str| parts.headers.get(n).and_then(|v| v.to_str().ok()).map(str::to_string);
                let r = Received {
                    method: parts.method.to_string(),
                    target: parts.uri.path_and_query().map(|p| p.as_str().to_string()).unwrap_or_default(),
                    authorization: h("authorization"),
                    content_type: h("content-type"),
                    body: String::from_utf8_lossy(&body).into_owned(),
                };
                rx.lock().unwrap().push(r.clone());
                let f = hx.lock().unwrap().clone();
                let (status, headers, data) = f(&r);
                let mut resp = axum::response::Response::new(axum::body::Body::from(data));
                *resp.status_mut() = axum::http::StatusCode::from_u16(status).unwrap();
                for (k, v) in headers {
                    resp.headers_mut().append(axum::http::HeaderName::try_from(k).unwrap(), axum::http::HeaderValue::try_from(v).unwrap());
                }
                resp
            }
        });
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self { received, handler, port }
    }

    pub fn set_handler(&self, handler: Handler) {
        *self.handler.lock().unwrap() = handler;
    }

    pub fn take(&self) -> Vec<Received> {
        std::mem::take(&mut self.received.lock().unwrap())
    }

    pub fn origin(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

/// The fake Vaultwarden: `GET /alive` answers 200.
pub async fn health_server() -> FakeServer {
    FakeServer::start(Arc::new(|r: &Received| {
        let status = if r.target == "/alive" { 200 } else { 404 };
        (status, vec![("content-type".into(), "application/json".into())], b"\"ok\"".to_vec())
    }))
    .await
}

// ------------------------------------------------------------------ signing and host

fn core_descriptor() -> CoreDescriptor {
    CoreDescriptor::from_value(&json!({
        "contract": {"major": 1, "minor": 5},
        "contracts": [{"contract": "org.ozma.controller.core", "major": 1, "minor": 7}],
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
    ManifestVerifier::default_policy(&[ManifestKey { algorithm: "ml-dsa-65".into(), key_id: KEY_ID.into(), public_key: public_key() }]).unwrap()
}

/// The crate's manifest (`manifest.json`) for an implementation kind.
pub fn manifest(implementation: &str) -> ManifestDocument {
    let mut m = read_json("manifest.json")["manifest"].clone();
    m["implementation"] = json!(implementation);
    // This fixture predates ABI 1.2/1.4 route fields. The callback tests
    // exercise provider-to-core RPC payloads; edge routing uses host_r5.
    for route in m["routes"].as_array_mut().unwrap() {
        route.as_object_mut().unwrap().remove("credential");
        route.as_object_mut().unwrap().remove("browser_session");
    }
    sign(m)
}

/// The local-policy entries the contract lists (`capabilities/local-policy.json`).
pub fn route_policy() -> Value {
    json!({
        "unauthenticated": {CAP: {"write_routes": ["auth.login.public", "auth.token.public"]}},
        "browser_session": {},
        "set_cookie": {CAP: ["auth.login.public"]},
        "set_cookie_names": {CAP: ["ozma_session"]}
    })
}

/// One answer as a client sees it at the edge, with the capability's raw
/// headers before the edge filtered them.
#[derive(Debug, Clone)]
pub struct Answer {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
    /// The capability's own response headers (`None`: the edge answered).
    pub raw_headers: Option<Vec<(String, String)>>,
}

impl Answer {
    pub fn header(&self, n: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v.as_str())
    }

    pub fn raw_header(&self, n: &str) -> Option<&str> {
        self.raw_headers.as_ref()?.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v.as_str())
    }

    pub fn raw_set_cookies(&self) -> Vec<String> {
        self.raw_headers.iter().flatten().filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie")).map(|(_, v)| v.clone()).collect()
    }

    pub fn set_cookies(&self) -> Vec<String> {
        self.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie")).map(|(_, v)| v.clone()).collect()
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

pub fn scope(s: &str) -> Scope {
    serde_json::from_value(json!(s)).unwrap()
}

pub fn principal(subject: &str, scopes: &[Scope], session: Option<&str>, method: AuthMethod) -> Authenticated {
    Authenticated {
        principal: Principal { kind: PrincipalKind::User, id: PrincipalId::new(subject).unwrap() },
        scopes: scopes.to_vec(),
        session: session.map(|s| SessionId::new(s).unwrap()),
        auth_method: Some(method),
    }
}

/// The fixture's JWT principals.
pub fn fixture_principal(name: &str) -> Option<Authenticated> {
    let p = &fixture("http.json")["principals"][name];
    let subject = p["subject"].as_str()?;
    let scopes: Vec<Scope> = p["scopes"].as_array()?.iter().map(|s| scope(s.as_str().unwrap())).collect();
    Some(principal(subject, &scopes, None, AuthMethod::Jwt))
}

pub fn fault_answer(f: Fault) -> Answer {
    Answer { status: http_status(f), headers: vec![("content-type".into(), "application/json".into())], body: Bytes::from(error_body(f).to_string()), raw_headers: None }
}

/// The A4.5 rule for one capability `set-cookie` on a `set_cookie` route
/// (core contract `set_cookie_insecure`): a deletion is forwarded whatever
/// its flags; otherwise the name, `HttpOnly`, `SameSite` Lax or Strict and
/// no `Domain` are required, and `Secure` over TLS or when the route is not
/// listed in `set_cookie_insecure`.
pub fn a45_forwards(value: &str, tls: bool, insecure_listed: bool) -> bool {
    let Some(c) = SetCookie::parse(value) else { return false };
    if c.name != "ozma_session" {
        return false;
    }
    if c.is_deletion() {
        return true;
    }
    let same_site = c.get("samesite").is_some_and(|v| v.eq_ignore_ascii_case("lax") || v.eq_ignore_ascii_case("strict"));
    let secure_ok = c.has("secure") || (!tls && insecure_listed);
    c.has("httponly") && same_site && !c.has("domain") && secure_ok
}

// ------------------------------------------------------------------ recorder and probes

/// Delegates to identity-services and keeps the last raw response headers.
pub struct Recorder {
    pub inner: IdentityServices,
    pub last: Mutex<Option<Vec<(String, String)>>>,
}

#[async_trait]
impl Capability for Recorder {
    async fn lifecycle(&self, phase: Phase, cx: &Cx) -> Result<Option<String>, HandlerError> {
        self.inner.lifecycle(phase, cx).await
    }
    async fn http(&self, request: HttpRequest, cx: Cx) -> Result<HttpResponse, HandlerError> {
        let r = self.inner.http(request, cx).await?;
        *self.last.lock().unwrap() = Some(r.headers.clone());
        Ok(r)
    }
    async fn rpc(&self, request: RpcRequest, cx: Cx) -> Result<Value, HandlerError> {
        self.inner.rpc(request, cx).await
    }
}

/// A consumer capability that keeps its core client.
pub struct Probe {
    pub core: Mutex<Option<CoreClient>>,
}

#[async_trait]
impl Capability for Probe {
    async fn lifecycle(&self, phase: Phase, cx: &Cx) -> Result<Option<String>, HandlerError> {
        if phase == Phase::Serve {
            *self.core.lock().unwrap() = Some(cx.core.clone());
        }
        Ok(None)
    }
    async fn event(&self, _event: EventDelivery, _cx: Cx) -> Result<(), HandlerError> {
        Ok(())
    }
}

impl Probe {
    pub async fn validate(&self, _session_id: &str) -> Result<Value, FaultError> {
        Err(FaultError::new(Fault::Unsupported, "sessions are validated by the core edge"))
    }
}

// ------------------------------------------------------------------ harness

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    InProcess,
    Process,
}

pub struct Harness {
    pub host: Host,
    pub core: MockCore,
    pub svc: Option<IdentityServices>,
    pub recorder: Option<Arc<Recorder>>,
    pub runtime: Arc<RecordingRuntime>,
    pub health: FakeServer,
    pub probes: HashMap<String, Arc<Probe>>,
    pub state_dir: PathBuf,
    pub idp_dir: PathBuf,
    pub vault_dir: PathBuf,
    /// The controller origin of the Origin check.
    pub origin: String,
    child: Option<tokio::process::Child>,
    _dirs: Vec<tempfile::TempDir>,
}

/// Prepares the state directory before start.
pub type Prepare = Box<dyn FnOnce(&std::path::Path) + Send>;

/// Options of a harness.
pub struct Setup {
    pub mode: Mode,
    /// `identity-services.idp` setting (`None`: unset, IdP off).
    pub idp_setting: Option<Value>,
    /// `idp_config.json` in the `idp-config` lease.
    pub idp_file: Option<Value>,
    /// `identity-services.vaultwarden` setting; `{port}` is the fake's.
    pub vault_setting: Option<Value>,
    pub origin: String,
    /// Prepare the state directory before start.
    pub prepare: Option<Prepare>,
}

impl Default for Setup {
    fn default() -> Self {
        Setup { mode: Mode::InProcess, idp_setting: None, idp_file: None, vault_setting: None, origin: "http://ctrl.example.test".into(), prepare: None }
    }
}

/// The fixture capture's configuration for a scenario (`off`, `http`, `https`).
pub fn scenario_setup(scenario: &str) -> Setup {
    let doc = fixture("http.json");
    let src = &doc["source"];
    let issuer = src["issuers"].get(scenario).and_then(Value::as_str).unwrap_or("");
    let idp_file = json!({"issuer_url": issuer, "social_providers": src["social_providers"], "session_ttl_seconds": src["session_ttl_seconds"]});
    Setup {
        idp_setting: (scenario != "off").then(|| json!({"enabled": true})),
        idp_file: (scenario != "off").then_some(idp_file),
        vault_setting: (scenario == "http").then(|| json!({"enabled": true, "port": "{port}", "runtime": "docker"})),
        origin: if issuer.is_empty() { "http://testserver".into() } else { issuer.into() },
        ..Setup::default()
    }
}

fn subst_port(v: &Value, port: u16) -> Value {
    match v {
        Value::String(s) if s == "{port}" => json!(port),
        Value::Object(m) => Value::Object(m.iter().map(|(k, x)| (k.clone(), subst_port(x, port))).collect()),
        other => other.clone(),
    }
}

impl Harness {
    pub async fn scenario(name: &str) -> Self {
        Self::new(scenario_setup(name)).await
    }

    pub async fn new(setup: Setup) -> Self {
        let health = health_server().await;
        let core = MockCore::new();
        if let Some(s) = &setup.idp_setting {
            core.set("identity-services.idp", s.clone());
        }
        if let Some(s) = &setup.vault_setting {
            core.set("identity-services.vaultwarden", subst_port(s, health.port));
        }
        let mut config = HostConfig::new(core_descriptor());
        config.route_policy = serde_json::from_value(route_policy()).unwrap();
        let host = Host::new(config, verifier(), Arc::new(core.clone()));
        let tmp = tempfile::tempdir().unwrap();
        let state_dir = tmp.path().join("state");
        let idp_dir = tmp.path().join("idp");
        let vault_dir = tmp.path().join("vault-data");
        for d in [&state_dir, &idp_dir] {
            std::fs::create_dir_all(d).unwrap();
        }
        if let Some(f) = &setup.idp_file {
            std::fs::write(idp_dir.join("idp_config.json"), serde_json::to_vec(f).unwrap()).unwrap();
        }
        if let Some(p) = setup.prepare {
            p(&state_dir);
        }
        let mut probes = HashMap::new();
        let runtime = Arc::new(RecordingRuntime::new(CONTAINER_ID));
        let (mut svc, mut recorder, mut child) = (None, None, None);
        match setup.mode {
            Mode::InProcess => {
                let ticket = host.admit(&manifest("rust-inproc")).unwrap();
                let s = IdentityServices::new(Config {
                    state_dir: Some(state_dir.clone()),
                    idp_config_dir: Some(idp_dir.clone()),
                    vault_data_dir: Some(vault_dir.clone()),
                    runtime: runtime.clone(),
                    background: false,
                    mesh: MESH.into(),
                });
                let r = Arc::new(Recorder { inner: s.clone(), last: Mutex::new(None) });
                host.attach_in_process(&ticket, r.clone());
                host.activate(&ticket).await.unwrap();
                svc = Some(s);
                recorder = Some(r);
            }
            Mode::Process => {
                let socket = tmp.path().join("core.sock");
                host.serve_unix(&socket).unwrap();
                let doc = manifest("rust-process");
                let path = tmp.path().join("identity-services.manifest.json");
                std::fs::write(&path, serde_json::to_vec(&doc.to_value()).unwrap()).unwrap();
                let ticket = host.admit(&doc).unwrap();
                let c = tokio::process::Command::new(env!("CARGO_BIN_EXE_ozma-identity-services-capability"))
                    .arg("--manifest")
                    .arg(&path)
                    .arg("--state-dir")
                    .arg(&state_dir)
                    .arg("--idp-config-dir")
                    .arg(&idp_dir)
                    .arg("--vault-data-dir")
                    .arg(&vault_dir)
                    .envs(host.launch_environment(&ticket))
                    .env("RUST_LOG", "warn")
                    .kill_on_drop(true)
                    .spawn()
                    .unwrap();
                child = Some(c);
                host.activate(&ticket).await.unwrap();
            }
        }
        for id in ["network-services", "audio"] {
            let probe = Arc::new(Probe { core: Mutex::new(None) });
            let doc = sign(json!({
                "id": id, "version": "1.0.0", "contract": {"major": 1, "minor": 1},
                "implementation": "rust-inproc", "origin": {"kind": "in-tree"}, "entrypoint": format!("probe-{id}"),
                "provides": [], "requires": [{"contract": CONTRACT, "major": 1, "min_minor": 0, "methods": ["idp.validate_session"]}], "routes": [],
                "events": {"publish": [], "subscribe": []}, "resources": [],
                "dispatch": {"template": {"id": format!("controller.{id}"), "revision": "1"}, "instance_key": "singleton"}
            }));
            let ticket = host.admit(&doc).unwrap_or_else(|e| panic!("admit {id}: {e}"));
            host.attach_in_process(&ticket, probe.clone());
            host.activate(&ticket).await.unwrap_or_else(|e| panic!("activate {id}: {e}"));
            probes.insert(id.to_string(), probe);
        }
        Harness { host, core, svc, recorder, runtime, health, probes, state_dir, idp_dir, vault_dir, origin: setup.origin, child, _dirs: vec![tmp] }
    }

    pub fn svc(&self) -> &IdentityServices {
        self.svc.as_ref().expect("in-process identity-services")
    }

    pub fn probe(&self, id: &str) -> &Probe {
        &self.probes[id]
    }

    /// The mock edge checks browser sessions from the mock core's session table.
    pub async fn validate(&self, session_id: &str) -> Value {
        let user_id = self.core.state.lock().unwrap().sessions.get(session_id).cloned();
        json!({"valid": user_id.is_some(), "user_id": user_id})
    }

    /// The edge's browser-session step (EDGE-BROWSER-SESSION): the
    /// principal for a cookie, or `None` (the request then has no
    /// credential).
    pub async fn browser_principal(&self, cookie: &str) -> Option<Authenticated> {
        let v = self.validate(cookie).await;
        if v["valid"] != true {
            return None;
        }
        let id = v["user_id"].as_str()?;
        let u = self.core.state.lock().unwrap().users.iter().find(|u| u.id == id).cloned()?;
        let scopes: Vec<Scope> = role_scopes(&u.role).iter().map(|s| scope(s)).collect();
        Some(principal(id, &scopes, Some(cookie), AuthMethod::BrowserSession))
    }

    /// A request through the edge model and the host. `cookie` is an
    /// `ozma_session` value; on `browser_session` routes without `auth` it
    /// becomes the principal, and write methods there get the Origin check.
    #[allow(clippy::too_many_arguments)]
    pub async fn edge(&self, method: &str, path: &str, query: &str, mut headers: Vec<(String, String)>, body: Option<Vec<u8>>, auth: Option<Authenticated>, cookie: Option<&str>) -> Answer {
        let browser_route = matches!(path, "/auth/userinfo" | "/auth/logout");
        let mut auth = auth;
        if browser_route && auth.is_none() {
            if let Some(c) = cookie {
                if let Some(code) = ozma_capability::host::browser_session_origin(Method::parse(method).unwrap(), &headers, &self.origin) {
                    return Answer { status: code, headers: vec![], body: Bytes::new(), raw_headers: None };
                }
                auth = self.browser_principal(c).await;
            }
        }
        if let Some(r) = &self.recorder {
            *r.last.lock().unwrap() = None;
        }
        if !headers.iter().any(|(k, _)| k == "host") {
            headers.push(("host".into(), "testserver".into()));
        }
        let headers = ozma_capability::host::edge_request_headers(headers);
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
        let outcome = self.host.http(call).await;
        let raw = self.recorder.as_ref().and_then(|r| r.last.lock().unwrap().clone());
        match outcome {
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
                Answer { status, headers, body, raw_headers: raw }
            }
            HttpOutcome::Fault(f) => fault_answer(f),
            HttpOutcome::Unauthenticated => Answer { status: 401, headers: vec![], body: Bytes::from_static(br#"{"detail":"unauthenticated"}"#), raw_headers: None },
            HttpOutcome::NotFound => Answer { status: 404, headers: vec![], body: Bytes::from_static(br#"{"detail":"not_found"}"#), raw_headers: None },
            HttpOutcome::MethodNotAllowed => Answer { status: 405, headers: vec![], body: Bytes::new(), raw_headers: None },
            HttpOutcome::PayloadTooLarge => Answer { status: 413, headers: vec![], body: Bytes::new(), raw_headers: None },
            other => panic!("unexpected outcome {other:?}"),
        }
    }

    pub async fn get(&self, path: &str, query: &str, auth: Option<Authenticated>, cookie: Option<&str>) -> Answer {
        self.edge("GET", path, query, vec![], None, auth, cookie).await
    }

    pub async fn post_form(&self, path: &str, body: &str) -> Answer {
        self.edge("POST", path, "", vec![("content-type".into(), "application/x-www-form-urlencoded".into())], Some(body.as_bytes().to_vec()), None, None).await
    }

    /// Password login through the edge; the session ID from the raw cookie.
    pub async fn login(&self, username: &str, password: &str) -> String {
        let body = ozma_identity_services::pyhttp::urlencode([("username", username), ("password", password)]);
        let a = self.post_form("/auth/login", &body).await;
        assert_eq!(a.status, 303, "{}", a.text());
        let c = SetCookie::parse(&a.raw_set_cookies()[0]).unwrap();
        c.value
    }

    /// Dispatch directly to the in-process capability with an explicit
    /// caller (the proposed authorize route, forwarded `authorization`).
    #[allow(clippy::too_many_arguments)]
    pub async fn direct(&self, route: &str, method: Method, path: &str, query: &str, headers: Vec<(String, String)>, body: Option<Vec<u8>>, who: ozma_identity_services::handlers::Who) -> Answer {
        let core = self.svc().core().expect("serving");
        let req = HttpRequest {
            route: route.into(),
            method,
            path: path.into(),
            query: query.into(),
            headers,
            body: match body {
                Some(b) => ozma_capability::capability::Body::Inline(Bytes::from(b)),
                None => ozma_capability::capability::Body::Empty,
            },
            context: Default::default(),
        };
        let r = self.svc().dispatch(&core, req, who).await;
        let body = match r.body {
            ozma_capability::ResponseBody::Full(b) => b,
            _ => panic!("streamed"),
        };
        Answer { status: r.status, headers: r.headers.clone(), body, raw_headers: Some(r.headers) }
    }

    pub async fn stop(mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill().await;
        }
    }
}

/// A browser-session caller for direct dispatch.
pub fn who_session(user_id: &str, sid: &str) -> ozma_identity_services::handlers::Who {
    ozma_identity_services::handlers::Who { principal: Some(user_id.into()), session: Some(sid.into()), auth_method: Some(AuthMethod::BrowserSession), authenticated_at_ms: None }
}

pub async fn settle() {
    tokio::time::sleep(Duration::from_millis(20)).await;
}
