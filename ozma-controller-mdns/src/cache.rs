// SPDX-License-Identifier: AGPL-3.0-only
//! The record cache and the browsers on it, without sockets (so it is
//! tested without binding anything). Moved from R-discovery's
//! `mdns::engine` (`State`, `absorb`, `expire`, `evaluate`, `lookup`),
//! with time passed in.
//!
//! * A record lives for its TTL; a goodbye (TTL 0) is gone for the browsers
//!   at once and leaves the cache after one second (RFC 6762 10.1).
//! * A cache-flush record replaces the records of its name and type that
//!   were received more than one second earlier (RFC 6762 10.2).
//! * A browser per service type reports zeroconf's `ServiceBrowser`
//!   events: `Added` when a PTR appears, `Updated` when the instance's SRV
//!   or TXT data changes, `Removed` when the PTR goes.
//! * At most [`MAX_CACHE`] records; the ones expiring first go.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use crate::dns::{self, RData, Record};

pub const MAX_CACHE: usize = 4096;

/// An instance event of a browser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowseEvent {
    Added(String),
    Updated(String),
    Removed(String),
}

impl BrowseEvent {
    pub fn instance(&self) -> &str {
        match self {
            BrowseEvent::Added(i) | BrowseEvent::Updated(i) | BrowseEvent::Removed(i) => i,
        }
    }
}

/// A resolved service instance (zeroconf `ServiceInfo` after `async_request`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub instance: String,
    pub port: u16,
    /// The SRV target (`ServiceInfo.server`).
    pub target: String,
    pub txt: Vec<Vec<u8>>,
    /// IPv4 first, then IPv6 (`parsed_addresses()`).
    pub addresses: Vec<IpAddr>,
}

impl Resolved {
    pub fn ipv4(&self) -> Vec<Ipv4Addr> {
        self.addresses
            .iter()
            .filter_map(|a| match a {
                IpAddr::V4(v) => Some(*v),
                IpAddr::V6(_) => None,
            })
            .collect()
    }
}

/// An instance's SRV (port, target) and TXT entries, when cached.
type SrvTxt = (Option<(u16, String)>, Option<Vec<Vec<u8>>>);

struct Cached {
    record: Record,
    expires: Instant,
    received: Instant,
}

struct Watcher {
    service_type: String,
    /// instance key → (display name, SRV + TXT fingerprint)
    seen: HashMap<String, (String, Option<String>)>,
    tx: mpsc::UnboundedSender<BrowseEvent>,
}

/// Records and browsers.
#[derive(Default)]
pub struct Cache {
    records: Vec<Cached>,
    watchers: Vec<Watcher>,
}

fn same_record(a: &Record, b: &Record) -> bool {
    dns::key(&a.name) == dns::key(&b.name) && a.rtype == b.rtype && a.class == b.class && a.data == b.data
}

impl Cache {
    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// Put a response's records into the cache and report instance changes.
    pub fn absorb<'a>(&mut self, records: impl IntoIterator<Item = &'a Record>, now: Instant) {
        for r in records {
            if r.unique {
                // Cache flush: drop older records of this name and type.
                self.records.retain(|c| {
                    !(dns::key(&c.record.name) == dns::key(&r.name)
                        && c.record.rtype == r.rtype
                        && now.saturating_duration_since(c.received) > Duration::from_secs(1))
                });
            }
            let expires = if r.ttl == 0 { now + Duration::from_secs(1) } else { now + Duration::from_secs(u64::from(r.ttl)) };
            match self.records.iter_mut().find(|c| same_record(&c.record, r)) {
                Some(c) => {
                    c.record.ttl = r.ttl;
                    c.expires = expires;
                    c.received = now;
                }
                None => self.records.push(Cached { record: r.clone(), expires, received: now }),
            }
        }
        if self.records.len() > MAX_CACHE {
            self.records.sort_by_key(|c| c.expires);
            let excess = self.records.len() - MAX_CACHE;
            self.records.drain(..excess);
        }
        self.evaluate(now, true);
    }

    /// Drop expired records; `true` when something went.
    pub fn expire(&mut self, now: Instant) -> bool {
        let before = self.records.len();
        self.records.retain(|c| c.expires > now);
        let changed = self.records.len() != before;
        if changed {
            self.evaluate(now, false);
        }
        changed
    }

    /// A new browser; it reports what the cache already holds at once.
    pub fn watch(&mut self, service_type: &str, now: Instant) -> mpsc::UnboundedReceiver<BrowseEvent> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.watchers.push(Watcher { service_type: service_type.to_string(), seen: HashMap::new(), tx });
        self.evaluate(now, false);
        rx
    }

    /// Whether a browser for `service_type` is still listening.
    pub fn watched(&self, service_type: &str) -> bool {
        let k = dns::key(service_type);
        self.watchers.iter().any(|w| dns::key(&w.service_type) == k && !w.tx.is_closed())
    }

    /// The live instances of a service type.
    pub fn instances(&self, service_type: &str, now: Instant) -> Vec<String> {
        let tk = dns::key(service_type);
        let mut out: Vec<String> = Vec::new();
        for c in self.live(now) {
            if let RData::Ptr(target) = &c.record.data {
                if dns::key(&c.record.name) == tk && !out.iter().any(|o| dns::key(o) == dns::key(target)) {
                    out.push(target.clone());
                }
            }
        }
        out
    }

    fn live(&self, now: Instant) -> impl Iterator<Item = &Cached> {
        self.records.iter().filter(move |c| c.record.ttl != 0 && c.expires > now)
    }

    fn srv_txt(&self, instance: &str, now: Instant) -> SrvTxt {
        let ik = dns::key(instance);
        let mut srv = None;
        let mut txt = None;
        for c in self.live(now) {
            if dns::key(&c.record.name) != ik {
                continue;
            }
            match &c.record.data {
                RData::Srv { port, target, .. } if srv.is_none() => srv = Some((*port, target.clone())),
                RData::Txt(t) if txt.is_none() => txt = Some(t.clone()),
                _ => {}
            }
        }
        (srv, txt)
    }

    /// A complete resolution from the cache, or the SRV target to ask for.
    pub fn lookup(&self, instance: &str, now: Instant) -> (Option<Resolved>, Option<String>) {
        let (srv, txt) = self.srv_txt(instance, now);
        let Some((port, target)) = srv else { return (None, None) };
        let addresses = self.addresses_of(&target, now);
        match txt {
            Some(txt) if !addresses.is_empty() => (Some(Resolved { instance: instance.into(), port, target, txt, addresses }), None),
            _ => (None, Some(target)),
        }
    }

    /// What zeroconf's `ServiceInfo` holds after a timed-out request.
    pub fn partial(&self, instance: &str, now: Instant) -> Option<Resolved> {
        let (srv, txt) = self.srv_txt(instance, now);
        if srv.is_none() && txt.is_none() {
            return None;
        }
        let (port, target) = srv.unwrap_or((0, String::new()));
        let addresses = self.addresses_of(&target, now);
        Some(Resolved { instance: instance.into(), port, target, txt: txt.unwrap_or_default(), addresses })
    }

    /// The A and AAAA addresses of a host, IPv4 first.
    pub fn addresses_of(&self, target: &str, now: Instant) -> Vec<IpAddr> {
        let tk = dns::key(target);
        let mut v4 = Vec::new();
        let mut v6 = Vec::new();
        for c in self.live(now) {
            if dns::key(&c.record.name) != tk {
                continue;
            }
            match c.record.data {
                RData::A(a) if !v4.contains(&IpAddr::V4(a)) => v4.push(IpAddr::V4(a)),
                RData::Aaaa(a) if !v6.contains(&IpAddr::V6(a)) => v6.push(IpAddr::V6(a)),
                _ => {}
            }
        }
        v4.extend(v6);
        v4
    }

    /// Compare each browser's instances with the cache and send the events.
    /// `Updated` only for data that arrived (`received`), not for records
    /// that expired, as zeroconf reports record updates.
    fn evaluate(&mut self, now: Instant, received: bool) {
        let mut current_by_type: HashMap<String, HashMap<String, (String, Option<String>)>> = HashMap::new();
        for w in &self.watchers {
            let tk = dns::key(&w.service_type);
            if current_by_type.contains_key(&tk) {
                continue;
            }
            let mut current = HashMap::new();
            for c in self.live(now) {
                if let RData::Ptr(target) = &c.record.data {
                    if dns::key(&c.record.name) == tk {
                        let ik = dns::key(target);
                        let fp = self.fingerprint(&ik, now);
                        current.insert(ik, (target.clone(), fp));
                    }
                }
            }
            current_by_type.insert(tk, current);
        }
        for w in self.watchers.iter_mut() {
            let current = &current_by_type[&dns::key(&w.service_type)];
            for (k, (name, fp)) in current {
                match w.seen.get(k) {
                    None => {
                        let _ = w.tx.send(BrowseEvent::Added(name.clone()));
                    }
                    Some((_, old)) if received && old != fp && fp.is_some() && old.is_some() => {
                        let _ = w.tx.send(BrowseEvent::Updated(name.clone()));
                    }
                    _ => {}
                }
            }
            for (k, (name, _)) in &w.seen {
                if !current.contains_key(k) {
                    let _ = w.tx.send(BrowseEvent::Removed(name.clone()));
                }
            }
            w.seen = current.clone();
        }
        self.watchers.retain(|w| !w.tx.is_closed());
    }

    /// The live SRV and TXT data of an instance, to notice updates.
    fn fingerprint(&self, instance_key: &str, now: Instant) -> Option<String> {
        let mut parts: Vec<String> = self
            .live(now)
            .filter(|c| dns::key(&c.record.name) == instance_key)
            .filter_map(|c| match &c.record.data {
                RData::Txt(t) => Some(format!("txt:{t:?}")),
                RData::Srv { port, target, .. } => Some(format!("srv:{port}:{}", dns::key(target))),
                _ => None,
            })
            .collect();
        if parts.is_empty() {
            return None;
        }
        parts.sort();
        Some(parts.join("|"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dns::{HOST_TTL, OTHER_TTL};
    use std::net::Ipv6Addr;

    const T: &str = "_ozma._udp.local.";
    const I: &str = "n1._ozma._udp.local.";

    fn announce(port: u16, txt: &str, ttl: Option<u32>) -> Vec<Record> {
        let t = |d| ttl.unwrap_or(d);
        vec![
            Record::new(T, false, t(OTHER_TTL), RData::Ptr(I.into())),
            Record::new(I, true, t(HOST_TTL), RData::Srv { priority: 0, weight: 0, port, target: "n1.local.".into() }),
            Record::new(I, true, t(OTHER_TTL), RData::Txt(vec![txt.as_bytes().to_vec()])),
            Record::new("n1.local.", true, t(HOST_TTL), RData::A(Ipv4Addr::new(192, 0, 2, 7))),
            Record::new("n1.local.", true, t(HOST_TTL), RData::Aaaa(Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 0, 7))),
        ]
    }

    fn drain(rx: &mut mpsc::UnboundedReceiver<BrowseEvent>) -> Vec<BrowseEvent> {
        let mut v = Vec::new();
        while let Ok(e) = rx.try_recv() {
            v.push(e);
        }
        v
    }

    #[test]
    fn browse_add_update_goodbye() {
        let t0 = Instant::now();
        let mut c = Cache::default();
        let mut rx = c.watch(T, t0);
        assert!(drain(&mut rx).is_empty());
        c.absorb(&announce(7331, "a=1", None), t0);
        assert_eq!(drain(&mut rx), [BrowseEvent::Added(I.into())]);
        let (r, _) = c.lookup(I, t0);
        let r = r.unwrap();
        assert_eq!((r.port, r.target.as_str()), (7331, "n1.local."));
        assert_eq!(r.addresses, vec![IpAddr::V4(Ipv4Addr::new(192, 0, 2, 7)), IpAddr::V6(Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 0, 7))]);
        // The same announcement again: nothing changes.
        c.absorb(&announce(7331, "a=1", None), t0 + Duration::from_secs(2));
        assert!(drain(&mut rx).is_empty());
        // New TXT (cache flush of the older one, received > 1 s earlier): Updated.
        c.absorb(&announce(7331, "a=2", None), t0 + Duration::from_secs(4));
        assert_eq!(drain(&mut rx), [BrowseEvent::Updated(I.into())]);
        let (r, _) = c.lookup(I, t0 + Duration::from_secs(4));
        assert_eq!(r.unwrap().txt, vec![b"a=2".to_vec()]);
        // Goodbye: removed at once, records gone after a second.
        c.absorb(&announce(7331, "a=2", Some(0)), t0 + Duration::from_secs(5));
        assert_eq!(drain(&mut rx), [BrowseEvent::Removed(I.into())]);
        assert!(c.lookup(I, t0 + Duration::from_secs(5)).0.is_none());
        assert!(c.instances(T, t0 + Duration::from_secs(5)).is_empty());
        c.expire(t0 + Duration::from_secs(7));
        assert!(c.is_empty());
    }

    #[test]
    fn ttls_expire_host_records_before_the_pointer() {
        let t0 = Instant::now();
        let mut c = Cache::default();
        let mut rx = c.watch(T, t0);
        c.absorb(&announce(7331, "a=1", None), t0);
        drain(&mut rx);
        // After the host TTL (120 s) SRV and A are gone: no full resolution,
        // the partial one keeps TXT, the instance is still browsed (PTR 4500 s).
        let t = t0 + Duration::from_secs(u64::from(HOST_TTL) + 1);
        assert!(c.expire(t));
        assert!(c.lookup(I, t).0.is_none());
        let p = c.partial(I, t).unwrap();
        assert_eq!((p.port, p.txt.clone(), p.addresses.len()), (0, vec![b"a=1".to_vec()], 0));
        assert_eq!(c.instances(T, t), vec![I.to_string()]);
        // Fingerprint lost its SRV part: no Updated for a disappearing SRV alone.
        assert!(drain(&mut rx).is_empty());
        // After the PTR TTL the browser reports the removal.
        let t = t0 + Duration::from_secs(u64::from(OTHER_TTL) + 1);
        c.expire(t);
        assert_eq!(drain(&mut rx), [BrowseEvent::Removed(I.into())]);
        assert!(c.is_empty());
    }

    #[test]
    fn a_new_browser_sees_the_cache_and_names_are_case_insensitive() {
        let t0 = Instant::now();
        let mut c = Cache::default();
        c.absorb(&announce(7331, "a=1", None), t0);
        let mut rx = c.watch("_OZMA._udp.local.", t0);
        assert_eq!(drain(&mut rx), [BrowseEvent::Added(I.into())]);
        assert!(c.lookup("N1._ozma._UDP.local.", t0).0.is_some());
        assert!(c.watched(T));
        drop(rx);
        c.absorb(&announce(7331, "a=1", None), t0);
        assert!(!c.watched(T));
    }

    #[test]
    fn cache_is_bounded() {
        let t0 = Instant::now();
        let mut c = Cache::default();
        let many: Vec<Record> = (0..(MAX_CACHE as u32 + 100))
            .map(|i| Record::new(&format!("h{i}.local."), false, 100 + i, RData::A(Ipv4Addr::from(i))))
            .collect();
        c.absorb(&many, t0);
        assert_eq!(c.len(), MAX_CACHE);
        // The records expiring first were dropped.
        assert!(c.addresses_of("h0.local.", t0).is_empty());
        assert!(!c.addresses_of(&format!("h{}.local.", MAX_CACHE + 99), t0).is_empty());
    }
}
