"""OV59 local burst test. Run only against the dedicated video_start fixture."""
import csv
import os
from pathlib import Path
import re
import statistics
from native_start import run_trial
import sys


def burst(binary, count, mixed, geometry, explicit=False):
    env = {k: v for k, v in os.environ.items() if not k.startswith('OV_')}
    env.update(OV_FAST='1', OV_SHARED='1', OV_ZERO_BUDGET='1', OV_PARALLEL_START='1',
               OV_FFMPEG_AVC='1', OV_FANOUT=str(count))
    if mixed:
        env['OV_MIXED'] = '1'
    if explicit:
        env['OV_EXPLICIT_DEFAULTS'] = '1'
    result = run_trial(['xvfb-run', '-a', '-s', f'-screen 0 {geometry}x24 -screen 1 {geometry}x24',
                             'sh', '-c', 'OV_TEST_XVFB=$DISPLAY exec "$1" --ignored --nocapture',
                             'fixture', str(Path(binary).resolve())], env=env, timeout=35)
    values = dict((k, int(v)) for k, v in re.findall(r'(\w+)=(\d+)', result.stdout))
    joins = sorted(map(int, re.findall(r'first_us=(\d+)', result.stdout)))
    if (result.returncode or len(joins) != count - 1 or values.get('encoders') != 1 + mixed
            or values.get('viewers') != count or result.stdout.count('ffmpeg_avc=1') != count
            or 'x11_fallback=1' in result.stdout):
        raise ValueError(result.stdout[-1500:] + result.stderr[-500:])
    counters = {}
    if explicit:
        if values.get('resident_joins') != count - 1 - mixed:
            raise ValueError('unexpected resident encoder admissions')
        counters = {k: values[k] for k in ('resident_joins', 'keyframes', 'outputs', 'viewer_frames')}
    return dict(median_us=statistics.median(joins), p95_us=joins[(95*len(joins)-1)//100],
                max_us=max(joins), **counters, **{k: values[k] for k in ('encoders', 'cpu_us', 'wall_us', 'peak_kib')})


def main(binary, path, rounds, mode=None):
    if mode not in (None, '--explicit-defaults'):
        raise ValueError('unknown fanout mode')
    fields = 'attempt geometry viewers mixed status encoders median_us p95_us max_us cpu_us wall_us peak_kib'
    if mode:
        fields += ' resident_joins keyframes outputs viewer_frames'
    failed = 0
    with open(path, 'x', newline='') as dest:
        writer = csv.DictWriter(dest, fields.split(), lineterminator='\n')
        writer.writeheader()
        for i in range(int(rounds)):
            for geometry, counts in [('640x480', (4, 8, 16, 32)), ('1920x1080', (4, 8, 16))]:
                for count in counts:
                    for mixed in (False, True)[::(-1 if i % 2 else 1)]:
                        row = dict(attempt=i, geometry=geometry, viewers=count, mixed=int(mixed), status='failed')
                        try:
                            row.update(burst(binary, count, mixed, geometry, bool(mode)))
                            row['status'] = 'ok'
                        except (ValueError, KeyError) as error:
                            print(row, error, file=sys.stderr)
                            failed += 1
                        writer.writerow(row)
                        dest.flush()
    if failed:
        raise SystemExit(f'{failed} failed trials')


if __name__ == '__main__':
    main(*sys.argv[1:])
