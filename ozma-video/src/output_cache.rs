// SPDX-License-Identifier: AGPL-3.0-only
//! Exact, deterministic worker outputs. The trusted worker derives the domain
//! from authenticated policy (including source/policy epoch), hashes the actual
//! complete input and supplies canonical operation and format descriptors.
//! Include implementation version, parameters, dependencies and any state that
//! affects output. Bypass caching when these cannot be identified exactly.
//!
//! The authority callback must check the authenticated viewer's current rights
//! to this specific input and transformation. Serialize dispatch and handoff
//! with withdrawal; queued work should hold tickets, never preauthorized bytes.

use std::{collections::VecDeque, sync::Arc, time::Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidLimits,
    InvalidKey,
    Unauthorized,
    Compute,
    Empty,
    TooLarge,
    Stale,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Key {
    domain: [u8; 32],
    input_digest: [u8; 32],
    operation: Box<str>,
    format: Box<str>,
}

impl Key {
    /// Zero identifiers are reserved for missing values. Descriptors are
    /// compared byte-for-byte without shortening or case normalization.
    pub fn new(
        domain: [u8; 32],
        input_digest: [u8; 32],
        operation: &str,
        format: &str,
    ) -> Result<Self, Error> {
        if domain == [0; 32]
            || input_digest == [0; 32]
            || [operation, format]
                .iter()
                .any(|s| s.is_empty() || s.len() > 256 || !s.bytes().all(|b| b.is_ascii_graphic()))
        {
            return Err(Error::InvalidKey);
        }
        Ok(Self {
            domain,
            input_digest,
            operation: operation.into(),
            format: format.into(),
        })
    }

    pub fn domain(&self) -> [u8; 32] {
        self.domain
    }

    pub fn input_digest(&self) -> [u8; 32] {
        self.input_digest
    }

    pub fn operation(&self) -> &str {
        &self.operation
    }

    pub fn format(&self) -> &str {
        &self.format
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grant {
    pub domain: [u8; 32],
    /// Never reuse for a replacement grant or a reconnected viewer.
    pub generation: u64,
    pub expires_at: Instant,
}

impl Grant {
    fn check(current: Option<Self>, key: &Key) -> Result<Self, Error> {
        current
            .filter(|g| g.domain == key.domain && Instant::now() < g.expires_at)
            .ok_or(Error::Unauthorized)
    }
}

struct Entry {
    identity: Arc<()>,
    key: Key,
    output: Arc<[u8]>,
}

/// Viewer-specific; holding a ticket neither pins payloads nor grants access.
#[derive(Debug)]
pub struct Ticket {
    viewer: u64,
    grant: Grant,
    identity: Arc<()>,
    hit: bool,
}

impl Ticket {
    pub fn hit(&self) -> bool {
        self.hit
    }
}

/// Least recently accessed entries are evicted first. The byte limit covers
/// resident payloads; the entry limit bounds metadata. Dispatched references
/// belong to consumers and must be accounted for by their own queue budgets.
pub struct OutputCache {
    entries: VecDeque<Entry>,
    max_entries: usize,
    max_bytes: usize,
    bytes: usize,
}

impl OutputCache {
    pub fn new(max_entries: usize, max_bytes: usize) -> Result<Self, Error> {
        if max_entries == 0 || max_bytes == 0 {
            return Err(Error::InvalidLimits);
        }
        Ok(Self {
            entries: VecDeque::new(),
            max_entries,
            max_bytes,
            bytes: 0,
        })
    }

    pub fn resident_bytes(&self) -> usize {
        self.bytes
    }

    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }

    /// Purge an entire retired policy epoch. For individual withdrawals,
    /// update the authority callback; other viewers may still use the output.
    pub fn invalidate_domain(&mut self, domain: [u8; 32]) {
        self.entries.retain(|entry| {
            if entry.key.domain == domain {
                self.bytes -= entry.output.len();
                false
            } else {
                true
            }
        });
    }

    pub fn get_or_compute(
        &mut self,
        viewer: u64,
        key: &Key,
        mut authorize: impl FnMut(u64, &Key) -> Option<Grant>,
        compute: impl FnOnce() -> Result<Vec<u8>, Error>,
    ) -> Result<Ticket, Error> {
        let grant = Grant::check(authorize(viewer, key), key)?;
        let position = self.entries.iter().position(|e| e.key == *key);
        let entry = if let Some(index) = position {
            self.entries.remove(index).unwrap()
        } else {
            let output = compute()?;
            if Grant::check(authorize(viewer, key), key)? != grant {
                return Err(Error::Unauthorized);
            }
            if output.is_empty() {
                return Err(Error::Empty);
            }
            if output.len() > self.max_bytes {
                return Err(Error::TooLarge);
            }
            while self.entries.len() >= self.max_entries
                || self.bytes > self.max_bytes - output.len()
            {
                self.bytes -= self.entries.pop_front().unwrap().output.len();
            }
            self.bytes += output.len();
            Entry {
                identity: Arc::new(()),
                key: key.clone(),
                output: output.into(),
            }
        };
        let ticket = Ticket {
            viewer,
            grant,
            identity: entry.identity.clone(),
            hit: position.is_some(),
        };
        self.entries.push_back(entry);
        Ok(ticket)
    }

    /// Revalidate on every handoff. Eviction and reinsertion of an identical
    /// key cannot resurrect old tickets, even across cache instances.
    pub fn dispatch(
        &self,
        viewer: u64,
        ticket: &Ticket,
        mut authorize: impl FnMut(u64, &Key) -> Option<Grant>,
    ) -> Result<Arc<[u8]>, Error> {
        if ticket.viewer != viewer {
            return Err(Error::Unauthorized);
        }
        let entry = self
            .entries
            .iter()
            .find(|e| Arc::ptr_eq(&e.identity, &ticket.identity))
            .ok_or(Error::Stale)?;
        if Grant::check(authorize(viewer, &entry.key), &entry.key)? != ticket.grant {
            return Err(Error::Unauthorized);
        }
        Ok(entry.output.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn key(input: u8) -> Key {
        Key::new([1; 32], [input; 32], "scale:2", "i420").unwrap()
    }

    fn grant() -> Grant {
        Grant {
            domain: [1; 32],
            generation: 1,
            expires_at: Instant::now() + Duration::from_secs(60),
        }
    }

    #[test]
    fn one_compute_independent_consumers_and_withdrawal() {
        let mut cache = OutputCache::new(2, 8).unwrap();
        let a = grant();
        let b = Grant { generation: 2, ..a };
        let auth = |viewer, _: &Key| match viewer {
            1 => Some(a),
            2 => Some(b),
            _ => None,
        };
        let first = cache
            .get_or_compute(1, &key(1), auth, || Ok(vec![3; 8]))
            .unwrap();
        let second = cache
            .get_or_compute(2, &key(1), auth, || unreachable!())
            .unwrap();
        assert!(!first.hit() && second.hit());
        let output = cache.dispatch(1, &first, auth).unwrap();
        assert_eq!(cache.dispatch(2, &first, auth), Err(Error::Unauthorized));
        assert_eq!(
            cache.dispatch(1, &first, |_, _| None),
            Err(Error::Unauthorized)
        );
        assert_eq!(
            cache.dispatch(1, &first, |_, _| Some(b)),
            Err(Error::Unauthorized)
        );
        assert_eq!(
            cache
                .get_or_compute(3, &key(1), auth, || unreachable!())
                .unwrap_err(),
            Error::Unauthorized
        );
        assert!(Arc::ptr_eq(
            &output,
            &cache.dispatch(2, &second, auth).unwrap()
        ));
        assert_eq!((cache.entry_count(), cache.resident_bytes()), (1, 8));
    }

    #[test]
    fn exact_identity_and_domain_purge() {
        let mut cache = OutputCache::new(5, 5).unwrap();
        let a = grant();
        let keys = [
            key(1),
            key(2),
            Key::new([1; 32], [1; 32], "scale:3", "i420").unwrap(),
            Key::new([1; 32], [1; 32], "scale:2", "I420").unwrap(),
            Key::new([2; 32], [1; 32], "scale:2", "i420").unwrap(),
        ];
        let mut tickets = Vec::new();
        for (i, k) in keys.iter().enumerate() {
            let current = Grant {
                domain: k.domain(),
                ..a
            };
            let ticket = cache
                .get_or_compute(1, k, |_, _| Some(current), || Ok(vec![i as u8]))
                .unwrap();
            assert!(!ticket.hit());
            tickets.push(ticket);
        }
        assert_eq!(
            cache
                .get_or_compute(1, &keys[4], |_, _| Some(a), || unreachable!())
                .unwrap_err(),
            Error::Unauthorized
        );
        cache.invalidate_domain([2; 32]);
        assert_eq!(
            cache.dispatch(1, &tickets[4], |_, _| unreachable!()),
            Err(Error::Stale)
        );
        assert_eq!(cache.resident_bytes(), 4);
        assert_eq!(
            &*cache.dispatch(1, &tickets[2], |_, _| Some(a)).unwrap(),
            &[2]
        );
    }

    #[test]
    fn expired_or_changed_grants_fail_closed() {
        let mut cache = OutputCache::new(1, 4).unwrap();
        let a = grant();
        let expired = Grant {
            expires_at: Instant::now(),
            ..a
        };
        assert_eq!(
            cache
                .get_or_compute(1, &key(1), |_, _| Some(expired), || unreachable!())
                .unwrap_err(),
            Error::Unauthorized
        );
        for changed in [None, Some(expired), Some(Grant { generation: 2, ..a })] {
            let mut responses = [Some(a), changed].into_iter();
            assert_eq!(
                cache
                    .get_or_compute(1, &key(1), |_, _| responses.next().unwrap(), || Ok(vec![1]))
                    .unwrap_err(),
                Error::Unauthorized
            );
            assert_eq!(cache.entry_count(), 0);
        }
        let ticket = cache
            .get_or_compute(1, &key(1), |_, _| Some(a), || Ok(vec![1]))
            .unwrap();
        assert_eq!(
            cache.dispatch(1, &ticket, |_, _| Some(expired)),
            Err(Error::Unauthorized)
        );
    }

    #[test]
    fn both_limits_lru_and_no_ticket_resurrection() {
        let mut cache = OutputCache::new(2, 4).unwrap();
        let a = grant();
        let auth = |_, _: &Key| Some(a);
        let first = cache
            .get_or_compute(1, &key(1), auth, || Ok(vec![1]))
            .unwrap();
        let second = cache
            .get_or_compute(1, &key(2), auth, || Ok(vec![2]))
            .unwrap();
        assert!(cache
            .get_or_compute(1, &key(1), auth, || unreachable!())
            .unwrap()
            .hit());
        cache
            .get_or_compute(1, &key(3), auth, || Ok(vec![3]))
            .unwrap();
        assert_eq!(cache.dispatch(1, &second, auth), Err(Error::Stale));
        assert_eq!(&*cache.dispatch(1, &first, auth).unwrap(), &[1]);
        for (result, error) in [
            (Err(Error::Compute), Error::Compute),
            (Ok(vec![]), Error::Empty),
            (Ok(vec![0; 5]), Error::TooLarge),
        ] {
            assert_eq!(
                cache
                    .get_or_compute(1, &key(4), auth, || result)
                    .unwrap_err(),
                error
            );
            assert_eq!(cache.resident_bytes(), 2);
        }
        cache
            .get_or_compute(1, &key(4), auth, || Ok(vec![4; 4]))
            .unwrap();
        assert_eq!((cache.entry_count(), cache.resident_bytes()), (1, 4));
        cache
            .get_or_compute(1, &key(1), auth, || Ok(vec![1]))
            .unwrap();
        assert_eq!(cache.dispatch(1, &first, auth), Err(Error::Stale));
    }

    #[test]
    fn reject_missing_or_unbounded_identity_and_limits() {
        assert!(OutputCache::new(0, 1).is_err());
        assert!(OutputCache::new(1, 0).is_err());
        assert!(Key::new([0; 32], [1; 32], "scale", "i420").is_err());
        assert!(Key::new([1; 32], [0; 32], "scale", "i420").is_err());
        for bad in ["", " ", "avc\0", &"x".repeat(257)] {
            assert!(Key::new([1; 32], [1; 32], bad, "i420").is_err());
            assert!(Key::new([1; 32], [1; 32], "scale", bad).is_err());
        }
    }
}
