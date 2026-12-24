// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Ordered Jellyfin credentials on both direct-stream aliases.
pub(super) mod mutations;
use super::*;
use crate::jellyfin::{mutations::FixtureWriter, Catalog};
use ozma_capability::manifest::CredentialIn::{Header, Query};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const SCOPE: &str = "viewer:direct";
const LOG: &str = "direct-attempts";

fn bound(worker: &Writer, cx: &Cx) -> bool {
    worker.verified(cx).is_ok()
        && worker
            .root
            .join("compat/catalog.sqlite")
            .canonicalize()
            .is_ok_and(|p| p == worker.root.join("index/native.sqlite"))
}

fn credentials(request: &HttpRequest, kind: &str) -> u8 {
    assert!(request.context.principal.is_none() && request.context.scopes.is_none());
    assert!(!request.query.to_ascii_lowercase().contains("api_key"));
    for name in [
        "x-emby-token",
        "authorization",
        "cookie",
        "x-ozma-legacy-credential-authorization",
    ] {
        assert!(request.header(name).is_none());
    }
    let credentials = request.context.credentials.as_deref().unwrap_or_default();
    assert_eq!(request.context.credential.as_ref(), credentials.first());
    let mut previous = 0;
    let mut mask = 0u8;
    for credential in credentials {
        assert!(!request.query.contains(&credential.value));
        assert_eq!(credential.kind, kind);
        let rank = match (credential.in_, credential.name.as_str()) {
            (Query, "api_key") if kind == "jellyfin_stream" => 1,
            (Header, "x-emby-token") => 2,
            (Header, "authorization") => 3,
            _ => panic!("unexpected credential source"),
        };
        assert!(rank > previous);
        previous = rank;
        mask |= 1 << (rank - 1);
    }
    mask
}

pub(super) fn dispatch(worker: &Writer, request: HttpRequest, cx: &Cx) -> HttpResponse {
    let unavailable = || HttpResponse::json(503, &json!({"detail":"storage unavailable"}));
    let alias = request.path.starts_with("/emby/");
    assert_eq!(request.route, DIRECT[usize::from(alias)]);
    assert_eq!(request.method, Method::Get);
    let mask = credentials(&request, "jellyfin_stream");
    let mut headers = request.headers;
    let mut ticket = None;
    for credential in request.context.credentials.unwrap_or_default() {
        if credential.name == "api_key" {
            ticket = Some(credential.value);
        } else {
            headers.push((credential.name, credential.value));
        }
    }
    // The parent independently checks both the route and the exact sources
    // present on every dispatch. No values or request URLs are recorded.
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(worker.root.join(LOG))
        .unwrap()
        .write_all(&[if alias { b'E' } else { b'C' }, mask])
        .unwrap();
    if !bound(worker, cx) {
        return unavailable();
    }
    let users = ["alice".into(), "bob".into()];
    let catalog = Catalog {
        viewer: "alice",
        scope: SCOPE,
        users: &users,
    };
    let Some(stream) = worker.direct.get() else {
        return unavailable();
    };
    let Ok(response) = stream.get(&catalog, &request.path, ticket.as_deref(), &headers) else {
        return unavailable();
    };
    if !bound(worker, cx) {
        return unavailable();
    }
    let mut reply = HttpResponse::new(response.status, response.body);
    reply.headers = response.headers.into_iter().collect();
    reply
}

struct Client {
    item: String,
    login: String,
    other: String,
    foreign: String,
    ticket: String,
    attempts: Vec<u8>,
}

impl Client {
    async fn check(&mut self, worker: &Generation, alias: bool, sources: [&str; 3], status: u16) {
        let [ticket, emby, browser] = sources.map(|name| match name {
            "ticket" => self.ticket.as_str(),
            "foreign" => self.foreign.as_str(),
            "alice" => self.login.as_str(),
            "bob" => self.other.as_str(),
            "" => "",
            "bad" => "invalid-credential",
            _ => unreachable!(),
        });
        let prefix = if alias { "/emby" } else { "" };
        let mut path = format!("{prefix}/Videos/{}/stream", self.item);
        if !ticket.is_empty() {
            path.push_str(&format!("?api_key={ticket}"));
        }
        let mut headers = String::new();
        // Reverse transport order: the context must follow the manifest.
        if !browser.is_empty() {
            headers.push_str(&format!(
                "Authorization: MediaBrowser Client=\"fixture\", Token=\"{browser}\"\r\n"
            ));
        }
        if !emby.is_empty() {
            headers.push_str(&format!("X-Emby-Token: {emby}\r\n"));
        }
        let addr = worker.router.addr;
        let request = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nRange: bytes=5-10\r\nCookie: ozma_session=private-cookie\r\nX-Ozma-Legacy-Credential-Authorization: Bearer forged-carrier\r\n{headers}\r\n");
        let mut bytes = Vec::new();
        timeout(LIMIT, async {
            let mut socket = tokio::net::TcpStream::connect(addr).await.unwrap();
            socket.write_all(request.as_bytes()).await.unwrap();
            socket.take(8193).read_to_end(&mut bytes).await.unwrap();
        })
        .await
        .unwrap();
        assert!(bytes.len() <= 8192);
        for secret in [&self.login, &self.other, &self.ticket, &self.foreign] {
            hls::contained(&bytes, Some(secret));
        }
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
            status,
            "{prefix} {sources:?}"
        );
        if status == 206 {
            assert_eq!(body, "56789a");
            for h in [
                "content-type: video/mp4",
                "content-length: 6",
                "content-range: bytes 5-10/16",
                "cache-control: private, no-store",
                "x-content-type-options: nosniff",
            ] {
                assert!(
                    head.lines().any(|line| line.eq_ignore_ascii_case(h)),
                    "missing {h}"
                );
            }
        } else {
            assert_ne!(body, "56789a");
        }
        if worker.host.active_generation("probe").is_some() {
            self.attempts.push(if alias { b'E' } else { b'C' });
            self.attempts
                .push(sources.iter().enumerate().fold(0, |mask, (i, value)| {
                    mask | (u8::from(!value.is_empty()) << i)
                }));
        }
        assert_eq!(fs::read(worker.root.join(LOG)).unwrap(), self.attempts);
    }
}

fn logins(root: &Path) -> (String, String, String, FixtureWriter, FixtureWriter) {
    let compat = root.join("compat");
    let run = format!("{:x}", Sha256::digest(root.as_os_str().as_encoded_bytes()));
    let db = rusqlite::Connection::open(compat.join("compat.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE ozma_parity_authenticated_fixture(run_id TEXT,viewer TEXT)")
        .unwrap();
    for viewer in ["alice", "bob"] {
        db.execute(
            "INSERT INTO ozma_parity_authenticated_fixture VALUES(?,?)",
            [run.as_str(), viewer],
        )
        .unwrap();
    }
    let item: String = db.query_row("SELECT compat_id FROM compat_item_ids WHERE user_id='alice' AND principal_scope=? AND provider_item_id='movie'",[SCOPE], |r| r.get(0)).unwrap();
    drop(db);
    let mut alice = FixtureWriter::open(&compat, &run, "alice").unwrap();
    let login = alice.issue_login(600).unwrap();
    let mut bob = FixtureWriter::open(&compat, &run, "bob").unwrap();
    let other = bob.issue_login(600).unwrap();
    (item, login, other, alice, bob)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn direct_stream_aliases_use_only_ordered_credentials() {
    let (scratch, _trace) = workspace(&capture_fixture());
    let root = scratch.0.canonicalize().unwrap();
    let compat = root.join("compat");
    let (item, login, other, mut alice, mut bob) = logins(&root);
    let ticket = alice
        .issue_ticket(&login, &item, "direct", "direct-grant", 600)
        .unwrap();
    let foreign = bob
        .issue_ticket(&other, &item, "direct", "direct-grant", 600)
        .unwrap();
    let mut client = Client {
        item,
        login,
        ticket,
        other,
        foreign,
        attempts: vec![],
    };
    let mut first = Generation::with_profile(&root, 1, ErrorProfile::A4)
        .await
        .unwrap();
    for alias in [false, true] {
        for (sources, status) in [
            (["", "", ""], 401),
            (["", "", "alice"], 206),
            (["", "bob", "alice"], 403),
            (["bad", "alice", "bob"], 206),
            (["ticket", "bob", "bob"], 206),
            (["foreign", "alice", "alice"], 403),
            (["ticket", "", ""], 206),
        ] {
            client.check(&first, alias, sources, status).await;
        }
    }
    first.retire(false).await;
    client.check(&first, false, ["ticket", "", ""], 503).await;
    let mut next = Generation::with_profile(&root, 2, ErrorProfile::A4)
        .await
        .unwrap();
    let epoch = compat.join(ozma_capability::leases::EPOCH_FILE);
    let index = ManuallyDrop::new(Scratch(root.join("index"))).open();
    let revoke = |at: Option<&str>| {
        assert_eq!(index.execute("UPDATE media_offer_grants SET revoked_at=? WHERE principal_scope=? AND grant_id='direct-grant'",rusqlite::params![at,SCOPE]).unwrap(),1);
    };
    for alias in [false, true] {
        client.check(&next, alias, ["ticket", "", ""], 206).await;
        fs::write(&epoch, "1").unwrap();
        client.check(&next, alias, ["ticket", "", ""], 503).await;
        fs::write(&epoch, "2").unwrap();
        revoke(Some("2020-01-01T00:00:00+00:00"));
        client
            .check(&next, alias, ["ticket", "alice", ""], 403)
            .await;
        client.check(&next, alias, ["", "alice", ""], 404).await;
        revoke(None);
    }
    let source = compat.join("source/sample.mp4");
    let original = fs::read(&source).unwrap();
    fs::write(&source, b"xxxxxxxxxxxxxxxx").unwrap();
    client.check(&next, false, ["ticket", "", ""], 404).await;
    fs::write(&source, original).unwrap();
    assert!(alice.revoke_ticket(&client.ticket).unwrap());
    client.check(&next, true, ["ticket", "", ""], 401).await;
    client
        .check(&next, false, ["ticket", "alice", ""], 206)
        .await;
    assert!(alice.revoke_login(&client.login).unwrap());
    for alias in [false, true] {
        client.check(&next, alias, ["", "alice", ""], 401).await;
    }
    next.retire(false).await;
    client.check(&next, true, ["", "alice", ""], 503).await;
}
