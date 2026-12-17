// SPDX-License-Identifier: AGPL-3.0-only
//! Desks, Mark claims and Feeds: `controller/grid.py` (`GridService`,
//! `DeskInfo`, `MarkClaim`, `FeedSource`) with the same behaviour.
//!
//! Values from requests are stored as JSON values without type checks, as
//! the legacy dataclasses store them (legacy defect 2), and every lookup,
//! comparison and truth test follows Python's rules ([`crate::pyvalue`]).
//! Times are `CLOCK_MONOTONIC` seconds, the clock `time.monotonic()` reads
//! on Linux (legacy defect 6: they mean nothing after a reboot).
//!
//! Desks are shared objects (`Arc<Mutex<_>>`) because the health loop holds
//! a Desk across an `await` the way Python holds the object: a Desk removed
//! meanwhile is still updated, invisibly.

use std::cmp::Ordering;
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::{json, Map, Value};

use crate::ordered::{OrderedObject, StateDoc, J};
use crate::pyvalue::{hashable, key_text, py_cmp, py_eq, truthy, PyDict};
use crate::store::{Store, StoreError};

/// `time.monotonic()`.
pub fn monotonic() -> f64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: clock_gettime writes into the timespec we own.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as f64 + ts.tv_nsec as f64 / 1e9
}

fn now() -> Value {
    json!(monotonic())
}

/// An error a handler turns into a response.
#[derive(Debug)]
pub enum GridError {
    /// What an uncaught Python exception gives: 500 `Internal Server Error`.
    Internal(String),
    /// A state write was refused or failed (500 as well; logged).
    Store(StoreError),
}

impl From<StoreError> for GridError {
    fn from(e: StoreError) -> Self {
        Self::Store(e)
    }
}

pub type GridResult<T> = Result<T, GridError>;

fn type_error(what: &str) -> GridError {
    GridError::Internal(format!("TypeError: {what}"))
}

/// `DeskInfo`. Field order is `to_dict()`'s.
#[derive(Debug, Clone)]
pub struct Desk {
    pub id: Value,
    pub name: Value,
    pub host: Value,
    pub port: Value,
    pub marks: Value,
    pub failover_group: Value,
    pub priority: Value,
    pub online: Value,
    pub last_seen: Value,
}

/// The `DeskInfo` attributes `update_desk` may set (`hasattr`).
pub const DESK_FIELDS: [&str; 9] = [
    "id",
    "name",
    "host",
    "port",
    "marks",
    "failover_group",
    "priority",
    "last_seen",
    "online",
];

impl Desk {
    pub fn to_dict(&self) -> J {
        J::obj(vec![
            ("id", (&self.id).into()),
            ("name", (&self.name).into()),
            ("host", (&self.host).into()),
            ("port", (&self.port).into()),
            ("marks", (&self.marks).into()),
            ("failover_group", (&self.failover_group).into()),
            ("priority", (&self.priority).into()),
            ("online", (&self.online).into()),
            ("last_seen", (&self.last_seen).into()),
        ])
    }

    fn field(&mut self, name: &str) -> Option<&mut Value> {
        Some(match name {
            "id" => &mut self.id,
            "name" => &mut self.name,
            "host" => &mut self.host,
            "port" => &mut self.port,
            "marks" => &mut self.marks,
            "failover_group" => &mut self.failover_group,
            "priority" => &mut self.priority,
            "last_seen" => &mut self.last_seen,
            "online" => &mut self.online,
            _ => return None,
        })
    }

    /// `DeskInfo.from_dict`: `id`, `name`, `host`, `port` required.
    fn from_dict(d: &Value) -> GridResult<Self> {
        let get = |k: &str| d.get(k).cloned().ok_or_else(|| GridError::Internal(format!("KeyError: {k}")));
        let mut desk = Desk {
            id: get("id")?,
            name: get("name")?,
            host: get("host")?,
            port: get("port")?,
            marks: json!([]),
            failover_group: json!(""),
            priority: json!(0),
            online: json!(true),
            last_seen: now(),
        };
        for k in ["marks", "failover_group", "priority", "last_seen", "online"] {
            if let Some(v) = d.get(k) {
                *desk.field(k).expect("desk field") = v.clone();
            }
        }
        Ok(desk)
    }
}

pub type DeskRef = Arc<Mutex<Desk>>;

pub fn desk(d: &DeskRef) -> MutexGuard<'_, Desk> {
    d.lock().unwrap_or_else(|e| e.into_inner())
}

/// `MarkClaim`.
#[derive(Debug, Clone)]
pub struct Claim {
    pub mark_id: Value,
    pub desk_id: Value,
    pub claimed_at: Value,
    pub shared: Value,
}

impl Claim {
    pub fn to_dict(&self) -> J {
        J::obj(vec![
            ("mark_id", (&self.mark_id).into()),
            ("desk_id", (&self.desk_id).into()),
            ("claimed_at", (&self.claimed_at).into()),
            ("shared", (&self.shared).into()),
        ])
    }

    fn from_dict(d: &Value) -> GridResult<Self> {
        let get = |k: &str| d.get(k).cloned().ok_or_else(|| GridError::Internal(format!("KeyError: {k}")));
        Ok(Claim {
            mark_id: get("mark_id")?,
            desk_id: get("desk_id")?,
            claimed_at: d.get("claimed_at").cloned().unwrap_or_else(now),
            shared: d.get("shared").cloned().unwrap_or(json!(false)),
        })
    }
}

/// `FeedSource`.
#[derive(Debug, Clone)]
pub struct Feed {
    pub feed_id: Value,
    pub desk_id: Value,
    pub name: Value,
    pub hls_url: Value,
    pub rtsp_url: Value,
    pub audio: Value,
    pub subscribers: Value,
    pub online: Value,
}

impl Feed {
    pub fn to_dict(&self) -> J {
        J::obj(vec![
            ("feed_id", (&self.feed_id).into()),
            ("desk_id", (&self.desk_id).into()),
            ("name", (&self.name).into()),
            ("hls_url", (&self.hls_url).into()),
            ("rtsp_url", (&self.rtsp_url).into()),
            ("audio", (&self.audio).into()),
            ("subscribers", (&self.subscribers).into()),
            ("online", (&self.online).into()),
        ])
    }

    fn from_dict(d: &Value) -> GridResult<Self> {
        let get = |k: &str| d.get(k).cloned().ok_or_else(|| GridError::Internal(format!("KeyError: {k}")));
        let mut feed = Feed {
            feed_id: get("feed_id")?,
            desk_id: get("desk_id")?,
            name: get("name")?,
            hls_url: json!(""),
            rtsp_url: json!(""),
            audio: json!(false),
            subscribers: json!([]),
            online: json!(true),
        };
        for (k, slot) in [
            ("hls_url", &mut feed.hls_url),
            ("rtsp_url", &mut feed.rtsp_url),
            ("audio", &mut feed.audio),
            ("subscribers", &mut feed.subscribers),
            ("online", &mut feed.online),
        ] {
            if let Some(v) = d.get(k) {
                *slot = v.clone();
            }
        }
        Ok(feed)
    }

    fn subscribers_mut(&mut self) -> GridResult<&mut Vec<Value>> {
        match &mut self.subscribers {
            Value::Array(a) => Ok(a),
            _ => Err(type_error("subscribers is not a list")),
        }
    }
}

/// `GridService` state.
pub struct Grid {
    pub name: String,
    pub port: u16,
    pub desks: PyDict<DeskRef>,
    pub claims: PyDict<Claim>,
    pub feeds: PyDict<Feed>,
    store: Store,
}

fn require_hashable(v: &Value) -> GridResult<()> {
    if hashable(v) {
        Ok(())
    } else {
        Err(type_error("unhashable type"))
    }
}

impl Grid {
    /// `GridService.__init__`: load `grid_state.json` from the store. As
    /// `_load`, a broken file is logged and loading stops at the first bad
    /// entry, keeping what was read before it.
    pub fn open(name: String, port: u16, store: Store) -> Self {
        let mut grid = Grid {
            name,
            port,
            desks: PyDict::default(),
            claims: PyDict::default(),
            feeds: PyDict::default(),
            store,
        };
        if let Err(e) = grid.load() {
            tracing::error!(error = ?e, "Failed to load grid state");
        }
        grid
    }

    fn load(&mut self) -> GridResult<()> {
        let Some(bytes) = self.store.load().map_err(|e| GridError::Internal(e.to_string()))? else {
            return Ok(());
        };
        let data: StateDoc = serde_json::from_slice(&bytes).map_err(|e| GridError::Internal(e.to_string()))?;
        // `data.get(k, {}).items()`: a section that is not an object raises.
        let section = |s: Option<OrderedObject>, k: &str| -> GridResult<Vec<(String, Value)>> {
            match s {
                None => Ok(Vec::new()),
                Some(OrderedObject(Some(entries))) => Ok(entries),
                Some(OrderedObject(None)) => Err(GridError::Internal(format!("AttributeError: {k}.items"))),
            }
        };
        let desks = section(data.desks, "desks")?;
        for (k, d) in desks {
            let desk = Desk::from_dict(&d)?;
            self.desks.insert(Value::String(k), Arc::new(Mutex::new(desk)));
        }
        for (k, c) in section(data.claims, "claims")? {
            self.claims.insert(Value::String(k), Claim::from_dict(&c)?);
        }
        for (k, f) in section(data.feeds, "feeds")? {
            self.feeds.insert(Value::String(k), Feed::from_dict(&f)?);
        }
        tracing::debug!(desks = self.desks.len(), claims = self.claims.len(), feeds = self.feeds.len(), "Grid loaded");
        Ok(())
    }

    /// `_save`.
    pub fn save(&self) -> GridResult<()> {
        let desks = self.desks.iter().map(|(k, d)| (key_text(k), desk(d).to_dict())).collect();
        let claims = self.claims.iter().map(|(k, c)| (key_text(k), c.to_dict())).collect();
        let feeds = self.feeds.iter().map(|(k, f)| (key_text(k), f.to_dict())).collect();
        Ok(self.store.save(J::O(desks), J::O(claims), J::O(feeds))?)
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    // Desks.

    /// `register_desk`: replaces a Desk with the same ID.
    pub fn register_desk(&mut self, d: Desk) -> GridResult<()> {
        require_hashable(&d.id)?;
        let key = d.id.clone();
        tracing::info!(name = %d.name, host = %d.host, port = %d.port, group = %d.failover_group, priority = %d.priority, "Desk registered");
        self.desks.insert(key, Arc::new(Mutex::new(d)));
        self.save()
    }

    /// `update_desk(desk_id, **body)`; `Ok(None)` when the Desk is unknown.
    pub fn update_desk(&mut self, desk_id: &Value, body: &Map<String, Value>) -> GridResult<Option<J>> {
        let Some(d) = self.desks.get(desk_id).cloned() else {
            return Ok(None);
        };
        for k in body.keys() {
            // Attributes other than the fields: methods and dunders. Setting
            // them breaks the object in Python (TypeError now or on the next
            // to_dict); here the request fails without changing anything.
            if !DESK_FIELDS.contains(&k.as_str()) && (k == "to_dict" || k == "from_dict" || (k.len() > 4 && k.starts_with("__") && k.ends_with("__"))) {
                return Err(type_error(&format!("cannot set DeskInfo.{k}")));
            }
        }
        {
            let mut g = desk(&d);
            for (k, v) in body {
                if let Some(slot) = g.field(k) {
                    *slot = v.clone();
                }
            }
        }
        self.save()?;
        let out = desk(&d).to_dict();
        Ok(Some(out))
    }

    /// `unregister_desk`: drop the Desk, release its claims, mark its Feeds offline.
    pub fn unregister_desk(&mut self, desk_id: &Value) -> GridResult<()> {
        self.desks.remove(desk_id);
        self.claims.retain(|_, c| !py_eq(&c.desk_id, desk_id));
        for (_, f) in self.feeds.iter_mut() {
            if py_eq(&f.desk_id, desk_id) {
                f.online = json!(false);
            }
        }
        self.save()
    }

    pub fn list_desks(&self) -> Vec<J> {
        self.desks.values().map(|d| desk(d).to_dict()).collect()
    }

    pub fn get_desk(&self, desk_id: &Value) -> Option<J> {
        self.desks.get(desk_id).map(|d| desk(d).to_dict())
    }

    // Claims.

    /// `claim_mark`: an existing claim of another Desk is transferred.
    pub fn claim_mark(&mut self, mark_id: &Value, desk_id: &Value, shared: &Value) -> GridResult<bool> {
        require_hashable(mark_id)?;
        if let Some(existing) = self.claims.get(mark_id) {
            if py_eq(&existing.desk_id, desk_id) {
                return Ok(true);
            }
            tracing::info!(mark = %mark_id, from = %existing.desk_id, to = %desk_id, "claim transferred");
        }
        self.claims.insert(
            mark_id.clone(),
            Claim {
                mark_id: mark_id.clone(),
                desk_id: desk_id.clone(),
                claimed_at: now(),
                shared: shared.clone(),
            },
        );
        self.save()?;
        Ok(true)
    }

    /// `release_mark`: true when `desk_id` held the claim.
    pub fn release_mark(&mut self, mark_id: &Value, desk_id: &Value) -> GridResult<bool> {
        if self.claims.get(mark_id).is_some_and(|c| py_eq(&c.desk_id, desk_id)) {
            self.claims.remove(mark_id);
            self.save()?;
            return Ok(true);
        }
        Ok(false)
    }

    pub fn list_claims(&self) -> Vec<J> {
        self.claims.values().map(Claim::to_dict).collect()
    }

    // Failover.

    /// `failover_candidates`: online Desks of the same non-empty group,
    /// highest priority first (stable), excluding the Desk itself.
    pub fn failover_candidates(&self, desk_id: &Value) -> GridResult<Vec<DeskRef>> {
        let Some(me) = self.desks.get(desk_id) else {
            return Ok(Vec::new());
        };
        let group = desk(me).failover_group.clone();
        if !truthy(&group) {
            return Ok(Vec::new());
        }
        let mut out: Vec<(DeskRef, Value)> = self
            .desks
            .values()
            .filter(|d| {
                let g = desk(d);
                !py_eq(&g.id, desk_id) && truthy(&g.online) && py_eq(&g.failover_group, &group)
            })
            .map(|d| (d.clone(), desk(d).priority.clone()))
            .collect();
        // sorted(key=priority, reverse=True): stable; TypeError when two
        // priorities cannot be compared.
        if out.len() > 1 {
            for (i, (_, a)) in out.iter().enumerate() {
                for (_, b) in &out[i + 1..] {
                    if py_cmp(a, b).is_none() {
                        return Err(type_error("'<' not supported between priorities"));
                    }
                }
            }
            out.sort_by(|(_, a), (_, b)| py_cmp(b, a).unwrap_or(Ordering::Equal));
        }
        Ok(out.into_iter().map(|(d, _)| d).collect())
    }

    /// `_do_failover`: move the failed Desk's claims to the best candidate,
    /// or drop them. As in Python, dropped claims are saved only when some
    /// claim was transferred.
    pub fn do_failover(&mut self, failed: &Value) -> GridResult<Vec<Value>> {
        let candidates = self.failover_candidates(failed)?;
        let best = candidates.first().map(|d| desk(d).id.clone());
        let mut transferred = Vec::new();
        let held: Vec<Value> = self
            .claims
            .iter()
            .filter(|(_, c)| py_eq(&c.desk_id, failed))
            .map(|(k, _)| k.clone())
            .collect();
        for mark in held {
            match &best {
                Some(to) => {
                    self.claims.insert(
                        mark.clone(),
                        Claim {
                            mark_id: mark.clone(),
                            desk_id: to.clone(),
                            claimed_at: now(),
                            shared: json!(false),
                        },
                    );
                    tracing::info!(mark = %mark, desk = %to, "Failover: Mark transferred");
                    transferred.push(mark);
                }
                None => {
                    self.claims.remove(&mark);
                    tracing::info!(mark = %mark, "Failover: Mark released (no candidates)");
                }
            }
        }
        if !transferred.is_empty() || self.claims.values().any(|c| py_eq(&c.desk_id, failed)) {
            self.save()?;
        }
        Ok(transferred)
    }

    // Feeds.

    pub fn register_feed(&mut self, f: Feed) -> GridResult<()> {
        require_hashable(&f.feed_id)?;
        tracing::info!(feed = %f.feed_id, desk = %f.desk_id, "Feed registered");
        self.feeds.insert(f.feed_id.clone(), f);
        self.save()
    }

    pub fn unregister_feed(&mut self, feed_id: &Value) -> GridResult<bool> {
        if self.feeds.remove(feed_id).is_none() {
            return Ok(false);
        }
        self.save()?;
        Ok(true)
    }

    pub fn list_feeds(&self) -> Vec<J> {
        self.feeds.values().map(Feed::to_dict).collect()
    }

    pub fn get_feed(&self, feed_id: &Value) -> Option<J> {
        self.feeds.get(feed_id).map(Feed::to_dict)
    }

    pub fn subscribe_feed(&mut self, feed_id: &Value, desk_id: &Value) -> GridResult<bool> {
        let Some(feed) = self.feeds.get_mut(feed_id) else {
            return Ok(false);
        };
        let subs = feed.subscribers_mut()?;
        if !subs.iter().any(|s| py_eq(s, desk_id)) {
            subs.push(desk_id.clone());
            self.save()?;
        }
        Ok(true)
    }

    pub fn unsubscribe_feed(&mut self, feed_id: &Value, desk_id: &Value) -> GridResult<bool> {
        let Some(feed) = self.feeds.get_mut(feed_id) else {
            return Ok(false);
        };
        let subs = feed.subscribers_mut()?;
        if let Some(i) = subs.iter().position(|s| py_eq(s, desk_id)) {
            subs.remove(i);
            self.save()?;
        }
        Ok(true)
    }

    /// Mark the Feeds of a Desk online or offline (health loop).
    pub fn set_feeds_online(&mut self, desk_id: &Value, online: bool) {
        for (_, f) in self.feeds.iter_mut() {
            if py_eq(&f.desk_id, desk_id) {
                f.online = json!(online);
            }
        }
    }

    pub fn show_state(&self) -> J {
        J::obj(vec![
            ("grid_name", json!(self.name).into()),
            ("desks", J::A(self.list_desks())),
            ("claims", J::A(self.list_claims())),
            ("feeds", J::A(self.list_feeds())),
        ])
    }
}

/// A new Desk as `grid_register_desk` builds it from a request body.
pub fn desk_from_request(body: &Map<String, Value>) -> GridResult<Desk> {
    let req = |k: &str| body.get(k).cloned().ok_or_else(|| GridError::Internal(format!("KeyError: '{k}'")));
    let id = req("id")?;
    let name = body.get("name").cloned().unwrap_or_else(|| id.clone());
    let host = req("host")?;
    Ok(Desk {
        id,
        name,
        host,
        port: body.get("port").cloned().unwrap_or(json!(7380)),
        marks: body.get("marks").cloned().unwrap_or(json!([])),
        failover_group: body.get("failover_group").cloned().unwrap_or(json!("")),
        priority: body.get("priority").cloned().unwrap_or(json!(0)),
        last_seen: now(),
        online: json!(true),
    })
}

/// A new Feed as `grid_register_feed` builds it.
pub fn feed_from_request(body: &Map<String, Value>) -> GridResult<Feed> {
    let req = |k: &str| body.get(k).cloned().ok_or_else(|| GridError::Internal(format!("KeyError: '{k}'")));
    let feed_id = req("feed_id")?;
    let desk_id = req("desk_id")?;
    Ok(Feed {
        name: body.get("name").cloned().unwrap_or_else(|| feed_id.clone()),
        feed_id,
        desk_id,
        hls_url: body.get("hls_url").cloned().unwrap_or(json!("")),
        rtsp_url: body.get("rtsp_url").cloned().unwrap_or(json!("")),
        audio: body.get("audio").cloned().unwrap_or(json!(false)),
        subscribers: json!([]),
        online: json!(true),
    })
}
