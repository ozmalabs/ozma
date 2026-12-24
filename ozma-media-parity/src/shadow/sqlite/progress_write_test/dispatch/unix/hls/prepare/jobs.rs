// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Generation-local HLS jobs. Only published sessions survive retirement.
use super::*;
use ozma_capability::capability::ResponseBody;
use std::{collections::HashMap, sync::MutexGuard, time::Instant};

pub(super) const PREFIX: &str = "/api/v1/media/hls-jobs/";
pub(super) const ACCEPTED: &str = "private/job-accepted.sock";
pub(super) const ATTEMPTS: &str = "private/job-attempts";
pub(super) const LOSE: &str = "private/lose-job-reply";
const TTL: Duration = Duration::from_secs(1800);
pub(super) const RETAIN: usize = 4;
const GONE: &str = "HLS playback session is no longer available";
const FAILED: &str = "HLS package could not be safely prepared";
const CANCELLED: &str = "HLS preparation was cancelled";

#[derive(Default, Clone)]
pub(in super::super::super) struct Queue(Arc<Mutex<HashMap<String, Arc<Job>>>>);

impl Queue {
    pub(in super::super::super) fn clear(&self) {
        self.0.lock().unwrap().clear();
    }
    fn current(&self) -> MutexGuard<'_, HashMap<String, Arc<Job>>> {
        let mut jobs = self.0.lock().unwrap();
        jobs.retain(|_, job| *job.expires.lock().unwrap() > Instant::now());
        jobs
    }
}

// The worker has exactly one viewer, offer, encoder and roots. Explicit
// audio selection and default selection are distinct Python dedup keys.
#[derive(PartialEq)]
struct Key {
    grant: String,
    fingerprint: String,
    selection: Selection,
}

pub(super) enum Phase {
    Pending,
    Published,
    Cancelling,
    Ready(Value),
    Failed(u16, &'static str),
}
pub(super) struct Job {
    key: Key,
    phase: Mutex<Phase>,
    expires: Mutex<Instant>,
    cancel: watch::Sender<bool>,
    done: watch::Sender<bool>,
}

impl Job {
    pub(super) fn stopped(&self) -> bool {
        *self.cancel.borrow()
    }
    pub(super) async fn cancelled(&self) {
        let _ = self.cancel.subscribe().wait_for(|c| *c).await;
    }
    pub(super) fn matches(&self, src: &Source) -> bool {
        self.key.grant == src.grant
            && self.key.fingerprint == format!("{:x}", Sha256::digest(src.payload.as_bytes()))
    }
    pub(super) fn commit_guard(&self) -> Result<MutexGuard<'_, Phase>, u16> {
        let phase = self.phase.lock().unwrap();
        if !matches!(*phase, Phase::Pending) {
            return Err(503);
        }
        Ok(phase)
    }
    fn refresh(&self, root: &Path) -> MutexGuard<'_, Phase> {
        let mut phase = self.phase.lock().unwrap();
        if let Phase::Ready(value) = &*phase {
            let live = value["session_id"]
                .as_str()
                .filter(|s| valid_id(s))
                .filter(|s| self.key.selection.live(root, s))
                .filter(|id| {
                    pins(root, id).is_some_and(|expected| {
                        inspect(&root.join("hls").join(id))
                            .is_some_and(|(_, actual)| actual == expected)
                    })
                })
                .and_then(|id| authorize(root, id).ok()?.ok());
            if !live.is_some_and(|b| {
                b.grant == self.key.grant
                    && b.fingerprint == self.key.fingerprint
                    && b.offer == OFFER
            }) {
                *phase = Phase::Failed(410, GONE);
            }
        }
        phase
    }
}

fn key(worker: &Writer, cx: &Cx, selection: Selection) -> Result<Key, u16> {
    fence(worker, cx)?;
    let mut db = stores::read(&worker.root.join("index/native.sqlite")).map_err(|_| 503u16)?;
    let tx = db.transaction().map_err(|_| 503u16)?;
    let viewer = ShadowViewerBinding {
        principal_scope: SCOPE.into(),
        principal_user_id: "fixture-user-1".into(),
    };
    let live = crate::shadow::sqlite::authorization::load(&tx, &viewer).map_err(|_| 503u16)?;
    let (offer, grant) =
        crate::shadow::authorize_delivery_offer(&live, SCOPE, OFFER, live.now_ms).ok_or(404u16)?;
    Ok(Key {
        grant: grant.grant_id.clone(),
        fingerprint: offer.offer_fingerprint.clone(),
        selection,
    })
}

fn detail(code: u16, msg: &str) -> HttpResponse {
    HttpResponse::json(code, &json!({"detail":msg}))
}
fn accepted(id: &str) -> HttpResponse {
    let url = format!("{PREFIX}{id}");
    HttpResponse::json(202, &json!({"job_id":id,"status_url":url}))
        .header("location", &url)
        .header("cache-control", "no-store")
}

pub(super) async fn submit(worker: &Writer, cx: Cx, selection: Selection) -> HttpResponse {
    if let Ok(mut log) = fs::OpenOptions::new()
        .append(true)
        .open(worker.root.join(ATTEMPTS))
    {
        log.write_all(b"P").unwrap();
    }
    let response = admit(worker, cx, selection);
    if response.status == 202 && worker.root.join(ACCEPTED).exists() {
        let id = response
            .headers
            .iter()
            .find(|(name, _)| name == "location")
            .unwrap()
            .1
            .strip_prefix(PREFIX)
            .unwrap();
        if !matches!(
            timeout(LIMIT, gate(&worker.root, ACCEPTED, id, std::process::id())).await,
            Ok(Ok(()))
        ) {
            return error(503);
        }
    }
    response
}

fn admit(worker: &Writer, cx: Cx, selection: Selection) -> HttpResponse {
    let key = match key(worker, &cx, selection) {
        Ok(k) => k,
        Err(code) => return error(code),
    };
    let mut jobs = worker.jobs.current();
    for (id, job) in jobs.iter() {
        if job.key == key
            && matches!(
                *job.refresh(&worker.root),
                Phase::Pending | Phase::Published | Phase::Ready(_)
            )
        {
            return accepted(id);
        }
    }
    let full = || detail(429, "HLS preparation queue is full").header("retry-after", "5");
    if jobs.len() >= RETAIN {
        return full();
    }
    let Ok(slot) = worker.preparing.clone().try_lock_owned() else {
        return full();
    };
    let Ok(id) = ozma_capability::session::secret_token(16) else {
        return error(503);
    };
    let job = Arc::new(Job {
        key,
        phase: Mutex::new(Phase::Pending),
        expires: Mutex::new(Instant::now() + TTL),
        cancel: watch::channel(false).0,
        done: watch::channel(false).0,
    });
    jobs.insert(id.clone(), job.clone());
    let owner = worker.clone();
    let started = worker.streams.spawn(move |stop| async move {
        let result = prepare(&owner, &cx, stop, Consumer::Job(&job), selection).await;
        let mut phase = job.phase.lock().unwrap();
        *phase = if matches!(*phase, Phase::Cancelling) {
            Phase::Failed(503, CANCELLED)
        } else {
            match result {
                Ok(HttpResponse {
                    body: ResponseBody::Full(bytes),
                    ..
                }) => Phase::Ready(serde_json::from_slice(&bytes).unwrap()),
                Err(409) => {
                    Phase::Failed(409, "HLS session capacity or authorization is unavailable")
                }
                Err(404) => Phase::Failed(404, "HLS playback grant is no longer active"),
                Err(422) => Phase::Failed(422, selection.unavailable().unwrap_or(FAILED)),
                _ => Phase::Failed(503, FAILED),
            }
        };
        *job.expires.lock().unwrap() = Instant::now() + TTL;
        drop(slot);
        job.done.send_replace(true);
    });
    if !started {
        jobs.remove(&id);
        return detail(503, "HLS preparation queue is unavailable");
    }
    accepted(&id)
}

fn status(id: &str, phase: &Phase) -> HttpResponse {
    match phase {
        Phase::Ready(value) => HttpResponse::json(200, value),
        Phase::Failed(code, msg) => {
            HttpResponse::json(*code, &json!({"job_id":id,"status":"failed","detail":msg}))
        }
        _ => HttpResponse::json(202, &json!({"job_id":id,"status":"pending"}))
            .header("retry-after", "2"),
    }
    .header("cache-control", "no-store")
}

pub(in super::super::super) async fn dispatch(
    worker: &Writer,
    request: HttpRequest,
    cx: &Cx,
) -> HttpResponse {
    let auth = authenticated(&request);
    assert!(request.header("cookie").is_none());
    let close = request.route == HLS_CLOSE;
    let required = if request.route == JOB_GET {
        "read"
    } else {
        "write"
    };
    if auth.principal_kind != "user"
        || auth.auth_method != "jwt"
        || auth.principal_id != "fixture-user-1"
        || request.context.session.is_some()
        || !auth.scopes.iter().any(|s| s == required || s == "admin")
    {
        return detail(
            403,
            if close {
                "HLS session is not bound to this authenticated user"
            } else {
                "HLS preparation is not bound to this authenticated user"
            },
        );
    }
    let missing = || {
        detail(
            404,
            if close {
                MISSING
            } else {
                "HLS preparation job is unavailable"
            },
        )
    };
    if !worker.root.join("private/hls-preparation").is_file() {
        return missing();
    }
    if close {
        let Some(id) = request.path.strip_prefix(HLS) else {
            return missing();
        };
        let Ok(_slot) = worker.preparing.try_lock() else {
            return error(409);
        };
        return match publication::close(worker, cx, id) {
            Ok(()) => HttpResponse::new(204, Bytes::new()),
            Err(404) => missing(),
            Err(_) => detail(503, "HLS session could not be closed safely"),
        };
    }
    let Some(id) = request.path.strip_prefix(PREFIX) else {
        return missing();
    };
    let Some(job) = worker.jobs.current().get(id).cloned() else {
        return missing();
    };
    match key(worker, cx, job.key.selection) {
        Ok(current) if current == job.key => (),
        Err(503) => return detail(503, "HLS preparation authorization is unavailable"),
        _ => return detail(404, "HLS playback grant is no longer active"),
    }
    if request.route == JOB_GET {
        let response = status(id, &job.refresh(&worker.root));
        if response.status == 200 && worker.root.join(LOSE).is_file() {
            std::process::exit(LOST);
        }
        return response;
    }
    if let Ok(mut log) = fs::OpenOptions::new()
        .append(true)
        .open(worker.root.join(ATTEMPTS))
    {
        log.write_all(b"D").unwrap();
    }
    let mut done = job.done.subscribe();
    {
        let mut phase = job.phase.lock().unwrap();
        match *phase {
            Phase::Pending => {
                *phase = Phase::Cancelling;
                job.cancel.send_replace(true);
            }
            Phase::Cancelling | Phase::Failed(503, CANCELLED) => (),
            _ => return detail(409, "HLS preparation is no longer pending"),
        }
    }
    if !matches!(timeout(LIMIT, done.wait_for(|v| *v)).await, Ok(Ok(_))) {
        return error(503);
    }
    if worker.root.join(LOSE).is_file() {
        std::process::exit(LOST);
    }
    HttpResponse::new(204, Bytes::new())
}
