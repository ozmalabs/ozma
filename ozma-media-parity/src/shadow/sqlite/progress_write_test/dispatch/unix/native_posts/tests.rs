// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::*;
fn oracle(root: &Path) -> Vec<Value> {
    let script = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/shadow/sqlite/progress_write_test/dispatch/unix/native_posts/oracle.py"
    );
    let out = std::process::Command::new("python3")
        .args(["-IB", script])
        .current_dir(root)
        .env_clear()
        .env("PATH", env::var_os("PATH").unwrap())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}
fn reset(root: &Path, c: &Value) {
    fs::write(root.join(STATE), c["initial"].to_string()).unwrap();
    fs::write(root.join(LOG), []).unwrap();
}
fn effects(root: &Path, c: &Value, denied: bool) {
    let log = fs::read_to_string(root.join(LOG)).unwrap();
    let state: Value = serde_json::from_slice(&fs::read(root.join(STATE)).unwrap()).unwrap();
    let calls = log
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        json!(calls),
        if denied {
            json!([])
        } else {
            c["calls"].clone()
        },
        "{}",
        c["path"]
    );
    assert_eq!(state, c[if denied { "initial" } else { "after" }]);
}
async fn send(w: &Generation, c: &Value, token: Option<&str>) -> (u16, Value) {
    let (status, headers, bytes) = exchange_method(
        &w.router,
        "POST",
        c["path"].as_str().unwrap(),
        token,
        &c["body"].to_string(),
    )
    .await;
    let response = format!("{headers}{}", String::from_utf8_lossy(&bytes));
    for marker in [
        "hidden-",
        "127.0.0.1:5055",
        "grant:fixture:",
        "eyJ",
        "ozma_media_content",
        "forged-carrier",
        w.root.to_str().unwrap(),
    ]
    .into_iter()
    .chain(token)
    {
        assert!(!response.contains(marker));
    }
    for name in ["set-cookie:", "authorization:", "location:"] {
        assert!(!headers.to_lowercase().contains(name));
    }
    (status, serde_json::from_slice(&bytes).unwrap())
}
async fn gates(w: &Generation, c: &Value) {
    reset(&w.root, c);
    let read = w.auth.issue(USER, &[Scope::Read]);
    let write = w.auth.issue(USER, &[Scope::Write]);
    let revoked = w.auth.issue(USER, &[Scope::Admin]);
    w.auth.revoke_token(&revoked).unwrap();
    let mut forged = c.clone();
    forged["path"] = json!(format!(
        "{}?api_key=forged-carrier&access_token=forged-carrier",
        c["path"].as_str().unwrap()
    ));
    assert_eq!(send(w, &forged, None).await.0, 401);
    for (token, code) in [
        (None, 401),
        (Some(read.as_str()), 403),
        (Some(revoked.as_str()), 401),
    ] {
        assert_eq!(send(w, c, token).await.0, code);
    }
    for (_, _, dir) in STORES {
        let epoch = w.root.join(dir).join(ozma_capability::leases::EPOCH_FILE);
        let saved = fs::read(&epoch).unwrap();
        fs::write(&epoch, "99").unwrap();
        assert_eq!(send(w, c, Some(&write)).await.0, 503);
        fs::write(epoch, saved).unwrap();
    }
    effects(&w.root, c, true);
}

async fn drift(w: &Generation, c: &Value, db: &rusqlite::Connection, revoke: bool) {
    use tokio::io::AsyncWriteExt;
    reset(&w.root, c);
    let gate = w.root.join("private/posts/before-command");
    let listener = tokio::net::UnixListener::bind(&gate).unwrap();
    let epoch = w
        .root
        .join(STORES[0].2)
        .join(ozma_capability::leases::EPOCH_FILE);
    let saved = fs::read(&epoch).unwrap();
    let change = async {
        let (mut socket, _) = timeout(LIMIT, listener.accept()).await.unwrap().unwrap();
        if revoke {
            db.execute_batch("UPDATE media_offer_grants SET revoked_at=valid_from WHERE grant_id='grant:fixture:fx-a'").unwrap();
        } else {
            fs::write(&epoch, "99").unwrap();
        }
        socket.write_all(&[1]).await.unwrap();
    };
    let token = w.auth.issue(USER, &[Scope::Write]);
    let ((code, _), ()) = tokio::join!(send(w, c, Some(&token)), change);
    assert_eq!(code, if revoke { 404 } else { 503 });
    if revoke {
        db.execute_batch(
            "UPDATE media_offer_grants SET revoked_at=NULL WHERE grant_id='grant:fixture:fx-a'",
        )
        .unwrap();
    } else {
        fs::write(epoch, saved).unwrap();
    }
    fs::remove_file(gate).unwrap();
    let calls = fs::read_to_string(w.root.join(LOG)).unwrap();
    assert!(
        !calls.is_empty()
            && !["Player.Open", "Player.PlayPause"]
                .iter()
                .any(|s| calls.contains(s))
    );
    let state: Value = serde_json::from_slice(&fs::read(w.root.join(STATE)).unwrap()).unwrap();
    assert_eq!(state, c["initial"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_posts_match_python_over_tcp() {
    for media in [false, true] {
        let (scratch, _trace) = workspace(&capture_fixture());
        let root = scratch.0.canonicalize().unwrap();
        let cases = oracle(&root);
        if media {
            tickets::provision(&root);
            fs::copy(root.join(tickets::PUBLIC), root.join(RECEIVER_PUBLIC)).unwrap();
        } else {
            fs::DirBuilder::new()
                .mode(0o700)
                .create(root.join(SIGNER))
                .unwrap();
            let signer = JwtKeyRing::open(&KeyPaths::in_dir(&root.join(SIGNER))).unwrap();
            fs::write(
                root.join(RECEIVER_PUBLIC),
                signer.verification_keys(None, 0)[0],
            )
            .unwrap();
        }
        let db = rusqlite::Connection::open(root.join("index/native.sqlite")).unwrap();
        db.pragma_update(None, "journal_mode", "WAL").unwrap();
        let mut generation = 1;
        let mut w = Generation::start(&root, generation).await;
        for c in &cases[..3] {
            gates(&w, c).await;
            drift(&w, c, &db, false).await;
        }
        drift(&w, &cases[2], &db, true).await;
        // A receiver provisioned with a different verification key must never open.
        reset(&root, &cases[2]);
        let key_path = root.join(RECEIVER_PUBLIC);
        let saved = fs::read(&key_path).unwrap();
        fs::write(&key_path, [0; 32]).unwrap();
        let token = w.auth.issue(USER, &[Scope::Write]);
        assert_eq!(send(&w, &cases[2], Some(&token)).await.0, 503);
        effects(&root, &cases[2], true);
        fs::write(key_path, saved).unwrap();
        for c in &cases {
            reset(&root, c);
            db.execute_batch(c["sql"].as_str().unwrap()).unwrap();
            let scope = if c["scope"] == "admin" {
                Scope::Admin
            } else {
                Scope::Write
            };
            let token = w.auth.issue(c["user"].as_str().unwrap(), &[scope]);
            if c["crash"] == true {
                fs::write(root.join("lose-response"), []).unwrap();
                assert_eq!(send(&w, c, Some(&token)).await.0, 504);
                w.retire(true).await;
                effects(&root, c, false);
                fs::remove_file(root.join("lose-response")).unwrap();
                generation += 1;
                w = Generation::start(&root, generation).await;
            } else {
                let (status, body) = send(&w, c, Some(&token)).await;
                assert_eq!(
                    json!([status, body]),
                    json!([c["status"], c["response"]]),
                    "{} {}",
                    c["path"],
                    c["body"]
                );
            }
            effects(&root, c, false);
        }
        w.retire(false).await;
    }
}
