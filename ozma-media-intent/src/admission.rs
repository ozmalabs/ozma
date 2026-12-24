// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Runtime playback admission gate over the pinned SDK I2 verifier.
//!
//! The gate consumes one flat live-input JSON document, converts it into an
//! authored verifier snapshot, candidate bindings and witnesses that are
//! faithful to the supplied fields, and executes the unmodified pinned SDK
//! `verify` / `resolve_candidates` functions at runtime.
//!
//! The SDK source is included from the qualification crate's single pinned
//! copy (`qualification/sdk/interface_intent.rs`); no second SDK copy is kept
//! and no qualification fixture/adapter exports are linked into production.
//! The authored declarations in `spec/` are embedded unchanged. Rules are
//! never edited or stripped from the declaration, and the gate does not
//! invent hardware evidence or synthetic owner confirmation: witnesses are
//! derived only from the live input fields.
//!
//! Limitations: this is a local admission predicate over caller-supplied
//! state. It performs no I/O and cannot prove that an identity is a physical
//! device, that feedback is truthful, or that audio/video is perceptible.
//! `stop_reachable` and `status_available` are independent host assertions:
//! the former witnesses the authored zero-step Stop reachability predicate,
//! while the latter witnesses status presentation alongside the active output
//! for `perceptible-together`; neither is proof of physical output.
//! Unrelated catalog/track-selection rules remain in the full authored
//! declaration and are not fabricated; playback admission evaluates the
//! declared `playback` phase rule scope.

use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::OnceLock;

#[cfg(target_arch = "wasm32")]
use std::sync::Mutex;

/// Pinned SDK I2 verifier module, included unchanged from the single shared
/// qualification source file (MIT; see `qualification/PROVENANCE.md`).
#[allow(dead_code, unused_imports)]
#[path = "../qualification/sdk/interface_intent.rs"]
mod sdk_interface_intent;

use sdk_interface_intent::{
    resolve_candidates, verify, Binding as SdkBinding, Condition, Outcome, Resolution, Verdict,
    Witness,
};

/// Writable linear-memory admission buffer size exposed to JavaScript.
pub const ADMISSION_BUFFER_LEN: usize = 4096;

const EVALUATION_BUDGET: usize = 256;
const CANDIDATE_BUDGET: usize = 128;

// Only these explicit authored non-playback rule ids may be excluded from the
// playback-phase scope. Any future/unknown rule (including a mandatory rule
// without a declared phase) stays in scope so it cannot silently vanish; a
// missing witness then makes the SDK verdict non-admitted and refuses input.
const KNOWN_NONPLAYBACK_RULES: &[&str] = &[
    "rule.catalog-owner-feedback",
    "rule.track-selection-feedback",
];

const MEDIA_INTERFACE_INTENT_JSON: &str = include_str!("../spec/media-interface-intent.json");

const REQUIRED_PLAYBACK_RULES: &[&str] = &[
    "rule.playback-single-writer",
    "rule.stop-reachable-with-status",
];

const TRANSPORT_SUBJECTS: &[&str] = &[
    "content.playback-status",
    "control.resume",
    "control.play",
    "control.seek",
    "control.pause",
    "control.stop",
];

const TRACK_SUBJECTS: &[&str] = &["content.track-selection", "control.track.select"];

const CATALOG_SUBJECTS: &[&str] = &[
    "content.library-results",
    "content.browse-results",
    "content.search-field",
    "content.search-results",
    "content.details",
    "control.library.open",
    "control.browse",
    "control.search",
    "control.details",
];

const CATALOG_SURFACE: &str = "media-catalog-owner";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Operation {
    Play,
    Pause,
    Seek,
    Resume,
    Stop,
}

impl Operation {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Play => "play",
            Self::Pause => "pause",
            Self::Seek => "seek",
            Self::Resume => "resume",
            Self::Stop => "stop",
        }
    }

    const fn control_id(self) -> &'static str {
        match self {
            Self::Play => "control.play",
            Self::Pause => "control.pause",
            Self::Seek => "control.seek",
            Self::Resume => "control.resume",
            Self::Stop => "control.stop",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum PlaybackState {
    Ready,
    Playing,
    Paused,
    Ended,
    Failed,
    Unknown,
}

impl PlaybackState {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Playing => "playing",
            Self::Paused => "paused",
            Self::Ended => "ended",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
        }
    }
}

/// Exact flat live-input schema. Unknown, missing, duplicate or mistyped
/// fields are rejected by serde before any verification runs.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AdmissionInput {
    owner_id: String,
    encoder_id: String,
    destination_id: String,
    session_id: String,
    generation: u64,
    sequence: u64,
    feedback: bool,
    writer_count: i64,
    stop_reachable: bool,
    status_available: bool,
    operation: Operation,
    state: PlaybackState,
}

fn valid_identity(value: &str) -> bool {
    if value.is_empty() || value.len() > 512 {
        return false;
    }
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed != value {
        return false;
    }
    !value.chars().any(char::is_control)
}

impl AdmissionInput {
    fn valid(&self) -> bool {
        if [
            &self.owner_id,
            &self.encoder_id,
            &self.destination_id,
            &self.session_id,
        ]
        .iter()
        .any(|identity| !valid_identity(identity))
        {
            return false;
        }
        if self.generation == 0 {
            return false;
        }
        if !self.feedback
            || self.writer_count != 1
            || !self.stop_reachable
            || !self.status_available
        {
            return false;
        }
        match self.state {
            PlaybackState::Ready | PlaybackState::Playing | PlaybackState::Paused => {}
            // Ended/failed released the writer; unknown is unbound/stale.
            PlaybackState::Ended | PlaybackState::Failed | PlaybackState::Unknown => {
                return false;
            }
        }
        // Initial ready from a fresh open admits play before any observation
        // (sequence 0). Every later operation, including all playing/paused
        // observations, requires a positive sequence.
        if self.sequence == 0
            && !(self.state == PlaybackState::Ready && self.operation == Operation::Play)
        {
            return false;
        }
        true
    }
}

fn authored_intent() -> &'static Value {
    static INTENT: OnceLock<Value> = OnceLock::new();
    INTENT.get_or_init(|| {
        serde_json::from_str(MEDIA_INTERFACE_INTENT_JSON)
            .expect("embedded authored media interface intent JSON")
    })
}

fn is_known_nonplayback_rule(rule: &Value) -> bool {
    let Some(id) = rule.get("id").and_then(Value::as_str) else {
        return false;
    };
    KNOWN_NONPLAYBACK_RULES.contains(&id)
        && rule
            .get("scope")
            .and_then(|scope| scope.get("phase"))
            .and_then(Value::as_str)
            != Some("playback")
}

/// Select the authored playback rules. Only the explicit known catalog and
/// track-selection rule ids may be excluded; every other rule is retained
/// verbatim, including future mandatory rules scoped without a phase, so no
/// unknown obligation can silently disappear. No rule body is edited.
fn playback_scoped_intent(intent: &Value) -> Value {
    let mut scoped = intent.clone();
    if let Some(rules) = scoped.get_mut("rules").and_then(Value::as_array_mut) {
        rules.retain(|rule| !is_known_nonplayback_rule(rule));
    }
    scoped
}

fn has_required_playback_rules(scoped: &Value) -> bool {
    let Some(rules) = scoped.get("rules").and_then(Value::as_array) else {
        return false;
    };
    REQUIRED_PLAYBACK_RULES.iter().all(|required| {
        rules.iter().any(|rule| {
            rule.get("id").and_then(Value::as_str) == Some(*required)
                && rule.get("strength").and_then(Value::as_str) == Some("must")
        })
    })
}

fn playback_rule_ids(scoped: &Value) -> Vec<String> {
    scoped
        .get("rules")
        .and_then(Value::as_array)
        .map(|rules| {
            rules
                .iter()
                .filter_map(|rule| rule.get("id").and_then(Value::as_str).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn rules_satisfied(ids: &[String], resolution: &Resolution) -> bool {
    ids.iter().all(|id| {
        resolution.rules.iter().any(|rule| {
            rule.id == *id
                && rule.condition != Condition::Unknown
                && rule.outcome == Outcome::Satisfied
        })
    })
}

fn required_present_and_satisfied(resolution: &Resolution) -> bool {
    REQUIRED_PLAYBACK_RULES.iter().all(|required| {
        resolution.rules.iter().any(|rule| {
            rule.id == *required
                && rule.condition != Condition::Unknown
                && rule.outcome == Outcome::Satisfied
        })
    })
}

fn owner_surface(input: &AdmissionInput) -> String {
    format!("media-owner:{}:g{}", input.owner_id, input.generation)
}

fn encoder_surface(input: &AdmissionInput) -> String {
    format!("media-encoder:{}:g{}", input.encoder_id, input.generation)
}

fn destination_surface(input: &AdmissionInput) -> String {
    format!(
        "media-destination:{}:g{}",
        input.destination_id, input.generation
    )
}

fn live_snapshot(input: &AdmissionInput) -> Value {
    let owner = owner_surface(input);
    let encoder = encoder_surface(input);
    let destination = destination_surface(input);
    let bound = input.feedback;
    let playing = input.state == PlaybackState::Playing;
    json!({
        "schema": "org.ozma.interface-host-snapshot/1",
        "snapshot_id": format!("media-live-admission-g{}", input.generation),
        "instance": "local-player",
        "generation": input.generation,
        "captured_at": "2026-12-24T00:00:00Z",
        "audience": "viewer",
        "mode": "normal",
        "state_revision": crate::APPLICATION_REVISION,
        "topology": [
            {
                "id": owner,
                "kind": "playback-owner",
                "trust": "declared",
                "availability": "available",
                "geometry": {
                    "identity": input.owner_id,
                    "generation": input.generation,
                    "role": "effect-owner"
                }
            },
            {
                "id": encoder,
                "kind": "encoder",
                "trust": "declared",
                "availability": "available",
                "geometry": {
                    "identity": input.encoder_id,
                    "generation": input.generation,
                    "role": "encoder"
                }
            },
            {
                "id": destination,
                "kind": "output-destination",
                "trust": "declared",
                "availability": "available",
                "geometry": {
                    "identity": input.destination_id,
                    "generation": input.generation,
                    "role": "output-destination"
                }
            },
            {
                "id": CATALOG_SURFACE,
                "kind": "media-catalog-owner",
                "trust": "declared-external",
                "availability": "available"
            }
        ],
        "capabilities": {
            "input": ["activate"],
            "feedback": if bound {
                json!(["media-playback-owner-confirmed"])
            } else {
                json!([])
            },
            "accessibility": ["viewer"],
            "policy_evidence": ["authored-media-declaration"],
            "device_evidence": []
        },
        "policy_revision": "media-policy-r1",
        "preference_revision": "media-prefs-r1",
        "resources": {
            "memory_bytes": 0,
            "latency_budget_ms": 5000
        },
        "extensions": {
            "media_admission_live_input": {
                "owner_id": input.owner_id,
                "encoder_id": input.encoder_id,
                "destination_id": input.destination_id,
                "session_id": input.session_id,
                "generation": input.generation,
                "sequence": input.sequence,
                "feedback": input.feedback,
                "writer_count": input.writer_count,
                "stop_reachable": input.stop_reachable,
                "status_available": input.status_available,
                "operation": input.operation.as_str(),
                "state": input.state.as_str()
            }
        },
        "playback": {
            "bound": bound,
            "playing": playing,
            "trackChangeSupported": false,
            "feedback_available": input.feedback,
            "confirmed_state": input.state.as_str(),
            "session_id": input.session_id,
            "generation": input.generation,
            "sequence": input.sequence,
            "operation": input.operation.as_str(),
            "stop_reachable": input.stop_reachable,
            "status_available": input.status_available
        }
    })
}

fn live_bindings(input: &AdmissionInput) -> Vec<SdkBinding> {
    let generation = input.generation;
    let owner = owner_surface(input);
    let writer_subject = input.operation.control_id();
    let mut bindings = Vec::new();
    for subject in TRANSPORT_SUBJECTS {
        bindings.push(SdkBinding {
            subject: (*subject).to_owned(),
            surface: owner.clone(),
            generation,
            writer: *subject == writer_subject,
        });
    }
    for subject in TRACK_SUBJECTS {
        bindings.push(SdkBinding {
            subject: (*subject).to_owned(),
            surface: owner.clone(),
            generation,
            writer: false,
        });
    }
    for subject in CATALOG_SUBJECTS {
        bindings.push(SdkBinding {
            subject: (*subject).to_owned(),
            surface: CATALOG_SURFACE.to_owned(),
            generation,
            writer: false,
        });
    }
    bindings
}

fn live_witnesses(input: &AdmissionInput) -> BTreeMap<(String, String), Witness> {
    let mut witnesses = BTreeMap::new();
    let mut insert = |name: &str, subject: &str, outcome: Outcome, arguments: Value| {
        witnesses.insert(
            (name.to_owned(), subject.to_owned()),
            Witness { outcome, arguments },
        );
    };

    let feedback_outcome = if input.feedback {
        Outcome::Satisfied
    } else {
        Outcome::Violated
    };
    for subject in [
        "control.resume",
        "control.play",
        "control.seek",
        "control.pause",
        "control.stop",
    ] {
        insert(
            "feedback-confirmed",
            subject,
            feedback_outcome,
            json!({"source": "media-playback-owner", "deadline_ms": 5000}),
        );
    }

    let writer_outcome = if input.writer_count == 1 {
        Outcome::Satisfied
    } else {
        Outcome::Violated
    };
    insert(
        "single-writer",
        "group.transport",
        writer_outcome,
        json!({"maximum": 1}),
    );

    // Independent host assertions for the two authored Stop-rule predicates:
    // stop_reachable proves zero-step reachability; status_available covers
    // status presentation alongside active output (not physical observation).
    let reachable_outcome = if input.stop_reachable {
        Outcome::Satisfied
    } else {
        Outcome::Violated
    };
    insert(
        "reachable",
        "control.stop",
        reachable_outcome,
        json!({"actions": 0}),
    );
    let status_outcome = if input.status_available {
        Outcome::Satisfied
    } else {
        Outcome::Violated
    };
    insert(
        "perceptible-together",
        "content.playback-status",
        status_outcome,
        json!({"audience": "viewer", "modalities": ["visual", "audible"]}),
    );

    insert(
        "same-surface",
        "group.transport",
        Outcome::Satisfied,
        json!({"surface": "active-playback-surface"}),
    );

    // Catalog-owner and track-selection confirmation are not present in the
    // live playback input and are deliberately not synthesized.
    witnesses
}

fn evaluate_input(input: &AdmissionInput) -> bool {
    if !input.valid() {
        return false;
    }
    let intent = authored_intent();
    let snapshot = live_snapshot(input);
    let bindings = live_bindings(input);
    let witnesses = live_witnesses(input);

    // Evaluate the complete unmodified authored declaration first. Unrelated
    // catalog/track evidence is absent rather than fabricated, so the overall
    // SDK verdict may be Unknown; playback mandatory rules must still be
    // satisfied and the verifier must not conflict, refuse or exhaust budget.
    let full = verify(
        intent,
        &snapshot,
        &witnesses,
        bindings.clone(),
        EVALUATION_BUDGET,
    );
    if !matches!(full.verdict, Verdict::Admitted | Verdict::Unknown) {
        return false;
    }
    if !required_present_and_satisfied(&full) {
        return false;
    }

    // Select the declared playback-phase rules verbatim from the authored
    // declaration for a complete candidate admission decision.
    let scoped = playback_scoped_intent(intent);
    if !has_required_playback_rules(&scoped) {
        return false;
    }
    let scoped_ids = playback_rule_ids(&scoped);
    if scoped_ids.is_empty() {
        return false;
    }
    let scoped_verify = verify(
        &scoped,
        &snapshot,
        &witnesses,
        bindings.clone(),
        EVALUATION_BUDGET,
    );
    if scoped_verify.verdict != Verdict::Admitted || !rules_satisfied(&scoped_ids, &scoped_verify) {
        return false;
    }
    let resolved = resolve_candidates(
        &scoped,
        &snapshot,
        &witnesses,
        vec![bindings],
        CANDIDATE_BUDGET,
    );
    if resolved.selected_index != Some(0)
        || resolved.result.verdict != Verdict::Admitted
        || !rules_satisfied(&scoped_ids, &resolved.result)
    {
        return false;
    }
    true
}

/// Evaluate one live flat playback-admission JSON document.
///
/// Returns `true` only when the exact schema is valid, identities,
/// generation/sequence, current owner feedback, single-writer and Stop
/// reachability hold, and the pinned SDK I2 `verify` / `resolve_candidates`
/// checks admit the authored playback-phase declaration using witnesses
/// derived from the supplied input.
pub fn admit_playback(input: &[u8]) -> bool {
    let Ok(parsed) = serde_json::from_slice::<AdmissionInput>(input) else {
        return false;
    };
    evaluate_input(&parsed)
}

// Raw WASM-only pointer/buffer ABI. Keeping these exports off native targets
// means safe Rust callers never receive an unsynchronized mutable pointer to a
// process-wide buffer; native callers use `admit_playback(&[u8])` slices. The
// wasm32-unknown-unknown build is single-threaded, and the mutex still guards
// buffer copies for the export implementation.
#[cfg(target_arch = "wasm32")]
static ADMISSION_BUFFER: Mutex<[u8; ADMISSION_BUFFER_LEN]> =
    Mutex::new([0u8; ADMISSION_BUFFER_LEN]);

/// Raw ABI (WASM only): pointer to the stable 4096-byte writable admission
/// input buffer.
#[cfg(target_arch = "wasm32")]
#[no_mangle]
pub extern "C" fn admission_buffer() -> *mut u8 {
    let mut guard = ADMISSION_BUFFER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.as_mut_ptr()
}

/// Raw ABI (WASM only): evaluate `len` bytes from the admission buffer.
/// Returns `1` when admitted and `0` for refusal, invalid JSON or an
/// out-of-range length.
#[cfg(target_arch = "wasm32")]
#[no_mangle]
pub extern "C" fn admit_playback_json(len: u32) -> u32 {
    let length = len as usize;
    if length == 0 || length > ADMISSION_BUFFER_LEN {
        return 0;
    }
    let bytes = {
        let guard = ADMISSION_BUFFER
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard[..length].to_vec()
    };
    u32::from(admit_playback(&bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input_with(stop_reachable: bool, status_available: bool) -> AdmissionInput {
        AdmissionInput {
            owner_id: "owner-live".to_owned(),
            encoder_id: "encoder-live".to_owned(),
            destination_id: "destination-live".to_owned(),
            session_id: "session-live".to_owned(),
            generation: 1,
            sequence: 1,
            feedback: true,
            writer_count: 1,
            stop_reachable,
            status_available,
            operation: Operation::Pause,
            state: PlaybackState::Playing,
        }
    }

    #[test]
    fn stop_reachability_and_status_availability_are_independent_witnesses() {
        let both = live_witnesses(&input_with(true, true));
        assert_eq!(
            both.get(&("reachable".to_owned(), "control.stop".to_owned()))
                .map(|witness| witness.outcome),
            Some(Outcome::Satisfied)
        );
        assert_eq!(
            both.get(&(
                "perceptible-together".to_owned(),
                "content.playback-status".to_owned()
            ))
            .map(|witness| witness.outcome),
            Some(Outcome::Satisfied)
        );

        let reachable_only = live_witnesses(&input_with(true, false));
        assert_eq!(
            reachable_only
                .get(&("reachable".to_owned(), "control.stop".to_owned()))
                .map(|witness| witness.outcome),
            Some(Outcome::Satisfied)
        );
        assert_eq!(
            reachable_only
                .get(&(
                    "perceptible-together".to_owned(),
                    "content.playback-status".to_owned()
                ))
                .map(|witness| witness.outcome),
            Some(Outcome::Violated)
        );

        let status_only = live_witnesses(&input_with(false, true));
        assert_eq!(
            status_only
                .get(&("reachable".to_owned(), "control.stop".to_owned()))
                .map(|witness| witness.outcome),
            Some(Outcome::Violated)
        );
        assert_eq!(
            status_only
                .get(&(
                    "perceptible-together".to_owned(),
                    "content.playback-status".to_owned()
                ))
                .map(|witness| witness.outcome),
            Some(Outcome::Satisfied)
        );
    }

    #[test]
    fn playback_scope_only_excludes_explicit_catalog_and_track_rules() {
        let intent = json!({
            "rules": [
                {"id": "rule.catalog-owner-feedback", "strength": "must"},
                {"id": "rule.track-selection-feedback", "strength": "must", "scope": {"phase": "track-selection"}},
                {"id": "rule.playback-single-writer", "strength": "must", "scope": {"phase": "playback"}},
                {"id": "rule.future-mandatory-phasesless", "strength": "must"},
                {"id": "rule.future-other-phase", "strength": "must", "scope": {"phase": "future"}}
            ]
        });
        let scoped = playback_scoped_intent(&intent);
        let ids: Vec<_> = scoped["rules"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|rule| rule["id"].as_str())
            .collect();
        assert_eq!(
            ids,
            vec![
                "rule.playback-single-writer",
                "rule.future-mandatory-phasesless",
                "rule.future-other-phase"
            ]
        );
    }
}
