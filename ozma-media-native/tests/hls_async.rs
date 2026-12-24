// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! HLS asynchronous job admission and bounded same-origin status polling.

mod common;

use common::{generate_clip, generate_hls, FakeController, TempDir, OFFER_ID, TOKEN};
use ozma_media_native::api::{ApiClient, ApiError, DEFAULT_HLS_JOB_TIMEOUT};
use ozma_media_native::util::Secret;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn fixture() -> (TempDir, FakeController, Arc<ApiClient>) {
    let dir = TempDir::new("ozma-media-native-hls-async");
    let clip = generate_clip(&dir.path);
    let hls = generate_hls(&dir.path, &clip);
    let fake = FakeController::start(&clip, &hls);
    let api = Arc::new(
        ApiClient::new(&fake.base_url(), Some(Secret::new(fake.token().to_string()))).unwrap(),
    );
    (dir, fake, api)
}

fn post_count(fake: &FakeController) -> usize {
    fake.requests()
        .iter()
        .filter(|request| {
            request.method == "POST"
                && request.path == "/api/v1/media/offers/offer:synthetic-clip/hls"
        })
        .count()
}

fn job_poll_requests(fake: &FakeController) -> Vec<common::RequestLog> {
    fake.requests()
        .into_iter()
        .filter(|request| {
            request.method == "GET" && request.path.starts_with("/api/v1/media/hls-jobs/")
        })
        .collect()
}

#[test]
fn async_hls_job_polls_with_prefer_and_no_duplicate_submit() {
    let (_dir, fake, api) = fixture();
    fake.set_hls_async_pending(2);
    let hls = api
        .create_hls_session(OFFER_ID, Some(2), Some(3))
        .expect("async HLS session");
    assert_eq!(hls.session_id.len(), 32);
    assert!(hls
        .master_url
        .ends_with(&format!("/api/v1/media/hls/{}/master.m3u8", hls.session_id)));

    let sessions = fake.hls_sessions();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].session_id, hls.session_id);
    assert_eq!(sessions[0].body["audio_stream_index"], 2);
    assert_eq!(sessions[0].body["subtitle_stream_index"], 3);

    // Exactly one submit, always advertising async preference.
    assert_eq!(post_count(&fake), 1);
    let posts: Vec<_> = fake
        .requests()
        .into_iter()
        .filter(|request| {
            request.method == "POST"
                && request.path == "/api/v1/media/offers/offer:synthetic-clip/hls"
        })
        .collect();
    assert_eq!(posts.len(), 1);
    assert_eq!(
        posts[0]
            .prefer
            .as_deref()
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("respond-async")
    );

    // Two 202 pending polls followed by the single 200 session response.
    let polls = job_poll_requests(&fake);
    assert_eq!(polls.len(), 3, "polls: {polls:?}");
    let expected_auth = format!("Bearer {TOKEN}");
    for poll in &polls {
        assert_eq!(poll.authorization.as_deref(), Some(expected_auth.as_str()));
        assert!(poll.path.starts_with("/api/v1/media/hls-jobs/"));
        assert!(!poll.path.contains(".."));
        assert!(!poll.path.contains('?'));
    }
    assert_eq!(post_count(&fake), 1, "polling must never resubmit the job");
}

#[test]
fn legacy_hls_200_and_201_responses_still_work() {
    for status in [200u16, 201u16] {
        let (_dir, fake, api) = fixture();
        fake.set_hls_legacy_status(status);
        let hls = api
            .create_hls_session(OFFER_ID, None, None)
            .unwrap_or_else(|err| panic!("legacy {status} HLS response failed: {err}"));
        assert_eq!(hls.session_id.len(), 32);
        assert_eq!(post_count(&fake), 1);
        assert!(job_poll_requests(&fake).is_empty());
        let post = fake
            .requests()
            .into_iter()
            .find(|request| {
                request.method == "POST"
                    && request.path == "/api/v1/media/offers/offer:synthetic-clip/hls"
            })
            .expect("HLS POST");
        assert_eq!(
            post.prefer
                .as_deref()
                .map(str::to_ascii_lowercase)
                .as_deref(),
            Some("respond-async")
        );
    }
}

#[test]
fn async_hls_rejects_unsafe_status_urls_without_polling_or_auth_leak() {
    let bad_urls = [
        "http://127.0.0.1:9/api/v1/media/hls-jobs/evil",
        "https://127.0.0.1/api/v1/media/hls-jobs/evil",
        "//evil.example/api/v1/media/hls-jobs/evil",
        "/api/v1/media/offers/offer/content",
        "/api/v1/media/hls-jobs/../offers/x",
        "/api/v1/media/hls-jobs/not-the-job-id",
        "/api/v1/media/hls-jobs/not-the-job-id?x=1",
        "/api/v1/media/hls-jobs/not-the-job-id#fragment",
    ];
    for bad in bad_urls {
        let (_dir, fake, api) = fixture();
        fake.set_hls_async_pending(1);
        fake.set_hls_async_status_url_override(Some(bad));
        let result = api.create_hls_session(OFFER_ID, None, None);
        assert!(result.is_err(), "unsafe status_url was accepted: {bad}");
        match result {
            Err(ApiError::InvalidMediaUrl(_)) | Err(ApiError::Decode(_)) => {}
            other => panic!("expected URL/decode rejection for {bad}, got {other:?}"),
        }
        assert_eq!(post_count(&fake), 1, "unexpected duplicate submit for {bad}");
        assert!(
            job_poll_requests(&fake).is_empty(),
            "client polled unsafe status_url {bad}"
        );
    }
}

#[test]
fn default_hls_job_timeout_covers_slow_cold_packaging() {
    assert!(
        DEFAULT_HLS_JOB_TIMEOUT >= Duration::from_secs(120),
        "default HLS job timeout must tolerate slow cold packaging: {DEFAULT_HLS_JOB_TIMEOUT:?}"
    );
    assert!(
        DEFAULT_HLS_JOB_TIMEOUT < Duration::from_secs(180),
        "default HLS job timeout must stay below the qualification startup window"
    );
}

#[test]
fn async_hls_poll_is_bounded_and_does_not_resubmit() {
    let (_dir, fake, api) = fixture();
    fake.set_hls_async_always_pending(true);
    let started = Instant::now();
    let result = api.create_hls_session_with_timeout(
        OFFER_ID,
        None,
        None,
        Duration::from_millis(250),
    );
    let elapsed = started.elapsed();
    assert!(
        matches!(result, Err(ApiError::Transport(ref message)) if message.contains("timed out")),
        "expected bounded timeout, got {result:?}"
    );
    assert!(
        elapsed >= Duration::from_millis(200),
        "timeout returned too early: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(3),
        "timeout was not bounded: {elapsed:?}"
    );
    assert_eq!(post_count(&fake), 1, "poll timeout must not resubmit");
    let polls = job_poll_requests(&fake);
    assert!(!polls.is_empty(), "expected at least one status poll");
    assert!(polls.len() < 20, "unbounded poll burst: {}", polls.len());
}
