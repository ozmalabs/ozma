//! Process memory sampling from /proc/self/smaps_rollup (PSS/RSS/...) + heap counters.
use crate::alloc::{heap_current, heap_peak};
use serde_json::{json, Value};
use std::fs;

pub fn round3(n: f64) -> f64 {
    (n * 1000.0).round() / 1000.0
}

#[derive(Clone, Debug, Default)]
pub struct Smaps {
    pub pss_kib: Option<u64>,
    pub pss_anon_kib: Option<u64>,
    pub pss_file_kib: Option<u64>,
    pub shared_clean_kib: Option<u64>,
    pub shared_dirty_kib: Option<u64>,
    pub private_clean_kib: Option<u64>,
    pub private_dirty_kib: Option<u64>,
    pub anonymous_kib: Option<u64>,
    pub swap_kib: Option<u64>,
    pub rss_kib: Option<u64>,
}

pub fn read_smaps_rollup() -> Result<Smaps, String> {
    let text = fs::read_to_string("/proc/self/smaps_rollup").map_err(|e| e.to_string())?;
    let mut s = Smaps::default();
    for line in text.lines() {
        let (key, rest) = match line.split_once(':') {
            Some(x) => x,
            None => continue,
        };
        let kb: Option<u64> = rest
            .split_whitespace()
            .next()
            .and_then(|v| v.parse::<u64>().ok());
        let kb = match kb {
            Some(k) => k,
            None => continue,
        };
        match key {
            "Pss" => s.pss_kib = Some(kb),
            "Pss_Anon" => s.pss_anon_kib = Some(kb),
            "Pss_File" => s.pss_file_kib = Some(kb),
            "Shared_Clean" => s.shared_clean_kib = Some(kb),
            "Shared_Dirty" => s.shared_dirty_kib = Some(kb),
            "Private_Clean" => s.private_clean_kib = Some(kb),
            "Private_Dirty" => s.private_dirty_kib = Some(kb),
            "Anonymous" => s.anonymous_kib = Some(kb),
            "Swap" => s.swap_kib = Some(kb),
            "Rss" => s.rss_kib = Some(kb),
            _ => {}
        }
    }
    Ok(s)
}

fn status_field(name: &str) -> Option<String> {
    let text = fs::read_to_string("/proc/self/status").ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix(&format!("{name}:")) {
            return Some(rest.trim().to_string());
        }
    }
    None
}

fn parse_kib_field(name: &str) -> Option<u64> {
    status_field(name).and_then(|s| s.split_whitespace().next().and_then(|v| v.parse().ok()))
}

pub fn sample_memory() -> Value {
    let sm = read_smaps_rollup().unwrap_or_default();
    let rss_kib = sm.rss_kib.unwrap_or(0);
    let heap_cur = heap_current();
    let heap_pk = heap_peak();
    let threads = parse_kib_field("Threads");
    let vm_hwm = parse_kib_field("VmHWM");
    let mut out = json!({
        "rssBytes": rss_kib * 1024,
        "rssMiB": round3(rss_kib as f64 / 1024.0),
        "pssKiB": sm.pss_kib,
        "pssMiB": sm.pss_kib.map(|k| round3(k as f64 / 1024.0)),
        "privateDirtyMiB": sm.private_dirty_kib.map(|k| round3(k as f64 / 1024.0)),
        "privateCleanMiB": sm.private_clean_kib.map(|k| round3(k as f64 / 1024.0)),
        "anonymousMiB": sm.anonymous_kib.map(|k| round3(k as f64 / 1024.0)),
        "pssAnonMiB": sm.pss_anon_kib.map(|k| round3(k as f64 / 1024.0)),
        "pssFileMiB": sm.pss_file_kib.map(|k| round3(k as f64 / 1024.0)),
        "sharedCleanMiB": sm.shared_clean_kib.map(|k| round3(k as f64 / 1024.0)),
        "sharedDirtyMiB": sm.shared_dirty_kib.map(|k| round3(k as f64 / 1024.0)),
        "swapKiB": sm.swap_kib,
        "heapAllocatedBytes": heap_cur,
        "heapAllocatedMiB": round3(heap_cur as f64 / 1048576.0),
        "heapPeakBytes": heap_pk,
        "heapPeakMiB": round3(heap_pk as f64 / 1048576.0),
        "threads": threads,
        "vmHwmMiB": vm_hwm.map(|k| round3(k as f64 / 1024.0)),
    });
    if sm.pss_kib.is_none() {
        out["error"] = json!("cannot read /proc/self/smaps_rollup");
    }
    out
}

pub fn delta_mem(mem: &Value, base: &Value) -> Value {
    let get = |v: &Value, k: &str| v.get(k).and_then(|x| x.as_f64()).unwrap_or(0.0);
    json!({
        "pssMiB": round3(get(mem, "pssMiB") - get(base, "pssMiB")),
        "rssMiB": round3(get(mem, "rssMiB") - get(base, "rssMiB")),
        "heapAllocatedMiB": round3(get(mem, "heapAllocatedMiB") - get(base, "heapAllocatedMiB")),
    })
}

/// Read another process's /proc/<pid>/smaps_rollup + status (used by concurrency orchestrator).
pub fn sample_pid_memory(pid: u32) -> Value {
    let rollup = fs::read_to_string(format!("/proc/{pid}/smaps_rollup")).unwrap_or_default();
    let mut pss: Option<u64> = None;
    let mut rss: Option<u64> = None;
    let mut anon: Option<u64> = None;
    let mut pss_anon: Option<u64> = None;
    let mut pss_file: Option<u64> = None;
    let mut priv_dirty: Option<u64> = None;
    let mut shared_clean: Option<u64> = None;
    for line in rollup.lines() {
        let (key, rest) = match line.split_once(':') {
            Some(x) => x,
            None => continue,
        };
        let kb: Option<u64> = rest.split_whitespace().next().and_then(|v| v.parse().ok());
        let kb = match kb {
            Some(k) => k,
            None => continue,
        };
        match key {
            "Pss" => pss = Some(kb),
            "Pss_Anon" => pss_anon = Some(kb),
            "Pss_File" => pss_file = Some(kb),
            "Rss" => rss = Some(kb),
            "Anonymous" => anon = Some(kb),
            "Private_Dirty" => priv_dirty = Some(kb),
            "Shared_Clean" => shared_clean = Some(kb),
            _ => {}
        }
    }
    let status = fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
    let mut threads: Option<u64> = None;
    let mut vm_hwm: Option<u64> = None;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("Threads:") {
            threads = rest.trim().parse().ok();
        } else if let Some(rest) = line.strip_prefix("VmHWM:") {
            vm_hwm = rest.split_whitespace().next().and_then(|v| v.parse().ok());
        }
    }
    json!({
        "pid": pid,
        "pssKiB": pss,
        "pssMiB": pss.map(|k| round3(k as f64 / 1024.0)),
        "rssKiB": rss,
        "rssMiB": rss.map(|k| round3(k as f64 / 1024.0)),
        "privateDirtyMiB": priv_dirty.map(|k| round3(k as f64 / 1024.0)),
        "anonymousMiB": anon.map(|k| round3(k as f64 / 1024.0)),
        "pssAnonMiB": pss_anon.map(|k| round3(k as f64 / 1024.0)),
        "pssFileMiB": pss_file.map(|k| round3(k as f64 / 1024.0)),
        "sharedCleanMiB": shared_clean.map(|k| round3(k as f64 / 1024.0)),
        "threads": threads,
        "vmHwmMiB": vm_hwm.map(|k| round3(k as f64 / 1024.0)),
    })
}
