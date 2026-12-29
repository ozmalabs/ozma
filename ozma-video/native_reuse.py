"""Compare two full, independently authorised AVC sessions per process."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
from native_start import run_trial, join_stages


def parse(stdout):
    parts = re.split(r'^process_session=(\d+)$', stdout, flags=re.M)
    if parts[1::2] != ['0', '1']:
        raise ValueError('expected two sessions')
    sessions = []
    for text in parts[2::2]:
        row = {}
        for name, value in re.findall(r'(\w+)=(\d+)', text):
            row.setdefault(name, int(value))
        stages = join_stages(text, row)
        if (text.count('ffmpeg_avc=1') != 2 or text.count('parallel_start=1') != 2
                or 'x11_fallback=1' in text or row['capture_starts'] != 1
                or row['encoder_starts'] != 2 or row['reserved_bytes'] != 0):
            raise ValueError('unexpected pipeline')
        fields = ('authorized_us', 'connected_us', 'first_byte_us', 'assembled_us',
                  'decoded_us', 'displayed_us', 'changed_us', 'join_decoded_us')
        times = [row[k] for k in fields[:6]]
        if times != sorted(times):
            raise ValueError('timing order')
        sessions.append({**{k: row[k] for k in fields}, 'raw_to_key_us': stages['raw_to_key_us'],
                         'after_connect_us': row['decoded_us'] - row['connected_us']})
    return sessions


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path)
    parser.add_argument('output', type=Path)
    parser.add_argument('--control', type=Path, help='alternate candidate and control processes')
    parser.add_argument('--pairs', type=int, default=100, choices=range(1, 101))
    args = parser.parse_args()
    env = {k:v for k,v in os.environ.items() if not k.startswith('OV_')}
    env.update(OV_PROCESS_SESSIONS='2', OV_FAST='1', OV_SHARED='1', OV_MIXED='1',
               OV_ZERO_BUDGET='1', OV_FFMPEG_AVC='1', OV_PARALLEL_START='1', OV_IMMEDIATE_JOIN='1')
    failures = 0
    binaries = [args.binary.resolve()]
    if args.control:
        binaries.append(args.control.resolve())
    identity = {b:(b.stat(),hashlib.sha256(b.read_bytes()).hexdigest()) for b in binaries}
    with args.output.open('x') as out:
        for i, binary in ((i,b) for i in range(args.pairs) for b in binaries[::1 if i%2==0 else -1]):
            original, digest = identity[binary]
            if binary.stat().st_mtime_ns != original.st_mtime_ns or not os.path.samestat(binary.stat(),original):
                raise ValueError('fixture replaced while measuring')
            env['OV_PHASE_US'] = str((i * 7 % 20) * 1_000_000 // 600)
            p = run_trial(['xvfb-run', '-a', '-s', '-screen 0 1920x1080x24 -screen 1 1920x1080x24',
                           'sh', '-c', 'OV_TEST_XVFB=$DISPLAY exec "$1" --ignored --nocapture',
                           'fixture', str(binary)], env)
            record = dict(pair=i, status='ok', offset_us=int(env['OV_PHASE_US']), sha256=digest,
                          arm='candidate' if binary == binaries[0] else 'control')
            try:
                if p.returncode:
                    raise ValueError(f'fixture exited {p.returncode}')
                record['sessions'] = parse(p.stdout)
            except (ValueError, KeyError) as error:
                failures += 1
                record.update(status='timeout' if p.returncode == 124 else 'failed', error=str(error))
                print(i, binary, error, p.stdout[-800:], p.stderr[-400:])
            print(json.dumps(record), file=out, flush=True)
    if failures:
        raise SystemExit(f'{failures} failed pairs')


if __name__ == '__main__':
    main()
