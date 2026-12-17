// SPDX-License-Identifier: AGPL-3.0-only
//! CORS at the edge (A4.4, `controller-capability.md` "CORS"), from
//! core-local policy.
//!
//! The default policy is the legacy controller's `CORSMiddleware`
//! configuration (`controller/api.py`, `build_app`): every origin
//! (`allow_origins=["*"]`), every requested header (`allow_headers=["*"]`),
//! no credentials, no exposed headers, preflight `max_age` 600 (Starlette's
//! default). Methods are not policy: A4.4 answers a preflight with the
//! methods the matching routes serve.
//!
//! What the edge does, for the routes it applies CORS to:
//!
//! * a preflight (`OPTIONS` with `Origin` and
//!   `access-control-request-method`) is answered here and never forwarded:
//!   403 without CORS headers for an origin the policy does not allow or a
//!   method no matching route serves, otherwise 204 with the methods (the
//!   caller answers 404 when no route matches);
//! * on every other response it removes the capability's
//!   `access-control-*` headers and, for an allowed `Origin`, adds
//!   `access-control-allow-origin`, `vary: origin` and, if the policy allows
//!   credentials, `access-control-allow-credentials`.

use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use ozma_capability::manifest::Method;
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CorsPolicy {
    /// Allowed origins; `*` allows every origin.
    #[serde(default = "all")]
    pub allow_origins: Vec<String>,
    /// Request headers a preflight may ask for; `*` echoes what it asks.
    #[serde(default = "all")]
    pub allow_headers: Vec<String>,
    #[serde(default)]
    pub allow_credentials: bool,
    #[serde(default)]
    pub expose_headers: Vec<String>,
    #[serde(default = "default_max_age")]
    pub max_age: u64,
}

fn all() -> Vec<String> {
    vec!["*".into()]
}

fn default_max_age() -> u64 {
    600
}

impl Default for CorsPolicy {
    fn default() -> Self {
        Self {
            allow_origins: all(),
            allow_headers: all(),
            allow_credentials: false,
            expose_headers: Vec::new(),
            max_age: default_max_age(),
        }
    }
}

/// Whether a request is a CORS preflight.
pub fn is_preflight(method: &axum::http::Method, headers: &HeaderMap) -> bool {
    method == axum::http::Method::OPTIONS
        && headers.contains_key(axum::http::header::ORIGIN)
        && headers.contains_key(axum::http::header::ACCESS_CONTROL_REQUEST_METHOD)
}

impl CorsPolicy {
    fn allow_all(&self) -> bool {
        self.allow_origins.iter().any(|o| o == "*")
    }

    fn allows(&self, origin: &str) -> bool {
        self.allow_all() || self.allow_origins.iter().any(|o| o == origin)
    }

    fn origin_value(&self, origin: &str) -> Option<HeaderValue> {
        if self.allow_all() && !self.allow_credentials {
            Some(HeaderValue::from_static("*"))
        } else {
            HeaderValue::from_str(origin).ok()
        }
    }

    /// The preflight answer for a path whose matching routes serve `methods`.
    pub fn preflight(&self, request: &HeaderMap, methods: &[Method]) -> Response {
        let origin = request
            .get(axum::http::header::ORIGIN)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let wanted = request
            .get(axum::http::header::ACCESS_CONTROL_REQUEST_METHOD)
            .and_then(|v| v.to_str().ok())
            .and_then(Method::parse);
        let forbidden = || StatusCode::FORBIDDEN.into_response();
        if !self.allows(origin) {
            return forbidden();
        }
        if !wanted.is_some_and(|m| methods.contains(&m)) {
            return forbidden();
        }
        let requested_headers = request
            .get(axum::http::header::ACCESS_CONTROL_REQUEST_HEADERS)
            .and_then(|v| v.to_str().ok());
        let mut out = StatusCode::NO_CONTENT.into_response();
        let h = out.headers_mut();
        if let Some(v) = self.origin_value(origin) {
            h.insert(axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN, v);
        }
        let list: Vec<&str> = methods.iter().map(|m| m.as_str()).collect();
        if let Ok(v) = HeaderValue::from_str(&list.join(", ")) {
            h.insert(axum::http::header::ACCESS_CONTROL_ALLOW_METHODS, v);
        }
        h.insert(axum::http::header::ACCESS_CONTROL_MAX_AGE, HeaderValue::from(self.max_age));
        if let Some(asked) = requested_headers {
            let ok = self.allow_headers.iter().any(|a| a == "*")
                || asked.split(',').map(str::trim).filter(|s| !s.is_empty()).all(|a| {
                    self.allow_headers.iter().any(|x| x.eq_ignore_ascii_case(a))
                        || ["accept", "accept-language", "content-language", "content-type"].contains(&a.to_ascii_lowercase().as_str())
                });
            if !ok {
                return forbidden();
            }
            // Header names are case-insensitive; answered lowercase (A4.4).
            if let Ok(v) = HeaderValue::from_str(&asked.to_ascii_lowercase()) {
                h.insert(axum::http::header::ACCESS_CONTROL_ALLOW_HEADERS, v);
            }
        }
        if self.allow_credentials {
            h.insert(axum::http::header::ACCESS_CONTROL_ALLOW_CREDENTIALS, HeaderValue::from_static("true"));
        }
        h.append(axum::http::header::VARY, HeaderValue::from_static("origin"));
        out
    }

    /// Apply the policy to a non-preflight response.
    pub fn apply(&self, request: &HeaderMap, response: &mut Response) {
        let h = response.headers_mut();
        let capability: Vec<HeaderName> = h
            .keys()
            .filter(|n| n.as_str().starts_with("access-control-"))
            .cloned()
            .collect();
        for n in capability {
            h.remove(n);
        }
        let Some(origin) = request.get(axum::http::header::ORIGIN).and_then(|v| v.to_str().ok()) else {
            return;
        };
        if !self.allows(origin) {
            return;
        }
        if let Some(v) = self.origin_value(origin) {
            h.insert(axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN, v);
        }
        h.append(axum::http::header::VARY, HeaderValue::from_static("origin"));
        if self.allow_credentials {
            h.insert(axum::http::header::ACCESS_CONTROL_ALLOW_CREDENTIALS, HeaderValue::from_static("true"));
        }
        if !self.expose_headers.is_empty() {
            if let Ok(v) = HeaderValue::from_str(&self.expose_headers.join(", ")) {
                h.insert(axum::http::header::ACCESS_CONTROL_EXPOSE_HEADERS, v);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (n, v) in pairs {
            h.insert(*n, HeaderValue::from_static(v));
        }
        h
    }

    #[test]
    fn preflight_rules() {
        let p = CorsPolicy::default();
        let methods = [Method::Get, Method::Head, Method::Put];
        let r = p.preflight(
            &headers(&[("origin", "http://o"), ("access-control-request-method", "PUT"), ("access-control-request-headers", "X-A")]),
            &methods,
        );
        assert_eq!(r.status(), 204);
        assert_eq!(r.headers()["access-control-allow-origin"], "*");
        assert_eq!(r.headers()["access-control-allow-methods"], "GET, HEAD, PUT");
        assert_eq!(r.headers()["access-control-allow-headers"], "x-a");
        assert_eq!(r.headers()["access-control-max-age"], "600");
        let r = p.preflight(&headers(&[("origin", "http://o"), ("access-control-request-method", "POST")]), &methods);
        assert_eq!((r.status().as_u16(), r.headers().len()), (403, 0));
        let strict = CorsPolicy {
            allow_origins: vec!["https://a.example".into()],
            allow_headers: vec![],
            allow_credentials: true,
            ..Default::default()
        };
        let r = strict.preflight(&headers(&[("origin", "http://o"), ("access-control-request-method", "GET")]), &methods);
        assert_eq!(r.status(), 403);
        let r = strict.preflight(&headers(&[("origin", "https://a.example"), ("access-control-request-method", "GET")]), &methods);
        assert_eq!(r.headers()["access-control-allow-origin"], "https://a.example");
        assert_eq!(r.headers()["access-control-allow-credentials"], "true");
        let r = strict.preflight(
            &headers(&[("origin", "https://a.example"), ("access-control-request-method", "GET"), ("access-control-request-headers", "x-b")]),
            &methods,
        );
        assert_eq!(r.status(), 403);
    }

    #[test]
    fn simple_responses() {
        let p = CorsPolicy::default();
        let mut r = (StatusCode::OK, [("access-control-allow-origin", "https://evil")], "x").into_response();
        p.apply(&HeaderMap::new(), &mut r);
        assert!(r.headers().get("access-control-allow-origin").is_none(), "capability CORS headers removed");
        let mut r = StatusCode::NOT_FOUND.into_response();
        p.apply(&headers(&[("origin", "http://o")]), &mut r);
        assert_eq!(r.headers()["access-control-allow-origin"], "*");
        assert_eq!(r.headers()["vary"], "origin");
    }
}
