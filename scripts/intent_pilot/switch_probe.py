"""Headless web baseline: cached channel activation to the next two animation frames."""

import argparse
import json
from math import ceil
from statistics import median
from threading import Thread

from playwright.sync_api import sync_playwright

from fixture import make_server


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--executable', required=True)
    args = parser.parse_args()
    with make_server() as server, sync_playwright() as pw:
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            browser = pw.chromium.launch(executable_path=args.executable)
            page = browser.new_page()
            page.goto(f'http://127.0.0.1:{server.server_port}')
            page.get_by_text('a-3', exact=True).wait_for()
            page.locator('#b').click()
            page.get_by_text('b-3', exact=True).wait_for()
            server.requests.clear()
            samples = page.evaluate('''async () => {
                const frame = () => new Promise(resolve => requestAnimationFrame(resolve));
                const samples = [];
                for (let i = 0; i < 110; ++i) {
                    const channel = i % 2 ? 'b' : 'a';
                    const button = document.getElementById(channel);
                    const start = performance.now();
                    button.click();
                    await frame();
                    await frame();
                    const end = performance.now();
                    const items = [...document.querySelectorAll('#rows .text')];
                    if (button.getAttribute('aria-pressed') !== 'true' || button.disabled ||
                        items.length !== 2 || items[0].textContent !== channel + '-3' ||
                        items[1].textContent !== channel + '-4') throw Error('wrong channel');
                    if (i >= 10) samples.push(end - start);
                }
                return samples;
            }''')
            if any(p != '/favicon.ico' for p in server.requests):
                raise RuntimeError('unexpected server traffic during cached switches')
            print(json.dumps(dict(browser=browser.version, headless=True,
                                  metric='activation to double rAF, ms',
                                  median=median(samples), p95=sorted(samples)[ceil(.95*len(samples))-1],
                                  samples=samples)))
            browser.close()
        finally:
            server.shutdown()
            thread.join()


if __name__ == '__main__':
    main()
