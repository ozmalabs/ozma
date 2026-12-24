// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::super::super::super::super::tickets::PUBLIC;
use super::*;
use std::{os::unix::fs::DirBuilderExt, process::Stdio};
use tokio::io::{AsyncBufReadExt, BufReader};

#[path = "issuance.rs"]
mod issuance;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn python_content_cookie_across_worker_replacement() {
    timeout(Duration::from_secs(60), exercise()).await.unwrap();
}

async fn exercise() {
    let (scratch, _trace) = workspace(&capture_fixture());
    let root = scratch.0.canonicalize().unwrap();
    let private = media(&root).await;
    let bytes = fs::read(private.join("media/movie.mp4")).unwrap();
    let mut requests = script(&["ab", "cd", "ab", "cd", "ab"], 2);
    let first_page = script(&["ab"], 2).len();
    requests.splice(
        first_page..first_page,
        [(0, 'a', Ready), (2, 'a', Ready)].repeat(7),
    );
    requests.extend([(0, 'a', Ready), (2, 'a', Ready)]);
    let peer = source_peer::Peer::launch(private, Viewer::Alice, requests, true).await;
    let db = seed(&root, peer.addr);
    fs::write(root.join(PLAYBACK), []).unwrap();
    let home = root.join("issuer");
    fs::DirBuilder::new().mode(0o700).create(&home).unwrap();
    let mut issuer = tokio::process::Command::new("python3")
        .args([
            "-IB",
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/scripts/provider_content_tickets.py"
            ),
        ])
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", &home)
        .env("TMPDIR", &home)
        .current_dir(&home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(issuer.stdout.take().unwrap()).lines();
    let key: [u8; 32] = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    fs::write(root.join(PUBLIC), key).unwrap();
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
    let binding = |key: &str| {
        db.query_row("SELECT offer_id,grant_id,json_extract(payload,'$.source_revision')
        FROM media_delivery_offers JOIN media_offer_grants USING(principal_scope,offer_id)
        WHERE principal_scope=? AND json_extract(payload,'$.provider_item_id')=? AND revoked_at IS NULL",
        [ALICE_SCOPE,&key.repeat(32)],|r|Ok(json!({"offer":r.get::<_,String>(0)?,"grant":r.get::<_,String>(1)?,"revision":r.get::<_,String>(2)?}))).unwrap()
    };
    let claims = binding("a");
    let id = claims["offer"].as_str().unwrap();
    issuer
        .stdin
        .take()
        .unwrap()
        .write_all(format!("{claims}\n").as_bytes())
        .await
        .unwrap();
    let tokens: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert!(issuer.wait().await.unwrap().success());
    let token = |name: &str| tokens[name].as_str().unwrap();
    let cookie = |name: &str| {
        format!(
            "Cookie: other=private-cookie; ozma_media_content={}\r\n",
            token(name)
        )
    };
    let valid = cookie("valid");
    // Even manually replaying the cookie outside its browser Path cannot
    // establish a general controller identity.
    let addr = first.router.addr;
    let mut socket = TcpStream::connect(addr).await.unwrap();
    socket.write_all(format!("GET {PATH}?work_id=movie:tmdb:101&edition_id=jellyfin:a HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n{valid}\r\n").as_bytes()).await.unwrap();
    let mut denied = Vec::new();
    socket.take(8192).read_to_end(&mut denied).await.unwrap();
    assert!(denied.starts_with(b"HTTP/1.1 401 "));
    hls::contained(&denied, Some(token("valid")));
    let jwt = first.auth.issue("fixture-user-1", &[Scope::Read]);
    let foreign = first.auth.issue("fixture-user-2", &[Scope::Read]);
    let write = first.auth.issue("fixture-user-1", &[Scope::Write]);
    let full = fetch(&first, id, None, "GET", &valid, 200).await;
    assert!(full.body == bytes);
    fetch(&first, id, None, "HEAD", &valid, 200)
        .await
        .has(&format!("content-length: {}", bytes.len()));
    fetch(
        &first,
        binding("b")["offer"].as_str().unwrap(),
        None,
        "GET",
        &valid,
        401,
    )
    .await;
    for (name, status) in [
        ("expired", 401),
        ("wrong_key", 401),
        ("wrong_audience", 401),
        ("foreign", 403),
        ("scope", 404),
        ("revision", 404),
        ("grant", 404),
    ] {
        fetch(&first, id, None, "GET", &cookie(name), status).await;
    }
    fetch(&first, id, None, "GET", &valid.repeat(2), 401).await;
    fetch(&first, id, Some(token("valid")), "GET", "", 401).await;
    fetch(&first, id, Some(&foreign), "GET", &valid, 403).await;
    fetch(&first, id, Some(&write), "GET", &valid, 403).await;
    fetch(&first, id, Some(&jwt), "GET", &cookie("grant"), 200).await;
    fetch(&first, id, Some("bad"), "GET", &valid, 200).await;
    let revoked = first.auth.issue("fixture-user-1", &[Scope::Read]);
    first.auth.revoke_token(&revoked).unwrap();
    fetch(&first, id, Some(&revoked), "GET", "", 401).await;
    first.retire(false).await;
    let (mut second, mut clock) = launch(2).await;
    let partial = fetch(
        &second,
        id,
        None,
        "GET",
        &format!("{valid}Range: bytes=5-20\r\n"),
        206,
    )
    .await;
    assert!(partial.body == bytes[5..21]);
    fetch(&second, id, None, "HEAD", &valid, 200).await;
    fetch(&second, id, Some(&jwt), "GET", "", 200).await;
    fetch(&second, id, Some(&revoked), "GET", "", 401).await;
    fetch(&second, id, None, "GET", &cookie("expired"), 401).await;
    tick(&mut clock, b'I', b'K').await;
    tick(&mut clock, b'I', b'K').await;
    fetch(&second, id, None, "GET", &valid, 404).await;
    fetch(&second, id, Some(&jwt), "GET", "", 404).await;
    tick(&mut clock, b'I', b'K').await;
    tick(&mut clock, b'I', b'K').await;
    assert_ne!(binding("a")["grant"], claims["grant"]);
    fetch(&second, id, None, "HEAD", &valid, 404).await;
    assert!(fetch(&second, id, Some(&jwt), "GET", "", 200).await.body == bytes);
    second.retire(false).await;
    peer.check(1);
}
