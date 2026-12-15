// SPDX-License-Identifier: AGPL-3.0-only
//! identity-services: copied unchanged (below this note) from `ozma-mesh-connect/src/request.rs`
//! (branch controller-migration/r-mesh-connect, commit 4929e3b60, sha256 of
//! that copy `f97cec61…`). Its own provenance follows.
//!
//! Copied verbatim from `ozma-nodes-proxy/src/request.rs` (branch
//! controller-migration/r-nodes-proxy, commit e5af47c06; sha256 of the original
//! `ec52a4ff…`). Keep the copies identical until they move into a shared
//! crate (README, *Shared Python fidelity code*); additions for mesh-connect live
//! in `pyextra.rs`.
//!
//! A forwarded request with the accessors the legacy handlers used: decoded
//! path segments, Starlette query parameters, size-bounded body reads and
//! FastAPI's parameter and body validation (422s).

use ozma_capability::capability::Body;
use ozma_capability::HttpRequest;
use serde_json::Value;

use crate::out::{errors, Out};
use crate::pyhttp::{self, pydantic_bool, pydantic_int, PyInt, Query};
use crate::pyjson::{self, ClientJsonError};

/// The parts of an [`HttpRequest`] the handlers need.
pub struct Req {
    pub route: String,
    pub method: &'static str,
    /// Raw path segments after the leading `/`.
    pub segments: Vec<String>,
    pub raw_query: String,
    pub query: Query,
    pub headers: Vec<(String, String)>,
    body: Option<Body>,
}

/// How a body read ended early.
#[derive(Debug)]
pub enum ReadError {
    TooLarge,
    Aborted,
}

impl Req {
    pub fn new(r: HttpRequest) -> Self {
        let method = match r.method {
            ozma_capability::manifest::Method::Get => "GET",
            ozma_capability::manifest::Method::Post => "POST",
            ozma_capability::manifest::Method::Put => "PUT",
            ozma_capability::manifest::Method::Delete => "DELETE",
            ozma_capability::manifest::Method::Patch => "PATCH",
            ozma_capability::manifest::Method::Head => "HEAD",
            ozma_capability::manifest::Method::Options => "OPTIONS",
        };
        let path = r.path.split('?').next().unwrap_or("");
        Self {
            route: r.route,
            method,
            segments: path.trim_start_matches('/').split('/').map(str::to_string).collect(),
            query: Query::parse(&r.query),
            raw_query: r.query,
            headers: r.headers,
            body: Some(r.body),
        }
    }

    /// Percent-decoded segment `i` (0 = `api`).
    pub fn segment(&self, i: usize) -> String {
        self.segments.get(i).map(|s| pyhttp::unquote(s)).unwrap_or_default()
    }

    /// `{node_id}` of `/api/v1/nodes/{node_id}/...`.
    pub fn node_id(&self) -> String {
        self.segment(3)
    }

    /// The decoded `{name:path}` tail from segment `from`.
    pub fn tail(&self, from: usize) -> String {
        pyhttp::unquote(&self.segments.get(from..).map(|s| s.join("/")).unwrap_or_default())
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    /// The whole body (Starlette `request.body()`).
    pub async fn body(&mut self) -> Result<Vec<u8>, ReadError> {
        self.body_limited(usize::MAX).await
    }

    /// The body, failing once more than `limit` bytes arrived
    /// (`async for chunk in request.stream()` with a running total).
    pub async fn body_limited(&mut self, limit: usize) -> Result<Vec<u8>, ReadError> {
        match self.body.take() {
            None | Some(Body::Empty) => Ok(Vec::new()),
            Some(Body::Inline(b)) if b.len() > limit => Err(ReadError::TooLarge),
            Some(Body::Inline(b)) => Ok(b.to_vec()),
            Some(Body::Stream(mut s)) => {
                let mut out = Vec::new();
                loop {
                    match s.next().await {
                        Ok(Some(chunk)) => {
                            if out.len() + chunk.len() > limit {
                                return Err(ReadError::TooLarge);
                            }
                            out.extend_from_slice(&chunk);
                        }
                        Ok(None) => return Ok(out),
                        Err(ozma_capability::BodyError::TooLarge) => return Err(ReadError::TooLarge),
                        Err(ozma_capability::BodyError::Aborted) => return Err(ReadError::Aborted),
                    }
                }
            }
        }
    }

    /// The legacy bounded reader: `Content-Length` checked with Python
    /// `int()` first (400 when invalid, 413 when over), then the stream.
    pub async fn read_bounded(&mut self, limit: usize, too_large: &str, bad_length: Option<&str>) -> Result<Vec<u8>, Out> {
        if let Some(bad) = bad_length {
            if let Some(h) = self.header("content-length") {
                match pyhttp::py_int(h) {
                    None => return Err(Out::detail(400, bad)),
                    Some(n) if n.compare(&PyInt::from_i64(limit as i64)).is_gt() => return Err(Out::detail(413, too_large)),
                    Some(_) => {}
                }
            }
        }
        match self.body_limited(limit).await {
            Ok(b) => Ok(b),
            Err(ReadError::TooLarge) => Err(Out::detail(413, too_large)),
            Err(ReadError::Aborted) => Err(Out::Internal),
        }
    }

    /// Starlette `await request.json()`: `None` where it raised.
    pub async fn json(&mut self) -> Option<Value> {
        let raw = self.body().await.ok()?;
        pyjson::loads_client(&raw).ok()
    }
}

/// FastAPI's request-parameter validation, collected in its order (path,
/// query, body) into one 422.
#[derive(Default)]
pub struct Validator {
    pub errors: Vec<Value>,
}

impl Validator {
    pub fn int(&mut self, src: &str, name: &str, raw: Option<&str>) -> Option<PyInt> {
        let raw = raw?;
        let v = pydantic_int(raw);
        if v.is_none() {
            self.errors.push(errors::int_parsing(src, name, raw));
        }
        v
    }

    pub fn bool(&mut self, name: &str, raw: Option<&str>) -> Option<bool> {
        let raw = raw?;
        let v = pydantic_bool(raw);
        if v.is_none() {
            self.errors.push(errors::bool_parsing("query", name, raw));
        }
        v
    }

    pub fn required_str(&mut self, name: &str, raw: Option<&str>) -> Option<String> {
        match raw {
            Some(r) => Some(r.to_string()),
            None => {
                self.errors.push(errors::missing(serde_json::json!(["query", name]), Value::Null));
                None
            }
        }
    }

    pub fn finish(self) -> Result<(), Out> {
        if self.errors.is_empty() {
            Ok(())
        } else {
            Err(Out::Validation(self.errors))
        }
    }
}

/// A FastAPI body parameter annotated `dict`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DictBody {
    /// `body: dict`
    Required,
    /// `body: dict | None = None`
    Optional,
    /// `body: dict = {}`
    EmptyDefault,
}

/// The body as FastAPI reads it before validation.
pub enum RawBody {
    /// No body, or JSON `null`.
    None,
    Json(Value),
    /// Not a JSON content type: the bytes, validated as a `str` input.
    Bytes(String),
}

/// Read a FastAPI body: JSON decode errors answer at once (FastAPI raises
/// before validating parameters).
pub async fn read_fastapi_body(req: &mut Req) -> Result<RawBody, Out> {
    let raw = req.body().await.map_err(|_| Out::Internal)?;
    if raw.is_empty() {
        return Ok(RawBody::None);
    }
    if !pyhttp::is_json_content_type(req.header("content-type")) {
        return Ok(RawBody::Bytes(String::from_utf8_lossy(&raw).into_owned()));
    }
    match pyjson::loads_client(&raw) {
        Ok(Value::Null) => Ok(RawBody::None),
        Ok(v) => Ok(RawBody::Json(v)),
        Err(ClientJsonError::Syntax(e)) => Err(Out::Validation(vec![errors::json_invalid(&e)])),
        Err(_) => Err(Out::detail(400, "There was an error parsing the body")),
    }
}

/// Validate a `dict` body parameter; the value is `None` only for
/// [`DictBody::Optional`] without a body.
pub fn dict_body(v: &mut Validator, raw: RawBody, kind: DictBody) -> Option<Value> {
    match raw {
        RawBody::None => match kind {
            DictBody::Required => {
                v.errors.push(errors::missing(serde_json::json!(["body"]), Value::Null));
                None
            }
            DictBody::Optional => None,
            DictBody::EmptyDefault => Some(Value::Object(Default::default())),
        },
        RawBody::Json(Value::Object(m)) => Some(Value::Object(m)),
        RawBody::Json(other) => {
            v.errors.push(errors::dict_type(other));
            None
        }
        RawBody::Bytes(s) => {
            v.errors.push(errors::dict_type(Value::String(s)));
            None
        }
    }
}
