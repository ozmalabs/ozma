#!/usr/bin/env python3
"""One-shot J14 default repeats using the read-only J13 observer."""
import sys
sys.dont_write_bytecode = True

import hashlib
import json
import subprocess
from pathlib import Path

HERE = Path(__file__).resolve().parent
J13 = HERE.parents[1] / 'j13/capture'
OUT = HERE / 'results'
PLAN = HERE / 'plan.json'
sys.path.insert(0, str(J13))
import capture_runner as capture


def read(path):
    return json.loads(path.read_bytes())


def check(plan):
    for filename, digest in plan['j13_sha256'].items():
        if capture.sha256_file(J13 / filename) != digest:
            raise SystemExit(f'pin changed: {filename}')
    expected = [dict(arm=name, policy='default', node_options=[], order_index=i)
                for i, name in enumerate(('D1', 'D2'))]
    if (plan['order'] != ['D1', 'D2'] or plan['arms'] != expected
            or plan['workload'] != read(J13 / 'plan.json')['workload']
            or plan['smoke'] != dict(expected[0], arm='S1', order_index=-1, turns=70)
            or not all(plan[k] is True for k in ('no_rerolls', 'no_exclusions',
                        'preserve_incomplete_arms', 'diagnostic_disqualified_from_performance_comparisons'))):
        raise SystemExit('unexpected J14 plan')
    pins = capture.load_confirmation().verify_pins(J13 / 'results/pins_before.json')
    if not pins['ok']:
        raise SystemExit('archived pins changed')
    return capture.pins_summary_brief(pins)


def compact(path, data):
    tmp = path.with_suffix('.tmp')
    with tmp.open('w') as stream:
        json.dump(data, stream, separators=(',', ':'), sort_keys=True)
        stream.write('\n')
    tmp.replace(path)


def child(plan, name):
    freeze = capture.verify_frozen(capture.sha256_file(PLAN), PLAN.read_bytes(), OUT)
    if capture.sha256_file(OUT / 'pins_before.json') != plan['j13_sha256']['results/pins_before.json']:
        raise SystemExit('pin copy changed')
    info = {'smoke': plan['smoke'], **{a['arm']: a for a in plan['arms']}}[name]
    if name != 'smoke' and not read(OUT / 'smoke/summary.json')['ok']:
        raise SystemExit('smoke failed')
    if name == 'D2' and not (OUT / 'D1/status.json').is_file():
        raise SystemExit('D1 must finish first')
    dest = OUT / name
    dest.mkdir()
    # J13 uses its local writer for the sidecar and J12's for reports/hooks.
    capture.write_json = compact
    capture.run_observed_arm(plan, freeze['plan_sha256'], info, OUT, dest,
                             info.get('turns', plan['workload']['turns']), freeze)
    for path in dest.glob('report*.json'):
        report = read(path)
        for key in list(report):
            if key.startswith('j13_'):
                report['j14_' + key[4:]] = report.pop(key)
        compact(path, report)
    report = read(dest / 'report.json')
    context = dest / 'context.json'
    summary = dict(arm=info['arm'], report_sha256=capture.sha256_file(dest / 'report.json'),
                   context_sha256=capture.sha256_file(context), pins_after=check(plan),
                   ok=(report['completion_checks']['ok'] and context.stat().st_size < 50_000_000
                       and report['arm'] == report['j14_arm'] == info['arm']
                       and report['j14_policy'] == 'default' and report['node_options'] == []))
    compact(dest / 'summary.json', summary)
    return int(not summary['ok'])


def main():
    plan = read(PLAN)
    before = check(plan)
    if len(sys.argv) == 2:
        return child(plan, sys.argv[1])
    OUT.mkdir()  # exclusive reservation; never overwrite a previous series
    (OUT / 'plan.json').write_bytes(PLAN.read_bytes())
    (OUT / 'pins_before.json').write_bytes((J13 / 'results/pins_before.json').read_bytes())
    capture.write_json(OUT / 'plan_freeze.json', dict(
        frozen_utc=capture.utc_now(), plan_sha256=capture.sha256_file(PLAN),
        pins_manifest_sha256=capture.sha256_file(OUT / 'pins_before.json'),
        order=plan['order'], no_rerolls=True, no_exclusions=True, pins_before=before))
    statuses = {}
    for name in ['smoke', *plan['order']]:
        start = capture.utc_now()
        print('Starting', name, start, flush=True)
        rc = subprocess.run(['unshare', '-Urn', sys.executable, '-B', __file__, name]).returncode
        statuses[name] = rc
        capture.write_json(OUT / name / 'status.json', dict(start=start, end=capture.utc_now(), exit_status=rc))
        if name == 'smoke' and rc:
            return 1
    capture.write_json(OUT / 'run_summary.json', dict(order=plan['order'], exit_statuses=statuses,
                       pins_after=check(plan), finished_utc=capture.utc_now()))
    return int(any(statuses.values()))


if __name__ == '__main__':
    sys.exit(main())
