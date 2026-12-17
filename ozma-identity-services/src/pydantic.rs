// SPDX-License-Identifier: AGPL-3.0-only
//! identity-services: copied from `ozma-mesh-connect/src/pydantic.rs`
//! (branch controller-migration/r-mesh-connect, commit 4929e3b60, sha256 of
//! that file `9ba8ecc7…`) with the mesh-connect models replaced by
//! `VaultOidcRequest`. Its own description follows.
//!
//! The pydantic request models of the routes (originally mesh-connect's `api.py`
//! `MeshCaEnrollRequest`, `MeshRevokeRequest`, `MeshUnrevokeRequest`,
//! `MeshCaRotateRequest`, `MeshCaOverlapRequest`,
//! `MeshEnrollmentTokenRequest`, `WGPeerRequest`) as FastAPI validates a
//! required model body: field errors in declaration order, then
//! `extra="forbid"` errors; `strict=True` models take only JSON strings and
//! integers.

use serde_json::{json, Map, Value};

use crate::out::{errors, Out};
use crate::pyjson::is_int;
use crate::request::{read_fastapi_body, RawBody, Req};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Str,
    Int,
}

/// One field: name, kind, default (`None` = required).
pub struct Field {
    pub name: &'static str,
    pub kind: Kind,
    pub default: Option<Value>,
}

pub const fn field(name: &'static str, kind: Kind) -> Field {
    Field { name, kind, default: None }
}

pub fn with_default(name: &'static str, kind: Kind, default: Value) -> Field {
    Field { name, kind, default: Some(default) }
}

pub struct Model {
    pub fields: Vec<Field>,
    pub strict: bool,
    pub forbid_extra: bool,
}

fn err(kind: &str, loc: &str, msg: &str, input: &Value) -> Value {
    json!({"type": kind, "loc": ["body", loc], "msg": msg, "input": input})
}

impl Model {
    /// Validate `v` into the field values (defaults filled in).
    pub fn validate(&self, v: Value) -> Result<Map<String, Value>, Vec<Value>> {
        let Value::Object(input) = v else {
            return Err(vec![json!({"type": "model_attributes_type", "loc": ["body"],
                                   "msg": "Input should be a valid dictionary or object to extract fields from", "input": v})]);
        };
        let mut out = Map::new();
        let mut errs = Vec::new();
        for f in &self.fields {
            let Some(x) = input.get(f.name) else {
                match &f.default {
                    Some(d) => {
                        out.insert(f.name.into(), d.clone());
                    }
                    None => errs.push(json!({"type": "missing", "loc": ["body", f.name], "msg": "Field required", "input": Value::Object(input.clone())})),
                }
                continue;
            };
            match (f.kind, x) {
                (Kind::Str, Value::String(_)) => {
                    out.insert(f.name.into(), x.clone());
                }
                (Kind::Str, _) => errs.push(err("string_type", f.name, "Input should be a valid string", x)),
                (Kind::Int, Value::Number(n)) if is_int(n) => {
                    out.insert(f.name.into(), x.clone());
                }
                (Kind::Int, _) if self.strict => errs.push(err("int_type", f.name, "Input should be a valid integer", x)),
                (Kind::Int, Value::Number(n)) => {
                    let fl: f64 = n.to_string().parse().unwrap_or(f64::NAN);
                    if fl.is_finite() && fl.fract() == 0.0 {
                        out.insert(f.name.into(), json!(fl as i64));
                    } else {
                        errs.push(err("int_from_float", f.name, "Input should be a valid integer, got a number with a fractional part", x));
                    }
                }
                (Kind::Int, Value::Bool(b)) => {
                    out.insert(f.name.into(), json!(i64::from(*b)));
                }
                (Kind::Int, Value::String(s)) => match crate::pyhttp::pydantic_int(s) {
                    Some(i) => {
                        out.insert(f.name.into(), serde_json::from_str(&i.text()).unwrap_or(Value::Null));
                    }
                    None => errs.push(err("int_parsing", f.name, "Input should be a valid integer, unable to parse string as an integer", x)),
                },
                (Kind::Int, _) => errs.push(err("int_type", f.name, "Input should be a valid integer", x)),
            }
        }
        if self.forbid_extra {
            for (k, x) in &input {
                if !self.fields.iter().any(|f| f.name == k) {
                    errs.push(err("extra_forbidden", k, "Extra inputs are not permitted", x));
                }
            }
        }
        if errs.is_empty() {
            Ok(out)
        } else {
            Err(errs)
        }
    }

    /// Read and validate a required model body.
    pub async fn read(&self, req: &mut Req) -> Result<Map<String, Value>, Out> {
        let raw = read_fastapi_body(req).await?;
        let v = match raw {
            RawBody::None => return Err(Out::Validation(vec![errors::missing(json!(["body"]), Value::Null)])),
            RawBody::Json(v) => v,
            RawBody::Bytes(s) => Value::String(s),
        };
        self.validate(v).map_err(Out::Validation)
    }
}

/// `m[k]` as a str (validated models only hold strings there).
pub fn s<'a>(m: &'a Map<String, Value>, k: &str) -> &'a str {
    m.get(k).and_then(Value::as_str).unwrap_or("")
}

/// `m[k]` as an integer.
pub fn i(m: &Map<String, Value>, k: &str) -> Option<i64> {
    m.get(k).and_then(Value::as_i64)
}

/// `api.py` `VaultOidcRequest`: three required strings, lax, extra allowed.
pub fn vault_oidc() -> Model {
    Model { fields: vec![field("client_id", Kind::Str), field("client_secret", Kind::Str), field("issuer_url", Kind::Str)], strict: false, forbid_extra: false }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_in_pydantic_order() {
        let e = vault_oidc().validate(json!({"client_id": 1, "extra": true})).unwrap_err();
        assert_eq!(e[0]["type"], "string_type");
        assert_eq!(e[1]["type"], "missing");
        assert_eq!(e.len(), 3);
        assert_eq!(vault_oidc().validate(json!([1])).unwrap_err()[0]["type"], "model_attributes_type");
    }
}
