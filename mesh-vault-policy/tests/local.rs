use mesh_vault_policy::{
    fixture::Scenario,
    local::{Nodes, Witness},
    Change::*,
    Error::*,
    Outcome::*,
};
use std::{fs, path::Path};

fn nodes(root: &Path) -> Nodes {
    Nodes::new(root.join("writer"), root.join("replica"))
}

#[test]
fn acknowledgement_requires_durable_delivery_and_survives_later_commits() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let mut s = Scenario::service();
    let mut memory = provision(&mut s, root);
    let (p, c) = (&s.policy, s.context);
    let delete = s.commit(1, Delete(9));
    let n = nodes(root);
    n.append(p, c, delete, &mut memory).unwrap();
    n.replicate_next(p, c, &mut memory).unwrap();
    assert_eq!(
        n.acknowledge_deletion(p, c, delete, &mut memory),
        Err(RecoveryRequired)
    );

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let trusted = root.join("trusted");
    let n = nodes(root);
    let mut w = n.provision_trusted(p, c, 1, &trusted).unwrap();
    let writer = root.join("writer/metadata-v1.json");
    let replica = root.join("replica/metadata-v1.json");
    let before_delivery = fs::read(&replica).unwrap();
    n.append(p, c, delete, &mut w).unwrap();
    assert_eq!(n.acknowledge_deletion(p, c, delete, &mut w), Err(Gap));
    n.replicate_next(p, c, &mut w).unwrap();
    let delivered = fs::read(&replica).unwrap();
    fs::write(&replica, before_delivery).unwrap();
    assert_eq!(n.acknowledge_deletion(p, c, delete, &mut w), Err(Rollback));
    fs::write(&replica, delivered).unwrap();
    let before_ack = fs::read(&writer).unwrap();
    let mut stale = n.open_trusted(&trusted).unwrap();
    assert_eq!(n.deletion_acknowledged(p, c, delete, &w), Ok(false));
    assert_eq!(n.acknowledge_deletion(p, c, delete, &mut w), Ok(Applied));
    assert_eq!(
        n.acknowledge_deletion(p, c, delete, &mut stale),
        Err(Rollback)
    );
    let after_ack = fs::read(&writer).unwrap();
    fs::write(&writer, before_ack).unwrap();
    assert_eq!(n.deletion_acknowledged(p, c, delete, &w), Err(Rollback));
    fs::write(&writer, after_ack).unwrap();
    let second = s.commit(2, Delete(10));
    n.append(p, c, second, &mut w).unwrap();
    n.replicate_next(p, c, &mut w).unwrap();
    drop(w);
    let mut w = nodes(root).open_trusted(trusted).unwrap();
    assert_eq!(n.deletion_acknowledged(p, c, delete, &w), Ok(true));
    assert_eq!(n.deletion_acknowledged(p, c, second, &w), Ok(false));
    assert_eq!(n.acknowledge_deletion(p, c, delete, &mut w), Ok(Duplicate));
    assert_eq!(n.append(p, c, s.commit(3, Put(9)), &mut w), Err(Tombstoned));
}

#[test]
fn acknowledgements_recheck_identity_commit_epoch_and_approval() {
    let tmp = tempfile::tempdir().unwrap();
    let n = nodes(tmp.path());
    let mut s = Scenario::personal();
    s.policy.approve_replica(2).unwrap();
    let (p, c) = (&s.policy, s.context);
    let mut w = n
        .provision_trusted(p, c, 2, tmp.path().join("trusted"))
        .unwrap();
    let delete = s.commit(1, Delete(9));
    n.append(p, c, delete, &mut w).unwrap();
    let mut changed = c;
    changed.identity.as_mut().unwrap().generation += 1;
    assert_eq!(n.replicate_next(p, changed, &mut w), Err(Denied));
    n.replicate_next(p, c, &mut w).unwrap();
    let mut wrong_scope = delete;
    wrong_scope.scope.vault += 1;
    let mut stale = delete;
    stale.epoch -= 1;
    for (bad, error) in [
        (wrong_scope, Denied),
        (stale, StaleEpoch),
        (s.commit(1, Put(9)), Conflict),
        (s.commit(1, Delete(8)), Conflict),
        (s.commit(0, Delete(9)), Conflict),
        (s.commit(2, Delete(9)), Conflict),
    ] {
        assert_eq!(n.acknowledge_deletion(p, c, bad, &mut w), Err(error));
    }
    let mut other = c;
    other.identity.as_mut().unwrap().principal = mesh_vault_policy::Principal::User(8);
    for invalid in [changed, other] {
        assert_eq!(
            n.acknowledge_deletion(p, invalid, delete, &mut w),
            Err(Denied)
        );
    }
    assert_eq!(n.deletion_acknowledged(p, c, delete, &w), Ok(false));
    n.acknowledge_deletion(p, c, delete, &mut w).unwrap();
    assert_eq!(n.deletion_acknowledged(p, changed, delete, &w), Err(Denied));
    let unapproved = Scenario::personal();
    assert_eq!(
        n.deletion_acknowledged(&unapproved.policy, c, delete, &w),
        Err(Denied)
    );
    s.policy.revoke(77).unwrap();
    assert_eq!(
        n.acknowledge_deletion(&s.policy, c, delete, &mut w),
        Err(StaleEpoch)
    );
    assert_eq!(
        n.deletion_acknowledged(&s.policy, c, delete, &w),
        Err(StaleEpoch)
    );
    let relabeled = s.commit(1, Delete(9));
    assert_eq!(
        n.acknowledge_deletion(&s.policy, c, relabeled, &mut w),
        Err(Conflict)
    );
    s.policy.revoke(2).unwrap();
    assert_eq!(
        n.acknowledge_deletion(&s.policy, c, delete, &mut w),
        Err(Denied)
    );
    assert_eq!(
        n.deletion_acknowledged(&s.policy, c, delete, &w),
        Err(Denied)
    );
}

#[test]
fn durable_trust_is_explicit_path_bound_and_rechecked() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let dir = root.join("trusted");
    let n = nodes(root);
    let mut s = Scenario::service();
    let device = s.grant.subject.device;
    assert!(n.open_trusted(&dir).is_err());
    assert!(n
        .provision_trusted(&s.policy, s.context, device, &dir)
        .is_err());
    assert!(!dir.exists());
    s.policy.approve_replica(device).unwrap();
    let (p, c) = (&s.policy, s.context);
    assert!(n
        .provision_trusted(p, c, device, root.join("writer"))
        .is_err());
    let mut w = n.provision_trusted(p, c, device, &dir).unwrap();
    let mut stale = n.open_trusted(&dir).unwrap();
    let other = root.join("other");
    fs::create_dir(&other).unwrap();
    let file = dir.join("metadata-v1.json");
    fs::copy(&file, other.join("metadata-v1.json")).unwrap();
    assert!(n.open_trusted(other).is_err());
    assert!(Nodes::new(root.join("replica"), root.join("writer"))
        .open_trusted(&dir)
        .is_err());
    n.append(p, c, s.commit(1, Put(9)), &mut w).unwrap();
    assert_eq!(n.replicate_next(p, c, &mut stale), Err(Rollback));
    fs::remove_file(file).unwrap();
    assert_eq!(n.replicate_next(p, c, &mut w), Err(RecoveryRequired));
    assert_eq!(
        n.append(p, c, s.commit(2, Put(8)), &mut w),
        Err(RecoveryRequired)
    );
    assert!(matches!(n.restart(p, c, &w), Err(RecoveryRequired)));
}

fn provision(s: &mut Scenario, root: &Path) -> Witness {
    let device = s.grant.subject.device;
    s.policy.approve_replica(device).unwrap();
    let mut w = Witness::default();
    nodes(root)
        .provision(&s.policy, s.context, device, &mut w)
        .unwrap();
    w
}

#[test]
fn restart_between_each_delivery_in_both_directions() {
    for mut s in [Scenario::personal(), Scenario::service()] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let mut w = provision(&mut s, root);
        s.context.unlocked = false;
        let append = |w: &mut Witness, n, change| {
            nodes(root).append(&s.policy, s.context, s.commit(n, change), w)
        };
        assert_eq!(append(&mut w, 2, Put(9)), Err(Gap));
        assert_eq!(append(&mut w, 1, Put(9)), Ok(Applied));
        assert_eq!(append(&mut w, 1, Put(9)), Ok(Duplicate));
        assert_eq!(append(&mut w, 1, Put(8)), Err(Conflict));
        assert_eq!(append(&mut w, 2, Delete(9)), Ok(Applied));
        assert_eq!(append(&mut w, 3, Put(9)), Err(Tombstoned));
        for delivered in 0..=2 {
            let (head, replica) = nodes(root).restart(&s.policy, s.context, &w).unwrap();
            assert_eq!(
                (head, replica.sequence(), replica.tombstoned(9)),
                (2, delivered, delivered == 2)
            );
            assert_eq!(
                nodes(root).replicate_next(&s.policy, s.context, &mut w),
                Ok((delivered < 2).then_some(delivered + 1))
            );
        }
    }
}

#[test]
fn reject_missing_stale_conflicting_and_interrupted_state_on_either_node() {
    for role in ["writer", "replica"] {
        let tmp = tempfile::tempdir().unwrap();
        let mut s = Scenario::personal();
        let mut w = provision(&mut s, tmp.path());
        let n = nodes(tmp.path());
        let dir = tmp.path().join(role);
        let file = dir.join("metadata-v1.json");
        let old = fs::read(&file).unwrap();
        n.append(&s.policy, s.context, s.commit(1, Delete(9)), &mut w)
            .unwrap();
        n.replicate_next(&s.policy, s.context, &mut w).unwrap();
        let current = fs::read_to_string(&file).unwrap();
        assert!(matches!(
            n.restart(&s.policy, s.context, &Witness::default()),
            Err(RecoveryRequired)
        ));
        assert_eq!(
            n.provision(&s.policy, s.context, 2, &mut Witness::default()),
            Err(RecoveryRequired)
        );
        for bad in [
            old,
            current.replace("Delete", "Put").into_bytes(),
            b"{".to_vec(),
        ] {
            fs::write(&file, bad).unwrap();
            assert_eq!(
                n.replicate_next(&s.policy, s.context, &mut w),
                Err(Rollback)
            );
        }
        fs::remove_file(&file).unwrap();
        assert_eq!(
            n.append(&s.policy, s.context, s.commit(2, Put(8)), &mut w),
            Err(RecoveryRequired)
        );
        fs::write(&file, current).unwrap();
        fs::write(dir.join("pending"), b"partial").unwrap();
        assert!(matches!(
            n.restart(&s.policy, s.context, &w),
            Err(RecoveryRequired)
        ));
    }
}

#[test]
fn queued_changes_require_live_approval_and_current_epoch() {
    let tmp = tempfile::tempdir().unwrap();
    let mut s = Scenario::personal();
    let mut w = provision(&mut s, tmp.path());
    let n = nodes(tmp.path());
    n.append(&s.policy, s.context, s.commit(1, Put(9)), &mut w)
        .unwrap();
    let mut disconnected = s.context;
    disconnected.serving_authority = None;
    assert_eq!(
        n.replicate_next(&s.policy, disconnected, &mut w),
        Err(Unavailable)
    );
    assert!(matches!(
        n.restart(&s.policy, disconnected, &w),
        Err(Unavailable)
    ));
    s.policy.revoke(77).unwrap();
    assert_eq!(
        n.append(&s.policy, s.context, s.commit(2, Put(10)), &mut w),
        Err(StaleEpoch)
    );
    assert_eq!(n.restart(&s.policy, s.context, &w).unwrap().0, 1);
    assert_eq!(
        n.replicate_next(&s.policy, s.context, &mut w),
        Err(StaleEpoch)
    );
    assert_eq!(n.restart(&s.policy, s.context, &w).unwrap().1.sequence(), 0);
    s.policy.revoke(2).unwrap();
    assert_eq!(n.replicate_next(&s.policy, s.context, &mut w), Err(Denied));
    assert!(matches!(n.restart(&s.policy, s.context, &w), Err(Denied)));
}
