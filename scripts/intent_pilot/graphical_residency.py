"""Compare process residency for a single visible pager on a dedicated X display."""

import argparse
import itertools
import json
import os
import select
import subprocess
import time
from contextlib import contextmanager
from pathlib import Path
from statistics import median

import psutil
from playwright.sync_api import sync_playwright

HERE = Path(__file__).resolve().parent


def sample(roots):
    processes = {p.pid: p for root in roots for p in [root, *root.children(recursive=True)]}
    return sum(p.memory_full_info().pss for p in processes.values()) / 1024


@contextmanager
def native(binary):
    proc = subprocess.Popen([binary, '--graphical', '--page', '2', '--total', '5'], stdout=subprocess.PIPE)
    try:
        if not select.select([proc.stdout], [], [], 8)[0]:
            raise RuntimeError('native widget did not become ready')
        ready = json.loads(proc.stdout.readline())
        if ready['status'] != 'Page 2 of 5' or ready['mode'] != 'native':
            raise AssertionError(ready)
        yield psutil.Process(proc.pid)
    finally:
        proc.terminate()
        proc.wait(timeout=5)


def measure(roots):
    time.sleep(0.5)  # Equal settling period after each verified state.
    samples = []
    for _ in range(5):
        time.sleep(0.15)
        samples.append(sample(roots))
    return {'pss_kib': samples, 'median_kib': median(samples)}


def run(arm, pw, driver, args):
    if arm == 'native':
        with native(args.pager) as widget:
            return measure([widget])
    browser = pw.chromium.launch(executable_path=args.chrome, headless=False)
    try:
        context = browser.new_context(viewport={'width': 640, 'height': 360}, service_workers='block')
        context.route('**/*', lambda route: route.abort())
        page = context.new_page()
        if arm == 'browser':
            page.set_content('<main></main>')
            page.add_script_tag(path=str(HERE / 'components/pager.js'))
            page.evaluate('OzmaPager.create(document.querySelector("main"),()=>{}).render(2,5)')
            if page.get_by_role('status').inner_text() != 'Page 2 of 5':
                raise AssertionError('wrong browser page')
        roots = driver.children()
        if len(roots) != 1:
            raise RuntimeError(f'unexpected browser topology: {roots}')
        if arm == 'retained':
            with native(args.pager) as widget:
                return measure([*roots, widget])
        return measure(roots)
    finally:
        browser.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--chrome', required=True)
    parser.add_argument('--pager', type=Path, default=HERE/'view/target/release/pager')
    args = parser.parse_args()
    if not os.environ.get('DISPLAY'):
        parser.error('run under xvfb-run -a')
    runs = []
    with sync_playwright() as pw:
        driver, = psutil.Process().children()
        for order in itertools.permutations(['browser', 'native', 'retained']):
            runs.append({arm: run(arm, pw, driver, args) for arm in order})
    savings = {k: [run['browser']['median_kib'] - run[k]['median_kib'] for run in runs]
               for k in ['native', 'retained']}
    print(json.dumps({'runs': runs, 'paired_savings_kib': savings,
                      'median_kib': {k: median(run[k]['median_kib'] for run in runs) for k in runs[0]},
                      'chrome': subprocess.check_output([args.chrome, '--version'], text=True).strip()}, indent=2))


if __name__ == '__main__':
    main()
