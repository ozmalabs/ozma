"""Run with Playwright Firefox. All requests are fulfilled in memory."""
from pathlib import Path
import sys
from urllib.parse import urlsplit

from playwright.sync_api import expect, sync_playwright


DEMO = Path(__file__).resolve().parent
FILES = {f'/{path.relative_to(DEMO.parent)}': path for path in [
    DEMO.parent / 'appliance-catalog.js', DEMO / 'index.html', DEMO / 'demo.css',
    DEMO / 'demo.js', DEMO / 'mount.js',
]}


def check(out=None):
    errors = []

    def serve(route):
        url = urlsplit(route.request.url)
        if url.hostname != 'demo.invalid' or url.path not in FILES:
            errors.append(route.request.url)
            route.abort()
        else:
            route.fulfill(path=FILES[url.path])

    with sync_playwright() as pw:
        browser = pw.firefox.launch()
        page = browser.new_page(has_touch=True, viewport={'width': 390, 'height': 844})
        page.route('**/*', serve)
        page.on('pageerror', lambda error: errors.append(str(error)))
        page.clock.install()
        page.goto('https://demo.invalid/appliance-catalog-demo/index.html')
        tiles = page.locator('.tile')
        readings = page.locator('output')
        blank = ['', '']
        expect(tiles).to_have_count(2)
        expect(tiles.first).to_be_focused()
        expect(tiles.last).to_contain_text('Installed: unknown')
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        page.keyboard.press('ArrowRight')
        expect(tiles.last).to_be_focused()
        page.keyboard.press('Enter')
        expect(page.locator('#panel p').first).to_have_text('Radio: acknowledged')
        page.clock.fast_forward(600)
        expect(page.locator('#panel p').last).to_have_text('Foreground: Radio')
        page.get_by_role('button', name='Stock Home').tap()
        expect(page.locator('#panel p').last).to_contain_text('no allowlisted')
        page.locator('#remove').tap()
        expect(tiles.first).to_be_disabled()
        expect(tiles.first).to_contain_text('Listed: no')
        page.locator('#remove').tap()
        for action in ['revoke', 'audience', 'network', 'expiry']:
            page.locator('#share').tap()
            expect(readings).to_have_text(['21 °C', '21 °C'])
            if out and action == 'revoke':
                page.screenshot(path=out/'sharing.png')
            if action == 'expiry':
                page.clock.fast_forward(10001)
            else:
                page.locator('#' + action).tap()
            expect(readings).to_have_text(blank)
            if out and action == 'revoke':
                page.screenshot(path=out/'withdrawn.png')
            if action in ('audience', 'network'):
                expect(page.locator('#share')).to_be_disabled()
                if action == 'network':
                    expect(tiles.last).to_be_disabled()
                    page.get_by_role('button', name='Stock Home').tap()
                    expect(page.locator('#panel p').first).to_have_text('Stock Home: acknowledged')
                page.locator('#' + action).tap()
                expect(readings).to_have_text(blank)
        page.evaluate('''async () => {
          const {mountCatalog} = await import('./mount.js');
          const root = document.createElement('div');
          document.body.replaceChildren(root);
          const view = mountCatalog(root, {read: () => ({entries: []})});
          const late = view.bind('tv');
          view.bind('touch')('current', Date.now() + 5000);
          view.revoke('tv');
          late('stale', Date.now() + 5000);
        }''')
        expect(readings).to_have_text(['', 'current'])
        assert not errors, errors
        browser.close()
    print('Firefox synthetic catalogue checks passed')


if __name__ == '__main__':
    check(Path(sys.argv[1]) if len(sys.argv) > 1 else None)
