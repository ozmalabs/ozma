// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::super::super::tests::{decode_switch, python};
use super::*;
use ladder::{HIGH_TS, LOW_TS};
use std::collections::BTreeMap;

type Links = BTreeMap<&'static str, String>;
async fn playlists(w: &Generation, pkg: &Package, prefix: &str, case: &Value) -> Links {
    let ticket = pkg.master.split_once("api_key=").unwrap().1;
    let mut links = Links::from([(ASSETS[0], pkg.master.clone())]);
    for (parent, children) in [
        (ASSETS[0], &[HIGH[0], ASSETS[1]][..]),
        (HIGH[0], &HIGH_TS[..]),
        (ASSETS[1], &LOW_TS[..]),
    ] {
        let bytes = get(w, &format!("{prefix}{}", links[parent]), 200).await;
        assert!(bytes.len() < BLOCK);
        let text = std::str::from_utf8(&bytes).unwrap();
        let targets = text
            .lines()
            .filter(|s| !s.is_empty() && !s.starts_with('#'))
            .collect::<Vec<_>>();
        assert_eq!(targets.len(), children.len());
        let mut raw = text.to_owned();
        for (&child, target) in children.iter().zip(targets) {
            assert!(
                target
                    == format!(
                        "/Videos/{}/hls/{}/{}/{child}?api_key={ticket}&PlaySessionId={}",
                        pkg.item, pkg.play, pkg.id, pkg.play
                    )
            );
            let relative = if parent == ASSETS[0] {
                child
            } else {
                child.split_once('/').unwrap().1
            };
            raw = raw.replace(target, relative);
            assert!(links.insert(child, target.to_owned()).is_none());
        }
        assert!(
            raw == case["playlists"][parent],
            "Python playlist mismatch: {parent}"
        );
        assert!(raw.as_bytes() == fs::read(w.root.join("hls").join(&pkg.id).join(parent)).unwrap());
    }
    assert_eq!(links.len(), 9);
    links
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jellyfin_switching_over_tcp() {
    for media in [false, true] {
        timeout(Duration::from_secs(180), exercise(media))
            .await
            .unwrap();
    }
}

async fn exercise(media: bool) {
    let (scratch, _trace) = workspace(&capture_fixture());
    let root = scratch.0.canonicalize().unwrap();
    python(&root, Some("dual"));
    let cases = oracle(&root, &["ladder"]);
    assert_eq!(cases.len(), 2);
    if media {
        tickets::provision(&root);
    }
    let mut generation = 1;
    let mut w = start(&root, generation).await;
    let (code, _, doc) = exchange(
        &w,
        "POST",
        "/Users/AuthenticateByName",
        "",
        r#"{"Username":"one","Pw":"synthetic-one"}"#,
    )
    .await;
    assert_eq!(code, 200);
    let login = doc["AccessToken"].as_str().unwrap();
    let headers = format!("X-Emby-Token: {login}\r\n");
    let db = database(&root).unwrap();
    let mut attempts = 0;
    for (round, case) in cases.iter().enumerate() {
        let path = case["path"].as_str().unwrap();
        let body = case["data"].to_string();
        let (prefix, other) = if path.starts_with("/emby/") {
            ("/emby", "")
        } else {
            ("", "/emby")
        };
        if round == 0 {
            let id = crash::interrupt(w, BETWEEN, path, &headers, &body).await;
            attempts += 1;
            let stage = root.join("hls").join(format!(".{id}.building"));
            assert!(fs::metadata(stage.join(LOW_TS[2])).unwrap().len() > 0);
            assert_eq!(fs::metadata(stage.join(HIGH_TS[0])).unwrap().len(), 0);
            generation += 1;
            w = start(&root, generation).await;
            assert!(!stage.exists());
            assert_eq!(
                compat(&root)
                    .unwrap()
                    .query_row("SELECT count(*) FROM compat_stream_tickets", [], |r| r
                        .get::<_, usize>(0))
                    .unwrap(),
                0
            );
        }
        let (status, head, mut doc) = exchange(&w, "POST", path, &headers, &body).await;
        attempts += 1;
        assert_eq!(status, 200);
        assert!(head.contains("cache-control: private, no-store"));
        let mut pkg = Package::with_duration(&root, login, 100000000);
        assert_eq!(
            doc.as_object_mut()
                .unwrap()
                .remove("PlaySessionId")
                .unwrap(),
            pkg.play
        );
        pkg.accept(&w, &mut doc);
        assert_eq!(doc, case["doc"]);
        let links = playlists(&w, &pkg, prefix, case).await;
        let mut switches = [Vec::new(), Vec::new()];
        for i in 0..3 {
            if i == 1 {
                w.retire(false).await;
                generation += 1;
                let late = root.join("hls").join(&pkg.id).join(HIGH_TS[2]);
                let original = fs::read(&late).unwrap();
                let mut bad = original.clone();
                bad[100] ^= 1;
                fs::write(&late, bad).unwrap();
                assert!(
                    Generation::with_profile(&root, generation, ErrorProfile::A4)
                        .await
                        .is_none()
                );
                fs::write(late, original).unwrap();
                generation += 1;
                w = start(&root, generation).await;
                assert!(links == playlists(&w, &pkg, other, case).await);
            }
            for (j, name) in [HIGH_TS[i], LOW_TS[i]].into_iter().enumerate() {
                let alias = if i == 0 { prefix } else { other };
                let bytes = get(&w, &format!("{alias}{}", links[name]), 200).await;
                assert!(bytes == fs::read(root.join("hls").join(&pkg.id).join(name)).unwrap());
                switches[(i + j) % 2].push(bytes);
            }
        }
        let [high, low] = switches;
        assert_eq!(
            decode_switch(high, None, true).await,
            decode_switch(low, None, false).await
        );
        let last = &links[HIGH_TS[2]];
        let wrong = "00000000-0000-4000-8000-000000000000";
        get(&w, &last.replace(&pkg.play, wrong), 404).await;
        get(&w, &last.replace(&pkg.item, wrong), 401).await;
        get(&w, &last.replace(&pkg.id, SESSION), 404).await;
        let ticket = pkg.master.split_once("api_key=").unwrap().1;
        get(&w, &last.replace(ticket, &"x".repeat(43)), 401).await;
        get(&w, &last.replace("00002.ts", "00003.ts"), 404).await;
        get(&w, &last.replace("360p/", "720p/"), 404).await;
        get(&w, last.split_once('?').unwrap().0, 401).await;
        let grant = |at: Option<&str>| {
            assert_eq!(db.execute("UPDATE media_offer_grants SET revoked_at=? WHERE principal_scope=? AND offer_id=?",params![at,SCOPE,OFFER]).unwrap(),1)
        };
        grant(Some("2025-01-01T00:00:00+00:00"));
        for link in links.values() {
            get(&w, &format!("{prefix}{link}"), 404).await;
        }
        let stop = format!("{other}/Sessions/Playing/Stopped");
        attempts += 1;
        if round == 0 {
            assert_eq!(
                exchange(&w, "POST", &stop, &headers, &pkg.event()).await.0,
                204
            );
        } else {
            let id =
                crash::interrupt(w, "private/jf-unlink.sock", &stop, &headers, &pkg.event()).await;
            assert_eq!(id, pkg.id);
            generation += 1;
            w = start(&root, generation).await;
        }
        pkg.cleaned(&root);
        grant(None);
        for link in links.values() {
            get(&w, &format!("{other}{link}"), 404).await;
        }
        assert_eq!(
            fs::read(root.join("compat-posts")).unwrap().len(),
            attempts * 3
        );
    }
    w.retire(false).await;
}
