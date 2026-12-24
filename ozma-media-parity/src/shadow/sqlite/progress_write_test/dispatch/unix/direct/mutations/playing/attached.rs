// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Explicit authenticated stop and recovery without a launcher clock.
use super::*;

struct Vod {
    session: Session,
    id: String,
    segment: Vec<u8>,
}

impl Vod {
    fn load(root: &Path, data: &Value, key: &str) -> Self {
        let id = data[key].as_str().unwrap().to_owned();
        let play = stores::read(&root.join("compat/compat.sqlite"))
            .unwrap()
            .query_row(
                "SELECT play_session_id FROM compat_session_hls WHERE hls_session_id=?",
                [&id],
                |r| r.get(0),
            )
            .unwrap();
        let segment = fs::read(root.join("hls").join(&id).join("360p/segment_00000.ts")).unwrap();
        assert_eq!(segment.first(), Some(&0x47));
        Self {
            session: Session {
                id: play,
                item: data["item"].as_str().unwrap().into(),
            },
            id,
            segment,
        }
    }

    fn check(&self, root: &Path, state: &str, pending: bool) {
        let stopped = state == "stopped";
        let auth = stores::read(&root.join("compat/compat.sqlite")).unwrap();
        let actual:(String,bool,bool,bool) = auth.query_row(
            "SELECT state,stopped_at IS NOT NULL,
             EXISTS(SELECT 1 FROM compat_session_hls WHERE play_session_id=?1 AND hls_session_id=?2),
             EXISTS(SELECT 1 FROM ozma_parity_pending_hls WHERE play=?1 AND hls=?2)
             FROM compat_sessions WHERE session_id=?1 AND user_id='edge' AND item_id=?3",
            [&self.session.id,&self.id,&self.session.item],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).unwrap();
        assert_eq!(actual, (state.into(), stopped, !stopped, pending));
        let index = stores::read(&root.join("index/native.sqlite")).unwrap();
        let row:(i64,bool) = index.query_row(
            "SELECT retired,EXISTS(SELECT 1 FROM media_hls_sessions WHERE session_id=?1 AND state='ready')
             FROM ozma_parity_packages WHERE hls=?1 AND play=?2",[&self.id,&self.session.id],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
        assert_eq!(row, (i64::from(stopped), !stopped));
        let path = root.join("hls").join(&self.id);
        if stopped && !pending {
            assert!(!path.try_exists().unwrap());
        } else {
            assert!(fs::read(path.join("360p/segment_00000.ts")).unwrap() == self.segment);
            assert!(fs::read(path.join("master.m3u8"))
                .unwrap()
                .starts_with(b"#EXTM3U"));
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attached_stop_recovers_without_http_replay() {
    for alias in [false, true] {
        let (scratch, _trace) = workspace(&capture_fixture());
        let root = scratch.0.canonicalize().unwrap();
        let mut peer = Peer::new(&root);
        let (data, owner, other) = schedule::seed(&root, false);
        let first = Vod::load(&root, &data, "hls");
        let second = Vod::load(&root, &data, "retained");
        let sibling = Vod::load(&root, &data, "future");
        let mut worker = Generation::with_profile(&root, 1, ErrorProfile::A4)
            .await
            .unwrap();
        let url = peer
            .post(&worker, false, false, "alice", "alice", 200)
            .await
            .unwrap();
        let token = worker.auth.issue("fixture-user-1", &[Scope::Read]);
        let stop = "/Stopped";
        let s = &first.session;
        peer.event(&worker, s, "", alias, &owner, 204).await;
        peer.event(&worker, s, stop, alias, "alice", 404).await;
        peer.event(&worker, s, stop, alias, &other, 404).await;
        peer.event(&worker, s, stop, alias, "invalid", 401).await;
        let wrong_item = Session {
            id: s.id.clone(),
            item: peer.item.clone(),
        };
        peer.event(&worker, &wrong_item, stop, alias, &owner, 404)
            .await;
        for (_, _, dir) in STORES {
            let epoch = root.join(dir).join(ozma_capability::leases::EPOCH_FILE);
            let prior = fs::read(&epoch).unwrap();
            fs::write(&epoch, "99").unwrap();
            peer.event(&worker, s, stop, alias, &owner, 503).await;
            fs::write(epoch, prior).unwrap();
            first.check(&root, "playing", false);
        }
        let index = ManuallyDrop::new(Scratch(root.join("index"))).open();
        assert_eq!(index.execute("UPDATE media_offer_grants SET grant_id='replacement' WHERE principal_scope='viewer:edge' AND grant_id='grant'",[]).unwrap(),1);
        peer.event(&worker, s, "/Progress", alias, &owner, 403)
            .await;
        first.check(&root, "playing", false);
        peer.event(&worker, s, stop, alias, &owner, 204).await;
        first.check(&root, "stopped", false);
        peer.event(&worker, s, stop, alias, &owner, 409).await;
        second.check(&root, "created", false);
        sibling.check(&root, "created", false);
        range(&worker, &url, 206).await;
        hls::delivered(&worker, &token).await;

        let fault = root.join(schedule::INTERRUPT_STOP);
        fs::write(&fault, []).unwrap();
        peer.event(&worker, &second.session, stop, !alias, &owner, 504)
            .await;
        worker.retire(true).await;
        second.check(&root, "stopped", true);
        sibling.check(&root, "created", false);
        fs::remove_file(fault).unwrap();
        let mut next = Generation::with_profile(&root, 2, ErrorProfile::A4)
            .await
            .unwrap();
        assert_eq!(fs::read(root.join(ATTEMPTS)).unwrap(), peer.attempts);
        second.check(&root, "stopped", false);
        peer.event(&next, &second.session, stop, !alias, &owner, 409)
            .await;
        assert_eq!(index.execute("UPDATE media_offer_grants SET grant_id='grant' WHERE principal_scope='viewer:edge' AND grant_id='replacement'",[]).unwrap(),1);
        peer.event(&next, &sibling.session, "/Progress", alias, &other, 204)
            .await;
        range(&next, &url, 206).await;
        hls::delivered(&next, &token).await;
        next.retire(false).await;
        first.check(&root, "stopped", false);
        second.check(&root, "stopped", false);
        sibling.check(&root, "playing", false);
    }
}
