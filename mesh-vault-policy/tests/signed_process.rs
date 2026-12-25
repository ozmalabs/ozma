use ed25519_dalek::{Signer, SigningKey};
use mesh_vault_policy::{
    controller::{checkpoint_message, Action, CheckpointPin, PolicyStore, SignedCheckpoint},
    fixture::Scenario,
    local::Nodes,
    recovery::Recovery,
    Change, Error, Outcome,
};
use std::{env, path::Path, process::Command};

fn nodes(root: &Path) -> Nodes {
    Nodes::new(root.join("writer"), root.join("replica"))
}

#[test]
fn signed_restart_between_operations() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let store = PolicyStore::new(root.join("policy"));
    let mut s = Scenario::personal();
    let device = s.grant.subject.device;
    s.policy.approve_replica(device).unwrap();
    let scope = s.request.scope;
    let original = store.provision(s.policy).unwrap();
    let key = SigningKey::generate(&mut rand_core::OsRng);
    let sign = |generation, bytes: &[u8]| {
        key.sign(&checkpoint_message(scope, generation, bytes))
            .to_bytes()
    };
    let signature = sign(1, &original);
    let pin = CheckpointPin {
        public_key: key.verifying_key().to_bytes(),
        scope,
        generation: 1,
    };
    let policy = store
        .restart_signed(
            pin,
            Some(SignedCheckpoint {
                checkpoint: &original,
                signature: &signature,
            }),
        )
        .unwrap();
    nodes(root)
        .provision_trusted(&policy, s.context, device, root.join("witness"))
        .unwrap();

    let run = |step: &str, generation: u64, checkpoint: &[u8], signature: &[u8]| {
        let output = Command::new(env::current_exe().unwrap())
            .args(["--ignored", "--exact", "recovery_step", "--nocapture"])
            .current_dir(root)
            .env("MESH_TEST_STEP", step)
            .env(
                "MESH_TEST_PIN",
                serde_json::to_string(&(pin.public_key, generation)).unwrap(),
            )
            .env(
                "MESH_TEST_EVIDENCE",
                serde_json::to_string(&(checkpoint, signature)).unwrap(),
            )
            .output()
            .unwrap();
        // A filter matching zero tests also exits successfully.
        assert!(
            output.status.success()
                && String::from_utf8_lossy(&output.stdout).contains("step completed"),
            "{step}: {output:?}"
        );
    };
    for step in ["queue", "deliver", "ack", "retry", "queue_more"] {
        run(step, 1, &original, &signature);
    }

    // No recovery process is running when the controller removes the replica.
    let revoked = store.update(&original, Action::Revoke(device)).unwrap();
    run("stale_checkpoint", 1, &original, &signature);
    run("stale_signature", 2, &original, &signature);
    run("revoked", 2, &revoked, &sign(2, &revoked));
}

#[test]
#[ignore = "invoked by signed_restart_between_operations"]
fn recovery_step() {
    let root = env::current_dir().unwrap();
    let step = env::var("MESH_TEST_STEP").unwrap();
    let (public_key, generation) =
        serde_json::from_str(&env::var("MESH_TEST_PIN").unwrap()).unwrap();
    let (checkpoint, signature): (Vec<u8>, Vec<u8>) =
        serde_json::from_str(&env::var("MESH_TEST_EVIDENCE").unwrap()).unwrap();
    let s = Scenario::personal();
    let c = s.context;
    let delete = s.commit(2, Change::Delete(9));
    let result = Recovery::open_signed(
        PolicyStore::new(root.join("policy")),
        nodes(&root),
        root.join("witness"),
        CheckpointPin {
            public_key,
            generation,
            scope: s.request.scope,
        },
        Some(SignedCheckpoint {
            checkpoint: &checkpoint,
            signature: &signature,
        }),
        c,
    );
    match step.as_str() {
        "queue" => {
            let mut r = result.unwrap();
            assert_eq!(
                r.append(c, s.commit(1, Change::Put(9))),
                Ok(Outcome::Applied)
            );
            assert_eq!(r.append(c, delete), Ok(Outcome::Applied));
        }
        "deliver" => {
            let mut r = result.unwrap();
            let (head, replica) = r.status(c).unwrap();
            assert_eq!((head, replica.sequence()), (2, 0));
            assert_eq!(r.replicate_next(c), Ok(Some(1)));
            assert_eq!(r.acknowledge_deletion(c, delete), Err(Error::Gap));
            assert_eq!(r.replicate_next(c), Ok(Some(2)));
        }
        "ack" => {
            let mut r = result.unwrap();
            assert_eq!(r.deletion_acknowledged(c, delete), Ok(false));
            assert_eq!(r.acknowledge_deletion(c, delete), Ok(Outcome::Applied));
        }
        "retry" => {
            let mut r = result.unwrap();
            assert_eq!(r.deletion_acknowledged(c, delete), Ok(true));
            assert_eq!(r.acknowledge_deletion(c, delete), Ok(Outcome::Duplicate));
            assert_eq!(r.replicate_next(c), Ok(None));
        }
        "queue_more" => {
            assert_eq!(
                result.unwrap().append(c, s.commit(3, Change::Delete(10))),
                Ok(Outcome::Applied)
            );
        }
        "stale_checkpoint" => assert_eq!(result.err(), Some(Error::Rollback)),
        "stale_signature" => assert_eq!(result.err(), Some(Error::RecoveryRequired)),
        "revoked" => assert_eq!(result.err(), Some(Error::Denied)),
        _ => panic!("unknown step {step}"),
    }
    println!("step completed");
}
