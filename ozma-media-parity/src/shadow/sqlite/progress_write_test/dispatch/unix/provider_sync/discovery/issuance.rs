// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::super::super::super::super::super::tickets;
use super::*;
use ozma_controller_auth::jwt;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_ticket_http_issuance() {
    timeout(Duration::from_secs(60), run(false, false))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires system Playwright and cached Chromium"]
async fn native_ticket_chromium_storage() {
    timeout(Duration::from_secs(90), run(true, false))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_ticket_secure_host_policy() {
    timeout(Duration::from_secs(60), run(false, true))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires system Playwright, OpenSSL and cached Chromium"]
async fn native_ticket_https_chromium() {
    timeout(Duration::from_secs(90), run(true, true))
        .await
        .unwrap();
}

async fn post(worker: &Generation, path: &str, headers: &str, status: u16, issued: bool) -> String {
    let addr = worker.router.addr;
    let request=format!("POST {path}-ticket HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Length: 0\r\n{headers}\r\n");
    let mut socket = TcpStream::connect(addr).await.unwrap();
    socket.write_all(request.as_bytes()).await.unwrap();
    let mut bytes = Vec::new();
    socket.take(16384).read_to_end(&mut bytes).await.unwrap();
    assert!(bytes.len() < 16384 && contained(&bytes));
    let (head, body) = std::str::from_utf8(&bytes)
        .unwrap()
        .split_once("\r\n\r\n")
        .unwrap();
    assert_eq!(
        head.split_whitespace()
            .nth(1)
            .unwrap()
            .parse::<u16>()
            .unwrap(),
        status
    );
    let mut cookies = Vec::new();
    for line in head.lines() {
        if let Some(v) = line.strip_prefix("set-cookie: ") {
            cookies.push(v);
        } else {
            assert!(!line.contains("eyJ") && !line.contains("ozma_media_content"));
        }
    }
    assert!(!body.contains("eyJ") && !body.contains("grant_id"));
    assert_eq!(cookies.len(), usize::from(issued));
    if status == 200 {
        assert!(head.lines().any(|l| l == "cache-control: no-store"));
        assert!(
            serde_json::from_str::<Value>(body).unwrap()
                == json!({"content_url":path,"expires_in":300})
        );
    }
    if !issued {
        return String::new();
    }
    let secure = if worker.root.join(tickets::HTTPS).exists() {
        "; Secure"
    } else {
        ""
    };
    let token = cookies[0]
        .strip_prefix("ozma_media_content=")
        .unwrap()
        .strip_suffix(&format!(
            "; HttpOnly; Max-Age=300; Path={path}; SameSite=strict{secure}"
        ))
        .unwrap();
    token.to_owned()
}

async fn run(browser: bool, https: bool) {
    let (scratch, _trace) = workspace(&capture_fixture());
    let root = scratch.0.canonicalize().unwrap();
    tickets::provision(&root);
    if https {
        fs::write(root.join(tickets::HTTPS), []).unwrap();
    }
    let private = media(&root).await;
    let bytes = fs::read(private.join("media/movie.mp4")).unwrap();
    let mut requests = script(&["ab", "cd", "ab"], 2);
    let n = script(&["ab"], 2).len();
    requests.splice(
        n..n,
        [(0, 'a', Ready), (2, 'a', Ready)].repeat(if browser { 3 } else { 2 }),
    );
    let peer = source_peer::Peer::launch(private, Viewer::Alice, requests, true).await;
    let db = seed(&root, peer.addr);
    fs::write(root.join(PLAYBACK), []).unwrap();
    let listener = UnixListener::bind(root.join(CLOCK)).unwrap();
    let launch = async |generation| {
        let worker = Generation::start(&root, generation).await;
        let (mut clock, _) = listener.accept().await.unwrap();
        clock.write_u16(peer.addr.port()).await.unwrap();
        assert_eq!(clock.read_u8().await.unwrap(), b'A');
        (worker, clock)
    };
    let (mut first, mut clock) = launch(1).await;
    tick(&mut clock, b'F', b'K').await;
    let (id, grant, revision): (String, String, String) = db
        .query_row(
            "SELECT offer_id,grant_id,json_extract(payload,'$.source_revision')
        FROM media_delivery_offers JOIN media_offer_grants USING(principal_scope,offer_id)
        WHERE principal_scope=? AND json_extract(payload,'$.provider_item_id')=?",
            [ALICE_SCOPE, &"a".repeat(32)],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    let path = format!("/api/v1/media/offers/{}/content", id.replace(':', "%3A"));
    let user = "fixture-user-1";
    let bearer = |token: &str| format!("Authorization: Bearer {token}\r\n");
    let jwt = first.auth.issue(user, &[Scope::Read]);
    let auth = bearer(&jwt);
    post(&first, &path, "", 401, false).await;
    for token in [
        first.auth.issue("fixture-user-2", &[Scope::Read]),
        first.auth.issue(user, &[Scope::Write]),
    ] {
        post(&first, &path, &bearer(&token), 403, false).await;
    }
    post(&first, &path.replace("%3A", ":"), &auth, 404, false).await;
    let fault = root.join("private/bad-cookie-path");
    fs::write(&fault, []).unwrap();
    post(&first, &path, &auth, 200, false).await;
    fs::remove_file(fault).unwrap();
    if https {
        let fault = root.join("private/omit-secure");
        fs::write(&fault, []).unwrap();
        post(&first, &path, &auth, 200, false).await;
        fs::remove_file(fault).unwrap();
    }
    let token = post(&first, &path, &auth, 200, true).await;
    let key: [u8; 32] = fs::read(root.join(PUBLIC)).unwrap().try_into().unwrap();
    let claims = jwt::verify(
        &token,
        &key,
        Some(jwt::MEDIA_CONTENT_AUDIENCE),
        None,
        jwt::now_secs(),
    )
    .unwrap();
    assert!(
        claims.sub == user
            && claims.scopes == ["read"]
            && claims.exp - claims.iat.unwrap() == 300.0
    );
    assert!(
        claims.raw["principal_scope"] == ALICE_SCOPE
            && claims.raw["grant_id"] == grant
            && claims.raw["source_revision"] == revision
            && claims.raw["offer_id"] == id
    );
    assert!(jwt::verify(&jwt, &key, None, None, jwt::now_secs()).is_none());
    let cookie = format!("Cookie: ozma_media_content={token}\r\n");
    post(&first, &path, &cookie, 401, false).await;
    post(&first, &path, &bearer(&token), 401, false).await;
    fetch(&first, &id, None, "HEAD", &cookie, 200).await;
    if browser {
        chromium(&first, &jwt, &path, &bytes).await;
    }
    first.auth.revoke_token(&jwt).unwrap();
    post(&first, &path, &auth, 401, false).await;
    first.retire(false).await;
    let (mut second, mut clock) = launch(2).await;
    post(&second, &path, &auth, 401, false).await;
    let reply = fetch(
        &second,
        &id,
        None,
        "GET",
        &format!("{cookie}Range: bytes=5-20\r\n"),
        206,
    )
    .await;
    assert!(reply.body == bytes[5..21]);
    let fresh = bearer(&second.auth.issue(user, &[Scope::Read]));
    let renewed = post(&second, &path, &fresh, 200, true).await;
    assert!(jwt::verify(
        &renewed,
        &key,
        Some(jwt::MEDIA_CONTENT_AUDIENCE),
        None,
        jwt::now_secs()
    )
    .is_some());
    tick(&mut clock, b'I', b'K').await;
    tick(&mut clock, b'I', b'K').await;
    post(&second, &path, &fresh, 404, false).await;
    fetch(&second, &id, None, "GET", &cookie, 404).await;
    second.retire(false).await;
    peer.check(1);
}

async fn chromium(worker: &Generation, jwt: &str, path: &str, bytes: &[u8]) {
    let python =
        std::env::var_os("OZMA_PLAYWRIGHT_PYTHON").unwrap_or_else(|| "/usr/bin/python3".into());
    let mut child = tokio::process::Command::new(python)
        .args([
            "-EPB",
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/scripts/provider_ticket_chromium.py"
            ),
        ])
        .current_dir(&worker.root)
        .env_clear()
        .env("HOME", std::env::var_os("HOME").unwrap())
        .env("TMPDIR", &worker.root)
        .env(
            "PLAYWRIGHT_BROWSERS_PATH",
            Path::new(&std::env::var_os("HOME").unwrap()).join(".cache/ms-playwright"),
        )
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let spec = json!({"https":worker.root.join(tickets::HTTPS).exists(),"port":worker.router.addr.port(),"jwt":jwt,"path":path,"expected":bytes[5..21],"size":bytes.len()});
    child
        .stdin
        .take()
        .unwrap()
        .write_all(spec.to_string().as_bytes())
        .await
        .unwrap();
    let status = child.wait().await.unwrap();
    assert!(status.success(), "Chromium ticket check failed: {status}");
}
