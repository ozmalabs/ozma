use ed25519_dalek::{Signer, SigningKey};
use mesh_vault_policy::{
    controller::{Action, GenerationStore, PolicyStore},
    fixture::Scenario,
    Error,
};
use std::{env, fs, process::Command};

#[test]
fn durable_generation_and_interrupted_publication() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let s = Scenario::personal();
    let key = SigningKey::generate(&mut rand_core::OsRng);
    let public = key.verifying_key().to_bytes();
    let sign = |msg: &[u8]| Ok(key.sign(msg).to_bytes());
    let store = PolicyStore::new(root.join("policy"));
    let dir = root.join("trusted");
    let generations = GenerationStore::new(&dir, public, s.request.scope);
    let original = store.provision(s.policy).unwrap();
    assert_eq!(
        generations.restart(&store).err(),
        Some(Error::RecoveryRequired)
    );
    generations.provision(&store, &original, sign).unwrap();
    assert!(generations.provision(&store, &original, sign).is_err());
    let run = |step: &str, status| {
        let output = Command::new(env::current_exe().unwrap())
            .args(["--ignored", "--exact", "generation_step"])
            .current_dir(root)
            .env("STEP", step)
            .env("VERIFIER", serde_json::to_string(&public).unwrap())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(status), "{step}: {output:?}");
    };
    run("first", 41);
    let updated = generations
        .update(&store, 1, Action::ApproveReplica(2), sign)
        .unwrap();
    assert_eq!(updated.policy().epoch(), s.grant.epoch);
    for stale in [0, 1, 3, u64::MAX] {
        assert!(generations
            .update(&store, stale, Action::Revoke(2), |_| panic!())
            .is_err());
    }
    run("second", 42);
    let policy = root.join("policy/policy-v1.json");
    fs::write(&policy, &original).unwrap();
    run("rollback", 43);
    fs::write(&policy, updated.evidence().checkpoint).unwrap();
    run("crash", 44);
    assert!(dir.join("uncertain").exists());
    // Even restoring the policy to match the last committed evidence cannot clear uncertainty.
    fs::write(&policy, updated.evidence().checkpoint).unwrap();
    run("blocked", 45);
}

#[test]
#[ignore = "invoked by durable_generation_and_interrupted_publication"]
fn generation_step() {
    let public = serde_json::from_str(&env::var("VERIFIER").unwrap()).unwrap();
    let store = PolicyStore::new("policy");
    let generations = GenerationStore::new("trusted", public, Scenario::personal().request.scope);
    let result = generations.restart(&store);
    let status = match env::var("STEP").unwrap().as_str() {
        "first" => {
            assert_eq!(result.unwrap().pin().generation, 1);
            41
        }
        "second" => {
            assert_eq!(result.unwrap().pin().generation, 2);
            42
        }
        "rollback" => {
            assert_eq!(result.err(), Some(Error::Rollback));
            43
        }
        "crash" => {
            let _ = generations.update(&store, 2, Action::Revoke(2), |_| std::process::exit(44));
            panic!("never reached signing");
        }
        "blocked" => {
            assert_eq!(result.err(), Some(Error::RecoveryRequired));
            45
        }
        _ => panic!(),
    };
    std::process::exit(status);
}

#[test]
fn refuses_untrusted_or_incomplete_state() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Scenario::personal();
    let key = SigningKey::generate(&mut rand_core::OsRng);
    let public = key.verifying_key().to_bytes();
    let store = PolicyStore::new(tmp.path().join("policy"));
    let original = store.provision(s.policy).unwrap();
    let dir = tmp.path().join("trusted");
    let scope = s.request.scope;
    let generations = GenerationStore::new(&dir, public, scope);
    generations
        .provision(&store, &original, |msg| Ok(key.sign(msg).to_bytes()))
        .unwrap();
    let mut other = scope;
    other.tenant += 1;
    assert!(GenerationStore::new(&dir, public, other)
        .restart(&store)
        .is_err());
    assert!(GenerationStore::new(&dir, [0; 32], scope)
        .restart(&store)
        .is_err());
    let file = dir.join("generation-v1.json");
    let bytes = fs::read(&file).unwrap();
    for marker in ["pending", "uncertain"] {
        fs::write(dir.join(marker), []).unwrap();
        assert!(generations.restart(&store).is_err());
        fs::remove_file(dir.join(marker)).unwrap();
    }
    fs::remove_file(&file).unwrap();
    assert!(generations.restart(&store).is_err());
    for bad in ["0", "2", "18446744073709551615", "null"] {
        let changed = std::str::from_utf8(&bytes)
            .unwrap()
            .replace("\"generation\":1", &format!("\"generation\":{bad}"));
        fs::write(&file, changed).unwrap();
        assert!(generations.restart(&store).is_err());
    }
    fs::write(&file, bytes).unwrap();
    assert!(generations
        .update(&store, 1, Action::Revoke(2), |_| Ok([0; 64]))
        .is_err());
    assert!(dir.join("uncertain").exists());
    assert!(generations.restart(&store).is_err());
}
