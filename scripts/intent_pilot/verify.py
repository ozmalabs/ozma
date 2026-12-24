"""Compare browser observations and both Rust paths against a separate oracle."""

import argparse
import copy
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import subprocess
import tempfile
from threading import Thread

from playwright.sync_api import sync_playwright

from fixture import COMPONENTS, make_server
from observe import candidate, dependencies
from projection import infer
from subpacks import match, observed_resources, PROFILES


HERE = Path(__file__).resolve().parent
PATHS = ['/history?channel=a', '/history?channel=a&cursor=older',
         '/events?channel=a&after=0', '/history?channel=b']


def snapshot(channel, ids, seq=0):
    rows = []
    for key in ids:
        edited = key == 3 and seq == 3
        rows.append(dict(id=key, author='Ada', revision=2 if edited else 1,
                         text=f'{channel}-{key}' + ('-edited' if edited else '')))
    return dict(tenant='demo', channel=channel, seq=seq, rows=rows,
                next='older' if ids == [3, 4] else None)


EXPECTED = [snapshot('a', [3, 4]), snapshot('a', [1, 2, 3, 4]),
            snapshot('a', [1, 2, 3, 5], 3), snapshot('b', [3, 4]),
            snapshot('a', [1, 2, 3, 5], 3)]


def equal(label, actual, expected):
    if actual != expected:
        raise AssertionError(f'{label}: {actual!r} != {expected!r}')


def check_requests(server):
    equal('server requests', [p for p in server.requests if p not in ('/', '/favicon.ico')
                              and p not in COMPONENTS], PATHS)
    server.requests.clear()


def observe(port, executable, *, training_edges=None, mapping=None):
    origin = f'http://127.0.0.1:{port}'
    records = []
    with sync_playwright() as pw:
        browser = pw.chromium.launch(executable_path=executable) if executable else pw.firefox.launch()
        page = browser.new_page(service_workers='block')
        assets = []
        page.on('response', lambda r: assets.append(r) if r.url.removeprefix(origin) in COMPONENTS else None)
        page.route('**/*', lambda route: route.continue_() if route.request.url.startswith(origin + '/')
                   else route.abort())
        page.on('response', lambda response: records.append(response)
                if response.url.removeprefix(origin) in PATHS else None)
        transitions = []
        previous = 'start'
        consumed = 0
        page.goto(origin)
        page.add_style_tag(content='#rows {max-height: 55px; overflow-anchor: none}')
        for action, expected in zip([None, 'older', 'events', 'b', 'a'], EXPECTED, strict=True):
            if action:
                button = page.locator('#' + action)
                button.focus()
                button.press('Enter')
            page.wait_for_function('''rows => {
                const nodes = [...document.querySelectorAll('#rows > [data-id]')];
                return nodes.length === rows.length && nodes.every((n, i) =>
                    +n.dataset.id === rows[i].id && +n.dataset.revision === rows[i].revision &&
                    n.querySelector('.author').textContent.trim() === rows[i].author &&
                    n.querySelector('.text').textContent.trim() === rows[i].text);
            }''', arg=expected['rows'], timeout=5000)
            equal('active channel', page.locator('button[aria-pressed=true]').get_attribute('id'),
                  expected['channel'])
            if action is None and mapping is not None:
                rendered = page.locator('#rows > [data-id]').evaluate_all('''nodes => nodes.map(r => ({
                    id: +r.dataset.id, revision: +r.dataset.revision,
                    author: r.querySelector('.author').textContent,
                    text: r.querySelector('.text').textContent
                }))''')
                mapping.update(infer(records[0].json()['rows'], rendered))
            gesture = {None: 'open', 'older': 'older', 'events': 'events',
                       'b': 'switch', 'a': 'return'}[action]
            # Capture each gesture window separately. A view can change with
            # no network response; positional zipping would lose that edge.
            current = page.evaluate('''() => {
                const channel = document.querySelector('button[aria-pressed=true]').id;
                const rows = [...document.querySelectorAll('#rows > [data-id]')];
                return `${channel}:${rows.map(r => r.dataset.id + '@' + r.dataset.revision).join(',')}`;
            }''')
            transitions.append((previous, gesture, current, records[consumed:]))
            previous, consumed = current, len(records)
            if action in ('older', 'events', 'a'):
                offset = page.locator('#rows [data-id="3"]').evaluate(
                    'row => row.offsetTop - row.parentElement.scrollTop')
                if abs(offset) > 1:
                    raise AssertionError(f'{action} lost scroll anchor: {offset}')
        equal('L1 paths', [r.url.removeprefix(origin) for r in records], PATHS)
        bodies = [r.json() for r in records]
        equal('gesture response counts', [len(batch) for _, _, _, batch in transitions],
              [1, 1, 1, 1, 0])
        equal('restored view', transitions[-1][2], transitions[2][2])
        bindings = dependencies((gesture, response.url.removeprefix(origin), response.json())
                                for _, gesture, _, batch in transitions for response in batch)
        equal('argument provenance', bindings, [
            {'channel': 'gesture.channel'},
            {'channel': 'gesture.channel', 'cursor': '0.next'},
            {'channel': 'gesture.channel', 'after': '1.seq'},
            {'channel': 'gesture.channel'},
        ])
        evidence = candidate((gesture, response.request.method,
                              response.url.removeprefix(origin), response.json())
                             for _, gesture, _, batch in transitions for response in batch)
        graph = [{'from': start, 'gesture': gesture, 'to': end,
                  'responses': len(batch)} for start, gesture, end, batch in transitions]
        equal('fixture transition graph', graph, json.loads((HERE / 'transitions.json').read_text()))
        if training_edges is not None:
            training_edges.extend(graph)
        equal('observed bindings', evidence, json.loads((HERE / 'observed.json').read_text()))
        declared = json.loads((HERE / 'rust/package.json').read_text())
        catalog = json.loads((HERE / 'subpacks.json').read_text())
        equal('component matches', match(catalog, declared, observed_resources(assets, origin)),
              dict.fromkeys(PROFILES, 'offline-candidate'))
        signatures = {(op['method'], op['path'], tuple(sorted(q['name'] for q in op['query']))):
                      sorted(op['response']['required_fields']) for op in declared['operations']}
        equal('declared vs observed', signatures,
              {(op['method'], op['path'], tuple(op['parameters'])): op['fields']
               for op in evidence['operations']})
        # A later response from another tenant must not change this view.
        page.route(origin + '/events?channel=a&after=3', lambda r: r.fulfill(json={
            'tenant': 'other', 'channel': 'a',
            'events': [{'kind': 'delete', 'id': 3, 'seq': 4}],
        }))
        page.locator('#events').press('Enter')
        page.locator('#status').filter(has_text='events failed').wait_for(timeout=3000)
        equal('foreign delete', page.locator('#rows .text').all_text_contents(),
              [row['text'] for row in EXPECTED[-1]['rows']])
        page.route(origin + '/events?channel=a&after=3', lambda r: r.fulfill(json={
            'tenant': 'demo', 'channel': 'a',
            'events': [{'kind': 'delete', 'id': 3, 'seq': 4},
                       {'kind': 'delete', 'id': 999, 'seq': 5}],
        }))
        page.locator('#events').press('Enter')
        page.locator('#status').filter(has_text='unexpected transition').wait_for(timeout=3000)
        equal('atomic rollback', page.locator('#rows .text').all_text_contents(),
              [row['text'] for row in EXPECTED[-1]['rows']])
        print('L0 keyboard workflow and L1 synthetic capture:', browser.version)
        browser.close()
    return bodies


def run(binary, mode, *args, reject=False, expected=EXPECTED):
    result = subprocess.run([binary, '--mode', mode, *args], capture_output=True,
                            text=True, timeout=10)
    if reject:
        if result.returncode <= 0 or result.returncode == 101 or result.stdout.strip():
            raise AssertionError(f'{mode} failed to reject cleanly: {result}')
    else:
        if result.returncode:
            raise RuntimeError(result.stderr)
        equal(mode, json.loads(result.stdout), expected)
        return result.stdout


def render(snapshots):
    view = HERE / 'view/target/debug/intent-pilot-view'
    frames = subprocess.check_output([view, '--height', '2'], input=snapshots,
                                     text=True, timeout=5).strip().split('\n\n')
    for frame, state in zip(frames, EXPECTED, strict=True):
        header, *rows = frame.splitlines()
        if 'anchor=3 |' not in header:
            raise AssertionError(f'lost native scroll anchor: {header}')
        equal('native viewport', rows, [f"[{r['id']}#{r['revision']}] {r['author']}: {r['text']}"
                                        for r in state['rows'][-2:]])


def fail_closed(binary, bodies):
    """Substitute a failing first response and check that neither client retries."""
    seen = []

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            seen.append(self.path)
            self.send_response(status)
            self.send_header('Content-Type', 'application/json')
            self.send_header('Content-Length', str(len(body)))
            if status == 302:
                self.send_header('Location', '/redirect-target')
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *args):
            pass

    valid = json.dumps(bodies[0]).encode()
    with ThreadingHTTPServer(('127.0.0.1', 0), Handler) as server:
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            for mode in ('native', 'package'):
                for status, body in [(302, valid), (401, valid), (403, valid),
                                     (429, valid), (200, b'{')]:
                    seen.clear()
                    run(binary, mode, '--port', str(server.server_port), reject=True)
                    equal(f'{mode} HTTP {status}', seen, PATHS[:1])
                print(mode, 'redirect, denied, throttled and malformed: no retry')
        finally:
            server.shutdown()
            thread.join()


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('--binary', type=Path, default=HERE / 'rust/target/debug/intent-pilot')
    cli.add_argument('--executable')
    args = cli.parse_args()
    with make_server() as server:
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            bodies = observe(server.server_port, args.executable)
            check_requests(server)
            for mode in ('native', 'package'):
                render(run(args.binary, mode, '--port', str(server.server_port)))
                check_requests(server)
                print(mode, 'live fixture: five states, four requests')
        finally:
            server.shutdown()
            thread.join()
    fail_closed(args.binary, bodies)
    # Replay only after the fixture has stopped. These bodies are synthetic.
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp) / 'responses.json'
        for mode in ('native', 'package'):
            path.write_text(json.dumps(bodies))
            run(args.binary, mode, '--offline', path)
            # A second valid input catches clients that reconstruct fixture
            # constants instead of carrying new content through cache restore.
            variant = copy.deepcopy(bodies)
            variant[2]['events'][0]['row']['text'] = 'Revised: café <b>plain text</b>'
            expected = copy.deepcopy(EXPECTED)
            for index in (2, 4):
                expected[index]['rows'][2]['text'] = 'Revised: café <b>plain text</b>'
            path.write_text(json.dumps(variant))
            run(args.binary, mode, '--offline', path, expected=expected)
            for change in ('tenant', 'sequence', 'channel'):
                bad = copy.deepcopy(bodies)
                if change == 'tenant':
                    bad[1]['tenant'] = 'other'
                elif change == 'sequence':
                    bad[2]['events'][1]['seq'] = 8
                else:
                    bad[3]['channel'] = 'a'
                path.write_text(json.dumps(bad))
                run(args.binary, mode, '--offline', path, reject=True)
            print(mode, 'offline replay: matched; tenant, gap and channel rejected')


if __name__ == '__main__':
    main()
