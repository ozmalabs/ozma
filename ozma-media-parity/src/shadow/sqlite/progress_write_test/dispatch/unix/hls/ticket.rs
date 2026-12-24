// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Fixture-only ticket for reusing a ready HLS package.
use super::*;
use axum::{
    http::{header, request::Parts, HeaderValue},
    middleware::{from_fn, Next},
    response::{IntoResponse, Response},
};
use ozma_capability::{context::SessionId, host::Authenticated};
use ozma_controller_auth::{
    authn::{Identity, Method as AuthMethod},
    jwt,
};

const USER: &str = "fixture-user-1";
const NAME: &str = "ozma_media_hls";
const AUD: &str = "ozma-media-hls";
pub(super) const INTERNAL: &str = "x-fixture-hls-ticket";
pub(super) const SIBLING: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

#[derive(serde::Serialize, serde::Deserialize, PartialEq)]
pub(super) struct Binding {
    pub session: String,
    pub offer: String,
    pub grant: String,
    pub revision: String,
    pub fingerprint: String,
}

impl Binding {
    pub fn digest(&self) -> SessionId {
        let bytes = serde_json::to_vec(&(AUD, USER, SCOPE, self)).unwrap();
        SessionId::new(format!("{:x}", Sha256::digest(bytes))).unwrap()
    }
}

fn target(path: &str) -> Option<(&'static str, &'static str)> {
    match path {
        "/api/v1/media/offers/offer%3Afixture%3Afx-a/hls" => Some((SESSION, "offer:fixture:fx-a")),
        "/api/v1/media/offers/offer%3Afixture%3Afx-b/hls" => Some((SIBLING, "offer:fixture:fx-b")),
        _ => None,
    }
}

fn verify(token: &str, key: &[u8; 32]) -> Option<Binding> {
    let now = jwt::now_secs();
    let c = jwt::verify(token, key, Some(AUD), None, now)?;
    if c.sub != USER
        || c.scopes != ["read"]
        || c.raw.get("aud")? != AUD
        || c.raw.get("principal_scope")? != SCOPE
        || c.exp <= now
        || c.iat? > now
        || c.exp - c.iat? != 300.0
    {
        return None;
    }
    serde_json::from_value(c.raw.get("binding")?.clone()).ok()
}

pub(in super::super) fn authenticate(parts: &Parts, key: &[u8; 32]) -> Option<Authenticated> {
    let (session, asset) = parts.uri.path().strip_prefix(HLS)?.split_once('/')?;
    if parts.method != "GET" || !matches!(session, SESSION | SIBLING) || !ASSETS.contains(&asset) {
        return None;
    }
    let binding = verify(tickets::single_cookie(parts, NAME)?, key)?;
    if binding.session != session {
        return None;
    }
    let mut auth = Identity::user(USER, vec![Scope::Read], AuthMethod::Jwt).authenticated();
    auth.session = Some(binding.digest());
    Some(auth)
}

pub(in super::super) fn issue(worker: &Writer, request: HttpRequest, cx: &Cx) -> HttpResponse {
    if !worker.root.join(tickets::HLS_EXPERIMENT).is_file() {
        return HttpResponse::json(404, &json!({"detail":MISSING}));
    }
    let auth = authenticated(&request);
    assert!(request.header("cookie").is_none() && request.header(INTERNAL).is_none());
    let error = |status| HttpResponse::json(status, &json!({"detail":MISSING}));
    if auth.auth_method != "jwt"
        || auth.principal_kind != "user"
        || auth.principal_id != USER
        || request.context.session.is_some()
        || !auth
            .scopes
            .iter()
            .any(|s| matches!(s.as_str(), "write" | "admin"))
    {
        return error(403);
    }
    let Some((session, offer)) = target(&request.path) else {
        return error(404);
    };
    let Some(ring) = &worker.issuer else {
        return error(503);
    };
    let binding = match authorize(&worker.root, session) {
        Ok(Ok(b)) if b.offer == offer => b,
        Err(_) => return error(503),
        _ => return error(404),
    };
    let now = jwt::now_secs() as i64;
    let payload = json!({"aud":AUD,"sub":USER,"scopes":["read"],"principal_scope":SCOPE,"iat":now,"exp":now+300,"binding":binding});
    let Ok(token) = ring.sign_token(&jwt::b64url(payload.to_string().as_bytes()), false) else {
        return error(503);
    };
    if worker.verified(cx).is_err() {
        return error(503);
    }
    if !matches!(authorize(&worker.root,session),Ok(Ok(current)) if current==binding) {
        return error(404);
    }
    HttpResponse::json(
        200,
        &json!({"session_id":session,"master_url":format!("{HLS}{session}/master.m3u8")}),
    )
    .header("cache-control", "no-store")
    .header(INTERNAL, &token)
}

// The production media Host only admits Set-Cookie on content-ticket.
// Consume the worker-only response field here; never relax that policy.
pub(in super::super) fn edge(root: &Path, router: Router) -> Router {
    if !root.join(tickets::AUTHORITY).is_dir() {
        return router;
    }
    let enabled = root.join(tickets::HLS_EXPERIMENT).is_file();
    let key = fs::read(root.join(tickets::PUBLIC))
        .unwrap()
        .try_into()
        .unwrap();
    router.layer(from_fn(
        move |mut req: Request<Body>, next: Next| async move {
            req.headers_mut().remove(INTERNAL);
            let target = if enabled && req.method() == "POST" {
                target(req.uri().path())
            } else {
                None
            };
            let mut response = next.run(req).await;
            if response.headers().get_all(INTERNAL).iter().count() > 1 {
                return axum::http::StatusCode::BAD_GATEWAY.into_response();
            }
            let Some(value) = response.headers_mut().remove(INTERNAL) else {
                return response;
            };
            let Some(cookie) = to_cookie(target, &response, value, &key) else {
                return axum::http::StatusCode::BAD_GATEWAY.into_response();
            };
            response.headers_mut().insert(header::SET_COOKIE, cookie);
            response
        },
    ))
}

fn to_cookie(
    target: Option<(&str, &str)>,
    response: &Response,
    value: HeaderValue,
    key: &[u8; 32],
) -> Option<HeaderValue> {
    let (session, offer) = target?;
    let token = value.to_str().ok()?;
    let binding = verify(token, key)?;
    if response.status() != 200
        || response.headers().contains_key(header::SET_COOKIE)
        || binding.session != session
        || binding.offer != offer
    {
        return None;
    }
    let mut cookie = HeaderValue::from_str(&format!(
        "{NAME}={token}; HttpOnly; Max-Age=300; Path={HLS}{session}/; SameSite=Strict; Secure"
    ))
    .ok()?;
    cookie.set_sensitive(true);
    Some(cookie)
}

mod tests;
