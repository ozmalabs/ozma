// SPDX-License-Identifier: AGPL-3.0-only
//! The core focus routes: the `focus` group of `capabilities/core/core.json`
//! (`POST /api/v1/nodes/{node_id}/activate`, scope `write`).
//!
//! Status and body follow `controller/api.py` `activate_node`: 200
//! `{"ok": true, "active_node_id": id}`, 404 `{"detail": "Node not found"}`.
//! The one difference is D5: a direct activation clears the active scenario.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{ConnectInfo, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::json;

use super::FocusOwner;
use crate::nodes::http::error_response;
use crate::nodes::{NodesHttp, Scope};

/// The routes this module serves: method, path template, scope.
pub const ROUTES: &[(&str, &str, &str)] = &[("POST", "/api/v1/nodes/{node_id}/activate", "write")];

#[derive(Clone)]
pub struct FocusHttp {
    pub focus: Arc<FocusOwner>,
    /// Authorization (the same authenticator as the node routes).
    pub nodes: NodesHttp,
}

pub fn router(state: FocusHttp) -> Router {
    Router::new()
        .route("/api/v1/nodes/:node_id/activate", post(activate))
        .with_state(state)
}

async fn activate(
    State(st): State<FocusHttp>,
    headers: HeaderMap,
    ci: Option<ConnectInfo<SocketAddr>>,
    Path(node_id): Path<String>,
) -> Response {
    let ip = ci.map(|c| c.0.ip().to_string()).unwrap_or_else(|| "127.0.0.1".into());
    if let Err(r) = st.nodes.authorize(&headers, &ip, Scope::Write) {
        return r;
    }
    let focus = st.focus.clone();
    let id = node_id.clone();
    let r = match tokio::task::spawn_blocking(move || focus.activate(&id, None)).await {
        Ok(r) => r,
        Err(e) => std::panic::resume_unwind(e.into_panic()),
    };
    match r {
        Ok(_) => (StatusCode::OK, Json(json!({"ok": true, "active_node_id": node_id}))).into_response(),
        Err(e) => error_response(&e.to_node_error()),
    }
}
