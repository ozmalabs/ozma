"""Run identical channel event fixtures through plain Node and Javy under Node WASI."""

import argparse
import copy
import json
from pathlib import Path
from statistics import median
import subprocess
import sys
from tempfile import TemporaryDirectory
from time import perf_counter

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
from fixture import _events_payload, _history_payload  # noqa: E402


def cases():
    for channel in ('a', 'b'):
        data = dict(history=_history_payload(channel, ''), batch=_events_payload(channel, 0))
        expected = dict(seq=3, rows=[dict(id=3, revision=2, author='Ada', text=channel+'-3-edited'),
                                     dict(id=5, revision=1, author='Ada', text=channel+'-5')])
        yield data, expected
        for change in ('tenant', 'seq', 'revision'):
            bad = copy.deepcopy(data)
            if change == 'tenant':
                bad['batch']['tenant'] = 'other'
            elif change == 'seq':
                bad['batch']['events'][1]['seq'] = 3
            else:
                bad['batch']['events'][0]['row']['revision'] = 1
            yield bad, None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--javy', default='javy')
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        wasm = Path(tmp) / 'control.wasm'
        subprocess.run([args.javy, 'build', str(HERE/'reduce.js'), '-J', 'javy-stream-io=y',
                        '-J', 'text-encoding=y', '-o', wasm], check=True, timeout=60)
        commands = {'node': ['node', HERE/'reduce.js'],
                    'javy_node_wasi': ['node', '--no-warnings', HERE/'host.cjs', wasm]}
        timings = {k: [] for k in commands}
        for i, (data, expected) in enumerate(cases()):
            payload = json.dumps(data).encode()
            for key in list(commands)[::1 if i % 2 == 0 else -1]:
                start = perf_counter()
                out = subprocess.check_output(commands[key], input=payload, timeout=5)
                elapsed = (perf_counter() - start) * 1000
                if json.loads(out) != expected:
                    raise AssertionError((key, i, out))
                timings[key].append(round(elapsed, 3))
        shared = HERE.parent / 'reducers'
        common = Path(tmp) / 'shared.wasm'
        subprocess.run([args.javy, 'build', shared/'reducer.js', '-J', 'javy-stream-io=y',
                        '-J', 'text-encoding=y', '-o', common], check=True, timeout=60)
        payload = (shared/'input.txt').read_bytes()
        reference = subprocess.check_output([shared/'build/reducer-native', shared/'input.txt'], timeout=5)
        output = subprocess.check_output(['node', '--no-warnings', HERE/'host.cjs', common],
                                         input=payload, timeout=5)
        if output != reference:
            raise AssertionError('Javy shared fixture differs from native output')
        print(json.dumps(dict(node=subprocess.check_output(['node', '--version'], text=True).strip(),
                              shared_fixture_bytes=len(output), shared_fixture_matched=True,
                              javy=subprocess.check_output([args.javy, '--version'], text=True).strip(),
                              static_module_bytes=wasm.stat().st_size, process_wall_ms=timings,
                              median_ms={k: median(v) for k, v in timings.items()}), indent=2))


if __name__ == '__main__':
    main()
