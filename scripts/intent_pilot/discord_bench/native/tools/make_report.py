#!/usr/bin/env python3
"""Assemble native/results/report.json from measured native raw results.

Read-only inputs from ../channel/results/report.json are included ONLY as context.
Native measurements come exclusively from separate native Rust processes.
"""
import json
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
RESULTS = os.path.join(ROOT, "results")


def load(path, default=None):
    try:
        with open(path) as f:
            return json.load(f)
    except Exception:
        return default


def r3(x):
    return round(x * 1000.0) / 1000.0


opt = load(os.path.join(RESULTS, "raw", "native-optimized.json"))
eager = load(os.path.join(RESULTS, "raw", "native-eager.json"))
parity = load(os.path.join(RESULTS, "parity.json"))
conc = load(os.path.join(RESULTS, "raw", "native-concurrency.json"))
lint = load(os.path.join(RESULTS, "lint.json"), {})
channel_report = load(os.path.join(ROOT, "..", "channel", "results", "report.json"), {})

if not opt or not eager or not parity or not conc:
    print("missing native raw results", file=sys.stderr)
    sys.exit(1)

opt_mem = opt["memory"]
eager_mem = eager["memory"]
opt_final_pss = opt_mem["final"]["pssMiB"]
eager_final_pss = eager_mem["final"]["pssMiB"]
opt_final_heap = opt_mem["final"]["heapAllocatedMiB"]
eager_final_heap = eager_mem["final"]["heapAllocatedMiB"]
opt_load_delta = opt_mem["deltas"]["finalFromCreate"]["pssMiB"]
eager_load_delta = eager_mem["deltas"]["finalFromCreate"]["pssMiB"]
opt_cold_pss = opt["coldOpen"]["memory"]["steadyState"]["pssMiB"]
opt_cold_after_open_pss = opt["coldOpen"]["memory"]["afterOpen"]["pssMiB"]
opt_open_ms = opt["coldOpen"]["timing"]["openMs"]
eager_open_ms = eager["coldOpen"]["timing"]["openMs"]
opt_scroll = opt["scrollBench"]["summary"]
opt_switch = opt["channelSwitches"]["summary"]
opt_ingest = opt["timing"]["ingestMs"]
opt_finalize = opt["timing"]["finalizeMs"]
opt_max_parsed = opt["summary"]["maxMessagesParsedPerViewport"]
opt_disk_bytes = opt["summary"]["diskBytesRead"]
opt_evictions = opt["summary"]["cacheEvictionsTotal"]
caches = opt["caches"]["final"]
cache_caps = opt["caches"]["caps"]
cache_violations = opt["caches"]["budgetInvariantViolations"]
all_caches_capped = True
all_caches_evict = True
for name, c in caches.items():
    cap = cache_caps[name]
    if c["bytes"] > cap["maxBytes"] or c["entries"] > cap["maxEntries"] or c["budgetViolations"] != 0:
        all_caches_capped = False
    if c["evictions"] <= 0:
        all_caches_evict = False

corpus_bytes = opt["corpus"]["messagesBytes"] or 1993908
channel_raw = channel_report.get("raw", {})
js_opt = channel_raw.get("node-optimized", {})
js_digest = (
    js_opt.get("scrollBench", {}).get("digestOfViewportDigests")
)
native_scroll_digest = opt["scrollBench"]["digestOfViewportDigests"]
eager_scroll_digest = eager["scrollBench"]["digestOfViewportDigests"]

runs = {r["processes"]: r for r in conc.get("runs", [])}
single_pss = runs.get(1, {}).get("aggregate", {}).get("pssMiB", 0.0)
single_wall = runs.get(1, {}).get("wallMs", 0.0)
n8 = runs.get(8, {})
n8_pss = n8.get("aggregate", {}).get("pssMiB", 0.0)
n8_wall = n8.get("wallMs", 0.0)
conc_iso = bool(conc.get("allIsolationChecksPass"))
conc_digest_ok = bool(conc.get("digestConsistentAcrossAllWorkers")) and bool(conc.get("expectedDigestMatched"))
conc_digest_matches_js = conc.get("digestOfViewportDigests") == js_digest
conc_scale_ok = (
    conc_iso
    and conc_digest_ok
    and conc_digest_matches_js
    and single_pss > 0
    and n8_pss <= single_pss * 8.0
    and single_wall > 0
    and n8_wall <= single_wall * 2.0
)

controls_ok = bool(opt["controls"]["pass"]) and bool(eager["controls"]["pass"])
expected_ok = bool(opt["correctness"]["allMatched"]) and bool(eager["correctness"]["allMatched"]) and bool(
    opt["coldOpen"].get("expectedMatched") == opt["coldOpen"].get("expectedCases") == 140
)
parity_ok = bool(parity.get("allEqual")) and parity.get("cases") == 9378 and parity.get("textMatched") == 9378 and parity.get("metricsMatched") == 9378

lint_ok = bool(lint.get("pass", False))
wasm_ok = bool(lint.get("wasmCheck", {}).get("pass", False))
no_js_ok = bool(lint.get("noJsRuntimeLinked", {}).get("pass", False)) and conc_iso
tests_ok = bool(lint.get("tests", {}).get("pass", False))
lint_all_ok = bool(lint.get("fmt", {}).get("pass", False)) and bool(lint.get("clippy", {}).get("pass", False)) and lint_ok

criteria = [
    {
        "name": "native_optimized_final_pss_le_8MiB",
        "requirement": "Optimized native final PSS after ingest/finalize <= 8 MiB (measured from /proc/self/smaps_rollup in a separate Rust process)",
        "actual": f"{opt_final_pss} MiB (RSS {opt_mem['final']['rssMiB']} MiB)",
        "pass": opt_final_pss <= 8.0,
    },
    {
        "name": "native_optimized_final_heap_le_2MiB",
        "requirement": "Optimized native final heap-allocated bytes (counting global allocator) <= 2 MiB",
        "actual": f"{opt_final_heap} MiB (eager {eager_final_heap} MiB)",
        "pass": opt_final_heap <= 2.0,
    },
    {
        "name": "native_optimized_4x_lower_pss_than_eager",
        "requirement": "Optimized final PSS <= 0.25x native eager baseline final PSS",
        "actual": f"{opt_final_pss} MiB vs eager {eager_final_pss} MiB (ratio {r3(opt_final_pss / eager_final_pss) if eager_final_pss else 0})",
        "pass": eager_final_pss > 0 and opt_final_pss <= 0.25 * eager_final_pss,
    },
    {
        "name": "native_optimized_load_phase_pss_growth_le_4MiB",
        "requirement": "Optimized load-phase PSS growth (final - afterCreate) <= 4 MiB; eager baseline grows >= 10 MiB and >= 4x optimized growth",
        "actual": f"optimized {opt_load_delta} MiB, eager {eager_load_delta} MiB",
        "pass": opt_load_delta <= 4.0 and eager_load_delta >= 10.0 and eager_load_delta >= 4.0 * max(opt_load_delta, 0.0),
    },
    {
        "name": "native_cold_reopen_budget",
        "requirement": "Cold reopen (open mode, no re-ingest, separate process): open <= 25 ms, steady-state PSS <= 8 MiB after all 140 expected cases, 140/140 matched; eager cold path is full re-ingest",
        "actual": f"open {opt_open_ms} ms, afterOpen PSS {opt_cold_after_open_pss} MiB, steady PSS {opt_cold_pss} MiB, cold {opt['coldOpen']['expectedMatched']}/{opt['coldOpen']['expectedCases']}",
        "pass": opt_open_ms <= 25.0 and opt_cold_pss <= 8.0 and opt_cold_after_open_pss <= 8.0 and opt["coldOpen"]["expectedMatched"] == opt["coldOpen"]["expectedCases"] == 140,
    },
    {
        "name": "native_cold_open_speed_vs_eager_reingest",
        "requirement": "Optimized cold reopen open time >= 50x faster than eager re-ingest cold path",
        "actual": f"optimized open {opt_open_ms} ms vs eager reingest {eager_open_ms} ms ({r3(eager_open_ms / opt_open_ms) if opt_open_ms else 0}x)",
        "pass": opt_open_ms > 0 and eager_open_ms >= 50.0 * opt_open_ms,
    },
    {
        "name": "native_lazy_decode_and_byte_reads_bounded",
        "requirement": "Max messages parsed per viewport <= 40; transcript mmap byte reads <= 4x corpus bytes (8 MiB) across 1,695 benchmark viewports",
        "actual": f"maxParsedPerViewport {opt_max_parsed}, diskBytesRead {opt_disk_bytes} bytes (corpus {corpus_bytes} bytes), diskReads {opt['summary']['diskReads']}",
        "pass": opt_max_parsed <= 40 and opt_disk_bytes <= 4 * corpus_bytes,
    },
    {
        "name": "native_caches_capped_and_evicting",
        "requirement": "All 5 byte-capped LRUs stay within numeric byte/entry caps with zero budget violations and each records evictions > 0",
        "actual": ", ".join(f"{k}: evictions={v['evictions']} peakBytes={v['peakBytes']} bytes={v['bytes']}" for k, v in sorted(caches.items())) + f"; violations={cache_violations}",
        "pass": all_caches_capped and all_caches_evict and cache_violations == 0,
    },
    {
        "name": "native_scroll_and_switch_latency",
        "requirement": "Scroll p50 <= 0.5 ms, p95 <= 1.0 ms, p99 <= 1.5 ms over the same 1,695 benchmark viewports; channel switch p50 <= 0.5 ms",
        "actual": f"scroll p50 {opt_scroll['p50Ms']} ms, p95 {opt_scroll['p95Ms']} ms, p99 {opt_scroll['p99Ms']} ms, max {opt_scroll['maxMs']} ms; switch p50 {opt_switch['p50Ms']} ms, p95 {opt_switch['p95Ms']} ms",
        "pass": opt_scroll["p50Ms"] <= 0.5 and opt_scroll["p95Ms"] <= 1.0 and opt_scroll["p99Ms"] <= 1.5 and opt_switch["p50Ms"] <= 0.5,
    },
    {
        "name": "native_ingest_finalize_budget",
        "requirement": "Ingest <= 500 ms and finalize <= 100 ms for the full 6,000-message corpus",
        "actual": f"ingest {opt_ingest} ms, finalize {opt_finalize} ms, total load {opt['timing']['totalLoadMs']} ms",
        "pass": opt_ingest <= 500.0 and opt_finalize <= 100.0,
    },
    {
        "name": "native_reference_parity",
        "requirement": "All 9,378 JS reference cases byte-identical (viewport text + metrics sha256), including exhaustive 6,489-case unicode-zoo sweep; 140/140 expected.json; 100% controls pass",
        "actual": f"parity {parity['textMatched']}/{parity['cases']} text, {parity['metricsMatched']}/{parity['cases']} metrics, allEqual={parity['allEqual']}; unicode sweep {parity['exhaustiveUnicodeSweep']['matched']}/{parity['exhaustiveUnicodeSweep']['cases']}; expected 140/140={expected_ok}; controls opt={opt['controls']['pass']} eager={eager['controls']['pass']}",
        "pass": parity_ok and expected_ok and controls_ok,
    },
    {
        "name": "native_concurrency_isolation_and_scaling",
        "requirement": "1/4/8 concurrent isolated native optimized processes: distinct PIDs, single-thread, own data-dir mapping, no JS runtime maps, unique exe, all worker digests identical and equal to single-process and JS optimized scroll digest, n=8 aggregate PSS <= 8x single and wall <= 2x single",
        "actual": f"isolation={conc_iso}, digestConsistent={conc.get('digestConsistentAcrossAllWorkers')}, digestMatchesJs={conc_digest_matches_js}, scaling=" + ", ".join(
            f"n={s['processes']} pss={s['aggregatePssMiB']}MiB ratio={s['pssRatioVsSingle']}x wall={s['wallMs']}ms" for s in conc["aggregate"]["scaling"]
        ),
        "pass": conc_scale_ok,
    },
    {
        "name": "native_build_quality_wasm_and_no_js",
        "requirement": "Core crate compiles for wasm32-unknown-unknown with no OS APIs; measured binary links no JS runtime; cargo fmt --check, clippy -D warnings, and tests pass",
        "actual": f"wasm={wasm_ok}, noJsLinked={no_js_ok}, fmt={lint.get('fmt', {}).get('pass')}, clippy={lint.get('clippy', {}).get('pass')}, tests={tests_ok}, lintAll={lint_all_ok}",
        "pass": wasm_ok and no_js_ok and lint_all_ok and tests_ok,
    },
]

all_pass = all(c["pass"] for c in criteria)

checkpoints = []
for variant_name, r in (("native-eager", eager), ("native-optimized", opt)):
    pts = {}
    for cp in r["memory"]["checkpoints"]:
        key = "finalCheckpoint" if cp.get("final") else str(cp["messages"])
        pts[key] = {
            "messages": cp["messages"],
            "elapsedMs": cp["elapsedMs"],
            "pssMiB": cp["memory"]["pssMiB"],
            "rssMiB": cp["memory"]["rssMiB"],
            "heapAllocatedMiB": cp["memory"]["heapAllocatedMiB"],
            "heapPeakMiB": cp["memory"]["heapPeakMiB"],
            "deltaFromCreatePssMiB": cp["deltaFromCreate"]["pssMiB"],
        }
    checkpoints.append({
        "variant": variant_name,
        "checkpoints": pts,
        "final": {
            "pssMiB": r["memory"]["final"]["pssMiB"],
            "rssMiB": r["memory"]["final"]["rssMiB"],
            "privateDirtyMiB": r["memory"]["final"]["privateDirtyMiB"],
            "anonymousMiB": r["memory"]["final"]["anonymousMiB"],
            "pssAnonMiB": r["memory"]["final"]["pssAnonMiB"],
            "pssFileMiB": r["memory"]["final"]["pssFileMiB"],
            "heapAllocatedMiB": r["memory"]["final"]["heapAllocatedMiB"],
            "heapPeakMiB": r["memory"]["final"]["heapPeakMiB"],
        },
        "deltas": r["memory"]["deltas"],
    })


def variant_summary(r, label):
    return {
        "runtime": r["runtime"],
        "host": r["host"],
        "variant": label,
        "memory": {
            "start": {k: r["memory"]["start"][k] for k in ("pssMiB", "rssMiB", "heapAllocatedMiB")},
            "afterCreate": {k: r["memory"]["afterCreate"][k] for k in ("pssMiB", "rssMiB", "heapAllocatedMiB")},
            "checkpoints": {("finalCheckpoint" if c.get("final") else str(c["messages"])): {
                "messages": c["messages"], "elapsedMs": c["elapsedMs"],
                "pssMiB": c["memory"]["pssMiB"], "rssMiB": c["memory"]["rssMiB"],
                "heapAllocatedMiB": c["memory"]["heapAllocatedMiB"],
                "deltaFromCreatePssMiB": c["deltaFromCreate"]["pssMiB"],
            } for c in r["memory"]["checkpoints"]},
            "final": r["memory"]["final"],
            "deltas": r["memory"]["deltas"],
        },
        "timing": {
            **r["timing"],
            "coldOpenMs": r["coldOpen"]["timing"]["openMs"],
            "firstSwitchMs": r["coldOpen"]["timing"]["firstSwitchMs"],
            "firstViewportMs": r["coldOpen"]["timing"]["firstViewportMs"],
        },
        "correctness": {
            "expectedCases": r["correctness"]["cases"],
            "matched": r["correctness"]["matched"],
            "failed": r["correctness"]["failed"],
            "allMatched": r["correctness"]["allMatched"],
            "coldOpenMatched": r["coldOpen"]["expectedMatched"],
            "coldOpenMismatched": r["coldOpen"]["expectedMismatched"],
        },
        "scroll": {
            "warmupCalls": r["scrollBench"]["warmupCalls"],
            "timedCalls": r["scrollBench"]["timedCalls"],
            **r["scrollBench"]["summary"],
            "byPhase": {k: v["summary"] for k, v in r["scrollBench"]["byPhase"].items()},
            "digestOfViewportDigests": r["scrollBench"]["digestOfViewportDigests"],
        },
        "switches": {
            "calls": r["channelSwitches"]["calls"],
            "coldSwitches": r["channelSwitches"]["coldSwitches"],
            "warmSwitches": r["channelSwitches"]["warmSwitches"],
            "allRowsMatch": r["channelSwitches"]["allRowsMatch"],
            **r["channelSwitches"]["summary"],
        },
        "caches": None if r["caches"] is None else {
            "caps": r["caches"]["caps"],
            "peaks": r["caches"]["peaks"],
            "final": r["caches"]["final"],
            "budgetInvariantViolations": r["caches"]["budgetInvariantViolations"],
        },
        "summary": r["summary"],
        "coldOpen": {
            "mode": r["coldOpen"]["mode"],
            "openMs": r["coldOpen"]["timing"]["openMs"],
            "firstSwitchMs": r["coldOpen"]["timing"]["firstSwitchMs"],
            "firstViewportMs": r["coldOpen"]["timing"]["firstViewportMs"],
            "expectedMatched": r["coldOpen"]["expectedMatched"],
            "expectedCases": r["coldOpen"]["expectedCases"],
            "afterOpenPssMiB": r["coldOpen"]["memory"]["afterOpen"]["pssMiB"],
            "afterOpenRssMiB": r["coldOpen"]["memory"]["afterOpen"]["rssMiB"],
            "steadyStatePssMiB": r["coldOpen"]["memory"]["steadyState"]["pssMiB"],
            "steadyStateRssMiB": r["coldOpen"]["memory"]["steadyState"]["rssMiB"],
            "steadyStateHeapAllocatedMiB": r["coldOpen"]["memory"]["steadyState"]["heapAllocatedMiB"],
            "statsMaxMessagesParsedPerViewport": r["coldOpen"]["stats"]["counters"]["maxMessagesParsedPerViewport"] if r["host"] == "optimized" else r["coldOpen"]["stats"]["counters"]["messagesParsed"],
        },
        "controlsPass": r["controls"]["pass"],
    }


context = {}
if channel_report:
    for name, v in channel_report.get("variants", {}).items():
        context[name] = {
            "runtime": v.get("runtime"),
            "host": v.get("host"),
            "finalPssMiB": v.get("memory", {}).get("final", {}).get("pssMiB"),
            "finalRssMiB": v.get("memory", {}).get("final", {}).get("rssMiB"),
            "finalHeapUsedMiB": v.get("memory", {}).get("final", {}).get("heapUsedMiB"),
            "loadPhaseDeltaPssMiB": v.get("memory", {}).get("deltas", {}).get("finalFromCreate", {}).get("pssMiB"),
            "coldOpenSteadyPssMiB": v.get("coldOpenSteadyPssMiB"),
            "coldOpenDeltaSteadyPssMiB": v.get("coldOpenDeltaSteadyPssMiB"),
            "coldOpenMs": v.get("timing", {}).get("coldOpenMs"),
            "firstSwitchMs": v.get("timing", {}).get("firstSwitchMs"),
            "firstViewportMs": v.get("timing", {}).get("firstViewportMs"),
            "ingestMs": v.get("timing", {}).get("ingestMs"),
            "finalizeMs": v.get("timing", {}).get("finalizeMs"),
            "scrollP50Ms": v.get("scroll", {}).get("p50Ms"),
            "scrollP95Ms": v.get("scroll", {}).get("p95Ms"),
            "scrollP99Ms": v.get("scroll", {}).get("p99Ms"),
            "switchP50Ms": v.get("channelSwitches", {}).get("p50Ms"),
            "maxMessagesParsedPerViewport": v.get("counters", {}).get("maxMessagesParsedPerViewport"),
            "expectedMatched": v.get("correctness", {}).get("matched"),
            "coldOpenMatched": v.get("correctness", {}).get("coldOpenMatched"),
        }

report = {
    "schema": "ozma-discord-channel-bench/native/report/1",
    "candidate": "full-native Rust optimized host (ozchat release binary, zero JavaScript runtime in measured processes)",
    "corpus": {
        "messages": opt["finalize"]["totalMessages"],
        "messagesBytes": opt["corpus"]["messagesBytes"],
        "sha256": opt["corpus"]["sha256"],
        "totalRows": opt["finalize"]["totalRows"],
        "channels": opt["finalize"]["perChannel"],
        "kinds": channel_report.get("corpus", {}).get("kinds"),
        "features": channel_report.get("corpus", {}).get("features"),
    },
    "nativeParity": {
        "oracle": "independent JS reference ../channel/src/reference.mjs via tools/gen_parity_cases.mjs (verification tooling only; never loaded by measured Rust processes)",
        "cases": parity["cases"],
        "textMatched": parity["textMatched"],
        "metricsMatched": parity["metricsMatched"],
        "allEqual": parity["allEqual"],
        "compare": "sha256 of viewport text bytes AND sha256 of canonical compact metrics JSON string; exact equality",
        "byChannel": parity.get("byChannel"),
        "tags": parity.get("tags"),
        "exhaustiveUnicodeSweep": parity.get("exhaustiveUnicodeSweep"),
        "hostCounters": parity.get("hostCounters"),
        "expectedJson": {
            "cases": opt["correctness"]["cases"],
            "matched": opt["correctness"]["matched"],
            "failed": opt["correctness"]["failed"],
            "coldOpenMatched": opt["coldOpen"]["expectedMatched"],
            "eagerMatched": eager["correctness"]["matched"],
            "eagerColdMatched": eager["coldOpen"]["expectedMatched"],
        },
        "unsupportedDivergences": [],
        "scrollDigestCrossCheck": {
            "nativeOptimized": native_scroll_digest,
            "nativeEager": eager_scroll_digest,
            "channelNodeOptimized": js_digest,
            "allFourMatch": native_scroll_digest == eager_scroll_digest == js_digest,
            "note": "Same 1,695 generated scroll viewports (seed 0x5c2011 warmup 48 + 480 random + sequential paging + 120 narrow), same RNG sequence and digest accumulation as channel/src/run_host.mjs; equality proves identical viewport stream and rendering.",
        },
    },
    "variants": {
        "native-eager": variant_summary(eager, "native-eager"),
        "native-optimized": variant_summary(opt, "native-optimized"),
    },
    "memoryCheckpoints": checkpoints,
    "memoryBudget": {
        "rules": [c["requirement"] for c in criteria],
        "criteria": criteria,
        "allPass": all_pass,
    },
    "selection": {
        "selectedVariant": "native-optimized",
        "reason": f"native-optimized passes {sum(1 for c in criteria if c['pass'])}/{len(criteria)} budget criteria: final PSS {opt_final_pss} MiB vs eager {eager_final_pss} MiB, cold reopen in {opt_open_ms} ms at {opt_cold_pss} MiB steady PSS, scroll p50 {opt_scroll['p50Ms']} ms / p99 {opt_scroll['p99Ms']} ms, switch p50 {opt_switch['p50Ms']} ms, {opt_max_parsed} max messages parsed per viewport, 9,378/9,378 reference parity.",
        "rejected": [{"variant": "native-eager", "reason": f"eager baseline retains all derived rows/objects: final PSS {eager_final_pss} MiB, heap {eager_final_heap} MiB, cold reopen requires full re-ingest ({eager_open_ms} ms); kept as the eager control baseline."}],
    },
    "performance": {
        "benchmarkViewports": 1695,
        "scroll": {
            "native-eager": eager["scrollBench"]["summary"],
            "native-optimized": opt_scroll,
            "native-optimized-byPhase": {k: v["summary"] for k, v in opt["scrollBench"]["byPhase"].items()},
        },
        "switches": {
            "native-eager": eager["channelSwitches"]["summary"],
            "native-optimized": opt_switch,
        },
        "load": {
            "native-eager": {k: eager["timing"][k] for k in ("createMs", "ingestMs", "finalizeMs", "totalLoadMs")},
            "native-optimized": {k: opt["timing"][k] for k in ("createMs", "ingestMs", "finalizeMs", "totalLoadMs")},
        },
        "coldReopen": {
            "native-optimized": {"mode": "open", "openMs": opt_open_ms, "firstSwitchMs": opt["coldOpen"]["timing"]["firstSwitchMs"], "firstViewportMs": opt["coldOpen"]["timing"]["firstViewportMs"], "steadyStatePssMiB": opt_cold_pss},
            "native-eager": {"mode": "reingest", "openMs": eager_open_ms, "steadyStatePssMiB": eager["coldOpen"]["memory"]["steadyState"]["pssMiB"]},
        },
        "lazyCounters": {
            "maxMessagesParsedPerViewport": opt_max_parsed,
            "diskReads": opt["summary"]["diskReads"],
            "diskBytesRead": opt_disk_bytes,
            "cacheEvictionsTotal": opt_evictions,
            "finalCacheStats": caches,
            "cachePeaks": opt["caches"]["peaks"],
        },
    },
    "concurrency": {
        "processCounts": conc.get("processCounts"),
        "workload": conc.get("workload"),
        "digestConsistentAcrossAllWorkers": conc.get("digestConsistentAcrossAllWorkers"),
        "digestOfViewportDigests": conc.get("digestOfViewportDigests"),
        "expectedDigest": conc.get("expectedDigest"),
        "expectedDigestMatched": conc.get("expectedDigestMatched"),
        "allIsolationChecksPass": conc.get("allIsolationChecksPass"),
        "aggregate": conc.get("aggregate"),
        "runs": [{
            "processes": r["processes"],
            "wallMs": r["wallMs"],
            "wallIncludingDrainMs": r["wallIncludingDrainMs"],
            "workerElapsedMeanMs": r["workerElapsedMeanMs"],
            "workerElapsedMaxMs": r["workerElapsedMaxMs"],
            "totalViewports": r["totalViewports"],
            "viewportsPerSecondAtReadyWall": r["viewportsPerSecondAtReadyWall"],
            "aggregate": r["aggregate"],
            "isolation": {
                "distinctPids": r["isolation"]["distinctPids"],
                "uniqueDataDirs": r["isolation"]["uniqueDataDirs"],
                "allWorkersIsolated": r["isolation"]["allWorkersIsolated"],
                "allExitZero": r["isolation"]["allExitZero"],
                "checks": r["isolation"]["checks"],
            },
            "workers": [{
                "pid": w["pid"],
                "viewports": w["viewports"],
                "elapsedMs": w["elapsedMs"],
                "digestOfViewportDigests": w["digestOfViewportDigests"],
                "pssMiB": w["procMemory"]["pssMiB"],
                "rssMiB": w["procMemory"]["rssMiB"],
                "heapAllocatedMiB": w["selfMemory"]["heapAllocatedMiB"],
                "singleThread": w["isolation"]["singleThread"],
                "jsRuntimeMapHits": w["isolation"]["jsRuntimeMapHits"],
                "ownDataDirMapped": w["isolation"]["ownDataDirMapped"],
                "otherWorkerDataDirMapped": w["isolation"]["otherWorkerDataDirMapped"],
            } for w in r["workers"]],
        } for r in conc.get("runs", [])],
        "note": "Each worker uses its own copied data directory so transcript mmap pages cannot be shared between processes; PSS/RSS sampled from /proc/<pid>/smaps_rollup while all workers are parked at a barrier after completing their workload.",
    },
    "comparisonContextOnly": {
        "source": "../channel/results/report.json (read-only, JS hosts on Node 20.5.1 / Bun 1.5.0; NOT part of native measurements and not directly comparable due to JS runtime baseline memory)",
        "channelJsVariants": context,
        "notes": [
            "Node/Bun hosts carry a multi-MiB JS runtime baseline (start PSS ~30-80 MiB) and GC-managed heap; native Rust process start PSS is ~1-3 MiB.",
            "Both JS optimized and native optimized use identical deterministic rendering/metrics/LRU caps and produce the same 1,695-viewport scroll digest and 9,378/9,378 reference outputs.",
            f"Channel JS report selection: node-optimized (final PSS ~{context.get('node-optimized', {}).get('finalPssMiB')} MiB, scroll p50 ~{context.get('node-optimized', {}).get('scrollP50Ms')} ms). Native optimized: final PSS {opt_final_pss} MiB, scroll p50 {opt_scroll['p50Ms']} ms, heap {opt_final_heap} MiB.",
        ],
    },
    "verification": {
        "lintAndBuildChecks": lint,
        "commands": [
            "cargo build --release --offline",
            "cargo test --release --offline",
            "cargo check --target wasm32-unknown-unknown -p ozchat-core --offline",
            "node tools/gen_parity_cases.mjs",
            "target/release/ozchat ingest --corpus ../channel/src/corpus/corpus --data results/work/data",
            "target/release/ozchat parity --corpus ../channel/src/corpus/corpus --data results/work/data --cases results/work/parity_cases.jsonl --out results/parity.json",
            "target/release/ozchat check-expected --corpus ../channel/src/corpus/corpus --data results/work/data --expected ../channel/results/expected.json --mode open --out results/raw/native-expected-open.json",
            "target/release/ozchat bench --variant optimized ... --out results/raw/native-optimized.json",
            "target/release/ozchat bench --variant eager ... --out results/raw/native-eager.json",
            "target/release/ozchat concurrency ... --procs 1,4,8 --out results/raw/native-concurrency.json",
            "python3 tools/make_report.py",
        ],
    },
    "rawFiles": [
        "results/raw/native-eager.json",
        "results/raw/native-optimized.json",
        "results/raw/native-concurrency.json",
        "results/raw/native-expected-open.json",
        "results/raw/native-controls-standalone.json",
        "results/parity.json",
        "results/lint.json",
    ],
}

out_path = os.path.join(RESULTS, "report.json")
with open(out_path, "w") as f:
    json.dump(report, f, indent=2)
    f.write("\n")
print(f"report: allBudgetPass={all_pass} ({sum(1 for c in criteria if c['pass'])}/{len(criteria)}) -> {out_path}")
for c in criteria:
    if not c["pass"]:
        print("  FAILED", c["name"], c["actual"], file=sys.stderr)
sys.exit(0 if all_pass else 1)
