// SPDX-License-Identifier: AGPL-3.0-only
//! The state file's single point of write (C3.1).
//!
//! Every write of the registry state, synchronous (a registry commit,
//! [`super::NodeRegistry::flush`]) or asynchronous (the focus writer thread),
//! goes through [`Persister::write`]. It holds the file lock for the whole
//! atomic write and skips a snapshot whose generation is not newer than the
//! one already on disk. Generations increase by one per state change, under
//! the registry lock, so a snapshot of a later generation contains every
//! earlier change. The generation check is therefore what keeps the two
//! writers from undoing each other:
//!
//! * a focus snapshot taken before a registry commit cannot overwrite the
//!   commit's newer file (it is older, so it is skipped);
//! * a registry commit is built on the in-memory state, which already holds
//!   the newest focus, so it never writes an older focus value.

use std::io;
use std::sync::{Mutex, MutexGuard};

use super::store::{PersistedState, StateFile};

/// Points the tests can pause at to force interleavings.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stage {
    /// The writer thread took its snapshot and released the registry lock;
    /// it has not taken the file lock yet.
    Snapshot,
    /// A writer (either kind) holds the file lock and is about to write.
    Locked,
}

#[cfg(test)]
pub(crate) type Hook = std::sync::Arc<dyn Fn(Stage, u64) + Send + Sync>;

#[derive(Debug, Default)]
struct Io {
    /// Generation of the snapshot on disk.
    written: u64,
    /// Completed writes since open.
    writes: u64,
}

pub(crate) struct Persister {
    file: StateFile,
    io: Mutex<Io>,
    #[cfg(test)]
    pub(crate) hook: Mutex<Option<Hook>>,
}

impl Persister {
    /// `on_disk` is the generation of the loaded file (0 when there is none).
    pub(crate) fn new(file: StateFile, on_disk: u64) -> Self {
        Persister {
            file,
            io: Mutex::new(Io {
                written: on_disk,
                writes: 0,
            }),
            #[cfg(test)]
            hook: Mutex::new(None),
        }
    }

    fn io(&self) -> MutexGuard<'_, Io> {
        self.io.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[cfg(test)]
    pub(crate) fn pause(&self, stage: Stage, generation: u64) {
        let hook = self.hook.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(h) = hook {
            h(stage, generation);
        }
    }

    /// Write `snapshot` atomically unless the file already holds this
    /// generation or a later one. Returns whether it wrote.
    pub(crate) fn write(&self, snapshot: &PersistedState) -> io::Result<bool> {
        let mut io = self.io();
        #[cfg(test)]
        self.pause(Stage::Locked, snapshot.generation);
        if snapshot.generation <= io.written {
            return Ok(false);
        }
        self.file.save(snapshot)?;
        io.written = snapshot.generation;
        io.writes += 1;
        Ok(true)
    }

    /// (generation on disk, completed writes).
    pub(crate) fn stats(&self) -> (u64, u64) {
        let io = self.io();
        (io.written, io.writes)
    }
}
