"""Check the shipped Tailwind bundle with synthetic read-only page data.

Run after vite build: python3 -B controller/ui/tests/theme_contrast.py OUTPUT_DIR
"""

from collections import Counter
import json
import mimetypes
from pathlib import Path
import re
import sys
from urllib.parse import urlsplit

from playwright.sync_api import sync_playwright

UI = Path(__file__).resolve().parents[1]
DIST = UI.parent / 'static/ui'
OUT = Path(sys.argv[1])
ORIGIN = 'http://127.0.0.1:18765'
DATA = {
    '/api/v1/users/me': {'id': 'fixture', 'username': 'fixture', 'role': 'viewer', 'auth_enabled': False},
    '/api/v1/graph/devices': {'devices': [{'id': 'node:test', 'type': 'node', 'name': 'Test computer'}]},
    '/api/v1/scenarios': {'scenarios': []},
    '/api/v1/routing/intents': {'intents': {}},
    '/api/v1/connect/status': {'authenticated': False},
    '/api/v1/media/continue-watching': {'items': []},
    '/api/v1/media/catalog/collections': {'collections': []},
    '/api/v1/media/watchlist': {'entries': [], 'items': []},
}


def local(route):
    # All requests terminate here, including navigation. No network listener,
    # credentials, backend, live devices, or actions against a real controller.
    request = route.request
    if not request.url.startswith(ORIGIN + '/') or request.method != 'GET':
        route.abort()
        return
    path = urlsplit(request.url).path
    if path.startswith('/api/'):
        route.fulfill(json=DATA.get(path, {}))
        return
    asset = (DIST / ('index.html' if request.is_navigation_request() else path.removeprefix('/ui/'))).resolve()
    if asset.is_relative_to(DIST) and asset.is_file():
        if asset.name == 'index.html':
            # Drop external font links including preconnect in this offline fixture.
            html = re.sub(r'<link\b[^>]*https://fonts\.[^>]*>', '', asset.read_text())
            route.fulfill(body=html, content_type='text/html')
            return
        route.fulfill(path=asset, content_type=mimetypes.guess_type(asset)[0] or 'application/octet-stream')
    else:
        route.fulfill(status=404, body='')


# Convert Chromium's oklch/color-mix values through a one-pixel sRGB canvas.
# Alpha composite the actual solid backgrounds before applying WCAG luminance.
MEASURE = '''(el, kind) => {
  const ctx = document.createElement('canvas').getContext('2d', {willReadFrequently:true});
  const style = getComputedStyle(el);
  const paint = color => {ctx.fillStyle = color; ctx.fillRect(0,0,1,1)};
  const rgb = () => Array.from(ctx.getImageData(0,0,1,1).data).slice(0,3);
  const layers = [];
  for (let node=el; node; node=node.parentElement) {
    const s = getComputedStyle(node);
    if (s.opacity !== '1' || s.backgroundImage !== 'none') throw Error('unsupported sample ' + node.className);
    layers.unshift(s.backgroundColor);
  }
  paint('white');
  layers.slice(0,-1).forEach(paint);
  const outer = rgb();
  if (kind !== 'focus') paint(layers.at(-1));
  const bg = rgb();
  const fg = kind === 'focus' ? style.outlineColor : kind === 'border' ? style.borderTopColor :
      kind === 'placeholder' ? getComputedStyle(el, '::placeholder').color : style.color;
  paint(fg);
  return {fg:rgb(), bg, outer, color:fg, fill:style.backgroundColor,
          outline:style.outlineStyle, width:parseFloat(style.outlineWidth), offset:style.outlineOffset,
          focused:el.matches(':focus-visible'), className:el.className};
}'''


def luminance(rgb):
    scaled = [c / 255 for c in rgb]
    return sum(k * (v / 12.92 if v <= .04045 else ((v + .055) / 1.055) ** 2.4)
               for k, v in zip((.2126, .7152, .0722), scaled))


def contrast(a, b):
    low, high = sorted((luminance(a), luminance(b)))
    return (high + .05) / (low + .05)


def audit(page, screen, rows):
    def measure(name, selector, kind='text'):
        el = page.locator(selector).first
        el.wait_for()
        if kind == 'focus':
            page.keyboard.press('Tab')
            el.focus()
            page.wait_for_function('el => el.matches(":focus-visible")', arg=el.element_handle())
        data = el.evaluate(MEASURE, kind)
        ratio = contrast(data['fg'], data['bg'])
        minimum = 3 if kind in ('focus', 'border') else 4.5
        if kind == 'border':
            ratio = min(ratio, contrast(data['fg'], data['outer']))
        ok = ratio >= minimum and (kind != 'focus' or (data['width'] >= 2 and data['outline'] == 'solid'))
        rows.append(dict(screen=screen, sample=name, kind=kind, ratio=round(ratio, 3), minimum=minimum,
                         passed=ok, **data))

    def capture(label):
        page.screenshot(path=OUT / f'{screen}-{label}.png', animations='disabled')

    def visit(path, ready):
        page.goto(ORIGIN + '/ui/' + path)
        page.locator(ready).first.wait_for()
        page.mouse.move(1, 1)
        page.evaluate('document.fonts.ready')
        page.wait_for_timeout(200)  # let CSS transitions settle
        layout = page.locator('main').evaluate('el => [el.clientWidth,el.scrollWidth]')
        print(screen, path, 'main viewport/content px', layout)

    visit('setup', 'select:has(option[value="node:test"])')
    capture('setup-top')
    measure('navigation current', 'nav a[aria-current=page]')
    measure('navigation inactive', 'nav a:not([aria-current])')
    measure('setup heading', 'main h1')
    measure('setup primary', 'main header .text-oz-primary')
    measure('setup muted', 'main section[aria-label="Saved setups"] p')
    measure('setup input', 'main section[aria-label="Saved setups"] input')
    measure('setup input', 'main section[aria-label="Saved setups"] input', 'border')
    measure('setup hint', 'main textarea', 'placeholder')
    measure('setup selected description', 'main button[aria-pressed=true] .text-oz-muted')
    measure('setup filled action', 'main button.bg-oz-primary:not(:disabled)')
    measure('setup outline action', 'main button.border-oz-primary:not(:disabled)')
    measure('setup navigation', 'nav a[aria-current=page]', 'focus')
    capture('navigation')
    measure('setup intent', 'main textarea', 'focus')
    capture('setup')
    measure('setup filled action', 'main button.bg-oz-primary:not(:disabled)', 'focus')
    capture('setup-action')
    visit('media', '#media-query')
    page.get_by_text('Core: Rust WASM', exact=True).wait_for(state='attached')
    page.locator('#media-query').fill('Movie')
    measure('media heading', 'main h1')
    measure('media muted', 'main header .text-oz-muted')
    measure('media input', '#media-query')
    measure('media input', '#media-query', 'border')
    measure('media placeholder', '#media-query', 'placeholder')
    measure('media browse', 'main form button[type=button]')
    measure('media browse', 'main form button[type=button]', 'border')
    measure('media search', 'main form button.bg-emerald-500')
    measure('media input', '#media-query', 'focus')
    capture('media')
    visit('settings', 'main section.bg-white input[type=email]')
    measure('settings heading on dark', 'main h1')
    measure('light heading', 'main section.bg-white h2')
    measure('light label', 'main section.bg-white label')
    measure('light link', 'main section.bg-white a[href="/docs"]')
    measure('light input', 'main section.bg-white input[type=email]')
    measure('light input', 'main section.bg-white input[type=email]', 'border')
    measure('light hint', 'main section.bg-white input[type=email]', 'placeholder')
    measure('light action', 'main section.bg-white button.bg-indigo-600')
    measure('light input', 'main section.bg-white input[type=email]', 'focus')
    capture('settings')
    measure('light action', 'main section.bg-white button.bg-indigo-600', 'focus')
    visit('scenarios', 'main button.bg-oz-accent')
    measure('accent button', 'main button.bg-oz-accent')
    measure('accent button', 'main button.bg-oz-accent', 'focus')
    capture('accent')


def main():
    OUT.mkdir(parents=True, exist_ok=True)
    uses = Counter(token for path in (UI/'src').rglob('*.tsx')
                   for token in re.findall(r'[\w:-]+-oz-[\w/-]+', path.read_text()))
    rows = []
    with sync_playwright() as pw:
        chromium = sorted((Path.home()/'.cache/ms-playwright').glob('chromium-*/chrome-linux64/chrome'))[-1]
        browser = pw.chromium.launch(executable_path=str(chromium), headless=True, args=['--mute-audio'])
        print('Chromium', browser.version)
        for name, width, height in [('desktop', 1440, 1024), ('phone', 390, 844)]:
            page = browser.new_page(viewport={'width': width, 'height': height}, service_workers='block')
            page.set_default_timeout(6000)
            page.route('**/*', local)
            audit(page, name, rows)
            missing = page.evaluate('''tokens => {
              const selectors = [];
              function walk(rules) { for (const rule of rules) {
                if (rule.selectorText) selectors.push(rule.selectorText);
                if (rule.cssRules) walk(rule.cssRules);
              }}
              for (const sheet of document.styleSheets) {
                if (!sheet.href || new URL(sheet.href).origin === location.origin) walk(sheet.cssRules);
              }
              const classes = new Set(selectors.flatMap(s => s.split(',').map(part =>
                part.trim().replace(/::?[-a-z]+$/, ''))));
              return tokens.filter(t => !classes.has('.' + CSS.escape(t)));
            }''', list(uses))
            page.close()
        browser.close()
    print('TSX occurrences', sum(uses.values()), 'unique', len(uses), 'missing', missing)
    (OUT/'selectors.json').write_text(json.dumps({'uses': uses, 'missing': missing}, indent=2))
    (OUT/'contrast.json').write_text(json.dumps(rows, indent=2))
    for row in rows:
        print(row['screen'], row['sample'], row['kind'], row['ratio'], row['passed'])
    failures = [row for row in rows if not row['passed']]
    if failures or missing:
        raise SystemExit(f'{len(failures)} failed samples; {len(missing)} missing selectors')
    print('PASS: emitted theme utilities and computed contrast')


if __name__ == '__main__':
    main()
