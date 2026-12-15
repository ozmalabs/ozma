// SPDX-License-Identifier: AGPL-3.0-only
//! Scoped secret handles.
//!
//! A handle is a random 128-bit ID bound to (capability, generation,
//! secret, operations, expiry). Every use checks all five: another
//! capability, or a later generation of the same one, gets `not_found` as
//! for an unknown handle, so handle IDs do not leak across the capability
//! boundary. Handles end at their TTL (at most [`MAX_TTL`]), on
//! `secrets.close`, and when the capability's generation stops serving
//! ([`HandleTable::revoke_capability`], also applied lazily on use). A
//! capability holds at most [`MAX_PER_CAPABILITY`] live handles. Handles
//! hold no key bytes: the key is re-derived from the store on each use.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::error::rng;
use crate::fsio::hex;
use crate::signing::CoreKey;

pub const DEFAULT_TTL: Duration = Duration::from_secs(300);
pub const MAX_TTL: Duration = Duration::from_secs(3600);
pub const MAX_PER_CAPABILITY: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Op {
    Seal,
    Unseal,
    Sign,
    /// `secrets.mac` with a MAC key sealed under the lease.
    Mac,
}

impl Op {
    pub fn as_str(self) -> &'static str {
        match self {
            Op::Seal => "seal",
            Op::Unseal => "unseal",
            Op::Sign => "sign",
            Op::Mac => "mac",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "seal" => Some(Op::Seal),
            "unseal" => Some(Op::Unseal),
            "sign" => Some(Op::Sign),
            "mac" => Some(Op::Mac),
            _ => None,
        }
    }
}

/// What a handle opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A `secret` lease of the capability (`name` from its manifest), with
    /// the `secrets.derive` purpose (empty for `secrets.open`).
    Lease { lease: String, name: String, purpose: String },
    /// A core signing key.
    Key(CoreKey),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Handle {
    pub id: String,
    pub capability: String,
    pub generation: u64,
    pub target: Target,
    pub ops: Vec<Op>,
    pub expires: Instant,
    /// Wall-clock expiry, milliseconds since the epoch (for the caller).
    pub expires_at_ms: u64,
}

/// Why a handle could not be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandleError {
    /// Unknown, foreign, expired or revoked.
    NotFound,
    /// The handle exists for the caller but does not allow the operation.
    OpDenied,
    TooMany,
}

#[derive(Debug, Default)]
pub struct HandleTable {
    map: Mutex<HashMap<String, Handle>>,
}

impl HandleTable {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn open(&self, capability: &str, generation: u64, target: Target, mut ops: Vec<Op>, ttl: Duration) -> Result<Handle, HandleError> {
        let ttl = ttl.min(MAX_TTL);
        ops.sort();
        ops.dedup();
        let mut map = self.map.lock().unwrap();
        let now = Instant::now();
        map.retain(|_, h| h.expires > now);
        if map.values().filter(|h| h.capability == capability).count() >= MAX_PER_CAPABILITY {
            return Err(HandleError::TooMany);
        }
        let mut raw = [0u8; 16];
        rng(&mut raw).map_err(|_| HandleError::TooMany)?;
        let wall = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default() + ttl;
        let h = Handle {
            id: format!("sh-{}", hex(&raw)),
            capability: capability.to_string(),
            generation,
            target,
            ops,
            expires: now + ttl,
            expires_at_ms: wall.as_millis() as u64,
        };
        map.insert(h.id.clone(), h.clone());
        Ok(h)
    }

    /// The caller's handle `id`, if it allows `op`.
    pub fn use_handle(&self, capability: &str, generation: u64, id: &str, op: Op) -> Result<Handle, HandleError> {
        let mut map = self.map.lock().unwrap();
        let Some(h) = map.get(id) else {
            return Err(HandleError::NotFound);
        };
        if h.capability != capability || h.generation != generation {
            return Err(HandleError::NotFound);
        }
        if h.expires <= Instant::now() {
            map.remove(id);
            return Err(HandleError::NotFound);
        }
        if !h.ops.contains(&op) {
            return Err(HandleError::OpDenied);
        }
        Ok(h.clone())
    }

    /// Close one of the caller's handles. `false` if it was not the caller's.
    pub fn close(&self, capability: &str, generation: u64, id: &str) -> bool {
        let mut map = self.map.lock().unwrap();
        match map.get(id) {
            Some(h) if h.capability == capability && h.generation == generation => {
                map.remove(id);
                true
            }
            _ => false,
        }
    }

    /// Revoke a capability's handles: all of them, or those of generations
    /// other than `keep_generation`. Returns how many were revoked.
    pub fn revoke_capability(&self, capability: &str, keep_generation: Option<u64>) -> usize {
        let mut map = self.map.lock().unwrap();
        let before = map.len();
        map.retain(|_, h| h.capability != capability || Some(h.generation) == keep_generation);
        before - map.len()
    }

    pub fn len(&self) -> usize {
        self.map.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}
