// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! One sampler per opted-in registry, independent of the QUIC and capture tasks.
use ozma_video::join::{Headroom, Load};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub(crate) struct Monitor {
    pub limits: Headroom,
    latest: Arc<Mutex<Option<Load>>>,
}
impl Monitor {
    pub fn snapshot(&self) -> Option<Load> {
        *self.latest.try_lock().ok()?
    }
    pub fn new(limits: Headroom) -> Self {
        let latest = Arc::new(Mutex::new(None));
        let weak = Arc::downgrade(&latest);
        let _ = std::thread::Builder::new()
            .name("ov-load".into())
            .spawn(move || {
                let mut previous = None;
                while weak.strong_count() > 0 {
                    let current = Counters::read();
                    let sample = current
                        .zip(previous)
                        .and_then(|(next, old)| next.since(old));
                    previous = current;
                    if let Some(slot) = weak.upgrade() {
                        *slot.lock().unwrap() = sample;
                    } else {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(40));
                }
            });
        Self { limits, latest }
    }
}

#[derive(Clone, Copy)]
struct Counters {
    at: Instant,
    cpu: u64,
    rss: u64,
    available: u64,
    cpu_stall: u64,
    memory_stall: u64,
}
impl Counters {
    #[cfg(not(target_os = "linux"))]
    fn read() -> Option<Self> {
        None
    }
    #[cfg(target_os = "linux")]
    fn read() -> Option<Self> {
        let at = Instant::now();
        let mut ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: valid output storage; the process CPU clock covers all threads.
        if unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut ts) } != 0 {
            return None;
        }
        let cpu = ts.tv_sec as u64 * 1_000_000 + ts.tv_nsec as u64 / 1000;
        let read = |path: &str| std::fs::read_to_string(path).ok();
        let rss = kib(&read("/proc/self/status")?, "VmRSS:")?;
        let available = kib(&read("/proc/meminfo")?, "MemAvailable:")?;
        let cpu_stall = psi(&read("/proc/pressure/cpu")?)?;
        let memory_stall = psi(&read("/proc/pressure/memory")?)?;
        Some(Self {
            at,
            cpu,
            rss,
            available,
            cpu_stall,
            memory_stall,
        })
    }
    fn since(self, prev: Self) -> Option<Load> {
        let us = self.at.checked_duration_since(prev.at)?.as_micros() as u64;
        if !(1..=100_000).contains(&us) {
            return None;
        }
        let rate = |n: u64, p: u64| Some(n.checked_sub(p)?.checked_mul(1000)?.div_ceil(us));
        Some(Load {
            at: self.at,
            millicores: rate(self.cpu, prev.cpu)?,
            rss: self.rss,
            available: self.available,
            cpu_stall: rate(self.cpu_stall, prev.cpu_stall)?,
            memory_stall: rate(self.memory_stall, prev.memory_stall)?,
        })
    }
}
fn kib(text: &str, key: &str) -> Option<u64> {
    let mut parts = text
        .lines()
        .find_map(|line| line.strip_prefix(key))?
        .split_whitespace();
    let n = parts.next()?.parse::<u64>().ok()?;
    if parts.next()? != "kB" {
        return None;
    }
    n.checked_mul(1024)
}
fn psi(text: &str) -> Option<u64> {
    text.lines()
        .find(|s| s.starts_with("some "))?
        .split_whitespace()
        .find_map(|s| s.strip_prefix("total="))?
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn counters_reject_gaps_and_resets() {
        assert_eq!(kib("VmRSS: 123 kB", "VmRSS:"), Some(123 * 1024));
        assert_eq!(psi("some avg10=0.5 total=400\nfull total=1"), Some(400));
        assert_eq!(psi("full total=1"), None);
        let old = Counters {
            at: Instant::now(),
            cpu: 100,
            rss: 0,
            available: 0,
            cpu_stall: 0,
            memory_stall: 0,
        };
        let next = Counters {
            at: old.at + Duration::from_millis(40),
            cpu: 60100,
            memory_stall: 2000,
            ..old
        };
        let sample = next.since(old).unwrap();
        assert_eq!((sample.millicores, sample.memory_stall), (1500, 50));
        assert!(Counters { cpu: 0, ..next }.since(old).is_none());
        assert!(Counters {
            at: old.at + Duration::from_millis(101),
            ..next
        }
        .since(old)
        .is_none());
    }
}
