//! Integration tests for `OzmaClient` against a mock `axum` local agent server.

use std::sync::{Arc, Mutex};

use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};

use ozma_agent_ui::client::{ApprovalDecisionBody, ApprovalRequest, ClientError, OzmaClient};

#[derive(Default)]
struct MockAgentState {
    paused: bool,
    approvals: Vec<ApprovalRequest>,
    decisions: Vec<(String, String, Option<String>)>,
    required_token: Option<String>,
}

type SharedState = Arc<Mutex<MockAgentState>>;

fn check_auth(headers: &HeaderMap, state: &SharedState) -> Result<(), StatusCode> {
    let guard = state.lock().expect("lock poisoned");
    if let Some(expected) = &guard.required_token {
        let auth = headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok());
        let expected_hdr = format!("Bearer {expected}");
        if auth != Some(expected_hdr.as_str()) {
            return Err(StatusCode::UNAUTHORIZED);
        }
    }
    Ok(())
}

async fn healthz() -> &'static str {
    "ok"
}

async fn status(
    headers: HeaderMap,
    State(state): State<SharedState>,
) -> Result<Json<Value>, StatusCode> {
    check_auth(&headers, &state)?;
    let guard = state.lock().expect("lock poisoned");
    Ok(Json(json!({
        "status": if guard.paused { "paused" } else { "running" },
        "version": "0.1.0",
        "paused": guard.paused,
        "pending_approvals": guard.approvals.len(),
    })))
}

async fn pending_approvals(
    headers: HeaderMap,
    State(state): State<SharedState>,
) -> Result<Json<Value>, StatusCode> {
    check_auth(&headers, &state)?;
    let guard = state.lock().expect("lock poisoned");
    Ok(Json(json!({ "approvals": guard.approvals })))
}

async fn decide_approval(
    action: &'static str,
    id: String,
    headers: HeaderMap,
    state: SharedState,
    body: Option<Json<ApprovalDecisionBody>>,
) -> Result<Json<Value>, StatusCode> {
    check_auth(&headers, &state)?;
    let mut guard = state.lock().expect("lock poisoned");
    let pos = guard
        .approvals
        .iter()
        .position(|r| r.id == id)
        .ok_or(StatusCode::NOT_FOUND)?;
    guard.approvals.remove(pos);
    let reason = body.and_then(|b| b.0.reason);
    guard.decisions.push((id, action.to_string(), reason));
    Ok(Json(json!({ "ok": true })))
}

async fn approve(
    Path(id): Path<String>,
    headers: HeaderMap,
    State(state): State<SharedState>,
    body: Json<ApprovalDecisionBody>,
) -> Result<Json<Value>, StatusCode> {
    decide_approval("approve", id, headers, state, Some(body)).await
}

async fn deny(
    Path(id): Path<String>,
    headers: HeaderMap,
    State(state): State<SharedState>,
    body: Json<ApprovalDecisionBody>,
) -> Result<Json<Value>, StatusCode> {
    decide_approval("deny", id, headers, state, Some(body)).await
}

async fn always_allow(
    Path(id): Path<String>,
    headers: HeaderMap,
    State(state): State<SharedState>,
    body: Json<ApprovalDecisionBody>,
) -> Result<Json<Value>, StatusCode> {
    decide_approval("always_allow", id, headers, state, Some(body)).await
}

async fn pause(
    headers: HeaderMap,
    State(state): State<SharedState>,
) -> Result<Json<Value>, StatusCode> {
    check_auth(&headers, &state)?;
    let mut guard = state.lock().expect("lock poisoned");
    guard.paused = true;
    Ok(Json(json!({ "ok": true, "status": "paused" })))
}

async fn resume(
    headers: HeaderMap,
    State(state): State<SharedState>,
) -> Result<Json<Value>, StatusCode> {
    check_auth(&headers, &state)?;
    let mut guard = state.lock().expect("lock poisoned");
    guard.paused = false;
    Ok(Json(json!({ "ok": true, "status": "running" })))
}

async fn spawn_mock_agent(state: SharedState) -> String {
    let app = Router::new()
        .route("/healthz", get(healthz))
        .route("/api/v1/status", get(status))
        .route("/api/v1/approvals/pending", get(pending_approvals))
        .route("/api/v1/approvals/:id/approve", post(approve))
        .route("/api/v1/approvals/:id/deny", post(deny))
        .route("/api/v1/approvals/:id/always-allow", post(always_allow))
        .route("/api/v1/pause", post(pause))
        .route("/api/v1/resume", post(resume))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve");
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn client_approval_and_pause_resume_round_trip() {
    let state = Arc::new(Mutex::new(MockAgentState {
        paused: false,
        approvals: vec![
            ApprovalRequest {
                id: "req-1".to_string(),
                requester: "peer-a".to_string(),
                action: "remote_input".to_string(),
                description: "Keyboard and mouse".to_string(),
                duration_secs: Some(120),
                created_at: None,
            },
            ApprovalRequest {
                id: "req-2".to_string(),
                requester: "peer-b".to_string(),
                action: "clipboard".to_string(),
                description: "Read clipboard".to_string(),
                duration_secs: None,
                created_at: None,
            },
            ApprovalRequest {
                id: "req-3".to_string(),
                requester: "peer-c".to_string(),
                action: "session".to_string(),
                description: "View display".to_string(),
                duration_secs: Some(600),
                created_at: None,
            },
        ],
        decisions: Vec::new(),
        required_token: Some("secret-123".to_string()),
    }));

    let base_url = spawn_mock_agent(state.clone()).await;

    // Unauthenticated client gets 401.
    let unauth = OzmaClient::new(&base_url, None);
    let err = unauth.get_status().await.unwrap_err();
    assert!(matches!(
        err,
        ClientError::HttpStatus {
            status: reqwest::StatusCode::UNAUTHORIZED,
            ..
        }
    ));

    // Authenticated client succeeds across all endpoints.
    let client = OzmaClient::new(&base_url, Some("secret-123".to_string()));
    client.healthz().await.unwrap();

    let st = client.get_status().await.unwrap();
    assert_eq!(st.status, "running");
    assert!(!st.is_paused());
    assert_eq!(st.pending_approvals, 3);

    let pending = client.pending_approvals().await.unwrap();
    assert_eq!(pending.len(), 3);

    assert!(client.approve("req-1").await.unwrap().ok);
    assert!(client.deny("req-2", Some("not allowed")).await.unwrap().ok);
    assert!(client.always_allow("req-3").await.unwrap().ok);
    assert!(client.pending_approvals().await.unwrap().is_empty());

    assert!(client.pause().await.unwrap().ok);
    assert!(client.get_status().await.unwrap().is_paused());

    assert!(client.resume().await.unwrap().ok);
    assert!(!client.get_status().await.unwrap().is_paused());

    let guard = state.lock().expect("lock poisoned");
    assert_eq!(
        guard.decisions,
        vec![
            ("req-1".to_string(), "approve".to_string(), None),
            (
                "req-2".to_string(),
                "deny".to_string(),
                Some("not allowed".to_string())
            ),
            ("req-3".to_string(), "always_allow".to_string(), None),
        ]
    );
}
