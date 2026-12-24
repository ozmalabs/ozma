//! Reusable two-node scenarios. Swap the writer and client roles for service use.
use super::*;

pub struct Scenario {
    pub policy: Policy,
    pub context: Context,
    pub request: Request,
    pub grant: Delegation,
}

impl Scenario {
    pub fn personal() -> Self {
        Self::new(Custody::Personal)
    }
    pub fn service() -> Self {
        Self::new(Custody::Service)
    }

    pub fn registration(custody: Custody) -> Registration {
        let (vault, authority, operation) = match custody {
            Custody::Personal => (10, 1, Operation::Use),
            Custody::Service => (20, 2, Operation::Delegate),
        };
        Registration {
            scope: Scope {
                mesh: 100,
                tenant: 200,
                vault,
                authority,
            },
            custody,
            operations: [operation, Operation::Replicate].into(),
            evidence_version: 1,
            epoch: 3,
            expires: 100,
            discoverable: false,
        }
    }

    fn new(custody: Custody) -> Self {
        let registration = Self::registration(custody);
        let scope = registration.scope;
        let (device, principal, operation) = match custody {
            Custody::Personal => (2, Principal::User(7), Operation::Use),
            Custody::Service => (1, Principal::Workload(8), Operation::Delegate),
        };
        let subject = Identity {
            mesh: scope.mesh,
            tenant: scope.tenant,
            device,
            principal,
            generation: 1,
        };
        let context = Context {
            identity: Some(subject),
            serving_authority: Some(scope.authority),
            now: 10,
            unlocked: true,
        };
        let request = Request {
            scope,
            item: 11,
            revision: 1,
            operation,
            purpose: 9,
            audience: 22,
            destination_generation: 4,
        };
        let grant = Delegation {
            subject,
            request,
            epoch: registration.epoch,
            expires: 50,
        };
        let mut policy = Policy::new(registration);
        policy.enroll(device).unwrap();
        Self {
            policy,
            context,
            request,
            grant,
        }
    }

    pub fn decide(&self) -> Result<Operation> {
        self.policy
            .capability(self.context, self.request, Some(self.grant))
    }

    pub fn approve_and_provision(&mut self) -> Result<Replica> {
        let device = self.grant.subject.device;
        self.policy.approve_replica(device)?;
        Replica::provision(&self.policy, self.context, device)
    }

    pub fn commit(&self, sequence: u64, change: Change) -> Commit {
        Commit {
            scope: self.request.scope,
            epoch: self.policy.epoch(),
            sequence,
            change,
        }
    }
}
