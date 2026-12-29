"""Native two-viewer motion and loss recovery, disposable Xvfb only."""
import csv
import os
from pathlib import Path
import re
import subprocess
import sys


def p95(values):
    return sorted(values)[(95 * len(values)-1)//100]


def parse(text, seconds, loss):
    events = [dict((k, int(v)) for k, v in re.findall(r'(\w+)=(\d+)', line))
              for line in text.splitlines()]
    reads = {e['read_seq']: e['tick_us'] for e in events if 'read_seq' in e}
    start, = [e['motion_start'] for e in events if 'motion_start' in e]
    cpu, = [e['motion_cpu'] for e in events if 'motion_cpu' in e]
    recoveries = [e['recovery_us'] for e in events if 'recovery_us' in e]
    if (len(recoveries) != (seconds // 2 if loss else 0) or 'x11_fallback=1' in text
            or text.count('ffmpeg_avc=1') != 2):
        raise ValueError('incomplete recovery or unexpected provider')
    for viewer in range(2):
        frames = [e for e in events if e.get('motion_view') == viewer
                  and start <= reads[e['motion_seq']] and e['motion_tick'] < start + seconds*1_000_000]
        ages = [e['motion_tick'] - reads[e['motion_seq']] for e in frames]
        gaps = [b['motion_tick'] - a['motion_tick'] for a, b in zip(frames, frames[1:])]
        changes = sum(b['marker'] != a['marker'] for a, b in zip(frames, frames[1:]))
        if not gaps or min(ages) < 0 or min(gaps) < 0 or changes == 0:
            raise ValueError('invalid motion timeline')
        yield dict(viewer=viewer, seconds=seconds, drop=int(loss), pictures=len(frames),
                   marker_changes=changes, age_p95_us=p95(ages), gap_p95_us=p95(gaps),
                   gap_max_us=max(gaps), recovered=len(recoveries) if viewer else 0,
                   recovery_max_us=max(recoveries, default=0) if viewer else 0, cpu_us=cpu)


def main(binary, directory, seconds):
    seconds = int(seconds)
    if not 4 <= seconds <= 45:
        raise ValueError('use windows of 4 to 45 seconds within the approved session lifetime')
    dest = Path(directory)
    dest.mkdir()
    for drop in (False, True):
        env = {k: v for k, v in os.environ.items() if not k.startswith('OV_')}
        env.update(OV_FAST='1', OV_SHARED='1', OV_ZERO_BUDGET='1', OV_PARALLEL_START='1',
                   OV_FFMPEG_AVC='1', OV_PHASE_US='0', OV_MOTION_SECONDS=str(seconds))
        if drop:
            env['OV_DROP'] = '1'
        trace = dest / ('loss.log' if drop else 'control.log')
        with trace.open('x') as out:
            subprocess.run(['xvfb-run', '-a', '-s', '-screen 0 1920x1080x24 -screen 1 1920x1080x24',
                            'sh', '-c', 'OV_TEST_XVFB=$DISPLAY exec "$1" --ignored --nocapture',
                            'fixture', str(Path(binary).resolve())], env=env, stdout=out,
                           stderr=subprocess.STDOUT, timeout=seconds+30, check=True)
        rows = list(parse(trace.read_text(), seconds, drop))
        with (dest / 'results.csv').open('a', newline='') as out:
            writer = csv.DictWriter(out, list(rows[0]), lineterminator='\n')
            if not out.tell():
                writer.writeheader()
            for row in rows:
                print(row)
                writer.writerow(row)


if __name__ == '__main__':
    main(*sys.argv[1:])
