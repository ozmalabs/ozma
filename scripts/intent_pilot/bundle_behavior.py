"""Verify authored fixture builds independently of graph discovery."""

import argparse
import json
import subprocess
from threading import Thread

from bundle_fixtures import variants
from component_behavior import _anchor_preserved, _run_variant
from fixture import make_server
from pager_behavior import exercise
from playwright.sync_api import sync_playwright
from subpacks import digest


def run(browser, origin, builds):
    outcomes = {}
    baseline = None
    for name, source in builds.items():
        trace, pager = _run_variant(browser, origin, source.decode(), exercise)
        if not pager['ok']:
            raise AssertionError((name, pager['checks']))
        if not _anchor_preserved(trace):
            raise AssertionError(f'anchor lost: {name}')
        if baseline is None:
            baseline = trace, pager
        same = trace == baseline[0]
        if same != (name != 'changed_field') or pager != baseline[1]:
            raise AssertionError(f'component behavior mismatch: {name}')
        outcomes[name] = {'digest': digest(source), 'list_equal': same, 'pager_equal': True}
    return {'version': browser.version, 'pager': baseline[1], 'builds': outcomes}


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('--chrome', required=True)
    cli.add_argument('--esbuild', required=True)
    cli.add_argument('--rollup', required=True)
    args = cli.parse_args()
    builds = variants(args.esbuild, args.rollup)
    report = {'esbuild': subprocess.check_output([args.esbuild, '--version'], text=True).strip()}
    report['rollup'] = subprocess.check_output([args.rollup, '--version'], text=True).strip()
    with make_server() as server, sync_playwright() as pw:
        worker = Thread(target=server.serve_forever, daemon=True)
        worker.start()
        try:
            for engine in ('firefox', 'chromium'):
                options = {'executable_path': args.chrome} if engine == 'chromium' else {}
                browser = getattr(pw, engine).launch(**options)
                try:
                    report[engine] = run(browser, f'http://127.0.0.1:{server.server_port}', builds)
                finally:
                    browser.close()
        finally:
            server.shutdown()
            worker.join()
    print(json.dumps(report, indent=2, sort_keys=True))


if __name__ == '__main__':
    main()
