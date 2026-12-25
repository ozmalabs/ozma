// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::*;
use rusqlite::Connection;
use std::os::unix::fs::PermissionsExt;

fn oracle(root: &Path) -> Value {
    let script = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/shadow/sqlite/progress_write_test/dispatch/unix/native_reads/oracle.py"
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

async fn call(worker: &Generation, path: &str, token: Option<&str>) -> (u16, String, Vec<u8>) {
    let (code, headers, bytes) = exchange_method(&worker.router, "GET", path, token, "").await;
    for marker in [
        worker.root.to_str().unwrap(),
        "fixture-private-key",
        "hidden-",
        "forged-carrier",
        "127.0.0.1:5055",
        "grant:fixture:",
        "destination_path_sha256",
        "content_sha256",
    ]
    .into_iter()
    .chain(token)
    {
        assert!(
            !headers.contains(marker)
                && !bytes.windows(marker.len()).any(|w| w == marker.as_bytes()),
            "private data in response"
        );
    }
    for name in ["authorization:", "set-cookie:", "location:", "x-api-key:"] {
        assert!(!headers.to_ascii_lowercase().contains(name));
    }
    (code, headers, bytes)
}

async fn gates(worker: &Generation, cases: &[Value]) {
    let reader = worker.auth.issue(USER, &[Scope::Read]);
    let writer = worker.auth.issue(USER, &[Scope::Write]);
    let admin = worker.auth.issue(USER, &[Scope::Admin]);
    let revoked = worker
        .auth
        .issue(USER, &[Scope::Admin, Scope::Read, Scope::Write]);
    assert_eq!(
        call(worker, cases[0]["path"].as_str().unwrap(), Some(&revoked))
            .await
            .0,
        200
    );
    worker.auth.revoke_token(&revoked).unwrap();
    for case in &cases[..5] {
        let path = case["path"].as_str().unwrap();
        let health = case["scope"] == "admin";
        let sep = if path.contains('?') { '&' } else { '?' };
        let forged = format!("{path}{sep}api_key=forged-carrier&access_token=forged-carrier");
        assert_eq!(call(worker, &forged, None).await.0, 401);
        for (token, status) in [
            (None, 401),
            (Some(revoked.as_str()), 401),
            (Some(writer.as_str()), 403),
        ] {
            assert_eq!(call(worker, path, token).await.0, status, "{path}");
        }
        if health {
            assert_eq!(call(worker, path, Some(&reader)).await.0, 403);
        }
        for (_, _, dir) in STORES {
            let epoch = worker
                .root
                .join(dir)
                .join(ozma_capability::leases::EPOCH_FILE);
            let saved = fs::read(&epoch).unwrap();
            fs::write(&epoch, "99").unwrap();
            assert_eq!(
                call(worker, path, Some(if health { &admin } else { &reader }))
                    .await
                    .0,
                503,
                "{path}"
            );
            fs::write(epoch, saved).unwrap();
        }
    }
    assert_eq!(fs::read(worker.root.join(TRACE)).unwrap(), b"");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_gets_match_python_over_tcp() {
    for media in [false, true] {
        let (scratch, _trace) = workspace(&capture_fixture());
        let root = scratch.0.canonicalize().unwrap();
        if media {
            tickets::provision(&root);
        }
        let corpus = oracle(&root);
        let cases = corpus["cases"].as_array().unwrap();
        let db = Connection::open(root.join("index/native.sqlite")).unwrap();
        db.pragma_update(None, "journal_mode", "WAL").unwrap();
        let version = || {
            db.query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))
                .unwrap()
        };
        let initial = version();
        fs::write(root.join(TRACE), []).unwrap();
        fs::write(root.join(FAKE), cases[0]["fake"].as_str().unwrap()).unwrap();
        let mut worker = Generation::start(&root, 1).await;
        gates(&worker, cases).await;
        for (i, case) in cases.iter().enumerate() {
            if i == corpus["restart"].as_u64().unwrap() as usize {
                worker.retire(false).await;
                worker = Generation::start(&root, 2).await;
            }
            let path = case["path"].as_str().unwrap();
            db.execute_batch(case["sql"].as_str().unwrap()).unwrap();
            fs::write(root.join(FAKE), case["fake"].as_str().unwrap()).unwrap();
            let configured = root.join("private/art-configured");
            if case["storage"] == "absent" {
                fs::remove_file(configured).unwrap();
            } else {
                fs::write(configured, USER).unwrap();
            }
            let mode = if case["storage"] == "public" {
                0o755
            } else {
                0o700
            };
            fs::set_permissions(root.join(ART_ROOT), fs::Permissions::from_mode(mode)).unwrap();
            let scope = if case["scope"] == "admin" {
                Scope::Admin
            } else {
                Scope::Read
            };
            let token = worker.auth.issue(case["user"].as_str().unwrap(), &[scope]);
            let (status, headers, bytes) = call(&worker, path, Some(&token)).await;
            assert_eq!(
                status,
                case["status"].as_u64().unwrap() as u16,
                "{path}: {}",
                String::from_utf8_lossy(&bytes)
            );
            for (name, value) in case["headers"].as_object().unwrap() {
                let matches = headers
                    .lines()
                    .filter_map(|s| s.split_once(':'))
                    .filter(|(k, _)| k.eq_ignore_ascii_case(name))
                    .map(|(_, v)| v.trim())
                    .collect::<Vec<_>>();
                assert_eq!(matches, [value.as_str().unwrap()], "{path}: {name}");
            }
            if case["binary"] == true {
                use std::fmt::Write;
                let mut hex = String::new();
                for b in bytes {
                    write!(hex, "{b:02x}").unwrap();
                }
                assert_eq!(hex, case["body"].as_str().unwrap());
            } else {
                assert_eq!(
                    serde_json::from_slice::<Value>(&bytes).unwrap(),
                    case["body"],
                    "{path}"
                );
            }
            let trace = fs::read_to_string(root.join(TRACE)).unwrap();
            let calls = trace
                .lines()
                .map(|s| serde_json::from_str::<Value>(s).unwrap())
                .collect::<Vec<_>>();
            assert_eq!(json!(calls), case["calls"], "{path}");
            assert_eq!(version(), initial);
        }
        worker.retire(false).await;
    }
}
