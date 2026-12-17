// SPDX-License-Identifier: AGPL-3.0-only
//! The grid capability: the fifteen routes of `org.ozma.controller.grid` 1.0
//! with the legacy handlers' behaviour (`controller/api.py`, grid section),
//! on [`ozma_capability::Capability`].
//!
//! Scopes are not checked here: the core admits the request against the
//! route's scope and the capability runtime checks the context again.
//!
//! Like FastAPI, requests are routed on the percent-decoded path, so a raw
//! parameter that decodes to a `/` can land on another route or none
//! (`404 {"detail": "Not Found"}`). Errors are rendered as FastAPI renders
//! them: `HTTPException` as `{"detail": ...}`, an uncaught exception as
//! `500 text/plain "Internal Server Error"`.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use ozma_capability::capability::{Capability, Cx, HandlerError, HttpRequest, HttpResponse};
use ozma_capability::manifest::Method;
use ozma_capability::wire::Phase;
use ozma_capability::FaultError;
use serde_json::{json, Map, Value};
use tokio::task::JoinHandle;

use crate::health;
use crate::leases::LeaseGrant;
use crate::model::{desk, desk_from_request, feed_from_request, Grid, GridError};
use crate::ordered::J;
use crate::pyvalue::truthy;
use crate::store::Store;

/// Legacy defaults (`main.py`: `getattr(config, "grid_name", "Ozma Grid")`, `grid_port` 7381).
pub const DEFAULT_NAME: &str = "Ozma Grid";
pub const DEFAULT_PORT: u16 = 7381;
const CORE: &str = "org.ozma.controller.core";

/// How the instance is configured by its host.
#[derive(Debug, Clone)]
pub struct GridConfig {
    /// The grant delivered core-locally (ABI 1.0), or `None` to take the
    /// `register` lease records (ABI 1.1).
    pub leases: Option<LeaseGrant>,
    /// The holder name the core wrote into the storage lease marker.
    pub holder: String,
}

struct Running {
    grid: health::Shared,
    health: JoinHandle<()>,
    _mdns: Option<crate::mdns::Announcement>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.health.abort();
    }
}

/// The capability. Serves once `register` has opened the storage lease.
pub struct GridCapability {
    config: GridConfig,
    running: Mutex<Option<Running>>,
}

impl GridCapability {
    pub fn new(config: GridConfig) -> Self {
        Self {
            config,
            running: Mutex::new(None),
        }
    }

    fn grid(&self) -> Option<health::Shared> {
        lock(&self.running).as_ref().map(|r| r.grid.clone())
    }

    async fn setting(cx: &Cx, key: &str) -> Result<Option<Value>, FaultError> {
        match cx.core.call(CORE, 1, "settings.get", json!({ "key": key })).await {
            Ok(v) => Ok(v.get("value").cloned()),
            Err(e) if e.fault == ozma_capability::Fault::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    async fn start(&self, cx: &Cx) -> Result<(), HandlerError> {
        if lock(&self.running).is_some() {
            return Ok(());
        }
        let delivered;
        let leases = match &self.config.leases {
            Some(l) => l,
            None => {
                delivered = LeaseGrant::from_records(crate::CAPABILITY_ID, &cx.core.leases());
                &delivered
            }
        };
        let dir = leases
            .storage
            .get("state")
            .ok_or_else(|| HandlerError::failed("no storage lease for resource state"))?;
        let store = Store::open(dir, &self.config.holder).map_err(HandlerError::failed)?;
        let (name, port) = if leases.settings.contains_key("settings") {
            let name = Self::setting(cx, "grid.name").await?;
            let port = Self::setting(cx, "grid.port").await?;
            (
                name.and_then(|v| v.as_str().map(str::to_string)).unwrap_or_else(|| DEFAULT_NAME.into()),
                port.and_then(|v| v.as_u64()).and_then(|p| u16::try_from(p).ok()).unwrap_or(DEFAULT_PORT),
            )
        } else {
            (DEFAULT_NAME.into(), DEFAULT_PORT)
        };
        tracing::info!(dir = %dir.display(), epoch = store.epoch(), %name, port, "grid storage lease opened");
        let grid: health::Shared = Arc::new(Mutex::new(Grid::open(name.clone(), port, store)));
        let mdns = if leases.ports.contains_key("mdns") {
            match crate::mdns::announce(&name, port) {
                Ok(a) => Some(a),
                Err(e) => {
                    tracing::warn!(error = %e, "mDNS announcement failed");
                    None
                }
            }
        } else {
            tracing::info!("no mdns lease: the grid is not announced");
            None
        };
        let egress = leases.egress.get("desk-health").cloned();
        if egress.is_none() {
            tracing::warn!("no desk-health network lease: every Desk will count as not answering");
        }
        let health = tokio::spawn(health::run(grid.clone(), egress));
        *lock(&self.running) = Some(Running {
            grid,
            health,
            _mdns: mdns,
        });
        Ok(())
    }

    fn stop(&self) {
        if lock(&self.running).take().is_some() {
            tracing::info!("grid stopped");
        }
    }

    /// The state, for tests and the in-process host.
    pub fn shared(&self) -> Option<health::Shared> {
        self.grid()
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[async_trait]
impl Capability for GridCapability {
    async fn lifecycle(&self, phase: Phase, cx: &Cx) -> Result<Option<String>, HandlerError> {
        match phase {
            Phase::Register => self.start(cx).await?,
            Phase::Health if self.grid().is_none() => return Err(HandlerError::failed("grid not started")),
            Phase::Unregister => self.stop(),
            _ => {}
        }
        Ok(None)
    }

    async fn http(&self, req: HttpRequest, _cx: Cx) -> Result<HttpResponse, HandlerError> {
        let Some(grid) = self.grid() else {
            return Ok(detail(503, "Grid service not available"));
        };
        let content_type = req.header("content-type").map(str::to_string);
        let body = req.body.bytes().await.map_err(HandlerError::failed)?;
        Ok(match route(req.method, &req.path) {
            Routed::NotFound => detail(404, "Not Found"),
            Routed::MethodNotAllowed => detail(405, "Method Not Allowed"),
            Routed::Op(op) => {
                let r = handle(&grid, op, &req.query, content_type.as_deref(), &body);
                match r {
                    Ok(resp) => resp,
                    Err(GridError::Internal(why)) => {
                        tracing::error!(path = %req.path, error = %why, "Exception in ASGI application");
                        internal_error()
                    }
                    Err(GridError::Store(e)) => {
                        tracing::error!(path = %req.path, error = %e, "grid state write failed");
                        internal_error()
                    }
                }
            }
        })
    }
}

/// `HTTPException(status, detail)`.
pub fn detail(status: u16, detail: &str) -> HttpResponse {
    HttpResponse::json(status, &json!({ "detail": detail }))
}

/// Starlette's `ServerErrorMiddleware` response.
pub fn internal_error() -> HttpResponse {
    HttpResponse::new(500, "Internal Server Error").header("content-type", "text/plain; charset=utf-8")
}

fn ok(j: J) -> HttpResponse {
    HttpResponse {
        status: 200,
        headers: vec![("content-type".into(), "application/json".into())],
        body: ozma_capability::ResponseBody::Full(j.to_bytes().into()),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    State,
    ListDesks,
    GetDesk(String),
    RegisterDesk,
    UpdateDesk(String),
    UnregisterDesk(String),
    ListClaims,
    Claim,
    Release(String),
    Failover(String),
    ListFeeds,
    GetFeed(String),
    RegisterFeed,
    UnregisterFeed(String),
    Subscribe(String),
    Unsubscribe(String),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Routed {
    Op(Op),
    MethodNotAllowed,
    NotFound,
}

/// Starlette routing over the decoded path, in the order `api.py`
/// registers the grid routes.
pub fn route(method: Method, raw_path: &str) -> Routed {
    let path = percent_encoding::percent_decode_str(raw_path).decode_utf8_lossy();
    let segs: Vec<&str> = path.split('/').collect();
    let Some(rest) = segs.get(..4).filter(|p| *p == ["", "api", "v1", "grid"]).map(|_| &segs[4..]) else {
        return Routed::NotFound;
    };
    let p = |s: &str| s.to_string();
    let param = |s: &&str| !s.is_empty();
    use Method::*;
    // (methods, op) for each template that matches the path.
    let candidates: Vec<(&[Method], Op)> = match rest {
        ["state"] => vec![(&[Get], Op::State)],
        ["desks"] => vec![(&[Get], Op::ListDesks), (&[Post], Op::RegisterDesk)],
        ["desks", id] if param(id) => vec![
            (&[Get], Op::GetDesk(p(id))),
            (&[Put], Op::UpdateDesk(p(id))),
            (&[Delete], Op::UnregisterDesk(p(id))),
        ],
        ["claims"] => vec![(&[Get], Op::ListClaims), (&[Post], Op::Claim)],
        ["claims", id] if param(id) => vec![(&[Delete], Op::Release(p(id)))],
        ["desks", id, "failover-candidates"] if param(id) => vec![(&[Get], Op::Failover(p(id)))],
        ["feeds"] => vec![(&[Get], Op::ListFeeds), (&[Post], Op::RegisterFeed)],
        ["feeds", id] if param(id) => vec![(&[Get], Op::GetFeed(p(id))), (&[Delete], Op::UnregisterFeed(p(id)))],
        ["feeds", id, "subscribe"] if param(id) => vec![(&[Post], Op::Subscribe(p(id)))],
        ["feeds", id, "unsubscribe"] if param(id) => vec![(&[Post], Op::Unsubscribe(p(id)))],
        _ => vec![],
    };
    if candidates.is_empty() {
        return Routed::NotFound;
    }
    // Starlette adds HEAD to every GET route.
    let allowed = |ms: &[Method]| ms.contains(&method) || (method == Head && ms.contains(&Get));
    match candidates.into_iter().find(|(ms, _)| allowed(ms)) {
        Some((_, op)) => Routed::Op(op),
        None => Routed::MethodNotAllowed,
    }
}

/// `await request.json()`: a JSON document (a UTF-8 BOM is accepted, as
/// `json.loads` on bytes accepts it). Anything else is a 500.
fn json_body(body: &[u8]) -> Result<Value, GridError> {
    let body = body.strip_prefix(b"\xef\xbb\xbf").unwrap_or(body);
    serde_json::from_slice(body).map_err(|e| GridError::Internal(format!("JSONDecodeError: {e}")))
}

/// A body used as a `dict` (`body.get`, `body["k"]`, `**body`).
fn object(v: Value) -> Result<Map<String, Value>, GridError> {
    match v {
        Value::Object(m) => Ok(m),
        other => Err(GridError::Internal(format!("AttributeError/TypeError: body is {other}"))),
    }
}

fn get_or<'a>(m: &'a Map<String, Value>, k: &str, default: &'a Value) -> &'a Value {
    m.get(k).unwrap_or(default)
}

/// One handler, run under the state lock without awaiting (each Python
/// handler runs to completion between two awaits of the event loop).
pub fn handle(grid: &health::Shared, op: Op, query: &str, content_type: Option<&str>, body: &[u8]) -> Result<HttpResponse, GridError> {
    let mut g = grid.lock().unwrap_or_else(|e| e.into_inner());
    let empty = json!("");
    let s = |v: &str| Value::String(v.to_string());
    Ok(match op {
        Op::State => ok(g.show_state()),
        Op::ListDesks => ok(J::obj(vec![("desks", J::A(g.list_desks()))])),
        Op::GetDesk(id) => match g.get_desk(&s(&id)) {
            Some(d) => ok(d),
            None => detail(404, &format!("Desk {id} not found")),
        },
        Op::RegisterDesk => {
            let body = object(json_body(body)?)?;
            let d = desk_from_request(&body)?;
            let id = d.id.clone();
            g.register_desk(d)?;
            ok(J::obj(vec![("ok", json!(true).into()), ("desk_id", id.into())]))
        }
        Op::UpdateDesk(id) => {
            let body = object(json_body(body)?)?;
            if body.contains_key("desk_id") {
                return Err(GridError::Internal("TypeError: update_desk() got multiple values for argument 'desk_id'".into()));
            }
            match g.update_desk(&s(&id), &body)? {
                Some(d) => ok(d),
                None => detail(404, &format!("Desk {id} not found")),
            }
        }
        Op::UnregisterDesk(id) => {
            g.unregister_desk(&s(&id))?;
            ok(J::obj(vec![("ok", json!(true).into()), ("desk_id", s(&id).into())]))
        }
        Op::ListClaims => ok(J::obj(vec![("claims", J::A(g.list_claims()))])),
        Op::Claim => {
            let body = object(json_body(body)?)?;
            let mark_id = get_or(&body, "mark_id", &empty).clone();
            let desk_id = get_or(&body, "desk_id", &empty).clone();
            if !truthy(&mark_id) || !truthy(&desk_id) {
                return Ok(detail(400, "mark_id and desk_id are required"));
            }
            let shared = get_or(&body, "shared", &Value::Bool(false)).clone();
            let done = g.claim_mark(&mark_id, &desk_id, &shared)?;
            ok(J::obj(vec![("ok", json!(done).into()), ("mark_id", mark_id.into()), ("desk_id", desk_id.into())]))
        }
        Op::Release(mark_id) => {
            // Query `desk_id` (last value wins), else a JSON body when the
            // content type is exactly application/json (legacy defect 4).
            let mut desk_id = form_urlencoded::parse(query.as_bytes())
                .filter(|(k, _)| k == "desk_id")
                .map(|(_, v)| Value::String(v.into_owned()))
                .last()
                .unwrap_or_else(|| empty.clone());
            if !truthy(&desk_id) {
                desk_id = if content_type == Some("application/json") {
                    get_or(&object(json_body(body)?)?, "desk_id", &empty).clone()
                } else {
                    empty.clone()
                };
            }
            let done = g.release_mark(&s(&mark_id), &desk_id)?;
            ok(J::obj(vec![("ok", json!(done).into()), ("mark_id", s(&mark_id).into())]))
        }
        Op::Failover(id) => {
            let c: Vec<J> = g.failover_candidates(&s(&id))?.iter().map(|d| desk(d).to_dict()).collect();
            ok(J::obj(vec![("candidates", J::A(c))]))
        }
        Op::ListFeeds => ok(J::obj(vec![("feeds", J::A(g.list_feeds()))])),
        Op::GetFeed(id) => match g.get_feed(&s(&id)) {
            Some(f) => ok(f),
            None => detail(404, &format!("Feed {id} not found")),
        },
        Op::RegisterFeed => {
            let body = object(json_body(body)?)?;
            let f = feed_from_request(&body)?;
            let id = f.feed_id.clone();
            g.register_feed(f)?;
            ok(J::obj(vec![("ok", json!(true).into()), ("feed_id", id.into())]))
        }
        Op::UnregisterFeed(id) => {
            if !g.unregister_feed(&s(&id))? {
                return Ok(detail(404, &format!("Feed {id} not found")));
            }
            ok(J::obj(vec![("ok", json!(true).into()), ("feed_id", s(&id).into())]))
        }
        Op::Subscribe(id) => {
            let body = object(json_body(body)?)?;
            let desk_id = get_or(&body, "desk_id", &empty).clone();
            if !truthy(&desk_id) {
                return Ok(detail(400, "desk_id is required"));
            }
            if !g.subscribe_feed(&s(&id), &desk_id)? {
                return Ok(detail(404, &format!("Feed {id} not found")));
            }
            ok(J::obj(vec![("ok", json!(true).into()), ("feed_id", s(&id).into()), ("desk_id", desk_id.into())]))
        }
        Op::Unsubscribe(id) => {
            // Legacy defect 5: an empty desk_id is accepted here.
            let body = object(json_body(body)?)?;
            let desk_id = get_or(&body, "desk_id", &empty).clone();
            if !g.unsubscribe_feed(&s(&id), &desk_id)? {
                return Ok(detail(404, &format!("Feed {id} not found")));
            }
            ok(J::obj(vec![("ok", json!(true).into()), ("feed_id", s(&id).into()), ("desk_id", desk_id.into())]))
        }
    })
}
