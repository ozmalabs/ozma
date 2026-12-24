#!/usr/bin/env python3
"""E0 memory probe: seven fixed background tabs plus one local fixture tab.

Runs paired A/A noise windows and fixture-release windows against the local
cooperating fixture. Reuses the whole-tree PSS sampler from
scripts/browser_memory_probe.py.
"""
import argparse
import json
import math
import os
import platform
import sys
import threading
import time
from pathlib import Path
from statistics import mean, median

import psutil
from playwright.sync_api import sync_playwright

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
from browser_memory_probe import sample  # noqa: E402

BACKGROUND_TABS = 7
SAMPLE_INTERVAL_SECONDS = 1.0
SETTLE_MS = 1000
SCENARIOS = (
    ('cross-site', False),
    ('same-site', True),
)
SYNTHETIC_HTML = (
    '<title>Ozma background</title><main></main><script>'
    'for(let i=0;i<500;i++){const p=document.createElement("p");'
    'p.textContent="Document row "+i;document.querySelector("main").append(p)}'
    '</script>'
)


def _load_make_server():
    here = Path(__file__).resolve().parent
    if str(here) not in sys.path:
        sys.path.insert(0, str(here))
    from fixture import make_server
    return make_server


def _fixture_url(server):
    host, port = server.server_address[:2]
    if host in ('0.0.0.0', '', '::'):
        host = '127.0.0.1'
    return f'http://{host}:{port}/'


def _record(driver, start):
    pss_mib, processes = sample(driver)
    return {
        'elapsed_seconds': round(time.monotonic() - start, 3),
        'pss_mib': pss_mib,
        'processes': processes,
    }


def measure_window(driver, page, seconds, interval=SAMPLE_INTERVAL_SECONDS):
    """Sample at 1 Hz over one equal steady window."""
    start = time.monotonic()
    end = start + seconds
    samples = [_record(driver, start)]
    tick = interval
    while True:
        now = time.monotonic()
        target = min(start + tick, end)
        if target > now:
            page.wait_for_timeout(max(1, int((target - now) * 1000)))
        now = time.monotonic()
        if now >= end:
            if now - start - samples[-1]['elapsed_seconds'] > 0.001:
                samples.append(_record(driver, start))
            break
        if now >= start + tick - 0.0005:
            samples.append(_record(driver, start))
            tick += interval
    return samples


def summarize_window(samples):
    """Steady integrated PSS (MiB seconds) and process-count summary."""
    if not samples:
        raise ValueError('no samples in window')
    integrated = 0.0
    for first, second in zip(samples, samples[1:]):
        dt = second['elapsed_seconds'] - first['elapsed_seconds']
        integrated += (first['pss_mib'] + second['pss_mib']) / 2 * dt
    pss_values = [point['pss_mib'] for point in samples]
    process_values = [point['processes'] for point in samples]
    return {
        'duration_seconds': round(samples[-1]['elapsed_seconds'] - samples[0]['elapsed_seconds'], 3),
        'sample_count': len(samples),
        'integrated_pss_mib_seconds': round(integrated, 3),
        'median_pss_mib': median(pss_values),
        'mean_processes': round(mean(process_values), 2),
        'median_processes': median(process_values),
        'min_processes': min(process_values),
        'max_processes': max(process_values),
        'samples': samples,
    }


def _compare(first, second):
    return {
        'delta_integrated_pss_mib_seconds': round(
            second['integrated_pss_mib_seconds'] - first['integrated_pss_mib_seconds'], 3),
        'delta_median_pss_mib': round(second['median_pss_mib'] - first['median_pss_mib'], 3),
        'delta_median_processes': round(second['median_processes'] - first['median_processes'], 3),
    }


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
        else:
            page.goto(f'https://site-{index}.invalid/')
        background.append(page)
    fixture = context.new_page()
    fixture.goto(fixture_url)
    fixture.wait_for_selector('#rows [data-id]', state='attached')
    if fixture.locator('#rows [data-id]').count() == 0:
        raise RuntimeError('fixture failed to render rows')
    fixture.bring_to_front()
    _settle(fixture)
    return background, fixture


def _release_fixture(context, fixture):
    fixture.close()
    shell = context.new_page()
    shell.goto('about:blank')
    shell.bring_to_front()
    _settle(shell)
    return shell


def _run_arm(name, order_name, context, driver, fixture_url, same_site, seconds):
    _, fixture = _reset_pages(context, fixture_url, same_site)
    if name == 'aa':
        first = summarize_window(measure_window(driver, fixture, seconds))
        second = summarize_window(measure_window(driver, fixture, seconds))
        delta = _compare(first, second)
        return {
            'order': order_name,
            'first': first,
            'second': second,
            **delta,
            'abs_delta_integrated_pss_mib_seconds':
                abs(delta['delta_integrated_pss_mib_seconds']),
        }
    before = summarize_window(measure_window(driver, fixture, seconds))
    shell = _release_fixture(context, fixture)
    after = summarize_window(measure_window(driver, shell, seconds))
    delta = _compare(before, after)
    return {
        'order': order_name,
        'before': before,
        'after': after,
        'saved_integrated_pss_mib_seconds':
            -delta['delta_integrated_pss_mib_seconds'],
        'saved_median_pss_mib': -delta['delta_median_pss_mib'],
        'process_delta': delta['delta_median_processes'],
    }


def run_probe(args):
    make_server = _load_make_server()
    server = make_server()
    thread = threading.Thread(target=server.serve_forever, name='e0-fixture', daemon=True)
    thread.start()
    fixture_url = _fixture_url(server)
    try:
        with sync_playwright() as pw:
            driver, = psutil.Process(os.getpid()).children()
            options = {'headless': not args.headed}
            if args.executable:
                options['executable_path'] = args.executable
            browser = pw.chromium.launch(**options)
            context = browser.new_context(viewport={'width': 1280, 'height': 800})
            context.route('https://site-*.invalid/**', lambda route: route.fulfill(
                content_type='text/html', body=SYNTHETIC_HTML))
            result = {
                'probe': 'e0-memory',
                'engine': 'chromium',
                'version': browser.version,
                'platform': platform.platform(),
                'host_mib': psutil.virtual_memory().total // 2**20,
                'headless': not args.headed,
                'executable': args.executable,
                'fixture_url': fixture_url,
                'background_tabs': BACKGROUND_TABS,
                'seconds': args.seconds,
                'pairs': args.pairs,
                'sample_interval_seconds': SAMPLE_INTERVAL_SECONDS,
                'scenarios': [],
            }
            for scenario_name, same_site in SCENARIOS:
                pairs = []
                for pair_index in range(args.pairs):
                    if pair_index % 2 == 0:
                        orders = ['aa', 'release']
                    else:
                        orders = ['release', 'aa']
                    arms = {}
                    for arm_name in orders:
                        arm = _run_arm(
                            arm_name, '-then-'.join(orders), context, driver,
                            fixture_url, same_site, args.seconds)
                        arms[arm_name] = arm
                    pairs.append({'pair': pair_index + 1, **arms})
                aa_abs = [p['aa']['abs_delta_integrated_pss_mib_seconds'] for p in pairs]
                saved = [p['release']['saved_integrated_pss_mib_seconds'] for p in pairs]
                largest_noise = max(aa_abs) if aa_abs else 0.0
                exceeding = sum(1 for value in saved if value > largest_noise)
                result['scenarios'].append({
                    'name': scenario_name,
                    'same_site_background': same_site,
                    'fixed_background_tabs': BACKGROUND_TABS,
                    'pairs': pairs,
                    'summary': {
                        'aa_abs_delta_integrated_pss_mib_seconds': aa_abs,
                        'release_saved_integrated_pss_mib_seconds': saved,
                        'largest_abs_aa_delta_integrated_pss_mib_seconds': largest_noise,
                        'pairs_exceeding_largest_aa_noise': exceeding,
                        'stop_memory_experiment': bool(saved) and all(
                            value <= largest_noise for value in saved),
                    },
                })
            browser.close()
        return result
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=5)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--executable', help='browser executable path')
    parser.add_argument('--seconds', type=float, default=3,
                        help='seconds per steady window (default: 3)')
    parser.add_argument('--pairs', type=int, default=2,
                        help='matched A/A and release pairs per scenario (default: 2)')
    parser.add_argument('--headed', action='store_true', help='run headed (default: headless)')
    args = parser.parse_args(argv)
    if not math.isfinite(args.seconds) or args.seconds < 1:
        parser.error('--seconds must be finite and at least one')
    if args.pairs <= 0:
        parser.error('--pairs must be positive')
    print(json.dumps(run_probe(args), indent=2))


if __name__ == '__main__':
    main()
