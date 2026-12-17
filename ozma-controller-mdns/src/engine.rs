// SPDX-License-Identifier: AGPL-3.0-only
//! The host's one mDNS endpoint: UDP 5353 on IPv4 (224.0.0.251, joined on
//! each chosen interface address) and, when asked for, IPv6 (ff02::fb,
//! joined on each chosen interface index). Each socket is shared with other
//! responders on the host (`SO_REUSEADDR`, `SO_REUSEPORT`), as zeroconf
//! binds it. On top of the [`Cache`]:
//!
//! * browsers with queries at 0, 1, 2, 4 … 60 s, as zeroconf's
//!   `ServiceBrowser`;
//! * resolution of an instance (SRV, TXT, addresses) from the cache, asking
//!   for what is missing (once at once and once after a second);
//! * a responder for the services registered here (PTR, SRV, TXT, A, AAAA,
//!   NSEC, zeroconf's TTLs), with three announcements and two goodbyes.
//!
//! Moved from R-discovery's `mdns::engine` (IPv4 only there). Legacy
//! (`AsyncZeroconf()`, zeroconf 0.154 `InterfaceChoice.All`) runs IPv4 only:
//! `autodetect_ip_version` answers `V4Only` for every choice but an explicit
//! list with IPv6 addresses; IPv6 is therefore off by default.
//!
//! Not done (zeroconf does): name probing and conflict resolution, and
//! known-answer suppression. The instance names announced here are
//! controller key fingerprints, which do not collide.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::net::UdpSocket;
use tokio::sync::{mpsc, Notify};

use crate::cache::{BrowseEvent, Cache, Resolved};
use crate::dns::{self, Message, Question, RData, Record};

pub const GROUP_V4: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
pub const GROUP_V6: Ipv6Addr = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 0xfb);
pub const PORT: u16 = 5353;
pub const SERVICES_META: &str = "_services._dns-sd._udp.local.";
const MAX_PACKET: usize = 9000;

/// A service this endpoint announces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    pub service_type: String,
    pub instance: String,
    /// The SRV target (`<host>.local.`).
    pub host: String,
    /// A and AAAA records of the host.
    pub addresses: Vec<IpAddr>,
    pub port: u16,
    pub txt: Vec<Vec<u8>>,
}

/// The record set of one registration, by role.
pub struct ServiceRecords {
    pub ptr: Record,
    pub srv: Record,
    pub txt: Record,
    pub host: Vec<Record>,
}

impl ServiceRecords {
    /// PTR, SRV, TXT, A/AAAA, NSEC: the order zeroconf broadcasts them in.
    pub fn all(&self) -> Vec<Record> {
        let mut v = vec![self.ptr.clone(), self.srv.clone(), self.txt.clone()];
        v.extend(self.host.iter().cloned());
        v
    }
}

impl Service {
    /// The records zeroconf broadcasts for a registration (TTLs: host
    /// records 120 s, the others 4500 s; `ttl` overrides, 0 for goodbyes).
    pub fn records(&self, ttl: Option<u32>) -> ServiceRecords {
        let t = |default| ttl.unwrap_or(default);
        let mut host = Vec::new();
        let mut types = Vec::new();
        for a in &self.addresses {
            let data = match a {
                IpAddr::V4(v) => RData::A(*v),
                IpAddr::V6(v) => RData::Aaaa(*v),
            };
            let r = Record::new(&self.host, true, t(dns::HOST_TTL), data);
            if !types.contains(&r.rtype) {
                types.push(r.rtype);
            }
            host.push(r);
        }
        types.sort_unstable();
        host.push(Record::new(&self.host, true, t(dns::HOST_TTL), RData::Nsec { next: self.host.clone(), types }));
        ServiceRecords {
            ptr: Record::new(&self.service_type, false, t(dns::OTHER_TTL), RData::Ptr(self.instance.clone())),
            srv: Record::new(&self.instance, true, t(dns::HOST_TTL), RData::Srv { priority: 0, weight: 0, port: self.port, target: self.host.clone() }),
            txt: Record::new(&self.instance, true, t(dns::OTHER_TTL), RData::Txt(self.txt.clone())),
            host,
        }
    }
}

/// Where the endpoint listens.
#[derive(Debug, Clone)]
pub struct BindOptions {
    /// IPv4 interface addresses to join on; empty: every IPv4 address of
    /// the host (zeroconf `InterfaceChoice.All`); `None`: no IPv4 (tests
    /// of the IPv6 path only).
    pub v4: Option<Vec<Ipv4Addr>>,
    /// IPv6: `None` off (legacy), `Some(empty)` every interface with an
    /// IPv6 address, else these interface indexes.
    pub v6: Option<Vec<u32>>,
    pub port: u16,
}

impl Default for BindOptions {
    fn default() -> Self {
        Self { v4: Some(Vec::new()), v6: None, port: PORT }
    }
}

struct Family<A> {
    sock: UdpSocket,
    interfaces: Vec<A>,
}

#[derive(Default)]
struct State {
    cache: Cache,
    services: Vec<Service>,
}

/// The endpoint.
pub struct Engine {
    v4: Option<Family<Ipv4Addr>>,
    v6: Option<Family<u32>>,
    port: u16,
    send_lock: tokio::sync::Mutex<()>,
    state: Mutex<State>,
    changed: Notify,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Every IPv4 interface address (zeroconf `InterfaceChoice.All`).
pub fn all_v4_interfaces() -> Vec<Ipv4Addr> {
    let mut out: Vec<Ipv4Addr> = Vec::new();
    for i in if_addrs::get_if_addrs().unwrap_or_default() {
        if let IpAddr::V4(a) = i.ip() {
            if !out.contains(&a) {
                out.push(a);
            }
        }
    }
    out
}

/// The index of every interface with an IPv6 address.
pub fn all_v6_interfaces() -> Vec<u32> {
    let mut out: Vec<u32> = Vec::new();
    for i in if_addrs::get_if_addrs().unwrap_or_default() {
        if let (IpAddr::V6(_), Some(idx)) = (i.ip(), i.index) {
            if !out.contains(&idx) {
                out.push(idx);
            }
        }
    }
    out
}

fn bind_v4(interfaces: &[Ipv4Addr], port: u16) -> io::Result<Family<Ipv4Addr>> {
    use socket2::{Domain, Protocol, SockAddr, Socket, Type};
    let interfaces = if interfaces.is_empty() { all_v4_interfaces() } else { interfaces.to_vec() };
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    s.set_reuse_address(true)?;
    s.set_reuse_port(true)?;
    s.set_nonblocking(true)?;
    s.bind(&SockAddr::from(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port)))?;
    s.set_multicast_loop_v4(true)?;
    s.set_multicast_ttl_v4(255)?;
    let mut joined = Vec::new();
    for iface in &interfaces {
        match s.join_multicast_v4(&GROUP_V4, iface) {
            Ok(()) => joined.push(*iface),
            Err(e) => tracing::warn!("mDNS: cannot join {GROUP_V4} on {iface}: {e}"),
        }
    }
    if joined.is_empty() {
        return Err(io::Error::new(io::ErrorKind::AddrNotAvailable, "mDNS: no IPv4 interface joined 224.0.0.251"));
    }
    Ok(Family { sock: UdpSocket::from_std(s.into())?, interfaces: joined })
}

fn bind_v6(interfaces: &[u32], port: u16) -> io::Result<Family<u32>> {
    use socket2::{Domain, Protocol, SockAddr, Socket, Type};
    let interfaces = if interfaces.is_empty() { all_v6_interfaces() } else { interfaces.to_vec() };
    let s = Socket::new(Domain::IPV6, Type::DGRAM, Some(Protocol::UDP))?;
    s.set_only_v6(true)?;
    s.set_reuse_address(true)?;
    s.set_reuse_port(true)?;
    s.set_nonblocking(true)?;
    s.bind(&SockAddr::from(SocketAddrV6::new(Ipv6Addr::UNSPECIFIED, port, 0, 0)))?;
    s.set_multicast_loop_v6(true)?;
    s.set_multicast_hops_v6(255)?;
    let mut joined = Vec::new();
    for idx in &interfaces {
        match s.join_multicast_v6(&GROUP_V6, *idx) {
            Ok(()) => joined.push(*idx),
            Err(e) => tracing::warn!("mDNS: cannot join {GROUP_V6} on interface {idx}: {e}"),
        }
    }
    if joined.is_empty() {
        return Err(io::Error::new(io::ErrorKind::AddrNotAvailable, "mDNS: no IPv6 interface joined ff02::fb"));
    }
    Ok(Family { sock: UdpSocket::from_std(s.into())?, interfaces: joined })
}

impl Engine {
    /// Bind the sockets and join the groups. Fails when a family that was
    /// asked for joins nothing, or no family was asked for.
    pub fn bind(opts: &BindOptions) -> io::Result<Arc<Self>> {
        let v4 = match &opts.v4 {
            Some(list) => Some(bind_v4(list, opts.port)?),
            None => None,
        };
        let v6 = match &opts.v6 {
            Some(list) => Some(bind_v6(list, opts.port)?),
            None => None,
        };
        if v4.is_none() && v6.is_none() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "mDNS: neither IPv4 nor IPv6"));
        }
        Ok(Arc::new(Self {
            v4,
            v6,
            port: opts.port,
            send_lock: tokio::sync::Mutex::new(()),
            state: Mutex::new(State::default()),
            changed: Notify::new(),
        }))
    }

    pub fn v4_interfaces(&self) -> &[Ipv4Addr] {
        self.v4.as_ref().map(|f| f.interfaces.as_slice()).unwrap_or(&[])
    }

    pub fn v6_interfaces(&self) -> &[u32] {
        self.v6.as_ref().map(|f| f.interfaces.as_slice()).unwrap_or(&[])
    }

    /// Receive (each family) and expire until the returned tasks are aborted.
    pub fn spawn(self: &Arc<Self>) -> Vec<tokio::task::JoinHandle<()>> {
        let mut tasks = Vec::new();
        for v6 in [false, true] {
            if (v6 && self.v6.is_none()) || (!v6 && self.v4.is_none()) {
                continue;
            }
            let rx = self.clone();
            tasks.push(tokio::spawn(async move {
                let mut buf = vec![0u8; MAX_PACKET];
                loop {
                    let sock = if v6 { &rx.v6.as_ref().expect("checked").sock } else { &rx.v4.as_ref().expect("checked").sock };
                    match sock.recv_from(&mut buf).await {
                        Ok((n, from)) => rx.packet(&buf[..n], from).await,
                        Err(e) => {
                            tracing::debug!("mDNS receive: {e}");
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                    }
                }
            }));
        }
        let ex = self.clone();
        tasks.push(tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(250)).await;
                ex.expire();
            }
        }));
        tasks
    }

    /// Send on every joined interface of the chosen families.
    async fn send_multicast_on(&self, msg: &Message, v4: bool, v6: bool) {
        let bytes = msg.encode();
        let _g = self.send_lock.lock().await;
        if let (true, Some(f)) = (v4, &self.v4) {
            for iface in &f.interfaces {
                if socket2::SockRef::from(&f.sock).set_multicast_if_v4(iface).is_ok() {
                    if let Err(e) = f.sock.send_to(&bytes, SocketAddrV4::new(GROUP_V4, self.port)).await {
                        tracing::debug!("mDNS send on {iface}: {e}");
                    }
                }
            }
        }
        if let (true, Some(f)) = (v6, &self.v6) {
            for idx in &f.interfaces {
                if socket2::SockRef::from(&f.sock).set_multicast_if_v6(*idx).is_ok() {
                    if let Err(e) = f.sock.send_to(&bytes, SocketAddrV6::new(GROUP_V6, self.port, 0, *idx)).await {
                        tracing::debug!("mDNS send on interface {idx}: {e}");
                    }
                }
            }
        }
    }

    async fn send_multicast(&self, msg: &Message) {
        self.send_multicast_on(msg, true, true).await;
    }

    async fn send_to(&self, msg: &Message, to: SocketAddr) {
        let sock = match to {
            SocketAddr::V4(_) => self.v4.as_ref().map(|f| &f.sock),
            SocketAddr::V6(_) => self.v6.as_ref().map(|f| &f.sock),
        };
        if let Some(s) = sock {
            let _g = self.send_lock.lock().await;
            let _ = s.send_to(&msg.encode(), to).await;
        }
    }

    async fn packet(&self, bytes: &[u8], from: SocketAddr) {
        let Ok(msg) = Message::decode(bytes) else {
            tracing::debug!("mDNS: ignoring malformed packet from {from}");
            return;
        };
        if msg.is_response() {
            self.absorb(&msg);
        } else {
            self.answer(&msg, from).await;
        }
    }

    /// Put a response's records into the cache and report instance changes.
    pub fn absorb(&self, msg: &Message) {
        lock(&self.state).cache.absorb(msg.records(), Instant::now());
        self.changed.notify_waiters();
    }

    fn expire(&self) {
        lock(&self.state).cache.expire(Instant::now());
    }

    /// The answer this responder gives to `msg`, if any (answers,
    /// additionals).
    pub fn answer_for(&self, msg: &Message) -> Option<(Vec<Record>, Vec<Record>)> {
        let services = lock(&self.state).services.clone();
        answer_records(&services, &msg.questions)
    }

    async fn answer(&self, msg: &Message, from: SocketAddr) {
        let Some((answers, additionals)) = self.answer_for(msg) else { return };
        let legacy_unicast = from.port() != self.port;
        let unicast = legacy_unicast || msg.questions.iter().any(|q| q.unicast);
        let mut reply = Message::response(answers, additionals);
        if unicast {
            if legacy_unicast {
                // Legacy unicast (RFC 6762 6.7): echo the ID and questions.
                reply.id = msg.id;
                reply.questions = msg.questions.clone();
            }
            self.send_to(&reply, from).await;
        } else {
            let v6 = from.is_ipv6();
            self.send_multicast_on(&reply, !v6, v6).await;
        }
    }

    /// Ask (multicast, every family).
    pub async fn query(&self, questions: Vec<Question>) {
        self.send_multicast(&Message::query(questions)).await;
    }

    /// Browse a service type until the receiver is dropped.
    pub fn browse(self: &Arc<Self>, service_type: &str) -> mpsc::UnboundedReceiver<BrowseEvent> {
        let rx = lock(&self.state).cache.watch(service_type, Instant::now());
        let stype = service_type.to_string();
        let probe = self.clone();
        tokio::spawn(async move {
            let mut wait = Duration::ZERO;
            loop {
                tokio::time::sleep(wait).await;
                if !lock(&probe.state).cache.watched(&stype) {
                    return;
                }
                probe
                    .query(vec![Question { name: stype.clone(), qtype: dns::TYPE_PTR, class: dns::CLASS_IN, unicast: false }])
                    .await;
                wait = if wait.is_zero() { Duration::from_secs(1) } else { (wait * 2).min(Duration::from_secs(60)) };
            }
        });
        rx
    }

    /// The live instances of a service type in the cache.
    pub fn instances(&self, service_type: &str) -> Vec<String> {
        lock(&self.state).cache.instances(service_type, Instant::now())
    }

    /// Resolve an instance: SRV, TXT and the target's addresses, waiting up to
    /// `timeout`; after the timeout, what the cache holds (zeroconf's
    /// partial `ServiceInfo`), if anything.
    pub async fn resolve(&self, instance: &str, timeout: Duration) -> Option<Resolved> {
        let started = Instant::now();
        let deadline = started + timeout;
        let mut asked = 0;
        loop {
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let (found, target) = lock(&self.state).cache.lookup(instance, Instant::now());
            if let Some(r) = found {
                return Some(r);
            }
            let now = Instant::now();
            if now >= deadline {
                return lock(&self.state).cache.partial(instance, now);
            }
            if asked == 0 || (asked == 1 && now.duration_since(started) >= Duration::from_secs(1)) {
                asked += 1;
                let mut qs = vec![
                    Question { name: instance.into(), qtype: dns::TYPE_SRV, class: dns::CLASS_IN, unicast: false },
                    Question { name: instance.into(), qtype: dns::TYPE_TXT, class: dns::CLASS_IN, unicast: false },
                ];
                if let Some(t) = target {
                    qs.push(Question { name: t.clone(), qtype: dns::TYPE_A, class: dns::CLASS_IN, unicast: false });
                    if self.v6.is_some() {
                        qs.push(Question { name: t, qtype: dns::TYPE_AAAA, class: dns::CLASS_IN, unicast: false });
                    }
                }
                self.query(qs).await;
            }
            let step = deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(250));
            let _ = tokio::time::timeout(step, notified).await;
        }
    }

    /// Register (or replace) a service and announce it `announcements`
    /// times (zeroconf: 3, at 0, 250 ms and 1 s).
    pub async fn register(&self, service: Service, announcements: usize) {
        {
            let mut st = lock(&self.state);
            st.services.retain(|s| dns::key(&s.instance) != dns::key(&service.instance));
            st.services.push(service.clone());
        }
        for (i, wait) in [0u64, 250, 1000].into_iter().take(announcements.max(1)).enumerate() {
            if i > 0 {
                tokio::time::sleep(Duration::from_millis(wait)).await;
            }
            self.send_multicast(&Message::response(service.records(None).all(), Vec::new())).await;
        }
    }

    /// Withdraw a service: goodbye (TTL 0) twice.
    pub async fn unregister(&self, instance: &str) {
        let removed: Vec<Service> = {
            let mut st = lock(&self.state);
            let (gone, keep) = st.services.drain(..).partition(|s| dns::key(&s.instance) == dns::key(instance));
            st.services = keep;
            gone
        };
        for s in removed {
            for _ in 0..2 {
                self.send_multicast(&Message::response(s.records(Some(0)).all(), Vec::new())).await;
                tokio::time::sleep(Duration::from_millis(125)).await;
            }
        }
    }

    /// The services registered here.
    pub fn services(&self) -> Vec<Service> {
        lock(&self.state).services.clone()
    }
}

/// What a responder holding `services` answers to `questions`: `None` when
/// nothing matches. Additionals repeat no answer.
pub fn answer_records(services: &[Service], questions: &[Question]) -> Option<(Vec<Record>, Vec<Record>)> {
    let mut answers: Vec<Record> = Vec::new();
    let mut additionals: Vec<Record> = Vec::new();
    let push = |v: &mut Vec<Record>, r: Record| {
        if !v.contains(&r) {
            v.push(r);
        }
    };
    for q in questions {
        let qn = dns::key(&q.name);
        let any = q.qtype == dns::TYPE_ANY;
        for s in services {
            let recs = s.records(None);
            if qn == dns::key(SERVICES_META) && (q.qtype == dns::TYPE_PTR || any) {
                push(&mut answers, Record::new(SERVICES_META, false, dns::OTHER_TTL, RData::Ptr(s.service_type.clone())));
            }
            if qn == dns::key(&s.service_type) && (q.qtype == dns::TYPE_PTR || any) {
                push(&mut answers, recs.ptr.clone());
                for r in [recs.srv.clone(), recs.txt.clone()].into_iter().chain(recs.host.iter().cloned()) {
                    push(&mut additionals, r);
                }
            }
            if qn == dns::key(&s.instance) {
                for r in [&recs.srv, &recs.txt] {
                    if any || q.qtype == r.rtype {
                        push(&mut answers, r.clone());
                    }
                }
                for r in &recs.host {
                    push(&mut additionals, r.clone());
                }
            }
            if qn == dns::key(&s.host) {
                for r in &recs.host {
                    if r.rtype != dns::TYPE_NSEC && (any || q.qtype == r.rtype) {
                        push(&mut answers, r.clone());
                    }
                }
            }
        }
    }
    if answers.is_empty() {
        return None;
    }
    additionals.retain(|r| !answers.contains(r));
    Some((answers, additionals))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn svc() -> Service {
        Service {
            service_type: "_ozma-ctrl._tcp.local.".into(),
            instance: "c1._ozma-ctrl._tcp.local.".into(),
            host: "c1.local.".into(),
            addresses: vec![IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)), IpAddr::V6("fd00::1".parse().unwrap())],
            port: 7380,
            txt: vec![b"api_port=7380".to_vec()],
        }
    }

    fn q(name: &str, qtype: u16) -> Question {
        Question { name: name.into(), qtype, class: dns::CLASS_IN, unicast: false }
    }

    #[test]
    fn records_have_zeroconfs_ttls_and_nsec_lists_the_address_types() {
        let r = svc().records(None);
        assert_eq!((r.ptr.ttl, r.srv.ttl, r.txt.ttl), (dns::OTHER_TTL, dns::HOST_TTL, dns::OTHER_TTL));
        assert!(r.srv.unique && r.txt.unique && !r.ptr.unique);
        assert_eq!(r.host.len(), 3);
        assert_eq!(r.host[2].data, RData::Nsec { next: "c1.local.".into(), types: vec![dns::TYPE_A, dns::TYPE_AAAA] });
        assert!(svc().records(Some(0)).all().iter().all(|r| r.ttl == 0));
    }

    #[test]
    fn answers_by_question() {
        let s = [svc()];
        let (a, add) = answer_records(&s, &[q("_ozma-ctrl._tcp.local.", dns::TYPE_PTR)]).unwrap();
        assert_eq!(a.len(), 1);
        assert_eq!(add.len(), 5);
        let (a, _) = answer_records(&s, &[q("C1._ozma-ctrl._tcp.local.", dns::TYPE_TXT)]).unwrap();
        assert_eq!(a.iter().map(|r| r.rtype).collect::<Vec<_>>(), [dns::TYPE_TXT]);
        let (a, _) = answer_records(&s, &[q("c1.local.", dns::TYPE_AAAA)]).unwrap();
        assert_eq!(a.iter().map(|r| r.rtype).collect::<Vec<_>>(), [dns::TYPE_AAAA]);
        let (a, _) = answer_records(&s, &[q(SERVICES_META, dns::TYPE_PTR)]).unwrap();
        assert_eq!(a[0].data, RData::Ptr("_ozma-ctrl._tcp.local.".into()));
        assert!(answer_records(&s, &[q("_ozma._udp.local.", dns::TYPE_PTR)]).is_none());
        assert!(answer_records(&[], &[q("_ozma-ctrl._tcp.local.", dns::TYPE_PTR)]).is_none());
    }
}
