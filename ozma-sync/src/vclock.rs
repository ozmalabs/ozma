//! Vector clocks for causal ordering and concurrent-edit conflict detection.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

/// Causal ordering relationship between two vector clocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OrderingRelation {
    /// Both clocks have identical counters for all peers.
    Equal,
    /// `self` causally precedes `other` (`self < other`).
    Before,
    /// `self` causally follows `other` (`self > other`).
    After,
    /// Neither clock dominates the other; a concurrent conflict occurred.
    Concurrent,
}

/// Per-peer logical clock mapping `peer_id -> counter`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct VectorClock(pub BTreeMap<String, u64>);

impl VectorClock {
    /// Creates an empty vector clock.
    pub fn new() -> Self {
        Self(BTreeMap::new())
    }

    /// Returns the counter for `peer_id` (0 if absent).
    pub fn get(&self, peer_id: &str) -> u64 {
        self.0.get(peer_id).copied().unwrap_or(0)
    }

    /// Increments the counter for `peer_id` and returns the new value.
    pub fn increment(&mut self, peer_id: &str) -> u64 {
        let entry = self.0.entry(peer_id.to_string()).or_insert(0);
        *entry += 1;
        *entry
    }

    /// Merges `other` into `self` by taking the component-wise maximum.
    pub fn merge(&mut self, other: &Self) {
        for (peer, &count) in &other.0 {
            let entry = self.0.entry(peer.clone()).or_insert(0);
            if count > *entry {
                *entry = count;
            }
        }
    }

    /// Compares `self` against `other` to determine causal ordering.
    pub fn compare(&self, other: &Self) -> OrderingRelation {
        let peers: BTreeSet<&str> = self
            .0
            .keys()
            .chain(other.0.keys())
            .map(String::as_str)
            .collect();

        let mut self_less = false;
        let mut self_greater = false;

        for peer in peers {
            let a = self.get(peer);
            let b = other.get(peer);
            if a < b {
                self_less = true;
            } else if a > b {
                self_greater = true;
            }
            if self_less && self_greater {
                return OrderingRelation::Concurrent;
            }
        }

        match (self_less, self_greater) {
            (false, false) => OrderingRelation::Equal,
            (true, false) => OrderingRelation::Before,
            (false, true) => OrderingRelation::After,
            (true, true) => OrderingRelation::Concurrent,
        }
    }
}
