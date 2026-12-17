// SPDX-License-Identifier: AGPL-3.0-only
//! Replays `fixtures/http.json` (captured from the Python controller by
//! `fixtures/capture.py`) through the B1 host, the mock core and the fake
//! Ozma Connect and peer controller, and compares every answer, legacy
//! event, Connect request and WireGuard command after these
//! normalisations (README, *Fixtures*):
//!
//! * N1 random values (tokens, registration IDs, fingerprints and serials of
//!   freshly issued leaves, rotated CAs) are bound to placeholders in order
//!   of first appearance on each side; certificates are compared by their
//!   summary (CN, CA flag, issuer CN, SAN-bound fingerprint, validity days).
//! * N2 fake server ports are masked.
//! * N3 `volatile` values (clock readings, signatures, signed payloads) are
//!   compared by type; signatures are verified instead (`tests/pki.rs`).
//! * N4 legacy events `{type, ...}` are compared with topic
//!   `org.ozma.controller.mesh-connect.<type>` carrying the rest.
//! * N5 `mesh.ca.enroll.public` takes its token as the route credential
//!   (`context.credential`), so the step is dispatched in process with the
//!   bearer header moved there (the B1 host strips `authorization`).

mod support;

use std::time::Duration;

use base64::Engine;
use ozma_capability::host::LocalEvent;
use ozma_mesh_connect::handlers::{self, Extras, Who};
use ozma_mesh_connect::util::B64;
use ozma_mesh_connect::x509::{pem_blocks, Cert};
use p256::ecdsa::signature::Signer;
use p256::pkcs8::DecodePrivateKey;
use serde_json::{json, Map, Value};
use support::*;

/// Steps whose answer differs from legacy by design (README, *Differences*).
const CLASSIFIED: &[(&str, &str)] = &[
    ("rpc-list-objects", "contract: limit is bounded 1..1000 by the schema (invalid_request); legacy clamped 5000 to 1000"),
    ("revocations-user", "ABI 1.1 edge rejects user principals on node-only routes before capability dispatch"),
    ("turn-user", "ABI 1.1 edge rejects user principals on node-only routes before capability dispatch"),
];

/// Maps random values to placeholders in first-appearance order.
#[derive(Default)]
struct Binder {
    seen: Vec<String>,
}

impl Binder {
    fn bind(&mut self, v: &str) -> String {
        let i = match self.seen.iter().position(|x| x == v) {
            Some(i) => i,
            None => {
                self.seen.push(v.to_string());
                self.seen.len() - 1
            }
        };
        format!("<#{i}>")
    }
}

fn is_hex(b: u8) -> bool {
    b.is_ascii_digit() || (b'a'..=b'f').contains(&b)
}

/// Replace runs of 30+ lowercase hex digits (fingerprints, serials) and the
/// named saved values.
fn bind_text(s: &str, b: &mut Binder, saved: &[(String, String)]) -> String {
    let mut s = s.to_string();
    for (name, value) in saved {
        if !value.is_empty() {
            s = s.replace(value.as_str(), &format!("{{{name}}}"));
        }
    }
    let bytes = s.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    while i < bytes.len() {
        if is_hex(bytes[i]) && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric()) {
            let mut j = i;
            while j < bytes.len() && is_hex(bytes[j]) {
                j += 1;
            }
            if j - i >= 30 && (j == bytes.len() || !bytes[j].is_ascii_alphanumeric()) {
                out.push_str(&b.bind(&s[i..j]));
                i = j;
                continue;
            }
        }
        let c = s[i..].chars().next().unwrap();
        out.push(c);
        i += c.len_utf8();
    }
    out
}

fn cert_summary(pem: &str, b: &mut Binder) -> String {
    pem_blocks(pem, "CERTIFICATE")
        .iter()
        .map(|der| match Cert::parse(der) {
            Some(c) => {
                let issuer = issuer_cn(der);
                format!("CERT[cn={:?},ca={:?},issuer={issuer},fp={},days={}]", c.common_names, c.is_ca, b.bind(&c.fingerprint()), ((c.not_after - c.not_before) as f64 / 86_400.0).round())
            }
            None => "CERT[unparsable]".into(),
        })
        .collect::<Vec<_>>()
        .join("+")
}

fn issuer_cn(der: &[u8]) -> String {
    use x509_parser::prelude::FromDer;
    x509_parser::prelude::X509Certificate::from_der(der)
        .ok()
        .and_then(|(_, c)| c.issuer().iter_common_name().next().and_then(|a| a.as_str().ok().map(str::to_string)))
        .unwrap_or_default()
}

fn type_tag(v: &Value) -> Value {
    json!(match v {
        Value::Null => "<null>",
        Value::Bool(_) => "<bool>",
        Value::Number(_) => "<number>",
        Value::String(_) => "<string>",
        Value::Array(_) => "<array>",
        Value::Object(_) => "<object>",
    })
}

fn pointers(v: &Value, parts: &[&str], prefix: String, out: &mut Vec<String>) {
    let Some((head, rest)) = parts.split_first() else {
        out.push(prefix);
        return;
    };
    let keys: Vec<String> = if *head == "*" {
        match v {
            Value::Array(a) => (0..a.len()).map(|i| i.to_string()).collect(),
            Value::Object(o) => o.keys().cloned().collect(),
            _ => vec![],
        }
    } else {
        vec![head.to_string()]
    };
    for k in keys {
        let child = match v {
            Value::Array(a) => k.parse::<usize>().ok().and_then(|i| a.get(i)),
            Value::Object(o) => o.get(&k),
            _ => None,
        };
        if let Some(c) = child {
            pointers(c, rest, format!("{prefix}/{k}"), out);
        }
    }
}

fn mask_volatile(v: &mut Value, volatile: &[String]) {
    for p in volatile.iter().filter(|p| p.starts_with('/')) {
        let mut found = Vec::new();
        let parts: Vec<&str> = p[1..].split('/').collect();
        pointers(v, &parts, String::new(), &mut found);
        for f in found {
            if let Some(x) = v.pointer_mut(&f) {
                *x = type_tag(x);
            }
        }
    }
}

fn canon(v: &Value, b: &mut Binder, saved: &[(String, String)]) -> Value {
    match v {
        Value::String(s) if s.contains("-----BEGIN CERTIFICATE-----") => json!(cert_summary(s, b)),
        Value::String(s) => json!(bind_text(s, b, saved)),
        Value::Array(a) => Value::Array(a.iter().map(|x| canon(x, b, saved)).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (k.clone(), canon(x, b, saved))).collect()),
        other => other.clone(),
    }
}

/// A body as compared: JSON canonicalised, or the text.
fn compare_body(text: &str, volatile: &[String], b: &mut Binder, saved: &[(String, String)]) -> String {
    match serde_json::from_str::<Value>(text) {
        Ok(mut v) => {
            mask_volatile(&mut v, volatile);
            canon(&v, b, saved).to_string()
        }
        Err(_) => text.to_string(),
    }
}

fn received(v: &[Received], ports: &[(String, u16)], volatile: &[String]) -> Vec<Value> {
    v.iter()
        .map(|r| {
            let mut body = r.body.clone();
            if let Ok(mut j) = serde_json::from_str::<Value>(&body) {
                for p in volatile.iter().filter_map(|p| p.strip_prefix("connect_body:")) {
                    if let Some(x) = j.get_mut(p) {
                        *x = type_tag(x);
                    }
                }
                body = j.to_string();
            }
            json!({"method": r.method, "target": mask(&r.target, ports), "authorization": r.authorization, "content_type": r.content_type, "body": body})
        })
        .collect()
}

fn legacy_received(v: &Value, volatile: &[String]) -> Vec<Value> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|r| {
            let mut r = r.clone();
            if let Ok(mut j) = serde_json::from_str::<Value>(r["body"].as_str().unwrap_or("")) {
                for p in volatile.iter().filter_map(|p| p.strip_prefix("connect_body:")) {
                    if let Some(x) = j.get_mut(p) {
                        *x = type_tag(x);
                    }
                }
                r["body"] = json!(j.to_string());
            }
            r
        })
        .collect()
}

fn event_view(topic: &str, data: &Map<String, Value>) -> Value {
    let t = topic.strip_prefix(&format!("{MC}.")).unwrap_or(topic);
    let mut m = Map::new();
    m.insert("type".into(), json!(t));
    for (k, v) in data {
        m.insert(k.clone(), v.clone());
    }
    let mut v = Value::Object(m);
    mask_volatile(&mut v, &["/peer/last_seen".to_string()]);
    v
}

/// The consumer that calls `method` (its `requires[].methods`).
fn caller_of(method: &str) -> &'static str {
    for (c, ms) in [
        ("audio", &["connect.get_mic_curves"][..]),
        ("cameras", &["connect.api_delete", "connect.api_post"][..]),
        ("screens", &["connect.fetch_connect_app", "connect.list_connect_apps", "connect.publish_app"][..]),
        ("storage-backup", &["connect.download_storage_object", "connect.get_storage_quota", "connect.list_storage_objects", "connect.upload_storage_object"][..]),
    ] {
        if ms.contains(&method) {
            return c;
        }
    }
    "network-services"
}

struct Run {
    h: Harness,
    events: tokio::sync::mpsc::Receiver<LocalEvent>,
    /// Python value -> Rust value of saved tokens and bound certificates.
    swap: Vec<(String, String)>,
    /// Names of saved values for canonicalisation, per side.
    saved_py: Vec<(String, String)>,
    saved_rs: Vec<(String, String)>,
    bind_py: Binder,
    bind_rs: Binder,
}

impl Run {
    fn fill(&self, s: &str) -> String {
        let mut s = s.to_string();
        for (py, rs) in &self.swap {
            s = s.replace(py.as_str(), rs.as_str());
        }
        s
    }

    fn fill_ports(&self, v: &Value) -> Value {
        subst(v, &self.h.ports)
    }
}

fn encrypted_object() -> Value {
    let c = crypto();
    json!({"status": 200, "headers": [["content-type", "application/json"]],
           "body": json!({"data_b64": c["nacl"]["boxed_b64"], "encrypted": true}).to_string()})
}

fn script(v: &Value, ports: &[(String, u16)]) -> Value {
    let mut out = Map::new();
    for (k, s) in v.as_object().cloned().unwrap_or_default() {
        out.insert(k, if s == "{encrypted_object}" { encrypted_object() } else { subst(&s, ports) });
    }
    Value::Object(out)
}

async fn http_step(r: &mut Run, step: &Value) -> (u16, String) {
    let req = &step["request"];
    let method = req["method"].as_str().unwrap();
    let path = r.fill(&mask_back(req["path"].as_str().unwrap(), &r.h.ports));
    let query = r.fill(req.get("query").and_then(Value::as_str).unwrap_or(""));
    let mut headers: Vec<(String, String)> = req.get("headers").and_then(Value::as_array).cloned().unwrap_or_default().iter().map(|h| (h[0].as_str().unwrap().to_lowercase(), r.fill(h[1].as_str().unwrap()))).collect();
    let body = req.get("body").and_then(Value::as_str).map(|b| r.fill(&mask_back(b, &r.h.ports)).into_bytes());
    let principal = step["principal"].as_str();
    if step["route"] == "mesh.ca.enroll.public" {
        // N5: the bearer header is the route credential.
        let credential = headers.iter().find(|(k, _)| k == "authorization").map(|(_, v)| v.trim_start_matches("Bearer ").to_string());
        headers.retain(|(k, _)| k != "authorization");
        let mc = r.h.mc();
        let core = mc.core().unwrap();
        let hr = ozma_capability::HttpRequest {
            route: "mesh.ca.enroll.public".into(),
            method: ozma_capability::manifest::Method::Post,
            path: path.clone(),
            query,
            headers,
            body: match body {
                Some(b) => ozma_capability::capability::Body::Inline(bytes::Bytes::from(b)),
                None => ozma_capability::capability::Body::Empty,
            },
            context: ozma_capability::context::HttpContext::anonymous(),
        };
        let out = handlers::dispatch(mc, &core, ozma_mesh_connect::request::Req::new(hr), Who::default(), Extras { client_cert_der: None, credential }).await;
        let resp: ozma_capability::HttpResponse = out.into();
        let text = match resp.body {
            ozma_capability::capability::ResponseBody::Full(b) => String::from_utf8_lossy(&b).to_string(),
            _ => String::new(),
        };
        return (resp.status, text);
    }
    let a = r.h.request(method, &path, &query, headers, body, who(principal)).await;
    (a.status, a.text())
}

/// Undo the capture's port masking (`:{connect_port}` -> `:<port>`).
fn mask_back(s: &str, ports: &[(String, u16)]) -> String {
    let mut s = s.to_string();
    for (k, p) in ports {
        s = s.replace(&format!("{{{k}}}"), &p.to_string());
    }
    s
}

async fn renew_step(r: &mut Run, step: &Value) -> Value {
    let args = &step["args"];
    let mc = r.h.mc();
    let core = mc.core().unwrap();
    let cert_pem = r.fill(args["client_cert"].as_str().unwrap());
    let Some(cert) = Cert::from_pem(&cert_pem) else { return json!({"status": 0, "body": "client certificate not bound (earlier step failed)"}) };
    let csr_pem = args["csr_pem"].as_str().unwrap();
    let csr = ozma_mesh_connect::x509::parse_csr(&ozma_mesh_connect::x509::pem_block(csr_pem, "CERTIFICATE REQUEST").unwrap()).unwrap();
    let (user, device) = cert.common_names[0].split_once(':').unwrap();
    let ts = ozma_mesh_connect::util::now_secs();
    let mut payload = ozma_mesh_connect::mobile::renew_proof_payload(&cert.fingerprint(), &csr.spki.sha256_hex(), user, device, ts, ts + 120);
    if args["proof"] == "bad" {
        payload.extend_from_slice(b"tampered");
    }
    let key = p256::ecdsa::SigningKey::from_pkcs8_pem(crypto()["material"][args["key"].as_str().unwrap()].as_str().unwrap()).unwrap();
    let sig: p256::ecdsa::Signature = key.sign(&payload);
    let mut body = Map::new();
    body.insert("csr_pem".into(), json!(csr_pem));
    body.insert("renew_proof".into(), json!({"signature": B64.encode(sig.to_der().as_bytes()), "timestamp": ts, "expires_at": ts + 120}));
    if let Some(d) = args.get("device_id") {
        body.insert("device_id".into(), d.clone());
    }
    match mc.mobile().unwrap().renew(&core, Some(&cert.der), &body).await {
        Ok(v) => json!({"status": 200, "body": v}),
        Err(ozma_mesh_connect::mobile::Fail::Mobile(e)) => json!({"status": e.status, "body": {"detail": {"code": e.code, "message": e.message}}}),
        Err(other) => panic!("renew: {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fixture_steps_match_legacy() {
    let doc = fixture("http.json");
    let h = Harness::new().await;
    let events = h.subscribe_all();
    let mut r = Run { h, events, swap: vec![], saved_py: vec![], saved_rs: vec![], bind_py: Binder::default(), bind_rs: Binder::default() };
    let mut failures = Vec::new();
    let mut classified = Vec::new();
    let mut exact = 0;
    for step in doc["steps"].as_array().unwrap() {
        let id = step["id"].as_str().unwrap();
        let volatile: Vec<String> = step.get("volatile").and_then(Value::as_array).map(|a| a.iter().map(|v| v.as_str().unwrap().to_string()).collect()).unwrap_or_default();
        r.h.connect.routes(&script(&step["connect"], &r.h.ports));
        r.h.peer.routes(&script(&step["peer"], &r.h.ports));
        r.h.connect.take();
        r.h.peer.take();
        r.h.dataplane.commands.lock().unwrap().clear();
        while r.events.try_recv().is_ok() {}
        let mut diffs: Vec<String> = Vec::new();
        match step["kind"].as_str().unwrap() {
            "http" => {
                let (status, text) = http_step(&mut r, step).await;
                let want = &step["response"];
                let want_text = &mask_back(want.get("body").and_then(Value::as_str).unwrap_or(""), &r.h.ports);
                let want_text = want_text.as_str();
                // Saved values bind before the comparison of their own step.
                if let (Some(name), Ok(py), Ok(rs)) = (step.get("save").and_then(Value::as_str), serde_json::from_str::<Value>(want_text), serde_json::from_str::<Value>(&text)) {
                    let key = |v: &Value| v.get("token").or_else(|| v.get("registration_id")).and_then(Value::as_str).unwrap_or("").to_string();
                    r.swap.push((key(&py), key(&rs)));
                    r.saved_py.push((name.into(), key(&py)));
                    r.saved_rs.push((name.into(), key(&rs)));
                }
                if status as u64 != want["status"].as_u64().unwrap() {
                    diffs.push(format!("status {status} != {}: {text}", want["status"]));
                } else {
                    let a = compare_body(want_text, &volatile, &mut r.bind_py, &r.saved_py);
                    let b = compare_body(&text, &volatile, &mut r.bind_rs, &r.saved_rs);
                    if a != b {
                        diffs.push(format!("body\n  legacy {a}\n  rust   {b}"));
                    }
                }
                if let (Some(binds), Ok(py), Ok(rs)) = (step.get("bind").and_then(Value::as_array), serde_json::from_str::<Value>(want_text), serde_json::from_str::<Value>(&text)) {
                    if !binds.is_empty() {
                        let pem = |v: &Value| v.get("mesh_ca_certificate").or_else(|| v.get("mtls_certificate_pem")).and_then(Value::as_str).unwrap_or("").to_string();
                        if !pem(&py).is_empty() {
                            r.swap.push((pem(&py), pem(&rs)));
                        }
                    }
                }
            }
            "rpc" => {
                let method = step["method"].as_str().unwrap();
                let args = r.fill_ports(&step["args"]).as_object().cloned().unwrap();
                let caller = step.get("caller").and_then(Value::as_str).unwrap_or_else(|| caller_of(method));
                let got = if caller == "core" {
                    r.h.mc().core_callback(method, args).await.map_err(|e| format!("{e}"))
                } else {
                    r.h.consumer(caller).call(method, Value::Object(args)).await.map_err(|e| format!("{:?}", e.fault))
                };
                match (step.get("result"), step.get("exception"), got) {
                    (Some(want), _, Ok(v)) => {
                        let (mut w, mut g) = (want.clone(), v);
                        mask_volatile(&mut w, &volatile);
                        mask_volatile(&mut g, &volatile);
                        let a = canon(&w, &mut r.bind_py, &r.saved_py).to_string();
                        let b = canon(&g, &mut r.bind_rs, &r.saved_rs).to_string();
                        if a != b {
                            diffs.push(format!("result\n  legacy {a}\n  rust   {b}"));
                        }
                    }
                    (_, Some(_), Err(_)) => {}
                    (w, e, g) => diffs.push(format!("outcome: legacy {w:?}/{e:?}, rust {g:?}")),
                }
            }
            _ => {
                let got = renew_step(&mut r, step).await;
                let want = &step["response"];
                if got["status"] != want["status"] {
                    diffs.push(format!("status {} != {}: {}", got["status"], want["status"], got["body"]));
                } else {
                    let (mut w, mut g) = (want["body"].clone(), got["body"].clone());
                    mask_volatile(&mut w, &volatile);
                    mask_volatile(&mut g, &volatile);
                    let a = canon(&w, &mut r.bind_py, &r.saved_py).to_string();
                    let b = canon(&g, &mut r.bind_rs, &r.saved_rs).to_string();
                    if a != b {
                        diffs.push(format!("body\n  legacy {a}\n  rust   {b}"));
                    }
                    if step["args"]["key"] == "m1" && want["status"] == 200 {
                        r.swap.push((want["body"]["mtls_certificate_pem"].as_str().unwrap().into(), got["body"]["mtls_certificate_pem"].as_str().unwrap().into()));
                    }
                }
            }
        }
        // Background Connect calls (logout) and event delivery.
        r.h.mc().connect_idle().await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        let mut got_events = Vec::new();
        while let Ok(e) = r.events.try_recv() {
            if !e.topic.contains(".tunnel.") {
                got_events.push(event_view(&e.topic, &e.data));
            }
        }
        let want_events: Vec<Value> = step["events"].as_array().unwrap().iter().map(|e| {
            let mut e = e.clone();
            mask_volatile(&mut e, &["/peer/last_seen".to_string()]);
            subst(&e, &r.h.ports)
        }).collect();
        if want_events != got_events {
            diffs.push(format!("events\n  legacy {want_events:?}\n  rust   {got_events:?}"));
        }
        if !volatile.iter().any(|v| v == "connect_received") {
            let want = legacy_received(&step["connect_received"], &volatile);
            let got = received(&r.h.connect.take(), &r.h.ports, &volatile);
            if want != got {
                diffs.push(format!("connect requests\n  legacy {want:?}\n  rust   {got:?}"));
            }
        }
        let want_peer = legacy_received(&step["peer_received"], &volatile);
        let got_peer = received(&r.h.peer.take(), &r.h.ports, &volatile);
        if want_peer != got_peer {
            diffs.push(format!("peer requests\n  legacy {want_peer:?}\n  rust   {got_peer:?}"));
        }
        let want_wg: Vec<Vec<String>> = serde_json::from_value(step["wg_commands"].clone()).unwrap();
        let got_wg = r.h.dataplane.commands.lock().unwrap().clone();
        if want_wg != got_wg {
            diffs.push(format!("wg commands\n  legacy {want_wg:?}\n  rust   {got_wg:?}"));
        }
        match (diffs.is_empty(), CLASSIFIED.iter().find(|(c, _)| *c == id)) {
            (true, None) => exact += 1,
            (true, Some(_)) => failures.push(format!("{id}: classified difference no longer differs")),
            (false, Some((_, why))) => classified.push(format!("{id}: {why}")),
            (false, None) => failures.push(format!("{id}: {}", diffs.join("\n"))),
        }
    }
    println!("{exact} steps exact, {} classified:\n{}", classified.len(), classified.join("\n"));
    assert!(failures.is_empty(), "{} steps differ:\n{}", failures.len(), failures.join("\n\n"));
}
