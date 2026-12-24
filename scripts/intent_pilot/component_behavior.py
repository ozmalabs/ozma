"""Compare message-list component behavior in a real browser via route interception."""

import argparse
import json
import subprocess
from pathlib import Path
from threading import Thread

from fixture import make_server
from playwright.sync_api import sync_playwright
from subpacks import digest

HERE = Path(__file__).resolve().parent
SOURCE = HERE / 'components/message-list.js'
STEPS = [
    ('open', None, ['3', '4'], ['1', '1'], 'a', 'loaded 2 messages'),
    ('older', '#older', ['1', '2', '3', '4'], ['1', '1', '1', '1'], 'a',
     '4 messages loaded'),
    ('events', '#events', ['1', '2', '3', '5'], ['1', '1', '2', '1'], 'a',
     'applied 3 events, sequence 3'),
    ('switch_b', '#b', ['3', '4'], ['1', '1'], 'b', 'loaded 2 messages'),
    ('return_a', '#a', ['1', '2', '3', '5'], ['1', '1', '2', '1'], 'a',
     '4 messages, sequence 3'),
]


def _wait_for(page, ids, revisions, channel, status_part):
    page.wait_for_function('''expected => {
        const active = document.querySelector('button[aria-pressed="true"]');
        const rows = [...document.querySelectorAll('#rows > [data-id]')];
        return active && active.id === expected.channel &&
            document.getElementById('status').textContent.includes(expected.status) &&
            rows.length === expected.ids.length &&
            rows.every((row, index) =>
                row.dataset.id === expected.ids[index] &&
                row.dataset.revision === expected.revisions[index]);
    }''', arg={'ids': ids, 'revisions': revisions, 'channel': channel,
               'status': status_part}, timeout=5000)


def _state(page, step):
    state = page.evaluate('''() => {
        const rowsEl = document.getElementById('rows');
        const rows = [...rowsEl.querySelectorAll(':scope > [data-id]')];
        const anchorRow = rows.find(row => row.dataset.id === '3');
        return {
            dom_text: rowsEl.textContent,
            row_texts: rows.map(row => row.textContent),
            ids: rows.map(row => row.dataset.id),
            rows: rows.map(row => ({
                id: row.dataset.id,
                revision: row.dataset.revision,
                author: row.querySelector('.author')?.textContent ?? null,
                text: row.querySelector('.text')?.textContent ?? null,
            })),
            channel: document.querySelector('button[aria-pressed="true"]')?.id ?? null,
            status: document.getElementById('status').textContent,
            scrollTop: rowsEl.scrollTop,
            anchor: anchorRow
                ? {id: '3', offset: anchorRow.offsetTop - rowsEl.scrollTop}
                : null,
            keyboard: {
                focused: document.activeElement?.id || document.activeElement?.tagName || null,
                pressed: Object.fromEntries(['a', 'b'].map(id =>
                    [id, document.getElementById(id).getAttribute('aria-pressed')])),
                disabled: Object.fromEntries(['a', 'b', 'older', 'events'].map(id =>
                    [id, document.getElementById(id).disabled])),
            },
        };
    }''')
    return {'step': step, **state}


def _activate_with_keyboard(page, selector):
    page.locator(selector).focus()
    page.keyboard.press('Enter')


def _run_variant(browser, origin, variant_source, extra_check=None):
    page = browser.new_page(service_workers='block')
    asset_url = origin + '/components/message-list.js'

    def intercept(route):
        url = route.request.url
        if url == asset_url:
            route.fulfill(status=200, body=variant_source,
                          content_type='text/javascript; charset=utf-8')
        elif url.startswith(origin + '/'):
            route.continue_()
        else:
            route.abort()

    page.route('**/*', intercept)
    try:
        page.goto(origin)
        page.add_style_tag(content='#rows {max-height: 55px; overflow-anchor: none}')
        trace = []
        for step, selector, ids, revisions, channel, status_part in STEPS:
            if selector is not None:
                _activate_with_keyboard(page, selector)
            _wait_for(page, ids, revisions, channel, status_part)
            if selector is None:
                page.evaluate('''() => {
                    const el = document.getElementById('rows');
                    const max = el.scrollHeight - el.clientHeight;
                    el.scrollTop = Math.min(10, max);
                }''')
            state = _state(page, step)
            if state['ids'] != ids:
                raise AssertionError(f'{step}: rendered IDs {state["ids"]!r} != {ids!r}')
            trace.append(state)
        if extra_check is not None:
            return trace, extra_check(page)
        return trace
    finally:
        page.close()


def _anchor_preserved(trace):
    by_step = {state['step']: state for state in trace}
    baseline = by_step['open']['anchor']
    if baseline is None or by_step['open']['scrollTop'] <= 0:
        return False
    for step in ('older', 'events', 'return_a'):
        anchor = by_step[step]['anchor']
        if (anchor is None or anchor['id'] != baseline['id']
                or abs(anchor['offset'] - baseline['offset']) > 1):
            return False
    return True


def _differences(left, right, path=''):
    if type(left) is not type(right):
        return [f'{path}: {left!r} != {right!r}']
    if isinstance(left, dict):
        out = []
        for key in sorted(set(left) | set(right)):
            if key not in left or key not in right:
                out.append(f'{path}/{key}: missing')
            else:
                out.extend(_differences(left[key], right[key], f'{path}/{key}'))
        return out
    if isinstance(left, list):
        if len(left) != len(right):
            return [f'{path}: length {len(left)} != {len(right)}']
        out = []
        for index, (a, b) in enumerate(zip(left, right)):
            out.extend(_differences(a, b, f'{path}/{index}'))
        return out
    return [] if left == right else [f'{path}: {left!r} != {right!r}']


def check(executable=None, minified=None):
    original = SOURCE.read_text(encoding='utf-8')
    renamed = original.replace('rowsEl', 'container')
    altered = original.replace('row.author;', 'row.text;')
    for label, variant in (('renamed', renamed), ('altered', altered)):
        if variant == original:
            raise ValueError(f'stale {label} component mutation')

    engine = 'chromium' if executable else 'firefox'
    with make_server() as server:
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            origin = f'http://127.0.0.1:{server.server_port}'
            with sync_playwright() as pw:
                browser = (pw.chromium.launch(executable_path=executable)
                           if executable else pw.firefox.launch())
                try:
                    version = browser.version
                    traces = {
                        'original': _run_variant(browser, origin, original),
                        'renamed': _run_variant(browser, origin, renamed),
                        'altered': _run_variant(browser, origin, altered),
                    }
                    if minified is not None:
                        traces['minified'] = _run_variant(browser, origin, minified)
                finally:
                    browser.close()
        finally:
            server.shutdown()
            thread.join()

    original_trace = traces['original']
    renamed_equal = original_trace == traces['renamed']
    altered_differs = original_trace != traces['altered']
    altered_text_differs = ([s['dom_text'] for s in original_trace]
                            != [s['dom_text'] for s in traces['altered']])
    anchors = {name: _anchor_preserved(trace) for name, trace in traces.items()}
    if not renamed_equal:
        diff = _differences(original_trace, traces['renamed'])
        raise AssertionError(f'renamed component behavior differs from original: {diff[:8]}')
    if not altered_differs or not altered_text_differs:
        raise AssertionError('altered component did not change rendered behavior')
    if not anchors['original'] or not anchors['renamed']:
        raise AssertionError(f'anchor not preserved: {anchors}')
    if minified is not None and original_trace != traces['minified']:
        raise AssertionError('minified component differed on the fixture')
    return {
        'ok': True,
        'engine': engine,
        'browser_version': version,
        'source_digests': {name: digest(source.encode()) for name, source in
                           [('original', original), ('renamed', renamed), ('altered', altered)]},
        'checks': {
            'original_renamed_equal': renamed_equal,
            'altered_differs': altered_differs,
            'altered_dom_text_differs': altered_text_differs,
            'anchor_preserved': anchors,
        },
        'variants': traces,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--executable', help='Chromium executable; otherwise use Firefox')
    parser.add_argument('--both', action='store_true', help='emit compact two-engine evidence')
    parser.add_argument('--esbuild', help='also check a real minified build with --both')
    args = parser.parse_args()
    if args.both:
        if not args.executable:
            parser.error('--both needs --executable for Chromium')
        minified = None
        if args.esbuild:
            minified = subprocess.check_output([args.esbuild, SOURCE, '--minify-identifiers',
                                                '--minify-whitespace'], text=True)
        reports = [check(minified=minified), check(args.executable, minified)]
        for report in reports:
            report['steps'] = [s['step'] for s in report.pop('variants')['original']]
            if minified is not None:
                report['minified'] = {'equivalent_on_fixture': True, 'digest': digest(minified.encode()),
                                      'bytes': len(minified.encode()), 'esbuild': subprocess.check_output(
                                          [args.esbuild, '--version'], text=True).strip()}
        print(json.dumps(reports, indent=2, sort_keys=True))
        return 0
    print(json.dumps(check(args.executable), indent=2, sort_keys=True))
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
