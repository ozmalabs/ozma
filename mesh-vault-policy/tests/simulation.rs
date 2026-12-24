use mesh_vault_policy::{fixture::Scenario, Change::*, Error::*, Outcome::*, *};

#[test]
fn distinct_authorities_and_custody() {
    let personal = Scenario::personal();
    let mut service = Scenario::service();
    assert_eq!(personal.decide(), Ok(Operation::Use));
    assert_eq!(service.decide(), Ok(Operation::Delegate));
    service.context.serving_authority = personal.context.serving_authority;
    assert_eq!(service.decide(), Err(Unavailable));
    service.context.serving_authority = Some(service.request.scope.authority);
    service.grant.subject.principal = Principal::User(8);
    service.context.identity = Some(service.grant.subject);
    assert_eq!(service.decide(), Err(Denied));
    assert_eq!(
        personal
            .policy
            .capability(personal.context, service.request, Some(personal.grant)),
        Err(Denied)
    );
}

#[test]
fn identity_enrollment_and_exact_delegation_are_independent() {
    let s = Scenario::personal();
    let check = |ctx, grant| s.policy.capability(ctx, s.request, grant);
    assert_eq!(check(s.context, None), Err(Denied));
    assert_eq!(
        check(
            Context {
                identity: None,
                ..s.context
            },
            Some(s.grant)
        ),
        Err(Denied)
    );
    let id = s.grant.subject;
    for subject in [
        Identity { tenant: 999, ..id },
        Identity { mesh: 999, ..id },
        Identity { device: 999, ..id },
    ] {
        assert_eq!(
            check(
                Context {
                    identity: Some(subject),
                    ..s.context
                },
                Some(Delegation { subject, ..s.grant })
            ),
            Err(Denied)
        );
    }
    for subject in [
        Identity {
            generation: 2,
            ..id
        },
        Identity {
            principal: Principal::User(9),
            ..id
        },
    ] {
        assert_eq!(
            check(s.context, Some(Delegation { subject, ..s.grant })),
            Err(Denied)
        );
    }
    let r = s.request;
    for request in [
        Request { revision: 2, ..r },
        Request { item: 2, ..r },
        Request { purpose: 2, ..r },
        Request { audience: 2, ..r },
        Request {
            destination_generation: 2,
            ..r
        },
    ] {
        assert_eq!(
            check(s.context, Some(Delegation { request, ..s.grant })),
            Err(Denied)
        );
    }
}

#[test]
fn discovery_and_provider_capability_are_narrowed() {
    let mut s = Scenario::personal();
    assert_eq!(s.policy.discover(s.context), None);
    let mut registration = Scenario::registration(Custody::Personal);
    registration.discoverable = true;
    s.policy = Policy::new(registration.clone());
    assert_eq!(s.policy.discover(s.context), None);
    s.policy.enroll(2).unwrap();
    assert_eq!(s.policy.discover(s.context), Some(s.request.scope));
    s.request.operation = Operation::Delegate;
    s.grant.request = s.request;
    assert_eq!(s.decide(), Err(Unsupported));
    s.request.operation = Operation::Replicate;
    s.grant.request = s.request;
    assert_eq!(s.decide(), Err(Denied));
    registration.evidence_version = 2;
    let mut policy = Policy::new(registration);
    policy.enroll(2).unwrap();
    let mut s = Scenario::personal();
    s.policy = policy;
    assert_eq!(s.decide(), Err(Unsupported));
}

#[test]
fn lock_expiry_and_policy_change() {
    let mut s = Scenario::personal();
    s.context.unlocked = false;
    assert_eq!(s.decide(), Err(Locked));
    assert_eq!(s.policy.capability(s.context, s.request, None), Err(Denied));
    s.context.unlocked = true;
    s.context.now = s.grant.expires;
    assert_eq!(s.decide(), Err(Expired));
    s.grant.expires = 200;
    s.context.now = 100;
    assert_eq!(s.decide(), Err(Expired));
    s.context.now = 10;
    s.policy.enroll(3).unwrap();
    s.policy.revoke(3).unwrap();
    assert_eq!(s.decide(), Err(StaleEpoch));
}

#[test]
fn partition_and_removal_block_use_replication_and_restore() {
    let mut s = Scenario::personal();
    assert!(matches!(
        Replica::provision(&s.policy, s.context, 2),
        Err(Denied)
    ));
    let mut replica = s.approve_and_provision().unwrap();
    let checkpoint = replica.checkpoint();
    let authority = s.context.serving_authority.take();
    for expected in [Unavailable, Denied] {
        assert_eq!(s.decide(), Err(expected));
        assert_eq!(
            replica.apply(&s.policy, s.context, s.commit(1, Put(7))),
            Err(expected)
        );
        assert_eq!(
            Replica::restore(&s.policy, s.context, replica.snapshot(), Some(&checkpoint)).err(),
            Some(expected)
        );
        if expected == Unavailable {
            s.context.serving_authority = authority;
            s.policy.revoke(2).unwrap();
            s.grant.epoch = s.policy.epoch();
            assert_eq!(s.policy.enroll(2), Err(Denied));
        }
    }
    assert_eq!(replica.sequence(), 0);
}

#[test]
fn ordered_writer_and_monotone_epochs() {
    let mut s = Scenario::personal();
    let mut replica = s.approve_and_provision().unwrap();
    let first = s.commit(1, Put(1));
    let next = s.commit(2, Put(2));
    assert_eq!(replica.apply(&s.policy, s.context, next), Err(Gap));
    assert_eq!(replica.apply(&s.policy, s.context, first), Ok(Applied));
    assert_eq!(replica.apply(&s.policy, s.context, first), Ok(Duplicate));
    assert_eq!(
        replica.apply(&s.policy, s.context, s.commit(1, Delete(1))),
        Err(Conflict)
    );
    let mut foreign = next;
    foreign.scope.tenant += 1;
    assert_eq!(replica.apply(&s.policy, s.context, foreign), Err(Denied));
    s.policy.revoke(3).unwrap();
    assert_eq!(replica.apply(&s.policy, s.context, next), Err(StaleEpoch));
    assert_eq!(
        replica.apply(&s.policy, s.context, s.commit(2, Put(2))),
        Ok(Applied)
    );
    assert_eq!(
        replica.apply(&s.policy, s.context, s.commit(1, Put(1))),
        Err(Rollback)
    );
}

#[test]
fn independent_witness_blocks_missing_old_and_divergent_snapshots() {
    let mut s = Scenario::personal();
    let mut replica = s.approve_and_provision().unwrap();
    let mut fork = s.approve_and_provision().unwrap();
    let old = replica.snapshot();
    for (state, change) in [(&mut replica, Delete(1)), (&mut fork, Put(1))] {
        state
            .apply(&s.policy, s.context, s.commit(1, change))
            .unwrap();
        state
            .apply(&s.policy, s.context, s.commit(2, Put(2)))
            .unwrap();
    }
    let checkpoint = replica.checkpoint();
    let restore = |snapshot, witness| Replica::restore(&s.policy, s.context, snapshot, witness);
    assert!(matches!(
        restore(replica.snapshot(), None),
        Err(RecoveryRequired)
    ));
    for snapshot in [old, fork.snapshot()] {
        assert!(matches!(
            restore(snapshot, Some(&checkpoint)),
            Err(Rollback)
        ));
    }
    let mut restored = restore(replica.snapshot(), Some(&checkpoint)).unwrap();
    assert!(restored.tombstoned(1));
    assert_eq!(
        restored.apply(&s.policy, s.context, s.commit(3, Put(1))),
        Err(Tombstoned)
    );
    assert_eq!(restored.sequence(), 2);
}
