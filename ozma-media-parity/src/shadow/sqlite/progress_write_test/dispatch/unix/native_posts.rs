// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Legacy receiver commands on a disposable device, never a real Kodi client.
use super::*;
use crate::shadow::{authorize_delivery_offer, sqlite::authorization, ShadowViewerBinding};
use rusqlite::{Error::InvalidQuery, Result};
mod device;
mod tests;

const USER: &str = "fixture-user-1";
const OWNER: &str = "viewer:fixture-user-1";
const ORIGIN: &str = "http://127.0.0.1:5055";
const STATE: &str = "private/posts/device.json";
const LOG: &str = "private/posts/log";
const SIGNER: &str = "private/posts/receiver-key";
const RECEIVER_PUBLIC: &str = "private/posts/receiver-public";

fn detail(status: u16, msg: &str) -> HttpResponse {
    HttpResponse::json(status, &json!({"detail":msg}))
}
fn bad(msg: &str) -> HttpResponse {
    detail(422, msg)
}
fn missing() -> HttpResponse {
    detail(404, "Ready media offer is unavailable")
}

pub(super) async fn handle(worker: &Writer, request: HttpRequest, cx: &Cx) -> HttpResponse {
    let auth = authenticated(&request);
    assert!(request.header("cookie").is_none());
    if auth.auth_method != "jwt"
        || auth.principal_kind != "user"
        || auth.principal_id != USER
        || request.context.session.is_some()
        || !auth.scopes.iter().any(|s| s == "write" || s == "admin")
    {
        return detail(403, "Media router is not bound to this authenticated user");
    }
    let Ok(bytes) = request.body.bytes().await else {
        return bad("Invalid body");
    };
    let Some(body) = std::str::from_utf8(&bytes)
        .ok()
        .and_then(|s| crate::wire::strict_parse(s).ok())
        .filter(Value::is_object)
    else {
        return bad("Invalid body");
    };
    let run = || {
        watches::fence(worker, cx)?;
        let raw = fs::read_to_string(worker.root.join(STATE)).map_err(|_| InvalidQuery)?;
        let mut state = crate::wire::strict_parse(&raw).map_err(|_| InvalidQuery)?;
        let result = dispatch(worker, cx, &request.route, &request.path, &body, &mut state)?;
        watches::fence(worker, cx)?;
        if worker.root.join("lose-response").exists() && state["changed"] == true {
            std::process::exit(LOST);
        }
        Ok::<_, rusqlite::Error>(result)
    };
    run().unwrap_or_else(|_| detail(503, "Media offer authorization is unavailable"))
}

fn validate(route: &str, b: &Value) -> Option<HttpResponse> {
    let (fields, label): (&[&str], _) = match route {
        CONTROL => (
            &["action", "target", "position_seconds", "offer_id"],
            "media control",
        ),
        PLAY => (&["query", "kind", "target", "mode"], "media play"),
        _ => (&["target"], "granted media play"),
    };
    if b.as_object()?.keys().any(|k| !fields.contains(&k.as_str())) {
        return Some(bad(&format!("Unsupported {label} fields")));
    }
    if route == PLAY {
        if !b["query"]
            .as_str()
            .is_some_and(|s| (1..=200).contains(&s.trim().chars().count()))
        {
            return Some(bad("query must contain 1 to 200 characters"));
        }
        if b.get("kind")
            .is_some_and(|k| !matches!(k.as_str(), Some("auto" | "movie" | "series" | "episode")))
        {
            return Some(bad("kind must be auto, movie, series, or episode"));
        }
    }
    if route == CONTROL
        && !matches!(
            b["action"].as_str(),
            Some("pause" | "resume" | "stop" | "seek")
        )
    {
        return Some(bad("action must be pause, resume, seek, or stop"));
    }
    if !b["target"].is_null()
        && !b["target"]
            .as_str()
            .is_some_and(|s| s.chars().count() <= 128)
    {
        return Some(bad("target must be at most 128 characters"));
    }
    if route == PLAY
        && b.get("mode")
            .is_some_and(|m| !matches!(m.as_str(), Some("play" | "next")))
    {
        return Some(bad("mode must be play or next"));
    }
    if b["action"] == "seek" {
        if b["position_seconds"].as_u64().is_none() {
            return Some(bad(
                "seek requires a non-negative whole-number position_seconds",
            ));
        }
    } else if b.get("position_seconds").is_some() {
        return Some(bad("position_seconds is only valid for seek"));
    }
    if !b["offer_id"].is_null()
        && !b["offer_id"]
            .as_str()
            .is_some_and(|s| (1..=256).contains(&s.chars().count()))
    {
        return Some(bad(
            "offer_id must be a non-empty string of at most 256 characters",
        ));
    }
    None
}

#[derive(PartialEq)]
struct Binding {
    offer: String,
    grant: String,
    revision: String,
}
fn binding(worker: &Writer, id: &str) -> Result<Option<Binding>> {
    worker
        .progress
        .get()
        .ok_or(InvalidQuery)?
        .read_progress(|tx| {
            let viewer = ShadowViewerBinding {
                principal_scope: OWNER.into(),
                principal_user_id: USER.into(),
            };
            let live = authorization::load(tx, &viewer)?;
            let at = live
                .delivery_offers
                .iter()
                .find(|o| o.offer_id == "offer:fixture:fx-a")
                .ok_or(InvalidQuery)?
                .observed_at_ms;
            Ok(
                authorize_delivery_offer(&live, OWNER, id, at).map(|(o, g)| Binding {
                    offer: id.into(),
                    grant: g.grant_id.clone(),
                    revision: o.source_revision.clone(),
                }),
            )
        })
}

fn dispatch(
    worker: &Writer,
    cx: &Cx,
    route: &str,
    path: &str,
    b: &Value,
    state: &mut Value,
) -> Result<HttpResponse> {
    if state["absent"] == true {
        return Ok(detail(503, "Media router is not configured"));
    }
    if state["disabled"] == true {
        return Ok(detail(503, "Media providers are not configured"));
    }
    if state["managed"] == true {
        return Ok(detail(409, "Use the configured receiver playback session"));
    }
    if let Some(error) = validate(route, b) {
        return Ok(error);
    }
    let id = if route == OFFER_PLAY {
        Some(crate::shadow::percent_decode_query_component(
            path.rsplit('/').nth(1).ok_or(InvalidQuery)?,
        ))
    } else {
        b["offer_id"].as_str().map(str::to_owned)
    };
    let bound = if let Some(id) = id {
        if state["no_catalog"] == true {
            return Ok(detail(
                503,
                if route == CONTROL {
                    "Granted media controls are not configured"
                } else {
                    "Granted media playback is not configured"
                },
            ));
        }
        if state["foreign"] == true {
            return Ok(detail(
                403,
                if route == CONTROL {
                    "Media controls are not bound to this authenticated user"
                } else {
                    "Media playback is not bound to this authenticated user"
                },
            ));
        }
        let Some(current) = binding(worker, &id)? else {
            return Ok(missing());
        };
        if route == OFFER_PLAY && state["inactive"] == true {
            return Ok(missing());
        }
        if state["origin"] != ORIGIN {
            return Ok(detail(
                503,
                "Receiver-reachable media origin is not configured",
            ));
        }
        Some(current)
    } else {
        None
    };
    device::run(worker, cx, state, route, b, bound.as_ref())
}
