use mesh_vault_policy::{
    controller::{Action, PolicyStore},
    fixture::Scenario,
    local::Nodes,
    recovery::Recovery,
    Change, Commit, Context, Error, Outcome, Principal,
};
use tempfile::TempDir;

#[test]
fn same_policy_new_generation_invalidates_pending_handle() {
    use ed25519_dalek::{Signer, SigningKey};
    use mesh_vault_policy::controller::GenerationStore;
    let d = Deployment::new(Scenario::personal());
    let key = SigningKey::generate(&mut rand_core::OsRng);
    let generations = || {
        GenerationStore::new(
            d.root.path().join("generation"),
            key.verifying_key().to_bytes(),
            d.delete.scope,
        )
    };
    let sign = |msg: &[u8]| Ok(key.sign(msg).to_bytes());
    generations()
        .provision(&d.store(), &d.expected, sign)
        .unwrap();
    let open = || {
        Recovery::open_current(
            d.store(),
            d.nodes(),
            d.root.path().join("trusted"),
            generations(),
            d.context,
        )
    };
    let mut first = open().unwrap();
    first.append(d.context, d.delete).unwrap();
    // Re-approving the existing replica advances generation without changing policy bytes.
    let next = generations()
        .update(
            &d.store(),
            1,
            Action::ApproveReplica(d.context.identity.unwrap().device),
            sign,
        )
        .unwrap();
    assert_eq!(next.evidence().checkpoint, d.expected);
    assert_eq!(
        first.replicate_next(d.context),
        Err(Error::RecoveryRequired)
    );
    assert_eq!(open().unwrap().replicate_next(d.context), Ok(Some(1)));
}

#[test]
fn signed_recovery_checks_generation_before_delivery() {
    use ed25519_dalek::{Signer, SigningKey};
    use mesh_vault_policy::controller::{checkpoint_message, CheckpointPin, SignedCheckpoint};
    let d = Deployment::new(Scenario::personal());
    let key = SigningKey::generate(&mut rand_core::OsRng);
    let pin = CheckpointPin {
        public_key: key.verifying_key().to_bytes(),
        scope: d.delete.scope,
        generation: 3,
    };
    let signature = key
        .sign(&checkpoint_message(pin.scope, pin.generation, &d.expected))
        .to_bytes();
    let evidence = Some(SignedCheckpoint {
        checkpoint: &d.expected,
        signature: &signature,
    });
    let open = |pin, evidence| {
        Recovery::open_signed(
            d.store(),
            d.nodes(),
            d.root.path().join("trusted"),
            pin,
            evidence,
            d.context,
        )
    };
    assert!(open(pin, None).is_err());
    let mut writer = open(pin, evidence).unwrap();
    writer.append(d.context, d.delete).unwrap();
    drop(writer);
    assert!(open(
        CheckpointPin {
            generation: 4,
            ..pin
        },
        evidence
    )
    .is_err());
    let mut recovered = open(pin, evidence).unwrap();
    assert_eq!(recovered.replicate_next(d.context), Ok(Some(1)));
    recovered.acknowledge_deletion(d.context, d.delete).unwrap();
    assert_eq!(
        open(pin, evidence)
            .unwrap()
            .deletion_acknowledged(d.context, d.delete),
        Ok(true)
    );
}

struct Deployment {
    root: TempDir,
    expected: Vec<u8>,
    context: Context,
    delete: Commit,
}

impl Deployment {
    fn new(mut s: Scenario) -> Self {
        let device = s.grant.subject.device;
        s.policy.approve_replica(device).unwrap();
        let root = tempfile::tempdir().unwrap();
        let delete = s.commit(1, Change::Delete(9));
        let expected = PolicyStore::new(root.path().join("policy"))
            .provision(s.policy)
            .unwrap();
        let d = Self {
            root,
            expected,
            context: s.context,
            delete,
        };
        d.nodes()
            .provision_trusted(
                &d.store().restart(&d.expected).unwrap(),
                d.context,
                device,
                d.root.path().join("trusted"),
            )
            .unwrap();
        d
    }

    fn nodes(&self) -> Nodes {
        Nodes::new(
            self.root.path().join("writer"),
            self.root.path().join("replica"),
        )
    }

    fn store(&self) -> PolicyStore {
        PolicyStore::new(self.root.path().join("policy"))
    }

    fn reopen(&self) -> Result<Recovery, Error> {
        Recovery::open(
            self.store(),
            self.nodes(),
            self.root.path().join("trusted"),
            &self.expected,
            self.context,
        )
    }
}

#[test]
fn exact_ack_survives_restarts_and_supersedes_handles_at_the_same_sequence() {
    for s in [Scenario::personal(), Scenario::service()] {
        let d = Deployment::new(s);
        let (c, delete) = (d.context, d.delete);
        let mut stale = d.reopen().unwrap();
        assert_eq!(d.reopen().unwrap().append(c, delete), Ok(Outcome::Applied));
        assert_eq!(stale.replicate_next(c), Err(Error::Rollback));
        assert_eq!(
            d.reopen().unwrap().acknowledge_deletion(c, delete),
            Err(Error::Gap)
        );
        assert_eq!(d.reopen().unwrap().replicate_next(c), Ok(Some(1)));
        let mut before_ack = d.reopen().unwrap();
        assert_eq!(before_ack.deletion_acknowledged(c, delete), Ok(false));
        assert_eq!(
            d.reopen().unwrap().acknowledge_deletion(c, delete),
            Ok(Outcome::Applied)
        );
        assert_eq!(
            before_ack.deletion_acknowledged(c, delete),
            Err(Error::Rollback)
        );
        assert_eq!(
            before_ack.acknowledge_deletion(c, delete),
            Err(Error::Rollback)
        );
        let mut current = d.reopen().unwrap();
        assert_eq!(current.deletion_acknowledged(c, delete), Ok(true));
        assert_eq!(
            current.acknowledge_deletion(c, delete),
            Ok(Outcome::Duplicate)
        );
        let wrong = Commit {
            change: Change::Delete(8),
            ..delete
        };
        assert_eq!(
            current.deletion_acknowledged(c, wrong),
            Err(Error::Conflict)
        );
    }
}

#[test]
fn same_epoch_policy_change_blocks_dispatch_then_revocation_blocks_recovery() {
    let mut d = Deployment::new(Scenario::personal());
    let c = d.context;
    let mut old = d.reopen().unwrap();
    old.append(c, d.delete).unwrap();
    let next = d.store().update(&d.expected, Action::Enroll(8)).unwrap();
    assert!(matches!(d.reopen(), Err(Error::Rollback)));
    assert_eq!(old.replicate_next(c), Err(Error::Rollback));
    d.expected = next;
    let mut current = d.reopen().unwrap();
    assert_eq!(current.status(c).unwrap().1.sequence(), 0);
    current.replicate_next(c).unwrap();
    d.expected = d.store().update(&d.expected, Action::Revoke(2)).unwrap();
    assert_eq!(
        current.acknowledge_deletion(c, d.delete),
        Err(Error::Rollback)
    );
    assert!(matches!(d.reopen(), Err(Error::Denied)));
}

#[test]
fn live_context_and_pinned_identity_required_even_for_puts() {
    let mut d = Deployment::new(Scenario::personal());
    let mut handle = d.reopen().unwrap();
    let c = d.context;
    let put = Commit {
        change: Change::Put(9),
        ..d.delete
    };
    d.context.identity.as_mut().unwrap().generation += 1;
    assert!(matches!(d.reopen(), Err(Error::Denied)));
    assert_eq!(handle.append(d.context, put), Err(Error::Denied));
    handle.append(c, put).unwrap();
    let mut other = c;
    other.identity.as_mut().unwrap().principal = Principal::User(99);
    assert_eq!(handle.replicate_next(other), Err(Error::Denied));
    assert_eq!(
        handle.replicate_next(Context { now: 100, ..c }),
        Err(Error::Expired)
    );
    assert_eq!(
        handle.replicate_next(Context {
            serving_authority: None,
            ..c
        }),
        Err(Error::Unavailable)
    );
    assert_eq!(handle.replicate_next(c), Ok(Some(1)));
}
