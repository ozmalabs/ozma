// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Exact ordered request script. Both clients get a fresh ephemeral listener.
use super::*;
use axum::{
    extract::{Query, State},
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    Json, Router,
};
use std::{
    collections::{HashMap, VecDeque},
    net::SocketAddr,
    sync::{Arc, Mutex},
};
use tokio::net::TcpListener;

#[derive(Clone, Copy)]
pub(super) enum Case {
    Initial,
    Other,
    Delta,
    WrongViewer,
    Revoked,
    Forbidden,
    Redirect,
    Timeout,
    Changed,
    Removed,
    Empty,
}
use Case::*;
use Viewer::*;

#[derive(Clone, Copy)]
pub struct Step {
    pub viewer: Viewer,
    pub full: bool,
    pub(super) case: Case,
    pub since: Option<&'static str>,
}
const fn step(case: Case, since: Option<&'static str>) -> Step {
    Step {
        viewer: if matches!(case, Other) { Bob } else { Alice },
        full: matches!(case, Removed | Timeout | Changed),
        case,
        since,
    }
}
const DELTA: Option<&str> = Some("2026-01-01T11:56:00+00:00");
const NEXT: Option<&str> = Some("2026-01-01T11:55:00+00:00");
pub const STEPS: &[Step] = &[
    step(Initial, None),
    step(Other, None),
    step(Delta, DELTA),
    step(WrongViewer, NEXT),
    step(Initial, None),
    step(Revoked, DELTA),
    step(Initial, None),
    step(Forbidden, DELTA),
    step(Initial, None),
    step(Redirect, DELTA),
    step(Initial, None),
    step(Changed, None),
    step(Initial, None),
    step(Timeout, None),
    step(Initial, None),
    step(Removed, None),
    step(Empty, DELTA),
];

struct Request {
    step: &'static Step,
    page: Option<usize>,
}
#[derive(Default)]
struct Script {
    arrivals: Vec<std::time::Instant>,
    signal: Option<(usize, tokio::sync::oneshot::Sender<()>)>,
    queue: VecDeque<Request>,
    unexpected: bool,
}
type Shared = Arc<Mutex<Script>>;
pub struct Peer {
    pub addr: SocketAddr,
    script: Shared,
    server: tokio::task::JoinHandle<()>,
}

impl Peer {
    pub fn witness(&self, remaining: usize) -> tokio::sync::oneshot::Receiver<()> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.script.lock().unwrap().signal = Some((remaining, tx));
        rx
    }
    pub async fn scripted(steps: &'static [Step]) -> Self {
        Self::launch(steps, false).await
    }
    pub async fn launch(steps: &'static [Step], periodic: bool) -> Self {
        let mut script = Script::default();
        for step in steps {
            assert!(!step.full || step.since.is_none());
            script.queue.push_back(Request { step, page: None });
            if periodic && !matches!(step.case, WrongViewer | Revoked) {
                script.queue.push_back(Request { step, page: None });
            }
            let pages = match step.case {
                WrongViewer | Revoked => 0,
                Initial | Timeout | Changed => 2,
                _ => 1,
            };
            for i in 0..pages {
                script.queue.push_back(Request {
                    step,
                    page: Some(i),
                });
            }
        }
        let script = Arc::new(Mutex::new(script));
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().fallback(handle).with_state(script.clone());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            addr,
            script,
            server,
        }
    }

    pub async fn finish(self) -> Vec<std::time::Instant> {
        self.server.abort();
        let _ = self.server.await;
        let script = self.script.lock().unwrap();
        assert!(
            !script.unexpected,
            "unexpected provider request or credential placement"
        );
        assert!(
            script.queue.is_empty(),
            "missing {} provider requests",
            script.queue.len()
        );
        script.arrivals.clone()
    }
}

impl Request {
    fn matches(
        &self,
        method: &Method,
        uri: &Uri,
        headers: &HeaderMap,
        params: &HashMap<String, String>,
    ) -> bool {
        let viewer = self.step.viewer;
        let auth = format!(
            r#"MediaBrowser Client="Ozma", Device="Ozma Controller", DeviceId="ozma-controller", Version="1.0.0", Token="{}""#,
            viewer.token()
        );
        if method != Method::GET
            || !contained(uri.to_string().as_bytes())
            || headers.contains_key("transfer-encoding")
            || headers.get("content-length").is_some_and(|v| v != "0")
            || headers.get_all("authorization").iter().count() != 1
            || headers
                .get("authorization")
                .is_none_or(|v| v.as_bytes() != auth.as_bytes())
            || headers
                .iter()
                .any(|(key, value)| key != "authorization" && !contained(value.as_bytes()))
            || headers.contains_key("cookie")
            || headers.contains_key("x-emby-token")
        {
            return false;
        }
        let Some(i) = self.page else {
            return uri.path() == "/Users/Me" && uri.query().is_none();
        };
        let start = i.to_string();
        let mut expected = HashMap::from([
            ("UserId", viewer.name()),
            ("Recursive", "true"),
            ("IncludeItemTypes", "Movie,Series,Episode"),
            ("Fields", FIELDS),
            ("Limit", "1"),
            ("StartIndex", start.as_str()),
        ]);
        if let Some(since) = self.step.since {
            expected.insert("MinDateLastSaved", since);
        }
        uri.path() == "/Items"
            && params.len() == expected.len()
            && uri.query().unwrap_or_default().split('&').count() == expected.len()
            && expected
                .iter()
                .all(|(k, v)| params.get(*k).is_some_and(|s| s == v))
    }
}

async fn handle(
    State(script): State<Shared>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let request = {
        let mut script = script.lock().unwrap();
        script.arrivals.push(std::time::Instant::now());
        if !script
            .queue
            .front()
            .is_some_and(|r| r.matches(&method, &uri, &headers, &params))
        {
            script.unexpected = true;
            return StatusCode::BAD_REQUEST.into_response();
        }
        let request = script.queue.pop_front().unwrap();
        if script
            .signal
            .as_ref()
            .is_some_and(|(left, _)| *left == script.queue.len())
        {
            let _ = script.signal.take().unwrap().1.send(());
        }
        request
    };
    let case = request.step.case;
    let secret = "private-sentinel";
    let Some(page) = request.page else {
        if matches!(case, Revoked) {
            return (StatusCode::UNAUTHORIZED, secret).into_response();
        }
        let id = if matches!(case, WrongViewer) {
            "bob"
        } else {
            request.step.viewer.name()
        };
        return Json(json!({"Id":id,"AccessToken":secret})).into_response();
    };
    match case {
        Forbidden => return (StatusCode::FORBIDDEN, secret).into_response(),
        Redirect => {
            return (
                StatusCode::FOUND,
                [("location", "/must-not-follow")],
                secret,
            )
                .into_response()
        }
        Timeout if page == 1 => {
            // A client ignoring its deadline would publish the valid second page.
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        Empty => return Json(json!({"Items":[],"TotalRecordCount":0})).into_response(),
        _ => (),
    }
    let total = match case {
        Initial | Timeout => 2,
        Changed if page == 0 => 2,
        _ => 1,
    };
    let key = if page == 0 { "a" } else { "b" };
    let ticks = match case {
        Delta => 8_765_432,
        Other => 444_444,
        Changed | Timeout => 9_999_999,
        _ => 3_219_999,
    };
    let mut item = json!({"Id":key,"Name":key,"Type":"Movie","ProviderIds":{(TMDB):if page==0 {"101"} else {"102"}},
        "UserData":{"Played":matches!(case,Other),"PlaybackPositionTicks":ticks},"RunTimeTicks":10_000_000,
        "Path":secret,"MediaSources":[{"Path":secret}],"ExternalUrls":[secret],"AccessToken":secret});
    if page == 1 || matches!(case, Removed) {
        item["DateLastSaved"] = json!(SAVED);
    }
    Json(json!({"Items":[item],"TotalRecordCount":total})).into_response()
}
