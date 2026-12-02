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
                    // latest value because no local baseline exists yet.
                    if update.text.as_bytes().len() <= MAX_CLIPBOARD_BYTES
                        && !update.text.contains('\0')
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
    use super::endpoint;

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
}
