// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Local fake-controller tests for catalog browse/search/select, tracks, HLS
//! session creation, the loopback auth proxy, and service playback leases.

mod common;

use common::{
    generate_clip, generate_hls, FakeController, TempDir, EDITION_ID, OFFER_ID, TOKEN, WORK_ID,
};
use ozma_media_native::api::{ApiClient, ApiError};
use ozma_media_native::intent::{
    IntentClient, OP_OBSERVED_ENDED, OP_OBSERVED_PAUSED, OP_OBSERVED_PLAYING, OP_OBSERVED_SEEKED,
    OP_REQUEST_PAUSE, OP_REQUEST_PLAY, OP_REQUEST_SEEK, OP_REQUEST_STOP,
};
use ozma_media_native::lease::{LeaseConfig, LeaseError, LeaseManager, LeaseState};
use ozma_media_native::proxy::AuthProxy;
use ozma_media_native::util::Secret;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

fn fixture() -> (TempDir, FakeController, Arc<ApiClient>) {
    let dir = TempDir::new("ozma-media-native-catalog");
    let clip = generate_clip(&dir.path);
    let hls = generate_hls(&dir.path, &clip);
    let fake = FakeController::start(&clip, &hls);
    let api = Arc::new(
        ApiClient::new(&fake.base_url(), Some(Secret::new(fake.token().to_string()))).unwrap(),
    );
    (dir, fake, api)
}

#[test]
fn catalog_browse_search_select_and_tracks_against_fake_controller() {
    let (_dir, _fake, api) = fixture();
    let page = api
        .search_catalog("Synth", 20, "prefix", None, None)
        .expect("search");
    assert_eq!(page.items.len(), 1);
    let item = &page.items[0];
    assert_eq!(item.title, "Synthetic Clip");
    let identity = item.media_identity.as_ref().expect("identity");
    assert_eq!(identity.work_id, WORK_ID);
    assert_eq!(identity.edition_id, EDITION_ID);
    assert_eq!(page.principal_scope.as_deref(), Some("viewer:test"));

    let substring = api
        .search_catalog("thetic", 20, "substring", Some("ozma-local"), None)
        .expect("substring search");
    assert_eq!(substring.items.len(), 1);
    let none = api
        .search_catalog("NoSuchTitle", 20, "substring", None, None)
        .expect("empty search");
    assert!(none.items.is_empty());

    let browse = api
        .browse_catalog(10, Some("ozma-local"), Some("movie"), None)
        .expect("browse");
    assert_eq!(browse.items.len(), 1);

    let selection = api
        .select_offer(WORK_ID, Some(EDITION_ID), None, None, None, None)
        .expect("select");
    assert_eq!(selection.offer.offer_id, OFFER_ID);
    assert_eq!(selection.offer.work_id, WORK_ID);
    assert_eq!(selection.offer.edition_id, EDITION_ID);
    assert!(selection.content_url.contains("/api/v1/media/offers/"));
    assert!(api
        .select_offer(WORK_ID, Some("missing-edition"), None, None, None, None)
        .is_err());

    let exact = api
        .select_offer_exact(WORK_ID, EDITION_ID, None, None, None, None)
        .expect("exact edition selection");
    assert_eq!(exact.offer.edition_id, EDITION_ID);
    _fake.set_offered_edition_override(Some("ozma-local:different-edition"));
    match api.select_offer_exact(WORK_ID, EDITION_ID, None, None, None, None) {
        Err(ApiError::SelectionMismatch(message)) => {
            assert!(message.contains("different-edition"), "{message}");
        }
        other => panic!("expected selection mismatch, got {other:?}"),
    }
    _fake.set_offered_edition_override(None);

    let tracks = api.fetch_tracks(OFFER_ID).expect("tracks");
    assert_eq!(tracks.audio_tracks.len(), 2);
    assert_eq!(tracks.audio_tracks[0].language.as_deref(), Some("eng"));
    assert_eq!(tracks.audio_tracks[1].stream_index, 2);
    assert_eq!(tracks.audio_tracks[1].language.as_deref(), Some("jpn"));
    assert_eq!(tracks.subtitle_tracks.len(), 1);
    assert_eq!(tracks.subtitle_tracks[0].stream_index, 3);
    assert_eq!(
        tracks.subtitle_tracks[0].hls_burn_in_supported,
        Some(true)
    );
}

#[test]
fn hls_session_creation_selection_and_close_against_fake_controller() {
    let (_dir, fake, api) = fixture();
    let hls = api
        .create_hls_session(OFFER_ID, Some(2), Some(3))
        .expect("create HLS");
    assert_eq!(hls.session_id.len(), 32);
    assert!(hls.master_url.ends_with("/master.m3u8"));
    assert_eq!(hls.audio_stream_index, Some(2));
    assert_eq!(hls.subtitle_stream_index, Some(3));
    let sessions = fake.hls_sessions();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].session_id, hls.session_id);
    assert_eq!(sessions[0].body["audio_stream_index"], 2);
    assert_eq!(sessions[0].body["subtitle_stream_index"], 3);
    api.close_hls_session(&hls.session_id).expect("close HLS");
    assert!(fake.hls_sessions()[0].closed);
    assert_eq!(fake.hls_deleted(), vec![hls.session_id]);
}

fn raw_http(addr: std::net::SocketAddr, request: &str) -> Vec<u8> {
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream.write_all(request.as_bytes()).unwrap();
    stream.flush().unwrap();
    let mut response = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => response.extend_from_slice(&buffer[..n]),
            Err(_) => break,
        }
    }
    response
}

#[test]
fn loopback_proxy_injects_controller_auth_and_rejects_untrusted_targets() {
    let (_dir, fake, api) = fixture();
    let proxy = AuthProxy::start(api.clone()).expect("start proxy");
    assert!(proxy.local_addr().ip().is_loopback());

    let local_url = proxy
        .url_for_media_path(
            &format!("/api/v1/media/offers/{}/content", OFFER_ID.replace(':', "%3A")),
            &api,
        )
        .expect("proxy url");
    let parsed = url::Url::parse(&local_url).unwrap();
    let target = parsed.path();
    let request = format!(
        "GET {target} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer attacker-token\r\nCookie: ozma_media_content=evil\r\nRange: bytes=10-109\r\n\r\n",
        parsed.authority()
    );
    let response = raw_http(proxy.local_addr(), &request);
    let head_end = response
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("http headers");
    let head = String::from_utf8_lossy(&response[..head_end]).to_string();
    assert!(head.starts_with("HTTP/1.1 206"), "unexpected proxy response: {head}");
    assert_eq!(response.len() - (head_end + 4), 100);
    let controller_auth = fake.authorizations_for("/content");
    assert!(!controller_auth.is_empty());
    for header in controller_auth {
        assert_eq!(header, Some(format!("Bearer {TOKEN}")));
    }

    // The proxy is pinned to the selected direct content: another offer or an
    // HLS session is refused even through the valid capability prefix.
    let other_offer = format!(
        "GET /{}/api/v1/media/offers/offer%3Aother/content HTTP/1.1\r\nHost: x\r\n\r\n",
        proxy.prefix()
    );
    assert!(String::from_utf8_lossy(&raw_http(proxy.local_addr(), &other_offer))
        .starts_with("HTTP/1.1 403"));
    let hls_under_direct = format!(
        "GET /{}/api/v1/media/hls/sess/master.m3u8 HTTP/1.1\r\nHost: x\r\n\r\n",
        proxy.prefix()
    );
    assert!(String::from_utf8_lossy(&raw_http(proxy.local_addr(), &hls_under_direct))
        .starts_with("HTTP/1.1 403"));

    // Any request outside the random prefix is refused.
    let forbidden = raw_http(
        proxy.local_addr(),
        &format!(
            "GET /{}/api/v1/media/offers/{}/content HTTP/1.1\r\nHost: x\r\n\r\n",
            "0".repeat(32),
            OFFER_ID
        ),
    );
    assert!(String::from_utf8_lossy(&forbidden).starts_with("HTTP/1.1 403"));

    // A valid capability path but outside media delivery routes is refused.
    let wrong_route = format!(
        "GET /{}/api/v1/media/catalog/search?q=Synth HTTP/1.1\r\nHost: x\r\n\r\n",
        proxy.prefix()
    );
    let forbidden = raw_http(proxy.local_addr(), &wrong_route);
    assert!(String::from_utf8_lossy(&forbidden).starts_with("HTTP/1.1 403"));

    // Absolute-form and traversal requests are refused before any upstream call.
    let absolute = format!(
        "GET http://evil.example/{}/api/v1/media/offers/x/content HTTP/1.1\r\nHost: x\r\n\r\n",
        proxy.prefix()
    );
    assert!(String::from_utf8_lossy(&raw_http(proxy.local_addr(), &absolute))
        .starts_with("HTTP/1.1 403"));
    let traversal = format!(
        "GET /{}/api/v1/media/hls/sess/../../offers/x/content HTTP/1.1\r\nHost: x\r\n\r\n",
        proxy.prefix()
    );
    assert!(String::from_utf8_lossy(&raw_http(proxy.local_addr(), &traversal))
        .starts_with("HTTP/1.1 403"));

    // HLS playlists and segments are served through the same authenticated proxy.
    let hls = api.create_hls_session(OFFER_ID, None, None).unwrap();
    let master = proxy.url_for_media_path(&hls.master_url, &api).unwrap();
    let parsed = url::Url::parse(&master).unwrap();
    let response = raw_http(
        proxy.local_addr(),
        &format!(
            "GET {} HTTP/1.1\r\nHost: {}\r\n\r\n",
            parsed.path(),
            parsed.authority()
        ),
    );
    let text = String::from_utf8_lossy(&response);
    assert!(text.starts_with("HTTP/1.1 200"), "{text}");
    assert!(text.contains("#EXTM3U"));
    assert!(text.contains("v0/index.m3u8"));

    // The proxy is pinned to the selected HLS session: another session is
    // refused, while nested variant and segment assets stay available.
    let other_session = format!(
        "GET /{}/api/v1/media/hls/other/master.m3u8 HTTP/1.1\r\nHost: x\r\n\r\n",
        proxy.prefix()
    );
    assert!(String::from_utf8_lossy(&raw_http(proxy.local_addr(), &other_session))
        .starts_with("HTTP/1.1 403"));

    let master_assets = proxy
        .url_for_media_path(
            &format!("/api/v1/media/hls/{}/v0/index.m3u8", hls.session_id),
            &api,
        )
        .unwrap();
    let parsed = url::Url::parse(&master_assets).unwrap();
    let response = raw_http(
        proxy.local_addr(),
        &format!(
            "GET {} HTTP/1.1\r\nHost: {}\r\n\r\n",
            parsed.path(),
            parsed.authority()
        ),
    );
    let text = String::from_utf8_lossy(&response);
    assert!(text.starts_with("HTTP/1.1 200"), "{text}");
    assert!(text.contains("segment_00000.ts") || text.contains("#EXTINF"));

    let segment = format!(
        "GET /{}/api/v1/media/hls/{}/v0/segment_00000.ts HTTP/1.1\r\nHost: x\r\n\r\n",
        proxy.prefix(),
        hls.session_id
    );
    let segment_response = raw_http(proxy.local_addr(), &segment);
    let segment_head = String::from_utf8_lossy(&segment_response);
    assert!(segment_head.starts_with("HTTP/1.1 200"), "{segment_head}");
    let traversal = format!(
        "GET /{}/api/v1/media/hls/{}/v0/%2e%2e/%2e%2e/offers/offer%3Aother/content HTTP/1.1\r\nHost: x\r\n\r\n",
        proxy.prefix(),
        hls.session_id
    );
    assert!(String::from_utf8_lossy(&raw_http(proxy.local_addr(), &traversal))
        .starts_with("HTTP/1.1 403"));
    for header in fake.authorizations_for("/api/v1/media/hls/") {
        assert_eq!(header, Some(format!("Bearer {TOKEN}")));
    }
}

#[test]
fn playback_lease_lifecycle_sequences_heartbeat_conflict_and_close() {
    let (_dir, fake, api) = fixture();
    let config = LeaseConfig {
        heartbeat_interval: Duration::from_millis(100),
        ttl: Duration::from_secs(60),
        max_failures: 3,
    };
    let lease = LeaseManager::open(
        api.clone(),
        config.clone(),
        OFFER_ID,
        "owner-lease-1",
        "direct",
        "dest-a",
    )
    .expect("open lease");
    let session_id = lease.session_id();
    assert_eq!(lease.next_sequence(), 1);
    let opened = fake.lease(&session_id).unwrap();
    assert_eq!(opened.generation, 1);
    assert_eq!(opened.lease_token.len(), 48);
    let rendered = format!("{lease:?}");
    assert!(!rendered.contains(&opened.lease_token));
    assert!(rendered.contains("redacted"));

    let response = lease.send_event("playing", 0).expect("playing event");
    assert_eq!(response.sequence, 1);
    assert_eq!(response.generation, 1);
    assert_eq!(response.state_text(), "playing");
    let response = lease.heartbeat(750).expect("heartbeat");
    assert_eq!(response.sequence, 2);
    assert_eq!(response.state_text(), "playing");
    let response = lease.send_event("paused", 900).expect("paused event");
    assert_eq!(response.sequence, 3);
    assert_eq!(response.state_text(), "paused");

    let stale = api.send_playback_event(
        &session_id,
        1,
        &Secret::new(opened.lease_token.clone()),
        2,
        "heartbeat",
        1000,
    );
    match stale {
        Err(ApiError::Http { status, detail }) => {
            assert_eq!(status, 409);
            assert!(detail.contains("lease_sequence_stale"), "{detail}");
            assert!(!detail.contains(&opened.lease_token));
        }
        other => panic!("expected stale sequence HTTP 409, got {other:?}"),
    }

    // A second lease for the same owner conflicts while the first is active.
    let conflict = LeaseManager::open(
        api.clone(),
        config.clone(),
        OFFER_ID,
        "owner-lease-1",
        "direct",
        "dest-b",
    );
    match conflict {
        Err(LeaseError::Api(ApiError::Http { status: 409, detail })) => {
            assert!(detail.contains("playback_lease_conflict"), "{detail}");
            assert!(!detail.contains(&opened.lease_token));
        }
        other => panic!("expected 409 conflict, got {other:?}"),
    }

    lease.close(1000).expect("close lease");
    assert_eq!(lease.state(), LeaseState::Closed);
    let closed = fake.lease(&session_id).unwrap();
    assert_eq!(closed.state, "closed");
    assert_eq!(closed.events.last(), Some(&("closed".to_string(), 1000)));
    assert!(matches!(
        lease.send_event("heartbeat", 1000),
        Err(LeaseError::AlreadyClosed)
    ));

    // Reopening after close succeeds with a newer owner generation.
    let second = LeaseManager::open(
        api.clone(),
        config,
        OFFER_ID,
        "owner-lease-1",
        "direct",
        "dest-a",
    )
    .expect("reopen lease");
    assert_eq!(second.generation(), 2);
    assert_eq!(second.next_sequence(), 1);
    second.close(0).unwrap();
}

#[test]
fn intent_wrapper_matches_shared_reducer_contract() {
    let mut intent = IntentClient::new();
    let binding = ozma_media_native::intent::Binding::new(
        OFFER_ID,
        "session-1",
        "direct",
        "dest-a",
    );
    assert_eq!(intent.bind(binding).unwrap(), 3);
    assert_eq!(intent.generation(), 1);
    assert_eq!(intent.sequence(), 0);
    assert_eq!(intent.state(), 1);
    assert_eq!(intent.request(OP_REQUEST_PLAY).unwrap(), 1);
    assert_eq!(intent.observe(OP_OBSERVED_PLAYING).unwrap(), 2);
    assert_eq!(intent.state(), 2);
    assert_eq!(intent.request(OP_REQUEST_PAUSE).unwrap(), 1);
    assert_eq!(intent.observe(OP_OBSERVED_PAUSED).unwrap(), 2);
    assert_eq!(intent.state(), 3);
    assert_eq!(intent.request(OP_REQUEST_SEEK).unwrap(), 1);
    assert_eq!(intent.observe(OP_OBSERVED_SEEKED).unwrap(), 2);
    assert_eq!(intent.state(), 3);
    assert_eq!(intent.request(OP_REQUEST_STOP).unwrap(), 1);
    assert_eq!(intent.observe(OP_OBSERVED_ENDED).unwrap(), 2);
    assert_eq!(intent.state(), 4);
    // Unknown op never changes state or consumes a sequence.
    let before = intent.sequence();
    assert!(matches!(
        intent.request(99),
        Err(ozma_media_native::intent::IntentError::InvalidOp(_))
    ));
    assert_eq!(intent.sequence(), before);
    assert!(intent.loss().unwrap().is_some());
    assert_eq!(intent.state(), 0);
}

#[test]
fn no_live_provider_network_is_used() {
    // This test only documents the guard: all tests use 127.0.0.1 fake
    // controllers and locally generated media. Verify the fake controller
    // binds loopback only and the binary help makes no network calls.
    let (_dir, fake, _api) = fixture();
    assert!(fake.base_url().starts_with("http://127.0.0.1:"));
    let output = Command::new(env!("CARGO_BIN_EXE_ozma-media-native"))
        .arg("--help")
        .output()
        .expect("run help");
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("ozma-media-native"));
}
