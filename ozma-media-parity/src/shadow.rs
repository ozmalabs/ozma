// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Offline, read-only shadow qualification projection for the Python media
//! playback/session and progress GET routes.
//!
//! This module models only the read projection of
//! `GET /api/v1/media/continue-watching`, `GET /api/v1/media/playback` and
//! `GET /api/v1/media/progress` from an independent, sanitized point-in-time
//! snapshot. It is deliberately not
//! `R-media.impl`, not a controller worker and not production wiring. The
//! integration test attaches a test-only worker implementing this projection
//! to the real `ozma-capability` host at negotiated ABI 1.6.
//!
//! The projection follows the observable Python reference rules in
//! `controller/api.py`, `controller/media_index.py` and
//! `controller/media_playback.py` for the fixture subdomain covered here:
//! authenticated named JWT viewer bound to one media principal, fresh catalog
//! identity, active `playback.read` grant, selected offer evidence, bounded
//! continue-watching ordering, observed session state without lease tokens,
//! native playback progress and fresh Jellyfin provider progress. It does not
//! model writes, mutations, placement jobs, HLS, provider I/O, byte delivery,
//! real clock progression. The Unix worker can substitute a synthetic SQLite
//! reader for native progress (including continue-watching) or playback owner sessions.

#[cfg(unix)]
pub mod sqlite;

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const SHADOW_OBSERVATIONS_SCHEMA: &str = "org.ozma.media.shadow-read-observations/1";
pub const MAX_CONTINUE_WATCHING: usize = 20;
pub const MAX_OFFER_EVIDENCE_AGE_MS: i64 = 5 * 60 * 1000;
pub const MAX_IDENTIFIER_LENGTH: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShadowProvenance {
    pub generator: String,
    pub note: String,
    #[serde(default)]
    pub captured_at: Option<String>,
    #[serde(default)]
    pub source_sha256: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShadowObservationsFixture {
    pub schema: String,
    pub purpose: String,
    pub provenance: ShadowProvenance,
    pub scenarios: Vec<ShadowScenario>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShadowScenario {
    pub id: String,
    pub description: String,
    pub snapshot: ShadowSnapshot,
    pub observations: Vec<ShadowObservation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShadowObservation {
    pub id: String,
    pub request: ShadowRequest,
    pub response: ShadowObservedResponse,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShadowRequest {
    pub method: String,
    pub path: String,
    pub query: String,
    pub auth: Option<ShadowAuthDescriptor>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShadowAuthDescriptor {
    pub principal_kind: String,
    pub principal_id: String,
    pub scopes: Vec<String>,
    pub auth_method: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShadowObservedResponse {
    pub status: u16,
    pub cache_control: Option<String>,
    pub body: Value,
}

/// One sanitized point-in-time read-side state snapshot. It intentionally
/// contains no lease tokens, token digests, provider credentials, raw provider
/// payloads, request headers or expected HTTP responses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShadowSnapshot {
    pub viewer: ShadowViewerBinding,
    pub now_ms: i64,
    pub catalog_items: Vec<ShadowCatalogItem>,
    pub delivery_offers: Vec<ShadowDeliveryOffer>,
    pub offer_grants: Vec<ShadowOfferGrant>,
    pub progress: Vec<ShadowProgress>,
    pub playback_sessions: Vec<ShadowPlaybackSession>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShadowViewerBinding {
    pub principal_user_id: String,
    pub principal_scope: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShadowCatalogItem {
    pub provider: String,
    pub provider_item_id: String,
    pub principal_scope: String,
    pub title: String,
    pub media_type: String,
    pub work_id: String,
    pub edition_id: String,
    pub source_revision: String,
    pub freshness: String,
    /// Sanitized provider item observation time, needed only for provider
    /// playback progress projection.
    #[serde(default)]
    pub observed_at: Option<String>,
    /// Sanitized subset of provider `UserData` used by the read-only provider
    /// progress projection; absent when the provider had no usable `UserData`.
    #[serde(default)]
    pub provider_user_data: Option<ShadowProviderUserData>,
    /// Sanitized provider `RunTimeTicks`; non-positive values are ignored by
    /// the Python reference read.
    #[serde(default)]
    pub provider_runtime_ticks: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShadowProviderUserData {
    pub played: bool,
    #[serde(default)]
    pub position_ticks: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShadowDeliveryOffer {
    pub offer_id: String,
    pub work_id: String,
    pub edition_id: String,
    pub rendition_id: String,
    pub provider: String,
    pub provider_item_id: String,
    pub principal_scope: String,
    pub source_revision: String,
    pub readiness: String,
    pub observed_at_ms: i64,
    pub evidence_kind: Option<String>,
    pub evidence_source_revision: Option<String>,
    pub evidence_provider_item_id: Option<String>,
    pub evidence_content_sha256: Option<String>,
    pub evidence_destination_path_sha256: Option<String>,
    pub evidence_observed_at_ms: Option<i64>,
    /// SHA-256 of the canonical Python `DeliveryOffer.to_dict()` payload.
    pub offer_fingerprint: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShadowOfferGrant {
    pub grant_id: String,
    pub offer_id: String,
    pub principal_scope: String,
    pub permissions: Vec<String>,
    pub valid_from_ms: Option<i64>,
    pub valid_until_ms: Option<i64>,
    pub revoked_at_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShadowProgress {
    pub principal_scope: String,
    pub work_id: String,
    pub edition_id: String,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub watched: bool,
    pub updated_at: String,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShadowPlaybackSession {
    pub session_id: String,
    pub principal_scope: String,
    pub principal_user_id: String,
    pub offer_id: String,
    pub grant_id: Option<String>,
    /// Fingerprint of the offer bound into the owner lease at open time.
    pub offer_binding_fingerprint: String,
    pub owner_id: String,
    pub encoder_id: String,
    pub destination_id: String,
    pub state: String,
    pub generation: u64,
    pub sequence: u64,
    pub position_ms: u64,
    pub active: bool,
    pub expired: bool,
    pub invalidated: bool,
}

/// Caller identity derived from the core capability request context. Scope
/// semantics mirror controller `auth.has_scope` (admin implies all; write
/// alone does not satisfy read), not an expansion of write to read.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ShadowCallAuth {
    pub authenticated: bool,
    pub principal_kind: Option<String>,
    pub principal_id: Option<String>,
    pub auth_method: Option<String>,
    pub scopes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ShadowProjectedResponse {
    pub status: u16,
    pub cache_control: Option<String>,
    pub body: Value,
}

impl ShadowProjectedResponse {
    pub fn ok(body: Value) -> Self {
        Self {
            status: 200,
            cache_control: Some("no-store".to_string()),
            body,
        }
    }

    pub fn detail(status: u16, detail: &str) -> Self {
        Self {
            status,
            cache_control: None,
            body: json!({"detail": detail}),
        }
    }

    pub fn insufficient_scope() -> Self {
        Self {
            status: 403,
            cache_control: None,
            body: json!({
                "detail": {
                    "code": "insufficient_scope",
                    "message": "Scope 'read' required",
                }
            }),
        }
    }

    pub fn unauthenticated() -> Self {
        Self {
            status: 401,
            cache_control: None,
            body: json!({
                "error": "Authentication required",
                "auth_enabled": true,
            }),
        }
    }
}

fn is_hex_fingerprint(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.chars().count() <= MAX_IDENTIFIER_LENGTH
        && !value.trim().is_empty()
        && !value.chars().any(|ch| {
            let cp = ch as u32;
            cp < 32 || cp == 127 || (0xD800..=0xDFFF).contains(&cp)
        })
}

fn valid_token_text(value: &str) -> bool {
    !value.is_empty()
        && value.chars().count() <= MAX_IDENTIFIER_LENGTH
        && !value
            .chars()
            .any(|ch| (ch as u32) < 32 || (ch as u32) == 127)
}

/// Validate the sanitized snapshot's shapes and uniqueness before any
/// projection runs. This is intentionally fail-closed: mutated/malformed
/// snapshots cannot produce a fabricated 200 response.
pub fn validate_snapshot(snapshot: &ShadowSnapshot) -> Result<(), String> {
    if !valid_token_text(&snapshot.viewer.principal_user_id)
        || !valid_token_text(&snapshot.viewer.principal_scope)
    {
        return Err("snapshot viewer binding is invalid".to_string());
    }
    if snapshot.now_ms < 0 {
        return Err("snapshot now_ms must be non-negative".to_string());
    }

    let mut catalog_keys = HashSet::new();
    for item in &snapshot.catalog_items {
        for (what, value) in [
            ("provider", &item.provider),
            ("provider_item_id", &item.provider_item_id),
            ("principal_scope", &item.principal_scope),
            ("title", &item.title),
            ("media_type", &item.media_type),
            ("work_id", &item.work_id),
            ("edition_id", &item.edition_id),
            ("source_revision", &item.source_revision),
        ] {
            if !valid_token_text(value) {
                return Err(format!("catalog item {what} is invalid"));
            }
        }
        if !matches!(item.freshness.as_str(), "fresh" | "stale" | "unknown") {
            return Err(format!(
                "catalog item freshness is invalid: {}",
                item.freshness
            ));
        }
        if let Some(observed_at) = &item.observed_at {
            if !valid_token_text(observed_at) {
                return Err("catalog item observed_at is invalid".to_string());
            }
        }
        if item.provider_user_data.is_some()
            && item.observed_at.as_deref().is_none_or(str::is_empty)
        {
            return Err(
                "catalog item provider observed_at is required for provider progress".to_string(),
            );
        }
        if !catalog_keys.insert((
            item.provider.clone(),
            item.principal_scope.clone(),
            item.provider_item_id.clone(),
        )) {
            return Err("duplicate catalog item key".to_string());
        }
    }

    let mut offer_keys = HashSet::new();
    for offer in &snapshot.delivery_offers {
        for (what, value) in [
            ("offer_id", &offer.offer_id),
            ("work_id", &offer.work_id),
            ("edition_id", &offer.edition_id),
            ("rendition_id", &offer.rendition_id),
            ("provider", &offer.provider),
            ("provider_item_id", &offer.provider_item_id),
            ("principal_scope", &offer.principal_scope),
            ("source_revision", &offer.source_revision),
        ] {
            if !valid_token_text(value) {
                return Err(format!("delivery offer {what} is invalid"));
            }
        }
        if !matches!(
            offer.readiness.as_str(),
            "ready" | "activatable" | "starting" | "unavailable" | "unknown"
        ) {
            return Err(format!(
                "delivery offer readiness is invalid: {}",
                offer.readiness
            ));
        }
        if offer.observed_at_ms < 0 {
            return Err("delivery offer observed_at_ms must be non-negative".to_string());
        }
        if let Some(kind) = &offer.evidence_kind {
            if !matches!(
                kind.as_str(),
                "provider_playback_info"
                    | "destination_readback"
                    | "receiver_observed"
                    | "activation_estimate"
            ) {
                return Err(format!("delivery offer evidence kind is invalid: {kind}"));
            }
        }
        if offer.evidence_observed_at_ms.is_some_and(|value| value < 0) {
            return Err("delivery offer evidence timestamp must be non-negative".to_string());
        }
        if !is_hex_fingerprint(&offer.offer_fingerprint) {
            return Err("delivery offer fingerprint must be 64 lowercase hex".to_string());
        }
        if !offer_keys.insert((offer.principal_scope.clone(), offer.offer_id.clone())) {
            return Err("duplicate delivery offer key".to_string());
        }
    }

    let mut grant_keys = HashSet::new();
    for grant in &snapshot.offer_grants {
        for (what, value) in [
            ("grant_id", &grant.grant_id),
            ("offer_id", &grant.offer_id),
            ("principal_scope", &grant.principal_scope),
        ] {
            if !valid_token_text(value) {
                return Err(format!("offer grant {what} is invalid"));
            }
        }
        if grant.permissions.is_empty()
            || grant
                .permissions
                .iter()
                .any(|permission| !valid_token_text(permission))
        {
            return Err("offer grant permissions are invalid".to_string());
        }
        if grant
            .valid_from_ms
            .zip(grant.valid_until_ms)
            .is_some_and(|(from, until)| from >= until)
        {
            return Err("offer grant validity window must be positive".to_string());
        }
        if !grant_keys.insert((grant.principal_scope.clone(), grant.grant_id.clone())) {
            return Err("duplicate offer grant key".to_string());
        }
    }

    let mut progress_keys = HashSet::new();
    for progress in &snapshot.progress {
        for (what, value) in [
            ("principal_scope", &progress.principal_scope),
            ("work_id", &progress.work_id),
            ("edition_id", &progress.edition_id),
            ("updated_at", &progress.updated_at),
        ] {
            if !valid_token_text(value) {
                return Err(format!("progress {what} is invalid"));
            }
        }
        if progress.duration_ms == 0 || progress.position_ms > progress.duration_ms {
            return Err("progress position/duration is invalid".to_string());
        }
        if progress.updated_at_ms < 0 {
            return Err("progress updated_at_ms must be non-negative".to_string());
        }
        if !progress_keys.insert((
            progress.principal_scope.clone(),
            progress.work_id.clone(),
            progress.edition_id.clone(),
        )) {
            return Err("duplicate progress key".to_string());
        }
    }

    let mut session_keys = HashSet::new();
    for session in &snapshot.playback_sessions {
        for (what, value) in [
            ("session_id", &session.session_id),
            ("principal_scope", &session.principal_scope),
            ("principal_user_id", &session.principal_user_id),
            ("offer_id", &session.offer_id),
            ("owner_id", &session.owner_id),
            ("encoder_id", &session.encoder_id),
            ("destination_id", &session.destination_id),
        ] {
            if !valid_identifier(value) {
                return Err(format!("playback session {what} is invalid"));
            }
        }
        if let Some(grant_id) = &session.grant_id {
            if !valid_token_text(grant_id) {
                return Err("playback session grant_id is invalid".to_string());
            }
        }
        if !is_hex_fingerprint(&session.offer_binding_fingerprint) {
            return Err(
                "playback session binding fingerprint must be 64 lowercase hex".to_string(),
            );
        }
        if !matches!(
            session.state.as_str(),
            "opening" | "playing" | "paused" | "closed" | "lost" | "ended" | "failed"
        ) {
            return Err(format!(
                "playback session state is invalid: {}",
                session.state
            ));
        }
        if session.generation == 0
            || session.generation > i64::MAX as u64
            || session.sequence > i64::MAX as u64
            || session.position_ms > (1u64 << 53) - 1
        {
            return Err("playback session numeric state is invalid".to_string());
        }
        if !session_keys.insert(session.session_id.clone()) {
            return Err("duplicate playback session id".to_string());
        }
    }

    Ok(())
}

pub fn scope_allows_read(scopes: &[String]) -> bool {
    scopes
        .iter()
        .any(|scope| matches!(scope.as_str(), "read" | "admin"))
}

/// Shared auth/binding gate for the two media playback GET routes, mirroring
/// the controller's middleware + `_media_playback_context` order.
fn authorize_viewer(
    snapshot: &ShadowSnapshot,
    auth: &ShadowCallAuth,
) -> Result<(), ShadowProjectedResponse> {
    authorize_bound_viewer(
        snapshot,
        auth,
        "Media playback is not bound to this authenticated user",
    )
}

/// Shared auth/binding gate with the route-specific binding failure message.
fn authorize_bound_viewer(
    snapshot: &ShadowSnapshot,
    auth: &ShadowCallAuth,
    unbound_message: &str,
) -> Result<(), ShadowProjectedResponse> {
    if !auth.authenticated {
        return Err(ShadowProjectedResponse::unauthenticated());
    }
    if !scope_allows_read(&auth.scopes) {
        return Err(ShadowProjectedResponse::insufficient_scope());
    }
    let bound = auth.auth_method.as_deref() == Some("jwt")
        && auth.principal_kind.as_deref() == Some("user")
        && auth.principal_id.as_deref() == Some(snapshot.viewer.principal_user_id.as_str());
    if !bound {
        return Err(ShadowProjectedResponse::detail(403, unbound_message));
    }
    Ok(())
}

fn grant_allows_playback(
    grant: &ShadowOfferGrant,
    offer: &ShadowDeliveryOffer,
    scope: &str,
    now_ms: i64,
) -> bool {
    grant.offer_id == offer.offer_id
        && grant.principal_scope == scope
        && offer.principal_scope == scope
        && grant
            .permissions
            .iter()
            .any(|permission| permission == "playback.read")
        && grant.valid_from_ms.is_none_or(|from| now_ms >= from)
        && grant.valid_until_ms.is_none_or(|until| now_ms < until)
        && grant.revoked_at_ms.is_none_or(|revoked| now_ms < revoked)
}

fn placement_source_grant_is_active(offer_id: &str) -> bool {
    // This harness snapshots no placement jobs. Non-placement offers behave as
    // the Python check does; placement-prefixed offers fail closed.
    !offer_id.starts_with("placement:")
}

fn offer_evidence_is_current(
    snapshot: &ShadowSnapshot,
    offer: &ShadowDeliveryOffer,
    scope: &str,
    now_ms: i64,
) -> bool {
    let Some(evidence_observed_at) = offer.evidence_observed_at_ms else {
        return false;
    };
    let catalog_item = snapshot.catalog_items.iter().find(|item| {
        item.provider == offer.provider
            && item.principal_scope == scope
            && item.provider_item_id == offer.provider_item_id
    });
    let Some(catalog_item) = catalog_item else {
        return false;
    };
    let cutoff = now_ms - MAX_OFFER_EVIDENCE_AGE_MS;
    let fresh_observation = offer.provider == "ozma-local"
        || (offer.observed_at_ms >= cutoff && evidence_observed_at >= cutoff);
    offer.readiness == "ready"
        && offer.principal_scope == scope
        && offer.evidence_kind.as_deref() == Some("destination_readback")
        && offer.evidence_source_revision.as_deref() == Some(offer.source_revision.as_str())
        && offer.evidence_provider_item_id.as_deref() == Some(offer.provider_item_id.as_str())
        && offer.evidence_content_sha256.is_some()
        && offer.evidence_destination_path_sha256.is_some()
        && fresh_observation
        && catalog_item.source_revision == offer.source_revision
        && catalog_item.freshness == "fresh"
        && placement_source_grant_is_active(&offer.offer_id)
}

/// Authorize one exact offer id, returning the selected offer and grant using
/// the controller index's grant-id ordering and evidence rules.
fn authorize_delivery_offer<'a>(
    snapshot: &'a ShadowSnapshot,
    scope: &str,
    offer_id: &str,
    now_ms: i64,
) -> Option<(&'a ShadowDeliveryOffer, &'a ShadowOfferGrant)> {
    let offer = snapshot
        .delivery_offers
        .iter()
        .find(|offer| offer.principal_scope == scope && offer.offer_id == offer_id)?;
    let mut grants: Vec<&ShadowOfferGrant> = snapshot
        .offer_grants
        .iter()
        .filter(|grant| grant.principal_scope == scope && grant.offer_id == offer_id)
        .collect();
    grants.sort_by(|a, b| a.grant_id.cmp(&b.grant_id));
    for grant in grants {
        if offer_evidence_is_current(snapshot, offer, scope, now_ms)
            && grant_allows_playback(grant, offer, scope, now_ms)
        {
            return Some((offer, grant));
        }
    }
    None
}

fn offer_grant_is_active(
    snapshot: &ShadowSnapshot,
    scope: &str,
    offer_id: &str,
    grant_id: &str,
    expected_offer_fingerprint: &str,
    now_ms: i64,
) -> bool {
    let Some(offer) = snapshot
        .delivery_offers
        .iter()
        .find(|offer| offer.principal_scope == scope && offer.offer_id == offer_id)
    else {
        return false;
    };
    let Some(grant) = snapshot.offer_grants.iter().find(|grant| {
        grant.principal_scope == scope && grant.offer_id == offer_id && grant.grant_id == grant_id
    }) else {
        return false;
    };
    offer.offer_fingerprint == expected_offer_fingerprint
        && offer_evidence_is_current(snapshot, offer, scope, now_ms)
        && grant_allows_playback(grant, offer, scope, now_ms)
}

fn percent_decode_query_component(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hex = |b: u8| -> Option<u8> {
                    match b {
                        b'0'..=b'9' => Some(b - b'0'),
                        b'a'..=b'f' => Some(b - b'a' + 10),
                        b'A'..=b'F' => Some(b - b'A' + 10),
                        _ => None,
                    }
                };
                if let (Some(high), Some(low)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                    out.push((high << 4) | low);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// FastAPI/Starlette `QueryParams.getlist` equivalent for the tested query
/// forms: split on `&`, decode keys/values with `+` as space, preserve repeats
/// and order.
pub fn query_values(query: &str, name: &str) -> Vec<String> {
    query
        .split('&')
        .filter(|part| !part.is_empty())
        .filter_map(|part| {
            let (key, value) = part.split_once('=').unwrap_or((part, ""));
            (percent_decode_query_component(key) == name)
                .then(|| percent_decode_query_component(value))
        })
        .collect()
}

fn validate_session_identifier(value: &str) -> bool {
    valid_identifier(value)
}

/// Project `GET /api/v1/media/continue-watching` from the snapshot and caller
/// identity only; no observed response is consulted.
pub fn project_continue_watching(
    snapshot: &ShadowSnapshot,
    auth: &ShadowCallAuth,
) -> ShadowProjectedResponse {
    if let Err(response) = authorize_continue(snapshot, auth) {
        return response;
    }
    let scope = snapshot.viewer.principal_scope.as_str();
    let mut progress_rows: Vec<&ShadowProgress> = snapshot
        .progress
        .iter()
        .filter(|progress| {
            progress.principal_scope == scope
                && !progress.watched
                && progress.position_ms > 0
                && progress.position_ms < progress.duration_ms
        })
        .collect();
    progress_rows.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| a.work_id.cmp(&b.work_id))
            .then_with(|| a.edition_id.cmp(&b.edition_id))
    });

    let mut entries = Vec::new();
    for progress in progress_rows {
        append_continue_item(
            snapshot,
            &mut entries,
            &progress.work_id,
            &progress.edition_id,
            &NativeProgress::from(progress),
        );
        if entries.len() >= MAX_CONTINUE_WATCHING {
            break;
        }
    }
    ShadowProjectedResponse::ok(json!({"items": entries}))
}

fn continue_unavailable() -> ShadowProjectedResponse {
    ShadowProjectedResponse::detail(503, "Continue watching is unavailable")
}

fn authorize_continue(
    snapshot: &ShadowSnapshot,
    auth: &ShadowCallAuth,
) -> Result<(), ShadowProjectedResponse> {
    validate_snapshot(snapshot).map_err(|_| continue_unavailable())?;
    authorize_viewer(snapshot, auth)
}

fn append_continue_item(
    snapshot: &ShadowSnapshot,
    entries: &mut Vec<Value>,
    work: &str,
    edition: &str,
    progress: &NativeProgress,
) {
    let scope = snapshot.viewer.principal_scope.as_str();
    let now_ms = snapshot.now_ms;
    let mut offers: Vec<&ShadowDeliveryOffer> = snapshot
        .delivery_offers
        .iter()
        .filter(|offer| {
            offer.principal_scope == scope && offer.work_id == work && offer.edition_id == edition
        })
        .collect();
    offers.sort_by(|a, b| {
        b.observed_at_ms
            .cmp(&a.observed_at_ms)
            .then_with(|| a.offer_id.cmp(&b.offer_id))
    });
    let mut matched_item: Option<&ShadowCatalogItem> = None;
    for offer in offers {
        let mut grants: Vec<&ShadowOfferGrant> = snapshot
            .offer_grants
            .iter()
            .filter(|grant| grant.principal_scope == scope && grant.offer_id == offer.offer_id)
            .collect();
        grants.sort_by(|a, b| a.grant_id.cmp(&b.grant_id));
        for grant in grants {
            if !grant_allows_playback(grant, offer, scope, now_ms) {
                continue;
            }
            if !placement_source_grant_is_active(&offer.offer_id) {
                continue;
            }
            let Some(catalog_item) = snapshot.catalog_items.iter().find(|item| {
                item.provider == offer.provider
                    && item.principal_scope == scope
                    && item.provider_item_id == offer.provider_item_id
            }) else {
                continue;
            };
            if catalog_item.source_revision != offer.source_revision
                || catalog_item.freshness != "fresh"
            {
                continue;
            }
            if catalog_item.work_id != work
                || catalog_item.edition_id != edition
                || catalog_item.provider != offer.provider
                || catalog_item.provider_item_id != offer.provider_item_id
            {
                continue;
            }
            matched_item = Some(catalog_item);
            break;
        }
        if matched_item.is_some() {
            break;
        }
    }
    let Some(item) = matched_item else {
        return;
    };
    entries.push(json!({
        "work_id": work,
        "edition_id": edition,
        "position_ms": progress.position_ms,
        "duration_ms": progress.duration_ms,
        "updated_at": progress.updated_at,
        "title": item.title,
        "provider": item.provider,
        "provider_item_id": item.provider_item_id,
        "media_type": item.media_type,
    }));
}

/// Project `GET /api/v1/media/playback` from the snapshot, caller identity and
/// raw query string only.
pub fn project_playback(
    snapshot: &ShadowSnapshot,
    auth: &ShadowCallAuth,
    query: &str,
) -> ShadowProjectedResponse {
    project_playback_with(snapshot, auth, query, |scope, user, id| {
        Ok(snapshot
            .playback_sessions
            .iter()
            .find(|s| {
                s.session_id == id && s.principal_scope == scope && s.principal_user_id == user
            })
            .cloned())
    })
}

fn project_playback_with(
    snapshot: &ShadowSnapshot,
    auth: &ShadowCallAuth,
    query: &str,
    lookup: impl FnOnce(
        &str,
        &str,
        &str,
    ) -> Result<Option<ShadowPlaybackSession>, ShadowProjectedResponse>,
) -> ShadowProjectedResponse {
    if let Err(error) = validate_snapshot(snapshot) {
        let _ = error;
        return ShadowProjectedResponse::detail(503, "Playback owner session is unavailable");
    }
    if let Err(response) = authorize_viewer(snapshot, auth) {
        return response;
    }
    let values = query_values(query, "session_id");
    if values.len() != 1 {
        return ShadowProjectedResponse::detail(422, "session_id is required");
    }
    let session_id = values[0].as_str();
    if !validate_session_identifier(session_id) {
        return ShadowProjectedResponse::detail(422, "session_id is invalid");
    }
    let scope = snapshot.viewer.principal_scope.as_str();
    let user_id = snapshot.viewer.principal_user_id.as_str();
    let session = match lookup(scope, user_id, session_id) {
        Ok(Some(session)) => session,
        Ok(None) => return ShadowProjectedResponse::detail(404, "Playback session is unavailable"),
        Err(response) => return response,
    };

    let now_ms = snapshot.now_ms;
    let Some((offer, grant)) = authorize_delivery_offer(snapshot, scope, &session.offer_id, now_ms)
    else {
        return ShadowProjectedResponse::detail(404, "Playback media offer is unavailable");
    };
    if offer.offer_id != session.offer_id
        || offer.principal_scope != scope
        || offer.offer_fingerprint != session.offer_binding_fingerprint
    {
        return ShadowProjectedResponse::detail(409, "Playback session offer is stale");
    }
    if session
        .grant_id
        .as_deref()
        .is_some_and(|grant_id| grant_id != grant.grant_id)
    {
        return ShadowProjectedResponse::detail(409, "Playback session grant is stale");
    }
    if !offer_grant_is_active(
        snapshot,
        scope,
        &session.offer_id,
        &grant.grant_id,
        &offer.offer_fingerprint,
        now_ms,
    ) {
        return ShadowProjectedResponse::detail(403, "Playback grant is no longer active");
    }
    if session.expired {
        return ShadowProjectedResponse::detail(409, "Playback session has expired");
    }
    if session.invalidated {
        return ShadowProjectedResponse::detail(409, "Playback session is no longer active");
    }

    ShadowProjectedResponse::ok(json!({
        "session_id": session.session_id,
        "offer_id": session.offer_id,
        "owner_id": session.owner_id,
        "encoder_id": session.encoder_id,
        "destination_id": session.destination_id,
        "state": session.state,
        "generation": session.generation,
        "sequence": session.sequence,
        "position_ms": session.position_ms,
        "active": session.active,
        "expired": session.expired,
    }))
}

fn provider_playback_progress(
    snapshot: &ShadowSnapshot,
    scope: &str,
    work_id: &str,
    provider_item_id: &str,
) -> Value {
    let Some(item) = snapshot.catalog_items.iter().find(|item| {
        item.provider == "jellyfin"
            && item.principal_scope == scope
            && item.provider_item_id == provider_item_id
            && item.freshness == "fresh"
    }) else {
        return Value::Null;
    };
    if item.work_id != work_id {
        return Value::Null;
    }
    let Some(user_data) = &item.provider_user_data else {
        return Value::Null;
    };
    let played = user_data.played;
    let ticks = user_data.position_ticks.filter(|ticks| *ticks >= 0);
    let runtime_ticks = item.provider_runtime_ticks.filter(|ticks| *ticks > 0);
    let mut position_ms = ticks.map(|ticks| ticks / 10_000);
    let duration_ms = runtime_ticks.map(|ticks| ticks / 10_000);
    if let (Some(position), Some(duration)) = (position_ms, duration_ms) {
        if position > duration {
            position_ms = Some(duration);
        }
    }
    if played {
        if duration_ms.is_some() {
            position_ms = duration_ms;
        } else if position_ms.is_none() {
            position_ms = Some(0);
        }
    } else if position_ms.is_none_or(|position| position <= 0) {
        return Value::Null;
    }
    let Some(observed_at) = item.observed_at.as_deref() else {
        return Value::Null;
    };
    json!({
        "source": "jellyfin",
        "principal_scope": scope,
        "work_id": work_id,
        "edition_id": item.edition_id,
        "position_ms": position_ms,
        "duration_ms": duration_ms,
        "watched": played,
        "source_revision": item.source_revision,
        "observed_at": observed_at,
    })
}

/// Project `GET /api/v1/media/progress` from the snapshot, caller identity
/// and raw query string only.
pub fn project_progress(
    snapshot: &ShadowSnapshot,
    auth: &ShadowCallAuth,
    query: &str,
) -> ShadowProjectedResponse {
    project_progress_with(snapshot, auth, query, |scope, work, edition| {
        Ok(snapshot
            .progress
            .iter()
            .find(|p| p.principal_scope == scope && p.work_id == work && p.edition_id == edition)
            .map(NativeProgress::from))
    })
}

impl From<&ShadowProgress> for NativeProgress {
    fn from(p: &ShadowProgress) -> Self {
        Self {
            position_ms: p.position_ms,
            duration_ms: p.duration_ms,
            watched: p.watched,
            updated_at: p.updated_at.clone(),
        }
    }
}

struct NativeProgress {
    position_ms: u64,
    duration_ms: u64,
    watched: bool,
    updated_at: String,
}

fn project_progress_with(
    snapshot: &ShadowSnapshot,
    auth: &ShadowCallAuth,
    query: &str,
    lookup: impl FnOnce(&str, &str, &str) -> Result<Option<NativeProgress>, ()>,
) -> ShadowProjectedResponse {
    if validate_snapshot(snapshot).is_err() {
        return ShadowProjectedResponse::detail(503, "Media progress is unavailable");
    }
    if let Err(response) = authorize_bound_viewer(
        snapshot,
        auth,
        "Media progress is not bound to this authenticated user",
    ) {
        return response;
    }
    // Starlette QueryParams.get returns the last repeated value.
    let work_id = query_values(query, "work_id")
        .into_iter()
        .last()
        .unwrap_or_default()
        .trim()
        .to_string();
    let edition_id = query_values(query, "edition_id")
        .into_iter()
        .last()
        .unwrap_or_default()
        .trim()
        .to_string();
    let provider_item_id = query_values(query, "provider_item_id")
        .into_iter()
        .last()
        .unwrap_or_default()
        .trim()
        .to_string();
    if work_id.is_empty()
        || work_id.chars().count() > MAX_IDENTIFIER_LENGTH
        || edition_id.is_empty()
        || edition_id.chars().count() > MAX_IDENTIFIER_LENGTH
    {
        return ShadowProjectedResponse::detail(
            422,
            "work_id and edition_id must contain 1 to 256 characters",
        );
    }
    if provider_item_id.chars().count() > MAX_IDENTIFIER_LENGTH {
        return ShadowProjectedResponse::detail(
            422,
            "provider_item_id must contain at most 256 characters",
        );
    }
    let scope = snapshot.viewer.principal_scope.as_str();
    let progress = match lookup(scope, &work_id, &edition_id) {
        Err(()) => return ShadowProjectedResponse::detail(503, "Media progress is unavailable"),
        Ok(None) => Value::Null,
        Ok(Some(progress)) => json!({
            "principal_scope": scope,
            "work_id": work_id,
            "edition_id": edition_id,
            "position_ms": progress.position_ms,
            "duration_ms": progress.duration_ms,
            "watched": progress.watched,
            "updated_at": progress.updated_at,
        }),
    };
    let provider_progress = if provider_item_id.is_empty() {
        Value::Null
    } else {
        provider_playback_progress(snapshot, scope, &work_id, &provider_item_id)
    };
    ShadowProjectedResponse {
        status: 200,
        // The Python progress GET returns its JSON object without setting
        // Cache-Control, unlike the continue-watching/playback GETs.
        cache_control: None,
        body: json!({
            "progress": progress,
            "provider_progress": provider_progress,
        }),
    }
}

/// Compare one projected Rust read response with a Python observation. Both
/// value equality and ordered serialization are checked so field order drift
/// is visible.
pub fn assert_projected_matches_observed(
    projected: &ShadowProjectedResponse,
    observed: &ShadowObservedResponse,
    context: &str,
) {
    assert_eq!(projected.status, observed.status, "{context}: status");
    assert_eq!(
        projected.cache_control.as_deref(),
        observed.cache_control.as_deref(),
        "{context}: cache-control"
    );
    assert_eq!(projected.body, observed.body, "{context}: body value");
    assert_eq!(
        serde_json::to_string(&projected.body).unwrap(),
        serde_json::to_string(&observed.body).unwrap(),
        "{context}: body key order/text"
    );
}
