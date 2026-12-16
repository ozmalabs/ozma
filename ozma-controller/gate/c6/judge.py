#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Judge the C6 gate: the legacy controller suite with Rust as the only state owner.

    judge.py --base DIR --core DIR --expected c6-expected.json --report report.md

``DIR/*.xml`` are JUnit reports of the same test files: ``base`` run by
plain pytest (main.py's modules owning their state, as before C6), ``core``
run inside the legacy worker under the Rust core (``c6_app``). Per test:

* ``pass``: passes under the core;
* ``pre-existing``: fails or is skipped in both runs the same way;
* ``refused``: fails under the core on a write the launcher's guard refused
  (``CoreOwnedStateError``) and is listed in ``expected`` (the test
  exercises a Python store implementation the core replaced);
* ``replaced``: listed in ``expected`` as ``replaced`` (the module's own
  store is a core client in the legacy capability, so the test's direct
  file checks see nothing) and fails without a guard refusal;
* anything else (a test that passes in the base and fails under the core
  without being listed, or listed by its exact name and now passing, a
  ``refused`` test failing without a guard refusal, a guard refusal in a
  passing test) is a **gate failure**.

The C6.1 owner tests (``test_c6_owner.py``) must all pass. Rust may maintain
the empty/compatibility token and node-metadata files for whole-product
Python rollback; the gate's in-process audit hook detects Python writes to
those core-owned paths instead of requiring the files to be absent.
"""
import argparse
import fnmatch
import json
import sys
import xml.etree.ElementTree as ET
from pathlib import Path


OWNER_TESTS = 5


def outcomes(directory):
    out = {}
    for xml in sorted(Path(directory).glob('*.xml')):
        for case in ET.parse(xml).getroot().iter('testcase'):
            name = f"{case.get('classname')}::{case.get('name')}"
            kind, text = 'pass', ''
            for child in case:
                if child.tag in ('failure', 'error'):
                    kind, text = 'fail', (child.get('message') or '') + '\n' + (child.text or '')
                elif child.tag == 'skipped':
                    kind = 'skip'
            props = {p.get('name'): p.get('value') for p in case.iter('property')}
            if kind != 'fail' or name not in out:
                out[name] = (kind, text, props)
            else:
                prev = out[name]
                out[name] = ('fail', prev[1] + text, {**prev[2], **props})
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--base', required=True)
    ap.add_argument('--core', required=True)
    ap.add_argument('--expected', required=True)
    ap.add_argument('--report', required=True)
    ap.add_argument('--controller-dir', required=True)
    a = ap.parse_args()
    expected = json.loads(Path(a.expected).read_text())['tests']
    base, core = outcomes(a.base), outcomes(a.core)

    def listed(name):
        for pattern, entry in expected.items():
            if fnmatch.fnmatchcase(name, pattern):
                return dict(entry, exact=not any(ch in pattern for ch in '*?['))
        return None

    rows, failures = {'pass': [], 'pre-existing': [], 'refused': [], 'replaced': []}, []
    for name in sorted(set(base) | set(core)):
        b = base.get(name, ('missing', '', {}))
        c = core.get(name, ('missing', '', {}))
        guard = 'CoreOwnedStateError' in c[1] or 'core-owned state' in c[1] or 'c6_guard' in c[2]
        entry = listed(name)
        owner_test = 'test_c6_owner' in name
        if owner_test:
            (rows['pass'] if c[0] == 'pass' else failures).append((name, c[0], c[1][:300]))
            continue
        if c[0] == 'pass' and not ('c6_guard' in c[2]):
            if entry is not None and entry['exact']:
                failures.append((name, 'listed but passes', entry['reason']))
            else:
                rows['pass'].append((name, '', ''))
        elif c[0] == b[0] and c[0] in ('skip', 'fail') and not guard:
            rows['pre-existing'].append((name, c[0], c[1].strip().splitlines()[0][:160] if c[1].strip() else ''))
        elif entry is not None and entry['class'] == 'refused' and guard:
            rows['refused'].append((name, entry['reason'], ''))
        elif entry is not None and entry['class'] == 'replaced' and c[0] == 'fail':
            rows['replaced'].append((name, entry['reason'], ''))
        else:
            failures.append((name, f'base {b[0]}, core {c[0]}{" (guard)" if guard else ""}', c[1][:400]))
    owners = [r for r in rows['pass'] if 'test_c6_owner' in r[0]]
    if len(owners) < OWNER_TESTS:
        failures.append(('test_c6_owner', f'{len(owners)} of {OWNER_TESTS} owner tests passed', ''))

    lines = ['# C6 gate: the legacy controller suite with Rust as the only state owner', '']
    lines.append('| class | tests |')
    lines.append('|---|---|')
    for k, v in rows.items():
        lines.append(f'| {k} | {len(v)} |')
    lines.append(f'| **failures** | {len(failures)} |')
    lines.append('')
    for k in ('refused', 'replaced', 'pre-existing'):
        if rows[k]:
            lines.append(f'## {k}')
            lines.append('')
            for name, why, extra in rows[k]:
                lines.append(f'- `{name}`: {why}{" — " + extra if extra else ""}')
            lines.append('')
    if failures:
        lines.append('## failures')
        lines.append('')
        for name, why, extra in failures:
            lines.append(f'- `{name}`: {why}')
            if extra:
                lines.append('  ```')
                lines.extend('  ' + line for line in extra.splitlines()[:12])
                lines.append('  ```')
        lines.append('')
    lines.append('GATE PASS' if not failures else 'GATE FAIL')
    Path(a.report).write_text('\n'.join(lines) + '\n')
    print('\n'.join(lines[:12]))
    print('GATE PASS' if not failures else f'GATE FAIL ({len(failures)})')
    return 0 if not failures else 1


if __name__ == '__main__':
    sys.exit(main())
