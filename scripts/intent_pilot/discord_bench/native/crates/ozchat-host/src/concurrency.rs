//! Concurrency benchmark: 1/4/8 isolated native optimized processes, aggregate PSS/RSS/wall.
use crate::host::{Host, Mode};
use crate::mem::{round3, sample_memory, sample_pid_memory};
use crate::rng::Rng;
use ozchat_core::hash::Sha256Acc;
use ozchat_core::lru::CacheCaps;
use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

fn arg(args: &[String], name: &str) -> Option<String> {
    let mut i = 0;
    while i < args.len() {
        if args[i] == name && i + 1 < args.len() {
            return Some(args[i + 1].clone());
        }
        i += 1;
    }
    None
}

fn req_arg(args: &[String], name: &str) -> String {
    match arg(args, name) {
        Some(v) => v,
        None => {
            eprintln!("missing required argument {name}");
            std::process::exit(2);
        }
    }
}

#[derive(Clone)]
struct WChannel {
    id: String,
    rows: u64,
}

fn worker_workload(host: &mut Host) -> Result<(u64, String), String> {
    let stats = host.get_stats();
    let channels: Vec<WChannel> = stats
        .pointer("/disk/channels")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .map(|c| WChannel {
                    id: c["id"].as_str().unwrap_or("").to_string(),
                    rows: c["totalRows"].as_u64().unwrap_or(0),
                })
                .collect()
        })
        .unwrap_or_default();
    if channels.is_empty() {
        return Err("no channels in manifest".to_string());
    }
    let mut rng = Rng::new(0x5c2011);
    let rows_choices = [30i64, 36, 40];
    let cols_choices = [36i64, 40, 64, 72, 80, 120];
    for k in 0..48usize {
        let ci = &channels[k % channels.len()];
        let scroll = rng.int(ci.rows as usize) as i64;
        host.render_viewport(
            &ci.id,
            scroll,
            rows_choices[k % 3],
            cols_choices[k % cols_choices.len()],
        )
        .map_err(|e| e.to_string())?;
    }
    let mut digest_acc = Sha256Acc::new();
    let mut viewports = 0u64;
    for _ in 0..480usize {
        let ci = &channels[rng.int(channels.len())];
        let rows = rows_choices[rng.int(3)];
        let cols = cols_choices[rng.int(cols_choices.len())];
        let scroll = rng.int(ci.rows as usize) as i64;
        let r = host
            .render_viewport(&ci.id, scroll, rows, cols)
            .map_err(|e| e.to_string())?;
        digest_acc.update(r.digest.as_bytes());
        viewports += 1;
    }
    for (c, ci) in channels.iter().enumerate() {
        let cols = if c % 2 == 0 { 80i64 } else { 40i64 };
        let mut s = 0u64;
        while s < ci.rows {
            let r = host
                .render_viewport(&ci.id, s as i64, 36, cols)
                .map_err(|e| e.to_string())?;
            digest_acc.update(r.digest.as_bytes());
            viewports += 1;
            s += 36;
        }
    }
    for _ in 0..120usize {
        let ci = &channels[rng.int(channels.len())];
        let cols = [24i64, 28, 32][rng.int(3)];
        let rows = rows_choices[rng.int(3)];
        let scroll = rng.int(ci.rows as usize) as i64;
        let r = host
            .render_viewport(&ci.id, scroll, rows, cols)
            .map_err(|e| e.to_string())?;
        digest_acc.update(r.digest.as_bytes());
        viewports += 1;
    }
    Ok((viewports, digest_acc.finish_hex()))
}

pub fn cmd_worker(args: &[String]) -> i32 {
    let corpus = PathBuf::from(req_arg(args, "--corpus"));
    let data = PathBuf::from(req_arg(args, "--data"));
    let data_canon = fs::canonicalize(&data).unwrap_or(data.clone());
    let t0 = Instant::now();
    let mut host = match Host::create(&corpus, &data, Mode::Open, CacheCaps::default()) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("worker open failed: {e}");
            return 1;
        }
    };
    let (viewports, digest) = match worker_workload(&mut host) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("worker workload failed: {e}");
            return 1;
        }
    };
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let mem = sample_memory();
    let stats = host.get_stats();
    let evictions: u64 = stats["caches"]
        .as_object()
        .map(|o| {
            o.values()
                .map(|c| c["evictions"].as_u64().unwrap_or(0))
                .sum()
        })
        .unwrap_or(0);
    let ready = json!({
        "phase": "ready",
        "pid": std::process::id(),
        "dataDir": data_canon.display().to_string(),
        "viewports": viewports,
        "digestOfViewportDigests": digest,
        "elapsedMs": round3(elapsed_ms),
        "selfMemory": mem,
        "maxMessagesParsedPerViewport": stats.pointer("/counters/maxMessagesParsedPerViewport").cloned().unwrap_or(json!(0)),
        "diskReads": stats.pointer("/counters/diskReads").cloned().unwrap_or(json!(0)),
        "diskBytesRead": stats.pointer("/counters/diskBytesRead").cloned().unwrap_or(json!(0)),
        "cacheEvictions": evictions,
        "activeChannel": stats["activeChannel"],
        "readyMemoryPssMiB": mem["pssMiB"],
    });
    {
        let stdout = std::io::stdout();
        let mut lock = stdout.lock();
        let _ = writeln!(lock, "{}", serde_json::to_string(&ready).unwrap());
        let _ = lock.flush();
    }
    // Wait for the parent orchestrator's release signal (keeps process alive for memory sampling).
    let mut line = String::new();
    let _ = std::io::stdin().read_line(&mut line);
    host.close();
    0
}

fn copy_tree(src: &Path, dst: &Path) {
    let _ = fs::remove_dir_all(dst);
    let _ = fs::create_dir_all(dst);
    if let Ok(rd) = fs::read_dir(src) {
        for ent in rd.flatten() {
            let s = ent.path();
            let d = dst.join(ent.file_name());
            if s.is_dir() {
                copy_tree(&s, &d);
            } else {
                let _ = fs::copy(&s, &d);
            }
        }
    }
}

fn proc_threads(pid: u32) -> Option<u64> {
    let status = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("Threads:") {
            return rest.trim().parse().ok();
        }
    }
    None
}

fn isolation_check(pid: u32, expected_dir: &str, other_dirs: &[String], exe: &Path) -> Value {
    let maps = fs::read_to_string(format!("/proc/{pid}/maps")).unwrap_or_default();
    let lower = maps.to_lowercase();
    let js_tokens = [
        "libv8",
        "libnode",
        "node_modules",
        "javascriptcore",
        "libjsc",
        "libmozjs",
        "libquickjs",
        "quickjs",
        "libdeno",
        "bun-linux",
        "libhermes",
    ];
    let mut hits: Vec<&str> = Vec::new();
    for t in js_tokens {
        if lower.contains(t) {
            hits.push(t);
        }
    }
    let exe_link = fs::read_link(format!("/proc/{pid}/exe"))
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let exe_canon_expected = fs::canonicalize(exe)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| exe.display().to_string());
    let exe_matches = exe_link == exe_canon_expected || exe_link.ends_with("/ozchat");
    let cmdline = fs::read(format!("/proc/{pid}/cmdline"))
        .map(|b| String::from_utf8_lossy(&b).replace('\0', " "))
        .unwrap_or_default();
    let threads = proc_threads(pid);
    let own_data_mapped = maps.contains(expected_dir);
    let mut other_data_mapped = false;
    for od in other_dirs {
        if maps.contains(od.as_str()) {
            other_data_mapped = true;
        }
    }
    let cmdline_has_worker = cmdline.contains("worker") && cmdline.contains(expected_dir);
    let single_thread = threads == Some(1);
    let pass = hits.is_empty()
        && exe_matches
        && single_thread
        && own_data_mapped
        && !other_data_mapped
        && cmdline_has_worker;
    json!({
        "pid": pid,
        "threads": threads,
        "singleThread": single_thread,
        "exe": exe_link,
        "exeMatches": exe_matches,
        "cmdlineHasWorkerAndOwnDataDir": cmdline_has_worker,
        "jsRuntimeMapHits": hits,
        "ownDataDirMapped": own_data_mapped,
        "otherWorkerDataDirMapped": other_data_mapped,
        "pass": pass,
    })
}

struct RunningWorker {
    child: std::process::Child,
    stdin: Option<std::process::ChildStdin>,
    stdout: BufReader<std::process::ChildStdout>,
    stderr: Option<std::process::ChildStderr>,
    data_dir: String,
}

fn run_n(exe: &Path, corpus: &Path, data: &Path, work: &Path, n: usize) -> Value {
    let run_dir = work.join(format!("conc-{n}"));
    let _ = fs::remove_dir_all(&run_dir);
    let _ = fs::create_dir_all(&run_dir);
    let mut dirs: Vec<String> = Vec::new();
    for k in 0..n {
        let d = run_dir.join(format!("data-{k}"));
        copy_tree(data, &d);
        let canon = fs::canonicalize(&d).unwrap_or(d.clone());
        dirs.push(canon.display().to_string());
    }
    let spawn_t0 = Instant::now();
    let mut workers: Vec<RunningWorker> = Vec::new();
    for (k, dir) in dirs.iter().enumerate().take(n) {
        let d = PathBuf::from(dir);
        let child = Command::new(exe)
            .arg("worker")
            .arg("--corpus")
            .arg(corpus)
            .arg("--data")
            .arg(&d)
            .arg("--id")
            .arg(k.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        match child {
            Ok(mut c) => {
                let stdin = c.stdin.take();
                let stdout = BufReader::new(c.stdout.take().unwrap());
                let stderr = c.stderr.take();
                workers.push(RunningWorker {
                    child: c,
                    stdin,
                    stdout,
                    stderr,
                    data_dir: dirs[k].clone(),
                });
            }
            Err(e) => {
                return json!({"processes": n, "error": format!("spawn worker {k} failed: {e}")});
            }
        }
    }
    let mut ready_infos: Vec<Value> = Vec::new();
    let mut read_errors: Vec<String> = Vec::new();
    for (k, w) in workers.iter_mut().enumerate() {
        let mut line = String::new();
        match w.stdout.read_line(&mut line) {
            Ok(_) if !line.trim().is_empty() => match serde_json::from_str::<Value>(line.trim()) {
                Ok(v) => ready_infos.push(v),
                Err(e) => {
                    read_errors.push(format!("worker {k} bad ready JSON: {e}: {}", line.trim()))
                }
            },
            Ok(_) => read_errors.push(format!("worker {k} closed stdout before ready")),
            Err(e) => read_errors.push(format!("worker {k} read error: {e}")),
        }
    }
    let wall_ms = spawn_t0.elapsed().as_secs_f64() * 1000.0;
    // Sample all live workers while they are parked at the barrier.
    let mut proc_memories: Vec<Value> = Vec::new();
    let mut isolation: Vec<Value> = Vec::new();
    for (k, w) in workers.iter().enumerate() {
        let pid = w.child.id();
        proc_memories.push(sample_pid_memory(pid));
        let others: Vec<String> = dirs
            .iter()
            .enumerate()
            .filter(|(j, _)| *j != k)
            .map(|(_, d)| d.clone())
            .collect();
        isolation.push(isolation_check(pid, &w.data_dir, &others, exe));
    }
    let sample_wall_ms = spawn_t0.elapsed().as_secs_f64() * 1000.0;
    // Release all workers.
    for w in workers.iter_mut() {
        if let Some(mut si) = w.stdin.take() {
            let _ = si.write_all(b"\n");
            let _ = si.flush();
        }
    }
    let mut statuses: Vec<Option<i32>> = Vec::new();
    let mut stderr_tails: Vec<String> = Vec::new();
    for w in workers.iter_mut() {
        let mut rest = String::new();
        let _ = w.stdout.read_to_string(&mut rest);
        let mut err = String::new();
        if let Some(mut se) = w.stderr.take() {
            let _ = se.read_to_string(&mut err);
        }
        if !err.trim().is_empty() {
            stderr_tails.push(
                err.chars()
                    .rev()
                    .take(400)
                    .collect::<String>()
                    .chars()
                    .rev()
                    .collect(),
            );
        }
        let st = w.child.wait().ok().and_then(|s| s.code());
        statuses.push(st);
    }
    let drain_wall_ms = spawn_t0.elapsed().as_secs_f64() * 1000.0;

    let pids: Vec<u32> = workers.iter().map(|w| w.child.id()).collect();
    let distinct_pids = {
        let mut s = pids.clone();
        s.sort_unstable();
        s.dedup();
        s.len() == pids.len()
    };
    let unique_data_dirs = {
        let mut s = dirs.clone();
        s.sort();
        s.dedup();
        s.len() == dirs.len()
    };
    let all_iso_pass = isolation.iter().all(|i| i["pass"].as_bool() == Some(true));
    let all_stdout_ok = statuses.iter().all(|s| *s == Some(0)) && read_errors.is_empty();

    let mut agg_pss = 0u64;
    let mut agg_rss = 0u64;
    let mut agg_anon = 0u64;
    let mut agg_priv = 0u64;
    let mut agg_pss_anon = 0u64;
    let mut agg_pss_file = 0u64;
    for m in &proc_memories {
        agg_pss += m["pssKiB"].as_u64().unwrap_or(0);
        agg_rss += m["rssKiB"].as_u64().unwrap_or(0);
        agg_anon += m["anonymousMiB"].as_f64().unwrap_or(0.0).round() as u64;
        agg_priv += m["privateDirtyMiB"].as_f64().unwrap_or(0.0).round() as u64;
        agg_pss_anon += m["pssAnonMiB"].as_f64().unwrap_or(0.0).round() as u64;
        agg_pss_file += m["pssFileMiB"].as_f64().unwrap_or(0.0).round() as u64;
    }
    let _ = (agg_anon, agg_priv, agg_pss_anon, agg_pss_file);
    let agg_pss_mib = round3(agg_pss as f64 / 1024.0);
    let agg_rss_mib = round3(agg_rss as f64 / 1024.0);
    let mean = |total: u64| round3(total as f64 / 1024.0 / n as f64);
    let total_viewports: u64 = ready_infos
        .iter()
        .map(|r| r["viewports"].as_u64().unwrap_or(0))
        .sum();
    let work_elapsed_max = ready_infos
        .iter()
        .map(|r| r["elapsedMs"].as_f64().unwrap_or(0.0))
        .fold(0.0f64, f64::max);
    let mean_work_ms = if ready_infos.is_empty() {
        0.0
    } else {
        ready_infos
            .iter()
            .map(|r| r["elapsedMs"].as_f64().unwrap_or(0.0))
            .sum::<f64>()
            / ready_infos.len() as f64
    };
    let workers_out: Vec<Value> = ready_infos
        .iter()
        .enumerate()
        .map(|(k, r)| {
            json!({
                "pid": r["pid"], "dataDir": r["dataDir"], "viewports": r["viewports"],
                "digestOfViewportDigests": r["digestOfViewportDigests"],
                "elapsedMs": r["elapsedMs"],
                "maxMessagesParsedPerViewport": r["maxMessagesParsedPerViewport"],
                "diskReads": r["diskReads"], "diskBytesRead": r["diskBytesRead"],
                "cacheEvictions": r["cacheEvictions"], "activeChannel": r["activeChannel"],
                "selfMemory": r["selfMemory"],
                "procMemory": proc_memories.get(k).cloned().unwrap_or(json!(null)),
                "isolation": isolation.get(k).cloned().unwrap_or(json!(null)),
            })
        })
        .collect();
    json!({
        "processes": n,
        "wallMs": round3(wall_ms),
        "wallAfterSampleMs": round3(sample_wall_ms),
        "wallIncludingDrainMs": round3(drain_wall_ms),
        "workerElapsedMeanMs": round3(mean_work_ms),
        "workerElapsedMaxMs": round3(work_elapsed_max),
        "totalViewports": total_viewports,
        "viewportsPerSecondAtReadyWall": if wall_ms > 0.0 { round3(total_viewports as f64 / (wall_ms / 1000.0)) } else { 0.0 },
        "aggregate": {
            "pssKiB": agg_pss, "pssMiB": agg_pss_mib,
            "rssKiB": agg_rss, "rssMiB": agg_rss_mib,
            "meanPerProcessPssMiB": mean(agg_pss),
            "meanPerProcessRssMiB": mean(agg_rss),
            "worstWorkerPssMiB": proc_memories.iter().filter_map(|m| m["pssMiB"].as_f64()).fold(0.0f64, f64::max),
        },
        "isolation": {
            "distinctPids": distinct_pids,
            "uniqueDataDirs": unique_data_dirs,
            "allWorkersIsolated": all_iso_pass,
            "allExitZero": all_stdout_ok,
            "readErrors": read_errors,
            "stderrTails": stderr_tails,
            "checks": isolation,
        },
        "workers": workers_out,
    })
}

pub fn cmd_concurrency(args: &[String]) -> i32 {
    let corpus = PathBuf::from(req_arg(args, "--corpus"));
    let data = PathBuf::from(req_arg(args, "--data"));
    let out = PathBuf::from(req_arg(args, "--out"));
    let work = PathBuf::from(
        arg(args, "--work")
            .unwrap_or_else(|| "/tmp/opencode/ozma-discord-native/concurrency".to_string()),
    );
    let procs: Vec<usize> = arg(args, "--procs")
        .unwrap_or_else(|| "1,4,8".to_string())
        .split(',')
        .filter_map(|s| s.trim().parse().ok())
        .collect();
    let expected_digest = arg(args, "--expected-digest");
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("ozchat"));
    let exe = fs::canonicalize(&exe).unwrap_or(exe);
    let _ = fs::create_dir_all(&work);
    let mut runs: Vec<Value> = Vec::new();
    let mut all_digests: Vec<String> = Vec::new();
    for n in &procs {
        let r = run_n(&exe, &corpus, &data, &work, *n);
        if let Some(ws) = r["workers"].as_array() {
            for w in ws {
                if let Some(d) = w["digestOfViewportDigests"].as_str() {
                    all_digests.push(d.to_string());
                }
            }
        }
        runs.push(r);
    }
    let first_digest = all_digests.first().cloned().unwrap_or_default();
    let all_same = !all_digests.is_empty() && all_digests.iter().all(|d| *d == first_digest);
    let expected_match = match &expected_digest {
        Some(exp) => *exp == first_digest,
        None => true,
    };
    let all_isolation_pass = runs.iter().all(|r| {
        r["isolation"]["allWorkersIsolated"].as_bool() == Some(true)
            && r["isolation"]["allExitZero"].as_bool() == Some(true)
    });
    let base_pss = runs
        .first()
        .and_then(|r| r["aggregate"]["pssMiB"].as_f64())
        .unwrap_or(0.0);
    let scaling: Vec<Value> = runs
        .iter()
        .map(|r| {
            let pss = r["aggregate"]["pssMiB"].as_f64().unwrap_or(0.0);
            json!({
                "processes": r["processes"],
                "aggregatePssMiB": pss,
                "meanPerProcessPssMiB": r["aggregate"]["meanPerProcessPssMiB"],
                "aggregateRssMiB": r["aggregate"]["rssMiB"],
                "wallMs": r["wallMs"],
                "viewportsPerSecond": r["viewportsPerSecondAtReadyWall"],
                "pssRatioVsSingle": if base_pss > 0.0 { round3(pss / base_pss) } else { 0.0 },
            })
        })
        .collect();
    let result = json!({
        "generatedBy": "ozchat concurrency (native optimized open-mode workers)",
        "variant": "native-optimized",
        "corpus": corpus.display().to_string(),
        "data": data.display().to_string(),
        "workload": "same 1,695-viewport scroll benchmark sequence per worker (48 warmup + 480 random + sequential paging + 120 narrow)",
        "processCounts": procs,
        "digestConsistentAcrossAllWorkers": all_same,
        "digestOfViewportDigests": first_digest,
        "expectedDigest": expected_digest,
        "expectedDigestMatched": expected_match,
        "allIsolationChecksPass": all_isolation_pass,
        "aggregate": {
            "allWorkersDigestMatch": all_same && expected_match,
            "allIsolationPass": all_isolation_pass,
            "scaling": scaling,
        },
        "runs": runs,
    });
    if let Some(parent) = out.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut s = serde_json::to_string_pretty(&result).unwrap_or_default();
    s.push('\n');
    let _ = fs::write(&out, s);
    for r in &runs {
        println!(
            "concurrency n={} aggPss={}MiB meanPss={}MiB aggRss={}MiB wall={}ms iso={} digestOk={}",
            r["processes"],
            r["aggregate"]["pssMiB"],
            r["aggregate"]["meanPerProcessPssMiB"],
            r["aggregate"]["rssMiB"],
            r["wallMs"],
            r["isolation"]["allWorkersIsolated"],
            all_same
        );
    }
    println!(
        "concurrency: digestConsistent={} expectedDigestMatched={} allIsolationPass={}",
        all_same, expected_match, all_isolation_pass
    );
    if all_same && expected_match && all_isolation_pass {
        0
    } else {
        1
    }
}
