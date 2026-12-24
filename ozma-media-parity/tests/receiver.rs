// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
#![cfg(target_os = "linux")]

use ozma_media_parity::{
    playback_writer::{Acquisition, Writer},
    receiver::{Binding, Command, Error, Handle, Observation, Receiver, Recovery, Registry},
};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use std::{
    io::{BufRead, Write},
    net::Ipv4Addr,
    process::{Child, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};

const ENDPOINT: &str = "http://127.0.0.1:8181/api/v1/media/offers/show%2F%25%20%23/content";
const OPEN: Command<'static> = Command::Open {
    ticket: "fake+/=%|&",
};

fn binding() -> Binding {
    Binding {
        principal_scope: "house".into(),
        user_id: "viewer".into(),
        device_id: "tv".into(),
        destination_id: "lounge".into(),
        encoder_id: "encoder".into(),
        target: "Kodi".into(),
        offer_id: "show/% #".into(),
        offer_revision: "v1".into(),
        grant_id: "grant".into(),
    }
}

#[derive(Default, Clone, Copy)]
enum Fault {
    #[default]
    None,
    DropApplied,
    DropUnapplied,
    Timeout,
    WrongId,
    Reject,
    Malformed,
}

#[derive(Default)]
struct Kodi {
    calls: Vec<(String, Value)>,
    file: Option<String>,
    speed: i32,
    time: Value,
    fault: Fault,
    duplicate: bool,
    broken_feedback: bool,
    break_after_effect: bool,
    expire_on_properties: Option<Arc<AtomicU64>>,
}

impl Kodi {
    fn effects(&self) -> Vec<Value> {
        self.calls
            .iter()
            .filter(|(_, v)| !v["method"].as_str().unwrap().starts_with("Player.Get"))
            .map(|(_, v)| v.clone())
            .collect()
    }

    fn handle(&mut self, headers: String, request: Value) -> (Fault, Value) {
        self.calls.push((headers, request.clone()));
        let params = &request["params"];
        let method = request["method"].as_str().unwrap();
        let fault = if method.starts_with("Player.Get") {
            Fault::None
        } else {
            if std::mem::take(&mut self.break_after_effect) {
                self.broken_feedback = true;
            }
            std::mem::take(&mut self.fault)
        };
        if matches!(
            fault,
            Fault::Reject
                | Fault::DropUnapplied
                | Fault::Timeout
                | Fault::WrongId
                | Fault::Malformed
        ) {
            return (fault, Value::Null);
        }
        let result = match method {
            "Player.GetActivePlayers" if self.broken_feedback => {
                json!([{"type":"video","playerid":true}])
            }
            "Player.GetActivePlayers" if self.duplicate => {
                json!([{"type":"video","playerid":7},{"type":"video","playerid":8}])
            }
            "Player.GetActivePlayers" if self.file.is_some() => {
                json!([{"type":"video","playerid":7}])
            }
            "Player.GetActivePlayers" => json!([]),
            "Player.GetItem" => json!({"item":{"file":self.file}}),
            "Player.GetProperties" => {
                if let Some(clock) = self.expire_on_properties.take() {
                    clock.store(113, Ordering::SeqCst);
                }
                json!({"speed":self.speed,"time":self.time,"totaltime":{"hours":2}})
            }
            "Player.Open" => {
                self.file = Some(params["item"]["file"].as_str().unwrap().into());
                self.speed = 1;
                self.time = json!({"seconds":3,"milliseconds":250});
                json!("OK")
            }
            "Player.PlayPause" => {
                self.speed = i32::from(params["play"].as_bool().unwrap());
                json!({"speed":self.speed})
            }
            "Player.Seek" => {
                self.time = params["value"]["time"].clone();
                json!("OK")
            }
            "Player.Stop" => {
                self.file = None;
                json!("OK")
            }
            _ => panic!("unexpected method"),
        };
        (fault, result)
    }
}

type Fake = Arc<Mutex<Kodi>>;

async fn serve(stream: TcpStream, fake: Fake) {
    let mut reader = BufReader::new(stream);
    let mut headers = String::new();
    while !headers.ends_with("\r\n\r\n") {
        if reader.read_line(&mut headers).await.unwrap() == 0 {
            return;
        }
    }
    let length = headers
        .lines()
        .find_map(|s| s.strip_prefix("Content-Length: "))
        .unwrap()
        .parse()
        .unwrap();
    let mut body = vec![0; length];
    reader.read_exact(&mut body).await.unwrap();
    let (fault, result) = fake
        .lock()
        .unwrap()
        .handle(headers, serde_json::from_slice(&body).unwrap());
    let reply = match fault {
        Fault::DropApplied | Fault::DropUnapplied => return,
        Fault::Timeout => {
            let _ = reader.read_u8().await;
            return;
        }
        Fault::WrongId => json!({"jsonrpc":"2.0","id":true,"error":{"code":1,"message":"fake"}}),
        Fault::Malformed => {
            json!({"jsonrpc":"2.0","id":1,"result":null,"error":{"code":1,"message":"fake"}})
        }
        Fault::Reject => {
            json!({"jsonrpc":"2.0","id":1,"error":{"code":-1,"message":"secret echoed by Kodi"}})
        }
        Fault::None => json!({"jsonrpc":"2.0","id":1,"result":result}),
    }
    .to_string();
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
        reply.len()
    );
    let _ = reader.get_mut().write_all(response.as_bytes()).await;
}

struct Fixture {
    child: Child,
    db: Connection,
    clock: Arc<AtomicU64>,
    port: u16,
}

impl Fixture {
    fn registry(&self) -> Registry {
        let now = self.clock.clone();
        Registry {
            db: Connection::open_with_flags(
                self.db.path().unwrap(),
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
            )
            .unwrap(),
            writer: Writer::new(10., 16).unwrap(),
            now: Box::new(move || now.load(Ordering::SeqCst) as f64),
        }
    }

    fn reopen(&self, credential: &Recovery) -> Result<Receiver, Error> {
        Receiver::reopen(
            self.registry(),
            credential,
            "kodi",
            "test",
            (Duration::from_millis(150), Duration::from_millis(260)),
        )
    }

    fn journal(&self, b: &Handle) -> std::path::PathBuf {
        std::path::Path::new(self.db.path().unwrap())
            .with_file_name(format!("receiver-{}.sqlite", b.session_id))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // wait closes stdin, allowing the Python TemporaryDirectory to clean up.
        assert!(self.child.wait().unwrap().success());
    }
}

fn fixture(port: u16) -> Fixture {
    let mut child = std::process::Command::new("python3")
        .args(["-I", "-B", "scripts/playback_write_fixture.py"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"fixture\n")
        .unwrap();
    let mut line = String::new();
    std::io::BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let data: Value = serde_json::from_str(&line).unwrap();
    let open = || {
        Connection::open_with_flags(
            data["copy"].as_str().unwrap(),
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .unwrap()
    };
    let clock = Arc::new(AtomicU64::new(103));
    Fixture {
        child,
        db: open(),
        clock,
        port,
    }
}

async fn setup() -> (Receiver, Handle, Fake, Fixture) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let fixture = fixture(port);
    let fake = Fake::default();
    let server = fake.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(serve(stream, server.clone()));
        }
    });
    let (receiver, handle) = Receiver::acquire(
        fixture.registry(),
        binding(),
        port,
        8181,
        "kodi",
        "test",
        (Duration::from_millis(150), Duration::from_millis(260)),
    )
    .unwrap();
    (receiver, handle, fake, fixture)
}

fn active(position_ms: u64, speed: f64) -> Observation {
    Observation::Active {
        player_id: 7,
        position_ms,
        speed,
    }
}

fn snapshot(db: &Connection, b: &Handle) -> (String, Option<i64>, i64, bool) {
    db.query_row("SELECT state,last_sequence,position_ms,active FROM playback_owner_sessions WHERE session_id=?",[&b.session_id],|row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?))).unwrap()
}

#[tokio::test]
async fn registry_fences_before_any_rpc_and_rejects_replaced_owner() {
    let (mut r, b, fake, mut fixture) = setup().await;
    let db = &mut fixture.db;
    db.execute_batch("PRAGMA application_id=0").unwrap();
    assert_eq!(r.execute(&b, 1, OPEN).await, Err(Error::Unavailable));
    assert!(fake.lock().unwrap().calls.is_empty());
    db.execute_batch("PRAGMA application_id=0x4f5a5057")
        .unwrap();
    r.execute(&b, 1, OPEN).await.unwrap();
    let count = fake.lock().unwrap().calls.len();
    // Commit each mutation through a second connection so a cached lease cannot pass.
    for change in [
        "token_digest=zeroblob(32)",
        "principal_scope='other'",
        "principal_user_id='other'",
        "owner_id='receiver:other'",
        "encoder_id='other'",
        "destination_id='other'",
        "offer_id='other'",
        "grant_id='other'",
        "grant_id=NULL",
        "offer_binding='{}'",
        "invalidated=1",
        "active=0",
        "expired=1",
        "boot_epoch='old'",
        "last_sequence=2",
        "generation=generation+1",
    ] {
        let field = change.split_once('=').unwrap().0;
        let old: rusqlite::types::Value = db
            .query_row(
                &format!("SELECT {field} FROM playback_owner_sessions WHERE session_id=?"),
                [&b.session_id],
                |row| row.get(0),
            )
            .unwrap();
        db.execute(
            &format!("UPDATE playback_owner_sessions SET {change} WHERE session_id=?"),
            [&b.session_id],
        )
        .unwrap();
        assert_eq!(
            r.execute(&b, 2, Command::Pause).await,
            Err(Error::Stale),
            "{field}"
        );
        db.execute(
            &format!("UPDATE playback_owner_sessions SET {field}=? WHERE session_id=?"),
            rusqlite::params![old, b.session_id],
        )
        .unwrap();
    }
    fixture.clock.store(113, Ordering::SeqCst);
    assert_eq!(r.execute(&b, 2, Command::Stop).await, Err(Error::Stale));
    let a = &b.binding;
    let newer = Writer::new(10., 16)
        .unwrap()
        .acquire(
            db,
            &Acquisition {
                principal_scope: a.principal_scope.clone(),
                principal_user_id: a.user_id.clone(),
                owner_id: format!("receiver:{}", a.device_id),
                encoder_id: a.encoder_id.clone(),
                destination_id: a.destination_id.clone(),
                offer_id: a.offer_id.clone(),
                grant_id: Some(a.grant_id.clone()),
            },
            113.,
        )
        .unwrap();
    assert!(newer["generation"].as_i64().unwrap() > b.generation);
    assert_eq!(r.execute(&b, 2, Command::Resume).await, Err(Error::Stale));
    assert_eq!(fake.lock().unwrap().calls.len(), count);
    assert_eq!(snapshot(db, &b), ("playing".into(), Some(1), 3250, false));
}

#[tokio::test]
async fn expiry_during_player_reads_blocks_dispatch() {
    let (mut r, b, fake, fixture) = setup().await;
    r.execute(&b, 1, OPEN).await.unwrap();
    fake.lock().unwrap().expire_on_properties = Some(fixture.clock.clone());
    assert_eq!(r.execute(&b, 2, Command::Stop).await, Err(Error::Stale));
    assert_eq!(fake.lock().unwrap().effects().len(), 1);
    assert_eq!(
        snapshot(&fixture.db, &b),
        ("playing".into(), Some(1), 3250, true)
    );
}

#[tokio::test]
async fn failed_record_after_effect_is_never_retried() {
    let (mut r, b, fake, fixture) = setup().await;
    r.execute(&b, 1, OPEN).await.unwrap();
    fixture.db.execute_batch("CREATE TRIGGER deny_record BEFORE UPDATE ON playback_owner_sessions BEGIN SELECT RAISE(ABORT,'fixture'); END").unwrap();
    assert_eq!(
        r.execute(&b, 2, Command::Seek(45)).await,
        Err(Error::OutcomeUnknown)
    );
    let count = fake.lock().unwrap().calls.len();
    fixture
        .db
        .execute_batch("DROP TRIGGER deny_record")
        .unwrap();
    assert_eq!(
        r.execute(&b, 2, Command::Seek(45)).await,
        Err(Error::OutcomeUnknown)
    );
    assert_eq!(fake.lock().unwrap().calls.len(), count);
    assert_eq!(fake.lock().unwrap().effects().len(), 2);
    assert_eq!(
        snapshot(&fixture.db, &b),
        ("playing".into(), Some(1), 3250, true)
    );
    let credential = r.recovery();
    drop(r);
    let path = fixture.journal(&b);
    let observed = std::fs::read(&path).unwrap();
    let mut reopened = fixture.reopen(&credential).unwrap();
    assert_eq!(reopened.reconcile(&b, 2).await, Ok(active(45000, 1.)));
    drop(reopened);
    // Recreate the boundary after the writer committed and before journal finalization.
    std::fs::write(&path, observed).unwrap();
    fixture.db.execute_batch("CREATE TRIGGER deny_second_record BEFORE UPDATE ON playback_owner_sessions BEGIN SELECT RAISE(ABORT,'second write'); END").unwrap();
    let mut reopened = fixture.reopen(&credential).unwrap();
    assert_eq!(reopened.reconcile(&b, 2).await, Ok(active(45000, 1.)));
    assert_eq!(
        snapshot(&fixture.db, &b),
        ("playing".into(), Some(2), 45000, true)
    );
    assert_eq!(fake.lock().unwrap().calls.len(), count);
}

#[tokio::test]
async fn reopened_pending_open_and_seek_require_explicit_read_only_reconciliation() {
    let (mut r, b, fake, fixture) = setup().await;
    let recovery = r.recovery();
    assert!(fixture.reopen(&recovery).is_err());
    for (id, command, expected) in [
        (1, OPEN, active(3250, 1.)),
        (2, Command::Seek(90), active(90000, 1.)),
    ] {
        // Apply the effect, lose its reply, and hide feedback until the caller is gone.
        fake.lock().unwrap().fault = Fault::DropApplied;
        fake.lock().unwrap().break_after_effect = true;
        assert_eq!(r.execute(&b, id, command).await, Err(Error::OutcomeUnknown));
        let before = fake.lock().unwrap().calls.len();
        drop(r);
        r = fixture.reopen(&recovery).unwrap();
        assert_eq!(r.execute(&b, id, command).await, Err(Error::OutcomeUnknown));
        assert_eq!(r.execute(&b, id, Command::Stop).await, Err(Error::Conflict));
        assert_eq!(
            r.execute(&b, id + 1, Command::Stop).await,
            Err(Error::OutcomeUnknown)
        );
        assert_eq!(fake.lock().unwrap().calls.len(), before);
        fake.lock().unwrap().broken_feedback = false;
        assert_eq!(r.reconcile(&b, id).await, Ok(expected.clone()));
        assert_eq!(snapshot(&fixture.db, &b).1, Some(id as i64));
        assert_eq!(fake.lock().unwrap().effects().len(), id as usize);
        let count = fake.lock().unwrap().calls.len();
        drop(r);
        r = fixture.reopen(&recovery).unwrap();
        assert_eq!(r.execute(&b, id, command).await, Ok(expected.clone()));
        assert_eq!(r.reconcile(&b, id).await, Ok(expected));
        assert_eq!(fake.lock().unwrap().calls.len(), count);
    }
    assert_eq!(r.execute(&b, 1, OPEN).await, Err(Error::Stale));
    assert_eq!(
        r.execute(&b, 3, Command::Stop).await,
        Ok(Observation::Stopped)
    );
    drop(r);
    let count = fake.lock().unwrap().calls.len();
    let mut r = fixture.reopen(&recovery).unwrap();
    assert_eq!(
        r.execute(&b, 3, Command::Stop).await,
        Ok(Observation::Stopped)
    );
    assert_eq!(fake.lock().unwrap().calls.len(), count);
}

#[tokio::test]
async fn replacement_fences_old_unresolved_generation() {
    let (mut r, b, fake, fixture) = setup().await;
    let recovery = r.recovery();
    fake.lock().unwrap().fault = Fault::DropUnapplied;
    assert_eq!(r.execute(&b, 1, OPEN).await, Err(Error::OutcomeUnknown));
    drop(r);
    let mut r = fixture.reopen(&recovery).unwrap();
    assert_eq!(r.reconcile(&b, 1).await, Err(Error::OutcomeUnknown));
    assert_eq!(fake.lock().unwrap().effects().len(), 1);
    let count = fake.lock().unwrap().calls.len();
    fixture.clock.store(113, Ordering::SeqCst);
    let (mut replacement, new) = Receiver::acquire(
        fixture.registry(),
        binding(),
        fixture.port,
        8181,
        "kodi",
        "test",
        (Duration::from_millis(150), Duration::from_millis(260)),
    )
    .unwrap();
    assert!(new.generation > b.generation);
    assert_eq!(r.reconcile(&b, 1).await, Err(Error::Stale));
    drop(r);
    assert!(matches!(fixture.reopen(&recovery), Err(Error::Stale)));
    assert_eq!(replacement.execute(&b, 1, OPEN).await, Err(Error::Stale));
    assert_eq!(fake.lock().unwrap().calls.len(), count);
    replacement.execute(&new, 1, OPEN).await.unwrap();
    assert_eq!(fake.lock().unwrap().effects().len(), 2);
    assert_eq!(snapshot(&fixture.db, &new).1, Some(1));
}

#[tokio::test]
async fn missing_or_corrupt_pending_journal_never_reinitializes() {
    let (mut r, b, fake, fixture) = setup().await;
    let recovery = r.recovery();
    fake.lock().unwrap().fault = Fault::DropUnapplied;
    assert_eq!(r.execute(&b, 1, OPEN).await, Err(Error::OutcomeUnknown));
    drop(r);
    let path = fixture.journal(&b);
    let count = fake.lock().unwrap().calls.len();
    let bytes = std::fs::read(&path).unwrap();
    for secret in ["fake+/=%|&", "ozma_media_content", "a29kaTp0ZXN0"] {
        assert!(!bytes.windows(secret.len()).any(|w| w == secret.as_bytes()));
    }
    for sql in [
        "PRAGMA application_id=0",
        "UPDATE command_head SET tag=zeroblob(32)",
        "UPDATE command_head SET body=x'7b7d'",
        "DELETE FROM command_head",
    ] {
        std::fs::write(&path, &bytes).unwrap();
        Connection::open(&path).unwrap().execute_batch(sql).unwrap();
        assert!(matches!(fixture.reopen(&recovery), Err(Error::Unavailable)));
    }
    std::fs::write(&path, b"not a SQLite file").unwrap();
    assert!(matches!(fixture.reopen(&recovery), Err(Error::Unavailable)));
    std::fs::remove_file(&path).unwrap();
    assert!(matches!(fixture.reopen(&recovery), Err(Error::Unavailable)));
    assert!(!path.exists());
    assert_eq!(fake.lock().unwrap().calls.len(), count);
}

#[tokio::test]
async fn authenticated_open_and_exact_command_mapping() {
    let (mut r, b, fake, fixture) = setup().await;
    let mut sequence = 0;
    for (command, expected) in [
        (OPEN, active(3250, 1.)),
        (Command::Pause, active(3250, 0.)),
        (Command::Pause, active(3250, 0.)),
        (Command::Resume, active(3250, 1.)),
        (Command::Resume, active(3250, 1.)),
        (Command::Seek(3723), active(3723000, 1.)),
        (Command::Stop, Observation::Stopped),
    ] {
        assert_eq!(
            r.execute(&b, sequence as u64 + 1, command).await,
            Ok(expected)
        );
        sequence += 1;
        let state = match command {
            Command::Pause => "paused",
            Command::Stop => "ended",
            _ => "playing",
        };
        let position = if sequence >= 6 { 3723000 } else { 3250 };
        assert_eq!(
            snapshot(&fixture.db, &b),
            (
                state.into(),
                Some(sequence),
                position,
                command != Command::Stop
            )
        );
    }
    assert_eq!(r.execute(&b, 8, Command::Stop).await, Err(Error::Stale));
    let k = fake.lock().unwrap();
    let rpc = |method: &str, params: Value| json!({"jsonrpc":"2.0","id":1,"method":method,"params":params});
    assert_eq!(
        k.effects(),
        vec![
            rpc(
                "Player.Open",
                json!({"item":{"file":format!("{ENDPOINT}|Cookie=ozma_media_content%3Dfake%2B%2F%3D%25%7C%26")}})
            ),
            rpc("Player.PlayPause", json!({"playerid":7,"play":false})),
            rpc("Player.PlayPause", json!({"playerid":7,"play":true})),
            rpc(
                "Player.Seek",
                json!({"playerid":7,"value":{"time":{"hours":1,"minutes":2,"seconds":3}}})
            ),
            rpc("Player.Stop", json!({"playerid":7})),
        ]
    );
    for (headers, request) in &k.calls {
        assert!(headers.starts_with("POST /jsonrpc HTTP/1.1\r\nHost: 127.0.0.1:"));
        assert!(headers.contains("\r\nAuthorization: Basic a29kaTp0ZXN0\r\n"));
        assert!(!headers.to_lowercase().contains("cookie"));
        assert!(!headers.contains("fake"));
        if request["method"] != "Player.Open" {
            assert!(!request.to_string().contains("fake"));
            assert!(!request.to_string().contains("ozma_media_content"));
        }
        match request["method"].as_str().unwrap() {
            "Player.GetActivePlayers" => assert_eq!(request["params"], json!({})),
            "Player.GetItem" => assert_eq!(
                request["params"],
                json!({"playerid":7,"properties":["title","file"]})
            ),
            "Player.GetProperties" => assert_eq!(
                request["params"],
                json!({"playerid":7,"properties":["time","totaltime","speed"]})
            ),
            _ => (),
        }
    }
}

#[tokio::test]
async fn stale_authority_never_contacts_kodi_and_changed_player_never_receives_controls() {
    let (mut r, b, fake, _fixture) = setup().await;
    assert_eq!(
        r.execute(&b, 1, Command::Open { ticket: "" }).await,
        Err(Error::Invalid)
    );
    assert_eq!(
        r.execute(
            &Handle {
                binding: Binding {
                    offer_id: "other".into(),
                    ..binding()
                },
                ..b.clone()
            },
            1,
            OPEN
        )
        .await,
        Err(Error::Stale)
    );
    assert!(fake.lock().unwrap().calls.is_empty());
    r.execute(&b, 1, OPEN).await.unwrap();
    let count = fake.lock().unwrap().calls.len();
    for stale in [
        Handle {
            generation: b.generation + 1,
            ..b.clone()
        },
        Handle {
            session_id: "other".into(),
            ..b.clone()
        },
    ] {
        assert_eq!(r.execute(&stale, 2, Command::Stop).await, Err(Error::Stale));
    }
    for binding in [
        Binding {
            grant_id: "new".into(),
            ..binding()
        },
        Binding {
            offer_revision: "v2".into(),
            ..binding()
        },
        Binding {
            destination_id: "other".into(),
            ..binding()
        },
        Binding {
            user_id: "other".into(),
            ..binding()
        },
    ] {
        assert_eq!(
            r.execute(
                &Handle {
                    binding,
                    ..b.clone()
                },
                2,
                Command::Stop
            )
            .await,
            Err(Error::Stale)
        );
    }
    assert_eq!(fake.lock().unwrap().calls.len(), count);
    assert_eq!(
        r.execute(&b, 2, Command::Seek(7201)).await,
        Err(Error::Invalid)
    );
    fake.lock().unwrap().duplicate = true;
    assert_eq!(r.execute(&b, 2, Command::Pause).await, Err(Error::Conflict));
    fake.lock().unwrap().duplicate = false;
    fake.lock().unwrap().broken_feedback = true;
    assert_eq!(
        r.execute(&b, 2, Command::Stop).await,
        Err(Error::Unavailable)
    );
    fake.lock().unwrap().broken_feedback = false;
    for file in [
        ENDPOINT.replace("8181", "9191"),
        ENDPOINT.replace("show", "movie"),
        format!("{ENDPOINT}/extra"),
    ] {
        fake.lock().unwrap().file = Some(file);
        assert_eq!(r.execute(&b, 2, Command::Stop).await, Err(Error::Stale));
    }
    assert_eq!(fake.lock().unwrap().effects().len(), 1);
}

#[tokio::test]
async fn already_inactive_stop_requires_independent_readback_without_an_effect() {
    let (mut r, b, fake, _fixture) = setup().await;
    r.execute(&b, 1, OPEN).await.unwrap();
    fake.lock().unwrap().file = None;
    let before = fake.lock().unwrap().calls.len();
    assert_eq!(
        r.execute(&b, 2, Command::Stop).await,
        Ok(Observation::Stopped)
    );
    let k = fake.lock().unwrap();
    assert_eq!(k.effects().len(), 1);
    assert_eq!(k.calls.len(), before + 2);
}

#[tokio::test]
async fn lost_applied_replies_reconcile_by_reads_only() {
    let (mut r, b, fake, fixture) = setup().await;
    for (i, cmd) in [
        OPEN,
        Command::Pause,
        Command::Resume,
        Command::Seek(600),
        Command::Stop,
    ]
    .into_iter()
    .enumerate()
    {
        fake.lock().unwrap().fault = Fault::DropApplied;
        r.execute(&b, i as u64 + 1, cmd).await.unwrap();
        assert_eq!(snapshot(&fixture.db, &b).1, Some(i as i64 + 1));
        assert_eq!(fake.lock().unwrap().effects().len(), i + 1);
    }
}

#[tokio::test]
async fn timeout_loss_and_invalid_envelopes_never_reissue_open() {
    for fault in [
        Fault::Timeout,
        Fault::DropUnapplied,
        Fault::WrongId,
        Fault::Malformed,
    ] {
        let (mut r, b, fake, fixture) = setup().await;
        fake.lock().unwrap().fault = fault;
        assert_eq!(r.execute(&b, 1, OPEN).await, Err(Error::OutcomeUnknown));
        let count = fake.lock().unwrap().calls.len();
        assert_eq!(r.execute(&b, 1, OPEN).await, Err(Error::OutcomeUnknown));
        assert_eq!(snapshot(&fixture.db, &b), ("opening".into(), None, 0, true));
        let k = fake.lock().unwrap();
        assert_eq!(count, k.calls.len());
        assert_eq!(k.effects().len(), 1);
        assert!(k.calls.len() > 1);
    }
}

#[tokio::test]
async fn rejection_is_secret_free_and_unconfirmed_control_is_unknown() {
    for command in [Command::Pause, Command::Seek(30), Command::Stop] {
        let (mut r, b, fake, fixture) = setup().await;
        fake.lock().unwrap().fault = Fault::Reject;
        assert_eq!(r.execute(&b, 1, OPEN).await, Err(Error::Rejected));
        assert_eq!(fake.lock().unwrap().calls.len(), 1);
        r.execute(&b, 2, OPEN).await.unwrap();
        fake.lock().unwrap().fault = Fault::DropUnapplied;
        assert_eq!(r.execute(&b, 3, command).await, Err(Error::OutcomeUnknown));
        let count = fake.lock().unwrap().calls.len();
        assert_eq!(r.execute(&b, 3, command).await, Err(Error::OutcomeUnknown));
        assert_eq!(fake.lock().unwrap().calls.len(), count);
        assert_eq!(fake.lock().unwrap().effects().len(), 3);
        assert_eq!(
            snapshot(&fixture.db, &b),
            ("playing".into(), Some(1), 3250, true)
        );
    }
}
