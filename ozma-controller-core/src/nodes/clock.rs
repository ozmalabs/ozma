// SPDX-License-Identifier: AGPL-3.0-only
//! Clock readings with the meaning Python gives them.

use std::time::{SystemTime, UNIX_EPOCH};

/// `time.monotonic()`: seconds on `CLOCK_MONOTONIC`. `NodeInfo.last_seen`
/// uses it, so it is meaningful only on one host boot (contract nodeView).
pub fn monotonic_seconds() -> f64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `ts` is a valid, writable timespec; CLOCK_MONOTONIC always exists on Linux.
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    if rc != 0 {
        return 0.0;
    }
    ts.tv_sec as f64 + ts.tv_nsec as f64 / 1e9
}

/// `time.time()`: Unix seconds as a float.
pub fn wall_seconds() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Unix milliseconds (`at_ms` in core events).
pub fn wall_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
