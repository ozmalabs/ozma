// SPDX-License-Identifier: AGPL-3.0-only
//! The provided method `idp.validate_session` (`IdentityProvider.validate_session`).
//!
//! The edge's `auth.browser_session` extension point (K-core.2) calls it with
//! `{session_id}` = the `ozma_session` cookie value and expects
//! `{valid, user_id}`:
//!
//! * a live session: `{valid: true, user_id: <local user ID>}`; the edge
//!   qualifies the ID with the local mesh, takes the scopes from the core's
//!   own user record (`users.get`) and forwards `session` = the cookie value
//!   and `auth_method: browser_session`;
//! * unknown, revoked or expired: `{valid: false, user_id: null}`; an
//!   expired session is deleted as a side effect, as legacy;
//! * the IdP disabled: no session can exist, so always invalid.
//!
//! Callers: the core (the extension point, caller `core`) and
//! network-services (the host hand-off with `require_session`); every
//! other caller is `denied`, so a capability that obtained a cookie value
//! cannot turn it into a user ID. Arguments follow the contract schema
//! (`session_id` a string of 1 to 256 characters, nothing else), else
//! `invalid_request`.

use ozma_capability::fault::Fault;
use ozma_capability::{Cx, HandlerError, RpcRequest};
use serde_json::{json, Map, Value};

use crate::IdentityServices;

pub const VALIDATE_SESSION: &str = "idp.validate_session";
pub const CALLERS: [&str; 2] = ["core", "network-services"];

pub async fn dispatch(svc: &IdentityServices, _cx: &Cx, req: RpcRequest) -> Result<Value, HandlerError> {
    call(svc, &req.context.caller.capability, &req.method, &req.args)
}

/// One call by `caller`.
pub fn call(svc: &IdentityServices, caller: &str, method: &str, args: &Map<String, Value>) -> Result<Value, HandlerError> {
    match method {
        VALIDATE_SESSION => {
            if !CALLERS.contains(&caller) {
                return Err(HandlerError::fault(Fault::Denied, "idp.validate_session is for the core and network-services"));
            }
            if args.keys().any(|k| k != "session_id") {
                return Err(HandlerError::fault(Fault::InvalidRequest, "unknown argument"));
            }
            let sid = args
                .get("session_id")
                .and_then(Value::as_str)
                .filter(|s| (1..=256).contains(&s.chars().count()))
                .ok_or_else(|| HandlerError::fault(Fault::InvalidRequest, "session_id must be a string of 1 to 256 characters"))?;
            let user = if svc.idp().enabled { svc.shared.sessions.validate(sid) } else { None };
            Ok(json!({"valid": user.is_some(), "user_id": user}))
        }
        _ => Err(HandlerError::fault(Fault::Unsupported, format!("unknown method {method}"))),
    }
}
