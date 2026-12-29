"""Repeated native admissions with a continuously decoding incumbent."""
import csv
import os
import re
import subprocess
import sys
from collections import defaultdict
from pathlib import Path


def percentile(samples, p=95):
    return sorted(samples)[(len(samples)*p-1)//100]


def capture_stages(text):
    events = [dict((k, int(v)) for k, v in re.findall(r'(\w+)=(\d+)', line))
              for line in text.splitlines() if 'tick_us=' in line]
    reads, workers, packed, raw = [{e[key]: e['tick_us'] for e in events if key in e}
                                    for key in ('read_seq','worker_seq','packed_seq','raw_seq')]
    stages = defaultdict(list)
    for i, end in raw.items():
        stages['queue'].append(workers[i]-reads[i])
        stages['capture'].append(packed[i]-workers[i])
        stages['resume'].append(end-packed[i])
        if i+1 in reads:
            stages['next'].append(reads[i+1]-end)
    if len(stages) != 4 or any(min(v)<0 for v in stages.values()):
        raise ValueError('invalid capture trace')
    result = {k+'_max': max(v) for k,v in stages.items()}
    result['stalls'] = sum(t>100000 for v in stages.values() for t in v)
    for key in ('millicores','rss_bytes','cpu_stall','memory_stall'):
        result[key+'_max'] = max((e[key] for e in events if key in e), default=0)
    return result


def parse(text, immediate):
    events = [dict((k, int(v)) for k, v in re.findall(r'(\w+)=(\d+)', line))
              for line in text.splitlines()]
    start, = [e['churn_start'] for e in events if 'churn_start' in e]
    finish, = [e for e in events if 'churn_end' in e]
    end = finish['churn_end']
    reads = {e['read_seq']: e['tick_us'] for e in events if 'read_seq' in e}
    extra = {e['extra_seq'] for e in events if 'extra_seq' in e}
    joins = [e for e in events if 'churn_join' in e]
    fences = [e['join_min'] for e in events if 'join_min' in e]
    frames = [e for e in events if start <= e.get('decoded_tick', -1) < end]
    if (len(joins) != 20 or len(fences) != 20 or len(frames) < 2 or
            text.count('ffmpeg_avc=1') != 21 or text.count('parallel_start=1') != 21
            or 'x11_fallback=1' in text or len(extra) > 20 * immediate):
        raise ValueError('incomplete churn trace or unexpected provider')
    ages, gaps, changes, latencies = [], [], [], []
    for frame in frames:
        seq = frame['incumbent_seq']
        if seq in extra or reads[seq] > frame['decoded_tick']:
            raise ValueError('extra or misattributed incumbent frame')
        ages.append(frame['decoded_tick'] - reads[seq])
    for a, b in zip(frames, frames[1:]):
        gaps.append(b['decoded_tick'] - a['decoded_tick'])
    for i, (join, fence) in enumerate(zip(joins, fences)):
        seq = join['first_seq']
        at = join['request_tick']
        if join['churn_join'] != i or seq < fence or not at <= reads[seq] <= at + join['join_us']:
            raise ValueError('invalid admission sequence')
        latencies.append(join['join_us'])
        until = joins[i+1]['request_tick'] if i+1 < len(joins) else end
        # The marker is painted just before the request. Require an actual
        # post-request read by the incumbent before the next marker.
        seen = next((f for f in frames if at <= reads[f['incumbent_seq']]
                     and f['decoded_tick'] < until and
                     (f['luma'] > 210 if i % 2 == 0 else f['luma'] < 40)), None)
        if seen is None:
            raise ValueError(f'incumbent missed marker {i}')
        changes.append(seen['decoded_tick'] - at)
    return dict(wall_us=end-start, cpu_us=finish['cpu_us'], peak_kib=finish['peak_kib'],
                held=sum('held_seq' in e for e in events),
                pictures=len(frames), extra=len(extra), used=sum(j['first_seq'] in extra for j in joins),
                skipped=sum(j['first_seq'] != fence for j, fence in zip(joins, fences)),
                join_p95=percentile(latencies), age_p95=percentile(ages), gap_p95=percentile(gaps),
                gap_max=max(gaps), change_p95=percentile(changes))


def decisions(text, mode, row):
    outcomes = re.findall(r'join_decision="?(\w+)', text)
    names = ('Allow', 'Surface', 'Spacing', 'Unknown', 'Stale', 'Slow', 'Busy','Cpu','Memory','Pressure')
    if len(outcomes) != (20 if mode in ('budget', 'zero','load','cpu','memory') else 0) or set(outcomes)-set(names):
        raise ValueError('unexpected admission trace')
    if mode == 'zero' and (outcomes.count('Surface') != 20 or row['extra'] or row['held']):
        raise ValueError('surface budget exceeded')
    if mode in ('cpu','memory') and (row['extra'] or row['held'] or mode.title() not in outcomes):
        raise ValueError('resource denial control failed')
    if mode in ('budget','load') and row['extra'] > outcomes.count('Allow'):
        raise ValueError('unadmitted extra acquisition')
    return {name: outcomes.count(name) for name in names}


def main(binary, directory, pairs, *options):
    dest = Path(directory)
    dest.mkdir()
    records = defaultdict(list)
    failed = 0
    modes = ['scheduled', 'immediate']
    if '--budget' in options:
        modes.append('budget')
    if '--zero' in options:
        modes.append('zero')
    if '--load' in options:
        modes = ['scheduled','budget','load']
    if '--denials' in options:
        modes = ['cpu','memory']
    for i in range(int(pairs)):
        shift = i % len(modes)
        for mode in modes[shift:] + modes[:shift]:
            env = {k: v for k, v in os.environ.items() if not k.startswith('OV_')}
            env.update(OV_FAST='1', OV_SHARED='1', OV_ZERO_BUDGET='1', OV_PARALLEL_START='1',
                       OV_FFMPEG_AVC='1', OV_PHASE_US='0', OV_CHURN='1')
            if mode == 'immediate':
                env['OV_IMMEDIATE_JOIN'] = '1'
            if mode in ('zero', 'budget','load','cpu','memory'):
                env['OV_JOIN_BYTES'] = '0' if mode == 'zero' else str(16*1024*1024)
            if mode in ('load','cpu','memory'):
                env['OV_CPU_LIMIT'] = '0' if mode == 'cpu' else '600'
                if mode == 'memory':
                    env['OV_RSS_LIMIT'] = '0'
            trace = dest / f'{mode}-{i}.log'
            with trace.open('x') as out:
                run = subprocess.run(['xvfb-run', '-a', '-s', '-screen 0 1920x1080x24 -screen 1 1920x1080x24',
                                      'sh', '-c', 'OV_TEST_XVFB=$DISPLAY exec "$1" --ignored --nocapture',
                                      'fixture', str(Path(binary).resolve())], env=env, stdout=out,
                                     stderr=subprocess.STDOUT, timeout=60)
            try:
                run.check_returncode()
                text = trace.read_text()
                row = parse(text, mode in ('immediate','budget','load'))
                row.update(decisions(text, mode, row))
                row.update(capture_stages(text))
                records[mode].append(row)
            except (subprocess.CalledProcessError, ValueError, KeyError) as error:
                print(trace, error, file=sys.stderr)
                failed += 1
                row = None
            with (dest/'results.csv').open('a', newline='') as out:
                fields = 'mode attempt status wall_us cpu_us peak_kib held pictures extra used skipped join_p95 age_p95 gap_p95 gap_max change_p95 Allow Surface Spacing Unknown Stale Slow Busy'.split()
                fields += 'Cpu Memory Pressure queue_max capture_max resume_max next_max stalls millicores_max rss_bytes_max cpu_stall_max memory_stall_max'.split()
                writer = csv.DictWriter(out, fields, lineterminator='\n')
                if not out.tell():
                    writer.writeheader()
                writer.writerow(dict(mode=mode, attempt=i, status='ok' if row else 'failed', **(row or {})))
    for mode, rows in records.items():
        print(mode, len(rows), 'runs')
        for field in rows[0]:
            values = [r[field] for r in rows]
            print(field, 'mean', round(sum(values)/len(values), 2), 'max', max(values))
    if failed:
        raise SystemExit(f'{failed} failed trials')


if __name__ == '__main__':
    main(*sys.argv[1:])
