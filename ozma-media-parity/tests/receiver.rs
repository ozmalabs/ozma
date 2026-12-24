// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
#![cfg(unix)]

use ozma_media_parity::receiver::{Binding, Command, Error, Observation, Receiver};
use serde_json::{json, Value};
use std::{
    net::Ipv4Addr,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};

const ENDPOINT: &str = "http://127.0.0.1:8181/api/v1/media/offers/show%2F%C3%A9%20%23/content";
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
        offer_id: "show/é #".into(),
        offer_revision: "v1".into(),
        grant_id: "grant".into(),
        session_id: "session".into(),
        generation: 1,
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

async fn setup() -> (Receiver, Fake) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let fake = Fake::default();
    let server = fake.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(serve(stream, server.clone()));
        }
    });
    let receiver = Receiver::new(
        binding(),
        port,
        8181,
        "kodi",
        "test",
        Duration::from_millis(150),
        Duration::from_millis(260),
    )
    .unwrap();
    (receiver, fake)
}

fn active(position_ms: u64, speed: f64) -> Observation {
    Observation::Active {
        player_id: 7,
        position_ms,
        speed,
    }
}

#[tokio::test]
async fn authenticated_open_and_exact_command_mapping() {
    let (mut r, fake) = setup().await;
    let b = binding();
    for (command, expected) in [
        (OPEN, active(3250, 1.)),
        (Command::Pause, active(3250, 0.)),
        (Command::Pause, active(3250, 0.)),
        (Command::Resume, active(3250, 1.)),
        (Command::Resume, active(3250, 1.)),
        (Command::Seek(3723), active(3723000, 1.)),
        (Command::Stop, Observation::Stopped),
    ] {
        assert_eq!(r.execute(&b, command).await, Ok(expected));
    }
    assert_eq!(r.execute(&b, Command::Stop).await, Err(Error::Stale));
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
    let (mut r, fake) = setup().await;
    let b = binding();
    assert_eq!(
        r.execute(&b, Command::Open { ticket: "" }).await,
        Err(Error::Invalid)
    );
    assert_eq!(
        r.execute(
            &Binding {
                offer_id: "other".into(),
                ..binding()
            },
            OPEN
        )
        .await,
        Err(Error::Stale)
    );
    assert!(fake.lock().unwrap().calls.is_empty());
    r.execute(&b, OPEN).await.unwrap();
    let count = fake.lock().unwrap().calls.len();
    for stale in [
        Binding {
            generation: 2,
            ..binding()
        },
        Binding {
            session_id: "other".into(),
            ..binding()
        },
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
        assert_eq!(r.execute(&stale, Command::Stop).await, Err(Error::Stale));
    }
    assert_eq!(fake.lock().unwrap().calls.len(), count);
    assert_eq!(
        r.execute(&b, Command::Seek(7201)).await,
        Err(Error::Invalid)
    );
    fake.lock().unwrap().duplicate = true;
    assert_eq!(r.execute(&b, Command::Pause).await, Err(Error::Conflict));
    fake.lock().unwrap().duplicate = false;
    fake.lock().unwrap().broken_feedback = true;
    assert_eq!(r.execute(&b, Command::Stop).await, Err(Error::Unavailable));
    fake.lock().unwrap().broken_feedback = false;
    for file in [
        ENDPOINT.replace("8181", "9191"),
        ENDPOINT.replace("show", "movie"),
        format!("{ENDPOINT}/extra"),
    ] {
        fake.lock().unwrap().file = Some(file);
        assert_eq!(r.execute(&b, Command::Stop).await, Err(Error::Stale));
    }
    assert_eq!(fake.lock().unwrap().effects().len(), 1);
}

#[tokio::test]
async fn already_inactive_stop_requires_independent_readback_without_an_effect() {
    let (mut r, fake) = setup().await;
    r.execute(&binding(), OPEN).await.unwrap();
    fake.lock().unwrap().file = None;
    let before = fake.lock().unwrap().calls.len();
    assert_eq!(
        r.execute(&binding(), Command::Stop).await,
        Ok(Observation::Stopped)
    );
    let k = fake.lock().unwrap();
    assert_eq!(k.effects().len(), 1);
    assert_eq!(k.calls.len(), before + 2);
}

#[tokio::test]
async fn lost_applied_replies_reconcile_by_reads_only() {
    let (mut r, fake) = setup().await;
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
        r.execute(&binding(), cmd).await.unwrap();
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
        let (mut r, fake) = setup().await;
        fake.lock().unwrap().fault = fault;
        assert_eq!(
            r.execute(&binding(), OPEN).await,
            Err(Error::OutcomeUnknown)
        );
        assert_eq!(r.execute(&binding(), OPEN).await, Err(Error::Stale));
        let k = fake.lock().unwrap();
        assert_eq!(k.effects().len(), 1);
        assert!(k.calls.len() > 1);
    }
}

#[tokio::test]
async fn rejection_is_secret_free_and_unconfirmed_control_is_unknown() {
    let (mut r, fake) = setup().await;
    fake.lock().unwrap().fault = Fault::Reject;
    assert_eq!(r.execute(&binding(), OPEN).await, Err(Error::Rejected));
    assert_eq!(fake.lock().unwrap().calls.len(), 1);
    r.execute(&binding(), OPEN).await.unwrap();
    for command in [Command::Pause, Command::Seek(30), Command::Stop] {
        fake.lock().unwrap().fault = Fault::DropUnapplied;
        assert_eq!(
            r.execute(&binding(), command).await,
            Err(Error::OutcomeUnknown)
        );
    }
    assert_eq!(fake.lock().unwrap().effects().len(), 5);
}
