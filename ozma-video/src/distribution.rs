// SPDX-License-Identifier: AGPL-3.0-only
//! Offline distribution of one encoded stream under one grant. The caller
//! authenticates reports, assigns grant IDs and normalizes timestamps to ms
//! on the same clock. A plan is a capacity estimate, not a transport lease.
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, BinaryHeap},
};

pub type Site = u64;

/// Directed, ready transport. Cost is for one copy at the requested rate.
#[derive(Clone, Copy, Debug)]
pub struct Link {
    pub to: Site,
    pub free_bps: u64,
    pub cost: u64,
    pub encrypted: bool,
}

/// Complete grant-specific snapshot, including all currently authorized
/// outgoing links. Ingress and egress are separate residual budgets.
#[derive(Clone, Debug)]
pub struct Report {
    pub site: Site,
    pub grant: u64,
    pub revision: u64,
    pub observed_ms: u64,
    pub expires_ms: u64,
    pub ingress_bps: u64,
    pub egress_bps: u64,
    pub publish: bool,
    pub relay: bool,
    pub view: bool,
    /// Can forward the original ciphertext without terminating encryption.
    pub opaque_forward: bool,
    pub links: Vec<Link>,
}

#[derive(Clone, Copy, Debug)]
pub struct Request {
    pub source: Site,
    pub grant: u64,
    pub now_ms: u64,
    pub max_age_ms: u64,
    pub bps: u64,
    /// All links require encryption. Additionally forbid decrypting relays.
    pub end_to_end: bool,
}

impl Request {
    fn current(self, r: &Report) -> bool {
        self.bps > 0
            && r.grant == self.grant
            && r.observed_ms <= self.now_ms
            && self.now_ms - r.observed_ms <= self.max_age_ms
            && self.now_ms < r.expires_ms
    }

    fn sends(self, r: &Report) -> bool {
        r.egress_bps >= self.bps
            && if r.site == self.source {
                r.publish
            } else {
                r.relay && (!self.end_to_end || r.opaque_forward)
            }
    }

    fn usable(self, link: &Link) -> bool {
        link.encrypted && link.free_bps >= self.bps
    }
}

/// First-picture fast path using just the two live endpoint reports. No
/// registry synchronization, relay discovery or optimization is required.
pub fn direct_ready(q: Request, source: &Report, viewer: &Report) -> Option<Link> {
    if source.site != q.source
        || viewer.site == q.source
        || !q.current(source)
        || !q.current(viewer)
        || !q.sends(source)
        || !viewer.view
        || viewer.ingress_bps < q.bps
    {
        return None;
    }
    source
        .links
        .iter()
        .filter(|l| l.to == viewer.site && q.usable(l))
        .min_by_key(|l| l.cost)
        .copied()
}

#[derive(Default)]
pub struct Registry {
    // Preserve high-water marks on withdrawal to reject delayed gossip.
    entries: BTreeMap<(u64, Site), (u64, Option<Report>)>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Tree {
    /// Child -> parent. Each edge carries one stream, regardless of fanout.
    pub parent: BTreeMap<Site, Site>,
    pub delivered: BTreeSet<Site>,
    pub unavailable: BTreeSet<Site>,
    pub cost: u128,
}

#[derive(Default, Debug)]
pub struct Failures {
    pub sites: BTreeSet<Site>,
    pub links: BTreeSet<(Site, Site)>,
}

impl Registry {
    /// Recheck the complete path immediately before dispatch. A retained tree
    /// is never proof of current authority. Caller serializes report changes
    /// with sends and owns reservations for the selected tree.
    pub fn permits(&self, q: Request, tree: &Tree, viewer: Site, down: &Failures) -> bool {
        let current = |site| {
            self.entries
                .get(&(q.grant, site))
                .and_then(|(_, r)| r.as_ref())
                .filter(|r| q.current(r) && !down.sites.contains(&site))
        };
        if !tree.delivered.contains(&viewer)
            || viewer == q.source
            || !current(viewer).is_some_and(|r| r.view)
        {
            return false;
        }
        let mut child = viewer;
        for _ in 0..tree.parent.len() {
            let Some(&parent) = tree.parent.get(&child) else {
                return false;
            };
            if down.links.contains(&(parent, child))
                || !current(child).is_some_and(|r| r.ingress_bps >= q.bps)
            {
                return false;
            }
            let Some(sender) = current(parent) else {
                return false;
            };
            if !q.sends(sender) || !sender.links.iter().any(|l| l.to == child && q.usable(l)) {
                return false;
            }
            if parent == q.source {
                return true;
            }
            child = parent;
        }
        false
    }

    /// Revisions increase per (grant, site), including across restarts.
    pub fn update(&mut self, r: Report) -> bool {
        self.replace((r.grant, r.site), r.revision, Some(r))
    }

    pub fn withdraw(&mut self, grant: u64, site: Site, revision: u64) -> bool {
        self.replace((grant, site), revision, None)
    }

    fn replace(&mut self, key: (u64, Site), revision: u64, report: Option<Report>) -> bool {
        if self.entries.get(&key).is_some_and(|(v, _)| *v >= revision) {
            return false;
        }
        self.entries.insert(key, (revision, report));
        true
    }

    pub fn plan(&self, q: Request, viewers: &[Site]) -> Tree {
        self.failover(q, viewers, &Failures::default())
    }

    /// Rebuild against current authority and residual budgets excluding the
    /// failed resources. Budgets must include capacity released by the old tree.
    /// Greedy admission in viewer order; no global optimality guarantee.
    pub fn failover(&self, q: Request, viewers: &[Site], down: &Failures) -> Tree {
        let sites: BTreeMap<_, _> = self
            .entries
            .range((q.grant, Site::MIN)..=(q.grant, Site::MAX))
            .filter_map(|(_, (_, r))| r.as_ref())
            .filter(|r| q.current(r) && !down.sites.contains(&r.site))
            .map(|r| (r.site, r))
            .collect();
        let mut incoming = BTreeMap::<Site, Vec<(Site, u64)>>::new();
        let mut slots = BTreeMap::new();
        for (&from, r) in &sites {
            if !q.sends(r) {
                continue;
            }
            slots.insert(from, r.egress_bps / q.bps);
            for l in &r.links {
                if q.usable(l)
                    && !down.links.contains(&(from, l.to))
                    && sites.get(&l.to).is_some_and(|d| d.ingress_bps >= q.bps)
                {
                    incoming.entry(l.to).or_default().push((from, l.cost));
                }
            }
        }

        let mut tree = Tree::default();
        for &viewer in viewers {
            if viewer != q.source
                && sites.get(&viewer).is_some_and(|r| r.view)
                && tree.attach(q.source, viewer, &incoming, &mut slots)
            {
                tree.delivered.insert(viewer);
            } else {
                tree.unavailable.insert(viewer);
            }
        }
        tree
    }
}

impl Tree {
    /// Reverse Dijkstra stops at the cheapest attachment to the existing
    /// tree. Only commit slots after finding a complete path. A saturated
    /// branch can still feed its existing children, but cannot add another.
    fn attach(
        &mut self,
        source: Site,
        viewer: Site,
        incoming: &BTreeMap<Site, Vec<(Site, u64)>>,
        slots: &mut BTreeMap<Site, u64>,
    ) -> bool {
        let mut queue = BinaryHeap::from([Reverse((0u128, viewer))]);
        let mut best = BTreeMap::from([(viewer, (0u128, viewer))]);
        while let Some(Reverse((cost, mut node))) = queue.pop() {
            if cost != best[&node].0 {
                continue;
            }
            if node == source || self.parent.contains_key(&node) {
                self.cost += cost;
                while node != viewer {
                    let child = best[&node].1;
                    *slots.get_mut(&node).expect("eligible sender") -= 1;
                    self.parent.insert(child, node);
                    node = child;
                }
                return true;
            }
            for &(from, price) in incoming.get(&node).into_iter().flatten() {
                let next = cost + u128::from(price);
                if slots[&from] == 0 || best.get(&from).is_some_and(|b| b.0 <= next) {
                    continue;
                }
                best.insert(from, (next, node));
                queue.push(Reverse((next, from)));
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const Q: Request = Request {
        source: 1,
        grant: 7,
        now_ms: 100,
        max_age_ms: 10,
        bps: 10,
        end_to_end: true,
    };

    fn report(site: Site, links: &[(Site, u64)]) -> Report {
        Report {
            site,
            grant: Q.grant,
            revision: 1,
            observed_ms: 90,
            expires_ms: 110,
            ingress_bps: 10,
            egress_bps: 20,
            publish: site == 1,
            relay: !links.is_empty(),
            view: site >= 4,
            opaque_forward: true,
            links: links
                .iter()
                .map(|&(to, cost)| Link {
                    to,
                    cost,
                    free_bps: 10,
                    encrypted: true,
                })
                .collect(),
        }
    }

    fn registry(reports: &[Report]) -> Registry {
        let mut reg = Registry::default();
        for r in reports {
            assert!(reg.update(r.clone()));
        }
        reg
    }

    #[test]
    fn old_tree_cannot_authorize_after_withdrawal_or_expiry() {
        let mut reg = registry(&[report(1, &[(2, 1)]), report(2, &[(4, 1)]), report(4, &[])]);
        let tree = reg.plan(Q, &[4]);
        let mut down = Failures::default();
        assert!(reg.permits(Q, &tree, 4, &down));
        assert!(!reg.permits(Request { now_ms: 110, ..Q }, &tree, 4, &down));
        down.links.insert((1, 2));
        assert!(!reg.permits(Q, &tree, 4, &down));
        down.links.clear();
        assert!(reg.withdraw(Q.grant, 2, 2));
        assert!(!reg.permits(Q, &tree, 4, &down));
    }

    #[test]
    fn ready_before_discovery_and_after_relay_loss() {
        let source = report(1, &[(2, 1), (4, 9)]);
        let viewer = report(4, &[]);
        assert_eq!(direct_ready(Q, &source, &viewer).unwrap().cost, 9);
        let reg = registry(&[source, report(2, &[(3, 1)]), report(3, &[(4, 2)]), viewer]);
        assert_eq!(reg.plan(Q, &[4]).cost, 4);
        let mut down = Failures::default();
        down.sites.insert(3);
        assert_eq!(
            reg.failover(Q, &[4], &down).parent,
            BTreeMap::from([(4, 1)])
        );
        down.links.insert((1, 4));
        assert!(reg.failover(Q, &[4], &down).unavailable.contains(&4));
        down.sites.clear();
        assert_eq!(reg.failover(Q, &[4], &down).cost, 4);
    }

    #[test]
    fn shared_trunk_charged_once_with_cycles_and_saturation() {
        let mut source = report(1, &[(2, 1)]);
        source.egress_bps = 10;
        let reg = registry(&[
            source,
            report(2, &[(3, 0)]),
            report(3, &[(2, 0), (4, 2), (5, 2), (6, 2)]),
            report(4, &[]),
            report(5, &[]),
            report(6, &[]),
        ]);
        let tree = reg.plan(Q, &[4, 4, 5, 6]);
        assert_eq!(
            tree.parent,
            BTreeMap::from([(2, 1), (3, 2), (4, 3), (5, 3)])
        );
        assert_eq!(tree.cost, 5);
        assert_eq!(tree.delivered, BTreeSet::from([4, 5]));
        assert_eq!(tree.unavailable, BTreeSet::from([6]));
    }

    #[test]
    fn withdrawal_and_reordering_cannot_resurrect_authority() {
        let viewer = report(4, &[]);
        let mut reg = registry(&[report(1, &[(4, 1)]), viewer.clone()]);
        assert!(!reg.withdraw(7, 4, 1));
        assert!(reg.withdraw(7, 4, 2));
        assert!(!reg.update(viewer.clone()));
        assert!(reg.update(Report {
            grant: 8,
            ..viewer.clone()
        }));
        assert!(reg.plan(Q, &[4]).delivered.is_empty());
        assert!(reg.update(Report {
            revision: 3,
            ..viewer
        }));
        assert_eq!(reg.plan(Q, &[4]).cost, 1);
    }

    #[test]
    fn direct_and_planned_paths_enforce_the_same_limits() {
        let s = report(1, &[(4, 1)]);
        let v = report(4, &[]);
        let reject = |q, a: Report, b: Report| {
            assert!(direct_ready(q, &a, &b).is_none());
            assert!(registry(&[a, b]).plan(q, &[4]).unavailable.contains(&4));
        };
        reject(Request { bps: 0, ..Q }, s.clone(), v.clone());
        reject(
            Q,
            Report {
                publish: false,
                ..s.clone()
            },
            v.clone(),
        );
        reject(
            Q,
            Report {
                egress_bps: 9,
                ..s.clone()
            },
            v.clone(),
        );
        for viewer in [
            Report {
                view: false,
                ..v.clone()
            },
            Report {
                ingress_bps: 9,
                ..v.clone()
            },
            Report {
                observed_ms: 89,
                ..v.clone()
            },
            Report {
                observed_ms: 101,
                ..v.clone()
            },
            Report {
                expires_ms: 100,
                ..v.clone()
            },
            Report {
                grant: 0,
                ..v.clone()
            },
        ] {
            reject(Q, s.clone(), viewer);
        }
        let mut bad = s.clone();
        bad.links[0].free_bps = 9;
        reject(Q, bad, v.clone());
        let mut clear = s;
        clear.links[0].encrypted = false;
        reject(
            Request {
                end_to_end: false,
                ..Q
            },
            clear,
            v,
        );
    }

    #[test]
    fn relay_policy_and_full_width_costs() {
        let mut relay = report(2, &[(4, u64::MAX)]);
        relay.opaque_forward = false;
        let mut reg = registry(&[report(1, &[(2, 3)]), relay.clone(), report(4, &[])]);
        assert!(reg.plan(Q, &[4]).parent.is_empty());
        let hop = Request {
            end_to_end: false,
            ..Q
        };
        assert_eq!(reg.plan(hop, &[4]).cost, u128::from(u64::MAX) + 3);
        assert!(reg.update(Report {
            revision: 2,
            relay: false,
            ..relay
        }));
        assert!(reg.plan(hop, &[4]).parent.is_empty());
    }

    #[test]
    fn regional_fanout_rebuilds_via_standby() {
        let mut reg = Registry::default();
        let mut source = report(1, &[(2, 1), (3, 2)]);
        source.egress_bps = Q.bps;
        reg.update(source);
        let regions: Vec<_> = (10..26).map(|r| (r, 1)).collect();
        for hub in [2, 3] {
            reg.update(Report {
                egress_bps: 160,
                ..report(hub, &regions)
            });
        }
        let mut viewers = vec![];
        for (region, _) in regions {
            let mut edges = vec![];
            for id in region * 100..region * 100 + 64 {
                viewers.push(id);
                edges.push((id, 1));
                reg.update(report(id, &[]));
            }
            reg.update(Report {
                view: false,
                egress_bps: 640,
                ..report(region, &edges)
            });
        }
        let mut down = Failures::default();
        for hub in [2, 3] {
            let tree = reg.failover(Q, &viewers, &down);
            assert_eq!(tree.delivered.len(), 1024);
            assert_eq!(tree.parent.len(), 1041);
            assert_eq!(tree.parent[&hub], 1);
            assert_eq!(tree.cost, 1040 + u128::from(hub - 1));
            down.sites.insert(hub);
        }
    }
}
