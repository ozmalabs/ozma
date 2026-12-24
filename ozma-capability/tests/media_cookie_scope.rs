// SPDX-License-Identifier: AGPL-3.0-only
//! Exercise the response filter through signed admission and Host::http.
mod common;

use async_trait::async_trait;
use bytes::Bytes;
use ozma_capability::capability::{Capability, Cx, HandlerError, HttpRequest, HttpResponse};
use ozma_capability::context::{AuthMethod, Principal, PrincipalId, PrincipalKind};
use ozma_capability::host::{
    edge_response_headers_at, edge_response_headers_for_request_at, Authenticated, CallBody, Host,
    HostConfig, HttpCall, HttpOutcome, NoCoreService,
};
use ozma_capability::manifest::Method;
use ozma_capability::scopes::Scope;
use ozma_capability::set::RoutePolicy;
use serde_json::json;
use std::sync::Arc;

const TICKET: &str = "media.offers.offer_id.content-ticket.read";
const CONTENT: &str = "media.offers.offer_id.content.read";
const PATH: &str = "/api/v1/media/offers/film%3A42%20%2B%20caf%C3%A9/content";

struct Worker;

#[async_trait]
impl Capability for Worker {
    async fn http(&self, req: HttpRequest, _: Cx) -> Result<HttpResponse, HandlerError> {
        let mut response = HttpResponse::new(200, Bytes::new()).header("cache-control", "no-store");
        for (_, value) in req.headers.iter().filter(|(n, _)| n == "x-fixture") {
            response = response.header("set-cookie", value);
        }
        Ok(response)
    }
}

fn policy() -> RoutePolicy {
    // Intentionally over-grant the other route and name to test containment.
    RoutePolicy::from_value(&json!({
        "set_cookie": {"media": [TICKET, CONTENT]},
        "set_cookie_names": {"media": ["ozma_media_content", "other"]},
        "set_cookie_insecure": {"media": [TICKET]}
    }))
    .unwrap()
}

async fn host(plain_http: bool, policy: RoutePolicy) -> Host {
    let mut config = HostConfig::new(common::core());
    config.route_policy = policy;
    config.plain_http = plain_http;
    let host = common::host_with(config, Arc::new(NoCoreService));
    let mut manifest = common::minimal("media");
    manifest["routes"] = json!([
        {"id":TICKET,"path":"/api/v1/media/offers/{offer_id}/content-ticket","methods":["POST"],"scope":"read","kind":"http"},
        {"id":CONTENT,"path":"/api/v1/media/offers/{offer_id}/content","methods":["GET"],"scope":"read","kind":"http"}
    ]);
    let ticket = host.admit(&common::signed(manifest)).unwrap();
    host.attach_in_process(&ticket, Arc::new(Worker));
    host.activate(&ticket).await.unwrap();
    host
}

async fn dispatch(host: &Host, method: Method, path: &str, cookies: &[&str]) -> Vec<String> {
    let outcome = host
        .http(HttpCall {
            method,
            path: path.into(),
            query: String::new(),
            headers: cookies
                .iter()
                .map(|v| ("x-fixture".into(), v.to_string()))
                .collect(),
            body: CallBody::Empty,
            content_length: None,
            auth: Some(Authenticated {
                principal: Principal {
                    kind: PrincipalKind::User,
                    id: PrincipalId::new("alice").unwrap(),
                },
                scopes: vec![Scope::Read],
                session: None,
                auth_method: Some(AuthMethod::Jwt),
            }),
            request_id: None,
            upgrade: false,
            client_cert: None,
        })
        .await;
    let HttpOutcome::Response {
        status: 200,
        headers,
        ..
    } = outcome
    else {
        panic!("dispatch failed: {path}")
    };
    assert!(headers.contains(&("cache-control".into(), "no-store".into())));
    headers
        .into_iter()
        .filter_map(|(name, value)| name.eq_ignore_ascii_case("set-cookie").then_some(value))
        .collect()
}

fn cookie(path: &str) -> String {
    format!(
        "ozma_media_content=fixture; HttpOnly; Max-Age=300; Path={path}; SameSite=strict; Secure"
    )
}

#[tokio::test]
async fn binds_to_actual_ticket_and_requires_policy() {
    let tls = host(false, policy()).await;
    let path = format!("{PATH}-ticket");
    let good = cookie(PATH);
    let plain = good.replace("; Secure", "");
    assert_eq!(
        dispatch(&tls, Method::Post, &path, &[&good]).await,
        [good.as_str()]
    );
    assert!(dispatch(&tls, Method::Get, PATH, &[&good]).await.is_empty());
    assert!(dispatch(&tls, Method::Post, &path, &[&good, &good])
        .await
        .is_empty());
    let http = host(true, policy()).await;
    assert_eq!(
        dispatch(&http, Method::Post, &path, &[&plain]).await,
        [plain.as_str()]
    );
    let mut restricted = policy();
    restricted.set_cookie_insecure.clear();
    let restricted = host(true, restricted).await;
    assert!(dispatch(&restricted, Method::Post, &path, &[&plain])
        .await
        .is_empty());
    let unlisted = host(false, RoutePolicy::default()).await;
    assert!(dispatch(&unlisted, Method::Post, &path, &[&good])
        .await
        .is_empty());
    let deletion = good.replace("300", "0");
    assert_eq!(
        dispatch(&tls, Method::Post, &path, &[&deletion]).await,
        [deletion.as_str()]
    );
    for bad in [
        plain,
        cookie("/"),
        cookie("/api/v1/media/offers/another/content"),
        cookie(&format!("{PATH}/")),
        cookie(&format!("{PATH}?q")),
        good.replace(&format!("; Path={PATH}"), ""),
        good.replace("ozma_media_content", "other"),
        good.replace("; HttpOnly", ""),
        good.replace("strict", "Lax"),
        good.replace("strict", "None"),
        good.replace("Secure", "Secure=false"),
        good.replace("HttpOnly", "HttpOnly=0"),
        format!("{good}; Domain=example.org"),
        format!("{good}; pAth={PATH}"),
        format!("{good}; Path=/"),
        format!("{good}; SameSite=None"),
        format!("{good}; Secure"),
        format!("{good}; Max-Age=0"),
        format!("{good}, other=1"),
        format!("{deletion}; Domain"),
        deletion.replace(PATH, "/"),
        deletion.replace("; Secure", ""),
        deletion.replace("; HttpOnly", ""),
    ] {
        assert!(
            dispatch(&tls, Method::Post, &path, &[&bad])
                .await
                .is_empty(),
            "{bad}"
        );
    }
}

#[tokio::test]
async fn matching_an_unsafe_request_is_insufficient() {
    let tls = host(false, policy()).await;
    for offer in [
        ".",
        "..",
        "%2E%2E",
        "%252E%252E",
        "a%2Fb",
        "a%5Cb",
        "%00",
        "%FF",
        "%41",
        "a+b",
        "a%3ab",
        &"a".repeat(1024),
    ] {
        let path = format!("/api/v1/media/offers/{offer}/content");
        assert!(
            dispatch(
                &tls,
                Method::Post,
                &format!("{path}-ticket"),
                &[&cookie(&path)]
            )
            .await
            .is_empty(),
            "{offer}"
        );
    }
}

#[test]
fn missing_binding_and_wrong_method_fail_closed_but_other_capabilities_keep_revision_five() {
    let mut rules = policy();
    let malformed = "/api/v1/media/offers/%ZZ/content";
    assert!(edge_response_headers_for_request_at(
        "media",
        TICKET,
        Method::Post,
        &format!("{malformed}-ticket"),
        vec![("set-cookie".into(), cookie(malformed))],
        &rules,
        false,
        0
    )
    .is_empty());
    let headers = vec![("set-cookie".into(), cookie(PATH))];
    assert!(
        edge_response_headers_at("media", TICKET, headers.clone(), &rules, false, 0).is_empty()
    );
    assert!(edge_response_headers_for_request_at(
        "media",
        TICKET,
        Method::Get,
        &format!("{PATH}-ticket"),
        headers,
        &rules,
        false,
        0
    )
    .is_empty());
    rules
        .set_cookie
        .insert("login".into(), vec!["logout".into()]);
    rules
        .set_cookie_names
        .insert("login".into(), vec!["session".into()]);
    let deletion = vec![("set-cookie".into(), "session=; Max-Age=0; Path=/".into())];
    assert_eq!(
        edge_response_headers_at("login", "logout", deletion.clone(), &rules, false, 0),
        deletion
    );
}
