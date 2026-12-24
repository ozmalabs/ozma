// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::*;
use rusqlite::Connection;

fn oracle(root: &Path, mode: &str) -> Value {
    let script = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/shadow/sqlite/progress_write_test/dispatch/unix/placement/oracle.py"
    );
    let output = std::process::Command::new("python3")
        .args(["-IB", script, mode])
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
    for table in [
        "placement_policies",
        "optimization_policies",
        "placement_capacity",
        "placement_inventory",
        "placement_jobs",
        "placement_reservations",
        "optimization_jobs",
        "optimization_reservations",
    ] {
        let mut stmt = db
            .prepare(&format!("SELECT * FROM media_{table} ORDER BY 1,2"))
            .unwrap();
        let n = stmt.column_count();
        let mut rows = stmt.query([]).unwrap();
        for row in expected[table].as_array().unwrap() {
            let actual = rows.next().unwrap().unwrap();
            for i in 0..n {
                let value = if row[i].is_number() {
                    json!(actual.get::<_, i64>(i).unwrap())
                } else {
                    json!(actual.get::<_, Option<String>>(i).unwrap())
                };
                assert_eq!(value, row[i], "{table} column {i}");
            }
        }
        assert!(rows.next().unwrap().is_none(), "extra row in {table}");
    }
}

async fn call(worker: &Generation, case: &Value, token: Option<&str>) -> (u16, Value) {
    let (code, headers, bytes) = exchange_method(
        &worker.router,
        case["method"].as_str().unwrap(),
        case["path"].as_str().unwrap(),
        token,
        case["raw"].as_str().unwrap(),
    )
    .await;
    let text = std::str::from_utf8(&bytes).unwrap();
    for marker in [
        worker.root.to_str().unwrap(),
        "private-",
        "viewer:fixture-user-2",
        "movie:foreign",
        "destination_root",
        "staging_root",
        "allowed_source_roots",
        "capacity_bytes",
        "source_grant_id",
        "expected_sha256",
    ] {
        assert!(
            !text.contains(marker) && !headers.contains(marker),
            "exposed {marker}"
        );
    }
    (code, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn gates(worker: &Generation, cases: &[Value]) {
    let user = "fixture-user-1";
    let read = worker.auth.issue(user, &[Scope::Read]);
    let write = worker.auth.issue(user, &[Scope::Write]);
    let revoked = worker.auth.issue(user, &[Scope::Write, Scope::Read]);
    let first = cases
        .iter()
        .find(|c| c["method"] == "GET" && c["user"] == user)
        .unwrap();
    assert_eq!(call(worker, first, Some(&revoked)).await.0, 200);
    worker.auth.revoke_token(&revoked).unwrap();
    let foreign: Vec<_> = cases
        .iter()
        .filter(|c| c["user"] == "fixture-user-2")
        .collect();
    assert_eq!(foreign.len(), 6);
    for case in foreign {
        let get = case["method"] == "GET";
        let wrong = if get { &write } else { &read };
        for (token, status) in [
            (None, 401),
            (Some(revoked.as_str()), 401),
            (Some(wrong.as_str()), 403),
        ] {
            assert_eq!(call(worker, case, token).await.0, status);
        }
        if get {
            for (_, _, dir) in STORES {
                let epoch = worker
                    .root
                    .join(dir)
                    .join(ozma_capability::leases::EPOCH_FILE);
                let saved = fs::read(&epoch).unwrap();
                fs::write(&epoch, "99").unwrap();
                assert_eq!(call(worker, case, Some(&read)).await.0, 503);
                fs::write(epoch, saved).unwrap();
            }
        }
    }
}

async fn rollback(worker: &Generation, db: &Connection, case: &Value, token: &str, before: &Value) {
    let root = &worker.root;
    for (_, _, dir) in STORES {
        let epoch = root.join(dir).join(ozma_capability::leases::EPOCH_FILE);
        let saved = fs::read(&epoch).unwrap();
        fs::write(root.join("interrupt"), dir).unwrap();
        assert_eq!(call(worker, case, Some(token)).await.0, 503);
        assert_eq!(fs::read(&epoch).unwrap(), b"99");
        fs::remove_file(root.join("interrupt")).unwrap();
        check(db, before);
        assert_eq!(call(worker, case, Some(token)).await.0, 503);
        fs::write(epoch, saved).unwrap();
    }
    let op = if case["method"] == "POST" {
        "DELETE ON media_placement_reservations"
    } else if case["path"].as_str().unwrap().contains("optimization") {
        "UPDATE ON media_optimization_policies"
    } else {
        "UPDATE ON media_placement_policies"
    };
    db.execute_batch(&format!("CREATE TABLE bad_policy(id TEXT REFERENCES media_placement_jobs(job_id) DEFERRABLE INITIALLY DEFERRED);
        CREATE TRIGGER fail_policy AFTER {op} BEGIN INSERT INTO bad_policy VALUES('absent'); END;")).unwrap();
    assert_eq!(call(worker, case, Some(token)).await.0, 503);
    check(db, before);
    db.execute_batch("DROP TRIGGER fail_policy; DROP TABLE bad_policy;")
        .unwrap();
}

fn attempts(root: &Path) -> usize {
    fs::read_to_string(root.join(TRACE))
        .unwrap()
        .lines()
        .count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn placement_matches_python_over_tcp() {
    for media in [false, true] {
        let (scratch, _trace) = workspace(&capture_fixture());
        let root = scratch.0.canonicalize().unwrap();
        if media {
            tickets::provision(&root);
        }
        let corpus = oracle(&root, "seed");
        let cases = corpus["cases"].as_array().unwrap();
        let db = Connection::open(root.join("index/native.sqlite")).unwrap();
        db.pragma_update(None, "journal_mode", "WAL").unwrap();
        fs::write(root.join(TRACE), []).unwrap();
        let mut generation = 1;
        let mut worker = Generation::start(&root, generation).await;
        gates(&worker, cases).await;
        let mut before = &corpus["initial"];
        check(&db, before);
        let mut count = 0;
        for case in cases {
            if case["configured"] == true {
                fs::write(root.join(STORAGE).join("configured"), []).unwrap();
            }
            let scope = match case["scope"].as_str().unwrap() {
                "read" => Scope::Read,
                "write" => Scope::Write,
                "admin" => Scope::Admin,
                _ => panic!(),
            };
            let token = worker.auth.issue(case["user"].as_str().unwrap(), &[scope]);
            let expected = case["expected"].as_array().unwrap();
            if case["method"] != "GET" && case["user"] == "fixture-user-1" {
                count += expected.len();
            }
            let sql = case["sql"].as_str().unwrap();
            let swap = case["swap"].as_str().unwrap();
            let storage = root.join(STORAGE);
            if !swap.is_empty() {
                assert!(matches!(swap, "source" | "destination" | "staging"));
                fs::rename(storage.join(swap), storage.join("saved")).unwrap();
                std::os::unix::fs::symlink(storage.join("saved"), storage.join(swap)).unwrap();
            }
            let request = || call(&worker, case, Some(&token));
            if case["lose"] == true {
                rollback(&worker, &db, case, &token, before).await;
                count += STORES.len() + 1;
                fs::write(root.join("lose-response"), []).unwrap();
                assert_eq!(request().await.0, 504);
                worker.retire(true).await;
                check(&db, &case["after"]);
                fs::remove_file(root.join("lose-response")).unwrap();
                generation += 1;
                worker = Generation::start(&root, generation).await;
            } else if expected.len() == 2 {
                let (a, b) = tokio::join!(request(), request());
                let mut actual = [json!(a), json!(b)];
                if actual[0] != expected[0] {
                    actual.swap(0, 1);
                }
                assert_eq!(actual.as_slice(), expected);
            } else {
                let response = if case["method"] == "POST" && !sql.is_empty() {
                    // A competing copy claim holds the lock until cancellation arrives.
                    let tx = db.unchecked_transaction().unwrap();
                    tx.execute_batch(sql).unwrap();
                    let release = async {
                        timeout(LIMIT, async {
                            while attempts(&root) < count {
                                tokio::task::yield_now().await;
                            }
                        })
                        .await
                        .unwrap();
                        tx.commit().unwrap();
                    };
                    tokio::join!(request(), release).0
                } else {
                    db.execute_batch(sql).unwrap();
                    request().await
                };
                assert_eq!(
                    json!(response),
                    expected[0],
                    "{} {}",
                    case["method"],
                    case["path"]
                );
            }
            if !swap.is_empty() {
                fs::remove_file(storage.join(swap)).unwrap();
                fs::rename(storage.join("saved"), storage.join(swap)).unwrap();
            }
            assert_eq!(attempts(&root), count);
            before = &case["after"];
            check(&db, before);
        }
        let storage = root.join(STORAGE);
        assert_eq!(
            fs::read(storage.join("destination/occupied.mkv")).unwrap(),
            b"preserve"
        );
        let artifacts = fs::read_dir(storage.join("staging"))
            .unwrap()
            .collect::<Vec<_>>();
        assert_eq!(artifacts.len(), 2);
        for file in artifacts {
            assert_eq!(fs::read(file.unwrap().path()).unwrap(), b"preserve");
        }
        worker.retire(false).await;
        assert_eq!(oracle(&root, "verify"), true);
        check(&db, before);
    }
}
