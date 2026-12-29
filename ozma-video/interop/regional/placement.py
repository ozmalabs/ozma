"""EM: local admission and verified execution for the exact EF synthetic fixture."""

import csv
from dataclasses import dataclass, replace
import hashlib
import json
import math
from pathlib import Path
import subprocess
import tempfile
import threading
import time

if __package__:
    from . import hardware as ef
else:
    import hardware as ef


REPORT = ef.REPORT.with_name('ov-em.json')
MAX_AGE = 1800
LOCK = threading.Lock()
ACTIVE = set()
MAX_ACTIVE = 2


class Refused(Exception):
    pass


def require(condition, reason):
    if not condition:
        raise Refused(reason)


@dataclass(frozen=True)
class Job:
    stream: str
    epoch: int
    codec: str
    source_sha256: str
    devices: tuple  # ordered, explicit alternatives; 'cpu' permits software
    max_bytes: int = ef.LIMIT
    max_ms: int = 5000
    min_db: float = ef.FLOOR


@dataclass(frozen=True)
class Lease:
    scope: Job
    expires: float  # monotonic seconds, issued by local owner
    revoked: threading.Event


def positive(value):
    return type(value) in (int, float) and math.isfinite(value) and value > 0


def quality(data, decoder, job):
    db = data['worst_y_psnr_db']
    require(data['decoder'] == decoder and data['frames'] == ef.N
            and data['quality_pass'] is True and positive(data['ms'])
            and (db == 'exact' or positive(db) and db >= job.min_db)
            and len(bytes.fromhex(data['sha256'])) == 32, 'decode evidence')


def verify(row, job, device):
    codec = job.codec
    cpu = device == 'cpu'
    encoder, decoder, _ = ef.CODECS[codec]
    require(row['status'] == 'verified' and row['eligible'] is True
            and row['codec'] == codec and row['device'] == device
            and row['encoder'] == (encoder if cpu else codec + '_nvenc'), 'unverified encoder')
    require(row['stream'] == dict(codec_name=codec, width=ef.W, height=ef.H,
                                  pix_fmt='yuv420p'), 'stream profile')
    require(type(row['container_bytes']) is int and 0 < row['container_bytes'] <= job.max_bytes,
            'byte budget')
    require(positive(row['encode_ms']), 'encode time')
    ref = row['cpu_decode']
    quality(ref, decoder, job)
    cost = row['encode_ms'] + ref['ms']
    if not cpu:
        hw = row['hardware_decode'][device]
        require(hw['status'] == 'verified' and hw['eligible'] is True
                and hw['cpu_byte_equal'] is True and hw['sha256'] == ref['sha256'],
                'unverified hardware decode')
        quality(hw, codec + '_cuvid', job)
        cost += hw['ms']
    return cost


def inventory():
    try:
        info, _ = ef.run(['nvidia-smi', '--query-gpu=uuid,name,pci.bus_id', '--format=csv,noheader'])
        return {uid: dict(name=name, pci=pci) for uid, name, pci in
                csv.reader(info.decode().splitlines(), skipinitialspace=True)}
    except (ef.Unavailable, OSError, subprocess.TimeoutExpired, ValueError):
        return {}


def dispatch(job, lease, source, evidence, version, devices):
    measured_at = evidence.get('measured_at')
    start = time.monotonic()

    def check():
        now = time.monotonic()
        require(lease.scope == job and positive(lease.expires) and now < lease.expires
                and not lease.revoked.is_set(), 'lease')
        require(positive(measured_at) and 0 <= time.time() - measured_at < MAX_AGE, 'freshness')
        remaining = 1000 * (min(lease.expires, start + job.max_ms / 1000) - now)
        require(remaining > 0, 'deadline')
        return remaining

    require(job.codec in ef.CODECS and job.stream and type(job.epoch) is int and job.epoch > 0
            and type(job.max_bytes) is int and 0 < job.max_bytes <= ef.LIMIT
            and positive(job.max_ms) and positive(job.min_db) and job.min_db >= ef.FLOOR
            and 0 < len(job.devices) <= 3 and len(set(job.devices)) == len(job.devices), 'job')
    check()
    profile = dict(pattern='testsrc2', frames=ef.N, width=ef.W, height=ef.H, fps=30,
                   format='yuv420p', sha256=job.source_sha256)
    require(len(source) == ef.LIMIT and hashlib.sha256(source).hexdigest() == job.source_sha256
            and evidence.get('source') == profile and evidence.get('ffmpeg') == version
            and evidence.get('max_container_bytes') == ef.LIMIT
            and evidence.get('min_worst_y_psnr_db') == ef.FLOOR, 'profile')
    rejected = []
    for device in job.devices:
        gpu = None if device == 'cpu' else device
        try:
            if gpu is not None:
                require(gpu in devices and evidence['devices'].get(gpu) == devices[gpu], 'device')
            row, = [r for r in evidence['candidates'] if r['device'] == device
                    and r['codec'] == job.codec]
            cost = verify(row, job, device)
            with LOCK:
                require(cost <= check(), 'time budget')
                require(device not in ACTIVE and len(ACTIVE) < MAX_ACTIVE, 'busy')
                ACTIVE.add(device)
            try:
                with tempfile.TemporaryDirectory(dir=REPORT.parent) as tmp:
                    raw = Path(tmp) / 'source.yuv'
                    raw.write_bytes(source)
                    check()
                    actual, pixels = ef.candidate(raw, source, job.codec, gpu)
                    require(pixels is not None and actual['eligible'] is True, 'encode/reference')
                    require(actual['container_bytes'] <= job.max_bytes, 'byte budget')
                    if gpu:
                        check()
                        actual['hardware_decode'] = {gpu: ef.compare(raw.with_suffix('.mkv'),
                                                                   source, job.codec, gpu, pixels)}
                    verify(actual, job, device)
                    require(actual['cpu_decode']['sha256'] == row['cpu_decode']['sha256'],
                            'reconstruction changed')
                check()
                return dict(route=actual, predicted_ms=round(cost, 2), rejected=rejected,
                            elapsed_ms=round(1000 * (time.monotonic() - start), 2))
            finally:
                with LOCK:
                    ACTIVE.remove(device)
        except (Refused, KeyError, ValueError, TypeError, OSError, subprocess.TimeoutExpired) as exc:
            rejected.append(dict(device=device, reason=str(exc)))
    raise Refused(rejected)


def main():
    data = ef.REPORT.read_bytes()
    evidence = json.loads(data)
    measured_at = evidence.get('measured_at')
    require(positive(measured_at) and 0 <= time.time() - measured_at < MAX_AGE, 'freshness')
    version = ef.run(['ffmpeg', '-version'])[0].decode().splitlines()[0]
    devices = inventory()
    source, _ = ef.run(ef.FF + ['-f', 'lavfi', '-i', f'testsrc2=size={ef.W}x{ef.H}:rate=30',
        '-frames:v', str(ef.N), '-threads', '1', '-pix_fmt', 'yuv420p', '-f', 'rawvideo', '-'])
    digest = hashlib.sha256(source).hexdigest()
    gpu = next(uid for uid in evidence['devices'] if uid in devices)
    params = dict(source=source, evidence=evidence,
                  version=version, devices=devices)
    report = dict(evidence_sha256=hashlib.sha256(data).hexdigest(), measured_at=measured_at,
                  age_seconds=time.time() - measured_at, max_age_seconds=MAX_AGE,
                  source_sha256=digest, ffmpeg=version, devices=devices, refusals={})

    def run(job, lease=None, **changes):
        grant = lease or Lease(job, time.monotonic() + 10, threading.Event())
        return dispatch(job, grant, **(params | changes))

    def refuse(name, job, reason, **changes):
        try:
            run(job, **changes)
        except Refused as exc:
            require(reason in str(exc), f'{name}: {exc}')
            report['refusals'][name] = exc.args[0]
            return
        raise AssertionError(name)

    hard = Job('synthetic', 1, 'h264', digest, (gpu,))
    either = replace(hard, devices=(gpu, 'cpu'))
    av1 = replace(hard, codec='av1')
    refuse('undated', either, 'freshness', evidence={k:v for k,v in evidence.items() if k!='measured_at'})
    refuse('stale', either, 'freshness', evidence=dict(evidence, measured_at=time.time() - MAX_AGE))
    refuse('future', either, 'freshness', evidence=dict(evidence, measured_at=time.time() + 60))
    refuse('version', either, 'profile', version='other')
    refuse('content', either, 'profile', source=bytes(ef.LIMIT))
    refuse('format', either, 'profile', evidence=evidence | {'source': evidence['source'] | {'fps': 60}})
    refuse('identity', hard, 'device', devices={gpu: devices[gpu] | {'pci': 'other'}})
    refuse('bytes', replace(either, max_bytes=1), 'byte budget')
    refuse('time', replace(either, max_ms=10), 'time budget')
    refuse('quality', replace(either, min_db=80), 'decode evidence')
    refuse('unsupported', av1, 'unverified encoder')
    revoke = threading.Event()
    grant = Lease(hard, time.monotonic() + 10, revoke)
    refuse('scope', either, 'lease', lease=grant)
    refuse('epoch', replace(hard, epoch=2), 'lease', lease=grant)
    refuse('expired', hard, 'lease', lease=replace(grant, expires=time.monotonic()))
    revoke.set()
    refuse('revoked', hard, 'lease', lease=grant)
    ACTIVE.add(gpu)
    try:
        refuse('occupied', hard, 'busy')
        other = next(uid for uid in devices if uid != gpu)
        ACTIVE.add(other)
        try:
            refuse('global_capacity', replace(hard, devices=('cpu',)), 'busy')
        finally:
            ACTIVE.remove(other)
        report['busy_fallback'] = run(either)
    finally:
        ACTIVE.remove(gpu)
    report['hardware'] = run(hard)
    report['unsupported_fallback'] = run(replace(av1, devices=either.devices))
    # Revoke deterministically after real encode/reference decode, before delivery.
    from unittest.mock import patch
    software = replace(hard, devices=('cpu',))
    candidate = ef.candidate

    def revoke_after_encode(*args):
        result = candidate(*args)
        require(result[1] is not None, 'software execution failed')
        revoke.set()
        return result

    revoke.clear()
    with patch.object(ef, 'candidate', revoke_after_encode):
        refuse('inflight_revocation', software, 'lease',
               lease=Lease(software, time.monotonic() + 10, revoke))
    for key in ('busy_fallback', 'unsupported_fallback'):
        require(report[key]['route']['device'] == 'cpu' and report[key]['rejected'], key)
    require(not ACTIVE, 'reservation leak')
    REPORT.write_text(json.dumps(report, indent=2) + '\n')
    print(REPORT, len(report['refusals']), 'refusals verified')


if __name__ == '__main__':
    main()
