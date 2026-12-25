use ed25519_dalek::{Signer, SigningKey};
use mesh_vault_policy::{
    controller::{checkpoint_message, Action, CheckpointPin, PolicyStore, SignedCheckpoint},
    fixture::Scenario,
    Error, Scope,
};
use rand_core::OsRng;
use std::fs;

fn sign(key: &SigningKey, pin: CheckpointPin, bytes: &[u8]) -> [u8; 64] {
    key.sign(&checkpoint_message(pin.scope, pin.generation, bytes))
        .to_bytes()
}

#[test]
fn detached_evidence_requires_all_pins_and_matching_record_scope() {
    let root = tempfile::tempdir().unwrap();
    let store = PolicyStore::new(root.path().join("controller"));
    let s = Scenario::service();
    let scope = s.request.scope;
    let key = SigningKey::generate(&mut OsRng);
    let pin = CheckpointPin {
        public_key: key.verifying_key().to_bytes(),
        scope,
        generation: 2,
    };
    let checkpoint = &store.provision(s.policy).unwrap();
    let signature = &sign(&key, pin, checkpoint);
    let evidence = SignedCheckpoint {
        checkpoint,
        signature,
    };
    assert!(store.restart_signed(pin, Some(evidence)).is_ok());
    let reject = |pin, evidence: Option<SignedCheckpoint<'_>>| {
        assert_eq!(
            store.restart_signed(pin, evidence).err(),
            Some(Error::RecoveryRequired)
        )
    };
    reject(pin, None);
    for signature in [&[][..], &signature[..63], &[0; 64]] {
        reject(
            pin,
            Some(SignedCheckpoint {
                signature,
                checkpoint,
            }),
        );
    }
    reject(
        pin,
        Some(SignedCheckpoint {
            signature,
            checkpoint: &[],
        }),
    );
    reject(
        CheckpointPin {
            public_key: SigningKey::generate(&mut OsRng).verifying_key().to_bytes(),
            ..pin
        },
        Some(evidence),
    );
    for generation in [1, 3] {
        reject(CheckpointPin { generation, ..pin }, Some(evidence));
    }
    let zero = CheckpointPin {
        generation: 0,
        ..pin
    };
    reject(
        zero,
        Some(SignedCheckpoint {
            signature: &sign(&key, zero, checkpoint),
            checkpoint,
        }),
    );
    for scope in [
        Scope {
            mesh: scope.mesh + 1,
            ..scope
        },
        Scope {
            tenant: scope.tenant + 1,
            ..scope
        },
        Scope {
            vault: scope.vault + 1,
            ..scope
        },
        Scope {
            authority: scope.authority + 1,
            ..scope
        },
    ] {
        let other = CheckpointPin { scope, ..pin };
        let mislabeled = SignedCheckpoint {
            signature: &sign(&key, other, checkpoint),
            checkpoint,
        };
        reject(pin, Some(mislabeled));
        reject(other, Some(mislabeled));
    }
}

#[test]
fn same_epoch_update_and_joint_rollback_require_latest_generation() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("controller");
    let store = PolicyStore::new(&dir);
    let s = Scenario::personal();
    let key = SigningKey::generate(&mut OsRng);
    let first = CheckpointPin {
        public_key: key.verifying_key().to_bytes(),
        scope: s.request.scope,
        generation: 1,
    };
    let second = CheckpointPin {
        generation: 2,
        ..first
    };
    let old = &store.provision(s.policy).unwrap();
    let old_evidence = SignedCheckpoint {
        checkpoint: old,
        signature: &sign(&key, first, old),
    };
    let epoch = store
        .restart_signed(first, Some(old_evidence))
        .unwrap()
        .epoch();
    let new = &store.update(old, Action::ApproveReplica(2)).unwrap();
    let current = SignedCheckpoint {
        checkpoint: new,
        signature: &sign(&key, second, new),
    };
    let reopened = PolicyStore::new(&dir);
    assert_eq!(
        reopened
            .restart_signed(second, Some(current))
            .unwrap()
            .epoch(),
        epoch
    );
    let reject = |pin, evidence, error| {
        assert_eq!(
            reopened.restart_signed(pin, Some(evidence)).err(),
            Some(error)
        )
    };
    reject(first, old_evidence, Error::Rollback);
    reject(
        first,
        SignedCheckpoint {
            checkpoint: new,
            ..old_evidence
        },
        Error::RecoveryRequired,
    );
    fs::write(dir.join("uncertain"), []).unwrap();
    reject(second, current, Error::RecoveryRequired);
    fs::remove_file(dir.join("uncertain")).unwrap();
    fs::write(dir.join("policy-v1.json"), old).unwrap();
    reject(second, current, Error::Rollback);
    reject(second, old_evidence, Error::RecoveryRequired);
}
