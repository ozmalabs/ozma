// SPDX-License-Identifier: AGPL-3.0-only
//! identity-services: copied unchanged (below this note) from `ozma-mesh-connect/src/out.rs`
//! (branch controller-migration/r-mesh-connect, commit 4929e3b60, sha256 of
//! that copy `71d83af8…`). Its own provenance follows.
//!
//! Copied verbatim from `ozma-nodes-proxy/src/out.rs` (branch
//! controller-migration/r-nodes-proxy, commit e5af47c06; sha256 of the original
//! `77cc3ec7…`). Keep the copies identical until they move into a shared
//! crate (README, *Shared Python fidelity code*); additions for mesh-connect live
//! in `pyextra.rs`.
//!
//! What a handler answers, and how FastAPI would have rendered it.

use bytes::Bytes;
use ozma_capability::HttpResponse;
use serde_json::{json, Value};

use crate::pyjson::{self, render_model, render_py, STARLETTE};

/// A handler's answer, by the FastAPI path that produced it in Python.
#[derive(Debug)]
pub enum Out {
    /// A return value serialized through the route's response model
    /// (pydantic: shortest floats, `NaN` as `null`). `dict_only` for routes
    /// annotated `-> dict[str, Any]`, whose non-object values fail (500).
    Model {
        value: Value,
        dict_only: bool,
        unencodable: bool,
    },
    /// `JSONResponse(status_code, content)`: `json.dumps`, non-finite refused.
    Json { status: u16, value: Value, unencodable: bool },
    /// `HTTPException(status, detail)`: `{"detail": detail}` via `JSONResponse`.
    Detail { status: u16, detail: Value, unencodable: bool },
    /// FastAPI `RequestValidationError`: 422 `{"detail": [errors]}`.
    Validation(Vec<Value>),
    /// `PlainTextResponse` / `Response` with a media type.
    Text { status: u16, content_type: String, body: Bytes },
    /// An uncaught exception: Starlette's 500 `Internal Server Error`.
    Internal,
    /// A finished response (edge forward).
    Raw(HttpResponse),
}

impl Out {
    pub fn detail(status: u16, detail: impl Into<String>) -> Self {
        Out::Detail {
            status,
            detail: Value::String(detail.into()),
            unencodable: false,
        }
    }

    pub fn detail_value(status: u16, detail: Value) -> Self {
        Out::Detail {
            status,
            detail,
            unencodable: false,
        }
    }

    pub fn model(value: Value) -> Self {
        Out::Model {
            value,
            dict_only: false,
            unencodable: false,
        }
    }
}

fn json_response(status: u16, text: String) -> HttpResponse {
    HttpResponse::new(status, Bytes::from(text)).header("content-type", "application/json")
}

/// Starlette's plain 500.
pub fn internal_error() -> HttpResponse {
    HttpResponse::new(500, Bytes::from_static(b"Internal Server Error")).header("content-type", "text/plain; charset=utf-8")
}

impl From<Out> for HttpResponse {
    fn from(out: Out) -> Self {
        match out {
            Out::Model {
                value,
                dict_only,
                unencodable,
            } => {
                if unencodable || (dict_only && !value.is_object()) {
                    return internal_error();
                }
                json_response(200, render_model(&value))
            }
            Out::Json {
                status,
                value,
                unencodable,
            } => match render_py(&value, STARLETTE) {
                Ok(t) if !unencodable => json_response(status, t),
                _ => internal_error(),
            },
            Out::Detail {
                status,
                detail,
                unencodable,
            } => match render_py(&json!({ "detail": detail }), STARLETTE) {
                Ok(t) if !unencodable => json_response(status, t),
                _ => internal_error(),
            },
            Out::Validation(errors) => match render_py(&json!({ "detail": errors }), STARLETTE) {
                Ok(t) => json_response(422, t),
                Err(_) => internal_error(),
            },
            Out::Text {
                status,
                content_type,
                body,
            } => HttpResponse::new(status, body).header("content-type", &content_type),
            Out::Internal => internal_error(),
            Out::Raw(r) => r,
        }
    }
}

/// FastAPI/pydantic validation error objects.
pub mod errors {
    use super::*;

    pub fn int_parsing(src: &str, name: &str, input: &str) -> Value {
        json!({"type": "int_parsing", "loc": [src, name],
               "msg": "Input should be a valid integer, unable to parse string as an integer", "input": input})
    }

    pub fn bool_parsing(src: &str, name: &str, input: &str) -> Value {
        json!({"type": "bool_parsing", "loc": [src, name],
               "msg": "Input should be a valid boolean, unable to interpret input", "input": input})
    }

    pub fn missing(loc: Value, input: Value) -> Value {
        json!({"type": "missing", "loc": loc, "msg": "Field required", "input": input})
    }

    pub fn dict_type(input: Value) -> Value {
        json!({"type": "dict_type", "loc": ["body"], "msg": "Input should be a valid dictionary", "input": input})
    }

    pub fn json_invalid(e: &pyjson::DecodeError) -> Value {
        json!({"type": "json_invalid", "loc": ["body", e.pos], "msg": "JSON decode error",
               "input": {}, "ctx": {"error": e.msg}})
    }
}
