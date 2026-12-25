//! Combined recovery for one persisted controller and one witnessed replica.
use crate::{
    controller::{CheckpointPin, GenerationStore, PolicyStore, SignedCheckpoint},
    local::{Nodes, Witness},
    Commit, Context, Error, Outcome, Policy, Replica, Result,
};
use std::path::Path;

/// Pins one independent policy checkpoint and the node evidence observed at open.
/// Serialize calls with all administrative and node operations. Supply fresh
/// verifier observations on every call, including reads.
pub struct Recovery {
    store: PolicyStore,
    expected: Vec<u8>,
    nodes: Nodes,
    witness: Witness,
    generation: Option<(GenerationStore, u64)>,
}

impl Recovery {
    /// Pin the independently stored generation and reverify it on every call.
    pub fn open_current(
        store: PolicyStore,
        nodes: Nodes,
        trusted: impl AsRef<Path>,
        generations: GenerationStore,
        context: Context,
    ) -> Result<Self> {
        let verified = generations.restart(&store)?;
        let mut handle = Self::open(
            store,
            nodes,
            trusted,
            verified.evidence().checkpoint,
            context,
        )?;
        handle.generation = Some((generations, verified.pin().generation));
        handle.status(context)?;
        Ok(handle)
    }
    /// Verify the independent signature once and pin the exact authenticated
    /// bytes. Each operation compares the on-disk state with those same bytes.
    /// Close the handle when the external signing pin or generation changes.
    pub fn open_signed(
        store: PolicyStore,
        nodes: Nodes,
        trusted: impl AsRef<Path>,
        pin: CheckpointPin,
        evidence: Option<SignedCheckpoint<'_>>,
        context: Context,
    ) -> Result<Self> {
        let evidence = evidence.ok_or(Error::RecoveryRequired)?;
        store.restart_signed(pin, Some(evidence))?;
        Self::open(store, nodes, trusted, evidence.checkpoint, context)
    }

    /// Reopen an existing deployment. Never bootstraps or repairs missing state.
    pub fn open(
        store: PolicyStore,
        nodes: Nodes,
        trusted: impl AsRef<Path>,
        expected: &[u8],
        context: Context,
    ) -> Result<Self> {
        let witness = nodes.open_trusted(trusted)?;
        let recovery = Self {
            store,
            expected: expected.to_vec(),
            nodes,
            witness,
            generation: None,
        };
        recovery.status(context)?;
        Ok(recovery)
    }

    // Never refresh the witness here: even an acknowledgement-only update by
    // another handle must invalidate this one. Nodes verifies it before use.
    fn policy(&self, context: Context) -> Result<Policy> {
        if let Some((store, expected)) = &self.generation {
            let verified = store.restart(&self.store)?;
            if verified.pin().generation != *expected
                || verified.evidence().checkpoint != self.expected
            {
                return Err(Error::RecoveryRequired);
            }
        }
        let policy = self.store.restart(&self.expected)?;
        if policy.identify(context)? != self.witness.pinned_identity()? {
            return Err(Error::Denied);
        }
        Ok(policy)
    }

    /// Revalidate both files and return the writer sequence and replica state.
    pub fn status(&self, context: Context) -> Result<(u64, Replica)> {
        let policy = self.policy(context)?;
        self.nodes.restart(&policy, context, &self.witness)
    }

    /// Stage an authenticated writer commit for this replica.
    pub fn append(&mut self, context: Context, commit: Commit) -> Result<Outcome> {
        let policy = self.policy(context)?;
        self.nodes
            .append(&policy, context, commit, &mut self.witness)
    }

    /// Deliver at most one queued commit under current authority.
    pub fn replicate_next(&mut self, context: Context) -> Result<Option<u64>> {
        let policy = self.policy(context)?;
        self.nodes
            .replicate_next(&policy, context, &mut self.witness)
    }

    /// Record explicit acknowledgement of an exact delivered tombstone.
    pub fn acknowledge_deletion(&mut self, context: Context, deletion: Commit) -> Result<Outcome> {
        let policy = self.policy(context)?;
        self.nodes
            .acknowledge_deletion(&policy, context, deletion, &mut self.witness)
    }

    /// Check an exact deletion against current authority and durable evidence.
    pub fn deletion_acknowledged(&self, context: Context, deletion: Commit) -> Result<bool> {
        let policy = self.policy(context)?;
        self.nodes
            .deletion_acknowledged(&policy, context, deletion, &self.witness)
    }
}
