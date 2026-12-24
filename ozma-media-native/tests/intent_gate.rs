// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Active runtime I2 playback admission: stale/wrong feedback refuses effects
//! before mpv is touched, safety stop/teardown stays reachable, and real
//! headless playback passes the gate.

mod common;

use common::{
    generate_clip, generate_hls, FakeController, TempDir, EDITION_ID, OFFER_ID, WORK_ID,
};
use ozma_media_native::api::ApiClient;
use ozma_media_native::intent::{Binding, IntentError};
use ozma_media_native::lease::LeaseConfig;
use ozma_media_native::mpv::MpvConfig;
use ozma_media_native::session::{PlaybackSession, SessionConfig, SessionError, SessionState};
use ozma_media_native::util::Secret;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

struct Harness {
    _media_dir: TempDir,
    state_dir: TempDir,
    fake: FakeController,
    api: Arc<ApiClient>,
}

fn harness() -> Harness {
    let media_dir = TempDir::new("ozma-media-native-gate-media");
    let clip = generate_clip(&media_dir.path);
    let hls = generate_hls(&media_dir.path, &clip);
    let fake = FakeController::start(&clip, &hls);
    let api = Arc::new(
        ApiClient::new(&fake.base_url(), Some(Secret::new(fake.token().to_string()))).unwrap(),
    );
    let state_dir = TempDir::new("ozma-media-native-gate-state");
    Harness {
        _media_dir: media_dir,
        state_dir,
        fake,
        api,
    }
}

fn session_config(
    state_dir: &Path,
    owner_id: &str,
    start_position_ms: Option<u64>,
) -> SessionConfig {
    SessionConfig {
        owner_id: owner_id.to_string(),
        destination_id: "local".into(),
        hls: false,
        audio_stream_index: None,
        subtitle_stream_index: None,
        start_position_ms,
        mpv: MpvConfig {
            binary: "mpv".into(),
            headless: true,
            extra_args: Vec::new(),
            startup_timeout: Duration::from_secs(5),
        },
        lease: LeaseConfig {
            heartbeat_interval: Duration::from_millis(150),
            ttl: Duration::from_secs(60),
            max_failures: 3,
        },
        progress_interval: Duration::from_millis(300),
        monitor_tick: Duration::from_millis(20),
        startup_timeout: Duration::from_secs(12),
        state_dir: state_dir.to_path_buf(),
        expected_edition_id: None,
        intent: None,
    }
}

fn select_direct(api: &ApiClient) -> ozma_media_native::api::OfferSelection {
    api.select_offer(WORK_ID, Some(EDITION_ID), None, None, None, None)
        .expect("select offer")
}

fn assert_gate_refused(result: Result<u64, SessionError>, operation: &str) {
    match result {
        Err(SessionError::Intent(IntentError::GateRefused { operation: actual })) => {
            assert_eq!(actual, operation);
        }
        other => panic!("expected gate refusal for {operation}, got {other:?}"),
    }
}

#[test]
fn real_direct_playback_passes_gate_for_load_resume_pause_seek_resume_and_stop() {
    let h = harness();
    let selection = select_direct(&h.api);
    let mut session = PlaybackSession::start(
        h.api.clone(),
        selection,
        session_config(&h.state_dir.path, "owner-gate-real", Some(1000)),
    )
    .expect("start real playback with resume");
    assert_eq!(session.state(), SessionState::Playing);
    let status = session.status();
    assert_eq!(status.intent_state, 2);
    assert_eq!(status.intent_state_name, "playing");
    assert!(status.intent_bound);
    assert!(
        session
            .intent_client()
            .lock()
            .unwrap()
            .confirmed_sequence()
            > 0
    );
    assert!(session.position_ms() >= 800, "resume position {}", session.position_ms());

    let paused = session.pause().expect("gate admits pause from confirmed playing");
    assert_eq!(session.state(), SessionState::Paused);
    assert!(session.mpv().snapshot().pause);
    assert_eq!(session.status().intent_state, 3);

    let sought = session.seek(1500).expect("gate admits seek while paused");
    assert!((sought as i64 - 1500).abs() <= 1200, "seek at {sought}");
    assert_eq!(session.state(), SessionState::Paused);

    session
        .resume_playback()
        .expect("gate admits resume from confirmed paused");
    assert_eq!(session.state(), SessionState::Playing);
    assert!(!session.mpv().snapshot().pause);

    let lease_session = session.status().lease_session_id;
    let stopped = session.stop().expect("gate never blocks stop");
    assert!(stopped >= 1000);
    assert_eq!(session.state(), SessionState::Closed);
    assert!(session.mpv().is_shutdown());
    assert_eq!(h.fake.lease(&lease_session).unwrap().state, "closed");
    let _ = paused;
}

#[test]
fn stale_unbound_feedback_refuses_playback_effects_but_stop_still_works() {
    let h = harness();
    let selection = select_direct(&h.api);
    let mut session = PlaybackSession::start(
        h.api.clone(),
        selection,
        session_config(&h.state_dir.path, "owner-gate-stale", None),
    )
    .expect("start playback");
    let lease_session = session.status().lease_session_id;
    assert_eq!(session.state(), SessionState::Playing);

    // Lose owner feedback locally: reducer becomes unbound/unknown and the
    // gate must refuse before mpv pause/seek effects.
    session.intent_client().lock().unwrap().loss().unwrap();
    assert_eq!(session.status().intent_state, 0);
    assert!(!session.status().intent_bound);
    let events_before = h.fake.lease(&lease_session).unwrap().events.len();

    assert_gate_refused(session.pause(), "pause");
    assert_eq!(session.state(), SessionState::Playing);
    assert!(!session.mpv().snapshot().pause);
    assert!(session.mpv().snapshot().is_playing());
    assert_eq!(
        h.fake.lease(&lease_session).unwrap().events.len(),
        events_before,
        "denied pause must not send a lease event"
    );

    let before = session.position_ms();
    let target = before + 3000;
    assert_gate_refused(session.seek(target), "seek");
    let after = session.position_ms();
    assert!(
        after < before + 1500,
        "denied seek changed mpv position {before} -> {after} (target {target})"
    );
    assert_eq!(
        h.fake.lease(&lease_session).unwrap().events.len(),
        events_before,
        "denied seek must not send a lease event"
    );

    // Safety stop must still release the lease and stop mpv despite the
    // reducer refusing feedback.
    let stopped = session.stop().expect("safety stop must not be gated");
    assert!(stopped < 8000);
    assert_eq!(session.state(), SessionState::Closed);
    assert!(session.mpv().is_shutdown());
    assert_eq!(h.fake.lease(&lease_session).unwrap().state, "closed");
    assert!(h.fake.active_lease().is_none());
}

#[test]
fn stale_paused_feedback_refuses_resume_and_seek_but_teardown_still_works() {
    let h = harness();
    let selection = select_direct(&h.api);
    let mut session = PlaybackSession::start(
        h.api.clone(),
        selection,
        session_config(&h.state_dir.path, "owner-gate-paused", None),
    )
    .expect("start playback");
    let lease_session = session.status().lease_session_id;
    let paused_at = session.pause().expect("pause");
    assert_eq!(session.state(), SessionState::Paused);
    assert!(session.status().intent_sequence >= 4);

    session.intent_client().lock().unwrap().loss().unwrap();
    let events_before = h.fake.lease(&lease_session).unwrap().events.len();
    let held_before = session.position_ms();

    assert_gate_refused(session.resume_playback(), "resume");
    assert_eq!(session.state(), SessionState::Paused);
    assert!(session.mpv().snapshot().pause);
    assert_eq!(
        h.fake.lease(&lease_session).unwrap().events.len(),
        events_before
    );

    assert_gate_refused(session.seek(2500), "seek");
    let held_after = session.position_ms();
    assert!(
        (held_after as i64 - held_before as i64).abs() <= 500,
        "denied seek moved paused position {held_before} -> {held_after}"
    );
    assert_eq!(
        h.fake.lease(&lease_session).unwrap().events.len(),
        events_before
    );
    let _ = paused_at;

    // Teardown/Drop is best-effort safety cleanup and must not be blocked by
    // the gate. Use stop to assert explicitly.
    session.stop().expect("stop must not be gated");
    assert_eq!(session.state(), SessionState::Closed);
    assert!(session.mpv().is_shutdown());
    assert!(h.fake.active_lease().is_none());
    assert_eq!(h.fake.lease(&lease_session).unwrap().state, "closed");
}

#[test]
fn wrong_stale_binding_feedback_refuses_effects_before_mpv() {
    let h = harness();
    let selection = select_direct(&h.api);
    let mut session = PlaybackSession::start(
        h.api.clone(),
        selection,
        session_config(&h.state_dir.path, "owner-gate-wrong-binding", None),
    )
    .expect("start playback");
    let lease_session = session.status().lease_session_id;
    assert_eq!(session.state(), SessionState::Playing);

    // Bind the reducer to an unrelated session while mpv/lease stay live:
    // this is stale/wrong feedback and must not authorize pause/seek.
    session
        .intent_client()
        .lock()
        .unwrap()
        .bind(Binding::new(
            OFFER_ID,
            "wrong-session-id",
            "direct",
            "local",
        ))
        .expect("rebind stale intent");
    let events_before = h.fake.lease(&lease_session).unwrap().events.len();
    assert_gate_refused(session.pause(), "pause");
    assert_eq!(session.state(), SessionState::Playing);
    assert!(!session.mpv().snapshot().pause);
    assert!(session.mpv().snapshot().is_playing());
    let before = session.position_ms();
    assert_gate_refused(session.seek(before + 3000), "seek");
    let after = session.position_ms();
    assert!(after < before + 1500, "denied seek jumped to {after}");
    assert_eq!(
        h.fake.lease(&lease_session).unwrap().events.len(),
        events_before
    );

    session.stop().expect("stop still works with wrong binding");
    assert!(session.mpv().is_shutdown());
    assert!(h.fake.active_lease().is_none());
}

fn gate_base_input() -> serde_json::Value {
    serde_json::json!({
        "owner_id": "owner-gate",
        "encoder_id": "direct",
        "destination_id": "local",
        "session_id": "session-gate",
        "generation": 1,
        "sequence": 0,
        "feedback": true,
        "writer_count": 1,
        "stop_reachable": true,
        "status_available": true,
        "operation": "play",
        "state": "ready"
    })
}

fn gate_admit(value: &serde_json::Value) -> bool {
    ozma_media_intent::admit_playback(&serde_json::to_vec(value).unwrap())
}

#[test]
fn core_gate_accepts_initial_ready_and_rejects_stale_or_wrong_feedback() {
    let base = gate_base_input();
    assert!(gate_admit(&base), "initial ready seq0 play must be admitted");

    let mut playing = base.clone();
    playing["state"] = "playing".into();
    playing["sequence"] = 2.into();
    playing["operation"] = "pause".into();
    assert!(gate_admit(&playing), "confirmed playing pause must be admitted");

    let mut paused = base.clone();
    paused["state"] = "paused".into();
    paused["sequence"] = 3.into();
    paused["operation"] = "resume".into();
    assert!(gate_admit(&paused), "confirmed paused resume must be admitted");

    for (state, operation) in [
        ("playing", "pause"),
        ("playing", "seek"),
        ("paused", "resume"),
        ("paused", "seek"),
    ] {
        let mut stale = base.clone();
        stale["state"] = state.into();
        stale["operation"] = operation.into();
        stale["sequence"] = 0.into();
        assert!(
            !gate_admit(&stale),
            "playing/paused with stale seq0 must be refused: {state}/{operation}"
        );
    }

    for (key, value) in [
        ("feedback", serde_json::json!(false)),
        ("writer_count", serde_json::json!(0)),
        ("writer_count", serde_json::json!(2)),
        ("stop_reachable", serde_json::json!(false)),
        ("status_available", serde_json::json!(false)),
        ("generation", serde_json::json!(0)),
    ] {
        let mut wrong = base.clone();
        wrong[key] = value;
        assert!(!gate_admit(&wrong), "wrong {key} feedback must be refused");
    }

    for state in ["unknown", "ended", "failed"] {
        let mut wrong = base.clone();
        wrong["state"] = state.into();
        assert!(!gate_admit(&wrong), "state {state} must be refused");
    }

    for key in ["owner_id", "encoder_id", "destination_id", "session_id"] {
        let mut wrong = base.clone();
        wrong[key] = "  ".into();
        assert!(!gate_admit(&wrong), "blank {key} must be refused");
    }

    let mut extra = base.clone();
    extra["extra"] = serde_json::json!(true);
    assert!(!gate_admit(&extra), "extra field must be refused");
    assert!(!ozma_media_intent::admit_playback(&[0xff, 0x00, 0xfe]));
    assert!(!ozma_media_intent::admit_playback(b""));
}

#[test]
fn mpv_status_unavailable_refuses_effects_but_safety_stop_still_works() {
    let h = harness();
    let selection = select_direct(&h.api);
    let mut session = PlaybackSession::start(
        h.api.clone(),
        selection,
        session_config(&h.state_dir.path, "owner-gate-no-status", None),
    )
    .expect("start playback");
    let lease_session = session.status().lease_session_id;
    assert_eq!(session.state(), SessionState::Playing);
    let events_before = h.fake.lease(&lease_session).unwrap().events.len();

    // With mpv IPC/status feedback gone, status_available is false and the
    // gate must refuse pause/seek before any effect.
    session.mpv().shutdown();
    assert_gate_refused(session.pause(), "pause");
    assert_gate_refused(session.seek(2000), "seek");
    assert_eq!(
        h.fake.lease(&lease_session).unwrap().events.len(),
        events_before,
        "denied effects must not send lease events"
    );

    session.stop().expect("safety stop must work without status feedback");
    assert_eq!(session.state(), SessionState::Closed);
    assert!(session.mpv().is_shutdown());
    assert_eq!(h.fake.lease(&lease_session).unwrap().state, "closed");
    assert!(h.fake.active_lease().is_none());
}

#[test]
fn disabled_stop_path_refuses_effects_while_teardown_still_stops_and_kills() {
    let h = harness();
    let selection = select_direct(&h.api);
    let mut session = PlaybackSession::start(
        h.api.clone(),
        selection,
        session_config(&h.state_dir.path, "owner-gate-no-stop", None),
    )
    .expect("start playback");
    let lease_session = session.status().lease_session_id;
    let mpv_pid = session.status().mpv_pid;
    assert_eq!(session.state(), SessionState::Playing);
    assert!(session.mpv().stop_path_available());
    assert!(session.lease().is_active());
    assert!(session.mpv().snapshot().status_observed);

    session.mpv().disable_stop_path_for_test(true);
    assert!(!session.mpv().stop_path_available());
    // Status feedback and lease health remain independently available; only
    // the real stop witness is disabled.
    assert!(session.mpv().snapshot().status_observed);
    assert!(session.lease().is_active());
    let events_before = h.fake.lease(&lease_session).unwrap().events.len();

    assert_gate_refused(session.pause(), "pause");
    assert_gate_refused(session.seek(2000), "seek");
    assert_eq!(session.state(), SessionState::Playing);
    assert!(session.mpv().snapshot().is_playing());
    assert_eq!(
        h.fake.lease(&lease_session).unwrap().events.len(),
        events_before,
        "denied effects must not send lease events"
    );

    // Even with the stop witness unavailable, teardown must still attempt to
    // stop/kill mpv and release the lease.
    session.stop().expect("teardown must not be blocked by gate");
    assert_eq!(session.state(), SessionState::Closed);
    assert!(session.mpv().is_shutdown());
    assert!(
        !std::path::Path::new(&format!("/proc/{mpv_pid}")).exists(),
        "mpv child {mpv_pid} was not stopped/reaped"
    );
    assert_eq!(h.fake.lease(&lease_session).unwrap().state, "closed");
    assert!(h.fake.active_lease().is_none());
}
