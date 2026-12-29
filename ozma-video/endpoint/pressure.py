"""Linux studio pressure sampler. All counters are interval deltas; RSS is a
sum across processes (shared pages may count more than once). Short-lived
tasks between polls can be missed. No process names or arguments are logged.
"""
from collections import deque
from heapq import heappush, heapreplace
import os
from threading import Event, Thread
from time import monotonic, time_ns


def _read(path):
    try:
        with open(path, 'rb', buffering=0) as f:
            return f.read(16384)
    except OSError:  # exited, unavailable kernel feature or restricted procfs
        return b''


def _system():
    gauges, counters = {}, {}
    cpu = _read('/proc/stat').splitlines()
    if cpu and cpu[0].startswith(b'cpu '):
        ticks = list(map(int, cpu[0].split()[1:9]))  # exclude guest duplicates
        counters.update(total=sum(ticks), idle=ticks[3], iowait=ticks[4])
    for line in _read('/proc/meminfo').splitlines():
        key, _, value = line.partition(b':')
        if key in (b'MemAvailable', b'MemTotal', b'SwapFree', b'SwapTotal'):
            gauges[key.decode() + 'KiB'] = int(value.split()[0])
    for resource in ('cpu', 'memory', 'io'):
        for line in _read('/proc/pressure/' + resource).splitlines():
            kind, _, total = line.partition(b' total=')
            if total.strip().isdigit():
                counters[resource + kind.split()[0].decode().title() + 'PsiUs'] = int(total)
    return gauges, counters


def _tree():
    pending, seen = [os.getpid()], set()
    rss = threads = 0
    counters = {}
    while pending:
        pid = pending.pop()
        if pid in seen:
            continue
        seen.add(pid)
        base = f'/proc/{pid}'
        # comm can contain spaces and parentheses. Field 3 starts after it.
        stat = _read(base + '/stat').rpartition(b')')[2].split()
        if len(stat) < 22:
            continue
        ident = (pid, int(stat[19]))  # start tick distinguishes reused PIDs
        # Fields 10 and 12 exclude waited-for children, sampled separately.
        counters[ident, 'minorFaults'] = int(stat[7])
        counters[ident, 'majorFaults'] = int(stat[9])
        counters[ident, 'cpuTicks'] = int(stat[11]) + int(stat[12])
        rss += int(stat[21])
        for line in _read(base + '/io').splitlines():
            key, _, value = line.partition(b':')
            if key in (b'read_bytes', b'write_bytes', b'rchar', b'wchar'):
                counters[ident, key.decode()] = int(value)
        # Both children and scheduler run-queue delay are per thread.
        try:
            tids = os.listdir(base + '/task')
        except OSError:
            continue
        threads += len(tids)
        for tid in tids:
            task = base + '/task/' + tid
            pending.extend(map(int, _read(task + '/children').split()))
            sched = _read(task + '/schedstat').split()
            if len(sched) >= 2:
                counters[(ident, tid), 'waitNs'] = int(sched[1])
    return {'processes': len(seen), 'threads': threads,
            'rssKiB': rss * os.sysconf('SC_PAGE_SIZE') // 1024}, counters


class Pressure:
    """Call start before launching fixtures, then stop for a JSON-ready report.

    treeCpuPct uses 100% per core. schedWaitMs sums runnable time waiting for
    CPU across threads and can exceed wall time. topThreadWaitMs lists up to
    five largest positive per-thread interval sums, not individual wakeups.
    monotonicMs and wallMs (Unix epoch) mark the poll in milliseconds.
    Missing counters are omitted.
    """

    def start(self):
        if getattr(self, '_thread', None) and self._thread.is_alive():
            raise RuntimeError('Pressure already running')
        self._done = Event()
        self._samples = deque(maxlen=240)
        self._count = 0
        self._peaks = {}
        self._totals = {}
        self._start = self._last = monotonic()
        _, self._host = _system()
        _, self._tasks = _tree()
        self._thread = Thread(target=self._run, name='studio-pressure', daemon=True)
        self._thread.start()

    def _run(self):
        while True:
            done = self._done.wait(max(0, self._last + .25 - monotonic()))
            now = monotonic()
            dt = now - self._last
            if done and dt < .025 and self._count:
                return
            wall_ms = time_ns() // 1_000_000
            host, counters = _system()
            tree, tasks = _tree()
            delta = {k: max(0, v - self._host[k]) for k, v in counters.items() if k in self._host}
            total = delta.pop('total', 0)
            idle, io = delta.pop('idle', 0), delta.pop('iowait', 0)
            if total:
                host['cpuBusyPct'] = round(100 * max(0, total - idle - io) / total, 2)
                host['cpuIoWaitPct'] = round(100 * io / total, 2)
            # Difference each task separately so exits cannot erase siblings'
            # work. New descendants start at zero; existing ones were baselined.
            waits = []
            for key, value in tasks.items():
                metric = key[1]
                change = max(0, value - self._tasks.get(key, 0))
                delta[metric] = delta.get(metric, 0) + change
                if metric == 'waitNs' and change:
                    if len(waits) < 5:
                        heappush(waits, change)
                    elif change > waits[0]:
                        heapreplace(waits, change)
            if 'cpuTicks' in delta:
                delta['treeCpuMs'] = delta.pop('cpuTicks') * 1000 / os.sysconf('SC_CLK_TCK')
                tree['treeCpuPct'] = round(delta['treeCpuMs'] / (10 * dt), 2)
            if 'waitNs' in delta:
                delta['schedWaitMs'] = round(delta.pop('waitNs') / 1e6, 3)
                tree['maxThreadWaitMs'] = round(max(waits, default=0) / 1e6, 3)
            for k, v in delta.items():
                self._totals[k] = self._totals.get(k, 0) + v
            row = {**host, **tree, **delta}
            for k, v in row.items():
                self._peaks[k] = max(self._peaks.get(k, v), v)
            if 'schedWaitMs' in delta:
                row['topThreadWaitMs'] = [round(ns / 1e6, 3) for ns in sorted(waits, reverse=True)]
            self._samples.append(dict(row, atMs=round((now - self._start) * 1000),
                                      monotonicMs=round(now * 1000, 3), wallMs=wall_ms,
                                      intervalMs=round(dt * 1000, 2)))
            self._count += 1
            self._last, self._host, self._tasks = now, counters, tasks
            if done:
                return

    def stop(self):
        self._done.set()
        self._thread.join()
        return {'sampleCount': self._count, 'peaks': self._peaks,
                'totals': self._totals, 'samples': list(self._samples)}
