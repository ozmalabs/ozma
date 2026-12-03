//! Opt-in text clipboard synchronization with the controller's owner-scoped queue.

use std::time::Duration;

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use crate::desktop_compat::DesktopControls;

const MAX_RESPONSE_BYTES: usize = 512 * 1024;
const MAX_CLIPBOARD_BYTES: usize = 64 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Debug, Serialize)]
struct PublishRequest<'a> {
    revision: u64,
    text: &'a str,
}

#[derive(Debug, Deserialize)]
struct PublishResponse {
    ok: bool,
    cursor: u64,
}

#[derive(Debug, Deserialize)]
struct PollResponse {
    cursor: u64,
    updates: Vec<Update>,
}

#[derive(Debug, Deserialize)]
struct Update {
    cursor: u64,
    text: String,
}

fn endpoint(base_url: &str, node_id: &str) -> Result<reqwest::Url, String> {
    let mut url = reqwest::Url::parse(base_url.trim_end_matches('/'))
        .map_err(|error| format!("invalid controller URL: {error}"))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("controller URL must be an HTTP(S) origin without query or fragment".into());
    }
    let mut segments = url
        .path_segments_mut()
        .map_err(|_| "controller URL cannot be used as a base".to_owned())?;
    segments.pop_if_empty();
    segments.extend(["api", "v1", "clipboard", "sync", "nodes", node_id]);
    drop(segments);
    Ok(url)
}

async fn bounded_json<T: for<'de> Deserialize<'de>>(
    response: reqwest::Response,
) -> Result<T, String> {
    let status = response.status();
    let mut bytes = Vec::with_capacity(
        response
            .content_length()
            .and_then(|length| usize::try_from(length).ok())
            .unwrap_or(0)
            .min(MAX_RESPONSE_BYTES),
    );
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| format!("controller response read failed: {error}"))?;
        if bytes.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
            return Err("controller clipboard response exceeded its size bound".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    if !status.is_success() {
        return Err(format!("controller returned HTTP {status}"));
    }
    serde_json::from_slice(&bytes).map_err(|error| format!("invalid controller response: {error}"))
}

/// Run until shutdown. `api_token` must also be provisioned as this node's
/// per-node token in the controller; the controller-wide fallback is rejected.
pub async fn run(
    base_url: String,
    node_id: String,
    api_token: String,
    controls: DesktopControls,
    shutdown: CancellationToken,
) {
    let endpoint = match endpoint(&base_url, &node_id) {
        Ok(endpoint) => endpoint,
        Err(error) => {
            warn!(%error, "clipboard sync disabled: invalid controller endpoint");
            return;
        }
    };
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
    {
        Ok(client) => client,
        Err(error) => {
            warn!(%error, "clipboard sync disabled: HTTP client could not be created");
            return;
        }
    };

    let mut local_text: Option<String> = None;
    // Keep revisions monotonic across ordinary node restarts without storing
    // clipboard state on disk. The local counter handles multiple writes in
    // one clock tick.
    let mut revision = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros()
        .min(u64::MAX as u128) as u64;
    let mut cursor = 0_u64;
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => break,
            _ = tokio::time::sleep(POLL_INTERVAL) => {}
        }

        let before_poll = controls.clipboard().await.ok().map(|clip| clip.text);
        let mut apply_failed = false;
        let mut poll_url = endpoint.clone();
        poll_url
            .query_pairs_mut()
            .append_pair("after", &cursor.to_string());
        let poll = match client.get(poll_url).bearer_auth(&api_token).send().await {
            Ok(response) => bounded_json::<PollResponse>(response).await,
            Err(error) => Err(format!("controller clipboard poll failed: {error}")),
        };
        match poll {
            Ok(response) => {
                if let Some(update) = response.updates.into_iter().max_by_key(|item| item.cursor) {
                    // Do not overwrite a clipboard that changed locally while
                    // this request was in flight. At startup, accept the peer's
                    // latest value only if the local clipboard stayed stable.
                    let after_poll = controls.clipboard().await.ok().map(|clip| clip.text);
                    if update.text.as_bytes().len() <= MAX_CLIPBOARD_BYTES
                        && !update.text.contains('\0')
                        && before_poll.as_ref() == after_poll.as_ref()
                        && (local_text.is_none() || before_poll.as_ref() == local_text.as_ref())
                    {
                        if update.text != before_poll.clone().unwrap_or_default() {
                            match controls.set_clipboard(update.text.clone()).await {
                                Ok(_) => local_text = Some(update.text),
                                Err(error) => {
                                    apply_failed = true;
                                    warn!(?error, "clipboard sync could not apply peer text")
                                }
                            }
                        } else {
                            local_text = Some(update.text);
                        }
                    }
                }
                cursor = cursor.max(response.cursor);
            }
            Err(error) => debug!(%error, "clipboard sync poll failed; retrying"),
        }

        let current = controls.clipboard().await.ok().map(|clip| clip.text);
        if let Some(text) =
            current.filter(|text| !apply_failed && local_text.as_ref() != Some(text))
        {
            revision = revision.saturating_add(1);
            match client
                .post(endpoint.clone())
                .bearer_auth(&api_token)
                .json(&PublishRequest {
                    revision,
                    text: &text,
                })
                .send()
                .await
            {
                Ok(response) => match bounded_json::<PublishResponse>(response).await {
                    Ok(response) => {
                        if response.ok {
                            cursor = cursor.max(response.cursor);
                            local_text = Some(text);
                        } else {
                            warn!("controller rejected clipboard sync update; retrying");
                        }
                    }
                    Err(error) => warn!(%error, "clipboard sync upload failed; retrying"),
                },
                Err(error) => warn!(%error, "clipboard sync upload failed; retrying"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{endpoint, run};
    use crate::desktop_compat::{
        CommandError, CommandOutput, CommandRequest, CommandRunner, DesktopControls,
        ProcessController, ProcessOwner,
    };
    use axum::{
        extract::{Query, State},
        routing::get,
        Json, Router,
    };
    use serde::Deserialize;
    use std::{
        path::PathBuf,
        sync::{
            atomic::{AtomicBool, AtomicU64, Ordering},
            Arc, Mutex,
        },
        time::Duration,
    };
    use tokio_util::sync::CancellationToken;

    #[derive(Clone, Default)]
    struct ControllerState(Arc<ControllerInner>);

    #[derive(Default)]
    struct ControllerInner {
        cursor: AtomicU64,
        latest: Mutex<Option<(u64, String, String)>>,
        uploads: Mutex<Vec<String>>,
        polling: AtomicBool,
        delay_poll_ms: AtomicU64,
    }

    #[derive(Deserialize)]
    struct Upload {
        revision: u64,
        text: String,
    }

    #[derive(Deserialize)]
    struct After {
        after: u64,
    }

    async fn fake_poll(
        State(state): State<ControllerState>,
        Query(query): Query<After>,
    ) -> Json<serde_json::Value> {
        state.0.polling.store(true, Ordering::SeqCst);
        let delay = state.0.delay_poll_ms.swap(0, Ordering::SeqCst);
        if delay > 0 {
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
        state.0.polling.store(false, Ordering::SeqCst);
        let cursor = state.0.cursor.load(Ordering::SeqCst);
        let latest = state
            .0
            .latest
            .lock()
            .unwrap()
            .clone()
            .filter(|event| event.0 > query.after && event.2 != "node-a");
        Json(serde_json::json!({
            "cursor": cursor,
            "updates": latest.map(|(cursor, text, source_node)| vec![
                serde_json::json!({"cursor": cursor, "text": text, "source_node": source_node})
            ]).unwrap_or_default(),
        }))
    }

    async fn fake_publish(
        State(state): State<ControllerState>,
        Json(upload): Json<Upload>,
    ) -> Json<serde_json::Value> {
        let _revision = upload.revision;
        state.0.uploads.lock().unwrap().push(upload.text.clone());
        let cursor = state.0.cursor.fetch_add(1, Ordering::SeqCst) + 1;
        *state.0.latest.lock().unwrap() = Some((cursor, upload.text, "node-a".to_owned()));
        Json(serde_json::json!({"ok": true, "cursor": cursor}))
    }

    impl ControllerState {
        fn peer_update(&self, text: &str) {
            let cursor = self.0.cursor.fetch_add(1, Ordering::SeqCst) + 1;
            *self.0.latest.lock().unwrap() = Some((cursor, text.to_owned(), "peer".to_owned()));
        }

        fn uploads(&self) -> Vec<String> {
            self.0.uploads.lock().unwrap().clone()
        }
    }

    #[derive(Clone)]
    struct FakeClipboardRunner(Arc<Mutex<String>>);

    impl FakeClipboardRunner {
        fn new(text: &str) -> Self {
            Self(Arc::new(Mutex::new(text.to_owned())))
        }

        fn text(&self) -> String {
            self.0.lock().unwrap().clone()
        }

        fn set_text(&self, text: &str) {
            *self.0.lock().unwrap() = text.to_owned();
        }
    }

    #[async_trait::async_trait]
    impl CommandRunner for FakeClipboardRunner {
        fn lookup(&self, program: &str) -> Option<PathBuf> {
            (program == "xclip").then(|| PathBuf::from("/fake/xclip"))
        }

        async fn run(&self, request: CommandRequest) -> Result<CommandOutput, CommandError> {
            let mut state = self.0.lock().unwrap();
            let stdout = if request.args.iter().any(|arg| arg == "-o") {
                state.as_bytes().to_vec()
            } else if request.args.iter().any(|arg| arg == "-i") {
                if let Some(bytes) = request.stdin {
                    *state = String::from_utf8(bytes).unwrap();
                }
                Vec::new()
            } else {
                panic!("unexpected clipboard argv: {:?}", request.args);
            };
            Ok(CommandOutput {
                status: Some(0),
                stdout,
                group_id: None,
                ..CommandOutput::default()
            })
        }

        async fn spawn_background(
            &self,
            request: CommandRequest,
            _grace: Duration,
        ) -> Result<crate::desktop_compat::BackgroundOutcome, CommandError> {
            Err(CommandError::Spawn {
                program: request.program,
                message: "unexpected background command".to_owned(),
            })
        }
    }

    struct NoopProcessController;

    impl ProcessController for NoopProcessController {
        fn terminate(&self, _owner: &ProcessOwner) {}
    }

    async fn start_fake_controller(
        state: ControllerState,
    ) -> (String, CancellationToken, tokio::task::JoinHandle<()>) {
        let app = Router::new()
            .route(
                "/api/v1/clipboard/sync/nodes/:node_id",
                get(fake_poll).post(fake_publish),
            )
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let shutdown = CancellationToken::new();
        let server_shutdown = shutdown.clone();
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(server_shutdown.cancelled_owned())
                .await;
        });
        (format!("http://{address}"), shutdown, task)
    }

    async fn wait_for(mut predicate: impl FnMut() -> bool) {
        tokio::time::timeout(Duration::from_secs(4), async {
            while !predicate() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("condition did not become true");
    }

    #[test]
    fn endpoint_encodes_node_id_as_one_path_segment() {
        let url = endpoint("https://controller.example/", "desk a._ozma._udp.local.").unwrap();
        assert_eq!(
            url.as_str(),
            "https://controller.example/api/v1/clipboard/sync/nodes/desk%20a._ozma._udp.local."
        );
    }

    #[test]
    fn endpoint_rejects_non_http_and_ambiguous_base_urls() {
        assert!(endpoint("file:///tmp/controller", "node").is_err());
        assert!(endpoint("http://controller/path?token=secret", "node").is_err());
    }

    #[tokio::test]
    async fn worker_publishes_receives_suppresses_echo_and_uploads_local_changes() {
        let state = ControllerState::default();
        let (url, server_shutdown, server) = start_fake_controller(state.clone()).await;
        let runner = Arc::new(FakeClipboardRunner::new("initial"));
        let controls = DesktopControls::new(runner.clone(), Some(":0".into()), None)
            .with_process_controller(Arc::new(NoopProcessController));
        let shutdown = CancellationToken::new();
        let worker = tokio::spawn(run(
            url,
            "node-a".into(),
            "test-token".into(),
            controls,
            shutdown.clone(),
        ));

        wait_for(|| state.uploads().len() == 1).await;
        assert_eq!(state.uploads(), ["initial"]);
        state.peer_update("peer text");
        wait_for(|| runner.text() == "peer text").await;
        tokio::time::sleep(Duration::from_millis(650)).await;
        assert_eq!(state.uploads(), ["initial"]);

        runner.set_text("new local text");
        wait_for(|| state.uploads().len() == 2).await;
        assert_eq!(state.uploads(), ["initial", "new local text"]);
        shutdown.cancel();
        let _ = worker.await;
        server_shutdown.cancel();
        let _ = server.await;
    }

    #[tokio::test]
    async fn local_change_during_poll_is_not_overwritten_by_peer_text() {
        let state = ControllerState::default();
        state.peer_update("peer text");
        state.0.delay_poll_ms.store(600, Ordering::SeqCst);
        let (url, server_shutdown, server) = start_fake_controller(state.clone()).await;
        let runner = Arc::new(FakeClipboardRunner::new("baseline"));
        let controls = DesktopControls::new(runner.clone(), Some(":0".into()), None)
            .with_process_controller(Arc::new(NoopProcessController));
        let shutdown = CancellationToken::new();
        let worker = tokio::spawn(run(
            url,
            "node-a".into(),
            "test-token".into(),
            controls,
            shutdown.clone(),
        ));

        wait_for(|| state.0.polling.load(Ordering::SeqCst)).await;
        runner.set_text("copied during poll");
        wait_for(|| {
            state
                .uploads()
                .iter()
                .any(|text| text == "copied during poll")
        })
        .await;
        assert_eq!(runner.text(), "copied during poll");
        shutdown.cancel();
        let _ = worker.await;
        server_shutdown.cancel();
        let _ = server.await;
    }
}
