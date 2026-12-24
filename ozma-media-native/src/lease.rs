// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Service-owner playback lease lifecycle.
//!
//! `playback/open` creates an exclusive viewer+owner lease with a 60 second
//! TTL. Every lease event consumes the next strictly increasing sequence
//! starting at 1; heartbeats renew the lease. `closed` and `lost` release it.
//! The lease token lives only in memory and is redacted from `Debug`.

use crate::api::{ApiClient, ApiError, PlaybackEventResponse};
use crate::util::Secret;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const DEFAULT_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(20);
pub const DEFAULT_LEASE_TTL: Duration = Duration::from_secs(60);
pub const DEFAULT_MAX_HEARTBEAT_FAILURES: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaseState {
    Active,
    Lost,
    Closed,
}

impl LeaseState {
    pub fn as_str(self) -> &'static str {
        match self {
            LeaseState::Active => "active",
            LeaseState::Lost => "lost",
            LeaseState::Closed => "closed",
        }
    }
}

#[derive(Debug, Clone)]
pub struct LeaseConfig {
    pub heartbeat_interval: Duration,
    pub ttl: Duration,
    pub max_failures: u32,
}

impl Default for LeaseConfig {
    fn default() -> Self {
        Self {
            heartbeat_interval: DEFAULT_HEARTBEAT_INTERVAL,
            ttl: DEFAULT_LEASE_TTL,
            max_failures: DEFAULT_MAX_HEARTBEAT_FAILURES,
        }
    }
}

#[derive(Debug)]
pub enum LeaseError {
    Lost(String),
    Api(ApiError),
    AlreadyClosed,
    SequenceOverflow,
}

impl fmt::Display for LeaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LeaseError::Lost(reason) => write!(f, "playback lease lost: {reason}"),
            LeaseError::Api(err) => write!(f, "{err}"),
            LeaseError::AlreadyClosed => f.write_str("playback lease is already closed"),
            LeaseError::SequenceOverflow => f.write_str("playback lease sequence overflow"),
        }
    }
}

impl std::error::Error for LeaseError {}

impl From<ApiError> for LeaseError {
    fn from(err: ApiError) -> Self {
        LeaseError::Api(err)
    }
}

struct LeaseInner {
    session_id: String,
    generation: u64,
    token: Option<Secret>,
    next_sequence: u64,
    state: LeaseState,
    /// Conservative expiry anchor: the local send time of `open` or of the
    /// last accepted heartbeat, never the response receive time.
    last_renewed: Instant,
    /// Independent heartbeat schedule; only heartbeat sends advance this. Other
    /// playback events must not postpone heartbeat renewal.
    last_heartbeat_attempt: Instant,
    last_attempt: Instant,
    consecutive_failures: u32,
    last_server_state: Option<String>,
    last_error: Option<String>,
}

pub struct LeaseManager {
    api: Arc<ApiClient>,
    config: LeaseConfig,
    inner: Mutex<LeaseInner>,
    /// Serializes outbound lease events so sequence numbers reach the
    /// controller in strictly increasing order, while the state lock remains
    /// available for expiry checks even when a request is blocked on I/O.
    dispatch: Mutex<()>,
}

impl fmt::Debug for LeaseManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        f.debug_struct("LeaseManager")
            .field("session_id", &inner.session_id)
            .field("generation", &inner.generation)
            .field("state", &inner.state)
            .field("next_sequence", &inner.next_sequence)
            .field("token", &inner.token)
            .finish()
    }
}

impl LeaseManager {
    /// Open one exclusive playback lease. A 409 from the controller is
    /// returned as `LeaseError::Api(ApiError::Http { status: 409, .. })`.
    pub fn open(
        api: Arc<ApiClient>,
        config: LeaseConfig,
        offer_id: &str,
        owner_id: &str,
        encoder_id: &str,
        destination_id: &str,
    ) -> Result<Arc<Self>, LeaseError> {
        if offer_id.trim().is_empty()
            || owner_id.trim().is_empty()
            || encoder_id.trim().is_empty()
            || destination_id.trim().is_empty()
        {
            return Err(LeaseError::Api(ApiError::InvalidMediaUrl(
                "playback lease requires offer, owner, encoder, and destination identifiers".into(),
            )));
        }
        let ttl = config.ttl.max(Duration::from_millis(1));
        let started = Instant::now();
        let opened = match api.open_playback_with_timeout(
            offer_id,
            owner_id,
            encoder_id,
            destination_id,
            ttl,
        ) {
            Ok(opened) => opened,
            Err(error) => {
                let timed_out = matches!(
                    &error,
                    ApiError::Transport(message) if message.contains("timed out")
                );
                if started.elapsed() >= ttl || timed_out {
                    return Err(LeaseError::Lost(format!(
                        "playback lease open did not complete before its TTL elapsed: {error}"
                    )));
                }
                return Err(error.into());
            }
        };
        if started.elapsed() >= ttl {
            // The response arrived only after the conservative send-time TTL.
            // Release the controller lease best-effort and refuse playback.
            let release_timeout = Duration::from_millis(100)
                .min(ttl)
                .max(Duration::from_millis(1));
            let _ = api.send_playback_event_with_timeout(
                &opened.session_id,
                opened.generation,
                &opened.lease_token,
                1,
                "lost",
                0,
                release_timeout,
            );
            return Err(LeaseError::Lost(
                "playback lease expired before open response was processed".into(),
            ));
        }
        Ok(Arc::new(Self {
            api,
            config,
            inner: Mutex::new(LeaseInner {
                session_id: opened.session_id,
                generation: opened.generation,
                token: Some(opened.lease_token),
                next_sequence: 1,
                state: LeaseState::Active,
                // Both expiry and heartbeat scheduling start at the send time
                // of open, not at the time its response arrived.
                last_renewed: started,
                last_heartbeat_attempt: started,
                last_attempt: started,
                consecutive_failures: 0,
                last_server_state: None,
                last_error: None,
            }),
            dispatch: Mutex::new(()),
        }))
    }

    pub fn config(&self) -> &LeaseConfig {
        &self.config
    }

    pub fn session_id(&self) -> String {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).session_id.clone()
    }

    pub fn generation(&self) -> u64 {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).generation
    }

    fn expire_locked(&self, inner: &mut LeaseInner) -> bool {
        if inner.state == LeaseState::Active && inner.last_renewed.elapsed() >= self.config.ttl {
            inner.state = LeaseState::Lost;
            inner.token = None;
            inner.last_error = Some("playback lease TTL elapsed without renewal".into());
            return true;
        }
        inner.state == LeaseState::Lost
    }

    pub fn state(&self) -> LeaseState {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.expire_locked(&mut inner);
        inner.state
    }

    pub fn is_active(&self) -> bool {
        self.state() == LeaseState::Active
    }

    pub fn is_lost(&self) -> bool {
        self.state() == LeaseState::Lost
    }

    pub fn last_server_state(&self) -> Option<String> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_server_state
            .clone()
    }

    pub fn last_error(&self) -> Option<String> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.expire_locked(&mut inner);
        inner.last_error.clone()
    }

    pub fn next_sequence(&self) -> u64 {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).next_sequence
    }

    /// Elapsed time since any lease event dispatch attempt. Retained for
    /// diagnostics; heartbeat scheduling uses `since_last_heartbeat_attempt`.
    pub fn since_last_attempt(&self) -> Duration {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_attempt
            .elapsed()
    }

    /// Elapsed time since the last heartbeat attempt (independent of all other
    /// playback controls and observations).
    pub fn since_last_heartbeat_attempt(&self) -> Duration {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_heartbeat_attempt
            .elapsed()
    }

    /// Send one lease event, consuming the next sequence number. A sequence
    /// number is consumed for every attempted dispatch, accepted or not.
    pub fn send_event(
        &self,
        event: &str,
        position_ms: u64,
    ) -> Result<PlaybackEventResponse, LeaseError> {
        let _dispatch = self.dispatch.lock().unwrap_or_else(|e| e.into_inner());
        self.send_under_dispatch(event, position_ms, None)
    }

    fn send_under_dispatch(
        &self,
        event: &str,
        position_ms: u64,
        timeout_cap: Option<Duration>,
    ) -> Result<PlaybackEventResponse, LeaseError> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.state == LeaseState::Closed {
            return Err(LeaseError::AlreadyClosed);
        }
        if inner.state != LeaseState::Active {
            return Err(LeaseError::Lost(
                inner
                    .last_error
                    .clone()
                    .unwrap_or_else(|| "lease is no longer active".into()),
            ));
        }
        if self.expire_locked(&mut inner) {
            return Err(LeaseError::Lost(
                inner
                    .last_error
                    .clone()
                    .unwrap_or_else(|| "lease expired".into()),
            ));
        }
        let sequence = inner.next_sequence;
        inner.next_sequence = sequence.checked_add(1).ok_or(LeaseError::SequenceOverflow)?;
        let token = match &inner.token {
            Some(token) => token.clone(),
            None => {
                inner.state = LeaseState::Lost;
                inner.last_error = Some("lease token was cleared".into());
                return Err(LeaseError::Lost("lease token was cleared".into()));
            }
        };
        let sent_at = Instant::now();
        inner.last_attempt = sent_at;
        if event == "heartbeat" {
            inner.last_heartbeat_attempt = sent_at;
        }
        let session_id = inner.session_id.clone();
        let generation = inner.generation;
        let previous_renewal = inner.last_renewed;
        let remaining = self
            .config
            .ttl
            .checked_sub(previous_renewal.elapsed())
            .unwrap_or(Duration::ZERO);
        let mut timeout = remaining.max(Duration::from_millis(1));
        if let Some(cap) = timeout_cap {
            timeout = timeout.min(cap.max(Duration::from_millis(1)));
        }
        drop(inner);

        // Network I/O happens without holding the state lock so expiry and
        // invalidation remain observable while a response is blocked/late.
        let result = self.api.send_playback_event_with_timeout(
            &session_id,
            generation,
            &token,
            sequence,
            event,
            position_ms,
            timeout,
        );

        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match inner.state {
            LeaseState::Active => {}
            LeaseState::Lost => {
                return Err(LeaseError::Lost(
                    inner
                        .last_error
                        .clone()
                        .unwrap_or_else(|| "lease was lost while request was in flight".into()),
                ));
            }
            LeaseState::Closed => return Err(LeaseError::AlreadyClosed),
        }
        let expired_before_response = previous_renewal.elapsed() >= self.config.ttl;
        match result {
            Ok(response) => {
                let state_text = response.state_text();
                inner.last_server_state = Some(state_text.clone());
                if response.generation != inner.generation || response.sequence != sequence {
                    let reason = format!(
                        "lease response generation/sequence mismatch (got {}/{}, expected {}/{})",
                        response.generation, response.sequence, inner.generation, sequence
                    );
                    inner.state = LeaseState::Lost;
                    inner.token = None;
                    inner.last_error = Some(reason.clone());
                    return Err(LeaseError::Lost(reason));
                }
                let normalized = state_text.to_ascii_lowercase();
                // The controller treats ended/failed/closed/lost as terminal
                // release events. ended/failed/closed release cleanly; lost
                // marks the lease lost. A non-terminal event whose response
                // reports a terminal state means another path released it.
                let event_is_terminal = matches!(event, "ended" | "failed" | "closed" | "lost");
                let state_is_terminal = matches!(
                    normalized.as_str(),
                    "closed"
                        | "lost"
                        | "released"
                        | "expired"
                        | "revoked"
                        | "terminated"
                        | "ended"
                        | "failed"
                );
                if event_is_terminal {
                    if event == "lost" || normalized == "lost" {
                        inner.state = LeaseState::Lost;
                        inner.last_error = Some("controller reported lease state 'lost'".into());
                    } else {
                        inner.state = LeaseState::Closed;
                    }
                    inner.token = None;
                    inner.consecutive_failures = 0;
                    return Ok(response);
                }
                if state_is_terminal {
                    let reason = format!("controller reported lease state '{state_text}'");
                    inner.state = LeaseState::Lost;
                    inner.token = None;
                    inner.last_error = Some(reason.clone());
                    return Err(LeaseError::Lost(reason));
                }
                // A response that is processed after the lease's conservative
                // expiry must never renew or authorize playback.
                if expired_before_response || previous_renewal.elapsed() >= self.config.ttl {
                    let reason = format!(
                        "playback lease expired before '{event}' response could be processed"
                    );
                    inner.state = LeaseState::Lost;
                    inner.token = None;
                    inner.last_error = Some(reason.clone());
                    return Err(LeaseError::Lost(reason));
                }
                // Only heartbeat renews the TTL, conservatively anchored at
                // the request send time rather than response receive time.
                if event == "heartbeat" {
                    inner.last_renewed = previous_renewal.max(sent_at);
                }
                inner.consecutive_failures = 0;
                inner.last_error = None;
                Ok(response)
            }
            Err(error) => {
                let reason = error.to_string();
                let rejected = matches!(
                    error.status(),
                    Some(400 | 401 | 403 | 404 | 409 | 410 | 422)
                );
                let expired = expired_before_response
                    || previous_renewal.elapsed() >= self.config.ttl
                    || sent_at.elapsed() >= self.config.ttl;
                if event == "lost" {
                    inner.state = LeaseState::Lost;
                    inner.token = None;
                    inner.last_error = Some(reason);
                    return Err(LeaseError::Api(error));
                }
                if event == "closed" {
                    // Any failed close (rejected, expired, 5xx, timeout or
                    // transport ambiguity) is unconfirmed. Never claim Closed:
                    // callers must not persist a final progress snapshot after
                    // an unconfirmed release.
                    let message = if expired {
                        "playback lease expired before 'closed' could be confirmed".to_string()
                    } else {
                        format!("playback lease close was not confirmed: {reason}")
                    };
                    inner.state = LeaseState::Lost;
                    inner.token = None;
                    inner.last_error = Some(message.clone());
                    return Err(LeaseError::Lost(message));
                }
                inner.last_error = Some(reason.clone());
                inner.consecutive_failures = inner.consecutive_failures.saturating_add(1);
                let exhausted = rejected
                    || expired
                    || inner.consecutive_failures >= self.config.max_failures;
                if exhausted {
                    inner.state = LeaseState::Lost;
                    inner.token = None;
                    inner.last_error = Some(reason.clone());
                    Err(LeaseError::Lost(reason))
                } else {
                    Err(LeaseError::Api(error))
                }
            }
        }
    }

    /// Renew the lease. Heartbeat failures are tolerated up to the configured
    /// failure/TTL bound; beyond that the lease becomes lost.
    pub fn heartbeat(&self, position_ms: u64) -> Result<PlaybackEventResponse, LeaseError> {
        self.send_event("heartbeat", position_ms)
    }

    /// Send the final `closed` event and drop the token from memory. Returns
    /// Ok if the lease was already closed or lost.
    pub fn close(&self, position_ms: u64) -> Result<(), LeaseError> {
        let _dispatch = self.dispatch.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            match inner.state {
                LeaseState::Closed | LeaseState::Lost => return Ok(()),
                LeaseState::Active => {}
            }
            if self.expire_locked(&mut inner) {
                return Ok(());
            }
        }
        let result = self.send_under_dispatch("closed", position_ms, None);
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.state == LeaseState::Active {
            let message = "playback lease close was not confirmed".to_string();
            inner.state = LeaseState::Lost;
            inner.token = None;
            inner.last_error = Some(message.clone());
            return Err(LeaseError::Lost(message));
        }
        result.map(|_| ()).map_err(|err| match err {
            LeaseError::Lost(reason) => LeaseError::Lost(reason),
            other => other,
        })
    }

    /// Notify the owner that the lease was lost (for example a local
    /// heartbeat expiry or an immediate transport rejection).
    pub fn report_lost(&self, position_ms: u64) {
        let _dispatch = self.dispatch.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            self.expire_locked(&mut inner);
            if inner.state != LeaseState::Active {
                return;
            }
        }
        let _ = self.send_under_dispatch(
            "lost",
            position_ms,
            Some(Duration::from_secs(2)),
        );
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.state == LeaseState::Active {
            inner.state = LeaseState::Lost;
            inner.token = None;
            inner.last_error = Some("playback lease marked lost locally".into());
        }
    }

    pub fn mark_lost(&self, reason: impl Into<String>) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.state = LeaseState::Lost;
        inner.token = None;
        inner.last_error = Some(reason.into());
    }

    /// Expire the lease locally when no successful heartbeat exchange has
    /// happened within the TTL window, measured conservatively from send time.
    /// Returns true when the lease is lost.
    pub fn check_ttl(&self) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.expire_locked(&mut inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::ApiClient;

    #[test]
    fn defaults_match_service_lease_contract() {
        let config = LeaseConfig::default();
        assert_eq!(config.heartbeat_interval, Duration::from_secs(20));
        assert_eq!(config.ttl, Duration::from_secs(60));
    }

    #[test]
    fn lease_error_display_has_no_secret_placeholder_leak() {
        let err = LeaseError::Lost("expired".into());
        assert!(err.to_string().contains("expired"));
    }

    #[test]
    fn api_client_requires_valid_origin() {
        assert!(ApiClient::new("ftp://example.invalid", None).is_err());
        assert!(ApiClient::new("https://user:pass@example.invalid", None).is_err());
        let client = ApiClient::new("http://127.0.0.1:9", None).unwrap();
        assert_eq!(client.origin(), "http://127.0.0.1:9");
        assert!(ApiClient::new("http://localhost:7382", None).is_ok());
        assert!(ApiClient::new("http://[::1]:7382", None).is_ok());
        assert!(ApiClient::new("http://0.0.0.0:7382", None).is_err());
        assert!(ApiClient::new("http://192.168.1.10:7382", None).is_err());
        assert!(ApiClient::new("http://controller.lan:7382", None).is_err());
        assert!(ApiClient::new("https://controller.example", None).is_ok());
        assert!(client.media_path_only("http://other.example/api/v1/media/hls/x").is_err());
        assert!(client
            .media_path_only("https://evil.example/api/v1/media/offers/x/content")
            .is_err());
        assert!(client.media_path_only("/api/v1/media/offers/x/../secret").is_err());
        assert!(client.media_path_only("//evil.example/api/v1/media/hls/x").is_err());
        assert!(client
            .media_path_only("http://127.0.0.1:9/api/v1/media/offers/x/content")
            .is_ok());
    }
}
