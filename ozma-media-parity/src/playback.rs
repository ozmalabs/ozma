// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Typed playback lifecycle wire records and an isolated Rust model of the
//! Python `controller/media_playback.py` process-local owner registry.
//!
//! This is a parity/reference model only: it does not serve HTTP, persist to
//! disk, talk to providers, or replace a production worker. The differential
//! tests compare its normalized trace output against the Python reference.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::wire::strict_parse;

pub const LEASE_TTL_SECONDS: f64 = 60.0;
pub const MAX_SESSIONS: usize = 4096;
pub const MAX_IDENTIFIER_LENGTH: usize = 256;
pub const MAX_LEASE_TOKEN_LENGTH: usize = 512;
pub const MAX_SEQUENCE: u64 = (1 << 63) - 1;
pub const MAX_POSITION_MS: u64 = (1 << 53) - 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackEvent {
    Playing,
    Paused,
    Seeked,
    Ended,
    Failed,
    Heartbeat,
    Closed,
    Lost,
}

impl PlaybackEvent {
    pub const ALL: [PlaybackEvent; 8] = [
        PlaybackEvent::Playing,
        PlaybackEvent::Paused,
        PlaybackEvent::Seeked,
        PlaybackEvent::Ended,
        PlaybackEvent::Failed,
        PlaybackEvent::Heartbeat,
        PlaybackEvent::Closed,
        PlaybackEvent::Lost,
    ];

    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            PlaybackEvent::Ended
                | PlaybackEvent::Failed
                | PlaybackEvent::Closed
                | PlaybackEvent::Lost
        )
    }

    pub const fn observed_state(self) -> Option<PlaybackState> {
        Some(match self {
            PlaybackEvent::Playing => PlaybackState::Playing,
            PlaybackEvent::Paused => PlaybackState::Paused,
            PlaybackEvent::Ended => PlaybackState::Ended,
            PlaybackEvent::Failed => PlaybackState::Failed,
            PlaybackEvent::Closed => PlaybackState::Closed,
            PlaybackEvent::Lost => PlaybackState::Lost,
            PlaybackEvent::Seeked | PlaybackEvent::Heartbeat => return None,
        })
    }

    pub fn from_wire(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|event| {
            serde_json::to_value(event)
                .ok()
                .and_then(|v| v.as_str().map(|s| s == value))
                .unwrap_or(false)
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackState {
    Opening,
    Playing,
    Paused,
    Closed,
    Lost,
    Ended,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackErrorKind {
    Validation,
    NotFound,
    Forbidden,
    Conflict,
    Unavailable,
}

impl PlaybackErrorKind {
    pub const fn status_code(self) -> u16 {
        match self {
            PlaybackErrorKind::Validation => 422,
            PlaybackErrorKind::NotFound => 404,
            PlaybackErrorKind::Forbidden => 403,
            PlaybackErrorKind::Conflict => 409,
            PlaybackErrorKind::Unavailable => 503,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaybackError {
    pub kind: PlaybackErrorKind,
    pub message: String,
}

impl PlaybackError {
    pub fn validation(message: impl Into<String>) -> Self {
        Self {
            kind: PlaybackErrorKind::Validation,
            message: message.into(),
        }
    }

    pub fn not_found() -> Self {
        Self {
            kind: PlaybackErrorKind::NotFound,
            message: "Playback session is unavailable".to_string(),
        }
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self {
            kind: PlaybackErrorKind::Forbidden,
            message: message.into(),
        }
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self {
            kind: PlaybackErrorKind::Conflict,
            message: message.into(),
        }
    }

    pub fn unavailable(message: impl Into<String>) -> Self {
        Self {
            kind: PlaybackErrorKind::Unavailable,
            message: message.into(),
        }
    }

    pub const fn status_code(&self) -> u16 {
        self.kind.status_code()
    }
}

impl fmt::Display for PlaybackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for PlaybackError {}

/// Request body of `POST /api/v1/media/playback/open`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlaybackOpenRequest {
    pub offer_id: String,
    pub owner_id: String,
    pub encoder_id: String,
    pub destination_id: String,
}

/// Response body of `POST /api/v1/media/playback/open`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlaybackOpenResponse {
    pub session_id: String,
    pub generation: u64,
    pub lease_token: String,
}

impl fmt::Debug for PlaybackOpenResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlaybackOpenResponse")
            .field("session_id", &self.session_id)
            .field("generation", &self.generation)
            .field("lease_token", &"<redacted>")
            .finish()
    }
}

impl PlaybackOpenRequest {
    pub fn validate(&self) -> Result<(), PlaybackError> {
        validate_identifier(&self.offer_id, "offer_id")?;
        validate_identifier(&self.owner_id, "owner_id")?;
        validate_identifier(&self.encoder_id, "encoder_id")?;
        validate_identifier(&self.destination_id, "destination_id")?;
        Ok(())
    }
}

/// Request body of `POST /api/v1/media/playback/event`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlaybackEventRequest {
    pub session_id: String,
    pub generation: u64,
    pub lease_token: String,
    pub sequence: u64,
    pub event: PlaybackEvent,
    pub position_ms: u64,
}

impl fmt::Debug for PlaybackEventRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlaybackEventRequest")
            .field("session_id", &self.session_id)
            .field("generation", &self.generation)
            .field("lease_token", &"<redacted>")
            .field("sequence", &self.sequence)
            .field("event", &self.event)
            .field("position_ms", &self.position_ms)
            .finish()
    }
}

impl PlaybackEventRequest {
    pub fn validate(&self) -> Result<(), PlaybackError> {
        validate_identifier(&self.session_id, "session_id")?;
        validate_generation(self.generation)?;
        validate_lease_token(&self.lease_token)?;
        validate_sequence(self.sequence)?;
        validate_position_ms(self.position_ms)?;
        Ok(())
    }
}

/// Response body of `POST /api/v1/media/playback/event`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlaybackEventResponse {
    pub state: PlaybackState,
    pub generation: u64,
    pub sequence: u64,
}

/// Observed state returned by `GET /api/v1/media/playback` (never the lease
/// token or its digest).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlaybackObservedState {
    pub session_id: String,
    pub offer_id: String,
    pub owner_id: String,
    pub encoder_id: String,
    pub destination_id: String,
    pub state: PlaybackState,
    pub generation: u64,
    pub sequence: u64,
    pub position_ms: u64,
    pub active: bool,
    pub expired: bool,
}

impl PlaybackObservedState {
    pub fn event_response(&self) -> PlaybackEventResponse {
        PlaybackEventResponse {
            state: self.state,
            generation: self.generation,
            sequence: self.sequence,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenedPlaybackSession {
    pub session_id: String,
    pub generation: u64,
    pub lease_token: String,
}

impl From<OpenedPlaybackSession> for PlaybackOpenResponse {
    fn from(value: OpenedPlaybackSession) -> Self {
        Self {
            session_id: value.session_id,
            generation: value.generation,
            lease_token: value.lease_token,
        }
    }
}

fn has_forbidden_characters(value: &str) -> bool {
    value.chars().any(|ch| {
        (ch as u32) < 32 || (ch as u32) == 127 || (0xD800..=0xDFFF).contains(&(ch as u32))
    })
}

pub fn validate_identifier(value: &str, name: &str) -> Result<(), PlaybackError> {
    if value.is_empty()
        || value.chars().count() > MAX_IDENTIFIER_LENGTH
        || value.trim().is_empty()
        || has_forbidden_characters(value)
    {
        return Err(PlaybackError::validation(format!("{name} is invalid")));
    }
    Ok(())
}

pub fn validate_lease_token(value: &str) -> Result<(), PlaybackError> {
    if value.is_empty()
        || value.chars().count() > MAX_LEASE_TOKEN_LENGTH
        || has_forbidden_characters(value)
    {
        return Err(PlaybackError::validation("lease_token is invalid"));
    }
    Ok(())
}

pub fn validate_generation(value: u64) -> Result<(), PlaybackError> {
    if !(1..=MAX_SEQUENCE).contains(&value) {
        return Err(PlaybackError::validation("generation is invalid"));
    }
    Ok(())
}

pub fn validate_sequence(value: u64) -> Result<(), PlaybackError> {
    if !(1..=MAX_SEQUENCE).contains(&value) {
        return Err(PlaybackError::validation("sequence is invalid"));
    }
    Ok(())
}

pub fn validate_position_ms(value: u64) -> Result<(), PlaybackError> {
    if value > MAX_POSITION_MS {
        return Err(PlaybackError::validation("position_ms is invalid"));
    }
    Ok(())
}

/// Strict JSON value -> positive integer for the trace driver. Booleans,
/// strings, fractions, negatives and out-of-range values are rejected with
/// the same field message as the Python validators.
pub fn value_as_u64(value: &Value, name: &str) -> Result<u64, PlaybackError> {
    match value {
        Value::Number(number) => number
            .as_u64()
            .ok_or_else(|| PlaybackError::validation(format!("{name} is invalid"))),
        _ => Err(PlaybackError::validation(format!("{name} is invalid"))),
    }
}

pub fn value_as_identifier(value: &Value, name: &str) -> Result<String, PlaybackError> {
    let Some(text) = value.as_str() else {
        return Err(PlaybackError::validation(format!("{name} is invalid")));
    };
    validate_identifier(text, name)?;
    Ok(text.to_string())
}

pub fn value_as_lease_token(value: &Value) -> Result<String, PlaybackError> {
    let Some(text) = value.as_str() else {
        return Err(PlaybackError::validation("lease_token is invalid"));
    };
    validate_lease_token(text)?;
    Ok(text.to_string())
}

pub fn value_as_event(value: &Value) -> Result<PlaybackEvent, PlaybackError> {
    let Some(text) = value.as_str() else {
        return Err(PlaybackError::validation("event is invalid"));
    };
    PlaybackEvent::from_wire(text).ok_or_else(|| PlaybackError::validation("event is invalid"))
}

fn exact_object_keys<'a>(
    value: &'a Value,
    expected: &[&str],
) -> Result<&'a serde_json::Map<String, Value>, PlaybackError> {
    let Some(map) = value.as_object() else {
        return Err(PlaybackError::validation(
            "Playback request fields are invalid",
        ));
    };
    if map.len() != expected.len() || !expected.iter().all(|key| map.contains_key(*key)) {
        return Err(PlaybackError::validation(
            "Playback request fields are invalid",
        ));
    }
    Ok(map)
}

/// Parse and validate an open request with the same strict JSON, exact-key
/// and field-validation boundary as the Python route.
pub fn parse_playback_open_request(text: &str) -> Result<PlaybackOpenRequest, PlaybackError> {
    let value = strict_parse(text)
        .map_err(|_| PlaybackError::validation("Playback request body is invalid"))?;
    let map = exact_object_keys(
        &value,
        &["offer_id", "owner_id", "encoder_id", "destination_id"],
    )?;
    let offer_id = value_as_identifier(&map["offer_id"], "offer_id")?;
    let owner_id = value_as_identifier(&map["owner_id"], "owner_id")?;
    let encoder_id = value_as_identifier(&map["encoder_id"], "encoder_id")?;
    let destination_id = value_as_identifier(&map["destination_id"], "destination_id")?;
    Ok(PlaybackOpenRequest {
        offer_id,
        owner_id,
        encoder_id,
        destination_id,
    })
}

/// Parse and validate an event request with the same strict JSON, exact-key
/// and field-validation order as the Python route.
pub fn parse_playback_event_request(text: &str) -> Result<PlaybackEventRequest, PlaybackError> {
    let value = strict_parse(text)
        .map_err(|_| PlaybackError::validation("Playback request body is invalid"))?;
    let map = exact_object_keys(
        &value,
        &[
            "session_id",
            "generation",
            "lease_token",
            "sequence",
            "event",
            "position_ms",
        ],
    )?;
    let session_id = value_as_identifier(&map["session_id"], "session_id")?;
    let generation = value_as_u64(&map["generation"], "generation")?;
    validate_generation(generation)?;
    let lease_token = value_as_lease_token(&map["lease_token"])?;
    let sequence = value_as_u64(&map["sequence"], "sequence")?;
    validate_sequence(sequence)?;
    let event = value_as_event(&map["event"])?;
    let position_ms = value_as_u64(&map["position_ms"], "position_ms")?;
    validate_position_ms(position_ms)?;
    Ok(PlaybackEventRequest {
        session_id,
        generation,
        lease_token,
        sequence,
        event,
        position_ms,
    })
}

#[derive(Debug, Clone)]
struct PlaybackLease {
    session_id: String,
    generation: u64,
    lease_token: String,
    principal_scope: String,
    principal_user_id: String,
    offer_id: String,
    owner_id: String,
    encoder_id: String,
    destination_id: String,
    state: PlaybackState,
    last_sequence: Option<u64>,
    position_ms: u64,
    active: bool,
    expired: bool,
    invalidated: bool,
    created_at: f64,
    updated_at: f64,
    expires_at: f64,
}

type OwnerKey = (String, String, String);

/// Process-local playback owner registry mirroring the Python reference.
pub struct PlaybackOwnerRegistry {
    ttl_seconds: f64,
    max_sessions: usize,
    clock: Arc<dyn Fn() -> f64 + Send + Sync>,
    sessions: HashMap<String, PlaybackLease>,
    active_by_owner: HashMap<OwnerKey, String>,
    generation: u64,
    id_counter: u64,
}

fn system_clock() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs_f64())
        .unwrap_or(0.0)
}

impl Default for PlaybackOwnerRegistry {
    fn default() -> Self {
        Self::with_clock(LEASE_TTL_SECONDS, MAX_SESSIONS, Arc::new(system_clock))
            .expect("default playback registry parameters are valid")
    }
}

impl PlaybackOwnerRegistry {
    pub fn with_clock(
        ttl_seconds: f64,
        max_sessions: usize,
        clock: Arc<dyn Fn() -> f64 + Send + Sync>,
    ) -> Result<Self, PlaybackError> {
        if !ttl_seconds.is_finite() || ttl_seconds <= 0.0 || ttl_seconds > LEASE_TTL_SECONDS {
            return Err(PlaybackError::validation(
                "Playback lease TTL must be greater than zero and at most 60 seconds.",
            ));
        }
        if max_sessions == 0 {
            return Err(PlaybackError::validation(
                "Playback session capacity must be a positive integer.",
            ));
        }
        Ok(Self {
            ttl_seconds,
            max_sessions,
            clock,
            sessions: HashMap::new(),
            active_by_owner: HashMap::new(),
            generation: 0,
            id_counter: 0,
        })
    }

    fn now(&self) -> f64 {
        (self.clock)()
    }

    fn refresh_lease(
        sessions: &mut HashMap<String, PlaybackLease>,
        active_by_owner: &mut HashMap<OwnerKey, String>,
        session_id: &str,
        now: f64,
    ) {
        if let Some(lease) = sessions.get_mut(session_id) {
            if !lease.expired && lease.expires_at <= now {
                lease.expired = true;
                lease.active = false;
                let key = (
                    lease.principal_scope.clone(),
                    lease.principal_user_id.clone(),
                    lease.owner_id.clone(),
                );
                if active_by_owner
                    .get(&key)
                    .is_some_and(|id| id == &lease.session_id)
                {
                    active_by_owner.remove(&key);
                }
            }
        }
    }

    fn expire_all(&mut self, now: f64) {
        let ids: Vec<String> = self.sessions.keys().cloned().collect();
        for id in ids {
            Self::refresh_lease(&mut self.sessions, &mut self.active_by_owner, &id, now);
        }
    }

    fn ensure_capacity(&mut self, now: f64) -> Result<(), PlaybackError> {
        self.expire_all(now);
        if self.sessions.len() < self.max_sessions {
            return Ok(());
        }
        let mut inactive: Vec<(f64, f64, String)> = self
            .sessions
            .values()
            .filter(|lease| !lease.active)
            .map(|lease| (lease.updated_at, lease.created_at, lease.session_id.clone()))
            .collect();
        inactive.sort_by(|a, b| {
            a.0.total_cmp(&b.0)
                .then_with(|| a.1.total_cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
        });
        for (_, _, session_id) in inactive {
            self.sessions.remove(&session_id);
            if self.sessions.len() < self.max_sessions {
                return Ok(());
            }
        }
        Err(PlaybackError::unavailable(
            "Playback session capacity is exhausted",
        ))
    }

    fn new_opaque_id(&mut self) -> String {
        loop {
            self.id_counter = self.id_counter.wrapping_add(1);
            let mixed = self
                .id_counter
                .wrapping_mul(0x9E37_79B9_7F4A_7C15)
                .rotate_left(17)
                ^ 0x5EED_5A17_C0DE_0001;
            let candidate = format!(
                "sid-{mixed:016x}-{:016x}-{:016x}",
                self.id_counter,
                mixed.rotate_right(11)
            );
            if !self.sessions.contains_key(&candidate) {
                return candidate;
            }
        }
    }

    fn new_lease_token(&mut self) -> String {
        self.id_counter = self.id_counter.wrapping_add(1);
        let mixed = self
            .id_counter
            .wrapping_mul(0xD1B5_4A32_D192_ED03)
            .rotate_left(29)
            ^ 0xA5A5_5A5A_1234_5678;
        format!(
            "lease-{mixed:016x}-{:016x}-{:016x}-{:016x}",
            self.id_counter,
            mixed.rotate_right(13),
            mixed.rotate_right(31)
        )
    }

    pub fn open_session(
        &mut self,
        principal_scope: &str,
        principal_user_id: &str,
        offer_id: &str,
        owner_id: &str,
        encoder_id: &str,
        destination_id: &str,
    ) -> Result<OpenedPlaybackSession, PlaybackError> {
        validate_identifier(principal_scope, "principal_scope")?;
        validate_identifier(principal_user_id, "principal_user_id")?;
        validate_identifier(offer_id, "offer_id")?;
        validate_identifier(owner_id, "owner_id")?;
        validate_identifier(encoder_id, "encoder_id")?;
        validate_identifier(destination_id, "destination_id")?;

        let now = self.now();
        self.expire_all(now);
        let owner_key = (
            principal_scope.to_string(),
            principal_user_id.to_string(),
            owner_id.to_string(),
        );
        if let Some(active_id) = self.active_by_owner.get(&owner_key).cloned() {
            if let Some(active) = self.sessions.get(&active_id) {
                if active.active && !active.expired && active.expires_at > now {
                    return Err(PlaybackError::conflict(
                        "Playback owner already has an active writer",
                    ));
                }
            }
            self.active_by_owner.remove(&owner_key);
        }

        self.ensure_capacity(now)?;
        let generation = self.generation + 1;
        let session_id = self.new_opaque_id();
        let lease_token = self.new_lease_token();
        let lease = PlaybackLease {
            session_id: session_id.clone(),
            generation,
            lease_token: lease_token.clone(),
            principal_scope: principal_scope.to_string(),
            principal_user_id: principal_user_id.to_string(),
            offer_id: offer_id.to_string(),
            owner_id: owner_id.to_string(),
            encoder_id: encoder_id.to_string(),
            destination_id: destination_id.to_string(),
            state: PlaybackState::Opening,
            last_sequence: None,
            position_ms: 0,
            active: true,
            expired: false,
            invalidated: false,
            created_at: now,
            updated_at: now,
            expires_at: now + self.ttl_seconds,
        };
        self.sessions.insert(session_id.clone(), lease);
        self.active_by_owner.insert(owner_key, session_id.clone());
        self.generation = generation;
        Ok(OpenedPlaybackSession {
            session_id,
            generation,
            lease_token,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_event(
        &mut self,
        principal_scope: &str,
        principal_user_id: &str,
        session_id: &str,
        generation: u64,
        lease_token: &str,
        sequence: u64,
        event: PlaybackEvent,
        position_ms: u64,
    ) -> Result<PlaybackObservedState, PlaybackError> {
        validate_identifier(principal_scope, "principal_scope")?;
        validate_identifier(principal_user_id, "principal_user_id")?;
        validate_identifier(session_id, "session_id")?;
        validate_generation(generation)?;
        validate_lease_token(lease_token)?;
        validate_sequence(sequence)?;
        validate_position_ms(position_ms)?;

        let now = self.now();
        {
            let Some(lease) = self.sessions.get(session_id) else {
                return Err(PlaybackError::not_found());
            };
            if lease.principal_scope != principal_scope
                || lease.principal_user_id != principal_user_id
            {
                return Err(PlaybackError::not_found());
            }
            if lease.lease_token != lease_token {
                return Err(PlaybackError::forbidden("Playback lease is invalid"));
            }
            if generation != lease.generation {
                return Err(PlaybackError::conflict(
                    "Playback session generation is stale",
                ));
            }
        }
        Self::refresh_lease(
            &mut self.sessions,
            &mut self.active_by_owner,
            session_id,
            now,
        );
        let owner_key = (
            principal_scope.to_string(),
            principal_user_id.to_string(),
            self.sessions
                .get(session_id)
                .map(|lease| lease.owner_id.clone())
                .unwrap_or_default(),
        );
        let should_release;
        let snapshot;
        {
            let Some(lease) = self.sessions.get_mut(session_id) else {
                return Err(PlaybackError::not_found());
            };
            if lease.expired {
                return Err(PlaybackError::conflict("Playback lease has expired"));
            }
            if !lease.active {
                return Err(PlaybackError::conflict(
                    "Playback session is no longer active",
                ));
            }
            if lease.last_sequence.is_some_and(|last| sequence <= last) {
                return Err(PlaybackError::conflict("Playback event sequence is stale"));
            }
            lease.last_sequence = Some(sequence);
            lease.updated_at = now;
            match event {
                PlaybackEvent::Heartbeat => {
                    lease.expires_at = now + self.ttl_seconds;
                }
                PlaybackEvent::Seeked => {
                    lease.position_ms = position_ms;
                }
                _ => {
                    lease.position_ms = position_ms;
                    if let Some(state) = event.observed_state() {
                        lease.state = state;
                    }
                    if event.is_terminal() {
                        lease.active = false;
                    }
                }
            }
            should_release = !lease.active;
            snapshot = Self::snapshot(lease);
        }
        if should_release
            && self
                .active_by_owner
                .get(&owner_key)
                .is_some_and(|id| id == session_id)
        {
            self.active_by_owner.remove(&owner_key);
        }
        Ok(snapshot)
    }

    pub fn read_session(
        &self,
        principal_scope: &str,
        principal_user_id: &str,
        session_id: &str,
    ) -> Result<PlaybackObservedState, PlaybackError> {
        validate_identifier(principal_scope, "principal_scope")?;
        validate_identifier(principal_user_id, "principal_user_id")?;
        validate_identifier(session_id, "session_id")?;
        let now = self.now();
        // Read-only refresh of expiry state. The event loop's mutation rule
        // is mirrored without needing shared mutability.
        let Some(lease) = self.sessions.get(session_id) else {
            return Err(PlaybackError::not_found());
        };
        if lease.principal_scope != principal_scope || lease.principal_user_id != principal_user_id
        {
            return Err(PlaybackError::not_found());
        }
        let expired = lease.expired || lease.expires_at <= now;
        if expired {
            return Err(PlaybackError::conflict("Playback session has expired"));
        }
        if lease.invalidated {
            return Err(PlaybackError::conflict(
                "Playback session is no longer active",
            ));
        }
        let mut snapshot = Self::snapshot(lease);
        snapshot.expired = expired;
        Ok(snapshot)
    }

    pub fn invalidate_session(
        &mut self,
        principal_scope: &str,
        principal_user_id: &str,
        session_id: &str,
        generation: Option<u64>,
        lease_token: Option<&str>,
    ) -> Result<bool, PlaybackError> {
        validate_identifier(principal_scope, "principal_scope")?;
        validate_identifier(principal_user_id, "principal_user_id")?;
        validate_identifier(session_id, "session_id")?;
        if let Some(generation) = generation {
            validate_generation(generation)?;
        }
        if let Some(token) = lease_token {
            validate_lease_token(token)?;
        }
        let now = self.now();
        {
            let Some(lease) = self.sessions.get(session_id) else {
                return Ok(false);
            };
            if lease.principal_scope != principal_scope
                || lease.principal_user_id != principal_user_id
            {
                return Ok(false);
            }
            if generation.is_some_and(|generation| lease.generation != generation) {
                return Ok(false);
            }
            if lease_token.is_some_and(|token| lease.lease_token != token) {
                return Ok(false);
            }
        }
        Self::refresh_lease(
            &mut self.sessions,
            &mut self.active_by_owner,
            session_id,
            now,
        );
        let owner_key;
        {
            let Some(lease) = self.sessions.get_mut(session_id) else {
                return Ok(false);
            };
            lease.active = false;
            lease.invalidated = true;
            owner_key = (
                lease.principal_scope.clone(),
                lease.principal_user_id.clone(),
                lease.owner_id.clone(),
            );
        }
        if self
            .active_by_owner
            .get(&owner_key)
            .is_some_and(|id| id == session_id)
        {
            self.active_by_owner.remove(&owner_key);
        }
        Ok(true)
    }

    fn snapshot(lease: &PlaybackLease) -> PlaybackObservedState {
        PlaybackObservedState {
            session_id: lease.session_id.clone(),
            offer_id: lease.offer_id.clone(),
            owner_id: lease.owner_id.clone(),
            encoder_id: lease.encoder_id.clone(),
            destination_id: lease.destination_id.clone(),
            state: lease.state,
            generation: lease.generation,
            sequence: lease.last_sequence.unwrap_or(0),
            position_ms: lease.position_ms,
            active: lease.active,
            expired: lease.expired,
        }
    }
}
