// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Isolated managed Kodi executor over the synthetic playback registry.

use crate::playback_writer::{Acquisition, Event, Writer};
use base64::{engine::general_purpose::STANDARD, Engine};
use hmac::digest::CtOutput;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{net::Ipv4Addr, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::{sleep, timeout},
};

/// Server-side snapshot, including the revision of the complete authorized offer.
#[derive(Clone, PartialEq, Eq)]
pub struct Binding {
    pub principal_scope: String,
    pub user_id: String,
    pub device_id: String,
    pub destination_id: String,
    pub encoder_id: String,
    pub target: String,
    pub offer_id: String,
    pub offer_revision: String,
    pub grant_id: String,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Handle {
    pub binding: Binding,
    pub session_id: String,
    pub generation: i64,
}

/// Clock uses the same synthetic epoch as playback_write_fixture.py.
pub struct Registry {
    pub db: Connection,
    pub writer: Writer,
    pub now: Box<dyn Fn() -> f64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Command<'a> {
    Open { ticket: &'a str },
    Pause,
    Resume,
    Seek(u64), // whole seconds
    Stop,
}

#[derive(Debug, PartialEq)]
pub enum Observation {
    Active {
        player_id: i64,
        position_ms: u64,
        speed: f64,
    },
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Conflict,
    Stale,
    Unavailable,
    Rejected,
    OutcomeUnknown,
}

pub struct Receiver {
    handle: Handle,
    registry: Registry,
    lease: Event,
    pending: bool,
    endpoint: String,
    port: u16,
    basic: String,
    rpc_timeout: Duration,
    observation_timeout: Duration,
    opened: bool,
    stopped: bool,
}

fn quote(s: &str) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            write!(out, "%{b:02X}").unwrap();
        }
    }
    out
}

struct Player {
    id: i64,
    position: f64,
    total: Option<f64>,
    speed: f64,
}

fn seconds(value: &Value) -> Option<f64> {
    let time = value.as_object()?;
    let part = |key| time.get(key).map_or(Some(0.), Value::as_f64);
    let n = part("hours")? * 3600.
        + part("minutes")? * 60.
        + part("seconds")?
        + part("milliseconds")? / 1000.;
    (n.is_finite() && n >= 0.).then_some(n)
}

impl Receiver {
    /// Both ports are on 127.0.0.1. Only Kodi is contacted by this library.
    pub fn acquire(
        mut registry: Registry,
        binding: Binding,
        kodi_port: u16,
        content_port: u16,
        user: &str,
        password: &str,
        timeouts: (Duration, Duration),
    ) -> Result<(Self, Handle), Error> {
        let (rpc_timeout, observation_timeout) = timeouts;
        let fields = [
            &binding.principal_scope,
            &binding.user_id,
            &binding.device_id,
            &binding.destination_id,
            &binding.encoder_id,
            &binding.target,
            &binding.offer_id,
            &binding.offer_revision,
            &binding.grant_id,
        ];
        if fields.iter().any(|v| {
            v.trim().is_empty() || v.chars().count() > 256 || v.chars().any(char::is_control)
        }) || matches!(binding.offer_id.as_str(), "." | "..")
            || binding.target.chars().count() > 128
            || binding.device_id.chars().count() > 247
            || user.contains(':')
            || kodi_port == 0
            || content_port == 0
            || rpc_timeout.is_zero()
            || observation_timeout.is_zero()
        {
            return Err(Error::Invalid);
        }
        let endpoint = format!(
            "http://127.0.0.1:{content_port}/api/v1/media/offers/{}/content",
            quote(&binding.offer_id)
        );
        let request = Acquisition {
            principal_scope: binding.principal_scope.clone(),
            principal_user_id: binding.user_id.clone(),
            owner_id: format!("receiver:{}", binding.device_id),
            encoder_id: binding.encoder_id.clone(),
            destination_id: binding.destination_id.clone(),
            offer_id: binding.offer_id.clone(),
            grant_id: Some(binding.grant_id.clone()),
        };
        let acquired = registry
            .writer
            .acquire(&mut registry.db, &request, (registry.now)())
            .map_err(|_| Error::Unavailable)?;
        match acquired["status"].as_u64() {
            Some(409) => return Err(Error::Conflict),
            Some(422) => return Err(Error::Invalid),
            Some(_) => return Err(Error::Unavailable),
            None => (),
        }
        let handle = Handle {
            binding,
            session_id: acquired["session_id"]
                .as_str()
                .ok_or(Error::Unavailable)?
                .into(),
            generation: acquired["generation"].as_i64().ok_or(Error::Unavailable)?,
        };
        let lease = Event {
            session_id: handle.session_id.clone(),
            generation: handle.generation,
            principal_scope: request.principal_scope,
            principal_user_id: request.principal_user_id,
            lease_token: acquired["lease_token"]
                .as_str()
                .ok_or(Error::Unavailable)?
                .into(),
            sequence: 0,
            position_ms: 0,
            event: String::new(),
        };
        Ok((
            Self {
                handle: handle.clone(),
                registry,
                lease,
                pending: false,
                endpoint,
                port: kodi_port,
                basic: STANDARD.encode(format!("{user}:{password}")),
                rpc_timeout,
                observation_timeout,
                opened: false,
                stopped: false,
            },
            handle,
        ))
    }

    fn check_lease(&self) -> Result<(), Error> {
        let db = &self.registry.db;
        let now = (self.registry.now)();
        let marker: i64 = db
            .query_row("PRAGMA main.application_id", [], |r| r.get(0))
            .map_err(|_| Error::Unavailable)?;
        if marker != 0x4f5a5057 || !now.is_finite() || !db.is_autocommit() {
            return Err(Error::Unavailable);
        }
        let b = &self.handle.binding;
        let offer = json!({"binding":["tuple",[["tuple",[["str","offer_id"],["str",b.offer_id]]]]],"version":1}).to_string();
        let digest = db.query_row(
            "SELECT s.token_digest FROM main.playback_owner_sessions s
             JOIN main.playback_owner_meta m ON m.singleton=1 AND m.schema_version=1
               AND s.boot_epoch=m.boot_epoch AND s.generation <= m.generation
             WHERE s.session_id=? AND s.generation=? AND s.principal_scope=? AND s.principal_user_id=?
               AND s.owner_id=? AND s.encoder_id=? AND s.destination_id=? AND s.offer_id=?
               AND s.grant_id=? AND s.offer_binding=? AND s.active=1 AND s.invalidated=0
               AND s.expired=0 AND s.expires_at>? AND s.last_sequence IS ?",
            params![self.handle.session_id, self.handle.generation, b.principal_scope, b.user_id,
                format!("receiver:{}", b.device_id), b.encoder_id, b.destination_id, b.offer_id,
                b.grant_id, offer, now, (self.lease.sequence != 0).then_some(self.lease.sequence)],
            |r| r.get::<_, [u8;32]>(0),
        ).optional().map_err(|_| Error::Unavailable)?.ok_or(Error::Stale)?;
        if CtOutput::<Sha256>::new(digest.into())
            != CtOutput::<Sha256>::new(Sha256::digest(self.lease.lease_token.as_bytes()))
        {
            return Err(Error::Stale);
        }
        Ok(())
    }

    /// The caller supplies a fresh server-authorized handle; the token stays private.
    pub async fn execute(
        &mut self,
        current: &Handle,
        command: Command<'_>,
    ) -> Result<Observation, Error> {
        if current != &self.handle || self.stopped {
            return Err(Error::Stale);
        }
        if self.pending {
            return Err(Error::OutcomeUnknown);
        }
        self.check_lease()?;
        let observation = self.dispatch(command).await?;
        // A failed post-effect fence or write must never invite a second dispatch.
        self.pending = true;
        self.check_lease().map_err(|_| Error::OutcomeUnknown)?;
        self.lease.event = match observation {
            Observation::Stopped => "ended",
            Observation::Active {
                position_ms, speed, ..
            } => {
                self.lease.position_ms = position_ms as i64;
                if matches!(command, Command::Seek(_)) {
                    "seeked"
                } else if speed == 0. {
                    "paused"
                } else {
                    "playing"
                }
            }
        }
        .into();
        self.lease.sequence = self
            .lease
            .sequence
            .checked_add(1)
            .ok_or(Error::OutcomeUnknown)?;
        let recorded = self
            .registry
            .writer
            .record(&mut self.registry.db, &self.lease, (self.registry.now)())
            .map_err(|_| Error::OutcomeUnknown)?;
        if recorded["sequence"].as_i64() != Some(self.lease.sequence) {
            return Err(Error::OutcomeUnknown);
        }
        self.stopped = observation == Observation::Stopped;
        self.pending = false;
        Ok(observation)
    }

    async fn dispatch(&mut self, command: Command<'_>) -> Result<Observation, Error> {
        let mut stopped_id = None;
        let effect = if let Command::Open { ticket } = command {
            if self.opened {
                return Err(Error::Stale);
            }
            if ticket.is_empty() || ticket.chars().any(char::is_control) {
                return Err(Error::Invalid);
            }
            let file = format!(
                "{}|Cookie=ozma_media_content%3D{}",
                self.endpoint,
                quote(ticket)
            );
            self.opened = true;
            self.pending = true;
            self.rpc("Player.Open", json!({"item":{"file":file}})).await
        } else {
            if !self.opened {
                return Err(Error::Stale);
            }
            let ids = self.videos().await?;
            if ids.is_empty() && command == Command::Stop {
                self.pending = true;
                return self.read_back(command, None).await;
            }
            let player = self.player(&ids).await?;
            let id = player.id;
            if let Command::Seek(s) = command {
                if player.total.is_some_and(|total| s as f64 > total) {
                    return Err(Error::Invalid);
                }
            }
            self.check_lease()?;
            self.pending = true;
            match command {
                Command::Pause | Command::Resume => {
                    let play = command == Command::Resume;
                    if play == (player.speed != 0.) {
                        Ok(Value::Null)
                    } else {
                        self.rpc("Player.PlayPause", json!({"playerid":id,"play":play}))
                            .await
                    }
                }
                Command::Seek(s) => {
                    self.rpc(
                        "Player.Seek",
                        json!({"playerid":id,"value":{"time":{
                            "hours":s/3600,"minutes":s/60%60,"seconds":s%60
                        }}}),
                    )
                    .await
                }
                Command::Stop => {
                    stopped_id = Some(id);
                    self.rpc("Player.Stop", json!({"playerid":id})).await
                }
                Command::Open { .. } => unreachable!(),
            }
        };
        // A lost or malformed reply may follow a successful effect. Only reads below.
        if matches!(effect, Err(Error::Rejected)) {
            self.pending = false;
            if matches!(command, Command::Open { .. }) {
                self.opened = false;
            }
            return Err(Error::Rejected);
        }
        self.read_back(command, stopped_id).await
    }

    async fn read_back(
        &mut self,
        command: Command<'_>,
        stopped_id: Option<i64>,
    ) -> Result<Observation, Error> {
        timeout(self.observation_timeout, self.confirm(command, stopped_id))
            .await
            .map_err(|_| Error::OutcomeUnknown)
    }

    async fn confirm(&self, command: Command<'_>, stopped_id: Option<i64>) -> Observation {
        loop {
            let ids = self.videos().await;
            if command == Command::Stop {
                if ids.is_ok_and(|ids| {
                    stopped_id.map_or_else(|| ids.is_empty(), |id| !ids.contains(&id))
                }) {
                    return Observation::Stopped;
                }
            } else if let Ok(ids) = ids {
                if let Ok(p) = self.player(&ids).await {
                    let matched = match command {
                        Command::Open { .. } => true,
                        Command::Pause => p.speed == 0.,
                        Command::Resume => p.speed > 0.,
                        Command::Seek(s) => (p.position - s as f64).abs() <= 2.,
                        Command::Stop => unreachable!(),
                    };
                    if matched {
                        return Observation::Active {
                            player_id: p.id,
                            speed: p.speed,
                            position_ms: ((p.position * 1000.).round_ties_even() as u64)
                                .min(crate::playback::MAX_POSITION_MS),
                        };
                    }
                }
            }
            sleep(Duration::from_millis(100)).await;
        }
    }

    async fn videos(&self) -> Result<Vec<i64>, Error> {
        let active = self.rpc("Player.GetActivePlayers", json!({})).await?;
        let mut ids = Vec::new();
        for p in active.as_array().ok_or(Error::Unavailable)? {
            match p["type"].as_str() {
                Some("video") => ids.push(p["playerid"].as_i64().ok_or(Error::Unavailable)?),
                Some("audio" | "picture") => (),
                _ => return Err(Error::Unavailable),
            }
        }
        Ok(ids)
    }

    async fn player(&self, ids: &[i64]) -> Result<Player, Error> {
        let &[id] = ids else {
            return Err(if ids.is_empty() {
                Error::Stale
            } else {
                Error::Conflict
            });
        };
        let item = self
            .rpc(
                "Player.GetItem",
                json!({"playerid":id,"properties":["title","file"]}),
            )
            .await?;
        let file = item["item"]["file"].as_str().ok_or(Error::Unavailable)?;
        if file.split(['|', '?', '#']).next() != Some(&self.endpoint) {
            return Err(Error::Stale);
        }
        let props = self
            .rpc(
                "Player.GetProperties",
                json!({"playerid":id,"properties":["time","totaltime","speed"]}),
            )
            .await?;
        Ok(Player {
            id,
            position: seconds(&props["time"]).ok_or(Error::Unavailable)?,
            total: seconds(&props["totaltime"]),
            speed: props["speed"]
                .as_f64()
                .filter(|v| v.is_finite())
                .ok_or(Error::Unavailable)?,
        })
    }

    async fn rpc(&self, method: &str, params: Value) -> Result<Value, Error> {
        let body = json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}).to_string();
        timeout(self.rpc_timeout, self.post(&body))
            .await
            .map_err(|_| Error::Unavailable)?
    }

    // Narrow fixture protocol: one bounded, connection-close HTTP response per call.
    async fn post(&self, body: &str) -> Result<Value, Error> {
        const LIMIT: u64 = 64 * 1024;
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port))
            .await
            .map_err(|_| Error::Unavailable)?;
        let request = format!("POST /jsonrpc HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Basic {}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", self.port, self.basic, body.len());
        stream
            .write_all(request.as_bytes())
            .await
            .map_err(|_| Error::Unavailable)?;
        let mut bytes = Vec::new();
        stream
            .take(LIMIT + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| Error::Unavailable)?;
        if bytes.len() as u64 > LIMIT {
            return Err(Error::Unavailable);
        }
        let (headers, body) = std::str::from_utf8(&bytes)
            .ok()
            .and_then(|s| s.split_once("\r\n\r\n"))
            .ok_or(Error::Unavailable)?;
        let mut lines = headers.lines();
        let status = lines.next().ok_or(Error::Unavailable)?;
        match status
            .split_whitespace()
            .take(2)
            .collect::<Vec<_>>()
            .as_slice()
        {
            ["HTTP/1.1" | "HTTP/1.0", "200"] => (),
            ["HTTP/1.1" | "HTTP/1.0", "401"] => return Err(Error::Rejected),
            _ => return Err(Error::Unavailable),
        }
        let mut length = None;
        for header in lines {
            let (name, value) = header.split_once(':').ok_or(Error::Unavailable)?;
            if name.eq_ignore_ascii_case("transfer-encoding") {
                return Err(Error::Unavailable);
            }
            if name.eq_ignore_ascii_case("content-length") {
                if length.is_some() {
                    return Err(Error::Unavailable);
                }
                length = Some(
                    value
                        .trim()
                        .parse::<usize>()
                        .map_err(|_| Error::Unavailable)?,
                );
            }
        }
        if length != Some(body.len()) {
            return Err(Error::Unavailable);
        }
        let mut reply: Value = serde_json::from_str(body).map_err(|_| Error::Unavailable)?;
        if reply["jsonrpc"] != "2.0" || reply["id"].as_i64() != Some(1) {
            return Err(Error::Unavailable);
        }
        match (reply.get("error"), reply.get("result")) {
            (None, Some(_)) => Ok(reply["result"].take()),
            (Some(e), None) if e["code"].is_i64() && e["message"].is_string() => {
                Err(Error::Rejected)
            }
            _ => Err(Error::Unavailable),
        }
    }
}
