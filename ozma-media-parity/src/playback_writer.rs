// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Offline parity writer. Only marked synthetic backups are eligible.

mod registry;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use hmac::digest::CtOutput;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::Read;

#[derive(Deserialize)]
pub struct Acquisition {
    pub principal_scope: String,
    pub principal_user_id: String,
    pub owner_id: String,
    pub encoder_id: String,
    pub destination_id: String,
    pub offer_id: String,
    pub grant_id: Option<String>,
}

#[derive(Clone)]
pub struct Writer {
    ttl: f64,
    capacity: i64,
    binding: Option<Binding>,
    epoch: Option<String>,
}

#[derive(Clone)]
struct Binding {
    scope: String,
    offer: String,
    grant: String,
    encoded: String,
}

#[cfg(all(test, target_os = "linux"))]
pub(crate) struct StoredLease {
    id: String,
    generation: i64,
    scope: String,
    viewer: String,
    pub offer: String,
    pub grant: String,
    encoded: String,
}

#[cfg(all(test, target_os = "linux"))]
impl Writer {
    /// Validate the marked registry and boot epoch. The speculative expiry
    /// sweep is rolled back; the actual operation owns its own transaction.
    pub(crate) fn lookup(
        &self,
        db: &mut Connection,
        scope: &str,
        viewer: &str,
        key: &str,
        owner: bool,
        now: f64,
    ) -> rusqlite::Result<Option<StoredLease>> {
        let tx = self.begin(db, now, None)?;
        tx.query_row(
            "SELECT session_id,generation,offer_id,grant_id,offer_binding
             FROM playback_owner_sessions WHERE principal_scope=?1 AND principal_user_id=?2
             AND ((?3 AND owner_id=?4 AND active=1) OR (NOT ?3 AND session_id=?4))",
            params![scope, viewer, owner, key],
            |r| {
                Ok(StoredLease {
                    id: r.get(0)?,
                    generation: r.get(1)?,
                    scope: scope.into(),
                    viewer: viewer.into(),
                    offer: r.get(2)?,
                    grant: r.get(3)?,
                    encoded: r.get(4)?,
                })
            },
        )
        .optional()
    }

    /// Registry validation already checked the tuple tags, unique keys and
    /// string values. Missing or unknown fields cannot prove a stale offer.
    pub(crate) fn matches_stored(&mut self, lease: &StoredLease) -> rusqlite::Result<bool> {
        use rusqlite::Error::InvalidQuery;
        let b = self.binding.as_mut().ok_or(InvalidQuery)?;
        let fields = |text: &str| -> rusqlite::Result<std::collections::BTreeMap<String, String>> {
            let value = crate::wire::strict_parse(text).map_err(|_| InvalidQuery)?;
            value["binding"][1]
                .as_array()
                .ok_or(InvalidQuery)?
                .iter()
                .map(|p| {
                    Ok((
                        p[1][0][1].as_str().ok_or(InvalidQuery)?.into(),
                        p[1][1][1].as_str().ok_or(InvalidQuery)?.into(),
                    ))
                })
                .collect()
        };
        let stored = fields(&lease.encoded)?;
        let live = fields(&b.encoded)?;
        if !stored.keys().eq(live.keys()) {
            return Err(InvalidQuery);
        }
        if stored != live {
            return Ok(false);
        }
        // Preserve the exact stored serialization for the final SQL predicate.
        b.encoded.clone_from(&lease.encoded);
        Ok(true)
    }

    pub(crate) fn invalidate(
        &self,
        db: &mut Connection,
        lease: &StoredLease,
        event: Option<&Event>,
        now: f64,
    ) -> rusqlite::Result<bool> {
        let tx = self.begin(db, now, None)?;
        let token = event.map(|e| Sha256::digest(e.lease_token.as_bytes()).to_vec());
        let changed = tx.execute(
            "UPDATE playback_owner_sessions SET active=0,invalidated=1
            WHERE session_id=?1 AND principal_scope=?2 AND principal_user_id=?3 AND generation=?4
            AND generation=?5 AND (?6 IS NULL OR token_digest=?6) AND offer_id=?7 AND grant_id IS ?8 AND offer_binding=?9",
            params![lease.id, lease.scope, lease.viewer, lease.generation,
                event.map_or(lease.generation, |e| e.generation), token,
                lease.offer, lease.grant, lease.encoded],
        )?;
        tx.commit()?;
        Ok(changed == 1)
    }
}

#[derive(Deserialize)]
pub struct Event {
    pub session_id: String,
    pub principal_scope: String,
    pub principal_user_id: String,
    pub lease_token: String,
    pub generation: i64,
    #[serde(default)] // Invalidation carries neither sequence nor position.
    pub sequence: i64,
    #[serde(default)]
    pub position_ms: i64,
    pub event: String,
}

fn rejection(status: u16, message: &str) -> Value {
    json!({"status": status, "message": message})
}

impl Writer {
    fn begin<'a>(
        &self,
        db: &'a mut Connection,
        now: f64,
        pinned_session: Option<&str>,
    ) -> rusqlite::Result<Transaction<'a>> {
        // Dropping the transaction on rejection rolls back the sweep as well.
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let epoch = registry::validate(&tx, pinned_session)?;
        if self
            .epoch
            .as_ref()
            .is_some_and(|expected| expected != &epoch)
            || !now.is_finite()
        {
            return Err(rusqlite::Error::InvalidQuery);
        }
        tx.execute(
            "UPDATE playback_owner_sessions SET expired=1, active=0
         WHERE expired=0 AND (expires_at <= ? OR boot_epoch !=
             (SELECT boot_epoch FROM playback_owner_meta WHERE singleton=1))",
            [now],
        )?;
        Ok(tx)
    }

    /// Simulate registry initialization on a supplied synthetic boot. Commit
    /// independently of the first request, even when that request is rejected.
    pub fn reopen(&mut self, db: &mut Connection, epoch: &str) -> rusqlite::Result<()> {
        registry::reopen(db, epoch)?;
        self.epoch = Some(epoch.into());
        Ok(())
    }

    pub fn new(ttl: f64, capacity: i64) -> Option<Self> {
        (ttl > 0.0 && ttl <= 60.0 && capacity > 0).then_some(Self {
            ttl,
            capacity,
            binding: None,
            epoch: None,
        })
    }

    /// Pin the eight controller fields from a freshly authorized index snapshot.
    pub fn bind(mut self, offer: &crate::shadow::ShadowDeliveryOffer, grant: &str) -> Self {
        let pairs = [
            ("offer_id", &offer.offer_id),
            ("work_id", &offer.work_id),
            ("edition_id", &offer.edition_id),
            ("rendition_id", &offer.rendition_id),
            ("provider", &offer.provider),
            ("provider_item_id", &offer.provider_item_id),
            ("principal_scope", &offer.principal_scope),
            ("source_revision", &offer.source_revision),
        ]
        .map(|(key, value)| json!(["tuple", [["str", key], ["str", value]]]));
        self.binding = Some(Binding {
            scope: offer.principal_scope.clone(),
            offer: offer.offer_id.clone(),
            grant: grant.into(),
            encoded: json!({"binding":["tuple",pairs],"version":1}).to_string(),
        });
        self
    }

    /// Acquire one synthetic owner. Unbound registry traces use only the offer ID.
    /// The success object contains the one-time lease token; never log it.
    pub fn acquire(
        &self,
        db: &mut Connection,
        a: &Acquisition,
        now: f64,
    ) -> rusqlite::Result<Value> {
        for (field, value) in [
            ("principal_scope", &a.principal_scope),
            ("principal_user_id", &a.principal_user_id),
            ("owner_id", &a.owner_id),
            ("encoder_id", &a.encoder_id),
            ("destination_id", &a.destination_id),
            ("offer_id", &a.offer_id),
        ] {
            if value.is_empty()
                || value.len() > 256
                || !value.is_ascii()
                || value.chars().any(char::is_control)
            {
                return Ok(rejection(422, &format!("{field} is invalid")));
            }
        }
        if a.grant_id
            .as_ref()
            .is_some_and(|s| s.is_empty() || s.chars().count() > 256)
        {
            return Ok(rejection(422, "grant identity is invalid"));
        }
        let tx = self.begin(db, now, None)?;
        let owner = params![a.principal_scope, a.principal_user_id, a.owner_id];
        let busy: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM playback_owner_sessions
            WHERE principal_scope=? AND principal_user_id=? AND owner_id=? AND active=1)",
            owner,
            |r| r.get(0),
        )?;
        if busy {
            return Ok(rejection(
                409,
                "Playback owner already has an active writer",
            ));
        }
        let count: i64 = tx.query_row("SELECT COUNT(*) FROM playback_owner_sessions", [], |r| {
            r.get(0)
        })?;
        if count >= self.capacity {
            let needed = count - self.capacity + 1;
            let removed = tx.execute(
                "DELETE FROM playback_owner_sessions WHERE session_id IN
                (SELECT session_id FROM playback_owner_sessions WHERE active=0
                 ORDER BY updated_at,created_at,session_id LIMIT ?)",
                [needed],
            )?;
            if removed as i64 != needed {
                return Ok(rejection(503, "Playback session capacity is exhausted"));
            }
        }
        tx.execute(
            "UPDATE playback_owner_sessions SET active=0, invalidated=1
                    WHERE principal_scope=? AND principal_user_id=? AND owner_id=?",
            owner,
        )?;
        let prior: i64 = tx.query_row(
            "SELECT generation FROM playback_owner_meta WHERE singleton=1",
            [],
            |r| r.get(0),
        )?;
        let Some(generation) = prior.checked_add(1) else {
            return Ok(rejection(503, "Playback generation is exhausted"));
        };
        let mut bytes = [0u8; 56];
        std::fs::File::open("/dev/urandom")
            .and_then(|mut rng| rng.read_exact(&mut bytes))
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let session_id = URL_SAFE_NO_PAD.encode(&bytes[..24]);
        let lease_token = URL_SAFE_NO_PAD.encode(&bytes[24..]);
        let digest = Sha256::digest(lease_token.as_bytes());
        let binding = match &self.binding {
            Some(b) if b.scope == a.principal_scope && b.offer == a.offer_id && a.grant_id.as_ref() == Some(&b.grant) => b.encoded.clone(),
            Some(_) => return Ok(rejection(409, "Playback offer binding changed")),
            None => json!({"binding":["tuple",[["tuple",[["str","offer_id"],["str",a.offer_id]]]]],"version":1}).to_string(),
        };
        tx.execute("INSERT INTO playback_owner_sessions
            (session_id,generation,token_digest,principal_scope,principal_user_id,owner_id,encoder_id,
             destination_id,offer_id,grant_id,offer_binding,state,last_sequence,position_ms,active,
             expired,invalidated,boot_epoch,created_at,updated_at,expires_at)
            SELECT ?,?,?,?,?,?,?,?,?,?,?,'opening',NULL,0,1,0,0,boot_epoch,?,?,?
            FROM playback_owner_meta WHERE singleton=1",
            params![session_id,generation,&digest[..],a.principal_scope,a.principal_user_id,a.owner_id,
                a.encoder_id,a.destination_id,a.offer_id,a.grant_id,binding,now,now,now+self.ttl])?;
        if tx.execute(
            "UPDATE playback_owner_meta SET generation=? WHERE singleton=1 AND generation=?",
            params![generation, prior],
        )? != 1
        {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
        tx.commit()?;
        Ok(json!({"session_id":session_id,"lease_token":lease_token,"generation":generation}))
    }

    /// Read only a bound session. Never select the token digest for the response.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn observe(
        &self,
        db: &mut Connection,
        viewer: &str,
        id: &str,
        now: f64,
    ) -> rusqlite::Result<Value> {
        let b = self.binding.as_ref().ok_or(rusqlite::Error::InvalidQuery)?;
        let tx = self.begin(db, now, Some(id))?;
        let state = tx.query_row(
            "SELECT json_object('session_id',session_id,'offer_id',offer_id,'owner_id',owner_id,
             'encoder_id',encoder_id,'destination_id',destination_id,'generation',generation,
             'sequence',coalesce(last_sequence,0),'position_ms',position_ms,'state',state,
             'active',json(iif(active,'true','false')),'expired',json(iif(expired,'true','false'))),expired,invalidated
             FROM playback_owner_sessions WHERE session_id=? AND principal_user_id=?
             AND principal_scope=? AND offer_id=? AND grant_id=? AND offer_binding=?",
            params![id, viewer, b.scope, b.offer, b.grant, b.encoded], |row| Ok((row.get::<_,String>(0)?,row.get::<_,bool>(1)?,row.get::<_,bool>(2)?))).optional()?;
        let Some((state, expired, invalidated)) = state else {
            return Ok(rejection(404, "Playback session is unavailable"));
        };
        if expired {
            return Ok(rejection(409, "Playback session has expired"));
        }
        if invalidated {
            return Ok(rejection(409, "Playback session is no longer active"));
        }
        let state = serde_json::from_str(&state).map_err(|_| rusqlite::Error::InvalidQuery)?;
        tx.commit()?;
        Ok(state)
    }

    pub fn record(&self, db: &mut Connection, e: &Event, now: f64) -> rusqlite::Result<Value> {
        if e.event != "invalidate"
            && (e.sequence < 1 || !(0..(1_i64 << 53)).contains(&e.position_ms))
        {
            return Ok(rejection(422, "Invalid playback event"));
        }
        let pinned =
            (self.binding.is_some() && e.event != "invalidate").then_some(e.session_id.as_str());
        let tx = self.begin(db, now, pinned)?;
        let token_hash = Sha256::digest(e.lease_token.as_bytes());
        if e.event == "invalidate" {
            // The fully fenced invalidate_session form returns false on mismatch,
            // committing the expiry sweep in either case.
            let changed = tx.execute(
                "UPDATE playback_owner_sessions SET active=0, invalidated=1
             WHERE session_id=? AND principal_scope=? AND principal_user_id=?
               AND generation=? AND token_digest=?",
                params![
                    e.session_id,
                    e.principal_scope,
                    e.principal_user_id,
                    e.generation,
                    &token_hash[..]
                ],
            )?;
            tx.commit()?;
            return Ok(json!(changed == 1));
        }
        let lease = tx
            .query_row(
                "SELECT token_digest, generation, expired, active, last_sequence, state,
                    position_ms, expires_at
         FROM playback_owner_sessions
         WHERE session_id=? AND principal_scope=? AND principal_user_id=?",
                params![e.session_id, e.principal_scope, e.principal_user_id],
                |row| {
                    Ok((
                        row.get::<_, Vec<u8>>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, bool>(2)?,
                        row.get::<_, bool>(3)?,
                        row.get::<_, Option<i64>>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, i64>(6)?,
                        row.get::<_, f64>(7)?,
                    ))
                },
            )
            .optional()?;
        let Some((digest, generation, expired, active, previous, state, position, deadline)) =
            lease
        else {
            return Ok(rejection(404, "Playback session is unavailable"));
        };
        let supplied = CtOutput::<Sha256>::new(token_hash);
        let stored: [u8; 32] = digest
            .as_slice()
            .try_into()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        if supplied != CtOutput::<Sha256>::new(stored.into()) {
            return Ok(rejection(403, "Playback lease is invalid"));
        }
        if e.generation != generation {
            return Ok(rejection(409, "Playback session generation is stale"));
        }
        if expired {
            return Ok(rejection(409, "Playback lease has expired"));
        }
        if !active {
            return Ok(rejection(409, "Playback session is no longer active"));
        }
        if let Some(b) = &self.binding {
            let matches: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM playback_owner_sessions WHERE session_id=? AND principal_scope=? AND offer_id=? AND grant_id=? AND offer_binding=?)",
                params![e.session_id, b.scope, b.offer, b.grant, b.encoded], |row| row.get(0))?;
            if !matches {
                return Ok(rejection(409, "Playback offer binding changed"));
            }
        }
        if previous.is_some_and(|seq| e.sequence <= seq) {
            return Ok(rejection(409, "Playback event sequence is stale"));
        }
        let (next, position, deadline, active) = match e.event.as_str() {
            "heartbeat" => (state.as_str(), position, now + self.ttl, true),
            "seeked" => (state.as_str(), e.position_ms, deadline, true),
            "playing" | "paused" => (e.event.as_str(), e.position_ms, deadline, true),
            "closed" | "failed" | "ended" | "lost" => {
                (e.event.as_str(), e.position_ms, deadline, false)
            }
            _ => return Ok(rejection(422, "event is invalid")),
        };
        let changed = tx.execute(
            "UPDATE playback_owner_sessions
         SET state=?, last_sequence=?, position_ms=?, updated_at=?, active=?, expires_at=?
         WHERE session_id=? AND principal_scope=? AND principal_user_id=?
           AND generation=? AND token_digest=? AND last_sequence IS ?
           AND active=1 AND expired=0 AND invalidated=0",
            params![
                next,
                e.sequence,
                position,
                now,
                active,
                deadline,
                e.session_id,
                e.principal_scope,
                e.principal_user_id,
                generation,
                digest,
                previous
            ],
        )?;
        if changed != 1 {
            return Ok(rejection(409, "Playback session is no longer active"));
        }
        let observed = tx.query_row(
            "SELECT offer_id, owner_id, encoder_id, destination_id FROM playback_owner_sessions
         WHERE session_id=?",
            [&e.session_id],
            |row| {
                Ok(json!({
                    "session_id": e.session_id, "offer_id": row.get::<_, String>(0)?,
                    "owner_id": row.get::<_, String>(1)?, "encoder_id": row.get::<_, String>(2)?,
                    "destination_id": row.get::<_, String>(3)?, "generation": generation,
                    "sequence": e.sequence, "position_ms": position, "state": next,
                    "active": active, "expired": false,
                }))
            },
        )?;
        tx.commit()?;
        Ok(observed)
    }
}
