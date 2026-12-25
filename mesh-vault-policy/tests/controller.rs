use mesh_vault_policy::{
    controller::{Action::*, PolicyStore},
    fixture::Scenario,
    local::Nodes,
    Custody, Error, Policy, Replica,
};
use std::fs;

#[test]
fn policy_and_nodes_restart_independently() {
    for s in [Scenario::personal(), Scenario::service()] {
        let root = tempfile::tempdir().unwrap();
        let path = |name| root.path().join(name);
        let store = || PolicyStore::new(path("policy"));
        let device = s.grant.subject.device;
        let initial = store().provision(s.policy).unwrap();
        let enrolled = store().update(&initial, Enroll(99)).unwrap();
        assert!(matches!(store().restart(&initial), Err(Error::Rollback)));
        let approved = store().update(&enrolled, ApproveReplica(device)).unwrap();
        assert_eq!(
            store().update(&enrolled, Revoke(device)),
            Err(Error::Rollback)
        );
        let p = store().restart(&approved).unwrap();
        assert_eq!(
            p.capability(s.context, s.request, Some(s.grant)),
            Ok(s.request.operation)
        );
        let nodes = Nodes::new(path("writer"), path("replica"));
        nodes
            .provision_trusted(&p, s.context, device, path("witness"))
            .unwrap();
        let advanced = store().update(&approved, Revoke(98)).unwrap();
        let p = store().restart(&advanced).unwrap();
        assert_eq!(p.epoch(), s.grant.epoch + 1);
        assert_eq!(
            p.capability(s.context, s.request, Some(s.grant)),
            Err(Error::StaleEpoch)
        );
        let w = nodes.open_trusted(path("witness")).unwrap();
        nodes.restart(&p, s.context, &w).unwrap();
        let revoked = store().update(&advanced, Revoke(device)).unwrap();
        fs::write(path("external"), revoked).unwrap();
        let expected = fs::read(path("external")).unwrap();
        let p = store().restart(&expected).unwrap();
        assert_eq!(p.epoch(), s.grant.epoch + 2);
        assert_eq!(
            p.capability(s.context, s.request, Some(s.grant)),
            Err(Error::Denied)
        );
        assert!(matches!(
            nodes.restart(&p, s.context, &w),
            Err(Error::Denied)
        ));
        assert_eq!(
            store().update(&expected, Enroll(device)),
            Err(Error::Denied)
        );
        assert_eq!(
            store().update(&expected, ApproveReplica(device)),
            Err(Error::Denied)
        );
        store().update(&expected, ApproveReplica(99)).unwrap();
    }
}

#[test]
fn requires_independent_current_bytes_and_clean_directory() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("policy");
    let file = dir.join("policy-v1.json");
    let store = PolicyStore::new(&dir);
    assert!(store.restart(b"missing").is_err());
    assert!(!dir.exists());
    let old = store.provision(Scenario::personal().policy).unwrap();
    assert!(store.provision(Scenario::service().policy).is_err());
    let current = store.update(&old, Revoke(2)).unwrap();
    assert!(store.restart(&[]).is_err());
    for name in ["pending", "uncertain"] {
        fs::write(dir.join(name), []).unwrap();
        assert!(matches!(
            store.restart(&current),
            Err(Error::RecoveryRequired)
        ));
        assert_eq!(
            store.update(&current, Enroll(3)),
            Err(Error::RecoveryRequired)
        );
        fs::remove_file(dir.join(name)).unwrap();
    }
    let other = root.path().join("other");
    fs::create_dir(&other).unwrap();
    fs::write(other.join("policy-v1.json"), &current).unwrap();
    assert!(PolicyStore::new(other).restart(&current).is_err());
    for bytes in [&old[..], b"{", &current[..current.len() - 1]] {
        fs::write(&file, bytes).unwrap();
        assert!(matches!(store.restart(&current), Err(Error::Rollback)));
        assert_eq!(store.update(&current, Enroll(3)), Err(Error::Rollback));
    }
    fs::remove_file(&file).unwrap();
    assert!(store.restart(&current).is_err());
    assert!(store.provision(Scenario::personal().policy).is_err());
    assert!(!file.exists());
}

#[test]
fn invalid_matching_records_and_epoch_exhaustion() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("controller");
    let store = PolicyStore::new(&dir);
    let mut registration = Scenario::registration(Custody::Personal);
    registration.epoch = u64::MAX;
    let mut p = Policy::new(registration);
    p.enroll(2).unwrap();
    p.approve_replica(2).unwrap();
    let cp = store.provision(p).unwrap();
    assert_eq!(store.update(&cp, Revoke(2)), Err(Error::Exhausted));
    Replica::provision(
        &store.restart(&cp).unwrap(),
        Scenario::personal().context,
        2,
    )
    .unwrap();
    let text = String::from_utf8(cp).unwrap();
    for bad in [
        text.replace("\"version\":1", "\"version\":2"),
        text.replace("\"removed\":[]", "\"removed\":[2]"),
        text.replace("\"enrolled\":[2]", "\"enrolled\":[]"),
        text.replace("[2]", "[2,2]"),
        format!("{text} "),
    ] {
        fs::write(dir.join("policy-v1.json"), &bad).unwrap();
        assert!(matches!(
            store.restart(bad.as_bytes()),
            Err(Error::RecoveryRequired)
        ));
    }
}
