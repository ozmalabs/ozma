"""Exercise the real browser component entirely offline with Playwright Firefox."""
from pathlib import Path

from playwright.sync_api import expect, sync_playwright


ROOT = Path(__file__).resolve().parents[1]
ORIGIN = 'https://display.invalid/'
ASSETS = {
    'hdr-demo.html': 'text/html',
    'hdr-image.js': 'text/javascript',
    'fixtures/picture-hdr.avif': 'image/avif',
    'fixtures/picture-sdr.png': 'image/png',
}


def check(browser, high, corrupt):
    page = browser.new_page(viewport={'width': 1280, 'height': 720}, service_workers='block')

    def serve(route):
        name = route.request.url.removeprefix(ORIGIN)
        if name not in ASSETS:
            return route.abort()
        body = (ROOT / name).read_bytes()
        if name == 'hdr-image.js':
            # Exercise native <picture> selection deterministically on SDR CI.
            # This substitutes a viewport query, never emulates HDR pixels.
            query = b'(min-width: 1000px)' if high else b'(min-width: 2000px)'
            body = body.replace(b'(dynamic-range: high)', query)
        if corrupt and name.endswith('.avif'):
            body = b'invalid image'
        route.fulfill(body=body, content_type=ASSETS[name])

    page.route('**/*', serve)
    page.goto(ORIGIN + 'hdr-demo.html')
    status = page.locator('#status')
    selected = 'AVIF' if high and not corrupt else 'PNG'
    expected = ('PNG decoded · AVIF ' + ('failed' if corrupt else 'decoded')
                + ' · HDR query: ' + ('yes' if high else 'no') + f' · Auto: {selected} (loaded)')
    expect(status).to_contain_text(expected)
    assert ('Retried' in status.inner_text()) == (high and corrupt)
    assert status.bounding_box()['y'] + status.bounding_box()['height'] <= 720
    if high and not corrupt:
        page.set_viewport_size({'width': 900, 'height': 720})
        expect(status).to_contain_text('HDR query: no · Auto: PNG (loaded)')
        page.set_viewport_size({'width': 1280, 'height': 720})
        expect(status).to_contain_text('HDR query: yes · Auto: AVIF (loaded)')
    print(expected)
    page.close()


if __name__ == '__main__':
    with sync_playwright() as pw:
        browser = pw.firefox.launch()
        for high in (False, True):
            for corrupt in (False, True):
                check(browser, high, corrupt)
        browser.close()
