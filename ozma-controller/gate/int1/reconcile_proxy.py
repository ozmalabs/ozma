#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Reconcile a saved INT-1 failure with full-C0 proxy evidence, read-only."""
import argparse
from collections import Counter
from contextlib import redirect_stdout
from copy import deepcopy
from io import StringIO
import json
from pathlib import Path
import sys

sys.dont_write_bytecode = True
import check_proxy_differences as strict
import judge

ROOT = strict.REPO
BASE = strict.DEFAULT_BASELINE


def validate_records(gate, compare):
    records = {}
    for side in ('edge', 'direct'):
        folder = gate / side
        saved = strict.load_json(folder / 'comparison.json')
        names = {p.stem for p in folder.glob('*.json')} - {'comparison'}
        if names != set(judge.ALL) or set(saved) != names:
            raise ValueError(f'{side}: scenario set mismatch')
        for scenario in judge.ALL:
            filename = scenario + '.json'
            base = strict.load_json(BASE / filename)
            record = strict.load_json(folder / filename)
            if record['scenario'] != base['scenario'] or base['scenario'] != scenario[3:]:
                raise ValueError(f'{side}/{scenario}: scenario identity mismatch')
            for key in ('index', 'name', 'do'):
                if [s[key] for s in record['steps']] != [s[key] for s in base['steps']]:
                    raise ValueError(f'{side}/{scenario}: step {key} mismatch')
            if compare(base, record) != saved[scenario]:
                raise ValueError(f'{side}/{scenario}: comparison.json disagrees with records')
            if side == 'edge':
                records[scenario] = (base, record)
    return records


def raw_failures(gate):
    args = argparse.Namespace(
        gate=gate, baseline=BASE, report=None,
        c1=ROOT / 'ozma-controller-auth/gate/expected-differences.json',
        c2c3=ROOT / 'ozma-controller-core/replay/expectations',
        int1=Path(__file__).with_name('expected-differences.json'))
    output = StringIO()
    with redirect_stdout(output):
        status = judge.cmd_judge(args)
    # cmd_judge prints the report with one additional newline.
    report = (gate / 'report.md').read_text()
    if output.getvalue() != report + '\n':
        raise ValueError('report.md disagrees with original judge rerun')
    prefix, marker, tail = report.partition('\nGATE FAIL\n')
    if status != 1 or not prefix or not marker or not tail:
        raise ValueError('expected raw GATE FAIL with rejections')
    return tail.splitlines()


def proxy_rows(records):
    rows = []
    for scenario, expected in strict.FULL_EXPECTED.items():
        base, edge = records[scenario]
        for before, after in zip(base['steps'], edge['steps']):
            index = before['index']
            if index not in expected:
                continue
            restored = deepcopy(after)
            fields = []
            for path, node in expected[index].items():
                old, new = [strict.get_node_for_field(s['response']['body'], path)['stream_url']
                            for s in (before, after)]
                fields.append(dict(path='/response/body' + path, node=node, baseline=old, edge=new))
                strict.get_node_for_field(restored['response']['body'], path)['stream_url'] = old
            # Python equality alone treats true and 1 as equal.
            if json.dumps(before, sort_keys=True) != json.dumps(restored, sort_keys=True):
                raise ValueError(f'{scenario} step {index}: residual difference after URL restoration')
            label = f"{index} {before['name']}"
            rejection = (f'- edge: unexplained error difference {scenario} step {label}: '
                         'body response bodies differ')
            rows.append(dict(scenario=scenario, index=index, name=before['name'],
                             rejection=rejection, fields=fields))
    return rows


def match(failures, rows):
    raw = Counter(failures)
    expected = Counter(row['rejection'] for row in rows)
    residual = sorted((raw - expected).elements())
    missing = sorted((expected - raw).elements())
    return dict(reconciled=not residual and not missing, raw_gate='FAIL',
                raw_rejections=failures, matched=sum((raw & expected).values()),
                validated_steps=len(rows), validated_fields=sum(len(r['fields']) for r in rows),
                proxy_steps=rows, residual_rejections=residual, missing_rejections=missing)


def reconcile(gate):
    harness = judge.load_harness(ROOT / 'tools/controller_migration/core_replay.py')
    records = validate_records(gate, harness.compare_records)
    failures = raw_failures(gate)
    steps, fields, _, _, problems = strict.check(gate / 'edge', BASE, all_c0=True)
    if problems or (steps, fields) != (17, 21):
        return dict(reconciled=False, raw_gate='FAIL', raw_rejections=failures,
                    errors=problems or ['expected exactly 17 proxy steps / 21 fields'])
    rows = proxy_rows(records)
    if len(rows) != steps or sum(len(row['fields']) for row in rows) != fields:
        raise ValueError('record inventory disagrees with strict verifier')
    return match(failures, rows)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--gate', required=True, type=Path)
    try:
        result = reconcile(parser.parse_args().gate)
    except (strict.CheckFailure, OSError, ValueError, KeyError, IndexError, TypeError, AttributeError) as exc:
        result = dict(reconciled=False, errors=[str(exc)])
    print(json.dumps(result, indent=2, sort_keys=True))
    return 0 if result['reconciled'] else 1


if __name__ == '__main__':
    sys.exit(main())
