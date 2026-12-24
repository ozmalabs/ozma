"""Test frozen predictions against a B-first visit on the owned fixture."""

import argparse
from contextlib import redirect_stdout
import json
import sys
from threading import Thread

from playwright.sync_api import sync_playwright

from fixture import COMPONENTS, make_server
from observe import dependencies
from projection import project


ACTIONS = [('open', 'b'), ('older', 'b'), ('events', 'b'), ('switch', 'a'), ('return', 'b')]
PATHS = ['/history?channel=b', '/history?channel=b&cursor=older',
         '/events?channel=b&after=0', '/history?channel=a', None]
REORDERED = [0, 3, 4, 1, 2, 3, 4]
HEARTBEAT = '/fixture-heartbeat'


def check(actual, expected, label):
    if actual != expected:
        raise AssertionError(f'{label}: {actual!r} != {expected!r}')


def attribute(paths):
    """Only ignore the fixture's declared heartbeat and browser icon."""
    candidates = [p for p in paths if p not in ('/favicon.ico', HEARTBEAT, '/?initial=b')
                  and p not in COMPONENTS]
    if len(candidates) > 1:
        return None
    if candidates and candidates[0] not in PATHS:
        return None
    return candidates


def visit(browser, server, mapping, *, duplicate=False, reordered=False, drift=False):
    origin = f'http://127.0.0.1:{server.server_port}'
    context = browser.new_context(service_workers='block')
    page = context.new_page()
    replies = []
    page.on('response', lambda r: replies.append(r) if r.url.removeprefix(origin) in PATHS else None)
    page.route('**/*', lambda r: r.continue_() if r.request.url.startswith(origin + '/')
               else r.abort())
    if drift:
        def new_revision(route):
            response = route.fetch()
            data = response.json()
            data['events'][-1]['row']['id'] = 6
            data['events'][-1]['row']['author'] = 'Lin'
            data['events'][-1]['row']['text'] = 'Revised fixture'
            route.fulfill(response=response, json=data)
        page.route(origin + '/events?channel=b&after=0', new_revision)
    try:
        previous = 'start'
        edges = []
        inputs = []
        saved_views = {}
        order = REORDERED if reordered else range(len(ACTIONS))
        for step, index in enumerate(order):
            gesture, channel = ACTIONS[index]
            expected_path = None if reordered and step >= 5 else PATHS[index]
            start = len(server.requests)
            if gesture == 'open':
                page.goto(origin + '/?initial=b')
            else:
                button = gesture if gesture in ('older', 'events') else channel
                if gesture == 'older':
                    # Launch two fetches in the same task. Only the controlled
                    # heartbeat is known to be unrelated. Never guess which of
                    # two identical requests belongs to the gesture.
                    noise = expected_path if duplicate else HEARTBEAT
                    page.evaluate('''async noise => {
                        const other = fetch(noise, {cache:'no-store'});
                        document.getElementById('older').click();
                        await (await other).text();
                    }''', noise)
                else:
                    page.locator('#' + button).press('Enter')
            page.wait_for_function('''channel =>
                document.getElementById(channel).getAttribute('aria-pressed') === 'true' &&
                !document.getElementById('events').disabled &&
                document.querySelector('#rows [data-id]') !== null''', arg=channel, timeout=5000)
            state = page.evaluate('''() => {
                const channel = document.querySelector('button[aria-pressed=true]').id;
                const rows = [...document.querySelectorAll('#rows > [data-id]')];
                return channel + ':' + rows.map(r => r.dataset.id + '@' + r.dataset.revision).join(',');
            }''')
            traffic = server.requests[start:]
            selected = attribute(traffic)
            if gesture == 'older' and duplicate:
                check(traffic.count(expected_path), 2, 'duplicate control')
                check(selected, None, 'ambiguous attribution')
                return None
            if gesture == 'older':
                check(traffic.count(HEARTBEAT), 1, 'heartbeat control')
            check(selected, [expected_path] if expected_path else [], gesture)
            if expected_path:
                check(len(replies), len(inputs) + 1, 'unexpected response count')
                response = replies[-1]
                check(response.url.removeprefix(origin), expected_path, 'response path')
                body = response.json()
                inputs.append((gesture, expected_path, body))
                received = body.get('rows', []) + [e['row'] for e in body.get('events', []) if 'row' in e]
                for row in received:
                    projected = project(mapping, row)
                    node = page.locator(f'#rows > [data-id="{projected["id"]}"]')
                    check(node.locator('.text').text_content(), projected['text'], 'projected text')
                    check(node.locator('.author').text_content(), projected['author'], 'projected author')
                    check(int(node.get_attribute('data-revision')), projected['revision'], 'projected revision')
            content = page.locator('#rows > [data-id]').evaluate_all('''rows => rows.map(r => [
                r.dataset.id, r.dataset.revision, r.querySelector('.author').textContent,
                r.querySelector('.text').textContent])''')
            if selected:
                saved_views[channel] = content
            else:
                check(content, saved_views[channel], 'stale cached row content')
            edges.append(dict(gesture=gesture, **{'from': previous, 'to': state},
                              responses=len(selected)))
            previous = state
        linked = dependencies(inputs)
        older_index = 2 if reordered else 1
        check(linked[older_index]['cursor'], '0.next', 'pagination source')
        check(linked[older_index + 1]['after'], f'{older_index}.seq', 'event source')
        return edges
    finally:
        context.close()


def main():
    from learn import fit, predict
    from verify import observe, check_requests
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--executable', help='Chromium executable; otherwise use Firefox')
    args = parser.parse_args()
    training = []
    mapping = {}
    with make_server() as source, redirect_stdout(sys.stderr):
        worker = Thread(target=source.serve_forever, daemon=True)
        worker.start()
        try:
            observe(source.server_port, args.executable, training_edges=training, mapping=mapping)
            check_requests(source)
        finally:
            source.shutdown()
            worker.join()
    model = fit(training)
    frozen = json.dumps(model, sort_keys=True)
    expected = predict(json.loads(frozen), ACTIONS)
    reordered = predict(json.loads(frozen), [ACTIONS[i] for i in REORDERED])
    with make_server() as server, sync_playwright() as pw:
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            browser = pw.chromium.launch(executable_path=args.executable) if args.executable else pw.firefox.launch()
            actual = visit(browser, server, mapping)
            check(actual, expected, 'B-first predictions')
            check(visit(browser, server, mapping), expected, 'fresh context')
            check(visit(browser, server, mapping, reordered=True), reordered, 'changed gesture order')
            check(visit(browser, server, mapping, duplicate=True), None, 'duplicate control')
            changed = visit(browser, server, mapping, drift=True)
            check([i for i, (a, b) in enumerate(zip(expected, changed, strict=True))
                   if a['to'] != b['to']], [2, 4], 'same-shape drift and cache propagation')
            print(json.dumps(dict(browser=browser.version, projection=mapping, edges=actual, reordered=reordered, fresh_context=True,
                                  duplicate_abstained=True, heartbeat_excluded=True,
                                  drifted_view=changed[2]['to'], drifted_return=changed[4]['to'],
                                  changed_input_requires_new_evidence=True), indent=2))
            browser.close()
        finally:
            server.shutdown()
            thread.join()


if __name__ == '__main__':
    main()
