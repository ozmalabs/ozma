// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::super::super::super::super::{
    capture_fixture, exchange, tickets, workspace, Generation, Scope,
};
use super::*;

fn oracle(root: &Path) -> Value {
    let script=concat!(env!("CARGO_MANIFEST_DIR"),
        "/src/shadow/sqlite/progress_write_test/dispatch/unix/provider_sync/discovery/catalog/imported/oracle.py");
    let output = std::process::Command::new("python3")
        .args(["-IB", script])
        .current_dir(root)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn imported_catalog_matches_python_over_tcp() {
    for media in [false, true] {
        let (scratch, _trace) = workspace(&capture_fixture());
        let root = scratch.0.canonicalize().unwrap();
        if media {
            tickets::provision(&root);
        }
        let corpus = oracle(&root);
        let db = Connection::open(root.join(INDEX)).unwrap();
        db.pragma_update(None, "journal_mode", "WAL").unwrap();
        let version = || {
            db.query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))
                .unwrap()
        };
        let initial = version();
        let mut worker = Generation::start(&root, 1).await;
        let jwt = worker.auth.issue("fixture-user-1", &[Scope::Read]);
        let admin = worker.auth.issue("fixture-user-1", &[Scope::Admin]);
        let foreign = worker.auth.issue("fixture-user-2", &[Scope::Read]);
        let write = worker.auth.issue("fixture-user-1", &[Scope::Write]);
        let revoked = worker
            .auth
            .issue("fixture-user-1", &[Scope::Read, Scope::Write]);
        worker.auth.revoke_token(&revoked).unwrap();
        let mut paths = Vec::new();
        for (i, case) in corpus["cases"].as_array().unwrap().iter().enumerate() {
            let path = case[0].as_str().unwrap();
            if i == corpus["restart"].as_u64().unwrap() as usize {
                worker.retire(false).await;
                worker = Generation::start(&root, 2).await;
            }
            if i == corpus["revoke"].as_u64().unwrap() as usize {
                assert_eq!(db.execute("UPDATE media_offer_grants SET revoked_at=valid_from WHERE principal_scope=? AND grant_id='grant:fixture:fx-a'",[ALICE_SCOPE]).unwrap(),1);
                let policy = json!({"enable_all_folders":true,"enabled_folder_ids":[]});
                assert_eq!(db.execute("UPDATE media_migration_library_access SET enable_all_folders=1,policy_json=? WHERE principal_scope=?",params![policy.to_string(),ALICE_SCOPE]).unwrap(),1);
            }
            if i == corpus["stale"].as_u64().unwrap() as usize {
                let tx = db.unchecked_transaction().unwrap();
                for sql in ["UPDATE media_migration_library_access SET state='stale' WHERE principal_scope=?",
                    "UPDATE media_migration_collections SET state='stale' WHERE principal_scope=? AND collection_id='set:1'",
                    "UPDATE provider_media_items SET freshness='stale' WHERE principal_scope=? AND provider_item_id='demo-b'"]{
                    assert_eq!(tx.execute(sql,[ALICE_SCOPE]).unwrap(),1);
                }
                tx.commit().unwrap();
            }
            let token = if case[1] == "fixture-user-2" {
                paths.push(path);
                for (token, status) in [
                    (None, 401),
                    (Some(revoked.as_str()), 401),
                    (Some(write.as_str()), 403),
                    (Some(admin.as_str()), 200),
                ] {
                    assert_eq!(
                        exchange(&worker.router, path, token, "").await.0,
                        status,
                        "{path}"
                    );
                }
                &foreign
            } else {
                &jwt
            };
            let (code, headers, bytes) = exchange(&worker.router, path, Some(token), "").await;
            assert_eq!(
                code,
                case[2].as_u64().unwrap() as u16,
                "{path}: {}",
                String::from_utf8_lossy(&bytes)
            );
            assert!(!headers.contains("set-cookie"));
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body, case[3], "{path}");
            for marker in [
                "viewer:fixture-user-2",
                "foreign-only",
                "22222222-1234",
                root.to_str().unwrap(),
            ] {
                assert!(!body.to_string().contains(marker));
            }
        }
        assert_eq!(version(), initial);
        for (_, _, dir) in STORES {
            let epoch = root.join(dir).join(ozma_capability::leases::EPOCH_FILE);
            let saved = fs::read(&epoch).unwrap();
            fs::write(&epoch, "99").unwrap();
            for path in &paths {
                assert_eq!(exchange(&worker.router, path, Some(&jwt), "").await.0, 503);
            }
            fs::write(epoch, saved).unwrap();
        }
        db.execute("UPDATE media_migration_library_access SET state='current',enable_all_folders=0 WHERE principal_scope=?",[ALICE_SCOPE]).unwrap();
        db.execute("UPDATE media_migration_collections SET state='current',raw_reference=json_object('Path','private-sentinel') WHERE principal_scope=? AND collection_id='set:1'",[ALICE_SCOPE]).unwrap();
        for path in &paths[..3] {
            let (code, _, bytes) = exchange(&worker.router, path, Some(&jwt), "").await;
            assert_eq!(code, 503);
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes).unwrap(),
                json!({"detail":"Media catalog is unavailable"})
            );
        }
        worker.retire(false).await;
    }
}
