"""Isolated synthetic probe: check session-local Wasm width calls during pane renders."""

import argparse
import json
import re
import subprocess
import tempfile
from pathlib import Path

import bundle
from run import HERE, REVISION, digest

TEST = '''import {test,tier,expect} from 'claude-code/testing'
import Fixtures from './fixtures'
tier('builtin')
for (const n of [1, 2]) {
  test(`probe ${n}`, async ($,on) => {
    const logs: string[] = []
    on('ui.log', ($,e) => {logs.push(e.text);return {value:undefined}})
    const world = Fixtures.inRepository(on)
    await $.session.start(Fixtures.SESSION)
    await $.command.run(Fixtures.DIFF)
    await world.clock.settle()
    for (let i=0;i<4;i++) await $.ui.render(Fixtures.PANE)
    const trace = logs.filter(x=>x.startsWith('DTRACE')).join('|')
    expect(trace).toBe('EXPECTED')
  })
}
'''


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('--repo', type=Path, required=True)
    cli.add_argument('--claude', type=Path, required=True)
    cli.add_argument('--esbuild', type=Path, required=True)
    args = cli.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp) / 'work'
        subprocess.run(['git', 'clone', '--quiet', args.repo.resolve(), root], check=True)
        if subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=root, text=True).strip() != REVISION:
            raise ValueError('wrong revision')
        bundle.apply(root, args.esbuild)
        wasm = bundle.wasm(root)
        entry = root / bundle.TARGET
        if digest(entry.read_bytes()) != json.loads((HERE / 'wasm.json').read_text())['changed'][bundle.TARGET]:
            raise ValueError('entry drift')
        code = entry.read_text().replace('let dWidth;', 'let dWidth; const counts=[0,0,0];').replace(
            'return dExports.width', 'counts[mode]++; counts[2]+=s.length; return dExports.width')
        hook = 'on("ui.render", { component: "Pane" }, async ($, e, next) => {'
        if code.count(hook) != 1:
            raise ValueError('unknown hook')
        entry.write_text(code.replace(hook, hook + '\n await $.ui.log("DTRACE"+counts.join(","),{to:"debug"});'))
        tests = root / 'mods/diff/tests'
        for path in tests.rglob('*.test.ts*'):
            path.unlink()

        def probe(expected):
            (tests / 'probe.test.ts').write_text(TEST.replace('EXPECTED', expected))
            return subprocess.run([args.claude.resolve(), 'plugin', 'test', 'mods/diff/'], cwd=root,
                                  env={'HOME': tmp, 'TMPDIR': tmp, 'PATH': '/usr/bin:/bin', 'CI': 'true',
                                       'CLAUDE_CODE_ENABLE_FUNCTION_HOOKS': '1',
                                       'CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC': '1'},
                                  capture_output=True, text=True, timeout=60, check=False)

        discovery = probe('discover')
        traces = re.findall(r'DTRACE[\d,]+(?:\|DTRACE[\d,]+)+', discovery.stdout)
        if not traces or len(set(traces)) != 1:
            raise ValueError(discovery.stdout[-900:])
        trace = traces[0]
        check = probe(trace)
        if check.returncode or '2 pass' not in check.stdout:
            raise ValueError(check.stdout[-900:])
        rows = [list(map(int, x.removeprefix('DTRACE').split(','))) for x in trace.split('|')]
        if len(rows) != 4 or rows[-1][2] <= rows[0][2]:
            raise ValueError(rows)
        result = {'revision': REVISION, 'wasm': wasm, 'sessions': 2, 'columns': ['cell', 'charged', 'units'],
                  'before_render': rows}
        print(result)
        (HERE / 'calls.json').write_text(json.dumps(result, indent=2) + '\n')


if __name__ == '__main__':
    main()
