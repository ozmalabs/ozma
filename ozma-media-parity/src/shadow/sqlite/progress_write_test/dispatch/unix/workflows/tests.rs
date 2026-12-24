// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::*;
use rusqlite::Connection;

fn oracle(root: &Path) -> Vec<Value> {
    let script = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/shadow/sqlite/progress_write_test/dispatch/unix/workflows/oracle.py"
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

fn check(db: &Connection, root: &Path, case: &Value) {
    for table in [
        "media_workflow_jobs",
        "media_tuner_reservations",
        "media_workflow_worker_leases",
    ] {
        let mut stmt = db
            .prepare(&format!("SELECT * FROM {table} ORDER BY 1"))
            .unwrap();
        let n = stmt.column_count();
        let mut rows = stmt.query([]).unwrap();
        for expected in case["after"][table].as_array().unwrap() {
            let row = rows.next().unwrap().unwrap();
            for i in 0..n {
                let actual = if expected[i].is_number() {
                    json!(row.get::<_, i64>(i).unwrap())
                } else {
                    json!(row.get::<_, Option<String>>(i).unwrap())
                };
                assert_eq!(actual, expected[i], "{table} column {i} {}", case["path"]);
            }
        }
        assert!(rows.next().unwrap().is_none(), "extra row in {table}");
    }
    let queued = fs::read_to_string(root.join(QUEUE)).unwrap_or_default();
    assert_eq!(json!(queued.lines().collect::<Vec<_>>()), case["queue"]);
}

async fn call(worker: &Generation, case: &Value, token: Option<&str>) -> (u16, Value) {
    let raw = if case["body"].is_null() {
        String::new()
    } else {
        case["body"].to_string()
    };
    let (code, _, body) = exchange_method(
        &worker.router,
        case["method"].as_str().unwrap(),
        case["path"].as_str().unwrap(),
        token,
        &raw,
    )
    .await;
    assert!(!String::from_utf8_lossy(&body).contains("sentinel"));
    if code == 500 {
        return (code, json!(String::from_utf8(body).unwrap()));
    }
    (code, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

async fn gates(worker: &Generation, cases: &[Value]) {
    let revoked = worker
        .auth
        .issue("fixture-user-1", &[Scope::Read, Scope::Write]);
    worker.auth.revoke_token(&revoked).unwrap();
    for (method, suffix) in [
        ("GET", ""),
        ("GET", "/missing"),
        ("POST", ""),
        ("POST", "/cancel"),
        ("POST", "/dispatch"),
        ("POST", "/resume"),
        ("POST", "/reconsider"),
    ] {
        let case = cases
            .iter()
            .find(|c| {
                c["method"] == method
                    && if suffix.is_empty() {
                        c["path"] == BASE
                    } else {
                        c["path"].as_str().unwrap().ends_with(suffix)
                    }
            })
            .unwrap();
        let wrong = worker.auth.issue(
            "fixture-user-1",
            &[if method == "GET" {
                Scope::Write
            } else {
                Scope::Read
            }],
        );
        for (token, status) in [
            (None, 401),
            (Some(revoked.as_str()), 401),
            (Some(wrong.as_str()), 403),
        ] {
            assert_eq!(
                call(worker, case, token).await.0,
                status,
                "{method} {suffix}"
            );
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
        check(db, root, before);
        assert_eq!(call(worker, case, Some(token)).await.0, 503);
        fs::write(epoch, saved).unwrap();
        check(db, root, before);
    }
    let operation = match case["path"].as_str().unwrap().rsplit('/').next().unwrap() {
        "jobs" => "INSERT ON media_tuner_reservations",
        "cancel" => "UPDATE ON media_workflow_jobs",
        "reconsider" => "UPDATE ON media_tuner_reservations",
        "dispatch" | "resume" => "INSERT ON media_workflow_worker_leases",
        _ => panic!(),
    };
    db.execute_batch(&format!("CREATE TABLE invalid_job(job_id TEXT REFERENCES media_workflow_jobs(job_id) DEFERRABLE INITIALLY DEFERRED);
        CREATE TRIGGER fail_job AFTER {operation} BEGIN INSERT INTO invalid_job VALUES('absent'); END;")).unwrap();
    assert_eq!(call(worker, case, Some(token)).await.0, 503);
    check(db, root, before);
    db.execute_batch("DROP TRIGGER fail_job; DROP TABLE invalid_job;")
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workflow_jobs_match_python_over_tcp() {
    for media in [false, true] {
        let (scratch, _trace) = workspace(&capture_fixture());
        let root = scratch.0.canonicalize().unwrap();
        if media {
            tickets::provision(&root);
        }
        let cases = oracle(&root);
        let db = Connection::open(root.join("index/native.sqlite")).unwrap();
        db.pragma_update(None, "journal_mode", "WAL").unwrap();
        let mut generation = 1;
        let mut worker = Generation::start(&root, generation).await;
        fs::write(root.join(ATTEMPTS), []).unwrap();
        gates(&worker, &cases).await;
        let mut attempts = 0;
        for (i, case) in cases.iter().enumerate() {
            if case["configured"] == true && !root.join(QUEUE).exists() {
                fs::write(root.join(QUEUE), []).unwrap();
            }
            db.execute_batch(case["sql"].as_str().unwrap()).unwrap();
            let scope = match case["scope"].as_str().unwrap() {
                "read" => Scope::Read,
                "write" => Scope::Write,
                "admin" => Scope::Admin,
                _ => panic!(),
            };
            let token = worker.auth.issue(case["user"].as_str().unwrap(), &[scope]);
            let expected = case["expected"].as_array().unwrap();
            if case["method"] == "POST" {
                attempts += expected.len();
            }
            let request = || call(&worker, case, Some(&token));
            if case["lose"] == true {
                rollback(&worker, &db, case, &token, &cases[i - 1]).await;
                attempts += STORES.len() + 1;
                fs::write(root.join("lose-response"), []).unwrap();
                assert_eq!(request().await.0, 504);
                worker.retire(true).await;
                check(&db, &root, case);
                fs::remove_file(root.join("lose-response")).unwrap();
                generation += 1;
                worker = Generation::start(&root, generation).await;
            } else if expected.len() == 2 {
                let (a, b) = tokio::join!(request(), request());
                let mut actual = [json!(a), json!(b)];
                if actual[0] != expected[0] {
                    actual.swap(0, 1);
                }
                assert_eq!(actual.as_slice(), expected, "case {i}");
            } else {
                assert_eq!(
                    json!(request().await),
                    expected[0],
                    "case {i} {}",
                    case["path"]
                );
            }
            check(&db, &root, case);
            assert_eq!(
                fs::read_to_string(root.join(ATTEMPTS))
                    .unwrap()
                    .lines()
                    .count(),
                attempts
            );
        }
        worker.retire(false).await;
    }
}
