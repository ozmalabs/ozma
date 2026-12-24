"""Verify the J13 reference set offline before comparing fresh default runs."""

import hashlib
import json
from pathlib import Path
import subprocess
import tempfile


ROOT = Path(__file__).resolve().parents[1]
CAPTURE = ROOT / 'j13/capture/results'


def check_context(path, report):
    # Same serialization as the capture writer, independent of indentation.
    data = json.loads(path.read_bytes())
    canonical = json.dumps(data, sort_keys=True).encode()
    digest = hashlib.sha256(canonical).hexdigest()
    if digest != report['observer_sidecar_sha256']:
        raise ValueError(f'{path.parent.name}: context digest mismatch')
    if report['observer_checks']['all_required_ok'] is not True:
        raise ValueError(f'{path.parent.name}: observer checks failed')


def replay(crate, inputs, expected, status, target):
    command = ['cargo', 'run', '--offline', '--release', '--locked', '--quiet',
               '--target-dir', target, '--manifest-path', ROOT / crate / 'Cargo.toml',
               '--', *inputs]
    run = subprocess.run(command, stdout=subprocess.PIPE, check=False)
    if run.returncode != status or json.loads(run.stdout) != json.loads(expected.read_bytes()):
        raise ValueError(f'{expected.name}: reference replay failed')
    print(f'{expected.name}: reproduced (exit {status})')


def main():
    for label in ('A1', 'B1', 'B2', 'A2'):
        folder = CAPTURE / label
        report = json.loads((folder / 'report.json').read_bytes())
        if report['arm'] != label:
            raise ValueError(f'{label}: mismatched report')
        check_context(folder / 'context.json', report)
    with tempfile.TemporaryDirectory() as target:
        replay('j13/compare', [CAPTURE], ROOT / 'j13/compare/results.json', 0, target)
        # The first pair must still fail with the exact recorded discrepancies.
        for n, code in ((1, 1), (2, 0)):
            inputs = [CAPTURE / 'audit_inputs' / f'{arm}{n}_report.json' for arm in 'AB']
            expected = CAPTURE / 'audits' / f'pair{n}_A{n}_B{n}.json'
            replay('j12/timeline', inputs, expected, code, target)


if __name__ == '__main__':
    main()
