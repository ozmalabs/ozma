// SPDX-License-Identifier: AGPL-3.0-only
//! Single-owner, in-memory admission for live distribution trees.
//!
//! Feed authenticated snapshots to [`Reservations::update`], configure site
//! limits with [`Reservations::set_capacity`], then reserve a [`Demand`] per
//! encoded stream, listing all viewers together. Use `reserve_batch` for an
//! atomic group. Serialize changes with dispatch, checking `permits` on the
//! current tree immediately before sending. Supply current failures on every
//! call, tick `expire` while idle and `release` on teardown. Use one monotonic
//! clock and unique stream IDs for the lifetime of outstanding callbacks.
//!
//! Reports include capacity held by this manager but exclude external use.
//! Site and directed endpoint-pair budgets are shared across grants; parallel
//! transports between the same endpoints must be aggregated by the caller.
//! Costs for compute and storage are caller estimates, not measurements.
//! Planning is greedy in batch/viewer order. Failover swaps allocations at
//! commit; the transport must stop the old route before using the new one.
//! This provides neither distributed locking nor overlapping cutover capacity.

use crate::distribution::{Failures, Registry, Report, Request, Site, Tree};
use std::collections::{BTreeMap, BTreeSet};

pub type StreamId = u64;

/// Compute in consistent caller-defined units. Unconfigured sites have zero.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Resources {
    pub compute: u64,
    pub storage_bytes: u64,
}

impl Resources {
    fn fits(self, used: Self, extra: Self) -> bool {
        self.compute
            .checked_sub(used.compute)
            .is_some_and(|n| n >= extra.compute)
            && self
                .storage_bytes
                .checked_sub(used.storage_bytes)
                .is_some_and(|n| n >= extra.storage_bytes)
    }
}

#[derive(Clone, Debug)]
pub struct Demand {
    pub id: StreamId,
    pub request: Request,
    pub viewers: Vec<Site>,
    /// Exclusive lease deadline, independent of report freshness.
    pub expires_ms: u64,
    /// Charged once at the publisher.
    pub source: Resources,
    /// Charged once per forwarding site other than the publisher, even when
    /// that site also views the stream. Leaves incur no processing charge.
    pub relay: Resources,
}

impl Demand {
    pub fn new(id: StreamId, request: Request, viewers: &[Site], expires_ms: u64) -> Self {
        Self {
            id,
            request,
            viewers: viewers.to_vec(),
            expires_ms,
            source: Resources::default(),
            relay: Resources::default(),
        }
    }

    fn charge(&self, site: Site) -> Resources {
        if site == self.request.source {
            self.source
        } else {
            self.relay
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Clock,
    Invalid(StreamId),
    Duplicate(StreamId),
    Missing(StreamId),
    Revoked(StreamId),
    /// No complete authorized tree fits the available resources.
    Unavailable(StreamId),
}

#[derive(Default, Debug, PartialEq, Eq)]
pub struct Usage {
    pub ingress_bps: BTreeMap<Site, u64>,
    pub egress_bps: BTreeMap<Site, u64>,
    pub links_bps: BTreeMap<(Site, Site), u64>,
    pub resources: BTreeMap<Site, Resources>,
}

struct Lease {
    demand: Demand,
    tree: Tree,
}

impl Usage {
    // Only account trees planned against the remaining budgets. Each sender
    // has enough slots for all its children and each child has one parent.
    fn add(&mut self, lease: &Lease) {
        let rate = lease.demand.request.bps;
        let mut senders = BTreeSet::new();
        for (&to, &from) in &lease.tree.parent {
            *self.ingress_bps.entry(to).or_default() += rate;
            *self.egress_bps.entry(from).or_default() += rate;
            *self.links_bps.entry((from, to)).or_default() += rate;
            if senders.insert(from) {
                let cost = lease.demand.charge(from);
                let used = self.resources.entry(from).or_default();
                used.compute += cost.compute;
                used.storage_bytes += cost.storage_bytes;
            }
        }
    }
}

#[derive(Default)]
pub struct Reservations {
    registry: Registry,
    reports: BTreeMap<(u64, Site), Report>,
    capacity: BTreeMap<Site, Resources>,
    revoked: BTreeSet<u64>,
    leases: BTreeMap<StreamId, Lease>,
    now_ms: u64,
}

impl Reservations {
    /// Accepted changes immediately drop whole leases that lose authority or
    /// exceed refreshed limits. Advance the clock before feeding new reports.
    pub fn update(&mut self, report: Report) -> bool {
        if self.revoked.contains(&report.grant) || !self.registry.update(report.clone()) {
            return false;
        }
        self.reports.insert((report.grant, report.site), report);
        self.expire(self.now_ms);
        true
    }

    pub fn withdraw(&mut self, grant: u64, site: Site, revision: u64) -> bool {
        if !self.registry.withdraw(grant, site, revision) {
            return false;
        }
        self.reports.remove(&(grant, site));
        self.expire(self.now_ms);
        true
    }

    /// Permanently fence this grant ID, including against newer snapshots.
    pub fn revoke(&mut self, grant: u64) -> usize {
        self.revoked.insert(grant);
        let before = self.leases.len();
        self.leases.retain(|_, l| l.demand.request.grant != grant);
        before - self.leases.len()
    }

    pub fn set_capacity(&mut self, site: Site, limit: Resources) {
        self.capacity.insert(site, limit);
        self.expire(self.now_ms);
    }

    pub fn release(&mut self, id: StreamId) -> bool {
        self.leases.remove(&id).is_some()
    }

    /// Snapshot only. A retained tree does not authorize a send.
    pub fn tree(&self, id: StreamId) -> Option<&Tree> {
        self.leases.get(&id).map(|l| &l.tree)
    }

    pub fn usage(&self) -> Usage {
        self.usage_except(None)
    }

    fn usage_except(&self, skip: Option<StreamId>) -> Usage {
        let mut usage = Usage::default();
        for (&id, lease) in &self.leases {
            if Some(id) != skip {
                usage.add(lease);
            }
        }
        usage
    }

    pub fn permits(&self, id: StreamId, viewer: Site, now_ms: u64, down: &Failures) -> bool {
        self.leases.get(&id).is_some_and(|l| {
            now_ms >= self.now_ms
                && now_ms < l.demand.expires_ms
                && self.registry.permits(
                    Request {
                        now_ms,
                        ..l.demand.request
                    },
                    &l.tree,
                    viewer,
                    down,
                )
        })
    }

    /// Reclaim expired or invalid trees. On capacity shrink conservatively
    /// remove every lease exceeding a shared limit in the pre-sweep snapshot.
    pub fn expire(&mut self, now_ms: u64) -> usize {
        self.now_ms = self.now_ms.max(now_ms);
        if self.leases.is_empty() {
            return 0;
        }
        let usage = self.usage();
        let up = Failures::default();
        let mut remove = Vec::new();
        for (&id, lease) in &self.leases {
            if !self.within_limits(lease, &usage)
                || !lease
                    .tree
                    .delivered
                    .iter()
                    .all(|&v| self.permits(id, v, self.now_ms, &up))
            {
                remove.push(id);
            }
        }
        for id in &remove {
            self.leases.remove(id);
        }
        remove.len()
    }

    // Grant snapshots can disagree. Respect every incumbent's ceilings too.
    fn within_limits(&self, lease: &Lease, usage: &Usage) -> bool {
        let grant = lease.demand.request.grant;
        lease.tree.parent.iter().all(|(&to, &from)| {
            let Some(sender) = self.reports.get(&(grant, from)) else {
                return false;
            };
            let Some(receiver) = self.reports.get(&(grant, to)) else {
                return false;
            };
            usage.ingress_bps[&to] <= receiver.ingress_bps
                && usage.egress_bps[&from] <= sender.egress_bps
                && self
                    .capacity
                    .get(&from)
                    .copied()
                    .unwrap_or_default()
                    .fits(usage.resources[&from], Resources::default())
                && sender.links.iter().any(|link| {
                    link.to == to && link.encrypted && link.free_bps >= usage.links_bps[&(from, to)]
                })
        })
    }

    pub fn reserve(&mut self, demand: Demand, down: &Failures) -> Result<(), Error> {
        self.reserve_batch(&[demand], down)
    }

    /// Admit every requested viewer of every new stream or commit none.
    /// All requests must use the same time. Expiry is never rolled back.
    pub fn reserve_batch(&mut self, demands: &[Demand], down: &Failures) -> Result<(), Error> {
        let Some(first) = demands.first() else {
            return Ok(());
        };
        let now = first.request.now_ms;
        if now < self.now_ms || demands.iter().any(|d| d.request.now_ms != now) {
            return Err(Error::Clock);
        }
        self.expire(now);
        let mut used = self.usage();
        let mut staged = BTreeMap::new();
        for d in demands {
            if self.leases.contains_key(&d.id) || staged.contains_key(&d.id) {
                return Err(Error::Duplicate(d.id));
            }
            let lease = self.plan(d, &used, down)?;
            used.add(&lease);
            if !self
                .leases
                .values()
                .chain(staged.values())
                .all(|l| self.within_limits(l, &used))
            {
                return Err(Error::Unavailable(d.id));
            }
            staged.insert(d.id, lease);
        }
        self.leases.append(&mut staged);
        Ok(())
    }

    /// Replan with the old allocation credited. On failure retain the live
    /// allocation; `permits` still rejects paths crossing failed resources.
    pub fn failover(&mut self, id: StreamId, now_ms: u64, down: &Failures) -> Result<(), Error> {
        if now_ms < self.now_ms {
            return Err(Error::Clock);
        }
        self.expire(now_ms);
        let mut demand = self
            .leases
            .get(&id)
            .ok_or(Error::Missing(id))?
            .demand
            .clone();
        demand.request.now_ms = now_ms;
        let mut used = self.usage_except(Some(id));
        let lease = self.plan(&demand, &used, down)?;
        used.add(&lease);
        if self
            .leases
            .iter()
            .any(|(&other, l)| other != id && !self.within_limits(l, &used))
        {
            return Err(Error::Unavailable(id));
        }
        self.leases.insert(id, lease);
        Ok(())
    }

    fn plan(&self, d: &Demand, used: &Usage, down: &Failures) -> Result<Lease, Error> {
        let q = d.request;
        if self.revoked.contains(&q.grant) {
            return Err(Error::Revoked(d.id));
        }
        if q.bps == 0 || d.viewers.is_empty() || d.expires_ms <= q.now_ms {
            return Err(Error::Invalid(d.id));
        }
        let mut residual = Registry::default();
        for (_, report) in self
            .reports
            .range((q.grant, Site::MIN)..=(q.grant, Site::MAX))
        {
            let mut r = report.clone();
            let site = r.site;
            r.ingress_bps = r
                .ingress_bps
                .saturating_sub(*used.ingress_bps.get(&site).unwrap_or(&0));
            r.egress_bps = r
                .egress_bps
                .saturating_sub(*used.egress_bps.get(&site).unwrap_or(&0));
            let limit = self.capacity.get(&site).copied().unwrap_or_default();
            if !limit.fits(
                used.resources.get(&site).copied().unwrap_or_default(),
                d.charge(site),
            ) {
                r.egress_bps = 0;
            }
            for link in &mut r.links {
                link.free_bps = link
                    .free_bps
                    .saturating_sub(*used.links_bps.get(&(site, link.to)).unwrap_or(&0));
            }
            residual.update(r);
        }
        let tree = residual.failover(q, &d.viewers, down);
        if !tree.unavailable.is_empty() {
            return Err(Error::Unavailable(d.id));
        }
        Ok(Lease {
            demand: d.clone(),
            tree,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::distribution::Link;

    const Q: Request = Request {
        source: 1,
        grant: 7,
        now_ms: 100,
        max_age_ms: 20,
        bps: 10,
        end_to_end: true,
    };
    const WORK: Resources = Resources {
        compute: 5,
        storage_bytes: 8,
    };

    fn demand(id: StreamId) -> Demand {
        Demand {
            relay: WORK,
            ..Demand::new(id, Q, &[4, 4, 5], 150)
        }
    }

    fn report(site: Site) -> Report {
        let targets: &[Site] = match site {
            1 => &[2, 3],
            2 | 3 => &[4, 5],
            _ => &[],
        };
        Report {
            site,
            grant: Q.grant,
            revision: 1,
            observed_ms: 100,
            expires_ms: 140,
            ingress_bps: 20,
            egress_bps: 20,
            publish: site == 1,
            relay: matches!(site, 2 | 3),
            view: site >= 4,
            opaque_forward: true,
            links: targets
                .iter()
                .map(|&to| Link {
                    to,
                    free_bps: 10,
                    cost: to,
                    encrypted: true,
                })
                .collect(),
        }
    }

    fn manager() -> Reservations {
        let mut m = Reservations::default();
        for site in 1..=5 {
            assert!(m.update(report(site)));
        }
        for site in [2, 3] {
            m.set_capacity(site, WORK);
        }
        m
    }

    #[test]
    fn batch_shares_trunks_and_rolls_back_contention() {
        let mut m = manager();
        let up = Failures::default();
        assert_eq!(
            m.reserve_batch(&[demand(1), demand(2), demand(3)], &up),
            Err(Error::Unavailable(3))
        );
        assert_eq!(m.usage(), Usage::default());
        m.reserve_batch(&[demand(1), demand(2)], &up).unwrap();
        assert_eq!(
            m.tree(1).unwrap().parent,
            BTreeMap::from([(2, 1), (4, 2), (5, 2)])
        );
        assert_eq!(m.tree(2).unwrap().parent[&4], 3);
        let used = m.usage();
        assert_eq!(used.egress_bps, BTreeMap::from([(1, 20), (2, 20), (3, 20)]));
        assert_eq!(used.ingress_bps[&4], 20);
        assert_eq!(used.links_bps[&(1, 2)], 10);
        assert_eq!(used.resources[&2], WORK);
        assert_eq!(m.reserve(demand(1), &up), Err(Error::Duplicate(1)));
        assert_eq!(m.usage(), used);
        assert!(m.release(1));
        assert!(!m.release(1));
        m.reserve(demand(3), &up).unwrap();
    }

    #[test]
    fn failed_replacement_keeps_charges_but_cannot_send_on_down_link() {
        let mut m = manager();
        let mut down = Failures::default();
        m.reserve_batch(&[demand(1), demand(2)], &down).unwrap();
        let before = m.usage();
        down.links.insert((2, 4));
        assert_eq!(m.failover(1, 101, &down), Err(Error::Unavailable(1)));
        assert_eq!(m.usage(), before);
        assert!(!m.permits(1, 4, 101, &down));
        assert!(m.permits(1, 5, 101, &down));
        m.release(2);
        down.sites.insert(2);
        m.failover(1, 102, &down).unwrap();
        assert!(m.permits(1, 4, 102, &down));
        assert!(!m.usage().resources.contains_key(&2));
        assert_eq!(m.tree(1).unwrap().parent[&5], 3);
    }

    #[test]
    fn compute_and_storage_exclude_ineligible_senders_without_wrapping() {
        let up = Failures::default();
        let mut m = manager();
        m.set_capacity(2, Resources { compute: 4, ..WORK });
        m.set_capacity(
            3,
            Resources {
                storage_bytes: 7,
                ..WORK
            },
        );
        assert_eq!(m.reserve(demand(1), &up), Err(Error::Unavailable(1)));
        m.set_capacity(3, WORK);
        let max = Resources {
            compute: u64::MAX,
            storage_bytes: u64::MAX,
        };
        m.set_capacity(1, max);
        m.reserve(
            Demand {
                source: max,
                ..demand(1)
            },
            &up,
        )
        .unwrap();
        assert_eq!(m.tree(1).unwrap().parent[&4], 3);
        m.set_capacity(2, WORK);
        assert_eq!(
            m.reserve(
                Demand {
                    source: WORK,
                    ..demand(2)
                },
                &up
            ),
            Err(Error::Unavailable(2))
        );
        m.set_capacity(1, WORK);
        assert_eq!(m.usage(), Usage::default());
    }

    #[test]
    fn withdrawal_expiry_and_revocation_release_and_fence() {
        let up = Failures::default();
        let mut m = manager();
        m.reserve(demand(1), &up).unwrap();
        assert!(!m.withdraw(7, 2, 1));
        assert!(m.permits(1, 4, 100, &up));
        assert!(m.withdraw(7, 2, 2));
        assert!(!m.update(report(2)));
        assert!(m.tree(1).is_none());
        m.reserve(
            Demand {
                expires_ms: 105,
                ..demand(2)
            },
            &up,
        )
        .unwrap();
        assert!(!m.permits(2, 4, 105, &up));
        assert_eq!(m.expire(105), 1);
        assert_eq!(m.reserve(demand(2), &up), Err(Error::Clock));
        let d = Demand {
            request: Request { now_ms: 105, ..Q },
            ..demand(3)
        };
        m.reserve(d.clone(), &up).unwrap();
        assert_eq!(m.revoke(7), 1);
        assert!(!m.update(Report {
            revision: 3,
            ..report(2)
        }));
        assert_eq!(m.reserve(d, &up), Err(Error::Revoked(3)));
        assert_eq!(m.usage(), Usage::default());
    }

    #[test]
    fn refresh_rechecks_aggregate_fanout_and_age() {
        let up = Failures::default();
        let mut m = manager();
        m.reserve_batch(&[demand(1), demand(2)], &up).unwrap();
        assert!(m.update(Report {
            revision: 2,
            egress_bps: 10,
            ..report(2)
        }));
        assert!(m.tree(1).is_none());
        assert!(m.permits(2, 4, 120, &up));
        assert!(!m.permits(2, 4, 121, &up));
        assert_eq!(m.expire(121), 1);
    }

    #[test]
    fn generous_second_grant_cannot_overrun_incumbent_link() {
        let up = Failures::default();
        let mut m = manager();
        for site in 1..=5 {
            let mut r = Report {
                grant: 8,
                egress_bps: 40,
                ..report(site)
            };
            for l in &mut r.links {
                l.free_bps = 20;
            }
            m.update(r);
        }
        m.reserve(demand(1), &up).unwrap();
        let other = Demand::new(2, Request { grant: 8, ..Q }, &[4], 150);
        assert_eq!(m.reserve(other.clone(), &up), Err(Error::Unavailable(2)));
        assert!(m.permits(1, 4, 100, &up));
        m.revoke(7);
        m.reserve(other, &up).unwrap();
    }
}
