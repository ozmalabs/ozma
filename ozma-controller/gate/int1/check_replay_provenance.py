#!/usr/bin/env python3
"""Compare C0 baseline provenance with checkout and verified media overlays, read-only."""

import argparse
import json
from pathlib import Path
import re
import sys

sys.dont_write_bytecode = True
ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / 'tools/controller_migration'))
sys.path.insert(0, str(ROOT / 'scripts'))
import core_replay as replay
import review_media_inventory as media


def sha(value):
    media.require(isinstance(value, str) and re.fullmatch('[0-9a-f]{64}', value),
                  'invalid SHA-256 digest')
    return value


def generated(root):
    core = media.checked_source(root, 'capabilities/core/core.json')
    capmap = media.checked_source(root, 'docs/controller-migration/capability-map.json')
    return {
        'a3_inventory_sha256': sha(media.load(core)['a3_inventory_sha256']),
        'capability_map_inventory_sha256': sha(
            media.load(capmap)['inventory']['controller_inventory_sha256']),
        'core_json_sha256': media.digest(core),
    }


def replay_inputs(root):
    base = media.checked_source(root, 'docs/controller-migration/core-replay', directory=True)
    scenarios = media.checked_source(base, 'scenarios', directory=True)
    records = media.checked_source(base, 'baseline', directory=True)
    saved = media.load(media.checked_source(records, 'provenance.json'))
    hashes = {p.name: media.digest(media.checked_source(scenarios, p.name))
              for p in scenarios.iterdir() if p.suffix == '.json'}
    names = {name for name in hashes if not name.startswith('_')}
    media.require(len(names) == 16 and '_node_wire.json' in hashes, 'incomplete C0 scenarios')
    media.require({p.name for p in records.iterdir() if p.suffix == '.json'} ==
                  names | {'provenance.json'}, 'unexpected C0 baseline file set')
    steps = 0
    for name in sorted(names):
        scenario = media.load(scenarios / name)
        record = media.load(media.checked_source(records, name))
        media.require(record['format'] == replay.RECORD_FORMAT and
                      record['scenario'] == scenario['name'] and record['profile'] == scenario['profile']
                      and isinstance(record['steps'], list) and isinstance(scenario['steps'], list)
                      and len(record['steps']) == len(scenario['steps']) > 0, f'invalid record: {name}')
        steps += len(record['steps'])
    media.require(steps == 307, 'unexpected C0 step count')
    harness = media.checked_source(root, 'tools/controller_migration/core_replay.py')
    return saved, {'scenario_sha256': hashes, 'harness_sha256': media.digest(harness)}


def compare(saved, current):
    strict = set(replay.PROVENANCE_STRICT)
    media.require(strict == {'a3_inventory_sha256', 'controller_inventory_sha256',
                             'harness_sha256', 'scenario_sha256'}, 'review changed C0 strict keys')
    changed = sorted(k for k in strict if saved[k] != current[k])
    files = saved['scenario_sha256'].keys() | current['scenario_sha256'].keys()
    return {
        'values': current,
        'strict_mismatches': changed,
        'changed_scenario_files': sorted(f for f in files if saved['scenario_sha256'].get(f)
                                         != current['scenario_sha256'].get(f)),
        'informational_differences': sorted(k for k in current.keys() - strict if saved[k] != current[k]),
        'generated_inputs_aligned': current['a3_inventory_sha256'] ==
        current['capability_map_inventory_sha256'] == current['controller_inventory_sha256'],
    }


def check(out):
    media.checked_source(out, 'report.json')
    evidence = media.review(out)
    media.require(not evidence['unexpected'], 'unexpected media inventory differences')
    inv = replay.capability_map.inventory()
    media.require(inv['controller_inventory_sha256'] == evidence['inventory'],
                  'checkout inventory differs from verified snapshot')
    saved, common = replay_inputs(ROOT)
    common.update({k: inv[k] for k in ('controller_inventory_sha256', 'controller_files')})
    roots = {'checkout': ROOT, 'default': out / 'candidate', 'opt-in': out / 'candidate/opt-in'}
    comparisons = {label: compare(saved, common | generated(root)) for label, root in roots.items()}
    baseline = {key: saved[key] for key in comparisons['checkout']['values']}
    for key, value in baseline.items():
        if key == 'scenario_sha256':
            for digest in value.values():
                sha(digest)
        elif key == 'controller_files':
            media.require(type(value) is int and value > 0, 'invalid controller count')
        else:
            sha(value)
    stale = any(row['strict_mismatches'] or not row['generated_inputs_aligned']
                for row in comparisons.values())
    return {'baseline': baseline, 'comparisons': comparisons,
            'provenance': 'stale' if stale else 'aligned',
            'recapture_required': (['C0 Python records, coverage and provenance on aligned inputs',
                                    'full direct, edge, extra and independent proxy evidence']
                                   if stale else [])}


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('candidate', type=Path, help='isolated review directory containing report.json')
    args = parser.parse_args(argv)
    try:
        result = check(args.candidate)
    except (OSError, ValueError, KeyError, TypeError, IndexError, AttributeError, StopIteration) as exc:
        print(f'invalid replay evidence: {exc}', file=sys.stderr)
        return 2
    print(json.dumps(result, indent=2, sort_keys=True))
    return int(result['provenance'] != 'aligned')


if __name__ == '__main__':
    raise SystemExit(main())
