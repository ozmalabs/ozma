"""Run from repo root: python3 -m scripts.benchmark_appliance_inference"""

import json
import math
import platform
import random
import resource
import sys
import threading
import time
from dataclasses import asdict
from pathlib import Path

from controller.appliance_inference import PCM, Offer, Policy, Request, Slot


FRAMES = 500
PERIOD = 0.020
SEED = 606
MINIMUM = {'precision': 0.98, 'recall': 0.98}
MAXIMUM = {'false_per_hour': 0, 'p50_ms': 2, 'p95_ms': 5, 'dropped': 0,
           'peak_rss_kib': 65536, 'socket_attempts': 0}


def corpus():
    rng = random.Random(SEED)
    for i in range(FRAMES):
        frequency = (1000, 0, 440, 950, 1050)[i % 5]
        amplitude = rng.randint(1500, 8000)
        yield frequency == 1000, PCM.pack(*(
            round(amplitude * math.sin(2 * math.pi * frequency * n / 16000))
            + rng.randint(-500, 500) for n in range(320)
        ))


def playback(done, frames, counts):
    # Two synthetic tracks mixed to a discard sink at real-time cadence.
    deadline = time.monotonic()
    while not done.is_set():
        i = counts['mixed'] % len(frames)
        a = PCM.unpack(frames[i][1])
        b = PCM.unpack(frames[i - 1][1])
        PCM.pack(*((x + y) // 2 for x, y in zip(a, b)))
        counts['mixed'] += 1
        deadline += PERIOD
        done.wait(max(0, deadline - time.monotonic()))


def counter(path):
    try:
        return int(Path(path).read_text())
    except (OSError, ValueError):
        return None


def telemetry():
    return {
        'package0_energy_uj': counter('/sys/class/powercap/intel-rapl:0/energy_uj'),
        'cpu0_package_throttle_count': counter(
            '/sys/devices/system/cpu/cpu0/thermal_throttle/package_throttle_count'),
    }


def run(concurrent, attempts):
    frames = list(corpus())
    offer = Offer('cpu', 'model', Request(), 'local', time.monotonic() + 30)
    slot = Slot(offer)
    policy = Policy(input_granted=True)
    lease = slot.acquire(Request(), policy, 20)
    done = threading.Event()
    counts = {'mixed': 0}
    worker = threading.Thread(target=playback, args=(done, frames, counts))
    before = telemetry()
    latencies = []
    tp = fp = dropped = 0
    if concurrent:
        worker.start()
    try:
        start = time.monotonic()
        for i, (label, frame) in enumerate(frames):
            due = start + i * PERIOD
            time.sleep(max(0, due - time.monotonic()))
            event = slot.observe(lease, frame, policy)
            elapsed = time.monotonic() - due
            latencies.append(elapsed * 1000)
            if elapsed >= PERIOD:
                dropped += 1
            elif event:
                tp += label
                fp += not label
    finally:
        slot.stop(lease)
        done.set()
        if concurrent:
            worker.join()
    after = telemetry()
    latencies.sort()
    positives = sum(label for label, _ in frames)
    metrics = {
        'tp': tp, 'fp': fp, 'fn': positives - tp,
        'precision': tp / max(1, tp + fp), 'recall': tp / positives,
        'false_per_hour': fp * 3600 / (FRAMES * PERIOD),
        'p50_ms': round(latencies[math.ceil(FRAMES * .50) - 1], 4),
        'p95_ms': round(latencies[math.ceil(FRAMES * .95) - 1], 4),
        'dropped': dropped, 'playback_frames': counts['mixed'],
        'peak_rss_kib': resource.getrusage(resource.RUSAGE_SELF).ru_maxrss,
        'socket_attempts': len(attempts),
    }
    for key, value in before.items():
        metrics[key] = (after[key] - value if value is not None and
                        after[key] is not None and after[key] >= value else None)
    metrics['passed'] = (all(metrics[k] >= v for k, v in MINIMUM.items()) and
                         all(metrics[k] <= v for k, v in MAXIMUM.items()) and
                         (not concurrent or counts['mixed'] >= FRAMES * .99))
    return metrics


if __name__ == '__main__':
    attempts = []

    def offline(event, args):
        if event.startswith('socket.'):
            attempts.append(event)
            raise PermissionError('offline benchmark')

    sys.addaudithook(offline)
    print(json.dumps(dict(seed=SEED, frames=FRAMES, period=PERIOD, minimum=MINIMUM,
                          maximum=MAXIMUM, minimum_playback_frames=FRAMES * .99,
                          python=platform.python_version(), arch=platform.machine(),
                          request=asdict(Request()))), flush=True)
    results = {mode: run(mode == 'playback', attempts) for mode in ('idle', 'playback')}
    print(json.dumps(results, indent=2))
    sys.exit(int(not all(row['passed'] for row in results.values())))
