use async_trait::async_trait;
use chrono::{TimeZone, Utc};
use ozflow::nodes::peer::{
    probe_ozagia, probe_ozma, register_peer_nodes, PeerOzagiaConfig, PeerOzmaConfig,
};
use ozflow::nodes::triggers::{ManualTrigger, ScheduleTrigger, WebhookTrigger};
use ozflow::{
    cap_workflow_peer, common_node_registry, validate_workflow, AllowAllSsrfGuard, CodeRunner,
    CronExpr, DefaultSsrfGuard, EdgeDef, EventBus, ExecutionStatus, ExecutorConfig, Host,
    InMemoryEventBus, InMemoryStore, Items, NodeDef, NodeStatus, NodeType, Notifier, OzflowError,
    Result, SsrfGuard, Store, Trigger, Workflow, WorkflowExecutor, API_ROUTES, CAP_WORKFLOW,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

struct FakeHost {
    store: Arc<InMemoryStore>,
    events: Arc<InMemoryEventBus>,
    registry: HashMap<String, Arc<dyn NodeType>>,
    ssrf: Arc<dyn SsrfGuard>,
    code_runner: Option<Arc<dyn CodeRunner>>,
    notifier: Option<Arc<dyn Notifier>>,
    secrets: HashMap<String, String>,
}

impl FakeHost {
    fn new() -> Self {
        Self {
            store: Arc::new(InMemoryStore::new()),
            events: Arc::new(InMemoryEventBus::new()),
            registry: common_node_registry(),
            ssrf: Arc::new(DefaultSsrfGuard),
            code_runner: None,
            notifier: None,
            secrets: HashMap::new(),
        }
    }
}

#[async_trait]
impl Host for FakeHost {
    fn name(&self) -> &str {
        "fake-host"
    }

    fn node_types(&self) -> HashMap<String, Arc<dyn NodeType>> {
        self.registry.clone()
    }

    fn store(&self) -> Arc<dyn Store> {
        self.store.clone()
    }

    fn events(&self) -> Arc<dyn EventBus> {
        self.events.clone()
    }

    fn secret(&self, name: &str) -> Option<String> {
        self.secrets.get(name).cloned()
    }

    fn ssrf_guard(&self) -> Arc<dyn SsrfGuard> {
        self.ssrf.clone()
    }

    fn code_runner(&self) -> Option<Arc<dyn CodeRunner>> {
        self.code_runner.clone()
    }

    fn notifier(&self) -> Option<Arc<dyn Notifier>> {
        self.notifier.clone()
    }
}

struct MockCodeRunner {
    delay_ms: u64,
}

#[async_trait]
impl CodeRunner for MockCodeRunner {
    async fn run_code(&self, code: &str, items: Items, _timeout_ms: u64) -> Result<Items> {
        if self.delay_ms > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(self.delay_ms)).await;
        }
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            let mut obj = item.as_object().cloned().unwrap_or_default();
            obj.insert("ran_code".to_string(), json!(code));
            out.push(Value::Object(obj));
        }
        Ok(out)
    }
}

#[derive(Default)]
struct MockNotifier {
    sent: Mutex<Vec<(String, String, Value)>>,
}

#[async_trait]
impl Notifier for MockNotifier {
    async fn notify(&self, destination: &str, message: &str, payload: Value) -> Result<Value> {
        self.sent.lock().await.push((
            destination.to_string(),
            message.to_string(),
            payload.clone(),
        ));
        Ok(json!({ "delivered": true, "destination": destination }))
    }
}

async fn spawn_http_mock(
    handler: impl Fn(&str, &str) -> (u16, String) + Send + Sync + 'static,
) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handler = Arc::new(handler);

    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let h = Arc::clone(&handler);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    return;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let mut parts = first_line.split_whitespace();
                let method = parts.next().unwrap_or("GET");
                let path = parts.next().unwrap_or("/");
                let (status, body) = h(method, path);
                let resp = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });

    format!("http://{addr}")
}

fn simple_wf(id: &str, nodes: Vec<NodeDef>, edges: Vec<EdgeDef>) -> Workflow {
    Workflow {
        id: id.to_string(),
        name: format!("Workflow {id}"),
        enabled: true,
        nodes,
        edges,
    }
}

// --- Cron tests ---

#[test]
fn cron_parses_and_matches_step_and_ranges() {
    let cron = CronExpr::parse("*/15 9-17 * * 1-5").unwrap();
    // Monday 2026-11-30 09:30 UTC
    let mon = Utc.with_ymd_and_hms(2026, 11, 30, 9, 30, 0).unwrap();
    assert!(cron.matches(mon));

    // Monday 2026-11-30 09:31 UTC (minute doesn't match)
    let mon_bad_min = Utc.with_ymd_and_hms(2026, 11, 30, 9, 31, 0).unwrap();
    assert!(!cron.matches(mon_bad_min));

    // Sunday 2026-11-29 09:30 UTC (dow doesn't match)
    let sun = Utc.with_ymd_and_hms(2026, 11, 29, 9, 30, 0).unwrap();
    assert!(!cron.matches(sun));
}

#[test]
fn cron_treats_seven_as_sunday() {
    let cron = CronExpr::parse("0 12 * * 7").unwrap();
    let sun = Utc.with_ymd_and_hms(2026, 11, 29, 12, 0, 0).unwrap();
    assert!(cron.matches(sun));
}

#[test]
fn cron_rejects_invalid_expressions() {
    assert!(CronExpr::parse("* * *").is_err());
    assert!(CronExpr::parse("60 * * * *").is_err());
    assert!(CronExpr::parse("*/0 * * * *").is_err());
    assert!(CronExpr::parse("10-5 * * * *").is_err());
}

// --- Trigger tests ---

#[test]
fn webhook_trigger_matches_token_and_rejects_mismatch() {
    let trig = WebhookTrigger;
    let params = json!({ "path_token": "secret-tok" });
    trig.arm(&params).unwrap();

    let matched = trig
        .match_payload(&params, &json!({ "path_token": "secret-tok", "body": { "x": 1 } }))
        .unwrap();
    assert_eq!(matched, Some(vec![json!({ "x": 1 })]));

    let mismatch = trig
        .match_payload(&params, &json!({ "path_token": "wrong", "body": { "x": 1 } }))
        .unwrap();
    assert_eq!(mismatch, None);
}

#[test]
fn schedule_trigger_matches_timestamp() {
    let trig = ScheduleTrigger;
    let params = json!({ "cron": "30 14 * * *" });
    trig.arm(&params).unwrap();

    let hit = trig
        .match_payload(&params, &json!({ "timestamp": "2026-11-30T14:30:00Z" }))
        .unwrap();
    assert!(hit.is_some());

    let miss = trig
        .match_payload(&params, &json!({ "timestamp": "2026-11-30T14:31:00Z" }))
        .unwrap();
    assert!(miss.is_none());
}

#[test]
fn manual_trigger_normalizes_payload() {
    let trig = ManualTrigger;
    trig.arm(&json!({})).unwrap();
    assert_eq!(
        trig.match_payload(&json!({}), &json!({ "a": 1 })).unwrap(),
        Some(vec![json!({ "a": 1 })])
    );
    assert_eq!(
        trig.match_payload(&json!({}), &Value::Null).unwrap(),
        Some(vec![json!({})])
    );
}

// --- Validation tests ---

#[test]
fn validation_rejects_two_triggers() {
    let reg = common_node_registry();
    let wf = simple_wf(
        "wf-2trig",
        vec![
            NodeDef { id: "t1".into(), node_type: "manual".into(), name: None, params: json!({}) },
            NodeDef { id: "t2".into(), node_type: "webhook".into(), name: None, params: json!({}) },
        ],
        vec![],
    );
    let err = validate_workflow(&wf, &reg).unwrap_err();
    assert_eq!(err.code(), "validation.trigger_count");
}

#[test]
fn validation_rejects_self_loop() {
    let reg = common_node_registry();
    let wf = simple_wf(
        "wf-self",
        vec![
            NodeDef { id: "t1".into(), node_type: "manual".into(), name: None, params: json!({}) },
            NodeDef {
                id: "n1".into(),
                node_type: "set_variable".into(),
                name: None,
                params: json!({ "name": "a", "value": 1 }),
            },
        ],
        vec![
            EdgeDef { from: "t1".into(), to: "n1".into(), branch: None },
            EdgeDef { from: "n1".into(), to: "n1".into(), branch: None },
        ],
    );
    let err = validate_workflow(&wf, &reg).unwrap_err();
    assert_eq!(err.code(), "validation.cycle");
}

#[test]
fn validation_rejects_duplicate_node_ids() {
    let reg = common_node_registry();
    let wf = simple_wf(
        "wf-dup",
        vec![
            NodeDef { id: "n1".into(), node_type: "manual".into(), name: None, params: json!({}) },
            NodeDef { id: "n1".into(), node_type: "delay".into(), name: None, params: json!({}) },
        ],
        vec![],
    );
    let err = validate_workflow(&wf, &reg).unwrap_err();
    assert_eq!(err.code(), "validation.error");
}

#[test]
fn validation_rejects_unknown_node_type() {
    let reg = common_node_registry();
    let wf = simple_wf(
        "wf-unk",
        vec![
            NodeDef { id: "t1".into(), node_type: "manual".into(), name: None, params: json!({}) },
            NodeDef { id: "n1".into(), node_type: "does.not.exist".into(), name: None, params: json!({}) },
        ],
        vec![],
    );
    let err = validate_workflow(&wf, &reg).unwrap_err();
    assert_eq!(err.code(), "validation.unknown_node_type");
}

#[test]
fn validation_rejects_schema_mismatch() {
    let reg = common_node_registry();
    let wf = simple_wf(
        "wf-schema",
        vec![
            NodeDef { id: "t1".into(), node_type: "manual".into(), name: None, params: json!({}) },
            NodeDef {
                id: "n1".into(),
                node_type: "http_request".into(),
                name: None,
                params: json!({ "method": "GET" }), // missing required 'url'
            },
        ],
        vec![],
    );
    let err = validate_workflow(&wf, &reg).unwrap_err();
    assert_eq!(err.code(), "validation.schema");
}

// --- SSRF Guard & http_request tests ---

#[test]
fn ssrf_guard_blocks_private_and_loopback() {
    let guard = DefaultSsrfGuard;
    assert!(guard.check_url("http://127.0.0.1:8080/api").is_err());
    assert!(guard.check_url("http://localhost/admin").is_err());
    assert!(guard.check_url("http://10.0.0.5/internal").is_err());
    assert!(guard.check_url("http://192.168.1.1/").is_err());
    assert!(guard.check_url("http://169.254.169.254/latest/meta-data/").is_err());
    assert!(guard.check_url("file:///etc/passwd").is_err());
    assert!(guard.check_url("https://example.com/webhook").is_ok());
}

#[tokio::test]
async fn http_request_blocks_ssrf_by_default() {
    let host = Arc::new(FakeHost::new());
    let exec = WorkflowExecutor::new(host);
    let wf = simple_wf(
        "wf-ssrf",
        vec![
            NodeDef { id: "t".into(), node_type: "manual".into(), name: None, params: json!({}) },
            NodeDef {
                id: "req".into(),
                node_type: "http_request".into(),
                name: None,
                params: json!({ "url": "http://127.0.0.1:9999/secret" }),
            },
        ],
        vec![EdgeDef { from: "t".into(), to: "req".into(), branch: None }],
    );
    let rec = exec.execute(&wf, json!({}), vec![json!({})]).await.unwrap();
    assert_eq!(rec.status, ExecutionStatus::Error);
    assert!(rec.error.unwrap().contains("ssrf.blocked"));
}

#[tokio::test]
async fn http_request_succeeds_with_allow_guard() {
    let base = spawn_http_mock(|_m, path| {
        (200, json!({ "ok": true, "path": path }).to_string())
    })
    .await;

    let mut host = FakeHost::new();
    host.ssrf = Arc::new(AllowAllSsrfGuard);
    let exec = WorkflowExecutor::new(Arc::new(host));

    let wf = simple_wf(
        "wf-http",
        vec![
            NodeDef { id: "t".into(), node_type: "manual".into(), name: None, params: json!({}) },
            NodeDef {
                id: "req".into(),
                node_type: "http_request".into(),
                name: None,
                params: json!({ "url": format!("{base}/items/$json.id") }),
            },
        ],
        vec![EdgeDef { from: "t".into(), to: "req".into(), branch: None }],
    );

    let rec = exec
        .execute(&wf, json!({}), vec![json!({ "id": 42 })])
        .await
        .unwrap();
    assert_eq!(rec.status, ExecutionStatus::Success);
    assert_eq!(rec.nodes[1].output_items[0]["status"], 200);
    assert_eq!(rec.nodes[1].output_items[0]["body"]["path"], "/items/42");
}

// --- Notify & Code nodes ---

#[tokio::test]
async fn notify_node_delivers_interpolated_message() {
    let notifier = Arc::new(MockNotifier::default());
    let mut host = FakeHost::new();
    host.notifier = Some(notifier.clone());
    let exec = WorkflowExecutor::new(Arc::new(host));

    let wf = simple_wf(
        "wf-notify",
        vec![
            NodeDef { id: "t".into(), node_type: "manual".into(), name: None, params: json!({}) },
            NodeDef {
                id: "n".into(),
                node_type: "notify".into(),
                name: None,
                params: json!({
                    "destination": "slack:#ops",
                    "message": "Alert for $json.host"
                }),
            },
        ],
        vec![EdgeDef { from: "t".into(), to: "n".into(), branch: None }],
    );

    let rec = exec
        .execute(&wf, json!({}), vec![json!({ "host": "rig-01" })])
        .await
        .unwrap();
    assert_eq!(rec.status, ExecutionStatus::Success);
    let sent = notifier.sent.lock().await;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, "slack:#ops");
    assert_eq!(sent[0].1, "Alert for rig-01");
}

#[tokio::test]
async fn code_node_runs_and_enforces_timeout() {
    let mut host_ok = FakeHost::new();
    host_ok.code_runner = Some(Arc::new(MockCodeRunner { delay_ms: 0 }));
    let exec_ok = WorkflowExecutor::new(Arc::new(host_ok));

    let wf = simple_wf(
        "wf-code",
        vec![
            NodeDef { id: "t".into(), node_type: "manual".into(), name: None, params: json!({}) },
            NodeDef {
                id: "c".into(),
                node_type: "code".into(),
                name: None,
                params: json!({ "code": "return items", "timeout_ms": 100 }),
            },
        ],
        vec![EdgeDef { from: "t".into(), to: "c".into(), branch: None }],
    );
    let rec = exec_ok.execute(&wf, json!({}), vec![json!({ "a": 1 })]).await.unwrap();
    assert_eq!(rec.status, ExecutionStatus::Success);
    assert_eq!(rec.nodes[1].output_items[0]["ran_code"], "return items");

    // Now test timeout enforcement
    let mut host_slow = FakeHost::new();
    host_slow.code_runner = Some(Arc::new(MockCodeRunner { delay_ms: 250 }));
    let exec_slow = WorkflowExecutor::new(Arc::new(host_slow));
    let wf_slow = simple_wf(
        "wf-code-slow",
        vec![
            NodeDef { id: "t".into(), node_type: "manual".into(), name: None, params: json!({}) },
            NodeDef {
                id: "c".into(),
                node_type: "code".into(),
                name: None,
                params: json!({ "code": "sleep()", "timeout_ms": 20 }),
            },
        ],
        vec![EdgeDef { from: "t".into(), to: "c".into(), branch: None }],
    );
    let rec_slow = exec_slow.execute(&wf_slow, json!({}), vec![json!({})]).await.unwrap();
    assert_eq!(rec_slow.status, ExecutionStatus::Error);
    assert!(rec_slow.error.unwrap().contains("budget"));
}

// --- Executor guards: timeout, max_nodes, cancellation, concurrency/queue, events ---

#[tokio::test]
async fn executor_enforces_max_duration_timeout() {
    let host = Arc::new(FakeHost::new());
    let exec = WorkflowExecutor::with_config(
        host,
        ExecutorConfig {
            max_duration_secs: 1,
            ..Default::default()
        },
    );
    let wf = simple_wf(
        "wf-timeout",
        vec![
            NodeDef { id: "t".into(), node_type: "manual".into(), name: None, params: json!({}) },
            NodeDef { id: "d".into(), node_type: "delay".into(), name: None, params: json!({ "ms": 2000 }) },
        ],
        vec![EdgeDef { from: "t".into(), to: "d".into(), branch: None }],
    );
    let rec = exec.execute(&wf, json!({}), vec![json!({})]).await.unwrap();
    assert_eq!(rec.status, ExecutionStatus::Timeout);
}

#[tokio::test]
async fn executor_enforces_max_nodes() {
    let host = Arc::new(FakeHost::new());
    let exec = WorkflowExecutor::with_config(
        host,
        ExecutorConfig {
            max_nodes: 1,
            ..Default::default()
        },
    );
    let wf = simple_wf(
        "wf-maxnodes",
        vec![
            NodeDef { id: "t".into(), node_type: "manual".into(), name: None, params: json!({}) },
            NodeDef { id: "d".into(), node_type: "delay".into(), name: None, params: json!({ "ms": 1 }) },
        ],
        vec![EdgeDef { from: "t".into(), to: "d".into(), branch: None }],
    );
    let rec = exec.execute(&wf, json!({}), vec![json!({})]).await.unwrap();
    assert_eq!(rec.status, ExecutionStatus::Error);
    assert!(rec.error.unwrap().contains("max node limit"));
}

#[tokio::test]
async fn executor_supports_cancellation() {
    let host = Arc::new(FakeHost::new());
    let events = host.events.clone();
    let exec = Arc::new(WorkflowExecutor::new(host));
    let wf = simple_wf(
        "wf-cancel",
        vec![
            NodeDef { id: "t".into(), node_type: "manual".into(), name: None, params: json!({}) },
            NodeDef { id: "d".into(), node_type: "delay".into(), name: None, params: json!({ "ms": 5000 }) },
        ],
        vec![EdgeDef { from: "t".into(), to: "d".into(), branch: None }],
    );

    let exec_clone = Arc::clone(&exec);
    let wf_clone = wf.clone();
    let handle = tokio::spawn(async move {
        exec_clone.execute(&wf_clone, json!({}), vec![json!({})]).await
    });

    // Wait for workflow.started event to grab execution_id
    let exec_id = loop {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        let evs = events.events().await;
        if let Some(ev) = evs.iter().find(|e| e.event_type == "workflow.started") {
            break ev.payload["execution_id"].as_str().unwrap().to_string();
        }
    };

    assert!(exec.cancel(&exec_id).await);
    let rec = handle.await.unwrap().unwrap();
    assert_eq!(rec.status, ExecutionStatus::Cancelled);
}

#[tokio::test]
async fn executor_drops_overflow_and_emits_exec_dropped() {
    let host = Arc::new(FakeHost::new());
    let events = host.events.clone();
    let exec = Arc::new(WorkflowExecutor::with_config(
        host,
        ExecutorConfig {
            concurrency: 1,
            queue_size: 1,
            ..Default::default()
        },
    ));
    let wf = simple_wf(
        "wf-queue",
        vec![
            NodeDef { id: "t".into(), node_type: "manual".into(), name: None, params: json!({}) },
            NodeDef { id: "d".into(), node_type: "delay".into(), name: None, params: json!({ "ms": 150 }) },
        ],
        vec![EdgeDef { from: "t".into(), to: "d".into(), branch: None }],
    );

    let e1 = Arc::clone(&exec);
    let w1 = wf.clone();
    let h1 = tokio::spawn(async move { e1.execute(&w1, json!({}), vec![json!({})]).await });
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    let e2 = Arc::clone(&exec);
    let w2 = wf.clone();
    let h2 = tokio::spawn(async move { e2.execute(&w2, json!({}), vec![json!({})]).await });
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    // 3rd concurrent call exceeds concurrency(1) + queue_size(1)
    let err = exec.execute(&wf, json!({}), vec![json!({})]).await.unwrap_err();
    assert_eq!(err.code(), "exec.queue_full");

    assert_eq!(h1.await.unwrap().unwrap().status, ExecutionStatus::Success);
    assert_eq!(h2.await.unwrap().unwrap().status, ExecutionStatus::Success);

    let evs = events.events().await;
    assert!(evs.iter().any(|e| e.event_type == "workflow.exec_dropped"));
    assert!(evs.iter().any(|e| e.event_type == "workflow.started"));
    assert!(evs.iter().any(|e| e.event_type == "workflow.completed"));
}

// --- Optional Peer Nodes (R5, R6, R7) ---

#[tokio::test]
async fn peer_ozma_probe_and_dispatch_succeeds() {
    let base = spawn_http_mock(|method, path| {
        if method == "GET" && path.starts_with("/api/v1/capabilities?scope=self") {
            (200, json!({ "version": "1.0" }).to_string())
        } else if method == "GET" && path == "/api/v1/capabilities/has/power.relay" {
            (200, json!({ "has": true }).to_string())
        } else if method == "POST" && path == "/api/v1/actions" {
            (200, json!({ "dispatched": true }).to_string())
        } else {
            (404, "{}".to_string())
        }
    })
    .await;

    let cfg = PeerOzmaConfig::new(&base, Some("jwt-tok".into()));
    let mut host = FakeHost::new();
    host.ssrf = Arc::new(AllowAllSsrfGuard);
    let live = register_peer_nodes(&mut host.registry, Some(&cfg), None, &AllowAllSsrfGuard).await;
    assert_eq!(live, vec!["ozma"]);
    assert_eq!(cap_workflow_peer("ozma"), "automation.workflow.peer:ozma");

    let exec = WorkflowExecutor::new(Arc::new(host));
    let wf = simple_wf(
        "wf-peer-ozma",
        vec![
            NodeDef { id: "t".into(), node_type: "manual".into(), name: None, params: json!({}) },
            NodeDef {
                id: "p".into(),
                node_type: "peer.ozma".into(),
                name: None,
                params: json!({
                    "action": "set",
                    "target": "cap:power.relay",
                    "value": "on"
                }),
            },
        ],
        vec![EdgeDef { from: "t".into(), to: "p".into(), branch: None }],
    );

    let rec = exec.execute(&wf, json!({}), vec![json!({})]).await.unwrap();
    assert_eq!(rec.status, ExecutionStatus::Success);
    assert_eq!(rec.nodes[1].peer_version.as_deref(), Some("1.0"));
    assert_eq!(rec.nodes[1].output_items[0]["peer_response"]["dispatched"], true);
}

#[tokio::test]
async fn peer_ozma_version_mismatch_is_refused() {
    let base = spawn_http_mock(|_, _| (200, json!({ "version": "9.9" }).to_string())).await;
    let cfg = PeerOzmaConfig::new(&base, None);
    let err = probe_ozma(&cfg, &AllowAllSsrfGuard).await.unwrap_err();
    assert_eq!(err.code(), "peer.version_mismatch");
}

#[tokio::test]
async fn peer_ozagia_probe_and_pinned_ops() {
    let base = spawn_http_mock(|method, path| {
        if method == "GET" && path == "/api/v1/capabilities" {
            (200, json!({ "version": "1.0" }).to_string())
        } else if method == "POST" && path == "/api/v1/operations/graph.query" {
            (200, json!({ "nodes": 3 }).to_string())
        } else {
            (404, "{}".to_string())
        }
    })
    .await;

    let cfg = PeerOzagiaConfig::new(&base, vec!["graph.query".into()]);
    let ver = probe_ozagia(&cfg, &AllowAllSsrfGuard).await.unwrap();
    assert_eq!(ver, "1.0");

    let mut host = FakeHost::new();
    host.ssrf = Arc::new(AllowAllSsrfGuard);
    let live = register_peer_nodes(&mut host.registry, None, Some(&cfg), &AllowAllSsrfGuard).await;
    assert_eq!(live, vec!["ozagia"]);

    let exec = WorkflowExecutor::new(Arc::new(host));
    // Pinned operation succeeds
    let wf_ok = simple_wf(
        "wf-ozagia-ok",
        vec![
            NodeDef { id: "t".into(), node_type: "manual".into(), name: None, params: json!({}) },
            NodeDef {
                id: "p".into(),
                node_type: "peer.ozagia".into(),
                name: None,
                params: json!({ "operation": "graph.query", "args": { "q": "test" } }),
            },
        ],
        vec![EdgeDef { from: "t".into(), to: "p".into(), branch: None }],
    );
    let rec_ok = exec.execute(&wf_ok, json!({}), vec![json!({})]).await.unwrap();
    assert_eq!(rec_ok.status, ExecutionStatus::Success);
    assert_eq!(rec_ok.nodes[1].peer_version.as_deref(), Some("1.0"));

    // Unpinned operation refused
    let wf_bad = simple_wf(
        "wf-ozagia-bad",
        vec![
            NodeDef { id: "t".into(), node_type: "manual".into(), name: None, params: json!({}) },
            NodeDef {
                id: "p".into(),
                node_type: "peer.ozagia".into(),
                name: None,
                params: json!({ "operation": "unpinned.danger", "args": {} }),
            },
        ],
        vec![EdgeDef { from: "t".into(), to: "p".into(), branch: None }],
    );
    let rec_bad = exec.execute(&wf_bad, json!({}), vec![json!({})]).await.unwrap();
    assert_eq!(rec_bad.status, ExecutionStatus::Error);
    assert!(rec_bad.error.unwrap().contains("not defined in pinned ozagia contract"));
}

#[tokio::test]
async fn absent_peer_leaves_node_unregistered_and_errors_peer_unavailable() {
    let mut reg = common_node_registry();
    let cfg = PeerOzagiaConfig::new("http://127.0.0.1:1", vec![]);
    let live = register_peer_nodes(&mut reg, None, Some(&cfg), &AllowAllSsrfGuard).await;
    assert!(live.is_empty());
    assert!(!reg.contains_key("peer.ozagia"));

    let host = Arc::new(FakeHost::new());
    let exec = WorkflowExecutor::new(host);
    let wf = simple_wf(
        "wf-missing-ozagia",
        vec![
            NodeDef { id: "t".into(), node_type: "manual".into(), name: None, params: json!({}) },
            NodeDef {
                id: "p".into(),
                node_type: "peer.ozagia".into(),
                name: None,
                params: json!({ "operation": "graph.query" }),
            },
        ],
        vec![EdgeDef { from: "t".into(), to: "p".into(), branch: None }],
    );
    let rec = exec.execute(&wf, json!({}), vec![json!({})]).await.unwrap();
    assert_eq!(rec.status, ExecutionStatus::Error);
    assert_eq!(rec.nodes[1].status, NodeStatus::Error);
    assert!(rec.nodes[1].error.as_deref().unwrap().contains("peer.unavailable"));
}

// --- Store, Routes, Capabilities ---

#[tokio::test]
async fn store_persists_workflows_and_executions() {
    let host = Arc::new(FakeHost::new());
    let store = host.store();
    let wf = simple_wf(
        "wf-store",
        vec![NodeDef { id: "t".into(), node_type: "manual".into(), name: None, params: json!({}) }],
        vec![],
    );
    store.save_workflow(wf.clone()).await.unwrap();
    assert_eq!(store.get_workflow("wf-store").await.unwrap().unwrap(), wf);
    assert_eq!(store.list_workflows().await.unwrap().len(), 1);

    let exec = WorkflowExecutor::new(host);
    let rec = exec.execute(&wf, json!({}), vec![json!({})]).await.unwrap();
    let fetched = store.get_execution(&rec.id).await.unwrap().unwrap();
    assert_eq!(fetched.id, rec.id);
    assert_eq!(store.list_executions("wf-store").await.unwrap().len(), 1);
    assert!(store.delete_workflow("wf-store").await.unwrap());
}

#[test]
fn routes_and_capabilities_match_spec() {
    assert_eq!(CAP_WORKFLOW, "automation.workflow");
    assert_eq!(API_ROUTES.len(), 12);
    assert!(API_ROUTES.iter().any(|r| r.method == "POST" && r.path == "/workflows/{id}/run"));
    assert!(API_ROUTES.iter().any(|r| r.method == "GET" && r.path == "/workflows/{id}/webhook-path"));
}

#[test]
fn error_codes_are_stable() {
    assert_eq!(OzflowError::Cancelled.code(), "exec.cancelled");
    assert_eq!(
        OzflowError::PeerUnavailable {
            peer: "ozma".into(),
            reason: "down".into()
        }
        .code(),
        "peer.unavailable"
    );
}

#[tokio::test]
async fn if_node_supports_contains_and_exists_ops() {
    let host = Arc::new(FakeHost::new());
    let exec = WorkflowExecutor::new(host);

    let wf = simple_wf(
        "wf-if-ops",
        vec![
            NodeDef { id: "t".into(), node_type: "manual".into(), name: None, params: json!({}) },
            NodeDef {
                id: "has_tags".into(),
                node_type: "if".into(),
                name: None,
                params: json!({ "field": "$json.tags", "op": "contains", "value": "urgent" }),
            },
            NodeDef {
                id: "has_meta".into(),
                node_type: "if".into(),
                name: None,
                params: json!({ "field": "$json.meta", "op": "exists" }),
            },
        ],
        vec![
            EdgeDef { from: "t".into(), to: "has_tags".into(), branch: None },
            EdgeDef { from: "has_tags".into(), to: "has_meta".into(), branch: Some("true".into()) },
        ],
    );

    let rec = exec
        .execute(&wf, json!({}), vec![json!({ "tags": ["ops", "urgent"], "meta": { "v": 1 } })])
        .await
        .unwrap();
    assert_eq!(rec.status, ExecutionStatus::Success);
    assert_eq!(rec.nodes[2].status, NodeStatus::Success);
    assert!(!rec.nodes[2].outputs["true"].is_empty());
}

#[tokio::test]
async fn switch_node_routes_unmatched_to_default_branch() {
    let host = Arc::new(FakeHost::new());
    let exec = WorkflowExecutor::new(host);

    let wf = simple_wf(
        "wf-switch-default",
        vec![
            NodeDef { id: "t".into(), node_type: "manual".into(), name: None, params: json!({}) },
            NodeDef {
                id: "sw".into(),
                node_type: "switch".into(),
                name: None,
                params: json!({
                    "field": "$json.kind",
                    "cases": { "a": "alpha" },
                    "default": "fallback"
                }),
            },
            NodeDef {
                id: "fb".into(),
                node_type: "set_variable".into(),
                name: None,
                params: json!({ "name": "routed", "value": "fallback" }),
            },
        ],
        vec![
            EdgeDef { from: "t".into(), to: "sw".into(), branch: None },
            EdgeDef { from: "sw".into(), to: "fb".into(), branch: Some("fallback".into()) },
        ],
    );

    let rec = exec
        .execute(&wf, json!({}), vec![json!({ "kind": "unknown" })])
        .await
        .unwrap();
    assert_eq!(rec.status, ExecutionStatus::Success);
    assert_eq!(rec.nodes[2].output_items[0]["routed"], "fallback");
}

#[test]
fn interpolation_supports_array_index_and_missing_paths() {
    use ozflow::interpolation::{interpolate_string, InterpolationContext, WorkflowMeta};
    let item = json!({ "items": [{ "id": "it-9" }] });
    let event = json!({});
    let vars = HashMap::new();
    let ctx = InterpolationContext {
        json: &item,
        event: &event,
        workflow: WorkflowMeta {
            id: "w1",
            name: "W1",
            enabled: true,
        },
        vars: &vars,
    };
    assert_eq!(
        interpolate_string("first=$json.items.0.id missing=$json.nope", &ctx),
        "first=it-9 missing="
    );
}

#[test]
fn truncate_items_handles_multi_item_and_single_oversized_item() {
    use ozflow::model::truncate_items;
    let small = vec![json!({"a": 1}), json!({"b": 2})];
    let (res, trunc) = truncate_items(&small, 1024);
    assert!(!trunc);
    assert_eq!(res.len(), 2);

    let big = vec![json!({"blob": "x".repeat(500)})];
    let (res_big, trunc_big) = truncate_items(&big, 128);
    assert!(trunc_big);
    assert_eq!(res_big[0]["_truncated"], true);
}

#[test]
fn cron_handles_comma_lists_and_all_wildcards() {
    let cron = CronExpr::parse("0,30 8,18 * * *").unwrap();
    let dt_hit = Utc.with_ymd_and_hms(2026, 11, 30, 18, 30, 0).unwrap();
    let dt_miss = Utc.with_ymd_and_hms(2026, 11, 30, 18, 15, 0).unwrap();
    assert!(cron.matches(dt_hit));
    assert!(!cron.matches(dt_miss));
}
