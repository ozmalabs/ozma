"""Native two-viewer motion and loss recovery, disposable Xvfb only."""
import csv
import os
from pathlib import Path
import re
from native_start import run_trial
import sys


def percentile(values, rank):
    return sorted(values)[(rank * len(values)-1)//100]


def parse(text, seconds, loss, fps=30):
    events = [dict((k, int(v)) for k, v in re.findall(r'(\w+)=(\d+)', line))
              for line in text.splitlines()]
    reads = {e['read_seq']: e['tick_us'] for e in events if 'read_seq' in e}
    start, = [e['motion_start'] for e in events if 'motion_start' in e]
    cpu, = [e['motion_cpu'] for e in events if 'motion_cpu' in e]
    recoveries = [e['recovery_us'] for e in events if 'recovery_us' in e]
    if [e['admitted_fps'] for e in events if 'admitted_fps' in e] != [fps]:
        raise ValueError('unexpected admission')
    if (len(recoveries) != (seconds // 2 if loss else 0) or 'x11_fallback=1' in text
            or text.count('ffmpeg_avc=1') != 2):
        raise ValueError('incomplete recovery or unexpected provider')
    for viewer in range(2):
        frames = [e for e in events if e.get('motion_view') == viewer
                  and start <= reads[e['motion_seq']] and e['motion_tick'] < start + seconds*1_000_000]
        ages = [e['motion_tick'] - reads[e['motion_seq']] for e in frames]
        gaps = [b['motion_tick'] - a['motion_tick'] for a, b in zip(frames, frames[1:])]
        changes = sum(b['marker'] != a['marker'] and max(a['marker'],b['marker']) < 1920
                      for a, b in zip(frames, frames[1:]))
        steps = [b['motion_seq']-a['motion_seq'] for a,b in zip(frames,frames[1:])]
        if not gaps or min(ages) < 0 or min(gaps) < 0 or min(steps) < 1 or changes == 0:
            raise ValueError('invalid motion timeline')
        yield dict(held_total=text.count('held_seq='), viewer=viewer, seconds=seconds, drop=int(loss), admitted_fps=fps,
                   decoded_fps=round(len(frames)/seconds,3), marker_changes_per_second=round(changes/seconds,3),
                   pictures=len(frames),
                   marker_changes=changes, missing_sequences=sum(n-1 for n in steps),
                   absent_markers=sum(e['marker'] >= 1920 for e in frames),
                   age_p95_us=percentile(ages,95), age_p99_us=percentile(ages,99),
                   gap_p95_us=percentile(gaps,95), gap_p99_us=percentile(gaps,99),
                   gap_max_us=max(gaps), recovered=len(recoveries) if viewer else 0,
                   recovery_max_us=max(recoveries, default=0) if viewer else 0, cpu_us=cpu)


def main(binary, directory, seconds, fps=30):
    seconds = int(seconds)
    fps = int(fps)
    if fps not in (30,60):
        raise ValueError('use 30 or 60 fps')
    if not 4 <= seconds <= 45:
        raise ValueError('use windows of 4 to 45 seconds within the approved session lifetime')
    dest = Path(directory)
    dest.mkdir()
    failures = 0
    for drop in (False, True):
        env = {k: v for k, v in os.environ.items() if not k.startswith('OV_')}
        env.update(OV_FAST='1', OV_SHARED='1', OV_ZERO_BUDGET='1', OV_PARALLEL_START='1',
                   OV_FFMPEG_AVC='1', OV_PHASE_US='0', OV_MOTION_SECONDS=str(seconds))
        if drop:
            env['OV_DROP'] = '1'
        if fps == 60:
            env['OV_MOTION_60'] = '1'
        trace = dest / ('loss.log' if drop else 'control.log')
        result = run_trial(['xvfb-run', '-a', '-s', '-screen 0 1920x1080x24 -screen 1 1920x1080x24',
                            'sh', '-c', 'OV_TEST_XVFB=$DISPLAY exec "$1" --ignored --nocapture',
                            'fixture', str(Path(binary).resolve())], env, timeout=seconds+30)
        trace.write_text(result.stdout + '\n' + result.stderr)
        try:
            if result.returncode:
                raise ValueError(f'fixture exit {result.returncode}')
            rows = list(parse(result.stdout, seconds, drop, fps))
        except (ValueError,KeyError) as exc:
            failures += 1
            print(trace, exc, file=sys.stderr)
            continue
        with (dest / 'results.csv').open('a', newline='') as out:
            writer = csv.DictWriter(out, list(rows[0]), lineterminator='\n')
            if not out.tell():
                writer.writeheader()
            for row in rows:
                print(row)
                writer.writerow(row)
    if failures:
        raise SystemExit(f'{failures} failed motion windows; inspect saved logs')


if __name__ == '__main__':
    main(*sys.argv[1:])
