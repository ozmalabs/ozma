#!/usr/bin/env python3
"""I0/E0 memory opportunity probe on the real W6 fixture.

Holds seven fixed background tabs and the cooperating W6 fixture as tab eight.
Per topology (cross-site and one same-site background) it runs six matched A/A
noise pairs first, then six matched fixture-release pairs, with equal steady
1 Hz windows. The B2 policy is consulted before releasing the fixture.

Run headed under Xvfb with system python3 Playwright and the aligned Chromium:
    xvfb-run -a /usr/bin/python3 memory_probe.py --headed \
      --executable "$HOME/.cache/ms-playwright/chromium-1255/chrome-linux64/chrome" \
      --seconds 3 --pairs 6 --output results/e0-memory.json
"""

import sys
sys.dont_write_bytecode = True

import argparse
import json
import math
import os
import platform
import threading
import time
from datetime import datetime, timezone
from importlib.metadata import PackageNotFoundError, version as package_version
from pathlib import Path
from statistics import mean

import psutil
from playwright.sync_api import sync_playwright

HERE = Path(__file__).resolve().parent
PARENT = HERE.parent.parent
for entry in (str(HERE), str(PARENT)):
    if entry not in sys.path:
        sys.path.insert(0, entry)

from fixture import make_server  # noqa: E402
from metrics import (  # noqa: E402
    compare_windows,
    evaluate_scenario,
    sanitize_path,
    summarize_window,
)
from policy import classify_page, describe_eligibility, origin_of  # noqa: E402
from sampling import find_chromium_root, sample_tree  # noqa: E402

BACKGROUND_TABS = 7
FIXTURE_TAB_INDEX = 8
SAMPLE_INTERVAL_SECONDS = 1.0
SETTLE_MS = 1000
SCENARIOS = (
    ('cross-site', False),
    ('same-site', True),
)
DEFAULT_EXECUTABLE = (
    Path.home() / '.cache/ms-playwright/chromium-1255/chrome-linux64/chrome'
)
SYNTHETIC_HTML = (
    '<title>Ozma background</title><main></main><script>'
    'for(let i=0;i<500;i++){const p=document.createElement("p");'
    'p.textContent="Document row "+i;document.querySelector("main").append(p)}'
    '</script>'
)


def _fixture_url(server):
    host, port = server.server_address[:2]
    if host in ('0.0.0.0', '', '::'):
        host = '127.0.0.1'
    return f'http://{host}:{port}/'


def _sanitized_fixture_url(url):
    return url.rstrip('/') + '/' if url.endswith('/') else url


def _record(root_pid, start):
    sample = sample_tree(root_pid)
    return {
        'elapsed_seconds': round(time.monotonic() - start, 3),
        'pss_mib': sample['pss_mib'],
        'processes': sample['processes'],
    }


def measure_window(root_pid, page, seconds, interval=SAMPLE_INTERVAL_SECONDS):
    """Sample whole-tree PSS at 1 Hz over one equal steady window."""
    start = time.monotonic()
    end = start + seconds
    samples = [_record(root_pid, start)]
    next_tick = start + interval
    while True:
        target = min(next_tick, end)
        delay = target - time.monotonic()
        if delay > 0:
            page.wait_for_timeout(max(1, int(delay * 1000)))
        now = time.monotonic()
        if now >= end - 0.0005:
            if now - start - samples[-1]['elapsed_seconds'] > 0.0005:
                samples.append(_record(root_pid, start))
            break
        if now >= next_tick - 0.0005:
            samples.append(_record(root_pid, start))
            next_tick += interval
    return samples


def _settle(page):
    page.wait_for_timeout(SETTLE_MS)


def _reset_pages(context, fixture_url, same_site_background):
    for page in list(context.pages):
        page.close()
    background = []
    for index in range(BACKGROUND_TABS):
        page = context.new_page()
        if same_site_background and index == 0:
            page.goto(fixture_url)
            page.wait_for_selector('#rows [data-id]', state='attached')
            if page.locator('#rows [data-id]').count() < 2:
                raise RuntimeError('same-site background fixture did not render rows')
        else:
            page.goto(f'https://site-{index}.invalid/')
            page.wait_for_selector('main p', state='attached')
            if page.locator('main p').count() != 500:
                raise RuntimeError('synthetic background failed to render 500 rows')
        background.append(page)
    fixture = context.new_page()
    fixture.goto(fixture_url)
    fixture.wait_for_selector('#rows [data-id]', state='attached')
    if fixture.locator('#rows [data-id]').count() < 2:
        raise RuntimeError('fixture failed to render rows')
    fixture.bring_to_front()
    _settle(fixture)
    return background, fixture


def _release_fixture(context, fixture, fixture_url, approved_origins, same_site):
    eligibility = describe_eligibility(
        origin_of(fixture_url), approved_origins, role='foreground',
        dirty_edit=False, protected=False, unknown_state=False)
    if not eligibility['eligible']:
        raise RuntimeError(f'B2 refused fixture release: {eligibility}')
    fixture.close()
    shell = context.new_page()
    shell.goto('about:blank')
    shell.bring_to_front()
    _settle(shell)
    return shell, eligibility


def _run_aa_pair(pair_index, context, root_pid, fixture_url, same_site, seconds):
    _background, fixture = _reset_pages(context, fixture_url, same_site)
    first = summarize_window(measure_window(root_pid, fixture, seconds))
    second = summarize_window(measure_window(root_pid, fixture, seconds))
    delta = compare_windows(first, second)
    return {
        'pair': pair_index,
        'order': 'first-then-second',
        'first': first,
        'second': second,
        **delta,
        'abs_delta_integrated_pss_mib_seconds':
            abs(delta['delta_integrated_pss_mib_seconds']),
    }


def _run_release_pair(pair_index, context, root_pid, fixture_url, same_site,
                      seconds, approved_origins):
    _background, fixture = _reset_pages(context, fixture_url, same_site)
    before = summarize_window(measure_window(root_pid, fixture, seconds))
    shell, eligibility = _release_fixture(
        context, fixture, fixture_url, approved_origins, same_site)
    after = summarize_window(measure_window(root_pid, shell, seconds))
    delta = compare_windows(before, after)
    return {
        'pair': pair_index,
        'order': 'before-release-after',
        'before': before,
        'after': after,
        'saved_integrated_pss_mib_seconds':
            -delta['delta_integrated_pss_mib_seconds'],
        'saved_median_pss_mib': -delta['delta_median_pss_mib'],
        'saved_peak_pss_mib': round(before['peak_pss_mib'] - after['peak_pss_mib'], 3),
        'process_delta': delta['delta_median_processes'],
        'b2_eligibility': eligibility,
    }


def _package_version(name):
    try:
        return package_version(name)
    except PackageNotFoundError:
        return 'unknown'


def run_probe(args):
    executable = args.executable
    if executable is None and DEFAULT_EXECUTABLE.exists():
        executable = str(DEFAULT_EXECUTABLE)
    make_server = globals()['make_server']
    server = make_server()
    thread = threading.Thread(target=server.serve_forever, name='e0-fixture', daemon=True)
    thread.start()
    fixture_url = _fixture_url(server)
    fixture_origin = origin_of(fixture_url)
    approved_origins = {fixture_origin}
    try:
        with sync_playwright() as pw:
            options = {'headless': not args.headed}
            if executable:
                options['executable_path'] = executable
            browser = pw.chromium.launch(**options)
            root_pid = find_chromium_root()
            context = browser.new_context(viewport={'width': 1280, 'height': 800})
            context.route('https://site-*.invalid/**', lambda route: route.fulfill(
                content_type='text/html', body=SYNTHETIC_HTML))
            result = {
                'probe': 'i0-e0-headroom-memory',
                'timestamp_utc': datetime.now(timezone.utc).isoformat(),
                'engine': 'chromium',
                'browser_version': browser.version,
                'executable': sanitize_path(executable),
                'executable_basename': Path(executable).name if executable else None,
                'headless': not args.headed,
                'headed': args.headed,
                'display': os.environ.get('DISPLAY'),
                'platform': platform.platform(),
                'python_version': platform.python_version(),
                'playwright_version': _package_version('playwright'),
                'psutil_version': psutil.__version__,
                'host_mib': psutil.virtual_memory().total // 2**20,
                'fixture_url_sanitized': fixture_url.replace(
                    str(server.server_port), '<port>') if hasattr(server, 'server_port') else fixture_url,
                'fixture_origin_sanitized': fixture_origin.replace(
                    str(server.server_port), '<port>') if hasattr(server, 'server_port') else fixture_origin,
                'fixture_tab_index': FIXTURE_TAB_INDEX,
                'background_tabs': BACKGROUND_TABS,
                'seconds_per_steady_window': args.seconds,
                'sample_interval_seconds': SAMPLE_INTERVAL_SECONDS,
                'settle_ms': SETTLE_MS,
                'matched_aa_pairs': args.pairs,
                'matched_release_pairs': args.pairs,
                'phase_order': 'all matched A/A noise pairs first, then all matched release pairs, per scenario',
                'decision_rule': (
                    'per scenario: median matched-release savings in integrated PSS '
                    '(MiB*seconds, before minus after; negative savings do not count) '
                    'must strictly exceed the largest absolute matched A/A difference; '
                    'otherwise noise_stop=true and stop the memory experiment for that workload'),
                'measurement': 'whole-tree Linux PSS at 1 Hz over equal steady windows',
                'scenarios': [],
            }
            for scenario_name, same_site in SCENARIOS:
                print(f'[memory_probe] scenario {scenario_name}: A/A noise pairs',
                      file=sys.stderr, flush=True)
                aa_pairs = []
                for pair_index in range(args.pairs):
                    aa_pairs.append(_run_aa_pair(
                        pair_index + 1, context, root_pid, fixture_url,
                        same_site, args.seconds))
                    print(f'[memory_probe] {scenario_name} A/A pair '
                          f'{pair_index + 1}/{args.pairs} done',
                          file=sys.stderr, flush=True)
                print(f'[memory_probe] scenario {scenario_name}: release pairs',
                      file=sys.stderr, flush=True)
                release_pairs = []
                for pair_index in range(args.pairs):
                    release_pairs.append(_run_release_pair(
                        pair_index + 1, context, root_pid, fixture_url,
                        same_site, args.seconds, approved_origins))
                    print(f'[memory_probe] {scenario_name} release pair '
                          f'{pair_index + 1}/{args.pairs} done',
                          file=sys.stderr, flush=True)
                summary = evaluate_scenario(scenario_name, aa_pairs, release_pairs)
                b2 = {
                    'foreground_fixture': describe_eligibility(
                        fixture_origin, approved_origins, role='foreground'),
                    'same_site_background': (
                        describe_eligibility(
                            fixture_origin, approved_origins,
                            role='fixed-background')
                        if same_site else None),
                    'background_tabs_fixed': True,
                }
                result['scenarios'].append({
                    'name': scenario_name,
                    'same_site_background': same_site,
                    'background_description': (
                        'one background tab on the fixture origin plus six synthetic cross-site tabs'
                        if same_site else
                        'seven synthetic cross-site background tabs'),
                    'fixed_background_tabs': BACKGROUND_TABS,
                    'fixture_tab_index': FIXTURE_TAB_INDEX,
                    'b2_eligibility': b2,
                    'aa_pairs': aa_pairs,
                    'release_pairs': release_pairs,
                    'summary': summary,
                })
            result['decisions'] = {
                scenario['name']: {
                    'noise_stop': scenario['summary']['noise_stop'],
                    'decision': scenario['summary']['decision'],
                    'decision_reason': scenario['summary']['decision_reason'],
                    'median_release_savings_integrated_pss_mib_seconds':
                        scenario['summary']['median_release_savings_integrated_pss_mib_seconds'],
                    'largest_abs_aa_delta_integrated_pss_mib_seconds':
                        scenario['summary']['largest_abs_aa_delta_integrated_pss_mib_seconds'],
                }
                for scenario in result['scenarios']
            }
            browser.close()
        return result
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=5)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--executable', help='Chromium executable path; defaults to the aligned chromium-1255 build when present')
    parser.add_argument('--seconds', type=float, default=3,
                        help='seconds per steady window (default: 3)')
    parser.add_argument('--pairs', type=int, default=6,
                        help='matched A/A and release pairs per scenario (default: 6)')
    parser.add_argument('--headed', action='store_true',
                        help='run headed (default: headless; use under xvfb-run for headed)')
    parser.add_argument('--output', help='write JSON report to this path as well as stdout')
    args = parser.parse_args(argv)
    if not math.isfinite(args.seconds) or args.seconds < 1:
        parser.error('--seconds must be finite and at least one')
    if args.pairs <= 0:
        parser.error('--pairs must be positive')
    result = run_probe(args)
    text = json.dumps(result, indent=2)
    if args.output:
        output = Path(args.output)
        output.parent.mkdir(parents=True, exist_ok=True)
        output.write_text(text + '\n', encoding='utf-8')
    print(text)


if __name__ == '__main__':
    main()
