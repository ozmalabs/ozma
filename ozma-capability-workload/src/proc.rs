// SPDX-License-Identifier: AGPL-3.0-only
//! Process identity and signals (Linux `/proc`).
//!
//! A worker is identified by PID, `/proc/<pid>/stat` start time and the
//! boot ID recorded when it was spawned. A PID whose start time or boot ID
//! differs is a different process and is never signalled.

use std::io;

/// What `/proc` says about a recorded process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Liveness {
    /// Same PID, start time and boot: the recorded process, still running.
    Alive,
    /// Gone, a zombie, or a different process now has the PID.
    Gone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stat {
    pub state: char,
    pub pgid: i32,
    pub start_time: u64,
}

#[cfg(target_os = "linux")]
mod imp {
    use super::*;
    use std::os::fd::{FromRawFd, OwnedFd};

    pub fn boot_id() -> io::Result<String> {
        Ok(std::fs::read_to_string("/proc/sys/kernel/random/boot_id")?.trim().to_string())
    }

    /// Parse `/proc/<pid>/stat`. `None` if the process does not exist.
    pub fn stat(pid: u32) -> io::Result<Option<Stat>> {
        let s = match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(s) => s,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            // ESRCH while the process is exiting.
            Err(e) if e.raw_os_error() == Some(libc::ESRCH) => return Ok(None),
            Err(e) => return Err(e),
        };
        // The command name is in parentheses and may contain spaces.
        let rest = s
            .rfind(')')
            .map(|i| &s[i + 1..])
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "stat"))?;
        let fields: Vec<&str> = rest.split_whitespace().collect();
        // rest[0] is field 3 (state); pgrp is field 5; starttime field 22.
        let bad = || io::Error::new(io::ErrorKind::InvalidData, "stat fields");
        let state = fields.first().and_then(|f| f.chars().next()).ok_or_else(bad)?;
        let pgid = fields.get(2).and_then(|f| f.parse().ok()).ok_or_else(bad)?;
        let start_time = fields.get(19).and_then(|f| f.parse().ok()).ok_or_else(bad)?;
        Ok(Some(Stat { state, pgid, start_time }))
    }

    pub fn liveness(pid: u32, start_time: u64, boot: &str) -> io::Result<Liveness> {
        if boot_id()? != boot {
            return Ok(Liveness::Gone);
        }
        Ok(match stat(pid)? {
            Some(s) if s.start_time == start_time && !matches!(s.state, 'Z' | 'X' | 'x') => Liveness::Alive,
            _ => Liveness::Gone,
        })
    }

    /// Signal a process group. ESRCH is not an error.
    pub fn signal_group(pgid: u32, signal: i32) -> io::Result<()> {
        // SAFETY: plain syscall; a negative PID addresses the group.
        if unsafe { libc::kill(-(pgid as i32), signal) } != 0 {
            let e = io::Error::last_os_error();
            if e.raw_os_error() != Some(libc::ESRCH) {
                return Err(e);
            }
        }
        Ok(())
    }

    /// Whether any process is still in the group (zombies included).
    pub fn group_exists(pgid: u32) -> bool {
        // SAFETY: signal 0 only checks existence and permission.
        let r = unsafe { libc::kill(-(pgid as i32), 0) };
        r == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }

    /// Reap `pid` if it is our child and has exited. Returns its exit code
    /// (or 128 + signal) when reaped.
    pub fn reap(pid: u32) -> Option<i32> {
        let mut status = 0;
        // SAFETY: WNOHANG; a PID that is not our child returns ECHILD.
        let r = unsafe { libc::waitpid(pid as i32, &mut status, libc::WNOHANG) };
        if r == pid as i32 {
            if libc::WIFEXITED(status) {
                Some(libc::WEXITSTATUS(status))
            } else if libc::WIFSIGNALED(status) {
                Some(128 + libc::WTERMSIG(status))
            } else {
                Some(-1)
            }
        } else {
            None
        }
    }

    /// A pidfd that becomes readable when the process exits (Linux 5.3+).
    pub fn pidfd_open(pid: u32) -> Option<OwnedFd> {
        // SAFETY: pidfd_open(pid, 0) returns a new descriptor or -1.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::c_long, 0 as libc::c_long) };
        if fd < 0 {
            return None;
        }
        // SAFETY: the kernel returned a fresh descriptor we now own.
        let fd = unsafe { OwnedFd::from_raw_fd(fd as i32) };
        // Non-blocking for the async reactor.
        // SAFETY: valid descriptor.
        unsafe {
            use std::os::fd::AsRawFd;
            let flags = libc::fcntl(fd.as_raw_fd(), libc::F_GETFL);
            libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
        Some(fd)
    }

    /// The process's cgroup v2 path (`0::/...`).
    pub fn cgroup_of(pid: u32) -> io::Result<Option<String>> {
        let s = match std::fs::read_to_string(format!("/proc/{pid}/cgroup")) {
            Ok(s) => s,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        Ok(s.lines().find_map(|l| l.strip_prefix("0::")).map(str::to_string))
    }
}

#[cfg(target_os = "linux")]
pub use imp::*;
