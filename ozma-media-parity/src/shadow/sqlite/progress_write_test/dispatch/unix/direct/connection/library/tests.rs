// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::super::tests::{exchange, oracle};
use super::*;

fn mappings(root: &Path) -> Value {
    let db = stores::read(&root.join("compat/compat.sqlite")).unwrap();
    let mut stmt=db.prepare("SELECT compat_id,principal_scope,provider,provider_item_id FROM compat_item_ids WHERE user_id=? ORDER BY compat_id").unwrap();
    let rows = stmt
        .query_map([OWNER], |r| {
            Ok([r.get::<_, String>(0)?, r.get(1)?, r.get(2)?, r.get(3)?])
        })
        .unwrap()
        .collect::<Result<Vec<_>>>()
        .unwrap();
    json!(rows)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jellyfin_library_matches_python_over_tcp() {
    for media in [false, true] {
        let (scratch, _trace) = workspace(&capture_fixture());
        let root = scratch.0.canonicalize().unwrap();
        let cases = oracle(&root, &["library"]);
        if media {
            tickets::provision(&root);
        }
        fs::write(root.join(ATTEMPTS), []).unwrap();
        let db = Connection::open(root.join("index/native.sqlite")).unwrap();
        db.pragma_update(None, "journal_mode", "WAL").unwrap();
        let version = || {
            db.query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))
                .unwrap()
        };
        let mut generation = 1;
        let mut worker = Generation::with_profile(&root, generation, ErrorProfile::A4)
            .await
            .unwrap();
        let mut tokens = Vec::new();
        for name in ["one", "two"] {
            let body = json!({"Username":name,"Pw":format!("synthetic-{name}")});
            let (code, _, doc) = exchange(
                &worker,
                "POST",
                "/Users/AuthenticateByName",
                "",
                &body.to_string(),
            )
            .await;
            assert_eq!(code, 200);
            tokens.push(doc["AccessToken"].as_str().unwrap().to_owned());
        }
        fs::write(root.join(CONFIG), MOVIES).unwrap();
        for (_, _, dir) in STORES {
            let epoch = root.join(dir).join(ozma_capability::leases::EPOCH_FILE);
            let saved = fs::read(&epoch).unwrap();
            fs::write(&epoch, "99").unwrap();
            assert_eq!(
                exchange(
                    &worker,
                    "GET",
                    "/Items",
                    &format!("X-Emby-Token: {}\r\n", tokens[0]),
                    ""
                )
                .await
                .0,
                503
            );
            fs::write(epoch, saved).unwrap();
            assert_eq!(mappings(&root), json!([]));
        }
        for c in &cases {
            if c["restart"] == true {
                worker.retire(false).await;
                generation += 1;
                worker = Generation::with_profile(&root, generation, ErrorProfile::A4)
                    .await
                    .unwrap();
            }
            fs::write(root.join(CONFIG), c["scope"].as_str().unwrap()).unwrap();
            db.execute_batch(c["sql"].as_str().unwrap()).unwrap();
            let before = version();
            let path = c["path"].as_str().unwrap();
            let headers = c["who"]
                .as_u64()
                .map(|i| {
                    let t = &tokens[i as usize];
                    if path.starts_with("/emby/") {
                        format!("Authorization: MediaBrowser Token=\"{t}\"\r\n")
                    } else {
                        format!("X-Emby-Token: {t}\r\n")
                    }
                })
                .unwrap_or_default();
            if c["logout"] == true {
                assert_eq!(
                    exchange(&worker, "POST", "/Sessions/Logout", &headers, "{}")
                        .await
                        .0,
                    204
                );
            }
            let (status, head, doc) = exchange(&worker, "GET", path, &headers, "").await;
            let body = doc.to_string();
            for marker in tokens.iter().map(String::as_str).chain([
                "grant:fixture:",
                "offer:fixture:",
                "raw_reference",
                "MediaSources",
                "ExternalUrls",
                "viewer:",
                "source_revision",
            ]) {
                assert!(!body.contains(marker) && !head.contains(&marker.to_lowercase()));
            }
            assert_eq!(json!(status), c["status"], "{path}: {body}");
            assert_eq!(doc, c["body"], "{path}");
            if c["progress"] == "provider-read-only" {
                assert_eq!(c["cache"], "private, no-store");
                assert!(head.contains("cache-control: private, no-store"));
                assert!(head.contains("x-ozma-progress-mode: provider-read-only"));
            }
            assert_eq!(mappings(&root), c["mappings"], "{path}");
            assert_eq!(version(), before);
        }
        worker.retire(false).await;
    }
}
