#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};

pub mod controller;
pub mod fixture;
pub mod local;
pub mod recovery;

pub type Id = u64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Scope {
    pub mesh: Id,
    pub tenant: Id,
    pub vault: Id,
    pub authority: Id,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Custody {
    Personal,
    Service,
}

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub enum Operation {
    Use,
    Delegate,
    Replicate,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Registration {
    pub scope: Scope,
    pub custody: Custody,
    pub operations: BTreeSet<Operation>,
    pub evidence_version: u32,
    pub epoch: u64,
    pub expires: u64,
    pub discoverable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Principal {
    User(Id),
    Workload(Id),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Identity {
    pub mesh: Id,
    pub tenant: Id,
    pub device: Id,
    pub principal: Principal,
    pub generation: u64,
}

/// Observations from trusted verifiers at decision time.
#[derive(Clone, Copy, Debug)]
pub struct Context {
    pub identity: Option<Identity>,
    pub serving_authority: Option<Id>,
    pub now: u64,
    pub unlocked: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Request {
    pub scope: Scope,
    pub item: Id,
    pub revision: u64,
    pub operation: Operation,
    pub purpose: Id,
    pub audience: Id,
    pub destination_generation: u64,
}

/// Already validated by the named authority, including item ACL and consent.
#[derive(Clone, Copy, Debug)]
pub struct Delegation {
    pub subject: Identity,
    pub request: Request,
    pub epoch: u64,
    pub expires: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Denied,
    Unavailable,
    Expired,
    Unsupported,
    Locked,
    StaleEpoch,
    Conflict,
    Gap,
    Rollback,
    RecoveryRequired,
    Tombstoned,
    Exhausted,
}

type Result<T> = std::result::Result<T, Error>;

/// One provisioned vault. The trusted controller owns all administrative calls.
pub struct Policy {
    registration: Registration,
    enrolled: BTreeSet<Id>,
    replicas: BTreeSet<Id>,
    removed: BTreeSet<Id>,
}

impl Policy {
    pub fn new(registration: Registration) -> Self {
        Self {
            registration,
            enrolled: BTreeSet::new(),
            replicas: BTreeSet::new(),
            removed: BTreeSet::new(),
        }
    }

    pub fn epoch(&self) -> u64 {
        self.registration.epoch
    }

    pub fn enroll(&mut self, device: Id) -> Result<()> {
        if self.removed.contains(&device) {
            return Err(Error::Denied);
        }
        self.enrolled.insert(device);
        Ok(())
    }

    pub fn approve_replica(&mut self, device: Id) -> Result<()> {
        if !self.enrolled.contains(&device) || device == self.registration.scope.authority {
            return Err(Error::Denied);
        }
        self.supports(Operation::Replicate)?;
        self.replicas.insert(device);
        Ok(())
    }

    pub fn revoke(&mut self, device: Id) -> Result<()> {
        let next = self.epoch().checked_add(1).ok_or(Error::Exhausted)?;
        self.removed.insert(device);
        self.enrolled.remove(&device);
        self.replicas.remove(&device);
        self.registration.epoch = next;
        Ok(())
    }

    fn identify(&self, context: Context) -> Result<Identity> {
        let identity = context.identity.ok_or(Error::Denied)?;
        let r = &self.registration;
        if identity.mesh != r.scope.mesh
            || identity.tenant != r.scope.tenant
            || !self.enrolled.contains(&identity.device)
            || !matches!(
                (r.custody, identity.principal),
                (Custody::Personal, Principal::User(_))
                    | (Custody::Service, Principal::Workload(_))
            )
        {
            return Err(Error::Denied);
        }
        Ok(identity)
    }

    fn current(&self, context: Context, epoch: u64) -> Result<()> {
        let r = &self.registration;
        if context.serving_authority != Some(r.scope.authority)
            || self.removed.contains(&r.scope.authority)
        {
            return Err(Error::Unavailable);
        }
        if context.now >= r.expires {
            return Err(Error::Expired);
        }
        if epoch != r.epoch {
            return Err(Error::StaleEpoch);
        }
        if r.evidence_version != 1 {
            return Err(Error::Unsupported);
        }
        Ok(())
    }

    fn supports(&self, operation: Operation) -> Result<()> {
        self.registration
            .operations
            .contains(&operation)
            .then_some(())
            .ok_or(Error::Unsupported)
    }

    /// Publish only a scope, never the full registration or inventory.
    pub fn discover(&self, context: Context) -> Option<Scope> {
        self.identify(context).ok()?;
        self.current(context, self.epoch()).ok()?;
        self.registration
            .discoverable
            .then_some(self.registration.scope)
    }

    /// One operation visible under this exact delegation. No use or lease is issued.
    pub fn capability(
        &self,
        context: Context,
        request: Request,
        grant: Option<Delegation>,
    ) -> Result<Operation> {
        let identity = self.identify(context)?;
        let grant = grant.ok_or(Error::Denied)?;
        if grant.subject != identity
            || grant.request != request
            || request.scope != self.registration.scope
            || request.operation == Operation::Replicate
        {
            return Err(Error::Denied);
        }
        self.current(context, grant.epoch)?;
        if context.now >= grant.expires {
            return Err(Error::Expired);
        }
        self.supports(request.operation)?;
        if !context.unlocked {
            return Err(Error::Locked);
        }
        Ok(request.operation)
    }

    fn replica_access(
        &self,
        context: Context,
        destination: Id,
        scope: Scope,
        epoch: u64,
    ) -> Result<()> {
        let peer = context.identity.ok_or(Error::Denied)?;
        if scope != self.registration.scope
            || peer.mesh != scope.mesh
            || peer.tenant != scope.tenant
            || peer.device != destination
            || !self.replicas.contains(&destination)
        {
            return Err(Error::Denied);
        }
        self.current(context, epoch)?;
        self.supports(Operation::Replicate)
    }
}

#[test]
fn exhausted_epoch_leaves_policy_unchanged() {
    let mut s = fixture::Scenario::personal();
    s.policy.approve_replica(2).unwrap();
    s.policy.registration.epoch = u64::MAX;
    assert_eq!(s.policy.revoke(2), Err(Error::Exhausted));
    assert!(s.policy.enrolled.contains(&2));
    assert!(s.policy.replicas.contains(&2));
    assert!(!s.policy.removed.contains(&2));
    assert_eq!(s.policy.epoch(), u64::MAX);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Change {
    Put(Id),
    Delete(Id),
}

/// Authenticated writer metadata. Revision is the sequence of the last change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Commit {
    pub scope: Scope,
    pub epoch: u64,
    pub sequence: u64,
    pub change: Change,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Applied,
    Duplicate,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Snapshot {
    scope: Scope,
    destination: Id,
    head: Option<Commit>,
    items: BTreeMap<Id, (u64, bool)>,
}

/// Independent full-state witness in lieu of any cryptographic format.
pub struct Checkpoint(Snapshot);

pub struct Replica(Snapshot);

impl Replica {
    /// Trusted first provisioning only; never use this as a restore fallback.
    pub fn provision(policy: &Policy, context: Context, destination: Id) -> Result<Self> {
        let scope = policy.registration.scope;
        policy.replica_access(context, destination, scope, policy.epoch())?;
        Ok(Self(Snapshot {
            scope,
            destination,
            head: None,
            items: BTreeMap::new(),
        }))
    }

    pub fn snapshot(&self) -> Snapshot {
        self.0.clone()
    }
    pub fn checkpoint(&self) -> Checkpoint {
        Checkpoint(self.snapshot())
    }
    pub fn sequence(&self) -> u64 {
        self.0.head.map_or(0, |c| c.sequence)
    }
    pub fn tombstoned(&self, item: Id) -> bool {
        matches!(self.0.items.get(&item), Some((_, true)))
    }

    pub fn restore(
        policy: &Policy,
        context: Context,
        snapshot: Snapshot,
        trusted: Option<&Checkpoint>,
    ) -> Result<Self> {
        policy.replica_access(
            context,
            snapshot.destination,
            snapshot.scope,
            policy.epoch(),
        )?;
        let witness = trusted.ok_or(Error::RecoveryRequired)?;
        if witness.0 != snapshot {
            return Err(Error::Rollback);
        }
        if snapshot.head.is_some_and(|c| c.epoch > policy.epoch()) {
            return Err(Error::StaleEpoch);
        }
        Ok(Self(snapshot))
    }

    pub fn apply(&mut self, policy: &Policy, context: Context, commit: Commit) -> Result<Outcome> {
        policy.replica_access(context, self.0.destination, self.0.scope, commit.epoch)?;
        if commit.scope != self.0.scope {
            return Err(Error::Denied);
        }
        if self.0.head.is_some_and(|c| commit.epoch < c.epoch) {
            return Err(Error::StaleEpoch);
        }
        let sequence = self.sequence();
        if commit.sequence < sequence || commit.sequence == 0 {
            return Err(Error::Rollback);
        }
        if commit.sequence == sequence {
            return if self.0.head == Some(commit) {
                Ok(Outcome::Duplicate)
            } else {
                Err(Error::Conflict)
            };
        }
        if commit.sequence != sequence + 1 {
            return Err(Error::Gap);
        }
        let (item, deleted) = match commit.change {
            Change::Put(id) => (id, false),
            Change::Delete(id) => (id, true),
        };
        if self.tombstoned(item) {
            return Err(Error::Tombstoned);
        }
        self.0.items.insert(item, (commit.sequence, deleted));
        self.0.head = Some(commit);
        Ok(Outcome::Applied)
    }
}
