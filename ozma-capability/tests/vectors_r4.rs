// SPDX-License-Identifier: AGPL-3.0-only
//! The SDK's revision 4 (contract ABI 1.1) vectors, the `revision_4`
//! sections of `capability-wire-v1.json` and `controller-capability-v1.json`
//! (sdk-a44 at 3a38e61 by default), through the crate.
//!
//! Sections that apply to the HTTP edge's CORS answers live with the
//! controller edge (`ozma-controller/tests/vectors_r4_edge.rs`).

mod common;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use ozma_capability::canonical::{canonical, request_digest};
use ozma_capability::context::{Principal, PrincipalId, PrincipalKind};
use ozma_capability::edge::{edge_error_body, edge_scope_allows, ErrorProfile};
use ozma_capability::fault::fault_name;
use ozma_capability::host::{browser_session_origin, edge_query, edge_request_headers, edge_response_headers};
use ozma_capability::leases::{Holder, LeaseTable, ResourceKey};
use ozma_capability::lifecycle::{Lifecycle, LifecycleState, Liveness, LivenessProbe};
use ozma_capability::manifest::{LeaseKind, LeaseUse, Manifest, ManifestDocument, ManifestError, Method, RouteKind};
use ozma_capability::protocol::{
    check_core_request, check_on_behalf_of, exchange_call, forwarded_rpc, route_rpc, Binding, CapabilityFrameError,
    CoreConnection, Exchange, HelloGate, InflightAuthority, ProviderState, ReceiveError, Received, SocketState,
};
use ozma_capability::receipts::{needs_receipt, Begin, ReceiptScope, Receipts};
use ozma_capability::routes::{resolve_head, resolve_request, Resolution, RouteShape, TemplateMatcher};
use ozma_capability::scopes::Scope;
use ozma_capability::set::{resolve_host, verify_set, CoreDescriptor, RoutePolicy, SetRules};
use ozma_capability::signing::{check_signature_shape, CompositeEncoding, ManifestKey, ManifestVerifier, UnknownAlgorithms};
use ozma_capability::streams::{StreamKind, CLOSE_TOO_BIG};
use ozma_capability::topics::WildcardTopics;
use ozma_capability::wire::{
    self, check_lease_grants, edge_request_body, parse_request, websocket_message, Assembled, BodyEnd, ChunkKind,
    CoreReceipts, LeaseGrant, MessageAssembler, MessagePlan, Operation, Phase, Request, RequestEnvelope, RpcPayload,
    Sent, WireResult,
};
use ozma_capability::Rules;
use serde_json::{json, Value};

use common::{golden, patched};

fn wire_r4() -> Option<(Value, Value)> {
    let w = golden("capability-wire-v1.json")?;
    let r4 = w.get("revision_4")?.clone();
    Some((w, r4))
}

fn manifest_r4() -> Option<(Value, Value)> {
    let m = golden("controller-capability-v1.json")?;
    let r4 = m.get("revision_4")?.clone();
    Some((m, r4))
}

fn doc(v: &Value) -> Result<ManifestDocument, ManifestError> {
    let d = ManifestDocument::from_value(v.clone())?;
    check_signature_shape(&d.signatures, ozma_crypto_suite::default_registry(), UnknownAlgorithms::Ignore)?;
    ozma_capability::manifest::validate_rules(&d.manifest, &TemplateMatcher)?;
    Ok(d)
}

/// The manifests by ID: draft 1's and revision 4's `example.edge`.
fn manifests(m: &Value) -> BTreeMap<String, Value> {
    let mut out: BTreeMap<String, Value> =
        m["manifests"].as_object().unwrap().iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    for (k, v) in m["manifests_r4"].as_object().unwrap() {
        out.insert(k.clone(), v.clone());
    }
    out
}

fn manifest_of(m: &Value, id: &str) -> Arc<Manifest> {
    Arc::new(doc(&manifests(m)[id]).unwrap().manifest)
}

fn label<T>(r: Result<T, ozma_capability::FaultError>) -> String {
    match r {
        Ok(_) => "ok".into(),
        Err(f) => fault_name(f.fault).into(),
    }
}

fn expect_reject(result: Result<impl std::fmt::Debug, ManifestError>, case: &Value) {
    let reason = case["reason"].as_str().unwrap();
    let name = case["name"].as_str().unwrap();
    match result {
        Ok(v) => panic!("{name}: accepted {v:?}, expected {reason}"),
        Err(e) if reason == "schema" => assert!(e.is_schema(), "{name}: {e} is not a schema error"),
        Err(e) => {
            assert!(!e.is_schema(), "{name}: schema error {e}, expected rule {reason}");
            assert!(e.to_string().contains(reason), "{name}: {e} does not contain {reason}");
        }
    }
}

fn frame(text: &str) -> Vec<u8> {
    let mut out = (text.len() as u32).to_be_bytes().to_vec();
    out.extend_from_slice(text.as_bytes());
    out
}

fn parse(text: &str) -> RequestEnvelope {
    let wire::Envelope::Request {
        protocol_version,
        request_id,
        operation,
        payload,
    } = wire::parse_envelope(text.as_bytes()).unwrap()
    else {
        panic!("not a request: {text}")
    };
    parse_request(&protocol_version, request_id, operation, payload).unwrap()
}

fn sent_of(s: &str) -> Sent {
    match s {
        "http" | "http:http" => Sent::Http(RouteKind::Http),
        "http:websocket" => Sent::Http(RouteKind::Websocket),
        "rpc" => Sent::Rpc,
        "rpc:stream" => Sent::RpcStream,
        "lifecycle:health" => Sent::Lifecycle(Phase::Health),
        other => panic!("unknown outstanding {other}"),
    }
}

fn kind_of(s: &str) -> StreamKind {
    match s {
        "http" => StreamKind::Http,
        "websocket" => StreamKind::Websocket,
        "rpc" => StreamKind::Rpc,
        other => panic!("unknown stream kind {other}"),
    }
}

/// A gate over a handle map without reconnect records.
struct Handles<'a> {
    handles: &'a HashMap<String, Binding>,
    manifest: Arc<Manifest>,
}

impl HelloGate for Handles<'_> {
    fn binding(&self, h: &str) -> Option<Binding> {
        self.handles.get(h).cloned()
    }
    fn manifest(&self, _: &Binding) -> Option<Arc<Manifest>> {
        Some(self.manifest.clone())
    }
}

fn handles(w: &Value) -> HashMap<String, Binding> {
    w["core"]["handles"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(h, b)| (h.clone(), Binding { capability: b[0].as_str().unwrap().into(), generation: b[1].as_u64().unwrap() }))
        .collect()
}

/// `frames`: core-sent frames through the capability end at the vector's
/// negotiated minor, capability-sent frames through the core's classifier
/// on a connection bound to audio generation 7.
#[test]
fn frames() {
    let (Some((w, r4)), Some((m, _))) = (wire_r4(), manifest_r4()) else { return };
    let rules = Rules::default();
    let abi = serde_json::from_value(w["core"]["contract"].clone()).unwrap();
    let handles = handles(&w);
    let mut ran = 0;
    for row in r4["frames"].as_array().unwrap() {
        let name = row["name"].as_str().unwrap();
        let minor = row["minor"].as_u64().unwrap() as u32;
        let manifest = manifest_of(&m, row.get("manifest").and_then(Value::as_str).unwrap_or("audio"));
        let text = row["text"].as_str().unwrap();
        let outcome: String = if row["sender"] == "core" {
            match check_core_request(text.as_bytes(), &manifest, &rules, minor) {
                Ok(Some(env)) => {
                    // The register lease check runs before the handler.
                    match &env.request {
                        Request::Lifecycle(p) if p.phase == Phase::Register && minor >= 1 => {
                            label(check_lease_grants(&manifest, p.leases.as_deref().unwrap_or(&[])))
                                .replace("ok", "accept")
                        }
                        _ => "accept".into(),
                    }
                }
                Ok(None) => "discard".into(),
                Err(CapabilityFrameError::NotARequest) => "accept".into(),
                Err(CapabilityFrameError::Close(_)) => "close".into(),
                Err(CapabilityFrameError::Refuse(_, f)) => fault_name(f.fault).into(),
            }
        } else {
            let mut conn = CoreConnection::new(abi, 600_000, 8);
            conn.bind(Binding { capability: "audio".into(), generation: 7 }, ozma_capability::manifest::Abi { major: 1, minor }, Some(manifest.clone()));
            for (id, s) in row.get("outstanding").and_then(Value::as_object).into_iter().flatten() {
                conn.outstanding.insert(id.clone(), sent_of(s.as_str().unwrap()));
            }
            for (id, seq) in row.get("streams").and_then(Value::as_object).into_iter().flatten() {
                conn.streams.open_at(id, seq.as_u64().unwrap(), 0);
            }
            for (id, k) in row.get("stream_kinds").and_then(Value::as_object).into_iter().flatten() {
                conn.streams.set_kind(id, kind_of(k.as_str().unwrap()));
            }
            let gate = Handles { handles: &handles, manifest: manifest.clone() };
            match conn.receive(&frame(text), &gate) {
                Ok(Received::Response { invalid: true, .. }) => "backend_unavailable".into(),
                Ok(Received::Response { result: Err(f), .. }) => fault_name(f.fault).into(),
                Ok(_) => "accept".into(),
                Err(ReceiveError::Close(_)) => "close".into(),
                Err(ReceiveError::Refuse(r)) => fault_name(r.fault.fault).into(),
            }
        };
        assert_eq!(outcome, row["expected"].as_str().unwrap(), "{name}");
        ran += 1;
    }
    assert!(ran >= 47);
}

/// The reference Host model: launch handles and registration records kept
/// across a restart, open connections, the core's receipts.
#[derive(Default)]
struct Model {
    handles: HashMap<String, Binding>,
    registered: BTreeSet<(String, u64)>,
    open: HashMap<String, Option<Binding>>,
    closed: BTreeSet<String>,
    receipts: Option<CoreReceipts>,
    manifest: Option<Arc<Manifest>>,
}

impl HelloGate for Model {
    fn binding(&self, h: &str) -> Option<Binding> {
        self.handles.get(h).cloned()
    }
    fn manifest(&self, _: &Binding) -> Option<Arc<Manifest>> {
        self.manifest.clone()
    }
    fn connected(&self, b: &Binding) -> bool {
        self.open.iter().any(|(c, bound)| !self.closed.contains(c) && bound.as_ref() == Some(b))
    }
    fn registered(&self, b: &Binding) -> Option<bool> {
        Some(self.registered.contains(&(b.capability.clone(), b.generation)))
    }
    fn core_receipts(&self) -> CoreReceipts {
        self.receipts.unwrap_or(CoreReceipts::Kept)
    }
}

/// `readmit`: the hello decision over the reconnect records, the phase
/// table's readmit row and instance receipts across the reconnect.
#[test]
fn readmit() {
    let (Some((w, r4)), Some((m, _))) = (wire_r4(), manifest_r4()) else { return };
    let abi = serde_json::from_value(w["core"]["contract"].clone()).unwrap();
    let spec = &r4["readmit"];
    let mut model = Model { handles: handles(&w), manifest: Some(manifest_of(&m, "audio")), ..Default::default() };
    let mut conns: HashMap<String, CoreConnection> = HashMap::new();
    for step in spec["steps"].as_array().unwrap() {
        match step["op"].as_str().unwrap() {
            "connect" => {
                let c = step["connection"].as_str().unwrap().to_string();
                conns.insert(c.clone(), CoreConnection::new(abi, 600_000, 8));
                model.open.insert(c, None);
            }
            "register" => {
                model.registered.insert((step["capability"].as_str().unwrap().into(), step["generation"].as_u64().unwrap()));
            }
            "restart" => {
                for (c, conn) in conns.iter_mut() {
                    conn.closed = true;
                    model.closed.insert(c.clone());
                }
                model.receipts = Some(if step["receipts_persisted"] == true { CoreReceipts::Kept } else { CoreReceipts::Lost });
            }
            "issue" => {
                model.handles.insert(
                    step["handle"].as_str().unwrap().into(),
                    Binding { capability: step["capability"].as_str().unwrap().into(), generation: step["generation"].as_u64().unwrap() },
                );
            }
            "unregister" => {
                let b = Binding { capability: step["capability"].as_str().unwrap().into(), generation: step["generation"].as_u64().unwrap() };
                model.handles.retain(|_, v| *v != b);
                model.registered.remove(&(b.capability.clone(), b.generation));
                for (c, conn) in conns.iter_mut() {
                    if conn.bound.as_ref() == Some(&b) {
                        conn.closed = true;
                        model.closed.insert(c.clone());
                    }
                }
            }
            "frame" => {
                let c = step["connection"].as_str().unwrap().to_string();
                let text = step["text"].as_str().unwrap();
                let conn = conns.get_mut(&c).unwrap();
                let (outcome, result) = match conn.receive(&frame(text), &model) {
                    Ok(Received::Hello(h)) => ("accept".to_string(), Some(serde_json::to_value(&h.result).unwrap())),
                    Ok(_) => ("accept".to_string(), None),
                    Err(ReceiveError::Close(_)) => ("close".to_string(), None),
                    Err(ReceiveError::Refuse(r)) => (fault_name(r.fault.fault).to_string(), None),
                };
                if outcome == "accept" && result.is_some() {
                    model.open.insert(c.clone(), conn.bound.clone());
                }
                assert_eq!(outcome, step["expect"].as_str().unwrap(), "{step}");
                if let Some(r) = step.get("result") {
                    assert_eq!(result.as_ref(), Some(r), "{step}");
                }
            }
            other => panic!("{other}"),
        }
    }
    // Phase table with the readmit row.
    let mut l = Lifecycle::new(7);
    for step in spec["lifecycle"].as_array().unwrap() {
        let got = match step["op"].as_str().unwrap() {
            "phase" => match step["phase"].as_str().unwrap() {
                "readmit" => label(l.readmit()),
                p => label(l.apply(serde_json::from_value(json!(p)).unwrap(), 7)),
            },
            "request" => label(l.admit(Operation::parse(step["operation"].as_str().unwrap()).unwrap())),
            other => panic!("{other}"),
        };
        assert_eq!(got, step["expect"].as_str().unwrap(), "{step}");
        if let Some(s) = step.get("state") {
            assert_eq!(l.state().as_str(), s.as_str().unwrap(), "{step}");
        }
    }
    assert_eq!(l.state(), LifecycleState::Unregistered);
    receipt_steps(&spec["receipts"]);
}

fn result_json(r: &WireResult) -> Value {
    wire::result_value(r)
}

fn begin_label(b: Begin) -> Value {
    match b {
        Begin::Run => json!(["run", null]),
        Begin::Wait(_) => json!(["wait", null]),
        Begin::Replay(r) => json!(["replay", result_json(&r)]),
    }
}

fn wire_result(v: &Value) -> WireResult {
    match (v.get("Ok"), v.get("Err")) {
        (Some(ok), _) => Ok(ok.clone()),
        (_, Some(e)) => Err(ozma_capability::fault::parse_fault(e.as_str().unwrap()).unwrap().into()),
        _ => panic!("{v}"),
    }
}

/// Receipt steps (`begin`, `commit`, `cancel`, `finish`) on one scope.
fn receipt_steps(spec: &Value) {
    let mut receipts = Receipts::new(spec["ttl_ms"].as_u64().unwrap());
    let scope = ReceiptScope::Instance("example.edge".into());
    let requests: HashMap<String, RequestEnvelope> =
        spec["requests"].as_object().unwrap().iter().map(|(k, v)| (k.clone(), parse(v.as_str().unwrap()))).collect();
    for step in spec["steps"].as_array().unwrap() {
        let env = &requests[step["request"].as_str().unwrap()];
        let at = step["at"].as_u64().unwrap();
        match step["op"].as_str().unwrap() {
            "begin" => {
                let got = begin_label(receipts.begin(&scope, &env.request_id, env.digest(), at));
                assert_eq!(got, step["expect"], "{step}");
            }
            "commit" => receipts.commit(&scope, &env.request_id, env.digest(), wire_result(&step["result"]), at),
            "cancel" => receipts.cancel(&scope, &env.request_id, env.digest(), step["effect_started"].as_bool().unwrap(), at),
            "finish" => {
                let recorded = receipts.finish(&scope, &env.request_id, env.digest(), wire_result(&step["result"]), at);
                assert_eq!(if recorded { "recorded" } else { "discarded" }, step["expect"].as_str().unwrap(), "{step}");
            }
            other => panic!("{other}"),
        }
    }
}

/// `liveness`: probe phase per minor, misses, hung after two, and the
/// states that accept ping.
#[test]
fn liveness() {
    let Some((_, r4)) = wire_r4() else { return };
    let spec = &r4["liveness"];
    let timeout = spec["timeout_ms"].as_u64().unwrap();
    assert_eq!(spec["misses"].as_u64().unwrap() as u32, wire::PING_MISSES);
    for p in spec["probes"].as_array().unwrap() {
        let probe = LivenessProbe::new(p["minor"].as_u64().unwrap() as u32, timeout);
        assert_eq!(serde_json::to_value(probe.phase).unwrap(), p["expect"]["phase"]);
        assert_eq!(probe.timeout_ms, p["expect"]["timeout_ms"].as_u64().unwrap());
    }
    assert_eq!(spec["interval_ms"].as_u64().unwrap(), wire::PING_INTERVAL_MS);
    let mut probe = LivenessProbe::new(1, timeout);
    for step in spec["steps"].as_array().unwrap() {
        let at = step["at"].as_u64().unwrap();
        match step["op"].as_str().unwrap() {
            "send" => probe.send(at),
            "reply" => probe.reply(at),
            "check" => {
                let got = match probe.check(at) {
                    Liveness::Ok => "ok",
                    Liveness::Miss => "miss",
                    Liveness::Hung => "hung",
                };
                assert_eq!(got, step["expect"].as_str().unwrap(), "{step}");
            }
            other => panic!("{other}"),
        }
    }
    // Ping in every state after hello, and the ping frame itself.
    for p in spec["phases"].as_array().unwrap() {
        let mut l = Lifecycle::new(7);
        let path: &[Phase] = match p["state"].as_str().unwrap() {
            "bound" => &[],
            "registered" => &[Phase::Register],
            "serving" => &[Phase::Register, Phase::Serve],
            "draining" => &[Phase::Register, Phase::Serve, Phase::Drain],
            "unregistered" => &[Phase::Unregister],
            other => panic!("{other}"),
        };
        for ph in path {
            l.apply(*ph, 7).unwrap();
        }
        let before = l.state();
        assert_eq!(label(l.apply(Phase::Ping, 7)), p["expect"].as_str().unwrap(), "{p}");
        assert_eq!(l.state(), before, "ping changes no state");
    }
    let env = parse(spec["request"].as_str().unwrap());
    assert!(!needs_receipt(env.operation(), None) || matches!(&env.request, Request::Lifecycle(p) if p.phase == Phase::Ping));
}

/// `exchange_call`: on behalf of an open request, denied afterwards, the
/// capability's own authority for requests without a principal.
#[test]
fn exchange_calls() {
    let Some((_, r4)) = wire_r4() else { return };
    for case in r4["exchange_call"]["cases"].as_array().unwrap() {
        let x = &case["exchange"];
        let exchange = Exchange {
            request_id: x["request_id"].as_str().unwrap().into(),
            operation: Operation::parse(x["operation"].as_str().unwrap()).unwrap(),
            has_principal: x.get("principal").is_some(),
            answered: x["answered"] == true,
            fenced: x["fenced"] == true,
            websocket: x.get("websocket").map(|w| match w.as_str().unwrap() {
                "open" => SocketState::Open,
                "closed" => SocketState::Closed,
                _ => SocketState::Abandoned,
            }),
        };
        let got = match exchange_call(&exchange) {
            Ok(Some(obo)) => json!({"on_behalf_of": obo}),
            Ok(None) => json!({}),
            Err(f) => json!(fault_name(f.fault)),
        };
        assert_eq!(got, case["expect"], "{}", case["name"]);
    }
}

/// `websocket_authority`: an upgrade is nameable until the first close
/// arrives at the checking side (here, the core's authority table).
#[test]
fn websocket_authority() {
    let Some((_, r4)) = wire_r4() else { return };
    let mut table: HashMap<String, InflightAuthority> = HashMap::new();
    for step in r4["websocket_authority"]["steps"].as_array().unwrap() {
        let stream = step["stream"].as_str().unwrap().to_string();
        match step["op"].as_str().unwrap() {
            "upgrade" => {
                let a = &step["authority"];
                table.insert(
                    stream,
                    InflightAuthority {
                        operation: Operation::Http,
                        generation: 7,
                        websocket: Some(true),
                        answered: true,
                        principal: Some(serde_json::from_value(a["principal"].clone()).unwrap()),
                        scopes: Some(serde_json::from_value(a["scopes"].clone()).unwrap()),
                        session: a.get("session").map(|s| serde_json::from_value(s.clone()).unwrap()),
                        auth_method: None,
                        deadline_ms: None,
                    },
                );
            }
            "arrive" if step["chunk"] == "close" => {
                table.remove(&stream);
            }
            "arrive" => {}
            "end" => {
                table.remove(&stream);
            }
            "call" => {
                let got = match check_on_behalf_of(table.get(&stream), &stream, 7) {
                    Ok(d) => {
                        let mut v = json!({"principal": d.principal, "scopes": d.scopes});
                        if let Some(s) = d.session {
                            v["session"] = json!(s);
                        }
                        v
                    }
                    Err(f) => json!(fault_name(f.fault)),
                };
                assert_eq!(got, step["expect"], "{step}");
            }
            other => panic!("{other}"),
        }
    }
}

/// `late`: streamed responses capped at deadline + drain_timeout_ms
/// (WebSockets not), and a handler returning after the cap.
#[test]
fn late() {
    let Some((_, r4)) = wire_r4() else { return };
    let spec = &r4["late"];
    for s in spec["streams"].as_array().unwrap() {
        let env = parse(spec["requests"][s["request"].as_str().unwrap()].as_str().unwrap());
        let running = wire::response_stream_running(
            &env.request,
            s["received_at"].as_u64().unwrap(),
            s["at"].as_u64().unwrap(),
            s["drain_timeout_ms"].as_u64().unwrap(),
            s["kind"] == "websocket",
        );
        assert_eq!(if running { "stream" } else { "cancel" }, s["expect"].as_str().unwrap(), "{s}");
    }
    receipt_steps(spec);
}

/// `streamed_rpc`: routing and ABI gating toward the provider, body close
/// codes, and receipts of streamed calls.
#[test]
fn streamed_rpc() {
    let (Some((_, r4)), Some((m, _))) = (wire_r4(), manifest_r4()) else { return };
    let spec = &r4["streamed_rpc"];
    let caller = manifest_of(&m, spec["caller"].as_str().unwrap());
    for case in spec["cases"].as_array().unwrap() {
        let payload: RpcPayload = serde_json::from_value(case["payload"].clone()).unwrap();
        let providers = &case["providers"];
        let lookup = |c: &str, major: u32| {
            let p = &providers[format!("{c}/{major}")];
            p.as_object().map(|_| {
                let state = match p["state"].as_str().unwrap() {
                    "serving" => ProviderState::Serving,
                    "draining" => ProviderState::Draining,
                    _ => ProviderState::Registered,
                };
                (p["capability"].as_str().unwrap().to_string(), state)
            })
        };
        let minor = providers[format!("{}/{}", payload.contract, payload.major)]["minor"].as_u64().unwrap_or(0) as u32;
        let routed = route_rpc(&caller, &payload.contract, payload.major, &payload.method, &lookup)
            .and_then(|owner| forwarded_rpc(payload.clone(), minor).map(|f| (owner, f)));
        match routed {
            Ok((owner, forwarded)) => {
                assert_eq!(json!(owner), case["expect"], "{}", case["name"]);
                if let Some(f) = case.get("forwarded") {
                    assert_eq!(&serde_json::to_value(&forwarded).unwrap(), f, "{}", case["name"]);
                }
            }
            Err(f) => assert_eq!(json!(fault_name(f.fault)), case["expect"], "{}", case["name"]),
        }
    }
    for c in spec["body_close"].as_array().unwrap() {
        let code = c["close_code"].as_u64().map(|x| x as u16);
        let got = match wire::request_body_end(code, 10, None) {
            BodyEnd::Complete => "complete",
            BodyEnd::TooLarge => "too_large",
            BodyEnd::Aborted => "aborted",
        };
        assert_eq!(got, c["expect"].as_str().unwrap(), "{c}");
    }
    receipt_steps(&spec["receipts"]);
}

/// `fragments`: how a message is sent and how chunks reassemble.
#[test]
fn fragments() {
    let Some((_, r4)) = wire_r4() else { return };
    let spec = &r4["fragments"];
    for msg in spec["messages"].as_array().unwrap() {
        let got = match websocket_message(
            msg["size"].as_u64().unwrap() as usize,
            msg["max_message_bytes"].as_u64().unwrap(),
            msg["minor"].as_u64().unwrap() as u32,
        ) {
            MessagePlan::Send => json!("send"),
            MessagePlan::Fragments(n) => json!({"fragments": n}),
            MessagePlan::TooBig => json!({"chunk": "close", "close_code": CLOSE_TOO_BIG}),
        };
        assert_eq!(got, msg["expect"], "{msg}");
    }
    let mut a = MessageAssembler::new(spec["max_message_bytes"].as_u64().unwrap());
    for step in spec["steps"].as_array().unwrap() {
        let kind: ChunkKind = serde_json::from_value(step["chunk"].clone()).unwrap();
        let data = vec![b'a'; step["size"].as_u64().unwrap_or(0) as usize];
        let got = match a.feed(kind, &data, step["continues"] == true) {
            Ok(Assembled::Fragment) => json!("fragment"),
            Ok(Assembled::Message(..)) => json!("message"),
            Ok(Assembled::TooBig) => json!({"chunk": "close", "close_code": CLOSE_TOO_BIG}),
            Ok(Assembled::Discarded) => json!("discarded"),
            Ok(Assembled::Closed) => json!("closed"),
            Err(f) => json!(fault_name(f.fault)),
        };
        assert_eq!(got, step["expect"], "{step}");
    }
}

/// `edge`: forwarded request headers and query, body framing, response
/// headers and set-cookie, browser-session origin, implicit HEAD, the scope
/// rule and bodies of the error profiles. (CORS and preflight: controller.)
#[test]
fn edge() {
    let (Some((_, r4)), Some((m, _))) = (wire_r4(), manifest_r4()) else { return };
    let e = &r4["edge"];
    let pairs = |v: &Value| -> Vec<(String, String)> {
        v.as_array().unwrap().iter().map(|p| (p[0].as_str().unwrap().into(), p[1].as_str().unwrap().into())).collect()
    };
    let to_json = |v: Vec<(String, String)>| json!(v.into_iter().map(|(n, x)| json!([n, x])).collect::<Vec<_>>());
    assert_eq!(to_json(edge_request_headers(pairs(&e["request_headers"]["in"]))), e["request_headers"]["expect"]);
    let edge_m = manifest_of(&m, "example.edge");
    for q in e["queries"].as_array().unwrap() {
        let route = edge_m.route(q["route"].as_str().unwrap()).unwrap();
        assert_eq!(edge_query(q["query"].as_str().unwrap(), route.kind), q["expect"].as_str().unwrap(), "{q}");
    }
    for b in e["bodies"].as_array().unwrap() {
        let route = edge_m.route(b["route"].as_str().unwrap()).unwrap();
        let got = edge_request_body(&pairs(&b["headers"]), route.max_body_bytes);
        assert_eq!(json!(got), b["expect"], "{b}");
    }
    let policy: RoutePolicy = serde_json::from_value(e["response_policy"].clone()).unwrap();
    for r in e["responses"].as_array().unwrap() {
        let got = edge_response_headers(r["capability"].as_str().unwrap(), r["route"].as_str().unwrap(), pairs(&r["headers"]), &policy);
        assert_eq!(to_json(got), r["expect"], "{r}");
    }
    let origin = e["origin"].as_str().unwrap();
    for c in e["browser_session"].as_array().unwrap() {
        let method = Method::parse(c["method"].as_str().unwrap()).unwrap();
        assert_eq!(json!(browser_session_origin(method, &pairs(&c["headers"]), origin)), c["expect"], "{c}");
    }
    // Implicit HEAD over the three draft manifests and example.edge.
    let all = manifests(&m);
    let docs: Vec<Arc<Manifest>> = ["audio", "media", "example.terminal", "example.edge"]
        .iter()
        .filter_map(|id| all.get(*id).map(|v| Arc::new(doc(v).unwrap().manifest)))
        .collect();
    for h in e["head"].as_array().unwrap() {
        let candidates = docs.iter().flat_map(|d| d.routes.iter().map(move |r| ((d.id.clone(), r.id.clone()), r.shape())));
        let method = Method::parse(h["method"].as_str().unwrap()).unwrap();
        let got = match resolve_head(&TemplateMatcher, candidates, method, h["path"].as_str().unwrap()) {
            Resolution::Route(((cap, route), forwarded), _) => json!([cap, route, forwarded.as_str()]),
            Resolution::MethodNotAllowed => json!("method"),
            Resolution::NotFound => Value::Null,
        };
        assert_eq!(got, h["expect"], "{h}");
    }
    let profiles = &e["error_profiles"];
    for s in profiles["scopes"].as_array().unwrap() {
        let granted: Vec<Scope> = serde_json::from_value(s["granted"].clone()).unwrap();
        let required: Scope = serde_json::from_value(s["required"].clone()).unwrap();
        assert_eq!(json!(edge_scope_allows(ErrorProfile::Legacy, &granted, required)), s["legacy"], "{s}");
        assert_eq!(json!(edge_scope_allows(ErrorProfile::A4, &granted, required)), s["a4"], "{s}");
    }
    for b in profiles["bodies"].as_array().unwrap() {
        let status = b["status"].as_u64().unwrap() as u16;
        let scope = b.get("scope").map(|s| serde_json::from_value::<Scope>(s.clone()).unwrap());
        assert_eq!(edge_error_body(ErrorProfile::Legacy, status, scope), b["legacy"], "{b}");
        assert_eq!(edge_error_body(ErrorProfile::A4, status, scope), b["a4"], "{b}");
    }
}

/// `lease_grants`: the capability's check of register leases.
#[test]
fn lease_grants() {
    let (Some((_, r4)), Some((m, _))) = (wire_r4(), manifest_r4()) else { return };
    let spec = &r4["lease_grants"];
    let manifest = manifest_of(&m, spec["manifest"].as_str().unwrap());
    for case in spec["cases"].as_array().unwrap() {
        let got = match serde_json::from_value::<Vec<LeaseGrant>>(case["leases"].clone()) {
            Ok(grants) => label(check_lease_grants(&manifest, &grants)),
            Err(_) => "invalid_request".into(),
        };
        assert_eq!(got, case["expect"].as_str().unwrap(), "{}", case["name"]);
    }
}

/// `lease_epochs`: the provider's fencing epochs across a hand-off.
#[test]
fn lease_epochs() {
    let Some((_, r4)) = wire_r4() else { return };
    let table = LeaseTable::new();
    let holder = |s: &Value| {
        let (c, i) = s.as_str().unwrap().split_once('/').unwrap();
        Holder::new(c, i)
    };
    for step in r4["lease_epochs"]["steps"].as_array().unwrap() {
        let key = ResourceKey::new(LeaseKind::Storage, step["resource"].as_str().unwrap());
        match step["op"].as_str().unwrap() {
            "grant" => {
                let h = holder(&step["holder"]);
                let r = if step["overlap"] == "allow" {
                    table.grant_overlapping(&key, &h)
                } else {
                    table.grant(&key, LeaseUse::Exclusive, &h)
                };
                let got = match r {
                    Ok(g) => json!(g.epoch),
                    Err(_) => json!("conflict"),
                };
                assert_eq!(got, step["expect"], "{step}");
            }
            "write" => {
                let got = label(table.write(&key, &holder(&step["holder"]), step["epoch"].as_u64().unwrap()));
                assert_eq!(got, step["expect"].as_str().unwrap(), "{step}");
            }
            "release" => {
                table.release(&key, &holder(&step["holder"]));
            }
            "fence" => {
                table.fence(&key);
            }
            other => panic!("{other}"),
        }
    }
}

/// `json_fidelity`: values keep member order and exact integers; the
/// canonical form is separate; NaN and Infinity stay refused.
#[test]
fn json_fidelity() {
    let Some((_, r4)) = wire_r4() else { return };
    let spec = &r4["json_fidelity"];
    for v in spec["values"].as_array().unwrap() {
        let text = v.as_str().unwrap();
        let parsed = wire::strict_parse(text.as_bytes()).unwrap();
        assert_eq!(serde_json::to_string(&parsed).unwrap(), text, "kept as received");
        // Through a typed rpc payload and back: order and integers kept.
        if parsed.is_object() {
            let env = RequestEnvelope::new(
                "fid-1",
                Request::Rpc(RpcPayload {
                    contract: "org.ozma.controller.x".into(),
                    major: 1,
                    method: "m".into(),
                    args: parsed.as_object().unwrap().clone(),
                    timeout_ms: 1000,
                    on_behalf_of: None,
                    context: None,
                    streamed: None,
                    response_stream: None,
                }),
            );
            let back = wire::strict_parse(&env.encode().unwrap()[4..]).unwrap();
            assert_eq!(serde_json::to_string(&back["payload"]["args"]).unwrap(), text);
        }
    }
    for c in spec["canonical"].as_array().unwrap() {
        let v = wire::strict_parse(c["input"].as_str().unwrap().as_bytes()).unwrap();
        assert_eq!(String::from_utf8(canonical(&v)).unwrap(), c["canonical"].as_str().unwrap());
    }
    for r in spec["rejected"].as_array().unwrap() {
        assert!(wire::strict_parse(r.as_str().unwrap().as_bytes()).is_err(), "{r}");
    }
    // Digest v2 keeps integers exact where v1 (RFC 8785) rounded them.
    let a = wire::strict_parse(br#"{"big":9007199254740993}"#).unwrap();
    let b = wire::strict_parse(br#"{"big":9007199254740992}"#).unwrap();
    assert_eq!(request_digest("rpc", &a).v1, request_digest("rpc", &b).v1);
    assert_ne!(request_digest("rpc", &a).v2, request_digest("rpc", &b).v2);
}

// ---------------------------------------------------------------------------
// controller-capability-v1.json revision_4

fn r4_docs(m: &Value) -> Vec<(String, Value)> {
    let all = manifests(m);
    ["audio", "media", "example.terminal", "example.edge"]
        .iter()
        .map(|id| (id.to_string(), all[*id].clone()))
        .collect()
}

fn set_rules(policy: &RoutePolicy) -> SetRules<'_> {
    SetRules { routes: &TemplateMatcher, topics: &WildcardTopics, policy }
}

/// `manifest_cases`: example.edge (or the named manifest) patched.
#[test]
fn manifest_cases() {
    let Some((m, r4)) = manifest_r4() else { return };
    let all = manifests(&m);
    for case in r4["manifest_cases"].as_array().unwrap() {
        let base = &all[case.get("manifest").and_then(Value::as_str).unwrap_or("example.edge")];
        let v = patched(base, case["patch"].as_array().unwrap());
        let result = doc(&v);
        if case["expected"] == "accept" {
            assert!(result.is_ok(), "{}: {:?}", case["name"], result.err());
        } else {
            expect_reject(result.map(|_| ()), case);
        }
    }
}

/// `set_cases`: the draft-1 set plus example.edge against the revision 4
/// core and local policy, with route classes and receipt classes.
#[test]
fn set_cases() {
    let Some((_, r4)) = manifest_r4() else { return };
    let Some((m, _)) = manifest_r4() else { return };
    for case in r4["set_cases"].as_array().unwrap() {
        let mut ds = r4_docs(&m);
        let mut core = r4["core"].clone();
        for p in case["patch"].as_array().unwrap() {
            if p.get("core").is_some() {
                core = patched(&core, std::slice::from_ref(p));
            } else {
                let id = p["manifest"].as_str().unwrap();
                let entry = ds.iter_mut().find(|(k, _)| k == id).unwrap();
                entry.1 = patched(&entry.1, std::slice::from_ref(p));
            }
        }
        let policy: RoutePolicy =
            RoutePolicy::from_value(case.get("route_policy").unwrap_or(&r4["route_policy"])).expect("route policy");
        let result = CoreDescriptor::from_value(&core).and_then(|core| {
            let parsed: Vec<ManifestDocument> = ds.iter().map(|(_, v)| doc(v)).collect::<Result<_, _>>()?;
            let ms: Vec<&Manifest> = parsed.iter().map(|d| &d.manifest).collect();
            verify_set(&ms, &core, &set_rules(&policy)).map(|p| p.order)
        });
        if case["expected"] == "accept" {
            assert!(result.is_ok(), "{}: {:?}", case["name"], result.err());
        } else {
            expect_reject(result, case);
        }
        let edge = doc(&ds.iter().find(|(k, _)| k == "example.edge").unwrap().1).unwrap().manifest;
        for (id, class) in case.get("route_classes").and_then(Value::as_object).into_iter().flatten() {
            assert_eq!(json!(edge.route(id).unwrap().class()), *class, "{} {id}", case["name"]);
        }
        for (id, receipt) in case.get("receipts").and_then(Value::as_object).into_iter().flatten() {
            assert_eq!(json!(needs_receipt(Operation::Http, edge.route(id))), *receipt, "{} {id}", case["name"]);
        }
    }
}

/// `routes`: root, trailing slash, empty segments and upgrade-aware
/// resolution, with the core's reserved routes.
#[test]
fn routes() {
    let Some((m, r4)) = manifest_r4() else { return };
    let core = CoreDescriptor::from_value(&r4["core"]).unwrap();
    let docs: Vec<Manifest> = r4_docs(&m).iter().map(|(_, v)| doc(v).unwrap().manifest).collect();
    for case in r4["routes"].as_array().unwrap() {
        let mut candidates: Vec<((String, String), RouteShape<'_>)> =
            core.reserved_routes.iter().map(|r| (("core".to_string(), r.id.clone().unwrap_or_default()), r.shape())).collect();
        for d in &docs {
            candidates.extend(d.routes.iter().map(|r| ((d.id.clone(), r.id.clone()), r.shape())));
        }
        let method = Method::parse(case["method"].as_str().unwrap()).unwrap();
        let upgrade = case["upgrade"] == true;
        let got = match resolve_request(&TemplateMatcher, candidates, method, case["path"].as_str().unwrap(), upgrade) {
            Resolution::Route((o, r), params) => {
                if let Some(p) = case.get("params") {
                    assert_eq!(&serde_json::to_value(&params).unwrap(), p, "{case}");
                }
                json!([o, r])
            }
            Resolution::MethodNotAllowed => json!("method"),
            Resolution::NotFound => Value::Null,
        };
        assert_eq!(got, case["expected"], "{case}");
    }
}

/// `authorization`: principals, client certificates and auth_method, on the
/// core side (route resolution and context) and the capability end.
#[test]
fn authorization() {
    let Some((m, r4)) = manifest_r4() else { return };
    let rules = Rules::default();
    let all = manifests(&m);
    for case in r4["authorization"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let owner = doc(&all[case["capability"].as_str().unwrap()]).unwrap().manifest;
        let payload = json!({"route": case["route"], "method": case["method"], "path": case["path"], "query": "",
            "headers": [], "timeout_ms": 30000, "context": case["context"]});
        let got = match parse_request(&json!(1), "az-1".into(), Operation::Http, payload) {
            Ok(env) => {
                let route = owner.route(case["route"].as_str().unwrap()).unwrap();
                let Request::Http(p) = &env.request else { unreachable!() };
                // Core side: the route the core resolves for the request
                // (an upgrade for a websocket route), then the context.
                let candidates = owner.routes.iter().map(|r| (r.id.clone(), r.shape()));
                let upgrade = route.kind == RouteKind::Websocket;
                let core_side = match resolve_request(&TemplateMatcher, candidates, p.method, &p.path, upgrade) {
                    Resolution::Route(id, _) if id == route.id => {
                        label(ozma_capability::protocol::check_context(route, &p.context, rules.scopes))
                    }
                    _ => "not_found".into(),
                };
                let inbound = label(ozma_capability::protocol::check_inbound(&owner, &env, rules.scopes, &*rules.routes, &*rules.topics));
                assert_eq!(core_side, inbound, "{name}: core and capability agree");
                inbound
            }
            Err(_) => "invalid_request".into(),
        };
        assert_eq!(got, case["expect"].as_str().unwrap(), "{name}");
        assert_eq!(json!(needs_receipt(Operation::Http, owner.route(case["route"].as_str().unwrap()))), case["receipt"], "{name} receipt");
    }
}

/// `hosts`: Host claims, exact before wildcard, longer suffix first.
#[test]
fn hosts() {
    let Some((_, r4)) = manifest_r4() else { return };
    let claims: Vec<(String, ozma_capability::manifest::HostRoute)> = r4["hosts"]["claims"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (c[0].as_str().unwrap().to_string(), serde_json::from_value(c[1].clone()).unwrap()))
        .collect();
    for case in r4["hosts"]["cases"].as_array().unwrap() {
        let got = resolve_host(&claims, case["host"].as_str().unwrap()).map(|(o, c)| json!([o, c.id])).unwrap_or(Value::Null);
        assert_eq!(got, case["expect"], "{case}");
    }
}

/// `verifier_only`: forbidden-at-time checks only in the verifier (with a
/// clock and a policy); the stateless check applies the rest.
#[test]
fn verifier_only() {
    let Some((m, r4)) = manifest_r4() else { return };
    let keys: Vec<ManifestKey> = m["trust"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| ManifestKey {
            algorithm: v["algorithm"].as_str().unwrap().into(),
            key_id: v.get("key_id").and_then(Value::as_str).unwrap_or(k).into(),
            public_key: (0..v["public_key_hex"].as_str().unwrap().len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&v["public_key_hex"].as_str().unwrap()[i..i + 2], 16).unwrap())
                .collect(),
        })
        .collect();
    for case in r4["verifier_only"]["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let mut d = m["manifests"]["audio"].clone();
        d["signatures"] = Value::Array(
            case["signatures"].as_array().unwrap().iter().map(|s| m["signature_pool"][s.as_str().unwrap()].clone()).collect(),
        );
        let stateless = doc(&d).map(|_| ());
        match case["stateless"].as_str().unwrap() {
            "accept" => assert!(stateless.is_ok(), "{name}: {stateless:?}"),
            reason => assert!(stateless.unwrap_err().to_string().contains(reason), "{name}"),
        }
        let policy = m["policies"][case["policy"].as_str().unwrap()].to_string();
        let verifier = ManifestVerifier::new(&policy, &keys, UnknownAlgorithms::Ignore, CompositeEncoding::CryptoSuite).unwrap();
        let verified = ManifestDocument::from_value(d).and_then(|d| verifier.verify_at(&d, case["now"].as_u64().unwrap()));
        match case["verifier"].as_str().unwrap() {
            "accept" => assert!(verified.is_ok(), "{name}: {verified:?}"),
            reason => {
                let e = verified.expect_err(name).to_string();
                assert!(e.contains(reason), "{name}: {e} does not contain {reason}");
            }
        }
    }
}

/// `update_plans`: overlap unless a lease forbids it, then the hand-off.
#[test]
fn update_plans() {
    let Some((m, r4)) = manifest_r4() else { return };
    let all = manifests(&m);
    for case in r4["update_plans"]["cases"].as_array().unwrap() {
        let v = patched(&all[case["manifest"].as_str().unwrap()], case["patch"].as_array().unwrap());
        let manifest = doc(&v).unwrap().manifest;
        let got = if manifest.needs_handoff() { "handoff" } else { "overlap" };
        assert_eq!(got, case["expect"].as_str().unwrap(), "{case}");
    }
}

/// The revision 4 core and local policy as published load as tables.
#[test]
fn core_and_policy_tables() {
    let Some((_, r4)) = manifest_r4() else { return };
    let core = CoreDescriptor::from_value(&r4["core"]).unwrap();
    assert_eq!(core.contract, ozma_capability::wire::ABI_1_1);
    assert_eq!(core.hosts, ["controller.home.arpa"]);
    RoutePolicy::from_value(&r4["route_policy"]).unwrap();
    let _ = (Principal { kind: PrincipalKind::User, id: PrincipalId::new("x").unwrap() },);
}
