"""Offline Firefox exercise: python3 check.py OUTPUT_DIR"""
from pathlib import Path
import sys

from playwright.sync_api import sync_playwright


HERE = Path(__file__).resolve().parent
ROOT = 'https://offline.invalid/display/'
INDEX = ROOT + 'interaction-workbench/index.html'
FILES = {
    ROOT + path: HERE.parent / path for path in (
        'interaction-workbench/index.html', 'interaction-workbench/style.css',
        'interaction-workbench/workbench.js', 'mesh-workbench.json',
        'mesh-hci.js', 'interaction-motion.js', 'interaction-appearance.js',
    )
}


def check(browser, output):
    errors = []
    context = browser.new_context(service_workers='block', viewport={'width': 1360, 'height': 900})

    def serve(route):
        url = route.request.url
        key = url.partition('?')[0] if url.startswith(INDEX + '?') else url
        if key not in FILES or route.request.method != 'GET':
            errors.append(url)
            route.abort()
            return
        route.fulfill(path=FILES[key])

    context.route('**/*', serve)
    page = context.new_page()
    page.on('pageerror', lambda error: errors.append(str(error)))
    page.set_default_timeout(4000)
    # Two low-priority Firefox workers may start together. Keep interaction
    # deadlines separate from initial document and module loading.
    page.set_default_navigation_timeout(15000)

    def visit(query=''):
        page.goto(INDEX + query)
        page.wait_for_selector('main')
        assert not errors, errors

    def capture(name):
        page.screenshot(path=output / f'workbench-{name}.png', full_page=True)

    def animations():
        return page.evaluate('document.getAnimations().length')

    def toggle():
        page.evaluate('document.querySelector("#toggle").click()')

    def settled():
        page.evaluate('''async () => {
          await new Promise(requestAnimationFrame);
          await Promise.allSettled(document.getAnimations().map(a => a.finished));
        }''')
        assert not animations()

    for mode in ('baseline', 'still', 'fluid'):
        visit('?design=' + mode + '&audience=solo')
        assert 'Review changes' in page.inner_text('aside')
        capture(mode)
        page.keyboard.press('Tab')
        assert page.locator('#toggle:focus').count()
        page.keyboard.press('Enter')
        assert page.locator('#back:focus').count()
        if mode != 'fluid':
            assert not animations()
        page.keyboard.press('Escape')
        assert page.locator('#toggle:focus').count()
        page.press('#level', 'ArrowRight')
        assert page.inner_text('#value') == '63%'
        page.press('#level', 'Escape')
        assert page.input_value('#level') == '45'

    visit()
    toggle()
    page.evaluate('''() => {
      const transitions = document.querySelector('#details').getAnimations();
      if (!transitions.length) throw Error('Expected an animated disclosure');
      for (const a of transitions) {
        a.pause(); a.currentTime = a.effect.getTiming().duration * .25;
      }
    }''')
    capture('reveal')
    visit()
    page.evaluate('''async () => {
      const d = document.querySelector('#details');
      document.querySelector('#toggle').click();
      for (let i = 0; i < 20; i++) {
        await new Promise(requestAnimationFrame);
        const x = new DOMMatrix(getComputedStyle(d).transform).m41;
        if (x > 0 && x < d.offsetWidth) return;
      }
      throw Error('No intermediate reveal frame');
    }''')
    page.keyboard.press('Escape')
    toggle()
    page.press('#back', 'Enter')
    settled()
    assert page.locator('#toggle:focus[aria-expanded=false]').count()
    assert page.locator('#details[inert]').count()

    box = page.locator('#level').bounding_box()
    y = box['y'] + box['height'] / 2
    page.mouse.move(box['x'] + box['width'] * .62, y)
    page.mouse.down()
    page.mouse.move(box['x'] + box['width'] * .8, y, steps=5)
    v = page.input_value('#level')
    assert 78 <= int(v) <= 83 and page.inner_text('#value') == v + '%'
    page.mouse.up()
    page.click('#apply')
    assert page.inner_text('#state').lower() == 'pending'
    page.press('#level', 'End')
    assert page.inner_text('#result') == f'Requested {v}% · Confirmed: 45%'
    settled()
    capture('pending')
    page.click('#success')
    assert page.inner_text('#result') == f'Confirmed: {v}%'
    assert page.input_value('#level') == '100'
    page.click('#apply')
    page.click('#fail')
    assert page.inner_text('#result') == f'Rejected 100% · Confirmed: {v}%'
    settled()
    capture('rejected')

    visit('?audience=shared')
    assert 'Workshop panel' in page.inner_text('aside')
    assert all(token not in page.content() for token in ('Review changes', '3 files', 'Workspace'))
    capture('shared')
    toggle()
    page.emulate_media(reduced_motion='reduce')
    settled()
    page.keyboard.press('Escape')
    assert not animations()
    page.emulate_media(reduced_motion='no-preference')
    visit('?motion=off')
    toggle()
    assert not animations()
    assert not errors, errors
    context.close()


if __name__ == '__main__':
    destination = Path(sys.argv[1])
    destination.mkdir(parents=True, exist_ok=True)
    with sync_playwright() as playwright:
        firefox = playwright.firefox.launch()
        check(firefox, destination)
        firefox.close()
