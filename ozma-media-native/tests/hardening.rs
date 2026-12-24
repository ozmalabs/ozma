// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Hardening tests for short-deadline leases, delayed/blocking responses,
//! event storms, controller receipts, stale progress after loss, and mpv
//! device/feedback invalidation.

mod common;

use common::{
    first_non_default_mpv_audio_device, generate_clip, generate_hls, wait_until, FakeController,
    TempDir, EDITION_ID, OFFER_ID, PROVIDER_ITEM_ID, WORK_ID,
};
use ozma_media_native::api::{ApiClient, ApiError};
use ozma_media_native::lease::{LeaseConfig, LeaseError, LeaseManager, LeaseState};
use ozma_media_native::mpv::MpvConfig;
use ozma_media_native::progress::{LocalProgressStore, ProgressIdentity};
use ozma_media_native::session::{PlaybackSession, SessionConfig, SessionError, SessionState};
use ozma_media_native::util::Secret;
use std::fs;
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

fn light_fixture(prefix: &str) -> (TempDir, FakeController, Arc<ApiClient>) {
    let dir = TempDir::new(prefix);
    let dummy = dir.path.join("dummy.bin");
    fs::write(&dummy, b"not-media").unwrap();
    let fake = FakeController::start(&dummy, &dir.path);
    let api = Arc::new(
        ApiClient::new(&fake.base_url(), Some(Secret::new(fake.token().to_string()))).unwrap(),
    );
    (dir, fake, api)
}

struct MediaHarness {
    _media_dir: TempDir,
    state_dir: TempDir,
    fake: FakeController,
    api: Arc<ApiClient>,
}

fn media_harness() -> MediaHarness {
    let media_dir = TempDir::new("ozma-media-hardening-media");
    let clip = generate_clip(&media_dir.path);
    let hls = generate_hls(&media_dir.path, &clip);
    let fake = FakeController::start(&clip, &hls);
    let api = Arc::new(
        ApiClient::new(&fake.base_url(), Some(Secret::new(fake.token().to_string()))).unwrap(),
    );
    let state_dir = TempDir::new("ozma-media-hardening-state");
    MediaHarness {
        _media_dir: media_dir,
        state_dir,
        fake,
        api,
    }
}

fn select_direct(api: &ApiClient) -> ozma_media_native::api::OfferSelection {
    api.select_offer(WORK_ID, Some(EDITION_ID), None, None, None, None)
        .expect("select offer")
}

fn session_config(
    state_dir: &Path,
    owner_id: &str,
    heartbeat: Duration,
    ttl: Duration,
    progress: Duration,
    device: &str,
) -> SessionConfig {
    SessionConfig {
        owner_id: owner_id.to_string(),
        destination_id: device.to_string(),
        hls: false,
        audio_stream_index: None,
        subtitle_stream_index: None,
        start_position_ms: None,
        mpv: MpvConfig {
            binary: "mpv".into(),
            headless: true,
            extra_args: Vec::new(),
            startup_timeout: Duration::from_secs(5),
        },
        lease: LeaseConfig {
            heartbeat_interval: heartbeat,
            ttl,
            max_failures: 3,
        },
        progress_interval: progress,
        monitor_tick: Duration::from_millis(10),
        startup_timeout: Duration::from_secs(12),
        state_dir: state_dir.to_path_buf(),
        expected_edition_id: None,
        intent: None,
    }
}

fn identity(api: &ApiClient) -> ProgressIdentity {
    ProgressIdentity::scoped(
        WORK_ID,
        EDITION_ID,
        Some(PROVIDER_ITEM_ID.into()),
        api.origin(),
        "viewer:test",
    )
}

#[test]
fn delayed_open_past_ttl_is_rejected_without_authorizing_playback() {
    let (_dir, fake, api) = light_fixture("ozma-media-open-delay");
    fake.set_open_response_delay(Duration::from_millis(600));
    let lease = LeaseManager::open(
        api.clone(),
        LeaseConfig {
            heartbeat_interval: Duration::from_secs(10),
            ttl: Duration::from_millis(150),
            max_failures: 3,
        },
        OFFER_ID,
        "owner-delayed-open",
        "direct",
        "local",
    );
    assert!(matches!(lease, Err(LeaseError::Lost(_))), "unexpected open result: {lease:?}");
}

#[test]
fn heartbeat_renewal_uses_send_time_not_response_time() {
    let (_dir, fake, api) = light_fixture("ozma-media-hb-send");
    fake.set_heartbeat_response_delay(Some(Duration::from_millis(120)));
    let lease = LeaseManager::open(
        api.clone(),
        LeaseConfig {
            heartbeat_interval: Duration::from_secs(10),
            ttl: Duration::from_millis(300),
            max_failures: 3,
        },
        OFFER_ID,
        "owner-hb-send",
        "direct",
        "local",
    )
    .expect("open lease");
    let sent = Instant::now();
    let response = lease.heartbeat(10).expect("delayed heartbeat accepted before expiry");
    assert_eq!(response.sequence, 1);
    let received = sent.elapsed();
    assert!(received >= Duration::from_millis(100), "mock did not delay response: {received:?}");
    // From receive time the 300ms TTL would still have ~180ms left; from send
    // time it expires at 300ms, so after ~340ms the lease must be lost.
    let sleep = Duration::from_millis(340).saturating_sub(sent.elapsed());
    thread::sleep(sleep);
    assert!(lease.check_ttl(), "lease must expire from heartbeat send time");
    assert_eq!(lease.state(), LeaseState::Lost);
    assert!(!lease.is_active());
}

#[test]
fn blocking_heartbeat_response_cannot_authorize_expired_lease() {
    let (_dir, fake, api) = light_fixture("ozma-media-hb-late");
    fake.set_heartbeat_response_delay(Some(Duration::from_millis(800)));
    let lease = LeaseManager::open(
        api.clone(),
        LeaseConfig {
            heartbeat_interval: Duration::from_secs(10),
            ttl: Duration::from_millis(150),
            max_failures: 3,
        },
        OFFER_ID,
        "owner-hb-late",
        "direct",
        "local",
    )
    .expect("open lease");
    let started = Instant::now();
    let result = lease.heartbeat(20);
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_millis(500),
        "blocking heartbeat blocked past TTL: {elapsed:?}"
    );
    assert!(
        matches!(result, Err(LeaseError::Lost(_))),
        "late/blocking heartbeat must lose lease, got {result:?}"
    );
    assert_eq!(lease.state(), LeaseState::Lost);
    assert!(!lease.is_active());
    assert!(matches!(
        lease.send_event("playing", 100),
        Err(LeaseError::Lost(_))
    ));
    let debug = format!("{lease:?}");
    assert!(debug.contains("state: Lost") && !debug.contains("owner-hb-late"), "{debug}");
}

#[test]
fn controller_generation_and_sequence_receipt_mismatches_invalidate_lease() {
    let (_dir, fake, api) = light_fixture("ozma-media-receipt");
    let config = LeaseConfig {
        heartbeat_interval: Duration::from_secs(10),
        ttl: Duration::from_secs(30),
        max_failures: 3,
    };
    for (owner, bad_generation, bad_sequence) in [
        ("owner-bad-generation", true, false),
        ("owner-bad-sequence", false, true),
    ] {
        let lease = LeaseManager::open(
            api.clone(),
            config.clone(),
            OFFER_ID,
            owner,
            "direct",
            "local",
        )
        .expect("open lease");
        fake.mismatch_next_event_receipt(bad_generation, bad_sequence);
        let result = lease.send_event("playing", 0);
        assert!(
            matches!(result, Err(LeaseError::Lost(_))),
            "receipt mismatch must lose lease, got {result:?}"
        );
        assert_eq!(lease.state(), LeaseState::Lost);
        assert!(!lease.is_active());
        assert_eq!(lease.next_sequence(), 2);
        let error = lease.last_error().unwrap_or_default();
        assert!(error.contains("mismatch"), "{error}");
    }
    fake.revoke_active_lease();
}

#[test]
fn heartbeat_survives_frequent_control_event_storm() {
    let h = media_harness();
    h.fake.set_lease_ttl(Duration::from_millis(1600));
    let selection = select_direct(&h.api);
    let config = session_config(
        &h.state_dir.path,
        "owner-storm",
        Duration::from_millis(250),
        Duration::from_millis(1100),
        Duration::from_secs(30),
        "local",
    );
    let mut session =
        PlaybackSession::start(h.api.clone(), selection, config).expect("start storm session");
    let lease_session = session.status().lease_session_id;
    let deadline = Instant::now() + Duration::from_millis(1600);
    let mut controls = 0u32;
    let mut target_ms = 1000u64;
    while Instant::now() < deadline {
        session.seek(target_ms).expect("seek under storm");
        target_ms = if target_ms == 1000 { 2000 } else { 1000 };
        if controls % 2 == 0 {
            session.pause().expect("pause under storm");
            session.resume_playback().expect("resume under storm");
        }
        controls += 1;
        let _ = session.reconcile();
        assert!(
            matches!(session.state(), SessionState::Playing | SessionState::Paused),
            "lease expired under control storm: {:?}",
            session.status()
        );
        thread::sleep(Duration::from_millis(10));
    }
    assert!(controls >= 10, "not enough control pressure: {controls}");
    let lease = h.fake.lease(&lease_session).expect("fake lease");
    let heartbeats = lease
        .events
        .iter()
        .filter(|(event, _)| event == "heartbeat")
        .count();
    assert!(
        heartbeats >= 3,
        "frequent controls starved heartbeats; events={:?}",
        lease.events
    );
    assert!(!session.is_lease_lost());
    assert_eq!(session.state(), SessionState::Playing);
    session.stop().expect("stop storm session");
}

#[test]
fn blocking_heartbeat_response_stops_real_playback_at_ttl() {
    let h = media_harness();
    h.fake.set_heartbeat_response_delay(Some(Duration::from_millis(3000)));
    let selection = select_direct(&h.api);
    let config = session_config(
        &h.state_dir.path,
        "owner-blocked-hb",
        Duration::from_millis(80),
        Duration::from_millis(1200),
        Duration::from_secs(30),
        "local",
    );
    let mut session =
        PlaybackSession::start(h.api.clone(), selection, config).expect("start blocked heartbeat session");
    let lease_session = session.status().lease_session_id;
    assert!(wait_until(
        || h.fake
            .lease(&lease_session)
            .map(|lease| lease.events.iter().any(|(event, _)| event == "heartbeat"))
            .unwrap_or(false),
        Duration::from_secs(2)
    ));
    let started = Instant::now();
    let lost = session
        .wait_for(|status| status.state == SessionState::Lost, Duration::from_secs(4))
        .expect("wait lost");
    assert!(lost, "session stayed alive on blocked heartbeat: {:?}", session.status());
    assert!(
        started.elapsed() < Duration::from_millis(2200),
        "session waited for delayed response instead of TTL: {:?}",
        started.elapsed()
    );
    let status = session.status();
    assert_eq!(status.lease_state, LeaseState::Lost);
    assert!(!status.intent_bound);
    assert!(session.mpv().is_shutdown());
    assert!(!session.mpv().snapshot().is_playing());
    assert!(matches!(
        session.pause(),
        Err(SessionError::Lease(_) | SessionError::NotPlaying(_))
    ));
}

#[test]
fn loss_teardown_never_overwrites_newer_progress() {
    let h = media_harness();
    let selection = select_direct(&h.api);
    let config = session_config(
        &h.state_dir.path,
        "owner-stale-progress",
        Duration::from_millis(200),
        Duration::from_secs(30),
        Duration::from_secs(30),
        "local",
    );
    let session =
        PlaybackSession::start(h.api.clone(), selection, config).expect("start progress session");
    thread::sleep(Duration::from_millis(350));
    let lease_session = session.status().lease_session_id;
    assert!(h.fake.revoke_active_lease());
    assert!(h.fake.lease(&lease_session).is_some());
    // A newer owner session has advanced both controller and local progress.
    h.fake.set_progress(4321, 8000);
    let store = LocalProgressStore::open(&h.state_dir.path).unwrap();
    let ident = identity(&h.api);
    store.put(&ident, 4321, 8000).unwrap();
    // Drop triggers best-effort teardown without an explicit reconcile first.
    drop(session);
    assert_eq!(h.fake.progress(), Some((4321, 8000)), "stale final progress overwrote controller");
    let local = LocalProgressStore::open(&h.state_dir.path)
        .unwrap()
        .get(&ident)
        .expect("local progress");
    assert_eq!(local.position_ms, 4321, "stale final progress overwrote local fallback");
}

#[test]
fn mpv_audio_device_change_invalidates_session_without_retargeting() {
    let h = media_harness();
    let device = first_non_default_mpv_audio_device();
    let selection = select_direct(&h.api);
    let config = session_config(
        &h.state_dir.path,
        "owner-device-change",
        Duration::from_millis(200),
        Duration::from_secs(30),
        Duration::from_secs(30),
        &device,
    );
    let mut session = PlaybackSession::start(h.api.clone(), selection, config)
        .expect("start destination session");
    let lease_session = session.status().lease_session_id;
    assert_eq!(session.mpv().current_audio_device().unwrap(), device);
    let socket = session.mpv().socket_dir().join("sock");
    let mut stream = UnixStream::connect(&socket).expect("connect mpv IPC");
    stream
        .write_all(b"{\"command\":[\"set_property\",\"audio-device\",\"auto\"]}\n")
        .expect("write mpv IPC");
    stream.flush().unwrap();
    let lost = session
        .wait_for(|status| status.state == SessionState::Lost, Duration::from_secs(3))
        .expect("wait device invalidation");
    assert!(lost, "device change was not detected: {:?}", session.status());
    let status = session.status();
    assert_eq!(status.destination_id, device, "destination label was silently retargeted");
    assert_eq!(status.lease_state, LeaseState::Lost);
    assert!(!status.intent_bound);
    assert!(session.mpv().is_shutdown());
    assert!(matches!(
        session.seek(1000),
        Err(SessionError::Lease(_) | SessionError::NotPlaying(_))
    ));
    let lease = h.fake.lease(&lease_session).expect("fake lease");
    assert_eq!(lease.state, "lost");
    assert!(h.fake.active_lease().is_none());
    assert!(lease.events.iter().any(|(event, _)| event == "lost"));
}

#[test]
fn mpv_feedback_loss_invalidates_session_and_lease() {
    let h = media_harness();
    let selection = select_direct(&h.api);
    let config = session_config(
        &h.state_dir.path,
        "owner-mpv-feedback",
        Duration::from_millis(200),
        Duration::from_secs(30),
        Duration::from_secs(30),
        "local",
    );
    let mut session = PlaybackSession::start(h.api.clone(), selection, config)
        .expect("start feedback session");
    let lease_session = session.status().lease_session_id;
    let pid = session.status().mpv_pid;
    let killed = Command::new("kill")
        .args(["-9", &pid.to_string()])
        .status()
        .expect("kill mpv");
    assert!(killed.success(), "kill -9 failed");
    let lost = session
        .wait_for(|status| status.state == SessionState::Lost, Duration::from_secs(3))
        .expect("wait feedback loss");
    assert!(lost, "mpv feedback loss was not detected: {:?}", session.status());
    assert!(session.mpv().snapshot().feedback_lost);
    let status = session.status();
    assert_eq!(status.lease_state, LeaseState::Lost);
    assert!(!status.intent_bound);
    assert!(session.mpv().is_shutdown());
    assert!(!session.mpv().snapshot().is_playing());
    let lease = h.fake.lease(&lease_session).expect("fake lease");
    assert_eq!(lease.state, "lost");
    assert!(h.fake.active_lease().is_none());
    assert!(matches!(
        session.pause(),
        Err(SessionError::Lease(_) | SessionError::NotPlaying(_))
    ));
}


#[test]
fn session_receipt_mismatch_invalidates_without_stale_progress() {
    let h = media_harness();
    let selection = select_direct(&h.api);
    let config = session_config(
        &h.state_dir.path,
        "owner-session-receipt",
        Duration::from_secs(10),
        Duration::from_secs(30),
        Duration::from_secs(30),
        "local",
    );
    let mut session = PlaybackSession::start(h.api.clone(), selection, config)
        .expect("start receipt session");
    let lease_session = session.status().lease_session_id;
    h.fake.mismatch_next_event_receipt(false, true);
    let result = session.seek(1000);
    assert!(
        matches!(result, Err(SessionError::Lease(LeaseError::Lost(_)))),
        "unexpected seek result: {result:?}"
    );
    let status = session.status();
    assert_eq!(status.state, SessionState::Lost);
    assert_eq!(status.lease_state, LeaseState::Lost);
    assert!(!status.intent_bound);
    assert!(session.mpv().is_shutdown());
    let error = status.lease_error.unwrap_or_default();
    assert!(error.contains("mismatch"), "{error}");
    assert!(h.fake.progress().is_none(), "lost session wrote stale progress");
    assert_eq!(h.fake.lease(&lease_session).unwrap().last_sequence, 2);
    h.fake.revoke_active_lease();
}

#[test]
fn explicit_stop_after_revoke_does_not_write_stale_progress() {
    let h = media_harness();
    let selection = select_direct(&h.api);
    let config = session_config(
        &h.state_dir.path,
        "owner-stop-stale",
        Duration::from_secs(10),
        Duration::from_secs(30),
        Duration::from_secs(30),
        "local",
    );
    let mut session = PlaybackSession::start(h.api.clone(), selection, config)
        .expect("start stop progress session");
    let lease_session = session.status().lease_session_id;
    thread::sleep(Duration::from_millis(300));
    assert!(h.fake.revoke_active_lease());
    h.fake.set_progress(4321, 8000);
    let store = LocalProgressStore::open(&h.state_dir.path).unwrap();
    let ident = identity(&h.api);
    store.put(&ident, 4321, 8000).unwrap();
    assert!(matches!(
        session.stop(),
        Err(SessionError::Lease(LeaseError::Lost(_)))
    ));
    assert_eq!(
        h.fake.progress(),
        Some((4321, 8000)),
        "stale final progress overwrote controller after stop loss"
    );
    let local = LocalProgressStore::open(&h.state_dir.path)
        .unwrap()
        .get(&ident)
        .expect("local progress");
    assert_eq!(local.position_ms, 4321);
    assert_eq!(session.state(), SessionState::Lost);
    let lease = h.fake.lease(&lease_session).expect("fake lease");
    assert_eq!(lease.state, "lost");
}


fn hls_config(state_dir: &Path, owner_id: &str, start_ms: Option<u64>) -> SessionConfig {
    let mut config = session_config(
        state_dir,
        owner_id,
        Duration::from_millis(200),
        Duration::from_secs(30),
        Duration::from_secs(30),
        "local",
    );
    config.hls = true;
    config.start_position_ms = start_ms;
    config
}

fn hls_id_of(session: &PlaybackSession) -> String {
    session
        .status()
        .hls_session_id
        .expect("HLS session id")
}

fn last_request_index(h: &MediaHarness, method: &str, path: &str) -> Option<usize> {
    h.fake
        .requests()
        .iter()
        .enumerate()
        .rev()
        .find(|(_, request)| request.method == method && request.path == path)
        .map(|(index, _)| index)
}

#[test]
fn hls_terminal_end_saves_progress_before_deleting_session() {
    let h = media_harness();
    let selection = select_direct(&h.api);
    let mut session = PlaybackSession::start(
        h.api.clone(),
        selection,
        hls_config(&h.state_dir.path, "owner-hls-ended", Some(7000)),
    )
    .expect("start HLS near end");
    let lease_session = session.status().lease_session_id;
    let hls_id = hls_id_of(&session);
    let ended = session
        .wait_for(|status| status.state == SessionState::Ended, Duration::from_secs(10))
        .expect("wait HLS ended");
    assert!(ended, "HLS session did not reach Ended: {:?}", session.status());
    let lease = h.fake.lease(&lease_session).expect("fake lease");
    assert_eq!(lease.state, "ended");
    assert!(h.fake.hls_deleted().contains(&hls_id));
    let (position, duration) = h.fake.progress().expect("HLS terminal progress was saved");
    assert!(position >= 7000 && position <= duration, "progress {position}/{duration}");
    assert!(session.warnings().is_empty(), "warnings: {:?}", session.warnings());
    let save = last_request_index(&h, "POST", "/api/v1/media/progress")
        .expect("progress save request");
    let delete = last_request_index(&h, "DELETE", &format!("/api/v1/media/hls/{hls_id}"))
        .expect("HLS delete request");
    assert!(save < delete, "progress save {save} must precede HLS delete {delete}");
}

#[test]
fn hls_explicit_stop_saves_progress_before_deleting_session() {
    let h = media_harness();
    let selection = select_direct(&h.api);
    let mut session = PlaybackSession::start(
        h.api.clone(),
        selection,
        hls_config(&h.state_dir.path, "owner-hls-stop", None),
    )
    .expect("start HLS");
    let lease_session = session.status().lease_session_id;
    let hls_id = hls_id_of(&session);
    thread::sleep(Duration::from_millis(450));
    let stopped = session.stop().expect("stop HLS");
    assert!(stopped > 0, "stopped at {stopped}");
    let lease = h.fake.lease(&lease_session).expect("fake lease");
    assert_eq!(lease.state, "closed");
    assert!(h.fake.hls_deleted().contains(&hls_id));
    let (position, duration) = h.fake.progress().expect("HLS stop progress was saved");
    assert!(position > 0 && position <= duration, "progress {position}/{duration}");
    assert!(session.mpv().is_shutdown());
    let save = last_request_index(&h, "POST", "/api/v1/media/progress")
        .expect("progress save request");
    let delete = last_request_index(&h, "DELETE", &format!("/api/v1/media/hls/{hls_id}"))
        .expect("HLS delete request");
    assert!(save < delete, "progress save {save} must precede HLS delete {delete}");
}

#[test]
fn hls_drop_saves_progress_before_deleting_session() {
    let h = media_harness();
    let selection = select_direct(&h.api);
    let lease_session;
    let hls_id;
    {
        let session = PlaybackSession::start(
            h.api.clone(),
            selection,
            hls_config(&h.state_dir.path, "owner-hls-drop", None),
        )
        .expect("start HLS");
        lease_session = session.status().lease_session_id;
        hls_id = hls_id_of(&session);
        thread::sleep(Duration::from_millis(500));
    }
    assert!(wait_until(
        || h.fake.hls_deleted().contains(&hls_id),
        Duration::from_secs(3)
    ));
    let lease = h.fake.lease(&lease_session).expect("fake lease");
    assert_eq!(lease.state, "closed");
    let (position, duration) = h.fake.progress().expect("HLS drop progress was saved");
    assert!(position > 0 && position <= duration, "progress {position}/{duration}");
    let save = last_request_index(&h, "POST", "/api/v1/media/progress")
        .expect("progress save request");
    let delete = last_request_index(&h, "DELETE", &format!("/api/v1/media/hls/{hls_id}"))
        .expect("HLS delete request");
    assert!(save < delete, "progress save {save} must precede HLS delete {delete}");
}

#[test]
fn final_progress_save_failure_is_surfaced_and_cleanup_still_runs() {
    let h = media_harness();
    let selection = select_direct(&h.api);
    let mut session = PlaybackSession::start(
        h.api.clone(),
        selection,
        hls_config(&h.state_dir.path, "owner-save-fail", None),
    )
    .expect("start HLS");
    let lease_session = session.status().lease_session_id;
    let hls_id = hls_id_of(&session);
    thread::sleep(Duration::from_millis(350));
    h.fake.fail_next_progress_save(500);
    let result = session.stop();
    match result {
        Err(SessionError::Api(ApiError::Http { status, .. })) => assert_eq!(status, 500),
        other => panic!("expected surfaced progress save failure, got {other:?}"),
    }
    let status = session.status();
    assert_eq!(status.state, SessionState::Closed);
    assert_eq!(status.lease_state, LeaseState::Closed);
    assert!(
        status
            .warnings
            .iter()
            .any(|warning| warning.contains("final progress save failed")),
        "warnings: {:?}",
        status.warnings
    );
    assert!(status.warnings.iter().any(|w| w.contains("500")), "{:?}", status.warnings);
    assert_eq!(h.fake.lease(&lease_session).unwrap().state, "closed");
    assert!(h.fake.hls_deleted().contains(&hls_id));
    assert!(h.fake.progress().is_none());
    assert!(session.mpv().is_shutdown());
}

#[test]
fn transient_unconfirmed_close_does_not_claim_or_save_final_progress() {
    let h = media_harness();
    let selection = select_direct(&h.api);
    let mut session = PlaybackSession::start(
        h.api.clone(),
        selection,
        hls_config(&h.state_dir.path, "owner-close-unconfirmed", None),
    )
    .expect("start HLS");
    let lease_session = session.status().lease_session_id;
    let hls_id = hls_id_of(&session);
    thread::sleep(Duration::from_millis(350));
    h.fake.fail_next_close_event(503);
    assert!(
        matches!(
            session.stop(),
            Err(SessionError::Lease(LeaseError::Lost(_)))
        ),
        "unconfirmed close must be surfaced to the caller"
    );
    let status = session.status();
    assert_eq!(status.state, SessionState::Lost);
    assert_eq!(status.lease_state, LeaseState::Lost);
    assert_ne!(status.lease_state, LeaseState::Closed);
    assert!(h.fake.progress().is_none(), "unconfirmed close saved final progress");
    let progress_post = h
        .fake
        .requests()
        .iter()
        .filter(|r| r.method == "POST" && r.path == "/api/v1/media/progress")
        .count();
    assert_eq!(progress_post, 0, "no progress POST allowed after unconfirmed close");
    let lease = h.fake.lease(&lease_session).expect("fake lease");
    assert!(lease.events.iter().all(|(event, _)| event != "closed"));
    assert!(h.fake.hls_deleted().contains(&hls_id));
    assert!(session.mpv().is_shutdown());
    assert!(h.fake.revoke_active_lease());
}
