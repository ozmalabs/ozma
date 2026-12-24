// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const POST: &str = "/api/v1/media/offers/offer%3Afixture%3Afx-a/hls";
const OTHER: &str = "/api/v1/media/offers/offer%3Afixture%3Afx-b/hls";

async fn call(
    worker: &Generation,
    path: &str,
    jwt: Option<&str>,
    cookies: &[&str],
    status: u16,
) -> (String, Vec<u8>) {
    let addr = worker.router.addr;
    let mut socket = tokio::net::TcpStream::connect(addr).await.unwrap();
    let post = path.ends_with("/hls");
    let method = if post { "POST" } else { "GET" };
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Length: 0\r\n"
    );
    if let Some(token) = jwt {
        req.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
    for cookie in cookies {
        req.push_str(&format!(
            "Cookie: other=private-cookie; {NAME}={cookie}\r\n"
        ));
    }
    req.push_str(&format!("{INTERNAL}: forged-carrier\r\n\r\n"));
    socket.write_all(req.as_bytes()).await.unwrap();
    let mut bytes = Vec::new();
    socket
        .take(1024 * 1024 + 8192)
        .read_to_end(&mut bytes)
        .await
        .unwrap();
    contained(&bytes, jwt);
    let end = bytes.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = std::str::from_utf8(&bytes[..end]).unwrap();
    assert_eq!(
        head.split_whitespace()
            .nth(1)
            .unwrap()
            .parse::<u16>()
            .unwrap(),
        status,
        "{path}"
    );
    let body = &bytes[end + 4..];
    assert!(!head.contains(INTERNAL) && !body.windows(8).any(|w| w == b"eyJhbGci"));
    let mut fields = head
        .lines()
        .filter_map(|line| line.strip_prefix("set-cookie: "));
    let token = if post && status == 200 {
        let (session, _) = target(path).unwrap();
        assert!(head.lines().any(|l| l == "cache-control: no-store"));
        assert!(
            serde_json::from_slice::<Value>(body).unwrap()
                == json!({"session_id":session,"master_url":format!("{HLS}{session}/master.m3u8")})
        );
        fields
            .next()
            .unwrap()
            .strip_prefix(&format!("{NAME}="))
            .unwrap()
            .strip_suffix(&format!(
                "; HttpOnly; Max-Age=300; Path={HLS}{session}/; SameSite=Strict; Secure"
            ))
            .unwrap()
            .to_owned()
    } else {
        assert!(!head.contains("eyJ"));
        String::new()
    };
    assert!(fields.next().is_none());
    (token, body.to_vec())
}

async fn assets(worker: &Generation, session: &str, token: &str, status: u16) {
    for asset in ASSETS {
        let (_, body) = call(
            worker,
            &format!("{HLS}{session}/{asset}"),
            None,
            &[token],
            status,
        )
        .await;
        if status == 200 {
            assert!(body == fs::read(worker.root.join("hls").join(session).join(asset)).unwrap());
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hls_ticket_across_unix_replacement() {
    timeout(Duration::from_secs(60), exercise()).await.unwrap();
}

async fn exercise() {
    let (scratch, _trace) = workspace(&capture_fixture());
    let root = scratch.0.canonicalize().unwrap();
    tickets::provision(&root);
    fs::write(root.join(tickets::HLS_EXPERIMENT), []).unwrap();
    fs::write(root.join(tickets::HTTPS), []).unwrap();
    let db = ManuallyDrop::new(Scratch(root.join("index"))).open();
    // B's original grant was withdrawn in the progress corpus. Bind the
    // sibling to its live replacement in this isolated copy only.
    let sibling = root.join("hls").join(SIBLING);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(sibling.join("240p"))
        .unwrap();
    let mut size = 0;
    for asset in ASSETS {
        size += fs::copy(
            root.join("hls").join(SESSION).join(asset),
            sibling.join(asset),
        )
        .unwrap();
    }
    assert_eq!(db.execute("UPDATE media_hls_sessions SET package_root=?,grant_id='replacement',total_bytes=?,reserved_bytes=? WHERE session_id=?",rusqlite::params![sibling.to_str(),size,size,SIBLING]).unwrap(),1);
    let mut first = Generation::start(&root, 1).await;
    let write = first.auth.issue(USER, &[Scope::Write]);
    let read = first.auth.issue(USER, &[Scope::Read]);
    let foreign = first
        .auth
        .issue("fixture-user-2", &[Scope::Read, Scope::Write]);
    call(&first, POST, None, &[], 401).await;
    for denied in [&read, &foreign] {
        call(&first, POST, Some(denied), &[], 403).await;
    }
    call(&first, &POST.replace("%3A", ":"), Some(&write), &[], 404).await;
    let (a, _) = call(&first, POST, Some(&write), &[], 200).await;
    let (b, _) = call(&first, OTHER, Some(&write), &[], 200).await;
    let master = format!("{HLS}{SESSION}/master.m3u8");
    let key = fs::read(root.join(tickets::PUBLIC))
        .unwrap()
        .try_into()
        .unwrap();
    let ring = tickets::issuer(&root).unwrap();
    let claims = jwt::verify(&a, &key, Some(AUD), None, jwt::now_secs()).unwrap();
    let sign = |claims: Value| {
        ring.sign_token(&jwt::b64url(claims.to_string().as_bytes()), false)
            .unwrap()
    };
    let mut expired = json!(claims.raw);
    expired["iat"] = json!(1);
    expired["exp"] = json!(301);
    call(&first, &master, None, &[&sign(expired)], 401).await;
    for field in ["grant", "revision", "fingerprint", "offer"] {
        let mut stale = json!(claims.raw);
        stale["binding"][field] = json!("stale");
        call(&first, &master, None, &[&sign(stale)], 404).await;
    }
    let mut wrong = json!(claims.raw);
    wrong["aud"] = json!(jwt::MEDIA_CONTENT_AUDIENCE);
    call(&first, &master, None, &[&sign(wrong)], 401).await;
    assert!(to_cookie(
        target(OTHER),
        &Response::new(Body::empty()),
        HeaderValue::from_str(&a).unwrap(),
        &key
    )
    .is_none());
    assets(&first, SESSION, &a, 200).await;
    assets(&first, SIBLING, &b, 200).await;
    assets(&first, SIBLING, &a, 401).await;
    assets(&first, SESSION, &b, 401).await;
    call(&first, POST, None, &[&a], 401).await;
    call(&first, &master, Some(&a), &[], 401).await;
    call(&first, &master, None, &[&a, &a], 401).await;
    call(&first, &master, Some(&read), &[&b], 200).await;
    call(&first, &master, Some("bad"), &[&a], 200).await;
    for denied in [&write, &foreign] {
        call(&first, &master, Some(denied), &[&a], 403).await;
    }
    for asset in [
        "240p/%2e%2e/master.m3u8",
        "master.m3u8/extra",
        "240p/segment_00001.ts",
    ] {
        call(&first, &format!("{HLS}{SESSION}/{asset}"), None, &[&a], 401).await;
    }
    first.retire(false).await;
    let mut next = Generation::start(&root, 2).await;
    assets(&next, SESSION, &a, 200).await;
    assets(&next, SIBLING, &b, 200).await;
    let (renewed, _) = call(&next, POST, Some(&write), &[], 200).await;
    assets(&next, SESSION, &renewed, 200).await;
    for column in ["valid_until", "revoked_at"] {
        let filter="WHERE principal_scope=? AND grant_id=(SELECT grant_id FROM media_hls_sessions WHERE session_id=?)";
        let old: Option<String> = db
            .query_row(
                &format!("SELECT {column} FROM media_offer_grants {filter}"),
                [SCOPE, SESSION],
                |r| r.get(0),
            )
            .unwrap();
        let change = |date: Option<&str>| {
            assert_eq!(
                db.execute(
                    &format!("UPDATE media_offer_grants SET {column}=? {filter}"),
                    rusqlite::params![date, SCOPE, SESSION]
                )
                .unwrap(),
                1
            )
        };
        // Keep the grant interval well formed while moving its end into the past.
        change(Some(
            &(chrono::Utc::now() - chrono::Duration::seconds(1)).to_rfc3339(),
        ));
        assets(&next, SESSION, &a, 404).await;
        call(&next, POST, Some(&write), &[], 404).await;
        assets(&next, SIBLING, &b, 200).await;
        change(old.as_deref());
    }
    next.retire(false).await;
    // Keep the authority and valid grant; only disable the experimental policy.
    fs::remove_file(root.join(tickets::HLS_EXPERIMENT)).unwrap();
    let mut ordinary = Generation::start(&root, 3).await;
    call(&ordinary, &master, None, &[&renewed], 401).await;
    call(&ordinary, POST, Some(&write), &[], 404).await;
    call(&ordinary, &master, Some(&read), &[], 200).await;
    ordinary.retire(false).await;
}
