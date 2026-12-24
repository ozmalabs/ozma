//! Single-controller, local filesystem simulation. See the crate recovery contract.
use super::*;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};

const FILE: &str = "metadata-v1.json";
const PENDING: &str = "pending";
const UNCERTAIN: &str = "uncertain";

#[derive(Serialize, Deserialize)]
struct Journal {
    commits: Vec<Commit>,
    latest: Snapshot,
}

/// Mock protected storage owned by the harness, never recovered from either node.
#[derive(Default)]
pub struct Witness(State, Option<PathBuf>);

#[derive(Serialize, Deserialize)]
struct Evidence {
    trusted: Option<PathBuf>,
    writer: PathBuf,
    replica: PathBuf,
    journal: Journal,
    snapshot: Snapshot,
}

#[derive(Default)]
enum State {
    #[default]
    Fresh,
    Uncertain,
    Ready(Box<Evidence>),
}

impl Witness {
    fn commit(
        &mut self,
        nodes: &Nodes,
        journal: Journal,
        replica: Replica,
        write: impl FnOnce(&Journal, &Snapshot) -> Result<()>,
    ) -> Result<()> {
        self.0 = State::Uncertain;
        if let Some(dir) = &self.1 {
            File::create_new(dir.join(UNCERTAIN))
                .and_then(|file| file.sync_all())
                .map_err(recovery)?;
            sync_dir(dir)?;
        }
        write(&journal, &replica.0)?;
        let evidence = Evidence {
            trusted: self.1.clone(),
            writer: nodes.writer.canonicalize().map_err(recovery)?,
            replica: nodes.replica.canonicalize().map_err(recovery)?,
            journal,
            snapshot: replica.0,
        };
        if let Some(dir) = &self.1 {
            publish(dir, &evidence)?;
            fs::remove_file(dir.join(UNCERTAIN)).map_err(recovery)?;
            sync_dir(dir)?;
        }
        self.0 = State::Ready(Box::new(evidence));
        Ok(())
    }
}

/// Paths only. Every operation reloads both nodes under current policy.
pub struct Nodes {
    writer: PathBuf,
    replica: PathBuf,
}

fn recovery<T>(_: T) -> Error {
    Error::RecoveryRequired
}

fn encode(value: &impl Serialize) -> Result<Vec<u8>> {
    serde_json::to_vec(value).map_err(recovery)
}

fn sync_dir(dir: &Path) -> Result<()> {
    File::open(dir).and_then(|d| d.sync_all()).map_err(recovery)
}

fn create_dir(dir: &Path) -> Result<PathBuf> {
    fs::create_dir(dir).map_err(recovery)?;
    let absolute = dir.canonicalize().map_err(recovery)?;
    sync_dir(absolute.parent().ok_or(Error::RecoveryRequired)?)?;
    Ok(absolute)
}

fn verify(dir: &Path, expected: &impl Serialize) -> Result<Vec<u8>> {
    if dir.join(PENDING).try_exists().map_err(recovery)? {
        return Err(Error::RecoveryRequired);
    }
    let expected = encode(expected)?;
    let mut bytes = Vec::new();
    File::open(dir.join(FILE))
        .map_err(recovery)?
        .take(expected.len() as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(recovery)?;
    // Only decode witnessed canonical bytes, including the complete ordered history.
    if bytes != expected {
        return Err(Error::Rollback);
    }
    Ok(bytes)
}

fn load<T: Serialize + DeserializeOwned>(dir: &Path, expected: &T) -> Result<T> {
    serde_json::from_slice(&verify(dir, expected)?).map_err(recovery)
}

fn publish(dir: &Path, value: &impl Serialize) -> Result<()> {
    let pending = dir.join(PENDING);
    let mut file = File::create_new(&pending).map_err(recovery)?;
    file.write_all(&encode(value)?).map_err(recovery)?;
    file.sync_all().map_err(recovery)?;
    fs::rename(pending, dir.join(FILE)).map_err(recovery)?;
    sync_dir(dir)
}

impl Nodes {
    pub fn new(writer: impl Into<PathBuf>, replica: impl Into<PathBuf>) -> Self {
        Self {
            writer: writer.into(),
            replica: replica.into(),
        }
    }

    /// Administrative bootstrap only. The caller supplies an independently protected path.
    pub fn provision_trusted(
        &self,
        policy: &Policy,
        context: Context,
        destination: Id,
        trusted: impl AsRef<Path>,
    ) -> Result<Witness> {
        Replica::provision(policy, context, destination)?;
        let trusted = trusted.as_ref();
        // Existing parents plus absent leaves also exclude nested directories.
        let new_path = |path: &Path| -> Result<PathBuf> {
            if path.try_exists().map_err(recovery)? {
                return Err(Error::RecoveryRequired);
            }
            let path = std::path::absolute(path).map_err(recovery)?;
            let parent = path.parent().ok_or(Error::RecoveryRequired)?;
            Ok(parent
                .canonicalize()
                .map_err(recovery)?
                .join(path.file_name().ok_or(Error::RecoveryRequired)?))
        };
        let writer = new_path(&self.writer)?;
        let replica = new_path(&self.replica)?;
        let witness = new_path(trusted)?;
        if writer == replica || writer == witness || replica == witness {
            return Err(Error::RecoveryRequired);
        }
        let mut w = Witness(State::Fresh, Some(create_dir(trusted)?));
        self.provision(policy, context, destination, &mut w)?;
        Ok(w)
    }

    /// Reopen only the independently configured trust path. Never creates evidence.
    /// Call `restart` to validate both node files and current policy.
    pub fn open_trusted(&self, trusted: impl AsRef<Path>) -> Result<Witness> {
        let dir = trusted.as_ref().canonicalize().map_err(recovery)?;
        let bytes = fs::read(dir.join(FILE)).map_err(recovery)?;
        let evidence: Evidence = serde_json::from_slice(&bytes).map_err(recovery)?;
        let witness = Witness(State::Ready(Box::new(evidence)), Some(dir));
        self.evidence(&witness)?;
        Ok(witness)
    }

    fn evidence<'a>(&self, witness: &'a Witness) -> Result<&'a Evidence> {
        let State::Ready(ready) = &witness.0 else {
            return Err(Error::RecoveryRequired);
        };
        if let Some(dir) = &witness.1 {
            if dir.join(UNCERTAIN).try_exists().map_err(recovery)?
                || ready.trusted.as_ref() != Some(dir)
                || ready.writer != self.writer.canonicalize().map_err(recovery)?
                || ready.replica != self.replica.canonicalize().map_err(recovery)?
            {
                return Err(Error::RecoveryRequired);
            }
            verify(dir, ready.as_ref())?;
        }
        Ok(ready)
    }

    /// Trusted bootstrap only. Both directories must be new, with existing parents.
    pub fn provision(
        &self,
        policy: &Policy,
        context: Context,
        destination: Id,
        witness: &mut Witness,
    ) -> Result<()> {
        if !matches!(witness.0, State::Fresh) {
            return Err(Error::RecoveryRequired);
        }
        let replica = Replica::provision(policy, context, destination)?;
        let journal = Journal {
            commits: vec![],
            latest: replica.snapshot(),
        };
        witness.commit(self, journal, replica, |journal, snapshot| {
            for dir in [&self.writer, &self.replica] {
                create_dir(dir)?;
            }
            publish(&self.writer, journal)?;
            publish(&self.replica, snapshot)
        })
    }

    fn open(
        &self,
        policy: &Policy,
        context: Context,
        witness: &Witness,
    ) -> Result<(Journal, Replica)> {
        let ready = self.evidence(witness)?;
        let source = &ready.journal;
        let target = Checkpoint(ready.snapshot.clone());
        policy.replica_access(
            context,
            target.0.destination,
            target.0.scope,
            policy.epoch(),
        )?;
        let journal = load(&self.writer, source)?;
        Replica::restore(
            policy,
            context,
            journal.latest.clone(),
            Some(&Checkpoint(source.latest.clone())),
        )?;
        let replica = Replica::restore(
            policy,
            context,
            load(&self.replica, &target.0)?,
            Some(&target),
        )?;
        Ok((journal, replica))
    }

    /// Return writer sequence and restored destination metadata, which may lag.
    pub fn restart(
        &self,
        policy: &Policy,
        context: Context,
        witness: &Witness,
    ) -> Result<(u64, Replica)> {
        let (journal, replica) = self.open(policy, context, witness)?;
        Ok((journal.commits.len() as u64, replica))
    }

    /// Stage one already authenticated writer commit for this approved destination.
    pub fn append(
        &self,
        policy: &Policy,
        context: Context,
        commit: Commit,
        witness: &mut Witness,
    ) -> Result<Outcome> {
        let (mut journal, replica) = self.open(policy, context, witness)?;
        // Do not extend a journal past an undeliverable policy boundary.
        // An operator must reconcile pending metadata under new authority.
        if journal
            .commits
            .get(replica.sequence() as usize)
            .is_some_and(|next| next.epoch != policy.epoch())
        {
            return Err(Error::StaleEpoch);
        }
        let mut latest = Replica(journal.latest);
        let outcome = latest.apply(policy, context, commit)?;
        if outcome == Outcome::Applied {
            journal.latest = latest.0;
            journal.commits.push(commit);
            witness.commit(self, journal, replica, |source, _| {
                publish(&self.writer, source)
            })?;
        }
        Ok(outcome)
    }

    /// Deliver at most one commit. `None` means the destination is caught up.
    pub fn replicate_next(
        &self,
        policy: &Policy,
        context: Context,
        witness: &mut Witness,
    ) -> Result<Option<u64>> {
        let (journal, mut replica) = self.open(policy, context, witness)?;
        let Some(&commit) = journal.commits.get(replica.sequence() as usize) else {
            return Ok(None);
        };
        replica.apply(policy, context, commit)?;
        witness.commit(self, journal, replica, |_, target| {
            publish(&self.replica, target)
        })?;
        Ok(Some(commit.sequence))
    }
}

#[test]
fn uncertain_after_publish_blocks_even_matching_files() {
    let root = tempfile::tempdir().unwrap();
    let nodes = Nodes::new(root.path().join("a"), root.path().join("b"));
    let mut s = fixture::Scenario::personal();
    s.policy.approve_replica(2).unwrap();
    let mut witness = Witness::default();
    nodes
        .provision(&s.policy, s.context, 2, &mut witness)
        .unwrap();
    let (journal, replica) = nodes.open(&s.policy, s.context, &witness).unwrap();
    let result = witness.commit(&nodes, journal, replica, |_, target| {
        publish(&nodes.replica, target)?;
        Err(Error::RecoveryRequired) // lost acknowledgement
    });
    assert_eq!(result, Err(Error::RecoveryRequired));
    assert_eq!(
        nodes.replicate_next(&s.policy, s.context, &mut witness),
        Err(Error::RecoveryRequired)
    );
}

#[cfg(test)]
mod process_tests {
    use super::*;
    use std::process::{self, Command};

    #[test]
    fn controller_step() {
        let Some(root) = std::env::var_os("V7_TEST_ROOT") else {
            return;
        };
        let root = PathBuf::from(root);
        let nodes = Nodes::new(root.join("writer"), root.join("replica"));
        let trusted = root.join("trusted");
        let mut s = fixture::Scenario::personal();
        s.policy.approve_replica(2).unwrap();
        let step = std::env::var("V7_TEST_STEP").unwrap();
        let (p, c) = (&s.policy, s.context);
        if step == "bootstrap" {
            nodes.provision_trusted(p, c, 2, trusted).unwrap();
            return;
        }
        if step == "blocked" {
            assert!(nodes
                .open_trusted(&trusted)
                .and_then(|w| nodes.restart(p, c, &w))
                .is_err());
            assert!(nodes.provision_trusted(p, c, 2, trusted).is_err());
            return;
        }
        let mut w = nodes.open_trusted(&trusted).unwrap();
        let (head, replica) = nodes.restart(p, c, &w).unwrap();
        match step.as_str() {
            "append" => {
                assert_eq!((head, replica.sequence()), (0, 0));
                nodes
                    .append(p, c, s.commit(1, Change::Delete(9)), &mut w)
                    .unwrap();
            }
            "deliver" => {
                assert_eq!((head, replica.sequence()), (1, 0));
                assert_eq!(nodes.replicate_next(p, c, &mut w), Ok(Some(1)));
            }
            "crash" => {
                assert_eq!((head, replica.sequence()), (1, 1));
                assert!(replica.tombstoned(9));
                let (journal, replica) = nodes.open(p, c, &w).unwrap();
                // Exit after node sync while all three metadata files still agree.
                w.commit(&nodes, journal, replica, |_, target| {
                    publish(&nodes.replica, target)?;
                    process::exit(42)
                })
                .unwrap();
            }
            _ => panic!("unknown test step"),
        }
    }

    #[test]
    fn independent_processes_require_intact_committed_evidence() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let run = |step: &str| {
            let output = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "local::process_tests::controller_step"])
                .env("V7_TEST_ROOT", root)
                .env("V7_TEST_STEP", step)
                .output()
                .unwrap();
            assert_eq!(
                output.status.code(),
                Some(if step == "crash" { 42 } else { 0 }),
                "{output:?}"
            );
        };
        run("bootstrap");
        let dir = root.join("trusted");
        let file = dir.join(FILE);
        let old = fs::read(&file).unwrap();
        run("append");
        let current = fs::read(&file).unwrap();
        fs::remove_file(&file).unwrap();
        run("blocked");
        for bad in [old, b"{".to_vec()] {
            fs::write(&file, bad).unwrap();
            run("blocked");
        }
        fs::write(&file, current).unwrap();
        fs::write(dir.join(PENDING), b"partial").unwrap();
        run("blocked");
        fs::remove_file(dir.join(PENDING)).unwrap();
        run("deliver");
        run("crash");
        assert!(dir.join(UNCERTAIN).exists());
        run("blocked");
    }
}
