"""Check the join timing partition and summarize measured arrival phases."""
import csv
import statistics
import sys
from collections import defaultdict


STAGES = ('wait_read_us', 'skip_us', 'read_us', 'raw_to_key_us', 'delivery_us', 'decode_us')
WARM_TARGET_US = 16_670


def report(rows):
    groups = defaultdict(list)
    failures = 0
    for row in rows:
        if row['status'] != 'ok':
            failures += 1
            continue
        values = {k: int(v) for k, v in row.items() if k not in ('status', 'mode')}
        total = sum(values[k] for k in STAGES)
        if total != values['join_decoded_us'] or any(values[k] < 0 for k in STAGES):
            raise ValueError(f"inconsistent timing: {row['mode']} {row['attempt']}")
        values['post_wait_us'] = total - values['wait_read_us']
        values['post_read_us'] = values['post_wait_us'] - values['skip_us'] - values['read_us']
        phase = values['read_phase_us'] * 30 * 4 // 1_000_000
        for bucket in ('all', str(phase) if phase < 4 else 'overrun'):
            groups[row['mode'], bucket].append(values)
    print('failed trials:', failures)
    for (mode, bucket), samples in sorted(groups.items()):
        print(mode, bucket, 'n', len(samples), 'crossed', sum(r['crossed_reads'] for r in samples),
              'skipped', sum(r['skipped'] for r in samples), 'fallback', sum(r['x11_fallback'] for r in samples))
        metrics = ('join_decoded_us', 'wait_read_us', 'post_wait_us')
        if bucket == 'all':
            metrics += ('post_read_us', *STAGES[1:])
        for key in metrics:
            times = sorted(r[key] for r in samples)
            print(key, 'median', statistics.median(times), 'p95', times[(95*len(times)-1)//100], 'min', times[0],
                  'above_16670us', sum(t > WARM_TARGET_US for t in times))
    if failures or not groups:
        raise SystemExit(1)


if __name__ == '__main__':
    with open(sys.argv[1], newline='') as source:
        report(csv.DictReader(source))
