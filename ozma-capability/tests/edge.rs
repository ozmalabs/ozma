// SPDX-License-Identifier: AGPL-3.0-only
//! The axum edge adapter in front of an in-process capability.

mod common;

use std::sync::Arc;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use bytes::Bytes;
use http_body_util::BodyExt;
use ozma_capability::capability::{Capability, Cx, HandlerError, HttpRequest, HttpResponse};
use ozma_capability::context::{Principal, PrincipalId, PrincipalKind, SessionId};
use ozma_capability::edge::{Authenticator, Edge};
use ozma_capability::host::{Authenticated, HostConfig, NoCoreService};
use ozma_capability::scopes::Scope;
use serde_json::{json, Value};
use tower::ServiceExt;

use common::{core, host_with, minimal, signed};

struct HeaderAuth;

impl Authenticator for HeaderAuth {
    fn authenticate(&self, parts: &axum::http::request::Parts) -> Option<Authenticated> {
        let user = parts.headers.get("x-test-user")?.to_str().ok()?;
        let scopes = parts
            .headers
            .get("x-test-scopes")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("read")
            .split(',')
            .filter_map(|s| serde_json::from_value::<Scope>(json!(s)).ok())
            .collect();
        Some(Authenticated {
            principal: Principal {
                kind: PrincipalKind::User,
                id: PrincipalId::new(user)?,
            },
            scopes,
            session: SessionId::new("s-1"),
            auth_method: None,
        })
    }
}

struct Files;

#[async_trait]
impl Capability for Files {
    async fn http(&self, request: HttpRequest, _cx: Cx) -> Result<HttpResponse, HandlerError> {
        let headers: Vec<String> = request.headers.iter().map(|(n, _)| n.clone()).collect();
        let route = request.route.clone();
        let path = request.path.clone();
        let query = request.query.clone();
        let anonymous = request.context.principal.is_none();
        let body = request.body.bytes().await.map_err(HandlerError::failed)?;
        if route == "boom" {
            return Err(HandlerError::failed("handler crashed"));
        }
        if route == "big" {
            return Ok(HttpResponse::new(200, Bytes::from(vec![b'z'; 70_000])));
        }
        Ok(HttpResponse::json(201, &json!({
            "route": route, "path": path, "query": query, "headers": headers,
            "anonymous": anonymous, "len": body.len()
        }))
        .header("x-capability", "files"))
    }
}

async fn edge() -> axum::Router {
    let mut config = HostConfig::new(core());
    config.route_policy = serde_json::from_value(json!({"unauthenticated": {"files": {}}})).unwrap();
    let host = host_with(config, Arc::new(NoCoreService));
    let mut m = minimal("files");
    m["routes"] = json!([
        {"id": "file", "path": "/api/v1/files/{file:path}", "methods": ["GET", "PUT"], "scope": "read", "kind": "http", "max_body_bytes": 100000},
        {"id": "upload", "path": "/api/v1/upload", "methods": ["POST"], "scope": "write", "kind": "http", "max_body_bytes": 100000},
        {"id": "boom", "path": "/api/v1/boom", "methods": ["GET"], "scope": "read", "kind": "http"},
        {"id": "big", "path": "/api/v1/big", "methods": ["GET"], "scope": "read", "kind": "http"},
        {"id": "public", "path": "/.well-known/files", "methods": ["GET"], "auth": "none", "kind": "http"}
    ]);
    let ticket = host.admit(&signed(m)).unwrap();
    host.attach_in_process(&ticket, Arc::new(Files));
    host.activate(&ticket).await.unwrap();
    let core_router = axum::Router::new().route("/api/v1/status", axum::routing::get(|| async { "core ok" }));
    Edge::new(host, Arc::new(HeaderAuth)).with_core(core_router).router()
}

async fn send(router: &axum::Router, req: Request<Body>) -> (StatusCode, Bytes, axum::http::HeaderMap) {
    let r = router.clone().oneshot(req).await.unwrap();
    let status = r.status();
    let headers = r.headers().clone();
    (status, r.into_body().collect().await.unwrap().to_bytes(), headers)
}

fn get(path: &str) -> axum::http::request::Builder {
    Request::builder().uri(path).header("x-test-user", "alice")
}

#[tokio::test]
async fn edge_maps_routes_auth_and_faults() {
    let router = edge().await;
    // Raw percent-encoded tail, credentials stripped, query forwarded.
    let (status, body, headers) = send(
        &router,
        get("/api/v1/files/a%2Fb/c.txt?x=1")
            .header("authorization", "Bearer t")
            .header("cookie", "c=1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(headers["x-capability"], "files");
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["path"], "/api/v1/files/a%2Fb/c.txt");
    assert_eq!(v["query"], "x=1");
    let names: Vec<&str> = v["headers"].as_array().unwrap().iter().map(|h| h.as_str().unwrap()).collect();
    assert!(!names.contains(&"authorization") && !names.contains(&"cookie"));
    // 401 without credentials, but not on an auth: none route.
    let (status, _, _) = send(&router, Request::builder().uri("/api/v1/files/x").body(Body::empty()).unwrap()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, body, _) = send(&router, Request::builder().uri("/.well-known/files").body(Body::empty()).unwrap()).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["anonymous"], true);
    // 404, 405, 403 (fault mapping), 413 before dispatch.
    assert_eq!(send(&router, get("/api/v1/nothing").body(Body::empty()).unwrap()).await.0, StatusCode::NOT_FOUND);
    assert_eq!(send(&router, get("/api/v1/upload").body(Body::empty()).unwrap()).await.0, StatusCode::METHOD_NOT_ALLOWED);
    let (status, body, _) = send(&router, get("/api/v1/upload").method("POST").body(Body::from("{}")).unwrap()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), json!({"detail": "denied"}));
    let (status, _, _) = send(
        &router,
        get("/api/v1/upload")
            .method("POST")
            .header("x-test-scopes", "admin")
            .header("content-length", "200000")
            .body(Body::from(vec![0u8; 200_000]))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    // Streamed request body (> 32 KiB) and streamed response (> 32 KiB).
    let (status, body, _) = send(
        &router,
        get("/api/v1/upload").method("POST").header("x-test-scopes", "write").body(Body::from(vec![1u8; 50_000])).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["len"], 50_000);
    let (status, body, _) = send(&router, get("/api/v1/big").body(Body::empty()).unwrap()).await;
    assert_eq!((status, body.len()), (StatusCode::OK, 70_000));
    // Handler error on http is a 500 result.
    assert_eq!(send(&router, get("/api/v1/boom").body(Body::empty()).unwrap()).await.0, StatusCode::INTERNAL_SERVER_ERROR);
    // Core routes go to the core router.
    let (status, body, _) = send(&router, Request::builder().uri("/api/v1/status").body(Body::empty()).unwrap()).await;
    assert_eq!((status, &body[..]), (StatusCode::OK, &b"core ok"[..]));
}
