// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::super::super::super::super::{
    capture_fixture, exchange, tickets, workspace, Generation, Scope,
};
use super::*;

fn oracle(root: &Path) -> Value {
    let script=concat!(env!("CARGO_MANIFEST_DIR"),"/src/shadow/sqlite/progress_write_test/dispatch/unix/provider_sync/discovery/catalog/edit/oracle.py");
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

fn check(db: &Connection, expected: &Value) {
    for (table, rows) in expected.as_object().unwrap() {
        let mut stmt = db
            .prepare(&format!("SELECT * FROM {table} ORDER BY rowid"))
            .unwrap();
        let columns = stmt.column_count();
        let mut actual = stmt.query([]).unwrap();
        for (i, row) in rows.as_array().unwrap().iter().enumerate() {
            let r = actual.next().unwrap().unwrap();
            for j in 0..columns {
                use rusqlite::types::Value as Sql;
                let v = match r.get::<_, Sql>(j).unwrap() {
                    Sql::Null => Value::Null,
                    Sql::Integer(n) => json!(n),
                    Sql::Real(n) => json!(n),
                    Sql::Text(s) => json!(s),
                    Sql::Blob(_) => panic!(),
                };
                assert_eq!(v, row[j], "{table} row {i} column {j}");
            }
        }
        assert!(actual.next().unwrap().is_none(), "{table}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catalog_puts_match_python_over_tcp() {
    for media in [false, true] {
        let (scratch, _trace) = workspace(&capture_fixture());
        let root = scratch.0.canonicalize().unwrap();
        if media {
            tickets::provision(&root);
        }
        let corpus = oracle(&root);
        let db = Connection::open(root.join(INDEX)).unwrap();
        db.pragma_update(None, "journal_mode", "WAL").unwrap();
        let mut generation = 1;
        let mut worker = Generation::start(&root, generation).await;
        let writer = worker.auth.issue("fixture-user-1", &[Scope::Write]);
        let reader = worker.auth.issue("fixture-user-1", &[Scope::Read]);
        let admin = worker.auth.issue("fixture-user-1", &[Scope::Admin]);
        let foreign = worker.auth.issue("fixture-user-2", &[Scope::Write]);
        let revoked = worker
            .auth
            .issue("fixture-user-1", &[Scope::Read, Scope::Write]);
        worker.auth.revoke_token(&revoked).unwrap();
        let initial = &corpus["initial"];
        check(&db, initial);
        for case in corpus["cases"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c["user"] == "fixture-user-2")
        {
            let path = case["path"].as_str().unwrap();
            let raw = case["body"].to_string();
            for (token, status) in [
                (None, 401),
                (Some(reader.as_str()), 403),
                (Some(revoked.as_str()), 401),
            ] {
                assert_eq!(exchange(&worker.router, path, token, &raw).await.0, status);
                check(&db, initial);
            }
            for (_, _, dir) in STORES {
                let epoch = root.join(dir).join(ozma_capability::leases::EPOCH_FILE);
                let saved = fs::read(&epoch).unwrap();
                fs::write(root.join("interrupt"), dir).unwrap();
                assert_eq!(
                    exchange(&worker.router, path, Some(&writer), &raw).await.0,
                    503
                );
                assert_eq!(fs::read(&epoch).unwrap(), b"99");
                fs::remove_file(root.join("interrupt")).unwrap();
                check(&db, initial);
                assert_eq!(
                    exchange(&worker.router, path, Some(&writer), &raw).await.0,
                    503
                );
                check(&db, initial);
                fs::write(epoch, saved).unwrap();
            }
        }
        for case in corpus["cases"].as_array().unwrap() {
            db.execute_batch(case["sql"].as_str().unwrap()).unwrap();
            let path = case["path"].as_str().unwrap();
            let token = if case["user"] == "fixture-user-2" {
                &foreign
            } else if case["scope"] == "admin" {
                &admin
            } else {
                &writer
            };
            let lose = case["lose"] == true;
            if lose {
                fs::write(root.join("lose-response"), []).unwrap();
            }
            let (code, _, bytes) =
                exchange(&worker.router, path, Some(token), &case["body"].to_string()).await;
            if lose {
                assert_eq!(code, 504);
                worker.retire(true).await;
                check(&db, &case["after"]);
                fs::remove_file(root.join("lose-response")).unwrap();
                generation += 1;
                worker = Generation::start(&root, generation).await;
            } else {
                assert_eq!(
                    code,
                    case["status"].as_u64().unwrap() as u16,
                    "{path} {}",
                    String::from_utf8_lossy(&bytes)
                );
                assert_eq!(
                    serde_json::from_slice::<Value>(&bytes).unwrap(),
                    case["response"]
                );
            }
            if case["status"] == 200 {
                let get = path.rsplit_once('/').unwrap().0;
                let (status, _, bytes) = exchange(&worker.router, get, Some(&reader), "").await;
                assert_eq!(status, 200);
                assert_eq!(
                    serde_json::from_slice::<Value>(&bytes).unwrap(),
                    case["response"]
                );
            }
            check(&db, &case["after"]);
        }
        worker.retire(false).await;
    }
}
