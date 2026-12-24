// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Session events for direct play and attached compatibility VOD.
mod attached;
use super::*;
use crate::jellyfin::mutations::SessionEvent;
use rusqlite::params;

#[derive(serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Report {
    item_id: String,
    play_session_id: String,
    position_ticks: Option<i64>,
    is_paused: Option<bool>,
}

fn session(
    root: &Path,
    viewer: &str,
    token: &str,
    report: &Report,
) -> rusqlite::Result<Option<(String, String)>> {
    stores::read(&root.join("compat/compat.sqlite"))?
        .query_row(
            "SELECT offer_id,grant_id FROM compat_sessions WHERE session_id=? AND item_id=?
         AND user_id=? AND token_hash=?",
            params![
                report.play_session_id,
                report.item_id,
                viewer,
                format!("{:x}", Sha256::digest(token))
            ],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
}

pub(super) fn record(
    worker: &Writer,
    cx: &Cx,
    viewer_id: &str,
    token: &str,
    operation: usize,
    body: &[u8],
) -> HttpResponse {
    let unavailable = || error(503, "Playback session authorization is unavailable");
    let Ok(report) = serde_json::from_slice::<Report>(body) else {
        return error(422, "Invalid session event");
    };
    if [&report.item_id, &report.play_session_id]
        .iter()
        .any(|s| !(1..=64).contains(&s.chars().count()))
        || report
            .position_ticks
            .is_some_and(|p| !(0..=100_000_000_000_000).contains(&p))
    {
        return error(422, "Invalid session event");
    }
    let (offer, grant) = match session(&worker.root, viewer_id, token, &report) {
        Ok(Some(binding)) => binding,
        Ok(None) => return error(404, "Playback session is unavailable"),
        Err(_) => return unavailable(),
    };
    let position = report.position_ticks;
    let paused = report.is_paused;
    let event = match operation {
        0 => SessionEvent::Start { position, paused },
        1 => SessionEvent::Progress { position, paused },
        2 => SessionEvent::Stop,
        _ => unreachable!(),
    };
    let scope = if viewer_id == "edge" {
        "viewer:edge"
    } else {
        SCOPE
    };
    // Hold the index lock through the compatibility transaction. The original
    // owner can still stop after losing playback authorization.
    let mut index;
    let tx;
    if !matches!(event, SessionEvent::Stop) {
        index = ManuallyDrop::new(Scratch(worker.root.join("index"))).open();
        tx = match index.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate) {
            Ok(tx) => tx,
            Err(_) => return unavailable(),
        };
        let mapping = stores::read(&worker.root.join("compat/compat.sqlite")).and_then(|db| db.query_row(
            "SELECT provider,provider_item_id FROM compat_item_ids WHERE compat_id=? AND user_id=? AND principal_scope=?",
            [&report.item_id, viewer_id, scope], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).optional());
        let (provider, item) = match mapping {
            Ok(Some(pair)) => pair,
            Ok(None) => return error(404, "Playback item is unavailable"),
            Err(_) => return unavailable(),
        };
        let viewer = crate::shadow::ShadowViewerBinding {
            principal_scope: scope.into(),
            principal_user_id: viewer_id.into(),
        };
        let Ok(live) = crate::shadow::sqlite::authorization::load(&tx, &viewer) else {
            return unavailable();
        };
        if !crate::shadow::authorize_delivery_offer(&live, scope, &offer, live.now_ms).is_some_and(
            |(o, g)| o.provider == provider && o.provider_item_id == item && g.grant_id == grant,
        ) {
            return error(403, "Playback session grant is no longer active");
        }
    }
    if !bound(worker, cx) {
        return unavailable();
    }
    let result = if viewer_id == "edge" && matches!(event, SessionEvent::Stop) {
        let Ok(mut vod) = schedule::open(worker, cx) else {
            return unavailable();
        };
        if worker.root.join(schedule::INTERRUPT_STOP).exists() {
            vod.before_unlink_for_test(|| std::process::exit(LOST));
        }
        if !bound(worker, cx) {
            return unavailable();
        }
        vod.stop(token, &report.play_session_id, &report.item_id)
    } else {
        let run = if viewer_id == "edge" {
            let Ok(run) = schedule::run_id(worker) else {
                return unavailable();
            };
            run
        } else {
            format!(
                "{:x}",
                Sha256::digest(worker.root.as_os_str().as_encoded_bytes())
            )
        };
        let Ok(mut writer) = FixtureWriter::open(&worker.root.join("compat"), &run, viewer_id)
        else {
            return unavailable();
        };
        if !bound(worker, cx) {
            return unavailable();
        }
        writer.playback_event(token, &report.play_session_id, &report.item_id, event)
    };
    match result {
        Ok(true) => {
            after_commit(worker);
            HttpResponse::new(204, Vec::new()).header("x-ozma-progress-mode", "provider-read-only")
        }
        Ok(false) => error(409, "Playback session is no longer active"),
        Err(_) => unavailable(),
    }
}

struct Session {
    id: String,
    item: String,
}

impl Session {
    async fn open(peer: &mut Peer, worker: &Generation, alias: bool) -> Self {
        let url = peer
            .post(worker, alias, false, "alice", "alice", 200)
            .await
            .unwrap();
        let id = url
            .split_once("PlaySessionId=")
            .unwrap()
            .1
            .split_once('&')
            .unwrap()
            .0
            .to_owned();
        assert_eq!(id.len(), 36);
        Self {
            id,
            item: peer.item.clone(),
        }
    }

    fn check(&self, root: &Path, state: &str, ticks: i64, paused: bool) {
        let db = stores::read(&root.join("compat/compat.sqlite")).unwrap();
        let actual: (String,i64,bool,bool) = db.query_row(
            "SELECT state,position_ticks,is_paused,stopped_at IS NOT NULL FROM compat_sessions
             WHERE session_id=? AND item_id=? AND user_id='alice' AND offer_id='direct' AND grant_id='direct-grant'",
            [&self.id,&self.item],|r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).unwrap();
        assert_eq!(
            actual,
            (state.to_owned(), ticks, paused, state == "stopped")
        );
    }
}

impl Peer {
    async fn event(
        &mut self,
        worker: &Generation,
        session: &Session,
        action: &str,
        alias: bool,
        who: &str,
        expected: u16,
    ) {
        let (mark, ticks, paused) = match action {
            "" => (b'A', 100, false),
            "/Progress" => (b'R', 200, true),
            "/Stopped" => (b'S', 300, false),
            _ => unreachable!(),
        };
        let path = format!(
            "{}/Sessions/Playing{action}",
            if alias { "/emby" } else { "" }
        );
        let token = match who {
            "alice" => &self.login,
            "bob" => &self.other,
            token => token,
        };
        let headers = if alias {
            format!("Authorization: MediaBrowser Token=\"{token}\"\r\n")
        } else {
            format!("X-Emby-Token: {token}\r\n")
        };
        let body = json!({"PlaySessionId":session.id,"ItemId":session.item,"PositionTicks":ticks,"IsPaused":paused});
        let (head, reply) =
            exchange(worker, "POST", &path, &headers, &body.to_string(), expected).await;
        assert!(!head.contains(token) && !reply.contains(token));
        if expected == 204 {
            assert!(reply.is_empty());
            assert!(head
                .lines()
                .any(|line| line.eq_ignore_ascii_case("x-ozma-progress-mode: provider-read-only")));
        }
        self.attempts
            .extend([mark, alias as u8, if alias { 4 } else { 2 }]);
        assert_eq!(fs::read(worker.root.join(ATTEMPTS)).unwrap(), self.attempts);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn playing_events_follow_the_playback_info_owner_across_handoff() {
    let (scratch, _trace) = workspace(&capture_fixture());
    let root = scratch.0.canonicalize().unwrap();
    let index = ManuallyDrop::new(Scratch(root.join("index"))).open();
    let before = progress_rows(&index);
    let mut peer = Peer::new(&root);
    let run = format!("{:x}", Sha256::digest(root.as_os_str().as_encoded_bytes()));
    let mut alternate = FixtureWriter::open(&root.join("compat"), &run, "alice")
        .unwrap()
        .issue_login(600)
        .unwrap();
    let mut first = Generation::with_profile(&root, 1, ErrorProfile::A4)
        .await
        .unwrap();
    let a = Session::open(&mut peer, &first, false).await;
    let b = Session::open(&mut peer, &first, true).await;
    assert_ne!(a.id, b.id);
    // Even a second valid login for Alice cannot take over this session.
    std::mem::swap(&mut peer.login, &mut alternate);
    peer.event(&first, &a, "", false, "alice", 404).await;
    peer.event(&first, &a, "/Stopped", true, "alice", 404).await;
    std::mem::swap(&mut peer.login, &mut alternate);
    for (alias, s) in [(false, &a), (true, &b)] {
        s.check(&root, "created", 0, false);
        peer.event(&first, s, "", alias, "bob", 404).await;
        s.check(&root, "created", 0, false);
        peer.event(&first, s, "", alias, "alice", 204).await;
        s.check(&root, "playing", 100, false);
    }
    first.retire(false).await;
    let mut next = Generation::with_profile(&root, 2, ErrorProfile::A4)
        .await
        .unwrap();
    // Expire the original token while its session is still playing. Restore
    // the fixture's original deadline only after proving the row was untouched.
    let db = rusqlite::Connection::open(root.join("compat/compat.sqlite")).unwrap();
    let hash = format!("{:x}", Sha256::digest(&peer.login));
    let deadline: i64 = db
        .query_row(
            "SELECT expires_at FROM compat_tokens WHERE token_hash=?",
            [&hash],
            |r| r.get(0),
        )
        .unwrap();
    db.execute(
        "UPDATE compat_tokens SET expires_at=1 WHERE token_hash=?",
        [&hash],
    )
    .unwrap();
    peer.event(&next, &a, "/Progress", false, "alice", 401)
        .await;
    peer.event(&next, &a, "/Stopped", true, "alice", 401).await;
    a.check(&root, "playing", 100, false);
    db.execute(
        "UPDATE compat_tokens SET expires_at=? WHERE token_hash=?",
        params![deadline, hash],
    )
    .unwrap();
    drop(db);
    let epoch = root
        .join("compat")
        .join(ozma_capability::leases::EPOCH_FILE);
    fs::write(&epoch, "1").unwrap();
    peer.event(&next, &a, "/Progress", true, "alice", 503).await;
    fs::write(&epoch, "2").unwrap();
    for (alias, s) in [(true, &a), (false, &b)] {
        s.check(&root, "playing", 100, false);
        peer.event(&next, s, "/Progress", alias, "alice", 204).await;
        s.check(&root, "playing", 200, true);
    }
    // Replace the original grant with a valid grant for the same offer.
    assert_eq!(index.execute("UPDATE media_offer_grants SET grant_id='replacement' WHERE principal_scope=? AND grant_id='direct-grant'",[SCOPE]).unwrap(),1);
    for (alias, s) in [(false, &a), (true, &b)] {
        peer.event(&next, s, "", alias, "alice", 403).await;
        peer.event(&next, s, "/Progress", alias, "alice", 403).await;
        peer.event(&next, s, "/Stopped", alias, "bob", 404).await;
        s.check(&root, "playing", 200, true);
        peer.event(&next, s, "/Stopped", alias, "alice", 204).await;
        s.check(&root, "stopped", 200, true);
        peer.event(&next, s, "/Stopped", alias, "alice", 409).await;
    }
    assert_eq!(index.execute("UPDATE media_offer_grants SET grant_id='direct-grant' WHERE principal_scope=? AND grant_id='replacement'",[SCOPE]).unwrap(),1);
    peer.event(&next, &a, "/Progress", true, "alice", 409).await;
    peer.post(&next, false, true, "alice", "", 204).await;
    for action in ["", "/Progress", "/Stopped"] {
        peer.event(&next, &a, action, true, "alice", 401).await;
    }
    next.retire(false).await;
    peer.rows(&root, (0, 2, 2, 1));
    assert_eq!(progress_rows(&index), before);
}
