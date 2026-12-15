// SPDX-License-Identifier: AGPL-3.0-only
//! Launch specifications from trusted local configuration.
//!
//! A workload record names only an artifact digest; the program, arguments,
//! working directory, environment, user and limits come from a
//! [`LaunchSpec`] the controller registered from its own configuration. A
//! manifest or a remote request never supplies a path or a command.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use ozma_capability::workload::WorkloadError;

const MAX_ARGS: usize = 256;
const MAX_ARG_BYTES: usize = 4096;
const MAX_ARG_TOTAL_BYTES: usize = 32 * 1024;
const MAX_ENV_BYTES: usize = 16 * 1024;

/// Variables copied from the controller's environment when a spec does not
/// name its own allowlist.
pub const DEFAULT_ENV_ALLOW: [&str; 4] = ["PATH", "LANG", "LC_ALL", "TZ"];

/// A dedicated account for the worker. Needs a privileged controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkerUser {
    pub uid: u32,
    pub gid: u32,
}

/// Resource limits. Applied through cgroup v2 controllers when the
/// controller has a delegated subtree with them enabled; otherwise they are
/// not enforced and the backend reports so.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Limits {
    pub memory_max_bytes: Option<u64>,
    /// `cpu.max` quota and period in microseconds.
    pub cpu_max_us: Option<(u64, u64)>,
    pub pids_max: Option<u64>,
}

impl Limits {
    pub fn is_empty(&self) -> bool {
        self.memory_max_bytes.is_none() && self.cpu_max_us.is_none() && self.pids_max.is_none()
    }
}

/// How to start the worker for one artifact digest.
#[derive(Debug, Clone)]
pub struct LaunchSpec {
    /// Lowercase SHA-256 hex. Equals the SHA-256 of `verify` at every start.
    pub digest: String,
    /// Absolute path of the program to execute (the Rust worker binary, or
    /// the Python interpreter).
    pub program: PathBuf,
    pub args: Vec<String>,
    /// File whose content the digest covers: the program itself for a Rust
    /// worker, the worker script for Python. Hashed before every start.
    pub verify: PathBuf,
    /// Absolute working directory. Default: the instance's state directory.
    pub working_dir: Option<PathBuf>,
    /// Fixed variables from trusted configuration.
    pub env: BTreeMap<String, String>,
    /// Names copied from the controller's environment; everything else is
    /// cleared. `None` means [`DEFAULT_ENV_ALLOW`].
    pub env_allow: Option<BTreeSet<String>>,
    pub user: Option<WorkerUser>,
    pub limits: Limits,
}

impl LaunchSpec {
    pub fn new(digest: impl Into<String>, program: impl Into<PathBuf>, verify: impl Into<PathBuf>) -> Self {
        Self {
            digest: digest.into().to_ascii_lowercase(),
            program: program.into(),
            args: Vec::new(),
            verify: verify.into(),
            working_dir: None,
            env: BTreeMap::new(),
            env_allow: None,
            user: None,
            limits: Limits::default(),
        }
    }

    pub fn arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }

    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.insert(key.into(), value.into());
        self
    }

    pub fn validate(&self) -> Result<(), WorkloadError> {
        if !valid_digest(&self.digest) {
            return Err(WorkloadError::Invalid("launch spec digest"));
        }
        if !self.program.is_absolute() || !self.verify.is_absolute() {
            return Err(WorkloadError::Invalid("launch spec paths must be absolute"));
        }
        if self.working_dir.as_ref().is_some_and(|w| !w.is_absolute()) {
            return Err(WorkloadError::Invalid("launch spec working dir must be absolute"));
        }
        if self.args.len() > MAX_ARGS
            || self.args.iter().any(|a| a.len() > MAX_ARG_BYTES || a.contains('\0'))
            || self.args.iter().map(String::len).sum::<usize>() > MAX_ARG_TOTAL_BYTES
        {
            return Err(WorkloadError::Invalid("launch spec arguments"));
        }
        let mut bytes = 0usize;
        for (k, v) in &self.env {
            if !valid_env_key(k) || reserved_env_key(k) || v.contains('\0') {
                return Err(WorkloadError::Invalid("launch spec environment"));
            }
            bytes = bytes.saturating_add(k.len() + v.len());
        }
        if bytes > MAX_ENV_BYTES {
            return Err(WorkloadError::Invalid("launch spec environment size"));
        }
        if let Some(allow) = &self.env_allow {
            if allow.iter().any(|k| !valid_env_key(k) || reserved_env_key(k)) {
                return Err(WorkloadError::Invalid("launch spec environment allowlist"));
            }
        }
        if let Some((quota, period)) = self.limits.cpu_max_us {
            if quota == 0 || period == 0 {
                return Err(WorkloadError::Invalid("cpu limit"));
            }
        }
        if self.limits.memory_max_bytes == Some(0) || self.limits.pids_max == Some(0) {
            return Err(WorkloadError::Invalid("resource limit"));
        }
        Ok(())
    }

    /// The environment the worker starts with, before the launch secret is
    /// added: allowlisted variables from `controller_env`, then fixed ones.
    pub fn environment<I>(&self, controller_env: I) -> BTreeMap<String, String>
    where
        I: IntoIterator<Item = (String, String)>,
    {
        let allow: BTreeSet<String> = match &self.env_allow {
            Some(a) => a.clone(),
            None => DEFAULT_ENV_ALLOW.iter().map(|s| s.to_string()).collect(),
        };
        let mut env: BTreeMap<String, String> = controller_env
            .into_iter()
            .filter(|(k, _)| allow.contains(k) && !reserved_env_key(k))
            .collect();
        env.extend(self.env.iter().map(|(k, v)| (k.clone(), v.clone())));
        env
    }
}

/// Locally approved launch specs, keyed by digest.
#[derive(Debug, Default, Clone)]
pub struct LaunchRegistry {
    specs: BTreeMap<String, LaunchSpec>,
}

impl LaunchRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, spec: LaunchSpec) -> Result<(), WorkloadError> {
        spec.validate()?;
        if self.specs.contains_key(&spec.digest) {
            return Err(WorkloadError::Invalid("duplicate launch spec digest"));
        }
        self.specs.insert(spec.digest.clone(), spec);
        Ok(())
    }

    pub fn get(&self, digest: &str) -> Option<&LaunchSpec> {
        self.specs.get(&digest.to_ascii_lowercase())
    }

    pub fn iter(&self) -> impl Iterator<Item = &LaunchSpec> {
        self.specs.values()
    }
}

pub(crate) fn valid_digest(d: &str) -> bool {
    d.len() == 64 && d.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn valid_env_key(k: &str) -> bool {
    !k.is_empty()
        && k.len() <= 256
        && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !k.as_bytes()[0].is_ascii_digit()
}

/// Launch delivery variables are set only by the backend.
fn reserved_env_key(k: &str) -> bool {
    k.starts_with("OZMA_CAPABILITY_")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> LaunchSpec {
        LaunchSpec::new("a".repeat(64), "/bin/true", "/bin/true")
    }

    #[test]
    fn rejects_reserved_and_bad_env() {
        assert!(spec().validate().is_ok());
        assert!(spec().env("OZMA_CAPABILITY_LAUNCH_HANDLE", "x").validate().is_err());
        assert!(spec().env("BAD-KEY", "x").validate().is_err());
        assert!(spec().env("K", "a\0b").validate().is_err());
        let mut s = spec();
        s.program = "relative".into();
        assert!(s.validate().is_err());
        let mut s = spec();
        s.limits.memory_max_bytes = Some(0);
        assert!(s.validate().is_err());
    }

    #[test]
    fn environment_is_allowlisted() {
        let s = spec().env("FIXED", "1");
        let env = s.environment(vec![
            ("PATH".into(), "/bin".into()),
            ("SECRET".into(), "x".into()),
            ("OZMA_CAPABILITY_SOCKET".into(), "/s".into()),
        ]);
        assert_eq!(env.get("PATH").map(String::as_str), Some("/bin"));
        assert_eq!(env.get("FIXED").map(String::as_str), Some("1"));
        assert!(!env.contains_key("SECRET"));
        assert!(!env.contains_key("OZMA_CAPABILITY_SOCKET"));
    }

    #[test]
    fn registry_rejects_duplicates() {
        let mut r = LaunchRegistry::new();
        r.register(spec()).unwrap();
        assert!(r.register(spec()).is_err());
        assert!(r.get(&"A".repeat(64)).is_some());
    }
}
