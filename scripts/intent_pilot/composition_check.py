"""Independent Node, browser and native callback observations over one shared JS region."""

import argparse
import json
import subprocess
from pathlib import Path

from playwright.sync_api import sync_playwright
from subpacks import digest

HERE = Path(__file__).resolve().parent
SCRIPTS = ['message-list', 'pager', 'window-state', 'channel-composition']
ROWS = [{'id': n, 'revision': 1, 'author': 'Ada', 'text': f'message {n}'} for n in range(1, 10)]
COMMANDS = ['prev', 'next', 'next', 'prev', 'next', 'next', 'next', 'next', 'prev']
PAGES = [1, 2, 3, 2, 3, 4, 5, 5, 4]
NODE = '''
require('./components/window-state.js');
const input = JSON.parse(require('node:fs').readFileSync(0, 'utf8'));
const state = globalThis.OzmaWindowState.create(input.rows, 2);
let visible = state.select(1);
const history = [1];
const output = input.callbacks.map(next => {
  if (next !== null) { visible = state.select(next); history.push(next); }
  return {page:state.current(), calls:history.slice(), ids:visible.map(row=>row.id)};
});
process.stdout.write(JSON.stringify(output));
'''


def browser_run(browser, scripts):
    page = browser.new_page(service_workers='block')
    try:
        page.set_content('<ul id="rows"></ul><div id="pager"></div>')
        for source in scripts.values():
            page.add_script_tag(content=source)
        page.evaluate('''rows => { window.channel = OzmaChannel.create(
            document.querySelector('#rows'), document.querySelector('#pager'), rows); }''', ROWS)
        return page.evaluate('''actions => actions.map(action => {
            document.querySelector('.ozma-pager-' + action).click();
            const snap = window.channel.snapshot();
            const ids = [...document.querySelectorAll('#rows li')].map(row=>+row.dataset.id);
            return {...snap, ids};
        })''', COMMANDS)
    finally:
        page.close()


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('--chrome', required=True)
    cli.add_argument('--esbuild', required=True)
    args = cli.parse_args()
    scripts = {name: (HERE / f'components/{name}.js').read_text() for name in SCRIPTS}
    optimized = subprocess.check_output([args.esbuild, '--bundle', '--format=iife', '--minify'],
                                        input=scripts['window-state'], text=True, timeout=10)
    changed = dict(scripts)
    changed['channel-composition'] = scripts['channel-composition'].replace(
        'pagerRoot, show', 'pagerRoot, function () { show(1); }')
    payload = [{'action': 'render', 'page': 1, 'total': 5}] + [{'action': a} for a in COMMANDS]
    out = subprocess.check_output([HERE / 'view/target/release/pager'], timeout=5,
                                  input=''.join(json.dumps(a) + '\n' for a in payload), text=True)
    frames = [json.loads(line) for line in out.splitlines()]
    callbacks = [frame['callback'] for frame in frames[1:]]
    if [f['page'] for f in frames[1:]] != PAGES:
        raise AssertionError('native page sequence')
    node = json.loads(subprocess.check_output(['node', '-e', NODE], cwd=HERE, timeout=5,
                      input=json.dumps({'rows': ROWS, 'callbacks': callbacks}).encode()))
    expected = []
    history = [1]
    for n in PAGES:
        if history[-1] != n:
            history.append(n)
        expected.append({'page': n, 'calls': history.copy(), 'ids': list(range(n*2-1, min(n*2+1, 10)))})
    if node != expected:
        raise AssertionError('Node state differs from expected rows')
    alternate = NODE.replace("require('./components/window-state.js');", optimized)
    if json.loads(subprocess.check_output(['node', '-e', alternate], cwd=HERE, timeout=5,
                  input=json.dumps({'rows': ROWS, 'callbacks': callbacks}).encode())) != expected:
        raise AssertionError('optimized Node state differs')
    engines = {}
    with sync_playwright() as pw:
        for name in ('chromium', 'firefox'):
            browser = getattr(pw, name).launch(**({'executable_path': args.chrome} if name == 'chromium' else {}))
            try:
                if browser_run(browser, scripts) != node or browser_run(browser, changed) == node:
                    raise AssertionError(f'{name} missed callback difference')
                if browser_run(browser, {**scripts, 'window-state': optimized}) != node:
                    raise AssertionError(f'{name} optimized state differs')
                engines[name] = browser.version
            finally:
                browser.close()
    print(json.dumps({'digests': {k: digest(v.encode()) for k, v in scripts.items()},
                      'shared_optimized': digest(optimized.encode()),
                      'engines': engines, 'node': subprocess.check_output(['node', '-v'], text=True).strip(),
                      'callbacks': callbacks, 'pages': PAGES, 'rows': [s['ids'] for s in node],
                      'changed_owner_detected': True}, indent=2))


if __name__ == '__main__':
    main()
