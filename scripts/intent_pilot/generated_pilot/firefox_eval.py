#!/usr/bin/env python3
"""Evaluate the independently authored JS kernel in offline Firefox Playwright.

Uses system Python 3 (which has Playwright installed) and launches Firefox.
All page requests are aborted; the source is injected inline via set_content.
"""
from __future__ import annotations

import json
import sys
from pathlib import Path

from playwright.sync_api import sync_playwright


def main() -> int:
    if len(sys.argv) != 2:
        print("usage: firefox_eval.py <compute.js>", file=sys.stderr)
        return 2
    source = Path(sys.argv[1]).read_text(encoding="utf-8")
    inputs = json.load(sys.stdin)
    if not isinstance(inputs, list):
        raise TypeError("inputs must be an array")
    with sync_playwright() as playwright:
        browser = playwright.firefox.launch()
        try:
            context = browser.new_context(service_workers="block")
            page = context.new_page()
            page.route("**/*", lambda route: route.abort())
            page.set_content(
                "<!doctype html><meta charset='utf-8'><title>generated pilot</title><body></body>"
            )
            page.add_script_tag(content=source)
            values = page.evaluate(
                """(inputs) => {
                    if (typeof mix !== 'function') throw new Error('mix function missing');
                    return inputs.map((args) => {
                        if (!Array.isArray(args) || args.length !== 3) {
                            throw new Error('each input must have three integers');
                        }
                        const value = mix(args[0], args[1], args[2]);
                        if (!Number.isSafeInteger(value)) {
                            throw new Error('non-safe-integer result: ' + value);
                        }
                        return value;
                    });
                }""",
                inputs,
            )
            print(json.dumps({"engine": "firefox " + browser.version, "values": values}))
        finally:
            browser.close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
