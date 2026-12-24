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

#[derive(Serialize, Deserialize)]
struct Journal {
    commits: Vec<Commit>,
    latest: Snapshot,
}

/// Mock protected storage owned by the harness, never recovered from either node.
#[derive(Default)]
pub struct Witness(State);

#[derive(Default)]
enum State {
    #[default]
    Fresh,
    Uncertain,
    Ready(Box<(Journal, Checkpoint)>),
}

impl Witness {
    fn commit(
        &mut self,
        journal: Journal,
        replica: Replica,
        write: impl FnOnce(&Journal, &Snapshot) -> Result<()>,
    ) -> Result<()> {
        self.0 = State::Uncertain;
        write(&journal, &replica.0)?;
        self.0 = State::Ready(Box::new((journal, Checkpoint(replica.0))));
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

fn load<T: Serialize + DeserializeOwned>(dir: &Path, expected: &T) -> Result<T> {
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
    serde_json::from_slice(&bytes).map_err(recovery)
}

fn publish(dir: &Path, value: &impl Serialize) -> Result<()> {
    let pending = dir.join(PENDING);
    let mut file = File::create_new(&pending).map_err(recovery)?;
    file.write_all(&encode(value)?).map_err(recovery)?;
    file.sync_all().map_err(recovery)?;
    fs::rename(pending, dir.join(FILE)).map_err(recovery)?;
    File::open(dir).and_then(|d| d.sync_all()).map_err(recovery)
}

impl Nodes {
    pub fn new(writer: impl Into<PathBuf>, replica: impl Into<PathBuf>) -> Self {
        Self {
            writer: writer.into(),
            replica: replica.into(),
        }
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
        witness.commit(journal, replica, |journal, snapshot| {
            for dir in [&self.writer, &self.replica] {
                fs::create_dir(dir).map_err(recovery)?;
                let absolute = dir.canonicalize().map_err(recovery)?;
                File::open(absolute.parent().ok_or(Error::RecoveryRequired)?)
                    .and_then(|d| d.sync_all())
                    .map_err(recovery)?;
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
        let State::Ready(ready) = &witness.0 else {
            return Err(Error::RecoveryRequired);
        };
        let (source, target) = ready.as_ref();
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
            Some(target),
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
            witness.commit(journal, replica, |source, _| publish(&self.writer, source))?;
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
        witness.commit(journal, replica, |_, target| publish(&self.replica, target))?;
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
    let result = witness.commit(journal, replica, |_, target| {
        publish(&nodes.replica, target)?;
        Err(Error::RecoveryRequired) // lost acknowledgement
    });
    assert_eq!(result, Err(Error::RecoveryRequired));
    assert_eq!(
        nodes.replicate_next(&s.policy, s.context, &mut witness),
        Err(Error::RecoveryRequired)
    );
}
