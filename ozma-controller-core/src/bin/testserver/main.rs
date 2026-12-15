// SPDX-License-Identifier: AGPL-3.0-only
//! `ozma-core-nodes-testserver`: the C2 node registry and the C3 focus owner
//! behind their core routes, plus the stand-ins in [`scaffold`], for the C0 replay harness
//! (`tools/controller_migration/core_replay.py --target-config`).
//!
//! ```text
//! ozma-core-nodes-testserver serve --listen 127.0.0.1:17391 --state-dir DIR [--auth]
//!     [--admin-password P] [--node-api-token T] [--events-token T]
//! ozma-core-nodes-testserver internal --state-dir DIR   < {"op": "nodes_remove", ...}
//! ozma-core-nodes-testserver export --state-dir DIR     # Python-layout state entries
//! ```
//!
//! `serve` writes `DIR/testserver.json` (mode 0600) with its address and a
//! random secret; `internal` and `export` use it to reach the server's
//! loopback-only `/__testserver/internal` endpoint. Never point this at port
//! 7380 or a real controller state directory.

mod scaffold;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use clap::{Parser, Subcommand};
use ozma_controller_core::focus::{self, FocusOwner, InputRouting, RecordingRouting};
use ozma_controller_core::nodes::store::atomic_write;
use ozma_controller_core::nodes::tokens::generate_token;
use ozma_controller_core::nodes::{
    router, Authenticator, BroadcastSink, FallbackToken, NodeRegistry, NodesHttp, RegistryConfig, ReqwestNodeHttp,
    StateFile,
};
use serde_json::{json, Map, Value};

#[derive(Parser)]
#[command(about = "C2 node registry test server for the C0 replay harness")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Serve the node routes and stand-ins.
    Serve {
        #[arg(long)]
        listen: SocketAddr,
        #[arg(long)]
        state_dir: PathBuf,
        /// Enable controller auth.
        #[arg(long)]
        auth: bool,
        /// Legacy admin password (`OZMA_AUTH_PASSWORD`).
        #[arg(long)]
        admin_password: Option<String>,
        /// Enable the controller-wide node token fallback with this value
        /// (`OZMA_NODE_API_TOKEN`).
        #[arg(long)]
        node_api_token: Option<String>,
        /// A static read-scope bearer for the event subscriber.
        #[arg(long)]
        events_token: Option<String>,
    },
    /// Run one internal op read from stdin (`nodes_remove`, `input_route`,
    /// `focus_latency`).
    Internal {
        #[arg(long)]
        state_dir: PathBuf,
    },
    /// Print the state in the Python controller layout (C5 reverse export).
    Export {
        #[arg(long)]
        state_dir: PathBuf,
    },
}

const CONTROL_FILE: &str = "testserver.json";

#[derive(Clone)]
struct Internal {
    registry: Arc<NodeRegistry>,
    focus: Arc<FocusOwner>,
    routing: Arc<RecordingRouting>,
    scaffold: Arc<scaffold::Scaffold>,
    secret: String,
}

fn export_entries(registry: &NodeRegistry, scaffold: &scaffold::Scaffold) -> Value {
    let mut out = Map::new();
    // Files other components own in the Python controller (C1 JWT key, C4
    // master key, mesh-connect network) are reported as present so the record
    // has the Python layout; their content is never compared.
    out.insert("controller-jwt.key".into(), json!({"mode": "0600", "redacted": "key material"}));
    out.insert("controller-master.key".into(), json!({"mode": "0600", "redacted": "key material"}));
    out.insert(
        "mesh_network.json".into(),
        json!({"ignored": "mesh-connect state written by build_app; random ULA prefix"}),
    );
    // The node registry's own export.
    let layout = registry.python_layout();
    if let Some(v) = layout.node_tokens {
        out.insert("node_tokens.json".into(), json!({"mode": "0600", "json": v}));
    }
    if let Some(v) = layout.nodes_meta {
        out.insert("nodes_meta.json".into(), json!({"mode": "0644", "json": v}));
    }
    scaffold.python_entries(&mut out);
    Value::Object(out)
}

async fn internal(State(st): State<Internal>, headers: HeaderMap, body: Bytes) -> Response {
    let secret = headers.get("x-testserver-secret").and_then(|v| v.to_str().ok()).unwrap_or("");
    if secret.is_empty() || secret != st.secret {
        return (StatusCode::FORBIDDEN, "forbidden").into_response();
    }
    let req: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    match req.get("op").and_then(Value::as_str) {
        Some("nodes_remove") => {
            let node_id = req.get("node_id").and_then(Value::as_str).unwrap_or("").to_string();
            let forget = req.get("forget_token").and_then(Value::as_bool).unwrap_or(false);
            let reg = st.registry.clone();
            match tokio::task::spawn_blocking(move || reg.remove(&node_id, forget)).await {
                Ok(Ok(present)) => Json(json!({"ok": true, "was_present": present})).into_response(),
                Ok(Err(e)) => ozma_controller_core::nodes::http::error_response(&e),
                Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
            }
        }
        // The input route the focus owner delivered last (the HID path's
        // destination), and how many deliveries there were.
        Some("input_route") => {
            let (epoch, target) = st.routing.current();
            Json(json!({"epoch": epoch, "target": target, "deliveries": st.routing.deliveries().len()})).into_response()
        }
        Some("focus_latency") => Json(json!(st.focus.latency())).into_response(),
        Some("export") => Json(export_entries(&st.registry, &st.scaffold)).into_response(),
        _ => (StatusCode::BAD_REQUEST, "unknown op").into_response(),
    }
}

async fn serve(
    listen: SocketAddr,
    state_dir: PathBuf,
    auth: bool,
    admin_password: Option<String>,
    node_api_token: Option<String>,
    events_token: Option<String>,
) -> std::io::Result<()> {
    if listen.port() == 7380 {
        return Err(std::io::Error::other("refusing to bind port 7380 (the running controller's port)"));
    }
    std::fs::create_dir_all(&state_dir)?;
    let bus = BroadcastSink::new(1024);
    let fallback = match node_api_token.filter(|t| !t.trim().is_empty()) {
        Some(t) => FallbackToken::Enabled(t),
        None => FallbackToken::Disabled,
    };
    let registry = Arc::new(NodeRegistry::open(
        RegistryConfig {
            auth_enabled: auth,
            fallback,
        },
        Arc::new(bus.clone()),
        Some(StateFile::in_state_dir(&state_dir)),
    )?);
    let scaffold = Arc::new(scaffold::Scaffold::open(
        state_dir.join("scaffold").join("state.json"),
        auth,
        admin_password.as_deref(),
        events_token,
        bus.clone(),
    )?);
    let node_http = Arc::new(ReqwestNodeHttp::new().map_err(std::io::Error::other)?);
    let authn: Arc<dyn Authenticator> = scaffold.clone();
    let nodes = NodesHttp::new(registry.clone(), authn, node_http);
    let routing = Arc::new(RecordingRouting::default());
    let hook: Arc<dyn InputRouting> = routing.clone();
    let focus_owner = Arc::new(FocusOwner::new(registry.clone(), hook));
    let secret = generate_token();
    let internal_state = Internal {
        registry: registry.clone(),
        focus: focus_owner.clone(),
        routing,
        scaffold: scaffold.clone(),
        secret: secret.clone(),
    };
    let app = Router::new()
        .merge(router(nodes.clone()))
        .merge(focus::http::router(focus::http::FocusHttp {
            focus: focus_owner.clone(),
            nodes: nodes.clone(),
        }))
        .merge(scaffold::routes(scaffold::App {
            nodes,
            registry: registry.clone(),
            focus: focus_owner,
            scaffold,
            bus,
        }))
        .merge(Router::new().route("/__testserver/internal", post(internal)).with_state(internal_state));
    let listener = tokio::net::TcpListener::bind(listen).await?;
    let addr = listener.local_addr()?;
    atomic_write(
        &state_dir.join(CONTROL_FILE),
        json!({"addr": addr.to_string(), "secret": secret, "pid": std::process::id()}).to_string().as_bytes(),
        0o600,
    )?;
    tracing::info!(%addr, "ozma-core-nodes-testserver listening");
    axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(async {
            let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .expect("SIGTERM handler");
            tokio::select! {
                _ = term.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
        })
        .await?;
    registry.flush()?;
    Ok(())
}

async fn call_internal(state_dir: &Path, op: Value) -> Result<String, String> {
    let control: Value = serde_json::from_slice(
        &std::fs::read(state_dir.join(CONTROL_FILE)).map_err(|e| format!("no running test server: {e}"))?,
    )
    .map_err(|e| e.to_string())?;
    let addr = control["addr"].as_str().unwrap_or("");
    let secret = control["secret"].as_str().unwrap_or("");
    let resp = reqwest::Client::new()
        .post(format!("http://{addr}/__testserver/internal"))
        .header("x-testserver-secret", secret)
        .json(&op)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = resp.status();
    let text = resp.text().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        return Err(format!("internal op failed: {status} {text}"));
    }
    Ok(text)
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with_writer(std::io::stderr)
        .init();
    let cli = Cli::parse();
    let result = match cli.cmd {
        Cmd::Serve {
            listen,
            state_dir,
            auth,
            admin_password,
            node_api_token,
            events_token,
        } => serve(listen, state_dir, auth, admin_password, node_api_token, events_token)
            .await
            .map_err(|e| e.to_string()),
        Cmd::Internal { state_dir } => {
            let mut raw = String::new();
            if let Err(e) = std::io::Read::read_to_string(&mut std::io::stdin(), &mut raw) {
                eprintln!("{e}");
                std::process::exit(2);
            }
            match serde_json::from_str::<Value>(&raw) {
                Ok(op) => call_internal(&state_dir, op).await.map(|t| println!("{t}")),
                Err(e) => Err(e.to_string()),
            }
        }
        Cmd::Export { state_dir } => call_internal(&state_dir, json!({"op": "export"})).await.map(|t| println!("{t}")),
    };
    if let Err(e) = result {
        eprintln!("ozma-core-nodes-testserver: {e}");
        std::process::exit(1);
    }
}
