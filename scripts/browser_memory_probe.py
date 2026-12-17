#!/usr/bin/env python3
"""Linux development baseline: local synthetic pages, browser tree PSS, no live sites."""
import argparse
import json
import os
import platform
from pathlib import Path
from statistics import median

import psutil
from playwright.sync_api import sync_playwright


def sample(driver):
    # Count browser subprocesses, not Playwright's Node driver. PSS apportions shared pages.
    processes = driver.children(recursive=True)
    if not processes:
        raise RuntimeError('browser process tree unavailable')
    total = 0
    for process in processes:
        for line in Path(f'/proc/{process.pid}/smaps_rollup').read_text().splitlines():
            if line.startswith('Pss:'):
                total += int(line.split()[1])
                break
        else:
            raise RuntimeError('missing PSS')
    return round(total / 1024, 1), len(processes)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('engine', choices=['chromium', 'firefox'])
    parser.add_argument('--executable')
    args = parser.parse_args()
    with sync_playwright() as pw:
        driver, = psutil.Process(os.getpid()).children()
        options = {'executable_path': args.executable} if args.executable else {}
        browser = getattr(pw, args.engine).launch(**options)
        context = browser.new_context(viewport={'width': 1280, 'height': 800})
        context.route('**/*', lambda route: route.fulfill(
            content_type='text/html', body='<title>Ozma probe</title><main></main><script>'
            'for(let i=0;i<500;i++){const p=document.createElement("p");'
            'p.textContent="Document row "+i;document.querySelector("main").append(p)}'
            '</script>'))
        result = {'engine': args.engine, 'version': browser.version, 'platform': platform.platform(),
                  'host_mib': psutil.virtual_memory().total // 2**20, 'headless': True, 'stages': []}
        pages = []
        for count in (1, 8, 1):
            while len(pages) < count:
                page = context.new_page()
                page.goto(f'https://site-{len(pages)}.invalid/')
                if page.locator('p').count() != 500:
                    raise RuntimeError('fixture failed to load')
                pages.append(page)
            while len(pages) > count:
                pages.pop().close()
            pages[0].wait_for_timeout(2000)
            samples = []
            for _ in range(3):
                pages[0].wait_for_timeout(500)
                pss, processes = sample(driver)
                samples.append(pss)
            result['stages'].append({'tabs': count, 'median_pss_mib': median(samples),
                                     'samples_mib': samples, 'last_process_count': processes})
        browser.close()
        print(json.dumps(result, indent=2))


if __name__ == '__main__':
    main()
