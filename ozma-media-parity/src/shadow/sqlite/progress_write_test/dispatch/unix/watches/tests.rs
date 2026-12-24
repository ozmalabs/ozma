// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::*;

fn oracle(root: &Path) -> Value {
    let script = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/shadow/sqlite/progress_write_test/dispatch/unix/watches/oracle.py"
    );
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
    for table in [
        "media_watchlist_entries",
        "movie_occurrences",
        "media_acquisition_records",
    ] {
        let mut stmt = db
            .prepare(&format!("SELECT * FROM {table} ORDER BY 1,2"))
            .unwrap();
        let n = stmt.column_count();
        let rows = stmt
            .query_map([], |row| {
                (0..n)
                    .map(|i| row.get::<_, Option<String>>(i))
                    .collect::<Result<Vec<_>>>()
            })
            .unwrap()
            .collect::<Result<Vec<_>>>()
            .unwrap();
        assert_eq!(json!(rows), expected[table], "{table}");
    }
}

async fn call(worker: &Generation, case: &Value, token: Option<&str>) -> (u16, Value) {
    let (code, _, body) = exchange_method(
        &worker.router,
        case["method"].as_str().unwrap(),
        case["path"].as_str().unwrap(),
        token,
        case["raw"].as_str().unwrap(),
    )
    .await;
    let text = std::str::from_utf8(&body).unwrap();
    for marker in [
        "private-other",
        "private-result",
        "private-evidence",
        "unconnected.sock",
    ] {
        assert!(!text.contains(marker));
    }
    (code, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

async fn gates(worker: &Generation, db: &Connection, corpus: &Value) {
    let reader = worker.auth.issue(USER, &[Scope::Read]);
    let writer = worker.auth.issue(USER, &[Scope::Write]);
    let revoked = worker.auth.issue(USER, &[Scope::Read, Scope::Write]);
    let cases = corpus["cases"].as_array().unwrap();
    for case in &cases[..2] {
        assert_eq!(
            json!(call(worker, case, Some(&revoked)).await),
            case["expected"][0]
        );
    }
    worker.auth.revoke_token(&revoked).unwrap();
    for (method, path) in [
        ("GET", WATCHLIST),
        ("GET", MOVIES),
        ("POST", WATCHLIST),
        ("DELETE", WATCHLIST),
        ("POST", "/api/v1/media/movie-watches/watch-00/cancel"),
    ] {
        let case = cases
            .iter()
            .find(|c| {
                c["method"] == method
                    && c["path"].as_str().unwrap().starts_with(path)
                    && c["expected"][0][0].as_u64().unwrap() < 300
            })
            .unwrap();
        let wrong = if method == "GET" { &writer } else { &reader };
        if method == "GET" {
            for (_, _, dir) in STORES {
                let epoch = worker
                    .root
                    .join(dir)
                    .join(ozma_capability::leases::EPOCH_FILE);
                let saved = fs::read(&epoch).unwrap();
                fs::write(&epoch, "99").unwrap();
                assert_eq!(call(worker, case, Some(&reader)).await.0, 503);
                fs::write(epoch, saved).unwrap();
            }
        }
        for (token, code) in [
            (None, 401),
            (Some(revoked.as_str()), 401),
            (Some(wrong.as_str()), 403),
        ] {
            assert_eq!(call(worker, case, token).await.0, code, "{method} {path}");
        }
    }
    check(db, &corpus["initial"]);
}

async fn fences(worker: &Generation, db: &Connection, case: &Value, token: &str, before: &Value) {
    let operation = if case["method"] == "DELETE" {
        "DELETE ON media_watchlist_entries"
    } else if case["path"] == WATCHLIST {
        "INSERT ON media_watchlist_entries"
    } else {
        "UPDATE ON movie_occurrences"
    };
    db.execute_batch(&format!("CREATE TABLE invalid_watch(scope TEXT REFERENCES media_scope_revisions(principal_scope) DEFERRABLE INITIALLY DEFERRED);
        CREATE TRIGGER fail_watch AFTER {operation} BEGIN INSERT INTO invalid_watch VALUES('no-such-scope'); END;")).unwrap();
    assert_eq!(call(worker, case, Some(token)).await.0, 503);
    check(db, before);
    db.execute_batch("DROP TRIGGER fail_watch; DROP TABLE invalid_watch;")
        .unwrap();
    for (_, _, dir) in STORES {
        let epoch = worker
            .root
            .join(dir)
            .join(ozma_capability::leases::EPOCH_FILE);
        let saved = fs::read(&epoch).unwrap();
        fs::write(worker.root.join("interrupt"), dir).unwrap();
        assert_eq!(call(worker, case, Some(token)).await.0, 503);
        assert_eq!(fs::read(&epoch).unwrap(), b"99");
        fs::remove_file(worker.root.join("interrupt")).unwrap();
        check(db, before);
        assert_eq!(call(worker, case, Some(token)).await.0, 503);
        fs::write(epoch, saved).unwrap();
        check(db, before);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn watchlist_and_movie_watches_match_python_over_tcp() {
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
        gates(&worker, &db, &corpus).await;
        let trace = root.join("private/watch-attempts");
        fs::write(&trace, []).unwrap();
        let mut before = &corpus["initial"];
        let mut attempts = 0;
        for case in corpus["cases"].as_array().unwrap() {
            let scope = match case["scope"].as_str().unwrap() {
                "read" => Scope::Read,
                "write" => Scope::Write,
                "admin" => Scope::Admin,
                _ => panic!(),
            };
            let user = case["user"].as_str().unwrap();
            let token = if case["scope"] == "admin" && user != USER {
                // The edge attenuates foreign admin scope before dispatch.
                let only_admin = worker.auth.issue(user, &[Scope::Admin]);
                let (status, denied) = call(&worker, case, Some(&only_admin)).await;
                assert_eq!(status, 403);
                assert_eq!(denied["detail"]["code"], "insufficient_scope");
                let permission = if case["method"] == "GET" {
                    Scope::Read
                } else {
                    Scope::Write
                };
                worker.auth.issue(user, &[Scope::Admin, permission])
            } else {
                worker.auth.issue(user, &[scope])
            };
            let lose = case["lose"] == true;
            let expected = case["expected"].as_array().unwrap();
            if lose {
                fences(&worker, &db, case, &token, before).await;
                attempts += STORES.len() + 1;
                fs::write(root.join("lose-response"), []).unwrap();
            }
            let write = case["method"] != "GET" && expected[0][0] != 403;
            if write {
                attempts += expected.len();
            }
            let sql = case["sql"].as_str().unwrap();
            let request = || call(&worker, case, Some(&token));
            if lose {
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
                let reply = if !sql.is_empty() && write {
                    // Hold an uncommitted playback claim until the cancellation arrives.
                    let tx = db.unchecked_transaction().unwrap();
                    tx.execute_batch(sql).unwrap();
                    let release = async {
                        timeout(LIMIT, async {
                            while fs::metadata(&trace).unwrap().len() < attempts as u64 {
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
                    json!(reply),
                    expected[0],
                    "{} {}",
                    case["method"],
                    case["path"]
                );
            }
            assert_eq!(fs::read(&trace).unwrap(), vec![b'W'; attempts]);
            before = &case["after"];
            check(&db, before);
        }
        worker.retire(false).await;
    }
}
