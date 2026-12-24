// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! End-to-end native playback tests: local fake controller + synthetic clip
//! and synthetic HLS + real mpv IPC with headless null outputs.

mod common;

use common::{
    directory_contains, first_non_default_mpv_audio_device, generate_clip, generate_hls,
    process_cmdlines_containing, wait_until, FakeController, TempDir, EDITION_ID, OFFER_ID,
    PROVIDER_ITEM_ID, TOKEN, WORK_ID,
};
use ozma_media_native::api::ApiClient;
use ozma_media_native::lease::{LeaseConfig, LeaseManager, LeaseState};
use ozma_media_native::mpv::MpvConfig;
use ozma_media_native::progress::{
    lookup_resume_progress, LocalProgressStore, ProgressIdentity,
};
use ozma_media_native::session::{PlaybackSession, SessionConfig, SessionError, SessionState};
use ozma_media_native::util::Secret;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

struct Harness {
    _media_dir: TempDir,
    state_dir: TempDir,
    fake: FakeController,
    api: Arc<ApiClient>,
}

fn harness() -> Harness {
    let media_dir = TempDir::new("ozma-media-native-e2e-media");
    let clip = generate_clip(&media_dir.path);
    let hls = generate_hls(&media_dir.path, &clip);
    let fake = FakeController::start(&clip, &hls);
    let api = Arc::new(
        ApiClient::new(&fake.base_url(), Some(Secret::new(fake.token().to_string()))).unwrap(),
    );
    let state_dir = TempDir::new("ozma-media-native-e2e-state");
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
    hls: bool,
    start_position_ms: Option<u64>,
    heartbeat_ms: u64,
    progress_ms: u64,
) -> SessionConfig {
    SessionConfig {
        owner_id: owner_id.to_string(),
        destination_id: "local".into(),
        hls,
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
            heartbeat_interval: Duration::from_millis(heartbeat_ms),
            ttl: Duration::from_secs(60),
            max_failures: 3,
        },
        progress_interval: Duration::from_millis(progress_ms),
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
fn direct_playback_resume_pause_seek_heartbeat_progress_lease_and_secrets() {
    let h = harness();
    h.fake.set_progress(1200, 8000);

    let store = LocalProgressStore::open(&h.state_dir.path).unwrap();
    let lookup = lookup_resume_progress(&h.api, &store, &identity(&h.api));
    assert_eq!(lookup.position_ms, Some(1200));
    assert_eq!(lookup.source, "controller");
    assert!(lookup.warning.is_none());

    let selection = select_direct(&h.api);
    let config = session_config(
        &h.state_dir.path,
        "owner-direct",
        false,
        lookup.position_ms,
        150,
        200,
    );
    let mut session =
        PlaybackSession::start(h.api.clone(), selection, config).expect("start direct playback");

    let status = session.status();
    assert_eq!(status.state, SessionState::Playing);
    assert_eq!(status.encoder_id, "direct");
    assert_eq!(status.destination_id, "local");
    assert_eq!(status.mpv_audio_device, None);
    assert_eq!(status.owner_id, "owner-direct");
    assert_eq!(status.intent_state, 2);
    assert_eq!(status.intent_state_name, "playing");
    assert!(status.intent_bound);
    assert_eq!(status.intent_generation, 1);
    assert!(status.intent_sequence >= 4);
    assert!(status.position_ms >= 900 && status.position_ms < 5000, "resume position {}", status.position_ms);
    assert!(status.duration_ms >= 7000);
    let lease_session = status.lease_session_id.clone();
    let opened = h.fake.lease(&lease_session).expect("fake lease");
    assert_eq!(opened.encoder_id, "direct");
    assert_eq!(opened.destination_id, "local");
    assert_eq!(opened.owner_id, "owner-direct");
    assert_eq!(opened.generation, 1);
    assert!(opened.events.iter().any(|(event, pos)| event == "seeked" && *pos >= 1000));
    assert!(opened.events.iter().any(|(event, _)| event == "playing"));
    let lease_token = opened.lease_token.clone();
    assert!(lease_token.len() >= 32);

    // The mpv process argv and every state file must be credential-free.
    let mpv_pid = session.status().mpv_pid;
    let cmdline = fs::read(format!("/proc/{mpv_pid}/cmdline"))
        .map(|b| String::from_utf8_lossy(&b).replace('\0', " "))
        .unwrap_or_default();
    assert!(!cmdline.contains(TOKEN), "controller token leaked in mpv argv: {cmdline}");
    assert!(!cmdline.contains(&lease_token), "lease token leaked in mpv argv: {cmdline}");
    assert!(!cmdline.contains(&h.api.origin().to_string()), "mpv argv points at controller: {cmdline}");
    assert!(process_cmdlines_containing(TOKEN).is_empty());
    assert!(process_cmdlines_containing(&lease_token).is_empty());
    assert!(!directory_contains(&h.state_dir.path, TOKEN));
    assert!(!directory_contains(&h.state_dir.path, &lease_token));

    // Heartbeat renews the lease; the monitor persists progress remotely.
    assert!(wait_until(
        || {
            let _ = session.reconcile();
            h.fake
                .lease(&lease_session)
                .map(|lease| lease.events.iter().any(|(event, _)| event == "heartbeat"))
                .unwrap_or(false)
        },
        Duration::from_secs(3)
    ));
    assert!(wait_until(
        || {
            let _ = session.reconcile();
            h.fake.progress().map(|(pos, _)| pos > 0).unwrap_or(false)
        },
        Duration::from_secs(3)
    ));

    // Pause holds position and emits intent/lease observations.
    let paused_at = session.pause().expect("pause");
    let status = session.status();
    assert_eq!(status.state, SessionState::Paused);
    assert_eq!(status.intent_state, 3);
    assert!(status.paused);
    let lease = h.fake.lease(&lease_session).unwrap();
    assert_eq!(lease.events.last().map(|(e, _)| e.as_str()), Some("paused"));
    thread::sleep(Duration::from_millis(350));
    let _ = session.reconcile().unwrap();
    let held = session.position_ms();
    assert!(
        (held as i64 - paused_at as i64).abs() <= 400,
        "paused position moved {paused_at} -> {held}"
    );

    session.resume_playback().expect("resume");
    let status = session.status();
    assert_eq!(status.state, SessionState::Playing);
    assert_eq!(status.intent_state, 2);
    let lease = h.fake.lease(&lease_session).unwrap();
    assert_eq!(lease.events.last().map(|(e, _)| e.as_str()), Some("playing"));

    let target_ms = 3500u64;
    let actual = session.seek(target_ms).expect("seek");
    assert!(
        (actual as i64 - target_ms as i64).abs() <= 1200,
        "seek landed at {actual}"
    );
    let status = session.status();
    assert_eq!(status.state, SessionState::Playing);
    let lease = h.fake.lease(&lease_session).unwrap();
    assert_eq!(lease.events.last().map(|(e, _)| e.as_str()), Some("seeked"));
    assert!(
        (lease.events.last().unwrap().1 as i64 - target_ms as i64).abs() <= 1200
    );

    let final_position = session.stop().expect("stop");
    assert!(final_position >= 3000, "final position {final_position}");
    let status = session.status();
    assert_eq!(status.state, SessionState::Closed);
    assert_eq!(status.lease_state, LeaseState::Closed);
    assert!(!status.intent_bound);
    assert_eq!(status.intent_state, 0);
    let closed = h.fake.lease(&lease_session).unwrap();
    assert_eq!(closed.state, "closed");
    let event_names: Vec<&str> = closed.events.iter().map(|(e, _)| e.as_str()).collect();
    // Explicit stop releases the lease with `closed`.
    assert_eq!(event_names.last(), Some(&"closed"));
    assert!(closed.lease_token.len() >= 24);
    assert!(h.fake.active_lease().is_none());
    assert!(session.mpv().is_shutdown());
    let (saved_position, _) = h.fake.progress().expect("progress persisted");
    assert!(saved_position >= 3000, "saved progress {saved_position}");
    let local = LocalProgressStore::open(&h.state_dir.path)
        .unwrap()
        .get(&identity(&h.api))
        .expect("local fallback progress");
    assert!(local.position_ms >= 3000);

    // Reopening after release works and advances the owner generation.
    let reopened = LeaseManager::open(
        h.api.clone(),
        LeaseConfig::default(),
        OFFER_ID,
        "owner-direct",
        "direct",
        "local",
    )
    .expect("reopen lease");
    assert_eq!(reopened.generation(), 2);
    reopened.close(0).unwrap();
}

#[test]
fn hls_playback_with_tracks_selection_and_session_close() {
    let h = harness();
    let tracks = h.api.fetch_tracks(OFFER_ID).expect("tracks");
    assert_eq!(tracks.audio_tracks.len(), 2);
    let audio_index = tracks.audio_tracks[1].stream_index;
    let subtitle_index = tracks.subtitle_tracks[0].stream_index;
    let choice = h
        .api
        .create_hls_session(OFFER_ID, Some(audio_index), Some(subtitle_index))
        .expect("probe HLS create");
    h.api.close_hls_session(&choice.session_id).unwrap();
    assert_eq!(h.fake.hls_deleted().len(), 1);

    let selection = select_direct(&h.api);
    let mut config = session_config(&h.state_dir.path, "owner-hls", true, None, 200, 250);
    config.audio_stream_index = Some(audio_index);
    config.subtitle_stream_index = Some(subtitle_index);
    let mut session =
        PlaybackSession::start(h.api.clone(), selection, config).expect("start HLS playback");

    let status = session.status();
    assert_eq!(status.state, SessionState::Playing);
    let hls_id = status.hls_session_id.clone().expect("hls session id");
    assert_eq!(hls_id.len(), 32);
    assert_eq!(status.encoder_id, hls_id);
    assert_eq!(status.intent_state, 2);
    assert_eq!(status.destination_id, "local");
    assert_eq!(status.mpv_audio_device, None);
    let sessions = h.fake.hls_sessions();
    assert_eq!(sessions.len(), 2);
    let active_hls = sessions
        .iter()
        .find(|s| s.session_id == hls_id && !s.closed)
        .expect("active fake HLS session");
    assert_eq!(active_hls.body["audio_stream_index"], audio_index);
    assert_eq!(active_hls.body["subtitle_stream_index"], subtitle_index);
    let lease = h.fake.active_lease().expect("active lease");
    assert_eq!(lease.session_id, status.lease_session_id);
    assert_eq!(lease.encoder_id, hls_id);
    assert_eq!(lease.destination_id, "local");

    // Playlists and segments pass through the authenticated proxy.
    assert!(h
        .fake
        .requests()
        .iter()
        .any(|r| r.path.ends_with("/master.m3u8")));
    assert!(h
        .fake
        .requests()
        .iter()
        .any(|r| r.path.ends_with(".ts")));

    let paused_at = session.pause().expect("pause HLS");
    assert!(paused_at <= 8000);
    session.resume_playback().expect("resume HLS");
    let actual = session.seek(1500).expect("seek HLS");
    assert!((actual as i64 - 1500).abs() <= 1200, "HLS seek at {actual}");
    let stopped_at = session.stop().expect("stop HLS");
    assert!(stopped_at <= 8000);
    assert!(session.mpv().is_shutdown());
    assert!(h.fake.hls_deleted().contains(&hls_id));
    assert!(h.fake.hls_sessions().iter().all(|s| s.closed || s.session_id != hls_id));
    assert!(h.fake.active_lease().is_none());
    assert!(h
        .fake
        .progress()
        .map(|(position, duration)| duration >= 7000 && position <= duration)
        .unwrap_or(false));

    // Playlist and segment requests all used the configured controller bearer.
    for auth in h.fake.authorizations_for("/api/v1/media/hls/") {
        assert_eq!(auth, Some(format!("Bearer {TOKEN}")));
    }
}

#[test]
fn owner_conflict_rejects_second_session_and_cleans_up_hls() {
    let h = harness();
    let selection = select_direct(&h.api);
    let mut first = PlaybackSession::start(
        h.api.clone(),
        selection.clone(),
        session_config(&h.state_dir.path, "owner-conflict", false, None, 150, 300),
    )
    .expect("first session");
    assert_eq!(first.state(), SessionState::Playing);

    let second = PlaybackSession::start(
        h.api.clone(),
        selection.clone(),
        session_config(&h.state_dir.path, "owner-conflict", true, None, 150, 300),
    );
    match second {
        Err(SessionError::LeaseConflict(detail)) => {
            assert!(detail.contains("playback_lease_conflict"), "{detail}");
        }
        other => panic!("expected lease conflict, got {:?}", other.err()),
    }
    let sessions = h.fake.hls_sessions();
    assert_eq!(sessions.len(), 1);
    assert!(sessions[0].closed, "conflicting session must close its HLS session");
    assert_eq!(h.fake.hls_deleted().len(), 1);
    assert_eq!(h.fake.leases().len(), 1);

    // The first owner lease and playback continue unaffected.
    let _ = first.reconcile().unwrap();
    assert_eq!(first.state(), SessionState::Playing);
    assert!(!first.is_lease_lost());
    first.stop().expect("stop first session");
    assert!(h.fake.active_lease().is_none());
}

#[test]
fn lease_loss_stops_mpv_and_prevents_further_playback_or_control() {
    let h = harness();
    let selection = select_direct(&h.api);
    let mut session = PlaybackSession::start(
        h.api.clone(),
        selection,
        session_config(&h.state_dir.path, "owner-loss", false, None, 120, 300),
    )
    .expect("start session");
    let lease_session = session.status().lease_session_id;
    assert_eq!(session.state(), SessionState::Playing);
    assert!(h.fake.revoke_active_lease());

    assert!(wait_until(
        || {
            let _ = session.reconcile();
            session.state() == SessionState::Lost
        },
        Duration::from_secs(3)
    ));

    let status = session.status();
    assert_eq!(status.state, SessionState::Lost);
    assert_eq!(status.lease_state, LeaseState::Lost);
    assert!(!status.intent_bound);
    assert_eq!(status.intent_state, 0);
    assert!(session.mpv().is_shutdown());
    assert!(!session.mpv().snapshot().is_playing());
    assert_eq!(h.fake.lease(&lease_session).unwrap().state, "lost");
    assert!(h.fake.active_lease().is_none());

    // All controls refuse after lease loss and do not restart playback.
    assert!(matches!(
        session.pause(),
        Err(SessionError::Lease(_) | SessionError::NotPlaying(_))
    ));
    assert!(matches!(
        session.resume_playback(),
        Err(SessionError::Lease(_) | SessionError::NotPlaying(_))
    ));
    assert!(matches!(
        session.seek(2000),
        Err(SessionError::Lease(_) | SessionError::NotPlaying(_))
    ));
    thread::sleep(Duration::from_millis(350));
    assert!(session.mpv().is_shutdown());
    assert!(!session.mpv().snapshot().is_playing());
}

#[test]
fn natural_end_emits_ended_release_and_persists_completed_progress() {
    let h = harness();
    let selection = select_direct(&h.api);
    let mut session = PlaybackSession::start(
        h.api.clone(),
        selection,
        session_config(&h.state_dir.path, "owner-end", false, Some(7000), 150, 300),
    )
    .expect("start near end");
    let lease_session = session.status().lease_session_id;
    let ended = session
        .wait_for(|status| status.state == SessionState::Ended, Duration::from_secs(6))
        .expect("wait ended");
    assert!(ended, "session did not reach Ended: {:?}", session.status());
    let released = h.fake.lease(&lease_session).unwrap();
    // The controller treats `ended` as a terminal release event.
    assert_eq!(released.state, "ended");
    let names: Vec<&str> = released.events.iter().map(|(e, _)| e.as_str()).collect();
    assert_eq!(names.last(), Some(&"ended"), "{names:?}");
    assert!(!names.contains(&"closed"), "terminal ended must not be followed by closed: {names:?}");
    let status = session.status();
    assert_eq!(status.lease_state, LeaseState::Closed);
    assert!(h.fake.active_lease().is_none());
    let (position, duration) = h.fake.progress().expect("final progress");
    assert!(duration >= 7000);
    assert!(position >= 7000 || position == duration);
    assert!(session.mpv().is_shutdown());
}

#[test]
fn drop_teardown_releases_lease_persists_progress_and_stops_mpv() {
    let h = harness();
    let selection = select_direct(&h.api);
    let lease_session;
    {
        let mut session = PlaybackSession::start(
            h.api.clone(),
            selection,
            session_config(&h.state_dir.path, "owner-drop", false, None, 150, 300),
        )
        .expect("start session");
        lease_session = session.status().lease_session_id;
        assert_eq!(session.state(), SessionState::Playing);
        // Give mpv a moment to produce a non-zero position before drop.
        thread::sleep(Duration::from_millis(300));
        let _ = session.reconcile();
    }
    assert!(wait_until(
        || h
            .fake
            .lease(&lease_session)
            .map(|lease| lease.state == "closed")
            .unwrap_or(false),
        Duration::from_secs(3)
    ));
    let lease = h.fake.lease(&lease_session).unwrap();
    assert_eq!(lease.state, "closed");
    assert_eq!(lease.events.last().map(|(event, _)| event.as_str()), Some("closed"));
    assert!(!lease.events.iter().any(|(event, _)| event == "ended"));
    assert!(h.fake.active_lease().is_none());
    assert!(h.fake.progress().is_some());
    let store = LocalProgressStore::open(&h.state_dir.path).unwrap();
    assert!(store.get(&identity(&h.api)).is_some());
    assert!(!directory_contains(&h.state_dir.path, TOKEN));
    assert!(!directory_contains(&h.state_dir.path, &lease.lease_token));
}

#[test]
fn non_default_destination_selects_and_confirms_real_mpv_audio_device() {
    let h = harness();
    let device = first_non_default_mpv_audio_device();
    let selection = select_direct(&h.api);
    let mut config = session_config(&h.state_dir.path, "owner-destination", false, None, 150, 300);
    config.destination_id = device.clone();
    let mut session =
        PlaybackSession::start(h.api.clone(), selection, config).expect("start with mpv audio device");
    let status = session.status();
    assert_eq!(status.state, SessionState::Playing);
    assert_eq!(status.destination_id, device);
    assert_eq!(status.mpv_audio_device.as_deref(), Some(device.as_str()));
    let lease = h.fake.active_lease().expect("active lease");
    assert_eq!(lease.destination_id, device);
    // mpv itself reports the selected audio-device property.
    assert_eq!(session.mpv().current_audio_device().unwrap(), device);
    session.stop().expect("stop destination session");
    assert!(h.fake.active_lease().is_none());
}

#[test]
fn unknown_destination_is_rejected_before_lease_or_playback() {
    let h = harness();
    let selection = select_direct(&h.api);
    let mut config = session_config(&h.state_dir.path, "owner-bad-dest", false, None, 150, 300);
    config.destination_id = "definitely-not-an-mpv-audio-device".into();
    let mut hls_config = config.clone();
    hls_config.hls = true;
    match PlaybackSession::start(h.api.clone(), selection.clone(), hls_config) {
        Err(SessionError::Destination(message)) => {
            assert!(message.contains("not an available mpv audio device"), "{message}");
        }
        other => panic!("expected destination rejection, got {:?}", other.err()),
    }
    assert!(h.fake.leases().is_empty(), "no playback lease may open for a rejected destination");
    assert!(h.fake.active_lease().is_none());
    // The HLS session created before destination validation is closed on rejection.
    let hls_sessions = h.fake.hls_sessions();
    assert_eq!(hls_sessions.len(), 1);
    assert!(hls_sessions[0].closed);
    assert_eq!(h.fake.hls_deleted().len(), 1);
}

#[test]
fn mismatched_edition_selection_is_rejected_before_any_delivery_or_lease() {
    let h = harness();
    let selection = select_direct(&h.api);
    let mut config = session_config(&h.state_dir.path, "owner-edition", false, None, 150, 300);
    config.expected_edition_id = Some("ozma-local:different-edition".into());
    match PlaybackSession::start(h.api.clone(), selection.clone(), config) {
        Err(SessionError::Config(message)) => {
            assert!(message.contains("controller selected edition"), "{message}");
        }
        other => panic!("expected edition mismatch rejection, got {:?}", other.err()),
    }
    assert!(h.fake.leases().is_empty());
    assert!(h.fake.hls_sessions().is_empty());
    assert!(h.fake.progress().is_none());
}

#[test]
fn default_device_alias_does_not_require_audio_device_selection() {
    // "auto" is treated as the default alias and leaves mpv autoselect alone.
    let h = harness();
    let selection = select_direct(&h.api);
    let mut config = session_config(&h.state_dir.path, "owner-auto-dest", false, None, 150, 300);
    config.destination_id = "auto".into();
    let mut session = PlaybackSession::start(h.api.clone(), selection, config).expect("start auto");
    let status = session.status();
    assert_eq!(status.mpv_audio_device, None);
    assert_eq!(h.fake.active_lease().unwrap().destination_id, "auto");
    session.stop().unwrap();
}
