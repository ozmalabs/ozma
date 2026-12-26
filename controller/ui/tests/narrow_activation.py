"""Real Chromium inputs against the offline theme fixture and compiled SPA."""
from pathlib import Path
import os
import runpy
import sys

from playwright.sync_api import sync_playwright


OUT = Path(sys.argv[1])
OUT.mkdir(parents=True, exist_ok=True)
fixture = runpy.run_path('controller/ui/tests/theme_contrast.py')
errors = []


def settle(page):
    page.evaluate('() => new Promise(done => requestAnimationFrame(() => requestAnimationFrame(() => done(true))))')


def visible(link):
    return link.evaluate('''el => {
        const n = el.closest('nav').getBoundingClientRect(), r = el.getBoundingClientRect();
        return r.left >= n.left+5 && r.right <= n.right-5 && r.top >= n.top+5 && r.bottom <= n.bottom-5;
    }''')


def check(ok, desc):
    if not ok:
        errors.append(desc)


def new_page(browser, width, height, path, touch=False):
    page = browser.new_page(viewport={'width': width, 'height': height}, service_workers='block', has_touch=touch)
    page.set_default_timeout(5000)
    page.route('**/*', fixture['local'])
    page.route_web_socket('**/*', lambda ws: errors.append('unexpected socket'))
    page.on('pageerror', lambda _: errors.append('page error'))
    page.on('request', lambda req: check(req.method == 'GET', 'unexpected write'))
    page.goto(fixture['ORIGIN'] + '/ui/' + path)
    page.locator('main h1').first.wait_for()
    settle(page)
    page.evaluate('''() => {
      window.trace=[];
      for (const type of ['pointerdown','mousedown','focusin','mouseup','click']) {
        document.addEventListener(type, event => {
          const nav = document.querySelector('nav');
          if (nav?.contains(event.target)) window.trace.push([type,event.target.pathname || event.target.tagName,Math.round(nav.scrollLeft)]);
        }, true);
      }
    }''')
    return page


def first_activation(browser, w, h, method):
    page = new_page(browser, w, h, 'help', method == 'touch')
    link = page.locator('nav').get_by_role('link', name='Set up Ozma', exact=True)
    box = link.bounding_box()
    assert box['x'] >= 0 and box['x'] + box['width'] <= w
    x, y = box['x'] + box['width']/2, box['y'] + box['height']/2
    if method == 'mouse':
        page.mouse.move(x, y)
        page.mouse.down()
        settle(page)
        check(page.url.endswith('/help'), f'{w} activated on press')
        page.mouse.up()
    elif method == 'touch':
        page.touchscreen.tap(x, y)
    else:
        page.keyboard.press('Tab')
        link.focus()
        settle(page)
        check(page.url.endswith('/help') and visible(link), f'{w} keyboard focus')
        page.keyboard.press('Enter')
    settle(page)
    trace = page.evaluate('window.trace')
    print(w, method, page.url, trace)
    clicks = [e for e in trace if e[0]=='click']
    check(page.url.endswith('/setup') and len(clicks)==1 and clicks[0][1]=='/ui/setup', f'{w} {method} first activation')
    if method != 'keyboard':
        points = [e[2] for e in trace if e[0] in ('pointerdown','mouseup','click')]
        check(len(set(points)) == 1, f'{w} {method} row shifted while pressing')
    page.locator('main h1').first.wait_for()
    page.screenshot(path=OUT/f'{w}-{method}.png')
    page.close()


def history(browser, w, h):
    page = new_page(browser, w, h, 'media')
    nav = page.locator('nav').first
    help_link = nav.get_by_role('link', name='Help', exact=True)
    media = nav.get_by_role('link', name='Media', exact=True)
    page.keyboard.press('Tab')
    help_link.focus()
    settle(page)
    assert page.url.endswith('/media') and visible(help_link)
    page.keyboard.press('Enter')
    page.wait_for_url('**/ui/help')
    page.locator('main h1').first.wait_for()
    page.go_back()
    field = page.locator('#media-query')
    field.wait_for()
    settle(page)
    assert media.get_attribute('aria-current') == 'page'
    if help_link.evaluate('e => e === document.activeElement'):
        check(visible(help_link), f'{w} Back lost keyboard focus visibility')
    print(w, 'Back; focus in nav:', nav.evaluate('n=>n.contains(document.activeElement)'), 'Media x', media.bounding_box()['x'])
    field.focus()
    settle(page)
    print(w, 'field focused; Media x', media.bounding_box()['x'], 'visible', visible(media))
    check(visible(media), f'{w} Back active hidden after exit')
    page.screenshot(path=OUT/f'{w}-back.png')
    for width, height in [(320,568),(1440,1024),(390,844),(w,h)]:
        page.set_viewport_size({'width': width, 'height': height})
        settle(page)
        check(visible(media) and field.evaluate('e=>e===document.activeElement'), f'{w} resize to {width}')
    # Tab out to the next control; focus/resize alone must never follow a link.
    nav.locator('a').last.focus()
    page.keyboard.press('Tab')
    settle(page)
    check(visible(media) and not nav.evaluate('n=>n.contains(document.activeElement)'), f'{w} Tab exit')
    assert page.url.endswith('/media')
    assert len([e for e in page.evaluate('window.trace') if e[0]=='click']) == 1
    page.close()


with sync_playwright() as pw:
    browser = pw.chromium.launch(executable_path=os.environ['C4_CHROMIUM'], args=['--disable-gpu','--mute-audio'])
    for w,h in [(320,568),(390,844),(1440,1024)]:
        for method in ('mouse','touch','keyboard'):
            first_activation(browser, w, h, method)
        history(browser, w, h)
    browser.close()
if errors:
    raise SystemExit(f'FAIL: {errors}')
print('PASS: first mouse, touch, keyboard activation; Back, focus exit, resize; no automatic activation')
